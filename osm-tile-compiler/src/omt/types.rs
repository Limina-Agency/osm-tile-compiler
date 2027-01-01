//! Profile data model: the source features a profile reads and the features it makes.
use geo_types::{Coord, Geometry, MultiLineString};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// An element's tags by key, as a map of strings would hold them: each key
/// once, in byte order.
///
/// Every source gets its own tags and drops them once evaluated, so they are
/// stored flat: the keys and values back to back in one string, and where
/// each ends in a second vector, rather than as a heap string per key and
/// value. Every layer asks every element for dozens of keys and nearly all of
/// them are absent, so `present` keeps two bits per key held, chosen by a
/// hash of the key: a lookup with either bit clear is answered without
/// comparing a string.
#[derive(Clone, Default)]
pub struct Tags {
    /// Each tag's key, then its value, in key order.
    text: String,
    /// Where each tag's key and value end in `text`; a key starts where the
    /// tag before it ends.
    ends: Vec<(u32, u32)>,
    /// A superset of the filter bits of the keys held.
    present: u128,
}

impl Tags {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tags stored as the reader stores them
    /// ([`osm_pbf_ingest::Tags::into_parts`]).
    pub fn from_parts(text: String, ends: Vec<(u32, u32)>) -> Self {
        let mut tags = Self {
            text,
            ends,
            present: 0,
        };
        tags.present = tags.keys().fold(0, |bits, key| bits | Self::bit(key));
        tags
    }

    /// Tags from pairs that are already sorted by key, each key once.
    pub fn from_sorted<'a>(
        pairs: impl ExactSizeIterator<Item = (&'a str, &'a str)> + Clone,
    ) -> Self {
        let bytes = pairs.clone().map(|(key, value)| key.len() + value.len());
        let mut tags = Self {
            text: String::with_capacity(bytes.sum()),
            ends: Vec::with_capacity(pairs.len()),
            present: 0,
        };
        for (key, value) in pairs {
            debug_assert!(tags.keys().last().is_none_or(|last| last < key));
            tags.push(key, value);
        }
        tags
    }

    /// Appends a tag whose key sorts after every key held.
    fn push(&mut self, key: &str, value: &str) {
        self.present |= Self::bit(key);
        self.text.push_str(key);
        let key_end = self.text.len();
        self.text.push_str(value);
        self.ends.push((offset(key_end), offset(self.text.len())));
    }

    /// The filter bits of `key`: two of 128, which leaves an absent key
    /// passing the filter a few times in a hundred on elements with dozens
    /// of tags, rather than one time in four with one bit of 64. With a
    /// literal key this folds to a constant.
    #[inline(always)]
    fn bit(key: &str) -> u128 {
        let bytes = key.as_bytes();
        let Some((&first, &last)) = bytes.first().zip(bytes.last()) else {
            return 1;
        };
        let hash = (bytes.len() as u32)
            .wrapping_mul(0x9e37_79b1)
            .wrapping_add(u32::from(first).wrapping_mul(0x85eb_ca6b))
            .wrapping_add(u32::from(last).wrapping_mul(0xc2b2_ae35))
            .wrapping_add(u32::from(bytes[bytes.len() / 2]).wrapping_mul(0x27d4_eb2f));
        (1 << (hash >> 25)) | (1 << ((hash >> 18) & 127))
    }

    /// The key and value of the tag at `index`.
    #[inline(always)]
    fn entry(&self, index: usize) -> (&str, &str) {
        let start = match index {
            0 => 0,
            _ => self.ends[index - 1].1 as usize,
        };
        let (key_end, value_end) = self.ends[index];
        (
            &self.text[start..key_end as usize],
            &self.text[key_end as usize..value_end as usize],
        )
    }

    /// Where `key` is, or where it would go.
    fn position(&self, key: &str) -> Result<usize, usize> {
        let (mut low, mut high) = (0, self.ends.len());
        while low < high {
            let middle = (low + high) / 2;
            match self.entry(middle).0.cmp(key) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Equal => return Ok(middle),
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Err(low)
    }

    #[inline(always)]
    pub fn get(&self, key: &str) -> Option<&str> {
        let bits = Self::bit(key);
        if self.present & bits != bits {
            return None;
        }
        self.lookup(key)
    }

    /// [`get`](Self::get) with the key's filter bits worked out beforehand.
    #[inline(always)]
    pub fn get_key(&self, key: TagKey) -> Option<&str> {
        if self.present & key.bit != key.bit {
            return None;
        }
        self.lookup(key.key)
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        // Most elements have a handful of tags: comparing lengths first, a
        // scan compares the bytes of about one key, where a search orders
        // strings at every step.
        if self.ends.len() <= 16 {
            let mut start = 0;
            for &(key_end, value_end) in &self.ends {
                let (key_end, value_end) = (key_end as usize, value_end as usize);
                if key_end - start == key.len() && &self.text[start..key_end] == key {
                    return Some(&self.text[key_end..value_end]);
                }
                start = value_end;
            }
            return None;
        }
        self.position(key).ok().map(|index| self.entry(index).1)
    }

    #[inline(always)]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Sets `key` to `value`, returning the value it had.
    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        let (key, value) = (key.as_str(), value.as_str());
        let (index, old) = match self.position(key) {
            Ok(index) => (index, Some(self.entry(index).1.to_owned())),
            Err(index) => (index, None),
        };
        // Rare (tests, and a few tags the reader adds), so rebuild.
        let mut tags = Self::default();
        for (i, (k, v)) in self.iter().enumerate() {
            if i == index {
                tags.push(key, value);
            }
            if k != key {
                tags.push(k, v);
            }
        }
        if index == self.ends.len() {
            tags.push(key, value);
        }
        // The filter only has to hold every key that is present.
        tags.present |= self.present;
        *self = tags;
        old
    }

    /// Leaves the key's bits set: the filter only has to hold every key that
    /// is present.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        let index = self.position(key).ok()?;
        let old = self.entry(index).1.to_owned();
        let mut tags = Self::default();
        for (k, v) in self.iter().filter(|(k, _)| *k != key) {
            tags.push(k, v);
        }
        tags.present |= self.present;
        *self = tags;
        Some(old)
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The tags in key order.
    pub fn iter(&self) -> TagsIter<'_> {
        TagsIter {
            tags: self,
            front: 0,
            back: self.ends.len(),
        }
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &str> + '_ {
        self.iter().map(|(key, _)| key)
    }

    /// The tags whose key starts with `prefix`, in key order.
    pub fn with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
        let start = self.position(prefix).unwrap_or_else(|index| index);
        TagsIter {
            tags: self,
            front: start,
            back: self.ends.len(),
        }
        .take_while(move |(key, _)| key.starts_with(prefix))
    }
}

