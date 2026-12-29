//! Compact, lossless encoding of a spilled `Record`.
//!
//! The sort key (tile, layer, sort key, id) travels in the frame header, so the
//! payload holds only the rest: fixed fields, tile-local geometry as zigzag
//! varint deltas, and attributes whose keys are one-byte ids from a static
//! table. Ids never reach the output: they decode back to the exact strings,
//! and keys outside the table are stored verbatim.
//!
//! Run files hold a payload split by kind into streams (`split_payload`). The
//! compiler encodes records straight into those parts (`encode_split`) and
//! decodes them from the parts (`decode_split`); the payload as one buffer
//! (`encode_payload`, `join_payload`) is what the parts are defined by, and
//! what the merge cache's keys hash.
use super::{
    render::Record,
    store::{AttrKey, AttrMap, AttrValue},
};
use crate::tile_geometry::{TileGeometry, TilePoint, TileRingGroup};

/// The OMT layer names in byte order, so an index orders like its name.
pub(super) const LAYER_NAMES: [&str; 16] = [
    "aerodrome_label",
    "aeroway",
    "boundary",
    "building",
    "housenumber",
    "landcover",
    "landuse",
    "mountain_peak",
    "park",
    "place",
    "poi",
    "transportation",
    "transportation_name",
    "water",
    "water_name",
    "waterway",
];

#[test]
fn layer_names_are_the_sorted_schema_layers() {
    let mut layers = super::LAYERS;
    layers.sort_unstable();
    assert_eq!(LAYER_NAMES, layers);
}

pub(super) fn layer_id(name: &str) -> Option<u8> {
    static INDEX: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, u8>> =
        std::sync::LazyLock::new(|| {
            LAYER_NAMES
                .iter()
                .enumerate()
                .map(|(id, name)| (*name, id as u8))
                .collect()
        });
    INDEX.get(name).copied()
}

/// The position of `key` in `ATTR_KEYS`, as `ATTR_KEYS.binary_search` finds
/// it: one hash and one comparison instead of a search of comparisons, which
/// every attribute of every record goes through.
pub(super) fn attr_key_index(key: &str) -> Option<usize> {
    static INDEX: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, u8>> =
        std::sync::LazyLock::new(|| {
            ATTR_KEYS
                .iter()
                .enumerate()
                .map(|(index, key)| (*key, index as u8))
                .collect()
        });
    INDEX.get(key).map(|&index| usize::from(index))
}

// Every attribute name the profile can produce, in byte order (at most 254).
// A missing name only costs bytes.
pub(super) const ATTR_KEYS: [&str; 153] = [
    "__agg_stop_key",
    "__agg_stop_order",
    "__housenumber_has_name",
    "__housenumber_partition",
    "__university_min_size",
    "_numpoints",
    "access",
    "admin_level",
    "agg_stop",
    "bicycle",
    "brunnel",
    "capital",
    "class",
    "colour",
    "customary_ft",
    "disputed",
    "ele",
    "ele_ft",
    "expressway",
    "foot",
    "hide_3d",
    "horse",
    "housenumber",
    "iata",
    "icao",
    "id",
    "indoor",
    "intermittent",
    "layer",
    "level",
    "maritime",
    "mtb_scale",
    "name",
    "name:af",
    "name:am",
    "name:ar",
    "name:az",
    "name:be",
    "name:bg",
    "name:bn",
    "name:br",
    "name:bs",
    "name:ca",
    "name:co",
    "name:cs",
    "name:cy",
    "name:da",
    "name:de",
    "name:el",
    "name:en",
    "name:eo",
    "name:es",
    "name:et",
    "name:eu",
    "name:fa",
    "name:fi",
    "name:fr",
    "name:fy",
    "name:ga",
    "name:gd",
    "name:he",
    "name:hi",
    "name:hr",
    "name:hu",
    "name:hy",
    "name:id",
    "name:is",
    "name:it",
    "name:ja",
    "name:ja-Hira",
    "name:ja-Latn",
    "name:ka",
    "name:kk",
    "name:kn",
    "name:ko",
    "name:ko-Latn",
    "name:ku",
    "name:la",
    "name:latin",
    "name:lb",
    "name:lt",
    "name:lv",
    "name:mk",
    "name:ml",
    "name:mt",
    "name:nl",
    "name:no",
    "name:nonlatin",
    "name:oc",
    "name:pa",
    "name:pl",
    "name:pnb",
    "name:pt",
    "name:rm",
    "name:ro",
    "name:ru",
    "name:sk",
    "name:sl",
    "name:sq",
    "name:sr",
    "name:sr-Latn",
    "name:sv",
    "name:ta",
    "name:te",
    "name:th",
    "name:tok",
    "name:tr",
    "name:uk",
    "name:ur",
    "name:vi",
    "name:zh",
    "name:zh-Hans",
    "name:zh-Hant",
    "name_de",
    "name_en",
    "name_int",
    "network",
    "official",
    "oneway",
    "ramp",
    "rank",
    "ref",
    "ref_length",
    "render_height",
    "render_min_height",
    "route_1_colour",
    "route_1_name",
    "route_1_network",
    "route_1_ref",
    "route_2_colour",
    "route_2_name",
    "route_2_network",
    "route_2_ref",
    "route_3_colour",
    "route_3_name",
    "route_3_network",
    "route_3_ref",
    "route_4_colour",
    "route_4_name",
    "route_4_network",
    "route_4_ref",
    "route_5_colour",
    "route_5_name",
    "route_5_network",
    "route_5_ref",
    "route_6_colour",
    "route_6_name",
    "route_6_network",
    "route_6_ref",
    "service",
    "subclass",
    "surface",
    "toll",
];
/// Introduces a key stored as length-prefixed UTF-8; table ids are index + 1.
const KEY_VERBATIM: u8 = 0;

const GEOMETRY_POINT: u8 = 1;
const GEOMETRY_LINE: u8 = 2;
const GEOMETRY_POLYGON: u8 = 3;
const GEOMETRY_FILLED: u8 = 4;

const VALUE_STRING: u8 = 0;
const VALUE_INT: u8 = 1;
const VALUE_UINT: u8 = 2;
const VALUE_DOUBLE: u8 = 3;
const VALUE_FALSE: u8 = 4;
const VALUE_TRUE: u8 = 5;
const VALUE_REPEAT: u8 = 6;
const REPEAT_WINDOW: usize = 8;
const MIN_REPEAT_BYTES: usize = 3;

const FLAG_RANK: u8 = 1;
const FLAG_GRID_CELL: u8 = 2;
const FLAG_GRID_SIZE: u8 = 4;

pub(super) fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

/// Writes `value` as a little-endian base-128 varint; returns its length.
pub(super) fn encode_varint(mut value: u64, bytes: &mut [u8; 10]) -> usize {
    let mut len = 0;
    while value >= 0x80 {
        bytes[len] = value as u8 | 0x80;
        value >>= 7;
        len += 1;
    }
    bytes[len] = value as u8;
    len + 1
}

#[inline]
pub(super) fn put_varint(out: &mut Vec<u8>, value: u64) {
    if value < 0x80 {
        out.push(value as u8);
        return;
    }
    if value < 0x4000 {
        out.extend_from_slice(&[value as u8 | 0x80, (value >> 7) as u8]);
        return;
    }
    let mut bytes = [0; 10];
    let len = encode_varint(value, &mut bytes);
    out.extend_from_slice(&bytes[..len]);
}

/// Appends `part` to `out`, without a call for the short parts most are.
#[inline]
pub(super) fn put_part(out: &mut Vec<u8>, part: &[u8]) {
    const SHORT: usize = 16;
    let len = part.len();
    if len > SHORT {
        out.extend_from_slice(part);
        return;
    }
    // A copy of a fixed length, of which the part's is kept.
    let mut bytes = [0u8; SHORT];
    if len >= 8 {
        bytes[..8].copy_from_slice(&part[..8]);
        bytes[len - 8..len].copy_from_slice(&part[len - 8..]);
    } else if len >= 4 {
        bytes[..4].copy_from_slice(&part[..4]);
        bytes[len - 4..len].copy_from_slice(&part[len - 4..]);
    } else {
        for (byte, &value) in bytes.iter_mut().zip(part) {
            *byte = value;
        }
    }
    let end = out.len() + len;
    out.extend_from_slice(&bytes);
    out.truncate(end);
}