/// A position in [`Tags::text`]. Tags hold far less than 4 GiB.
fn offset(position: usize) -> u32 {
    u32::try_from(position).expect("tags over 4 GiB")
}

/// The tags of a [`Tags`], in key order.
#[derive(Clone)]
pub struct TagsIter<'a> {
    tags: &'a Tags,
    front: usize,
    back: usize,
}

impl<'a> Iterator for TagsIter<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            self.front += 1;
            self.tags.entry(self.front - 1)
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}

impl DoubleEndedIterator for TagsIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            self.back -= 1;
            self.tags.entry(self.back)
        })
    }
}

impl ExactSizeIterator for TagsIter<'_> {}

/// A key with its [`Tags`] filter bits, for a key that is not a literal at
/// the lookup (one from a table), whose bits would otherwise be hashed on
/// every lookup.
#[derive(Debug, Clone, Copy)]
pub struct TagKey {
    key: &'static str,
    bit: u128,
}

impl TagKey {
    pub fn new(key: &'static str) -> Self {
        Self {
            key,
            bit: Tags::bit(key),
        }
    }

    pub fn as_str(self) -> &'static str {
        self.key
    }
}

impl std::fmt::Debug for Tags {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

impl PartialEq for Tags {
    fn eq(&self, other: &Self) -> bool {
        self.ends.len() == other.ends.len() && self.iter().eq(other.iter())
    }
}

impl std::ops::Index<&str> for Tags {
    type Output = str;
    fn index(&self, key: &str) -> &str {
        self.get(key).expect("no such tag")
    }
}

impl From<BTreeMap<String, String>> for Tags {
    fn from(map: BTreeMap<String, String>) -> Self {
        Self::from_sorted(map.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }
}

/// Collects the pairs as a map would: a repeated key keeps its last value.
impl<K: AsRef<str> + Ord, V: AsRef<str>> FromIterator<(K, V)> for Tags {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let map = iter.into_iter().collect::<BTreeMap<_, _>>();
        Self::from_sorted(map.iter().map(|(k, v)| (k.as_ref(), v.as_ref())))
    }
}

impl<K: AsRef<str> + Ord, V: AsRef<str>, const N: usize> From<[(K, V); N]> for Tags {
    fn from(pairs: [(K, V); N]) -> Self {
        pairs.into_iter().collect()
    }
}

impl<'de> serde::Deserialize<'de> for Tags {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<String, String>::deserialize(deserializer).map(Into::into)
    }
}