#[inline]
pub(super) fn put_zigzag(out: &mut Vec<u8>, value: i64) {
    put_varint(out, zigzag(value));
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

/// The value of a varint of two bytes.
#[inline]
fn two(first: u8, second: u8) -> u32 {
    u32::from(first & 0x7f) | u32::from(second) << 7
}

#[derive(Clone)]
pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn u8(&mut self) -> Result<u8, String> {
        let (&first, rest) = self.0.split_first().ok_or("Truncated OMT record")?;
        self.0 = rest;
        Ok(first)
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if len > self.0.len() {
            return Err("Truncated OMT record".into());
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    #[inline]
    pub(super) fn varint(&mut self) -> Result<u64, String> {
        // Most varints are one or two bytes.
        match *self.0 {
            [first, ref rest @ ..] if first < 0x80 => {
                self.0 = rest;
                return Ok(u64::from(first));
            }
            [first, second, ref rest @ ..] if second < 0x80 => {
                self.0 = rest;
                return Ok(u64::from(first & 0x7f) | u64::from(second) << 7);
            }
            _ => {}
        }
        self.varint_slow()
    }

    fn varint_slow(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                break;
            }
            value |= bits << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err("Invalid OMT record varint".into())
    }

    pub(super) fn zigzag(&mut self) -> Result<i64, String> {
        self.varint().map(unzigzag)
    }

    /// Reads a varint and appends it to `out` as `put_varint` would: its own
    /// bytes when they are already the shortest form.
    #[inline]
    fn copy_varint(&mut self, out: &mut Vec<u8>) -> Result<u64, String> {
        // One byte is its own shortest form.
        if let [first, rest @ ..] = self.0
            && *first < 0x80
        {
            out.push(*first);
            self.0 = rest;
            return Ok(u64::from(*first));
        }
        let before = self.0;
        let value = self.varint()?;
        let used = before.len() - self.0.len();
        let shortest = (64 - (value | 1).leading_zeros() as usize).div_ceil(7);
        if used == shortest {
            out.extend_from_slice(&before[..used]);
        } else {
            put_varint(out, value);
        }
        Ok(value)
    }

    pub(super) fn str(&mut self) -> Result<&'a str, String> {
        let len = self.length()?;
        std::str::from_utf8(self.take(len)?).map_err(|e| e.to_string())
    }

    /// A length or element count. Every element takes at least one byte, so a
    /// count beyond the remaining bytes is corrupt, however large.
    pub(super) fn length(&mut self) -> Result<usize, String> {
        usize::try_from(self.varint()?)
            .ok()
            .filter(|&len| len <= self.0.len())
            .ok_or_else(|| "Truncated OMT record".into())
    }

    /// The bytes not read yet.
    pub(super) fn remaining(&self) -> usize {
        self.0.len()
    }

    fn coordinate(&mut self, previous: i32) -> Result<i32, String> {
        i64::from(previous)
            .checked_add(self.zigzag()?)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| "OMT record coordinate out of range".into())
    }

    /// Reads `count` points onto `points`, each two zigzag deltas from the
    /// one before, the first from `previous`, which ends at the last.
    fn points(
        &mut self,
        count: usize,
        previous: &mut TilePoint,
        points: &mut Vec<TilePoint>,
    ) -> Result<(), String> {
        // Deltas of up to two bytes, which nearly all are, while four bytes
        // are left to read; the rest one by one.
        let mut left = count;
        while left > 0 {
            let &[a, b, c, d, ..] = self.0 else { break };
            // The point's bytes, by whether each delta goes on for a second.
            let (x, y, used) = match (a < 0x80, b < 0x80, c < 0x80) {
                (true, true, _) => (u32::from(a), u32::from(b), 2),
                (true, false, true) => (u32::from(a), two(b, c), 3),
                (false, true, true) => (two(a, b), u32::from(c), 3),
                (false, true, false) if d < 0x80 => (two(a, b), two(c, d), 4),
                _ => {
                    let x = self.coordinate(previous.x)?;
                    *previous = TilePoint::new(x, self.coordinate(previous.y)?);
                    points.push(*previous);
                    left -= 1;
                    continue;
                }
            };
            let step = |value: u32| (value >> 1) as i32 ^ -((value & 1) as i32);
            let (Some(x), Some(y)) = (
                previous.x.checked_add(step(x)),
                previous.y.checked_add(step(y)),
            ) else {
                return Err("OMT record coordinate out of range".into());
            };
            self.0 = &self.0[used..];
            *previous = TilePoint::new(x, y);
            points.push(*previous);
            left -= 1;
        }
        for _ in 0..left {
            let x = self.coordinate(previous.x)?;
            *previous = TilePoint::new(x, self.coordinate(previous.y)?);
            points.push(*previous);
        }
        Ok(())
    }

    /// Skips `count` varints.
    fn skip_varints(&mut self, count: usize) -> Result<(), String> {
        let mut left = count;
        let mut at = 0;
        let bytes = self.0;
        while left > 0 {
            // Eight bytes at a time: each byte below 0x80 ends a varint.
            if let Some(chunk) = bytes.get(at..at + 8) {
                let word = u64::from_le_bytes(chunk.try_into().unwrap());
                let ends = (!word & 0x8080_8080_8080_8080).count_ones() as usize;
                // Taken whole only when it ends no varint past the last one.
                if ends < left || (ends == left && chunk[7] < 0x80) {
                    left -= ends;
                    at += 8;
                    continue;
                }
            }
            let byte = *bytes.get(at).ok_or("Truncated OMT record")?;
            at += 1;
            if byte < 0x80 {
                left -= 1;
            }
        }
        self.0 = &bytes[at..];
        Ok(())
    }
}

/// Where an encoder writes a payload: one buffer for the payload as a frame
/// holds it (`Joined`), or the stream parts `split_payload` would make of it
/// (`Split`), written directly so that nothing is split later.
trait Sink {
    /// Whether rings are written as `split_payload` writes them: without a
    /// closing point equal to the first, and with a count that says so.
    const SPLIT: bool;
    fn part(&mut self, stream: usize) -> &mut Vec<u8>;
}

#[cfg(test)]
struct Joined<'a>(&'a mut Vec<u8>);
#[cfg(test)]
impl Sink for Joined<'_> {
    const SPLIT: bool = false;
    #[inline]
    fn part(&mut self, _: usize) -> &mut Vec<u8> {
        self.0
    }
}

/// The parts of payloads in their streams, as `split_payload` writes them.
#[cfg(test)]
pub(super) type Parts = [Vec<u8>; PAYLOAD_STREAMS];

#[cfg(test)]
struct Split<'a>(&'a mut Parts);
#[cfg(test)]
impl Sink for Split<'_> {
    const SPLIT: bool = true;
    #[inline]
    fn part(&mut self, stream: usize) -> &mut Vec<u8> {
        &mut self.0[stream]
    }
}

#[cfg(test)]
pub(super) fn encode_payload(record: &Record, out: &mut Vec<u8>) {
    put_head(&mut Joined(out), record);
    put_attrs(&mut Joined(out), &record.attrs);
}

/// Appends the parts of `record`'s payload to `parts`, as `split_payload`
/// would split `encode_payload`'s output.
#[cfg(test)]
pub(super) fn encode_split(record: &Record, parts: &mut Parts) {
    put_head(&mut Split(parts), record);
    put_attrs(&mut Split(parts), &record.attrs);
}

/// The parts of one payload but for its attributes and coordinates.
#[derive(Default)]
pub(super) struct HeadParts {
    pub meta: Vec<u8>,
    pub counts: Vec<u8>,
}

/// `HeadParts`, and where the coordinates go.
struct Head<'a>(&'a mut HeadParts, &'a mut Vec<u8>);
impl Sink for Head<'_> {
    const SPLIT: bool = true;
    #[inline]
    fn part(&mut self, stream: usize) -> &mut Vec<u8> {
        match stream {
            META => &mut self.0.meta,
            COUNTS => &mut self.0.counts,
            COORDS => self.1,
            _ => unreachable!("a head writes no attributes"),
        }
    }
}

/// `encode_split` up to the attributes, which `encode_split_attrs` writes
/// and which come last. The coordinates, most of a record, are appended to
/// `coords`; `head` is overwritten.
pub(super) fn encode_split_head(record: &Record, head: &mut HeadParts, coords: &mut Vec<u8>) {
    head.meta.clear();
    head.counts.clear();
    put_head(&mut Head(head, coords), record);
}

/// At least the bytes `encode_split_head` writes for `record`.
pub(super) fn head_bytes_bound(record: &Record) -> usize {
    // Paths and points; a count takes at most ten bytes, and each path has
    // at most two (a group's count of holes goes with its exterior).
    let (paths, points) = match &record.geometry {
        TileGeometry::Point(points) => (1, points.len()),
        TileGeometry::Line { paths, .. } => (paths.len(), paths.iter().map(Vec::len).sum()),
        TileGeometry::Polygon(groups) => groups.iter().fold((0, 0), |(paths, points), group| {
            let holes = group.holes.iter().map(Vec::len).sum::<usize>();
            (
                paths + 1 + group.holes.len(),
                points + group.exterior.len() + holes,
            )
        }),
        TileGeometry::FilledPolygon { .. } => (0, 0),
    };
    // The rest is a few small fields and one count.
    64 + 20 * paths + MAX_POINT_BYTES * points
}

/// An attribute's name: its place in `ATTR_KEYS`, or itself.
pub(super) enum FieldKey<'a> {
    Known(usize),
    Named(&'a str),
}

/// A record's attributes as parts: those of the attribute keys and the
/// attribute values streams. Records that share their attributes share
/// these.
#[derive(Default)]
pub(super) struct AttrParts {
    pub keys: Vec<u8>,
    pub values: Vec<u8>,
    /// Raised by `clear`, so that who keeps a copy knows it by its version.
    version: u64,
}

impl AttrParts {
    pub(super) fn clear(&mut self) {
        self.keys.clear();
        self.values.clear();
        self.version += 1;
    }
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    /// The attributes' names and kinds, as the archive's metadata has them.
    pub(super) fn fields(&self) -> impl Iterator<Item = (FieldKey<'_>, &'static str)> {
        let mut keys = Reader::new(&self.keys);
        let count = keys.varint().unwrap_or(0);
        (0..count).map_while(move |_| {
            let key = match keys.u8().ok()? {
                KEY_VERBATIM => FieldKey::Named(keys.str().ok()?),
                index => FieldKey::Known(usize::from(index) - 1),
            };
            let kind = match keys.u8().ok()? {
                VALUE_STRING | VALUE_REPEAT => "String",
                VALUE_FALSE | VALUE_TRUE => "Boolean",
                _ => "Number",
            };
            Some((key, kind))
        })
    }
}

impl Sink for AttrParts {
    const SPLIT: bool = true;
    #[inline]
    fn part(&mut self, stream: usize) -> &mut Vec<u8> {
        match stream {
            ATTR_KEYS_STREAM => &mut self.keys,
            ATTR_VALUES => &mut self.values,
            _ => unreachable!("attributes write only their own streams"),
        }
    }
}

/// Encodes `attrs` as the parts `encode_split` ends with.
pub(super) fn encode_split_attrs(attrs: &AttrMap, out: &mut AttrParts) {
    put_attrs(out, attrs);
}

fn put_head<S: Sink>(sink: &mut S, record: &Record) {
    let out = sink.part(META);
    out.push(record.zoom);
    let grid_size = record.grid_size.to_bits();
    out.push(
        if record.rank { FLAG_RANK } else { 0 }
            | if record.grid_cell.is_some() {
                FLAG_GRID_CELL
            } else {
                0
            }
            | if grid_size != 0 { FLAG_GRID_SIZE } else { 0 },
    );
    if grid_size != 0 {
        out.extend_from_slice(&grid_size.to_le_bytes());
    }
    if let Some((x, y)) = record.grid_cell {
        put_zigzag(out, x.into());
        put_zigzag(out, y.into());
    }
    put_varint(out, record.grid_limit as u64);
    put_geometry(sink, &record.geometry);
}

/// The points `put_path` appends at once.
const POINTS_AT_ONCE: usize = 16;
/// The most a point takes: two zigzag deltas of 33 bits.
const MAX_POINT_BYTES: usize = 10;

/// Writes a path's count and points. A ring of a split payload leaves out a
/// last point equal to its first, and its count says whether it did.
fn put_path<S: Sink>(sink: &mut S, previous: &mut TilePoint, points: &[TilePoint], ring: bool) {
    let mut stored = points;
    if S::SPLIT && ring {
        let closed = points.len() >= 2 && points.first() == points.last();
        if closed {
            stored = &points[..points.len() - 1];
        }
        put_varint(
            sink.part(COUNTS),
            (points.len() as u64) << 1 | u64::from(closed),
        );
    } else {
        put_varint(sink.part(COUNTS), points.len() as u64);
    }
    let out = sink.part(COORDS);
    // Gathered a few points at a time, which appends once for each lot.
    for points in stored.chunks(POINTS_AT_ONCE) {
        let mut bytes = [0u8; POINTS_AT_ONCE * MAX_POINT_BYTES];
        let mut len = 0;
        for point in points {
            for (value, previous) in [(point.x, previous.x), (point.y, previous.y)] {
                let mut delta = zigzag(i64::from(value) - i64::from(previous));
                while delta >= 0x80 {
                    bytes[len] = delta as u8 | 0x80;
                    delta >>= 7;
                    len += 1;
                }
                bytes[len] = delta as u8;
                len += 1;
            }
            *previous = *point;
        }
        out.extend_from_slice(&bytes[..len]);
    }
    // The next path's deltas start from the last point, kept or not.
    if let Some(last) = points.last() {
        *previous = *last;
    }
}

// Deltas run on through every path of a tile geometry: its paths are close.
fn put_geometry<S: Sink>(sink: &mut S, geometry: &TileGeometry) {
    let mut previous = TilePoint::default();
    match geometry {
        TileGeometry::Point(points) => {
            sink.part(META).push(GEOMETRY_POINT);
            put_path(sink, &mut previous, points, false);
        }
        TileGeometry::Line { scale_exp, paths } => {
            sink.part(META)
                .extend_from_slice(&[GEOMETRY_LINE, *scale_exp]);
            put_varint(sink.part(COUNTS), paths.len() as u64);
            for path in paths {
                put_path(sink, &mut previous, path, false);
            }
        }
        TileGeometry::Polygon(groups) => {
            sink.part(META).push(GEOMETRY_POLYGON);
            put_varint(sink.part(COUNTS), groups.len() as u64);
            for group in groups {
                put_path(sink, &mut previous, &group.exterior, true);
                put_varint(sink.part(COUNTS), group.holes.len() as u64);
                for hole in &group.holes {
                    put_path(sink, &mut previous, hole, true);
                }
            }
        }
        TileGeometry::FilledPolygon { buffer_pixels } => {
            let out = sink.part(META);
            out.push(GEOMETRY_FILLED);
            put_zigzag(out, (*buffer_pixels).into());
        }
    }
}

// The name variants of a feature (`name`, `name:latin`, `name_en`, ...) mostly
// share one value, so a string equal to one of the last few string values of
// the record is stored as the distance back to it.
fn put_attrs<S: Sink>(sink: &mut S, attrs: &AttrMap) {
    put_varint(sink.part(ATTR_KEYS_STREAM), attrs.len() as u64);
    let mut recent = [""; REPEAT_WINDOW];
    let mut strings = 0;
    for (key, value) in attrs {
        let keys = sink.part(ATTR_KEYS_STREAM);
        match attr_key_index(key) {
            Some(index) => keys.push(index as u8 + 1),
            None => {
                keys.push(KEY_VERBATIM);
                put_str(keys, key);
            }
        }
        match value {
            AttrValue::String(value) => {
                let back = (value.len() >= MIN_REPEAT_BYTES)
                    .then(|| {
                        (1..=strings.min(REPEAT_WINDOW))
                            .find(|back| recent[(strings - back) % REPEAT_WINDOW] == value)
                    })
                    .flatten();
                if let Some(back) = back {
                    sink.part(ATTR_KEYS_STREAM).push(VALUE_REPEAT);
                    sink.part(ATTR_VALUES).push(back as u8);
                } else {
                    sink.part(ATTR_KEYS_STREAM).push(VALUE_STRING);
                    put_str(sink.part(ATTR_VALUES), value);
                }
                recent[strings % REPEAT_WINDOW] = value;
                strings += 1;
            }
            AttrValue::Int(value) => {
                sink.part(ATTR_KEYS_STREAM).push(VALUE_INT);
                put_zigzag(sink.part(ATTR_VALUES), *value);
            }
            AttrValue::UInt(value) => {
                sink.part(ATTR_KEYS_STREAM).push(VALUE_UINT);
                put_varint(sink.part(ATTR_VALUES), *value);
            }
            AttrValue::Double(value) => {
                sink.part(ATTR_KEYS_STREAM).push(VALUE_DOUBLE);
                sink.part(ATTR_VALUES)
                    .extend_from_slice(&value.to_bits().to_le_bytes());
            }
            AttrValue::Bool(value) => {
                sink.part(ATTR_KEYS_STREAM)
                    .push(if *value { VALUE_TRUE } else { VALUE_FALSE })
            }
        }
    }
}

/// Where a decoder reads a payload from: one reader over the payload as a
/// frame holds it, or one reader per stream over its parts.
trait Source<'a> {
    /// Whether rings are read as `split_payload` wrote them.
    const SPLIT: bool;
    fn part(&mut self, stream: usize) -> &mut Reader<'a>;
}