impl<'a> IntoIterator for &'a Tags {
    type Item = (&'a str, &'a str);
    type IntoIter = TagsIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
/// The name of a layer or an attribute: almost always one the profile spells
/// out, which is then shared rather than copied for every feature.
pub type Name = Cow<'static, str>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Node,
    Way,
    Relation,
    Supplement,
}
#[derive(Debug, Clone)]
pub struct Source {
    pub id: u64,
    pub osm_id: i64,
    pub kind: SourceKind,
    pub source_layer: Name,
    pub tags: Tags,
    pub geometry: Geometry<f64>,
    pub relations: Vec<Tags>,
}
impl Source {
    #[inline(always)]
    pub fn tag(&self, key: &str) -> &str {
        self.tags.get(key).unwrap_or("")
    }
    /// [`tag`](Self::tag) for a [`TagKey`].
    #[inline(always)]
    pub fn tag_key(&self, key: TagKey) -> &str {
        self.tags.get_key(key).unwrap_or("")
    }
    #[inline(always)]
    pub fn has(&self, key: &str) -> bool {
        self.tags.contains_key(key)
    }
    pub fn is_point(&self) -> bool {
        matches!(self.geometry, Geometry::Point(_) | Geometry::MultiPoint(_))
    }
    pub fn is_line(&self) -> bool {
        matches!(
            self.geometry,
            Geometry::LineString(_) | Geometry::MultiLineString(_)
        )
    }
    pub fn is_polygon(&self) -> bool {
        matches!(
            self.geometry,
            Geometry::Polygon(_) | Geometry::MultiPolygon(_)
        )
    }
    pub fn point(&self) -> Option<Geometry<f64>> {
        super::interior_point::point(&self.geometry).map(Geometry::Point)
    }
    pub fn line(&self) -> Option<Geometry<f64>> {
        match &self.geometry {
            Geometry::LineString(_) | Geometry::MultiLineString(_) => Some(self.geometry.clone()),
            Geometry::Polygon(p) => Some(Geometry::MultiLineString(MultiLineString(
                std::iter::once(p.exterior().clone())
                    .chain(p.interiors().iter().cloned())
                    .collect(),
            ))),
            Geometry::MultiPolygon(p) => Some(Geometry::MultiLineString(MultiLineString(
                p.0.iter()
                    .flat_map(|p| {
                        std::iter::once(p.exterior().clone()).chain(p.interiors().iter().cloned())
                    })
                    .collect(),
            ))),
            _ => None,
        }
    }
}

/// The top of a feature's zooms when the profile leaves it open, as
/// Planetiler's default `maxzoom` does: the feature reaches the archive's
/// highest zoom, whatever that is. Rendering stops at the archive's top, so a
/// zoom 14 archive gets exactly what it got when this was 14.
pub const TOP: u8 = crate::ZoomRange::LIMIT;

/// A tag read as a boolean the way Planetiler's `getBoolean` does (Imposm3's
/// `Parse.bool`): every nonempty value except `0`, `false` and `no` is true.
pub fn tag_bool(value: &str) -> bool {
    !matches!(value, "" | "0" | "false" | "no")
}

/// Sets the string attribute `key` to `value` unless `value` is empty.
pub fn set_str(f: &mut Feature, key: impl Into<Name>, value: &str) {
    if !value.is_empty() {
        f.attrs.insert(key.into(), serde_json::json!(value));
    }
}

/// The equator's length in Web Mercator meters, 2π × 6 378 137.
pub const EARTH_CIRCUMFERENCE: f64 = 40_075_016.685_578_49;

/// The thresholds of a feature from the band before it up to `max_zoom`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomBand {
    pub max_zoom: u8,
    pub min_size: f64,
    pub min_size_at_max_zoom: f64,
    pub tolerance: f64,
    pub tolerance_at_max_zoom: f64,
}

#[derive(Debug, Clone)]
pub struct Feature {
    pub id: u64,
    pub layer: Name,
    pub geometry: Geometry<f64>,
    /// Original OSM outline coordinates require reference node-store quantization.
    pub osm_outline_projection: bool,
    /// A generated OSM label is already in normalized world coordinates.
    /// Keep it there through rendering so half-grid ties survive projection.
    pub world_point: Option<Coord<f64>>,
    pub attrs: BTreeMap<Name, Value>,
    pub attr_minzoom: BTreeMap<Name, u8>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Screen pixels on a 256-pixel tile, not MVT extent units.
    pub buffer_pixels: f64,
    pub min_size: f64,
    pub min_size_at_max_zoom: f64,
    pub min_size_source_geometry: Option<Geometry<f64>>,
    pub tolerance: f64,
    pub tolerance_at_max_zoom: f64,
    /// Sizes and tolerances that change with zoom, each up to its `max_zoom`,
    /// in place of the four above; empty where those hold at every zoom. A
    /// feature with bands stands for one feature per band that is otherwise
    /// the same, but its geometry is prepared once.
    pub zoom_bands: Cow<'static, [ZoomBand]>,
    pub sort_key: i64,
    pub grid_size: f64,
    pub grid_limit: usize,
    pub grid_max_zoom: u8,
    pub grid_limits_by_zoom: Vec<(u8, usize)>,
    pub rank: bool,
}
impl Feature {
    /// The minimum size and the tolerance at zoom `z` of an archive that ends
    /// at `top`.
    pub fn thresholds(&self, z: u8, top: u8) -> (f64, f64) {
        let (size, size_at_top, tolerance, tolerance_at_top) = self
            .zoom_bands
            .iter()
            .find(|band| z <= band.max_zoom)
            .map_or(
                (
                    self.min_size,
                    self.min_size_at_max_zoom,
                    self.tolerance,
                    self.tolerance_at_max_zoom,
                ),
                |b| {
                    (
                        b.min_size,
                        b.min_size_at_max_zoom,
                        b.tolerance,
                        b.tolerance_at_max_zoom,
                    )
                },
            );
        if z == top {
            (size_at_top, tolerance_at_top)
        } else {
            (size, tolerance)
        }
    }