#[cfg(test)]
struct JoinedSource<'r, 'a>(&'r mut Reader<'a>);
#[cfg(test)]
impl<'a> Source<'a> for JoinedSource<'_, 'a> {
    const SPLIT: bool = false;
    #[inline]
    fn part(&mut self, _: usize) -> &mut Reader<'a> {
        self.0
    }
}

impl<'a> Source<'a> for [Reader<'a>; PAYLOAD_STREAMS] {
    const SPLIT: bool = true;
    #[inline]
    fn part(&mut self, stream: usize) -> &mut Reader<'a> {
        &mut self[stream]
    }
}

/// Rebuilds the record whose sort-key fields are given and whose remaining
/// fields `bytes` hold; every byte must be consumed.
#[cfg(test)]
pub(super) fn decode_payload(
    bytes: &[u8],
    tile_id: u64,
    layer: AttrKey,
    sort_key: i64,
    id: u64,
) -> Result<Record, String> {
    let mut reader = Reader::new(bytes);
    let record = read_record(
        &mut JoinedSource(&mut reader),
        tile_id,
        layer,
        sort_key,
        id,
        None,
    )?;
    if !reader.is_empty() {
        return Err("Trailing bytes in OMT record".into());
    }
    Ok(record)
}

/// `decode_payload` of the payload whose parts, one per stream, `parts`
/// holds, as `split_payload` wrote them; every byte of every part must be
/// consumed. The record is the one `decode_payload` gives for the payload
/// `join_payload` would rebuild, without rebuilding it.
pub(super) fn decode_split(
    parts: [&[u8]; PAYLOAD_STREAMS],
    tile_id: u64,
    layer: AttrKey,
    sort_key: i64,
    id: u64,
    attrs: Option<AttrMap>,
) -> Result<Record, String> {
    let mut readers = parts.map(Reader::new);
    if attrs.is_some() {
        // Read before, from equal bytes.
        readers[ATTR_KEYS_STREAM] = Reader::new(&[]);
        readers[ATTR_VALUES] = Reader::new(&[]);
    }
    let record = read_record(&mut readers, tile_id, layer, sort_key, id, attrs)?;
    if !readers.iter().all(Reader::is_empty) {
        return Err("Trailing bytes in OMT record".into());
    }
    Ok(record)
}

/// Whether two payloads' attributes are the same bytes.
pub(super) fn same_attrs(a: &[&[u8]; PAYLOAD_STREAMS], b: &[&[u8]; PAYLOAD_STREAMS]) -> bool {
    [ATTR_KEYS_STREAM, ATTR_VALUES]
        .iter()
        .all(|&stream| a[stream] == b[stream])
}

fn read_record<'a, S: Source<'a>>(
    source: &mut S,
    tile_id: u64,
    layer: AttrKey,
    sort_key: i64,
    id: u64,
    attrs: Option<AttrMap>,
) -> Result<Record, String> {
    let reader = source.part(META);
    let zoom = reader.u8()?;
    let flags = reader.u8()?;
    if flags & !(FLAG_RANK | FLAG_GRID_CELL | FLAG_GRID_SIZE) != 0 {
        return Err("Invalid OMT record flags".into());
    }
    let grid_size = if flags & FLAG_GRID_SIZE != 0 {
        f64::from_bits(u64::from_le_bytes(reader.take(8)?.try_into().unwrap()))
    } else {
        0.0
    };
    let grid_cell = if flags & FLAG_GRID_CELL != 0 {
        let mut cell = || {
            reader
                .zigzag()
                .and_then(|v| i32::try_from(v).map_err(|e| e.to_string()))
        };
        Some((cell()?, cell()?))
    } else {
        None
    };
    let grid_limit = usize::try_from(reader.varint()?).map_err(|e| e.to_string())?;
    let geometry = read_geometry(source)?;
    let attrs = match attrs {
        Some(attrs) => attrs,
        None => read_attrs(source)?,
    };
    Ok(Record {
        tile_id,
        zoom,
        id,
        layer,
        geometry,
        attrs,
        sort_key,
        grid_size,
        grid_cell,
        grid_limit,
        rank: flags & FLAG_RANK != 0,
    })
}

/// A path's points. A ring of a split payload that left out its closing
/// point gets it back.
fn read_path<'a, S: Source<'a>>(
    source: &mut S,
    previous: &mut TilePoint,
    ring: bool,
) -> Result<Vec<TilePoint>, String> {
    let (stored, closed) = if S::SPLIT {
        let count = source.part(COUNTS).varint()?;
        let (count, closed) = if ring {
            (count >> 1, count & 1 == 1)
        } else {
            (count, false)
        };
        if closed && count < 2 {
            return Err("Invalid OMT run ring".into());
        }
        // Every point takes at least two bytes.
        let stored = usize::try_from(count - u64::from(closed))
            .ok()
            .filter(|&stored| stored <= source.part(COORDS).remaining() / 2)
            .ok_or("Truncated OMT record")?;
        (stored, closed)
    } else {
        (source.part(COUNTS).length()?, false)
    };
    let mut points = Vec::with_capacity(stored + usize::from(closed));
    source.part(COORDS).points(stored, previous, &mut points)?;
    if closed {
        let first = points[0];
        points.push(first);
        *previous = first;
    }
    Ok(points)
}

fn read_geometry<'a, S: Source<'a>>(source: &mut S) -> Result<TileGeometry, String> {
    let mut previous = TilePoint::default();
    Ok(match source.part(META).u8()? {
        GEOMETRY_POINT => TileGeometry::Point(read_path(source, &mut previous, false)?),
        GEOMETRY_LINE => {
            let scale_exp = source.part(META).u8()?;
            let count = source.part(COUNTS).length()?;
            let mut paths = Vec::with_capacity(count);
            for _ in 0..count {
                paths.push(read_path(source, &mut previous, false)?);
            }
            TileGeometry::Line { scale_exp, paths }
        }
        GEOMETRY_POLYGON => {
            let count = source.part(COUNTS).length()?;
            let mut groups = Vec::with_capacity(count);
            for _ in 0..count {
                let exterior = read_path(source, &mut previous, true)?;
                let hole_count = source.part(COUNTS).length()?;
                let mut holes = Vec::with_capacity(hole_count);
                for _ in 0..hole_count {
                    holes.push(read_path(source, &mut previous, true)?);
                }
                groups.push(TileRingGroup { exterior, holes });
            }
            TileGeometry::Polygon(groups)
        }
        GEOMETRY_FILLED => TileGeometry::FilledPolygon {
            buffer_pixels: i16::try_from(source.part(META).zigzag()?).map_err(|e| e.to_string())?,
        },
        _ => return Err("Unknown OMT record geometry".into()),
    })
}

fn read_attrs<'a, S: Source<'a>>(source: &mut S) -> Result<AttrMap, String> {
    let count = source.part(ATTR_KEYS_STREAM).length()?;
    let mut attrs = Vec::with_capacity(count);
    // Keys from the table, each after the one before: the table is in key
    // order, so the keys are too, without comparing the names.
    let mut ascending = true;
    let mut previous = 0u8;
    for _ in 0..count {
        let keys = source.part(ATTR_KEYS_STREAM);
        let key = match keys.u8()? {
            KEY_VERBATIM => {
                ascending = false;
                AttrKey::Owned(keys.str()?.to_owned())
            }
            id => {
                ascending &= id > previous;
                previous = id;
                AttrKey::Borrowed(
                    ATTR_KEYS
                        .get(usize::from(id) - 1)
                        .copied()
                        .ok_or("Unknown OMT record attribute key")?,
                )
            }
        };
        let tag = keys.u8()?;
        let values = source.part(ATTR_VALUES);
        let value = match tag {
            VALUE_STRING => AttrValue::String(values.str()?.into()),
            VALUE_REPEAT => {
                let back = usize::from(values.u8()?);
                let repeated = attrs
                    .iter()
                    .rev()
                    .filter_map(|(_, value)| match value {
                        AttrValue::String(value) => Some(value),
                        _ => None,
                    })
                    .nth(back.wrapping_sub(1))
                    .ok_or("Invalid OMT record string repeat")?;
                AttrValue::String(repeated.clone())
            }
            VALUE_INT => AttrValue::Int(values.zigzag()?),
            VALUE_UINT => AttrValue::UInt(values.varint()?),
            VALUE_DOUBLE => AttrValue::Double(f64::from_bits(u64::from_le_bytes(
                values.take(8)?.try_into().unwrap(),
            ))),
            VALUE_FALSE => AttrValue::Bool(false),
            VALUE_TRUE => AttrValue::Bool(true),
            _ => return Err("Unknown OMT record attribute value".into()),
        };
        attrs.push((key, value));
    }
    if ascending {
        return Ok(AttrMap::from_sorted(attrs));
    }
    // Encoded in key order, so this is a bulk build of an already sorted map.
    Ok(attrs.into_iter().collect())
}

/// The streams `split_payload` sorts a payload's bytes into. Like bytes
/// compress better together: coordinates with coordinates, attribute keys
/// with attribute keys, and so on.
pub(super) const PAYLOAD_STREAMS: usize = 5;
const META: usize = 0;
const COUNTS: usize = 1;
const COORDS: usize = 2;
const ATTR_KEYS_STREAM: usize = 3;
const ATTR_VALUES: usize = 4;

/// Appends the parts of `payload`, a well-formed `encode_payload` output, to
/// `streams`. `join_payload` rebuilds the payload byte for byte. Every ring
/// of a polygon closes on its first point, so a ring's last point is dropped
/// when it equals its first and its count says so.
#[cfg(test)]
pub(super) fn split_payload(
    payload: &[u8],
    streams: &mut [Vec<u8>; PAYLOAD_STREAMS],
) -> Result<(), String> {
    let mut reader = Reader::new(payload);
    let reader = &mut reader;
    let zoom = reader.u8()?;
    let flags = reader.u8()?;
    streams[META].extend_from_slice(&[zoom, flags]);
    if flags & FLAG_GRID_SIZE != 0 {
        streams[META].extend_from_slice(reader.take(8)?);
    }
    if flags & FLAG_GRID_CELL != 0 {
        put_varint(&mut streams[META], reader.varint()?);
        put_varint(&mut streams[META], reader.varint()?);
    }
    put_varint(&mut streams[META], reader.varint()?);
    let kind = reader.u8()?;
    streams[META].push(kind);
    match kind {
        GEOMETRY_POINT => split_path(reader, streams, false)?,
        GEOMETRY_LINE => {
            streams[META].push(reader.u8()?);
            let paths = reader.length()?;
            put_varint(&mut streams[COUNTS], paths as u64);
            for _ in 0..paths {
                split_path(reader, streams, false)?;
            }
        }
        GEOMETRY_POLYGON => {
            let groups = reader.length()?;
            put_varint(&mut streams[COUNTS], groups as u64);
            for _ in 0..groups {
                split_path(reader, streams, true)?;
                let holes = reader.length()?;
                put_varint(&mut streams[COUNTS], holes as u64);
                for _ in 0..holes {
                    split_path(reader, streams, true)?;
                }
            }
        }
        GEOMETRY_FILLED => put_varint(&mut streams[META], reader.varint()?),
        _ => return Err("Unknown OMT record geometry".into()),
    }
    let attrs = reader.length()?;
    put_varint(&mut streams[ATTR_KEYS_STREAM], attrs as u64);
    for _ in 0..attrs {
        let key = reader.u8()?;
        streams[ATTR_KEYS_STREAM].push(key);
        if key == KEY_VERBATIM {
            let len = reader.length()?;
            put_varint(&mut streams[ATTR_KEYS_STREAM], len as u64);
            streams[ATTR_KEYS_STREAM].extend_from_slice(reader.take(len)?);
        }
        let tag = reader.u8()?;
        streams[ATTR_KEYS_STREAM].push(tag);
        let values = &mut streams[ATTR_VALUES];
        match tag {
            VALUE_STRING => {
                let len = reader.length()?;
                put_varint(values, len as u64);
                values.extend_from_slice(reader.take(len)?);
            }
            VALUE_REPEAT => values.push(reader.u8()?),
            VALUE_INT | VALUE_UINT => put_varint(values, reader.varint()?),
            VALUE_DOUBLE => values.extend_from_slice(reader.take(8)?),
            VALUE_FALSE | VALUE_TRUE => {}
            _ => return Err("Unknown OMT record attribute value".into()),
        }
    }
    if !reader.is_empty() {
        return Err("Trailing bytes in OMT record".into());
    }
    Ok(())
}

#[cfg(test)]
fn split_path(
    reader: &mut Reader,
    streams: &mut [Vec<u8>; PAYLOAD_STREAMS],
    ring: bool,
) -> Result<(), String> {
    let count = reader.length()?;
    // The last point equals the first when the deltas after the first sum
    // to zero; it is then taken off the stream again.
    let coords = &mut streams[COORDS];
    let (mut x, mut y) = (0i64, 0i64);
    let mut last = coords.len();
    for point in 0..count {
        last = coords.len();
        let (dx, dy) = (reader.copy_varint(coords)?, reader.copy_varint(coords)?);
        if point > 0 {
            x = x.wrapping_add(unzigzag(dx));
            y = y.wrapping_add(unzigzag(dy));
        }
    }
    let closed = ring && count >= 2 && x == 0 && y == 0;
    if closed {
        coords.truncate(last);
    }
    if ring {
        put_varint(
            &mut streams[COUNTS],
            (count as u64) << 1 | u64::from(closed),
        );
    } else {
        put_varint(&mut streams[COUNTS], count as u64);
    }
    Ok(())
}

/// Appends the payload whose parts `split_payload` wrote to `streams` (now
/// being read) to `out`.
pub(super) fn join_payload(
    streams: &mut [Reader; PAYLOAD_STREAMS],
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let meta = &mut streams[META];
    let zoom = meta.u8()?;
    let flags = meta.u8()?;
    out.extend_from_slice(&[zoom, flags]);
    if flags & FLAG_GRID_SIZE != 0 {
        out.extend_from_slice(meta.take(8)?);
    }
    if flags & FLAG_GRID_CELL != 0 {
        put_varint(out, meta.varint()?);
        put_varint(out, meta.varint()?);
    }
    put_varint(out, meta.varint()?);
    let kind = meta.u8()?;
    out.push(kind);
    match kind {
        GEOMETRY_POINT => join_path(streams, out, false)?,
        GEOMETRY_LINE => {
            out.push(streams[META].u8()?);
            let paths = streams[COUNTS].varint()?;
            put_varint(out, paths);
            for _ in 0..paths {
                join_path(streams, out, false)?;
            }
        }
        GEOMETRY_POLYGON => {
            let groups = streams[COUNTS].varint()?;
            put_varint(out, groups);
            for _ in 0..groups {
                join_path(streams, out, true)?;
                let holes = streams[COUNTS].varint()?;
                put_varint(out, holes);
                for _ in 0..holes {
                    join_path(streams, out, true)?;
                }
            }
        }
        GEOMETRY_FILLED => put_varint(out, streams[META].varint()?),
        _ => return Err("Unknown OMT record geometry".into()),
    }
    let keys = &mut streams[ATTR_KEYS_STREAM];
    let attrs = keys.length()?;
    put_varint(out, attrs as u64);
    for _ in 0..attrs {
        let keys = &mut streams[ATTR_KEYS_STREAM];
        let key = keys.u8()?;
        out.push(key);
        if key == KEY_VERBATIM {
            let len = keys.length()?;
            put_varint(out, len as u64);
            out.extend_from_slice(keys.take(len)?);
        }
        let tag = keys.u8()?;
        out.push(tag);
        let values = &mut streams[ATTR_VALUES];
        match tag {
            VALUE_STRING => {
                let len = values.length()?;
                put_varint(out, len as u64);
                out.extend_from_slice(values.take(len)?);
            }
            VALUE_REPEAT => out.push(values.u8()?),
            VALUE_INT | VALUE_UINT => put_varint(out, values.varint()?),
            VALUE_DOUBLE => out.extend_from_slice(values.take(8)?),
            VALUE_FALSE | VALUE_TRUE => {}
            _ => return Err("Unknown OMT record attribute value".into()),
        }
    }
    Ok(())
}

fn join_path(
    streams: &mut [Reader; PAYLOAD_STREAMS],
    out: &mut Vec<u8>,
    ring: bool,
) -> Result<(), String> {
    let count = streams[COUNTS].varint()?;
    let (count, closed) = if ring {
        (count >> 1, count & 1 == 1)
    } else {
        (count, false)
    };
    if closed && count < 2 {
        return Err("Invalid OMT run ring".into());
    }
    put_varint(out, count);
    let coords = &mut streams[COORDS];
    let (mut x, mut y) = (0i64, 0i64);
    for point in 0..count - u64::from(closed) {
        let (dx, dy) = (coords.copy_varint(out)?, coords.copy_varint(out)?);
        if point > 0 {
            x = x.wrapping_add(unzigzag(dx));
            y = y.wrapping_add(unzigzag(dy));
        }
    }
    if closed {
        put_zigzag(out, x.wrapping_neg());
        put_zigzag(out, y.wrapping_neg());
    }
    Ok(())
}

/// A payload in its split form: its part in each payload stream of the run
/// block it was read from, which records of one block share rather than
/// each holding a copy.
#[derive(Clone)]
pub(super) struct Payload {
    block: std::sync::Arc<Vec<u8>>,
    /// Each part's start and end in `block`.
    ranges: [(u32, u32); PAYLOAD_STREAMS],
}