    /// The zooms of each feature this one stands for: its bands', or its own.
    pub fn zoom_ranges(&self) -> impl Iterator<Item = (u8, u8)> + '_ {
        let mut from = self.min_zoom;
        let bands = self.zoom_bands.iter().map(move |band| {
            let range = (from, band.max_zoom.min(self.max_zoom));
            from = band.max_zoom.saturating_add(1);
            range
        });
        let whole = self.zoom_bands.is_empty();
        bands.chain(whole.then_some((self.min_zoom, self.max_zoom)))
    }

    pub fn new_world_point(
        source: &Source,
        layer: impl Into<Name>,
        world: Coord<f64>,
        min_zoom: u8,
        max_zoom: u8,
    ) -> Self {
        let geometry = Geometry::Point(super::interior_point::world_to_latlon(world));
        let mut feature = Self::new(source, layer, geometry, min_zoom, max_zoom);
        feature.world_point = Some(world);
        feature
    }

    /// Construct a feature from original source vertices (or extracted rings).
    /// Do not use for generated label points or supplemental lake centerlines.
    pub fn new_original_geometry(
        source: &Source,
        layer: impl Into<Name>,
        geometry: Geometry<f64>,
        min_zoom: u8,
        max_zoom: u8,
    ) -> Self {
        let quantized = matches!(source.kind, SourceKind::Way | SourceKind::Relation)
            && matches!(
                &geometry,
                Geometry::LineString(_)
                    | Geometry::MultiLineString(_)
                    | Geometry::Polygon(_)
                    | Geometry::MultiPolygon(_)
            );
        let mut feature = Self::new(source, layer, geometry, min_zoom, max_zoom);
        feature.osm_outline_projection = quantized;
        feature
    }

    pub fn new(
        source: &Source,
        layer: impl Into<Name>,
        geometry: Geometry<f64>,
        min_zoom: u8,
        max_zoom: u8,
    ) -> Self {
        Self {
            id: source.id,
            layer: layer.into(),
            geometry,
            osm_outline_projection: false,
            world_point: None,
            attrs: BTreeMap::new(),
            attr_minzoom: BTreeMap::new(),
            min_zoom,
            max_zoom,
            buffer_pixels: 4.0,
            min_size: 1.0,
            min_size_at_max_zoom: 0.0625,
            min_size_source_geometry: None,
            tolerance: 0.1,
            tolerance_at_max_zoom: 0.0625,
            zoom_bands: Cow::Borrowed(&[]),
            sort_key: 0,
            grid_size: 0.0,
            grid_limit: 0,
            grid_max_zoom: 14,
            grid_limits_by_zoom: vec![],
            rank: false,
        }
    }
}

/// Pinned Planetiler `Parse.meters` for a string tag. It searches rather than
/// matching the whole tag, so a decimal comma is not a decimal separator:
/// "2,5" finds the trailing "5". Do not replace this with locale
/// normalization.
pub fn java_meters(tag: &str) -> Option<f64> {
    static DISTANCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(?P<value>-?[0-9.]+)\s*((?P<mi>mi)|(?P<m>m|$)|(?P<km>km|kilom)|(?P<ft>ft|')|(?P<inch>in|")|(?P<nmi>nmi|international nautical mile|nautical))"#).unwrap()
    });
    // Every match starts with a digit or a point; most tags are empty.
    if !tag.bytes().any(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let mut matches = DISTANCE.captures_iter(tag);
    let first = matches.next()?;
    let mut value = first.name("value")?.as_str().parse::<f64>().ok()?;
    if first.name("m").is_some() {
        // Already meters (including a unitless number at the end of the tag).
    } else if first.name("km").is_some() {
        value *= 1000.0;
    } else if first.name("mi").is_some() {
        value *= 1609.344;
    } else if first.name("nmi").is_some() {
        value *= 1852.0;
    } else if first.name("ft").is_some() {
        value *= 12.0 * 0.0254;
        if let Some(inches) = matches.next().filter(|m| m.name("inch").is_some()) {
            value += inches.name("value")?.as_str().parse::<f64>().ok()? * 0.0254;
        }
    } else if first.name("inch").is_some() {
        value *= 0.0254;
    } else {
        return None;
    }
    Some(value)
}

/// Java `Double.parseDouble`: surrounding control characters and spaces are
/// ignored and a trailing `d` or `f` type suffix is allowed. Hexadecimal
/// literals, which Java also accepts, are not.
fn java_parse_double(tag: &str) -> Option<f64> {
    let tag = tag.trim_matches(|c: char| c <= ' ');
    let (negative, body) = match tag.as_bytes().first() {
        Some(b'-') => (true, &tag[1..]),
        Some(b'+') => (false, &tag[1..]),
        _ => (false, tag),
    };
    let value = match body {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        _ => {
            let body = body.strip_suffix(['d', 'D', 'f', 'F']).unwrap_or(body);
            let bytes = body.as_bytes();
            let digits = |mut i: usize| {
                while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                i
            };
            let mut i = digits(0);
            let mut mantissa = i;
            if bytes.get(i) == Some(&b'.') {
                let end = digits(i + 1);
                mantissa += end - i - 1;
                i = end;
            }
            if mantissa == 0 {
                return None;
            }
            if matches!(bytes.get(i), Some(b'e' | b'E')) {
                i += 1;
                if matches!(bytes.get(i), Some(b'+' | b'-')) {
                    i += 1;
                }
                let end = digits(i);
                if end == i {
                    return None;
                }
                i = end;
            }
            if i != bytes.len() {
                return None;
            }
            body.parse::<f64>().ok()?
        }
    };
    Some(if negative { -value } else { value })
}

pub fn parse_number(value: &str) -> Option<f64> {
    value
        .trim()
        .replace(',', ".")
        .trim_end_matches(" m")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}
/// Pinned Planetiler `Parse.parseLongOrNull` numeric-prefix fallback for OSM
/// level/layer tags. The direct integer case remains exact; decimal and
/// grouping cases follow Locale.ROOT NumberFormat's observed prefix policy.
pub fn parse_profile_long(raw: &str) -> Option<i64> {
    if raw.is_empty() {
        return None;
    }
    if let Ok(value) = raw.parse::<i64>() {
        return Some(value);
    }
    if raw.starts_with("NaN") {
        return Some(0);
    }
    number_format_prefix(raw)?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v as i64)
}