impl Payload {
    /// The payload whose parts are `ranges` of `block`.
    pub(super) fn new(
        block: std::sync::Arc<Vec<u8>>,
        ranges: [(u32, u32); PAYLOAD_STREAMS],
    ) -> Self {
        debug_assert!(
            ranges
                .iter()
                .all(|&(start, end)| start <= end && end as usize <= block.len())
        );
        Self { block, ranges }
    }

    /// A payload of its own, holding a copy of `parts`.
    #[cfg(test)]
    pub(super) fn of_parts(parts: [&[u8]; PAYLOAD_STREAMS]) -> Self {
        let mut block = Vec::with_capacity(parts.iter().map(|part| part.len()).sum());
        let ranges = parts.map(|part| {
            let start = block.len() as u32;
            block.extend_from_slice(part);
            (start, block.len() as u32)
        });
        Self::new(std::sync::Arc::new(block), ranges)
    }

    /// The parts, one per payload stream.
    pub(super) fn parts(&self) -> [&[u8]; PAYLOAD_STREAMS] {
        self.ranges
            .map(|(start, end)| &self.block[start as usize..end as usize])
    }

    /// Each part's length.
    #[cfg(test)]
    pub(super) fn lens(&self) -> [usize; PAYLOAD_STREAMS] {
        self.ranges.map(|(start, end)| (end - start) as usize)
    }

    /// The bytes of the parts together.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lens().iter().sum()
    }
}

/// Appends the payload of `parts` whole, as `join_payload` rebuilds it.
pub(super) fn join_parts(parts: [&[u8]; PAYLOAD_STREAMS], out: &mut Vec<u8>) -> Result<(), String> {
    let mut readers = parts.map(Reader::new);
    join_payload(&mut readers, out)?;
    if !readers.iter().all(Reader::is_empty) {
        return Err("Trailing bytes in OMT record".into());
    }
    Ok(())
}

#[cfg(test)]
impl Payload {
    /// A copy of the payload with its parts changed by `edit`.
    pub(super) fn edited(&self, edit: impl FnOnce(&mut Parts)) -> Self {
        let mut parts: Parts = self.parts().map(<[u8]>::to_vec);
        edit(&mut parts);
        Self::of_parts(parts.each_ref().map(Vec::as_slice))
    }
}

impl PartialEq for Payload {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl std::fmt::Debug for Payload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Payload").field(&self.parts()).finish()
    }
}

/// Reads past the payload whose parts `split_payload` wrote to `streams`
/// (now being read), as `join_payload` would, without rebuilding it: the
/// readers end where the next payload's parts start.
pub(super) fn skip_payload(streams: &mut [Reader; PAYLOAD_STREAMS]) -> Result<(), String> {
    let meta = &mut streams[META];
    meta.u8()?;
    let flags = meta.u8()?;
    if flags & FLAG_GRID_SIZE != 0 {
        meta.take(8)?;
    }
    if flags & FLAG_GRID_CELL != 0 {
        meta.varint()?;
        meta.varint()?;
    }
    meta.varint()?;
    match meta.u8()? {
        GEOMETRY_POINT => skip_path(streams, false)?,
        GEOMETRY_LINE => {
            streams[META].u8()?;
            for _ in 0..streams[COUNTS].varint()? {
                skip_path(streams, false)?;
            }
        }
        GEOMETRY_POLYGON => {
            for _ in 0..streams[COUNTS].varint()? {
                skip_path(streams, true)?;
                for _ in 0..streams[COUNTS].varint()? {
                    skip_path(streams, true)?;
                }
            }
        }
        GEOMETRY_FILLED => {
            streams[META].varint()?;
        }
        _ => return Err("Unknown OMT record geometry".into()),
    }
    for _ in 0..streams[ATTR_KEYS_STREAM].length()? {
        let keys = &mut streams[ATTR_KEYS_STREAM];
        if keys.u8()? == KEY_VERBATIM {
            let len = keys.length()?;
            keys.take(len)?;
        }
        let tag = keys.u8()?;
        let values = &mut streams[ATTR_VALUES];
        match tag {
            VALUE_STRING => {
                let len = values.length()?;
                values.take(len)?;
            }
            VALUE_REPEAT => {
                values.u8()?;
            }
            VALUE_INT | VALUE_UINT => {
                values.varint()?;
            }
            VALUE_DOUBLE => {
                values.take(8)?;
            }
            VALUE_FALSE | VALUE_TRUE => {}
            _ => return Err("Unknown OMT record attribute value".into()),
        }
    }
    Ok(())
}

fn skip_path(streams: &mut [Reader; PAYLOAD_STREAMS], ring: bool) -> Result<(), String> {
    let count = streams[COUNTS].varint()?;
    let (count, closed) = if ring {
        (count >> 1, count & 1 == 1)
    } else {
        (count, false)
    };
    if closed && count < 2 {
        return Err("Invalid OMT run ring".into());
    }
    let varints = usize::try_from(count - u64::from(closed))
        .ok()
        .and_then(|points| points.checked_mul(2))
        .ok_or("Truncated OMT record")?;
    streams[COORDS].skip_varints(varints)
}