/// Pinned Planetiler `Parse.parseDoubleOrNull`: `Double.parseDouble`, then
/// the same Locale.ROOT `NumberFormat` prefix fallback as
/// [`parse_profile_long`]. A decimal comma is a grouping separator there, so
/// "0,5" is 5.
pub fn parse_profile_double(raw: &str) -> Option<f64> {
    if let Some(value) = java_parse_double(raw) {
        return Some(value);
    }
    if raw.starts_with("NaN") {
        return Some(f64::NAN);
    }
    number_format_prefix(raw)?.parse::<f64>().ok()
}

/// The numeric prefix Locale.ROOT `NumberFormat.parse` reads from `raw`, as
/// Rust float syntax, or `None` when it reads no digit.
fn number_format_prefix(raw: &str) -> Option<String> {
    // Locale.ROOT NumberFormat does not accept a leading plus sign, although
    // Long.parseLong and Double.parseDouble do.
    if raw.starts_with('+') {
        return None;
    }
    let mut prefix = String::new();
    let mut decimal = false;
    let mut digit = false;
    for (i, c) in raw.chars().enumerate() {
        match c {
            '-' if i == 0 => prefix.push(c),
            '0'..='9' => {
                prefix.push(c);
                digit = true;
            }
            ',' if !decimal => {} // Locale.ROOT grouping separator.
            '.' if !decimal => {
                prefix.push(c);
                decimal = true;
            }
            'E' if digit => {
                let rest = &raw[i + 1..];
                let exponent = rest.strip_prefix('-').unwrap_or(rest);
                let count = exponent.bytes().take_while(u8::is_ascii_digit).count();
                if count > 0 {
                    prefix.push('E');
                    if rest.starts_with('-') {
                        prefix.push('-');
                    }
                    prefix.push_str(&exponent[..count]);
                }
                break;
            }
            _ => break,
        }
    }
    digit.then_some(prefix)
}
pub fn add_names(source: &Source, feature: &mut Feature) {
    super::labels::add_profile_names(source, feature);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks every way of reading `tags` against the map it should hold.
    fn assert_holds(tags: &Tags, map: &BTreeMap<String, String>, keys: &[String]) {
        for key in keys {
            assert_eq!(tags.get(key), map.get(key).map(String::as_str), "{key:?}");
            assert_eq!(tags.contains_key(key), map.contains_key(key), "{key:?}");
        }
        assert_eq!(tags.len(), map.len());
        assert_eq!(tags.is_empty(), map.is_empty());
        assert!(
            tags.iter()
                .eq(map.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        );
        assert!(
            tags.iter()
                .rev()
                .eq(map.iter().rev().map(|(k, v)| (k.as_str(), v.as_str())))
        );
        for prefix in ["", "k", "k1", "name:", "name:7", "x", "zzz"] {
            assert!(
                tags.with_prefix(prefix).eq(map
                    .iter()
                    .filter(|(k, _)| k.starts_with(prefix))
                    .map(|(k, v)| (k.as_str(), v.as_str()))),
                "{prefix:?}"
            );
        }
    }

    #[test]
    fn tags_answer_like_the_map_they_hold() {
        // Enough keys that many share filter bits, with the shapes the hash
        // looks at (length, first, middle and last byte) all varied.
        let keys: Vec<String> = (0..400)
            .map(|i| match i % 4 {
                0 => format!("k{i}"),
                1 => format!("name:{}", i * 7),
                2 => "x".repeat(i % 37),
                _ => format!("{i}:lanes:forward"),
            })
            .collect();
        // Small sets are scanned and large ones searched; check both sides
        // of the cut and the empty set.
        for count in [0, 1, 2, 5, 15, 16, 17, 40, 400] {
            let mut map = BTreeMap::new();
            let mut inserted = Tags::new();
            for (i, key) in keys
                .iter()
                .enumerate()
                .take(count)
                .filter(|(i, _)| i % 3 != 0)
            {
                assert_eq!(
                    inserted.insert(key.clone(), i.to_string()),
                    map.insert(key.clone(), i.to_string())
                );
            }
            let converted = Tags::from(map.clone());
            let collected: Tags = map.clone().into_iter().collect();
            let sorted = Tags::from_sorted(map.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            for tags in [&inserted, &converted, &collected, &sorted] {
                assert_holds(tags, &map, &keys);
            }
            assert_eq!(inserted, converted);

            let mut changed = inserted.clone();
            for key in keys.iter().take(count).step_by(5) {
                assert_eq!(
                    changed.insert(key.clone(), "new".into()),
                    map.insert(key.clone(), "new".into())
                );
            }
            assert_holds(&changed, &map, &keys);
            for key in keys.iter().step_by(2) {
                assert_eq!(changed.remove(key), map.remove(key), "{key:?}");
            }
            assert_holds(&changed, &map, &keys);
            assert_eq!(changed, Tags::from(map));
        }
    }

    #[test]
    fn tags_collect_like_a_map() {
        // A repeated key keeps its last value, as collecting into a map does.
        let tags: Tags = [("b", "1"), ("a", "2"), ("b", "3")].into();
        assert!(tags.iter().eq([("a", "2"), ("b", "3")]));
        assert_eq!(&tags["b"], "3");
        let key = TagKey::new("a");
        assert_eq!(key.as_str(), "a");
        assert_eq!(tags.get_key(key), Some("2"));
        assert_eq!(tags.get_key(TagKey::new("c")), None);
        assert_eq!(format!("{tags:?}"), r#"{"a": "2", "b": "3"}"#);
    }

    #[test]
    fn parse_profile_double_matches_planetiler() {
        // Expected values printed by Planetiler 0.10.2's Parse.parseDoubleOrNull.
        for (raw, expected) in [
            ("2", 2.0),
            (" 2.5\t", 2.5),
            ("+.5", 0.5),
            ("1.", 1.0),
            ("-1e2", -100.0),
            ("3d", 3.0),
            ("4.5F", 4.5),
            ("Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("0,5", 5.0),
            ("1e", 1.0),
            ("1.5m", 1.5),
            ("1 2", 1.0),
            ("1dd", 1.0),
            ("1d", 1.0),
        ] {
            assert_eq!(parse_profile_double(raw), Some(expected), "{raw}");
        }
        for raw in ["NaN", "NaNd"] {
            assert!(parse_profile_double(raw).unwrap().is_nan(), "{raw}");
        }
        for raw in ["", ".", "e5", "inf", "nan", "infinity", "x"] {
            assert_eq!(parse_profile_double(raw), None, "{raw}");
        }
    }

    #[test]
    fn java_meters_searches_like_parse_meters() {
        // Expected values printed by Planetiler 0.10.2's Parse.meters.
        assert_eq!(java_meters("2,5"), Some(5.0));
        assert_eq!(java_meters("12m"), Some(12.0));
        assert_eq!(java_meters("1.2 km"), Some(1200.0));
        assert_eq!(java_meters("10 ft"), Some(10.0 * (12.0 * 0.0254)));
        assert_eq!(
            java_meters("5'6\""),
            Some(5.0 * (12.0 * 0.0254) + 6.0 * 0.0254)
        );
        assert_eq!(java_meters("12 xyz"), None);
        assert_eq!(java_meters("241..4"), None);
    }
}