/// Offline timing of the codec on payloads dumped with `OTC_PAYLOAD_DUMP`:
/// `OTC_BENCH_PAYLOADS=<file> cargo test --release --features
/// benchmark-profiling --lib codec_replay -- --ignored --nocapture`.
#[cfg(test)]
mod codec_replay {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore]
    fn codec_replay_stages() {
        let Ok(path) = std::env::var("OTC_BENCH_PAYLOADS") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut payloads = Vec::<(u64, &[u8])>::new();
        let mut at = 0;
        while at + 12 <= bytes.len() {
            let tile = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
            if at + 12 + len > bytes.len() {
                break;
            }
            payloads.push((tile, &bytes[at + 12..at + 12 + len]));
            at += 12 + len;
        }
        let total: usize = payloads.iter().map(|p| p.1.len()).sum();
        let mut best = [f64::INFINITY; 3];
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for round in 0..5 {
            let started = Instant::now();
            let mut streams: [Vec<u8>; PAYLOAD_STREAMS] = Default::default();
            for (_, payload) in &payloads {
                split_payload(payload, &mut streams).unwrap();
            }
            best[0] = best[0].min(started.elapsed().as_secs_f64());
            let started = Instant::now();
            let mut readers = streams.each_ref().map(|s| Reader::new(s));
            let mut joined = Vec::with_capacity(payloads.len());
            for _ in &payloads {
                let mut out = Vec::new();
                join_payload(&mut readers, &mut out).unwrap();
                joined.push(out);
            }
            best[1] = best[1].min(started.elapsed().as_secs_f64());
            let started = Instant::now();
            let mut points = 0usize;
            for ((tile, payload), joined) in payloads.iter().zip(&joined) {
                assert_eq!(payload, joined);
                let record = decode_payload(joined, *tile, AttrKey::Borrowed(""), 0, 0).unwrap();
                points += record.attrs.len();
                points += match &record.geometry {
                    TileGeometry::Point(p) => p.len(),
                    TileGeometry::Line { paths, .. } => paths.iter().map(Vec::len).sum(),
                    TileGeometry::Polygon(groups) => groups.iter().map(|g| g.exterior.len()).sum(),
                    _ => 0,
                };
            }
            best[2] = best[2].min(started.elapsed().as_secs_f64());
            if round == 0 {
                for stream in &streams {
                    for &byte in stream {
                        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                    }
                }
                hash ^= points as u64;
            }
        }
        println!(
            "payloads {}, bytes {total}, split {:.3}s, join {:.3}s, decode {:.3}s, digest {hash:016x}",
            payloads.len(),
            best[0],
            best[1],
            best[2]
        );
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn key_and_layer_tables_find_what_a_search_finds() {
        let mut names = ATTR_KEYS.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        names.extend(LAYER_NAMES.iter().map(|k| k.to_string()));
        for extra in [
            "", "_", "name:", "zz", "class ", "Class", "name_int", "rank2",
        ] {
            names.push(extra.to_string());
        }
        for name in ATTR_KEYS.iter().chain(&LAYER_NAMES) {
            names.push(format!("{name}x"));
            names.push(name[..name.len() - 1].to_string());
        }
        for name in &names {
            assert_eq!(
                attr_key_index(name),
                ATTR_KEYS.binary_search(&name.as_str()).ok(),
                "{name}"
            );
            assert_eq!(
                layer_id(name),
                LAYER_NAMES
                    .binary_search(&name.as_str())
                    .ok()
                    .map(|i| i as u8),
                "{name}"
            );
        }
    }

    /// Random records that reach every corner of the encoding.
    pub(in crate::omt) struct Lcg(pub(in crate::omt) u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 11
        }
        fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }
        fn word(&mut self) -> String {
            // Common words make repeated values likely.
            const COMMON: [&str; 3] = ["Kraków", "żółć żółć", "abc"];
            if self.below(2) == 0 {
                return COMMON[self.below(3) as usize].to_owned();
            }
            const PARTS: [&str; 8] = ["a", "é", "żółć", "名前", "🗺", "", "Ωmega", "x y"];
            (0..self.below(4))
                .map(|_| PARTS[self.below(8) as usize])
                .collect()
        }
        fn coordinate(&mut self) -> i32 {
            match self.below(6) {
                0 => i32::MIN,
                1 => i32::MAX,
                2 => -(self.below(300) as i32),
                3 => (self.below(1 << 24) as i32) << 4,
                _ => self.below(4097) as i32,
            }
        }
        fn path(&mut self) -> Vec<TilePoint> {
            let mut path: Vec<_> = (0..self.below(6))
                .map(|_| TilePoint::new(self.coordinate(), self.coordinate()))
                .collect();
            // Rings close on their first point, which splitting drops.
            if self.below(2) == 0
                && let Some(&first) = path.first()
            {
                path.push(first);
            }
            path
        }
        fn geometry(&mut self) -> TileGeometry {
            match self.below(4) {
                0 => TileGeometry::Point(self.path()),
                1 => TileGeometry::Line {
                    scale_exp: self.below(18) as u8,
                    paths: (0..self.below(4)).map(|_| self.path()).collect(),
                },
                2 => TileGeometry::Polygon(
                    (0..self.below(4))
                        .map(|_| TileRingGroup {
                            exterior: self.path(),
                            holes: (0..self.below(3)).map(|_| self.path()).collect(),
                        })
                        .collect(),
                ),
                _ => TileGeometry::FilledPolygon {
                    buffer_pixels: [i16::MIN, -1, 0, 4, i16::MAX][self.below(5) as usize],
                },
            }
        }
        fn double(&mut self) -> f64 {
            match self.below(8) {
                0 => f64::NAN,
                1 => f64::from_bits(0x7ff8_0000_0000_0001),
                2 => -0.0,
                3 => f64::INFINITY,
                4 => f64::NEG_INFINITY,
                5 => f64::MIN_POSITIVE / 2.0,
                _ => f64::from_bits(self.next() << 11 | self.next()),
            }
        }
        fn value(&mut self) -> AttrValue {
            match self.below(5) {
                0 => AttrValue::String(self.word().into()),
                1 => AttrValue::Int([i64::MIN, -1, 0, 7, i64::MAX][self.below(5) as usize]),
                2 => AttrValue::UInt([0, 127, 128, u64::MAX][self.below(4) as usize]),
                3 => AttrValue::Double(self.double()),
                _ => AttrValue::Bool(self.below(2) == 0),
            }
        }
        pub(in crate::omt) fn record(&mut self) -> Record {
            let mut attrs = AttrMap::new();
            for _ in 0..self.below(8) {
                let key: AttrKey = if self.below(3) == 0 {
                    self.word().into()
                } else {
                    ATTR_KEYS[self.below(ATTR_KEYS.len() as u64) as usize].into()
                };
                attrs.insert(key, self.value());
            }
            Record {
                tile_id: self.next(),
                zoom: self.below(256) as u8,
                id: self.next() << 11 | self.next(),
                layer: if self.below(4) == 0 {
                    self.word().into()
                } else {
                    LAYER_NAMES[self.below(16) as usize].into()
                },
                geometry: self.geometry(),
                attrs,
                sort_key: self.next() as i64 - (1 << 52),
                grid_size: if self.below(2) == 0 {
                    0.0
                } else {
                    self.double()
                },
                grid_cell: (self.below(2) == 0).then(|| (self.coordinate(), self.coordinate())),
                grid_limit: [0, 1, 300, usize::MAX][self.below(4) as usize],
                rank: self.below(2) == 0,
            }
        }
    }

    // Bitwise equality: NaN payloads and the sign of zero must survive.
    fn assert_same(a: &Record, b: &Record) {
        assert_eq!(
            (a.tile_id, a.zoom, a.id, &a.layer, &a.geometry, a.sort_key),
            (b.tile_id, b.zoom, b.id, &b.layer, &b.geometry, b.sort_key)
        );
        assert_eq!(a.grid_size.to_bits(), b.grid_size.to_bits());
        assert_eq!(
            (a.grid_cell, a.grid_limit, a.rank),
            (b.grid_cell, b.grid_limit, b.rank)
        );
        assert_eq!(a.attrs.len(), b.attrs.len());
        for ((ka, va), (kb, vb)) in a.attrs.iter().zip(&b.attrs) {
            assert_eq!(ka, kb);
            match (va, vb) {
                (AttrValue::Double(x), AttrValue::Double(y)) => {
                    assert_eq!(x.to_bits(), y.to_bits())
                }
                _ => assert_eq!(va, vb),
            }
        }
    }

    fn roundtrip(record: &Record) -> Vec<u8> {
        let mut bytes = vec![];
        encode_payload(record, &mut bytes);
        let decoded = decode_payload(
            &bytes,
            record.tile_id,
            record.layer.clone(),
            record.sort_key,
            record.id,
        )
        .unwrap();
        assert_same(record, &decoded);
        bytes
    }

    #[test]
    fn random_records_roundtrip_exactly() {
        let mut random = Lcg(0x5eed);
        for _ in 0..20_000 {
            roundtrip(&random.record());
        }
    }

    #[test]
    fn split_payloads_join_byte_for_byte() {
        let mut rng = Lcg(11);
        let payloads: Vec<Vec<u8>> = (0..3000).map(|_| roundtrip(&rng.record())).collect();
        let mut streams: [Vec<u8>; PAYLOAD_STREAMS] = Default::default();
        for payload in &payloads {
            split_payload(payload, &mut streams).unwrap();
        }
        let mut readers = streams.each_ref().map(|s| Reader::new(s));
        for payload in &payloads {
            let mut joined = vec![];
            join_payload(&mut readers, &mut joined).unwrap();
            assert_eq!(&joined, payload);
        }
        assert!(readers.iter().all(Reader::is_empty));
        // A closed ring keeps its first point only.
        let square = [(0, 0), (40, 0), (40, 40), (0, 40), (0, 0)];
        let mut ring = |points: &[(i32, i32)]| {
            let mut record = rng.record();
            record.geometry = TileGeometry::Polygon(vec![TileRingGroup {
                exterior: points.iter().map(|&(x, y)| TilePoint::new(x, y)).collect(),
                holes: vec![],
            }]);
            let mut streams: [Vec<u8>; PAYLOAD_STREAMS] = Default::default();
            split_payload(&roundtrip(&record), &mut streams).unwrap();
            streams[COORDS].len()
        };
        assert_eq!(ring(&square), 8);
        assert_eq!(ring(&square[..4]), 8);
        assert_eq!(ring(&[(5, 5), (5, 5)]), 2);
        // Damaged streams are refused, not misread.
        for stream in 0..PAYLOAD_STREAMS {
            let mut short = streams.clone();
            if short[stream].pop().is_some() {
                let mut readers = short.each_ref().map(|s| Reader::new(s));
                let joined =
                    (0..payloads.len()).try_for_each(|_| join_payload(&mut readers, &mut vec![]));
                assert!(joined.is_err(), "stream {stream}");
            }
        }
        assert!(
            split_payload(
                &payloads[0][..payloads[0].len() - 1],
                &mut Default::default()
            )
            .is_err()
        );
    }

    /// The parts of every payload of `records`, one after another, as
    /// `split_payload` writes them.
    fn split_all(payloads: &[Vec<u8>]) -> Parts {
        let mut streams: Parts = Default::default();
        for payload in payloads {
            split_payload(payload, &mut streams).unwrap();
        }
        streams
    }

    #[test]
    fn records_encode_and_decode_split_as_their_payloads_split() {
        let mut rng = Lcg(0x5911);
        let mut records: Vec<Record> = (0..20_000).map(|_| rng.record()).collect();
        // Rings that close on their first point, and that come close.
        for (index, points) in [
            vec![(0, 0), (40, 0), (40, 40), (0, 0)],
            vec![(0, 0), (40, 0), (40, 40), (0, 1)],
            vec![(5, 5), (5, 5)],
            vec![(5, 5)],
            vec![
                (i32::MIN, i32::MAX),
                (i32::MAX, i32::MIN),
                (i32::MIN, i32::MAX),
            ],
        ]
        .into_iter()
        .enumerate()
        {
            let ring: Vec<_> = points.iter().map(|&(x, y)| TilePoint::new(x, y)).collect();
            records[index].geometry = TileGeometry::Polygon(vec![TileRingGroup {
                exterior: ring.clone(),
                holes: vec![ring.clone(), vec![]],
            }]);
            records[index + 10].geometry = TileGeometry::Line {
                scale_exp: 3,
                paths: vec![ring.clone(), ring],
            };
        }
        let payloads: Vec<Vec<u8>> = records
            .iter()
            .map(|record| {
                let mut payload = vec![];
                encode_payload(record, &mut payload);
                payload
            })
            .collect();
        let streams = split_all(&payloads);
        // Encoded straight into parts, byte for byte as split, attributes
        // apart or not.
        let mut direct: Parts = Default::default();
        let mut apart: Parts = Default::default();
        let mut head = HeadParts::default();
        for record in &records {
            encode_split(record, &mut direct);
            let before = apart[COORDS].len();
            encode_split_head(record, &mut head, &mut apart[COORDS]);
            apart[META].extend_from_slice(&head.meta);
            apart[COUNTS].extend_from_slice(&head.counts);
            let written = apart[COORDS].len() - before + head.meta.len() + head.counts.len();
            assert!(written <= head_bytes_bound(record));
            let mut attrs = AttrParts::default();
            encode_split_attrs(&record.attrs, &mut attrs);
            apart[ATTR_KEYS_STREAM].extend_from_slice(&attrs.keys);
            apart[ATTR_VALUES].extend_from_slice(&attrs.values);
        }
        assert_eq!(direct, streams);
        assert_eq!(apart, streams);
        // Skipped part by part, each payload decodes to its record from its
        // parts alone, and joins back to its payload.
        let mut readers = streams.each_ref().map(|s| Reader::new(s));
        for (record, payload) in records.iter().zip(&payloads) {
            let before = readers.each_ref().map(Reader::remaining);
            skip_payload(&mut readers).unwrap();
            let parts: [&[u8]; PAYLOAD_STREAMS] = std::array::from_fn(|i| {
                let start = streams[i].len() - before[i];
                &streams[i][start..streams[i].len() - readers[i].remaining()]
            });
            let decoded = decode_split(
                parts,
                record.tile_id,
                record.layer.clone(),
                record.sort_key,
                record.id,
                None,
            )
            .unwrap();
            assert_same(record, &decoded);
            let mut joined = vec![];
            join_parts(parts, &mut joined).unwrap();
            assert_eq!(&joined, payload);
            // A part cut short or overlong is refused.
            for stream in 0..PAYLOAD_STREAMS {
                let decode =
                    |parts| decode_split(parts, record.tile_id, record.layer.clone(), 0, 0, None);
                let mut long = parts.map(<[u8]>::to_vec);
                long[stream].push(0);
                assert!(decode(long.each_ref().map(Vec::as_slice)).is_err());
                if let Some((_, short)) = parts[stream].split_last() {
                    let mut cut = parts;
                    cut[stream] = short;
                    assert!(decode(cut).is_err(), "stream {stream}");
                }
            }
        }
        assert!(readers.iter().all(Reader::is_empty));
    }

    #[test]
    fn varints_skip_exactly() {
        let mut rng = Lcg(3);
        for _ in 0..2000 {
            let values: Vec<u64> = (0..rng.below(40))
                .map(|_| rng.next() >> rng.below(64))
                .collect();
            let mut bytes = vec![];
            for &value in &values {
                put_varint(&mut bytes, value);
            }
            let tail = [0x81, 0x01, 7];
            bytes.extend_from_slice(&tail);
            for count in 0..=values.len() {
                let mut reader = Reader::new(&bytes);
                reader.skip_varints(count).unwrap();
                let mut expected = Reader::new(&bytes);
                for _ in 0..count {
                    expected.varint().unwrap();
                }
                assert_eq!(reader.remaining(), expected.remaining());
            }
            let mut reader = Reader::new(&bytes);
            assert!(reader.skip_varints(values.len() + 3).is_err());
        }
    }

    #[test]
    fn empty_and_extreme_records_roundtrip() {
        let mut record = Lcg(1).record();
        for geometry in [
            TileGeometry::Point(vec![]),
            TileGeometry::Line {
                scale_exp: 17,
                paths: vec![vec![], vec![TilePoint::new(i32::MIN, i32::MAX)]],
            },
            TileGeometry::Polygon(vec![
                TileRingGroup::default(),
                TileRingGroup {
                    exterior: vec![TilePoint::new(i32::MAX, i32::MIN), TilePoint::new(-5, -5)],
                    holes: vec![vec![], vec![TilePoint::new(i32::MIN, i32::MIN)]],
                },
            ]),
            TileGeometry::Polygon(vec![]),
        ] {
            record.geometry = geometry;
            roundtrip(&record);
        }
        record.attrs.clear();
        record.attrs.insert("".into(), AttrValue::Bool(true));
        record
            .attrs
            .insert("name".into(), AttrValue::String("".into()));
        roundtrip(&record);
    }

    #[test]
    fn typical_records_are_compact() {
        let mut record = Lcg(1).record();
        record.geometry = TileGeometry::Polygon(vec![TileRingGroup {
            exterior: [(10, 10), (60, 10), (60, 50), (10, 50), (10, 10)]
                .map(|(x, y)| TilePoint::new(x, y))
                .to_vec(),
            holes: vec![],
        }]);
        record.attrs = AttrMap::from([
            ("render_height".into(), AttrValue::Int(9)),
            ("class".into(), AttrValue::String("building".into())),
        ]);
        record.grid_size = 0.0;
        record.grid_limit = 0;
        assert!(roundtrip(&record).len() < 45);
    }

    #[test]
    fn equal_strings_are_stored_once_within_the_window() {
        let mut record = Lcg(1).record();
        record.attrs = ["name", "name:latin", "name_en", "name_int"]
            .into_iter()
            .map(|key| (key.into(), AttrValue::String("Kraków".into())))
            .collect();
        let repeated = roundtrip(&record);
        record
            .attrs
            .insert("name_en".into(), AttrValue::String("Cracow".into()));
        assert!(roundtrip(&record).len() > repeated.len());
        // A repeat further back than the window, and a short one, are verbatim.
        record.attrs = (0..12)
            .map(|i| {
                (
                    format!("k{i:02}").into(),
                    AttrValue::String(format!("value {}", i % 10).into()),
                )
            })
            .collect();
        record
            .attrs
            .insert("s1".into(), AttrValue::String("ab".into()));
        record
            .attrs
            .insert("s2".into(), AttrValue::String("ab".into()));
        roundtrip(&record);
    }

    #[test]
    fn corrupt_payloads_are_rejected() {
        let mut random = Lcg(7);
        for _ in 0..200 {
            let record = random.record();
            let mut bytes = vec![];
            encode_payload(&record, &mut bytes);
            let decode = |bytes: &[u8]| {
                decode_payload(
                    bytes,
                    record.tile_id,
                    record.layer.clone(),
                    record.sort_key,
                    record.id,
                )
            };
            for end in 0..bytes.len() {
                assert!(decode(&bytes[..end]).is_err(), "prefix {end}");
            }
            bytes.push(0);
            assert!(decode(&bytes).is_err());
        }
        // Counts beyond the remaining bytes must not allocate or panic.
        let huge = [
            0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ];
        assert!(decode_payload(&huge, 0, "poi".into(), 0, 0).is_err());
    }

    #[test]
    fn tables_are_sorted_and_fit_one_byte() {
        assert!(LAYER_NAMES.windows(2).all(|pair| pair[0] < pair[1]));
        let mut known = LAYER_NAMES;
        known.sort_unstable();
        let mut layers = super::super::LAYERS;
        layers.sort_unstable();
        assert_eq!(known, layers);
        assert!(ATTR_KEYS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(ATTR_KEYS.len() < usize::from(u8::MAX));
        for (id, name) in LAYER_NAMES.iter().enumerate() {
            assert_eq!(layer_id(name), Some(id as u8));
        }
        assert_eq!(layer_id("not a layer"), None);
    }

    #[test]
    fn varints_roundtrip() {
        for value in [0, 1, 127, 128, 16383, 16384, u64::MAX / 2, u64::MAX] {
            let mut bytes = vec![];
            put_varint(&mut bytes, value);
            assert_eq!(Reader::new(&bytes).varint().unwrap(), value);
        }
        for value in [0, -1, 1, i64::MIN, i64::MAX] {
            let mut bytes = vec![];
            put_zigzag(&mut bytes, value);
            assert_eq!(Reader::new(&bytes).zigzag().unwrap(), value);
        }
        assert!(Reader::new(&[0x80; 11]).varint().is_err());
        assert!(
            Reader::new(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02])
                .varint()
                .is_err()
        );
    }
}
