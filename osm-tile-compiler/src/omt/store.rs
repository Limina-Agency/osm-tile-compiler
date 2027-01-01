//! Bounded external tile-record sort and OpenMapTiles MVT archive publication.
use super::merge_cache::{self, LayerEntry, MergeCache, OldTile, TileEntry};
use super::nearby::{DIRECT_SCAN_PAIRS, Members};
use super::record_codec::{
    ATTR_KEYS, AttrParts, FieldKey, HeadParts, LAYER_NAMES, PAYLOAD_STREAMS, Payload, Reader,
    attr_key_index, decode_split, encode_split_head, layer_id, put_part, put_varint, same_attrs,
    zigzag,
};
#[cfg(test)]
use super::record_codec::{Parts, encode_split};
use super::render::Record;
use super::spill::{RecordKey, RunBlock, RunReader, RunWriter};
use crate::control::Control;
use crate::{
    ArchiveCenter, CompileBounds, TileFormat,
    archive::ArchiveOptions,
    output::{ArchiveSpec, ArchiveTarget},
    tile_geometry::{TileGeometry, TilePoint, TileRingGroup},
    tile_stats::{TILE_WARNING_BYTES, TileStats, TileStatsBuilder},
};
use compact_str::CompactString;
use fast_mvt::{MvtTileBuilder, MvtValueRef};
use geo::algorithm::buffer::{BufferStyle, LineJoin};
use geo::coordinate_position::CoordPos;
use geo::dimensions::Dimensions;
use geo::{Area, BoundingRect, Buffer, Relate, unary_union};
#[cfg(test)]
use geo::{Distance, Euclidean};
use geo_types::{Coord, LineString, MultiPolygon, Polygon, Rect};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, Reverse};
use std::collections::binary_heap::PeekMut;
use std::collections::{BTreeMap, BinaryHeap, hash_map};
use std::fs::{self, File};
use std::hash::Hasher;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

const CHUNK_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;
const MAX_TILE_BYTES: usize = 256 * 1024 * 1024;
/// The most runs one merge reads at once: the final merge, or a group of an
/// intermediate pass. Each run holds `BLOCKS_AHEAD` decoded blocks and the
/// one being merged, about 0.2 MiB, so 384 runs take about 75 MiB. More
/// runs than this cost an intermediate pass on one thread per group, which
/// rewrites the smallest runs first (37 s on Europe in 64 shards).
pub(super) const MERGE_FAN_IN: usize = 384;

/// `MERGE_FAN_IN`, or fewer where the process may not open that many files:
/// macOS starts programs with 256 (the command line raises it; an app that
/// links the library may not).
fn merge_fan_in() -> usize {
    let spare = crate::memory::open_file_limit().map_or(usize::MAX, |limit| {
        usize::try_from(limit)
            .unwrap_or(usize::MAX)
            .saturating_sub(OTHER_FILES)
    });
    spare.clamp(MIN_FAN_IN, MERGE_FAN_IN)
}
/// Files left to the rest of the process while the runs are open.
const OTHER_FILES: usize = 64;
const MIN_FAN_IN: usize = 16;

/// Blocks of each run the final merge's decoders keep decoded ahead of the
/// merge, counting one being decoded.
const BLOCKS_AHEAD: usize = 2;

/// An attribute name: the profile's names are static, so records decoded at
/// encode time borrow them instead of allocating a string per attribute.
pub(super) type AttrKey = std::borrow::Cow<'static, str>;

/// A record's attributes, sorted by name: a `BTreeMap`'s order and lookups
/// over one vector, which a decoded record fills with a single allocation.
#[derive(Clone)]
pub(super) struct AttrMap(Attrs);

#[derive(Clone)]
enum Attrs {
    Own(Vec<(AttrKey, AttrValue)>),
    /// Those of several records, copied by the first change to one of them.
    Shared(Arc<Vec<(AttrKey, AttrValue)>>),
}

impl AttrMap {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::default()
    }
    fn entries(&self) -> &[(AttrKey, AttrValue)] {
        match &self.0 {
            Attrs::Own(entries) => entries,
            Attrs::Shared(entries) => entries,
        }
    }
    fn entries_mut(&mut self) -> &mut Vec<(AttrKey, AttrValue)> {
        if let Attrs::Shared(entries) = &mut self.0 {
            self.0 = Attrs::Own(std::mem::take(Arc::make_mut(entries)));
        }
        match &mut self.0 {
            Attrs::Own(entries) => entries,
            Attrs::Shared(_) => unreachable!("made its own above"),
        }
    }
    /// The same attributes for another record, without a copy.
    pub(super) fn share(&mut self) -> Self {
        if let Attrs::Own(entries) = &mut self.0 {
            self.0 = Attrs::Shared(Arc::new(std::mem::take(entries)));
        }
        self.clone()
    }
    /// Another handle on the attributes, if they are shared.
    fn shared(&self) -> Option<Self> {
        matches!(self.0, Attrs::Shared(_)).then(|| self.clone())
    }
    /// Whether both are one map that `share` gave and neither has changed.
    /// Maps for which this is false can be equal too.
    fn is_shared_with(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Attrs::Shared(a), Attrs::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
    fn find(&self, key: &str) -> Result<usize, usize> {
        self.entries().binary_search_by(|(k, _)| (**k).cmp(key))
    }
    pub(super) fn get(&self, key: &str) -> Option<&AttrValue> {
        self.find(key).ok().map(|i| &self.entries()[i].1)
    }
    pub(super) fn contains_key(&self, key: &str) -> bool {
        self.find(key).is_ok()
    }
    /// Sets `key` to `value` and returns the value it replaced.
    pub(super) fn insert(&mut self, key: AttrKey, value: AttrValue) -> Option<AttrValue> {
        match self.find(&key) {
            Ok(i) => Some(std::mem::replace(&mut self.entries_mut()[i].1, value)),
            Err(i) => {
                self.entries_mut().insert(i, (key, value));
                None
            }
        }
    }
    pub(super) fn remove(&mut self, key: &str) -> Option<AttrValue> {
        self.find(key).ok().map(|i| self.entries_mut().remove(i).1)
    }
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&AttrKey, &mut AttrValue) -> bool) {
        self.entries_mut().retain_mut(|(k, v)| keep(k, v));
    }
    pub(super) fn iter(&self) -> AttrIter<'_> {
        self.entries().iter().map(|(k, v)| (k, v))
    }
    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.entries_mut().clear();
    }
    pub(super) fn len(&self) -> usize {
        self.entries().len()
    }
}

impl Default for AttrMap {
    fn default() -> Self {
        Self(Attrs::Own(Vec::new()))
    }
}

impl PartialEq for AttrMap {
    fn eq(&self, other: &Self) -> bool {
        self.entries() == other.entries()
    }
}

impl std::fmt::Debug for AttrMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

type AttrIter<'a> = std::iter::Map<
    std::slice::Iter<'a, (AttrKey, AttrValue)>,
    fn(&'a (AttrKey, AttrValue)) -> (&'a AttrKey, &'a AttrValue),
>;

impl std::ops::Index<&str> for AttrMap {
    type Output = AttrValue;
    fn index(&self, key: &str) -> &AttrValue {
        self.get(key).expect("no attribute of that name")
    }
}

impl<'a> IntoIterator for &'a AttrMap {
    type Item = (&'a AttrKey, &'a AttrValue);
    type IntoIter = AttrIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for AttrMap {
    type Item = (AttrKey, AttrValue);
    type IntoIter = std::vec::IntoIter<(AttrKey, AttrValue)>;
    fn into_iter(mut self) -> Self::IntoIter {
        std::mem::take(self.entries_mut()).into_iter()
    }
}

impl AttrMap {
    /// The map of `entries`, which are in strictly increasing key order.
    pub(super) fn from_sorted(entries: Vec<(AttrKey, AttrValue)>) -> Self {
        debug_assert!(entries.is_sorted_by(|a, b| a.0 < b.0));
        Self(Attrs::Own(entries))
    }
}

impl FromIterator<(AttrKey, AttrValue)> for AttrMap {
    /// As `BTreeMap` collects: sorted by key, the last value of a repeated
    /// key kept.
    fn from_iter<I: IntoIterator<Item = (AttrKey, AttrValue)>>(iter: I) -> Self {
        let mut entries: Vec<_> = iter.into_iter().collect();
        if !entries.is_sorted_by(|a, b| a.0 < b.0) {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut deduped: Vec<(AttrKey, AttrValue)> = Vec::with_capacity(entries.len());
            for entry in entries {
                match deduped.last_mut() {
                    Some(last) if last.0 == entry.0 => *last = entry,
                    _ => deduped.push(entry),
                }
            }
            entries = deduped;
        }
        Self(Attrs::Own(entries))
    }
}

impl<const N: usize> From<[(AttrKey, AttrValue); N]> for AttrMap {
    fn from(entries: [(AttrKey, AttrValue); N]) -> Self {
        entries.into_iter().collect()
    }
}

impl Serialize for AttrMap {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for AttrMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<AttrKey, AttrValue>::deserialize(deserializer)
            .map(|map| map.into_iter().collect())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) enum AttrValue {
    /// Most are a class or a number, short enough to need no allocation.
    String(CompactString),
    Int(i64),
    UInt(u64),
    Double(f64),
    Bool(bool),
}

impl AttrValue {
    fn mvt(&self) -> MvtValueRef<'_> {
        match self {
            Self::String(v) => MvtValueRef::String(v),
            Self::Int(v) => MvtValueRef::SInt(*v),
            Self::UInt(v) => MvtValueRef::UInt(*v),
            Self::Double(v) => MvtValueRef::Double(*v),
            Self::Bool(v) => MvtValueRef::Bool(*v),
        }
    }
}

/// What an archive says besides its tiles: its header fields and metadata.
pub(super) struct ArchiveHeader<'a> {
    pub bounds: CompileBounds,
    pub center: ArchiveCenter,
    pub options: &'a ArchiveOptions,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// The layers the metadata declares: the profile's (in `LAYERS` order,
    /// or the schema's), then the data layers.
    pub layers: &'a [&'a str],
    /// The configured schema the tiles follow, or `None` for OpenMapTiles,
    /// whose post-processing and metadata apply only then.
    pub schema: Option<&'a super::schema::Schema>,
    /// The ids of the supplemental datasets left out, for the metadata.
    pub omitted_sources: &'a [&'static str],
    /// How current the OSM data is, for the metadata.
    pub osm_data: &'a super::OsmDataInfo,
    /// The metadata's `data_layers`: what each data layer was read from.
    pub data_layers: &'a [serde_json::Value],
}

#[cfg(test)]
impl ArchiveHeader<'static> {
    /// Default options and a center at 0 0, for tests.
    pub fn for_test(bounds: CompileBounds, min_zoom: u8, max_zoom: u8) -> Self {
        static OPTIONS: std::sync::LazyLock<ArchiveOptions> =
            std::sync::LazyLock::new(ArchiveOptions::default);
        static OSM_DATA: super::OsmDataInfo = super::OsmDataInfo {
            replication_timestamp: None,
            replication_sequence_number: None,
            replication_base_url: None,
        };
        Self {
            bounds,
            center: ArchiveCenter {
                longitude: 0.0,
                latitude: 0.0,
                zoom: min_zoom,
            },
            options: &OPTIONS,
            min_zoom,
            max_zoom,
            layers: &super::LAYERS,
            schema: None,
            omitted_sources: &[],
            osm_data: &OSM_DATA,
            data_layers: &[],
        }
    }
}

pub(super) struct Store {
    directory: PathBuf,
    /// Locked while this compile uses the scratch directory (see `new`).
    _lock: File,
    runs: Vec<PathBuf>,
    /// Uncompressed bytes the sorters spilled, for the merge's progress.
    spilled: Arc<AtomicU64>,
    sequence: usize,
    fields: BTreeMap<String, BTreeMap<String, String>>,
    zooms: BTreeMap<String, (u8, u8)>,
    /// Set once the runs are checkpointed (`checkpoint`): the merge then
    /// records each of its passes, and the runs stay when the compile fails.
    checkpoints: Option<crate::resume::Checkpoints>,
}

/// Global insertion order of a record: the profile source's ordinal, the
/// feature's position in that source's output, then the record's position in
/// that feature's emission. It is the last `SortKey` component, so the merged
/// order equals serial insertion order however records were rendered, spilled,
/// or distributed across workers. Source ordinals only need to be unique and
/// ordered, not dense, so workers derive them without a shared counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Seq {
    pub source: u64,
    pub feature: u32,
    pub record: u32,
}

/// Order-independent metadata of the records one worker rendered. Sequence
/// numbers recover the one order-sensitive rule: a synthesized rank default
/// counts only when it precedes every explicit `rank` attribute.
#[derive(Default)]
pub(super) struct MetadataSummary {
    /// The layers and attributes of the tables, by their places there, which
    /// is nearly everything: `fold` moves them into the maps below. Empty
    /// until the first one, then as long as `LAYER_NAMES`.
    known: Vec<LayerSummary>,
    fields: BTreeMap<AttrKey, BTreeMap<AttrKey, FieldSummary>>,
    zooms: BTreeMap<AttrKey, (u8, u8)>,
}
#[derive(Clone, Default)]
struct LayerSummary {
    zooms: Option<(u8, u8)>,
    /// Empty until a record's fields are noted, then as long as `ATTR_KEYS`.
    fields: Vec<FieldSummary>,
}
#[derive(Clone, Default)]
struct FieldSummary {
    default_at: Option<Seq>,
    explicit: Option<&'static str>,
    explicit_at: Option<Seq>,
}
impl FieldSummary {
    fn note(&mut self, kind: &'static str, seq: Seq) {
        if self.explicit != Some(kind) {
            self.explicit = merge_kind(self.explicit, Some(kind));
        }
        if self.explicit_at.is_none_or(|at| seq < at) {
            self.explicit_at = Some(seq);
        }
    }
    fn note_default(&mut self, seq: Seq) {
        self.default_at = earliest(self.default_at, Some(seq));
    }
}
fn earliest(a: Option<Seq>, b: Option<Seq>) -> Option<Seq> {
    a.into_iter().chain(b).min()
}
fn merge_kind(a: Option<&'static str>, b: Option<&'static str>) -> Option<&'static str> {
    match (a, b) {
        (Some(a), Some(b)) if a != b => Some("String"),
        (a, b) => a.or(b),
    }
}
impl LayerSummary {
    fn note_zoom(&mut self, zoom: u8) {
        let zooms = self.zooms.get_or_insert((zoom, zoom));
        *zooms = (zooms.0.min(zoom), zooms.1.max(zoom));
    }
}
impl MetadataSummary {
    fn known_layer(&mut self, layer: &str) -> Option<&mut LayerSummary> {
        let layer = layer_id(layer)?;
        if self.known.is_empty() {
            self.known.resize_with(LAYER_NAMES.len(), Default::default);
        }
        self.known.get_mut(usize::from(layer))
    }

    /// Notes the record's layer at its zoom, as `observe` does, but not its
    /// fields: for a record whose fields an earlier sequence already showed.
    pub(super) fn observe_zoom(&mut self, record: &Record) {
        if let Some(layer) = self.known_layer(&record.layer) {
            layer.note_zoom(record.zoom);
            return;
        }
        let zooms = self
            .zooms
            .entry(record.layer.clone())
            .or_insert((record.zoom, record.zoom));
        *zooms = (zooms.0.min(record.zoom), zooms.1.max(record.zoom));
    }

    /// Notes the record's layer, zoom and fields. `attrs` holds its
    /// attributes encoded, whose key stream says all this needs.
    pub(super) fn observe(&mut self, record: &Record, seq: Seq, attrs: &AttrParts) {
        let rank = record.rank.then_some("rank");
        if let Some(layer) = self.known_layer(&record.layer) {
            layer.note_zoom(record.zoom);
            let fields = &mut layer.fields;
            if fields.is_empty() {
                fields.resize_with(ATTR_KEYS.len(), Default::default);
            }
            let mut others = false;
            for (key, kind) in attrs.fields() {
                match key {
                    FieldKey::Known(index) => fields[index].note(kind, seq),
                    FieldKey::Named(_) => others = true,
                }
            }
            if let Some(index) = rank.and_then(attr_key_index) {
                fields[index].note_default(seq);
            }
            if !others {
                return;
            }
        } else {
            self.observe_zoom(record);
        }
        // A layer or attributes outside the tables, which only a schema of
        // the user's own has.
        let known_layer = layer_id(&record.layer).is_some();
        let fields = self.fields.entry(record.layer.clone()).or_default();
        for (key, kind) in attrs.fields() {
            let key = match key {
                FieldKey::Known(_) if known_layer => continue,
                FieldKey::Known(index) => AttrKey::Borrowed(ATTR_KEYS[index]),
                FieldKey::Named(name) => AttrKey::Owned(name.to_owned()),
            };
            if !key.starts_with('_') {
                fields.entry(key).or_default().note(kind, seq);
            }
        }
        if let Some(rank) = rank
            && !known_layer
        {
            fields.entry(rank.into()).or_default().note_default(seq);
        }
    }

    /// Moves what `known` holds into the maps.
    fn fold(&mut self) {
        for (layer, summary) in std::mem::take(&mut self.known).into_iter().enumerate() {
            let layer = LAYER_NAMES[layer];
            if let Some(zooms) = summary.zooms {
                self.zooms.insert(layer.into(), zooms);
            }
            if summary.fields.is_empty() {
                continue;
            }
            let fields = self.fields.entry(layer.into()).or_default();
            for (key, field) in ATTR_KEYS.into_iter().zip(summary.fields) {
                let noted = field.explicit_at.is_some() || field.default_at.is_some();
                if noted && !key.starts_with('_') {
                    fields.insert(key.into(), field);
                }
            }
        }
    }

    pub(super) fn merge(&mut self, mut other: MetadataSummary) {
        self.fold();
        other.fold();
        for (layer, (min, max)) in other.zooms {
            self.zooms
                .entry(layer)
                .and_modify(|range| {
                    range.0 = range.0.min(min);
                    range.1 = range.1.max(max);
                })
                .or_insert((min, max));
        }
        for (layer, fields) in other.fields {
            let target = self.fields.entry(layer).or_default();
            for (key, field) in fields {
                let target = target.entry(key).or_default();
                target.default_at = earliest(target.default_at, field.default_at);
                target.explicit = merge_kind(target.explicit, field.explicit);
                target.explicit_at = earliest(target.explicit_at, field.explicit_at);
            }
        }
    }

    pub(super) fn apply(mut self, store: &mut Store) {
        self.fold();
        for (layer, (min, max)) in self.zooms {
            store
                .zooms
                .entry(layer.into_owned())
                .and_modify(|range| {
                    range.0 = range.0.min(min);
                    range.1 = range.1.max(max);
                })
                .or_insert((min, max));
        }
        for (layer, fields) in self.fields {
            let target = store.fields.entry(layer.into_owned()).or_default();
            for (key, field) in fields {
                let mut kind = field.explicit;
                if field
                    .default_at
                    .is_some_and(|d| field.explicit_at.is_none_or(|e| d < e))
                {
                    kind = merge_kind(Some("Number"), kind);
                }
                if let Some(kind) = kind {
                    target
                        .entry(key.into_owned())
                        .and_modify(|old| {
                            if old != kind {
                                *old = "String".into();
                            }
                        })
                        .or_insert_with(|| kind.into());
                }
            }
        }
    }
}

pub(super) fn order(a: &Record, b: &Record) -> Ordering {
    a.tile_id
        .cmp(&b.tile_id)
        .then_with(|| layer_order(&a.layer, &b.layer))
        .then_with(|| a.sort_key.cmp(&b.sort_key))
        .then_with(|| a.id.cmp(&b.id))
}

/// Two layer names in text order. Records of one tile layer share the same
/// static name, so that case is settled without comparing the bytes.
#[inline]
fn layer_order(a: &str, b: &str) -> Ordering {
    if std::ptr::eq(a, b) {
        Ordering::Equal
    } else {
        a.cmp(b)
    }
}

// A record's size, for the sort budget and the merge's progress, is that of a
// frame: a magic byte, the header length, the header, then the payload's
// parts (see `record_codec::split_payload`). The header holds the parts'
// lengths and the sort key as varints. Run files store records differently
// (see `spill`).
pub(super) const LAYER_VERBATIM: u8 = 0xFF;
pub(super) const MAX_LAYER_BYTES: usize = 128;
/// At least what a record's frames take besides its parts and layer name.
const MAX_FRAME_OVERHEAD: usize = 128;

/// A layer name. The 16 OMT layers are table indices that sort like their
/// names, so comparing two of them is a byte comparison; any other name is
/// kept as text and compared as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Layer {
    Known(u8),
    Other(Box<str>),
}
impl Layer {
    pub(super) fn new(name: &str) -> Self {
        layer_id(name).map_or_else(|| Self::Other(name.into()), Self::Known)
    }
    fn name(&self) -> &str {
        match self {
            Self::Known(id) => LAYER_NAMES[usize::from(*id)],
            Self::Other(name) => name,
        }
    }
    fn into_name(self) -> AttrKey {
        match self {
            Self::Known(id) => AttrKey::Borrowed(LAYER_NAMES[usize::from(id)]),
            Self::Other(name) => AttrKey::Owned(name.into_string()),
        }
    }
    /// The layer's table index, or `LAYER_VERBATIM`.
    fn index(&self) -> u8 {
        match self {
            Self::Known(id) => *id,
            Self::Other(_) => LAYER_VERBATIM,
        }
    }
}
impl Ord for Layer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Known(a), Self::Known(b)) => a.cmp(b),
            _ => self.name().cmp(other.name()),
        }
    }
}
impl PartialOrd for Layer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SortKey {
    pub tile_id: u64,
    pub layer: Layer,
    pub sort_key: i64,
    pub id: u64,
    pub seq: Seq,
}
impl SortKey {
    #[cfg(test)]
    fn of(record: &Record, seq: Seq) -> Self {
        Self {
            tile_id: record.tile_id,
            layer: Layer::new(&record.layer),
            sort_key: record.sort_key,
            id: record.id,
            seq,
        }
    }
}
/// A record on its own, as an intermediate merge passes it on: its sort key,
/// and its payload still split (`Payload`). The final merge passes on whole
/// blocks (`Slice`).
pub(super) struct EncodedRecord {
    pub key: SortKey,
    pub payload: Payload,
}
impl EncodedRecord {
    #[cfg(test)]
    pub(super) fn encode(record: &Record, seq: Seq) -> Result<Self, String> {
        check_layer(record)?;
        let mut parts: Parts = Default::default();
        encode_split(record, &mut parts);
        check_parts(&parts.each_ref().map(Vec::as_slice))?;
        Ok(Self {
            key: SortKey::of(record, seq),
            payload: Payload::of_parts(parts.each_ref().map(Vec::as_slice)),
        })
    }
    #[cfg(test)]
    pub(super) fn decode(self) -> Result<Record, String> {
        decode_split(
            self.payload.parts(),
            self.key.tile_id,
            self.key.layer.into_name(),
            self.key.sort_key,
            self.key.id,
            None,
        )
    }
}
/// What a layer's records are decoded from: a payload's parts, and the
/// record's sort key and id.
type EncodedParts<'a> = ([&'a [u8]; PAYLOAD_STREAMS], i64, u64);

/// Decodes a layer's records. Those with the attributes of the one before
/// them share its map: most buildings of a tile have the same few.
fn decode_layer<'a>(
    tile_id: u64,
    layer: &Layer,
    encoded: impl ExactSizeIterator<Item = EncodedParts<'a>>,
) -> Result<Vec<Record>, String> {
    let mut records = Vec::<Record>::with_capacity(encoded.len());
    let mut previous = None;
    for (parts, sort_key, id) in encoded {
        let attrs = match (&previous, records.last_mut()) {
            (Some(previous), Some(last)) if same_attrs(previous, &parts) => {
                Some(last.attrs.share())
            }
            _ => None,
        };
        let layer = layer.clone().into_name();
        records.push(decode_split(parts, tile_id, layer, sort_key, id, attrs)?);
        previous = Some(parts);
    }
    Ok(records)
}
/// Refuses a record whose layer name is too long for a frame.
#[cfg(test)]
fn check_layer(record: &Record) -> Result<(), String> {
    if layer_id(&record.layer).is_none() && record.layer.len() > MAX_LAYER_BYTES {
        return Err("OMT sort layer exceeds frame limit".into());
    }
    Ok(())
}
/// Refuses a payload, given as its parts, over the record limit.
#[cfg(test)]
fn check_parts(parts: &[&[u8]; PAYLOAD_STREAMS]) -> Result<(), String> {
    if parts.iter().map(|part| part.len()).sum::<usize>() > MAX_RECORD_BYTES {
        return Err("OMT record exceeds bounded record limit".into());
    }
    Ok(())
}
/// One worker's in-memory run buffer. Full buffers are sorted and spilled to
/// run files by the owning thread; unfinished runs are deleted on drop.
///
/// Records are kept as frames, one after another in `frames`, with a 12-byte
/// sort entry each. A feature's records have most of what they hold in
/// common, so that is kept once, in a shared frame before the first of them,
/// which the others point back to: a record costs its geometry, a few bytes
/// more and its entry. Its coordinates are encoded straight into the buffer
/// (`record_codec::encode_split_head`), and a spill copies its parts into the
/// run's streams as they are.
pub(super) struct Sorter {
    directory: PathBuf,
    worker: usize,
    /// Frame bytes this buffer holds before it spills; see `SortBudget`.
    budget: usize,
    limits: Arc<SortBudget>,
    frames: Vec<u8>,
    entries: Vec<SortEntry>,
    /// The most entries this buffer holds before it spills, once its budget
    /// has grown: what is reserved for them, so that they never move.
    max_entries: usize,
    /// The shared frame written last, for the records that follow.
    shared: Option<Shared>,
    /// Whether the buffered records arrived in sequence order, as a worker's
    /// usually do: then equal keys apart from the sequence sort by their
    /// place in `frames`, without reading the sequences back.
    in_order: bool,
    /// Whether a buffered record's layer is outside the table, which the
    /// sort then reads from its frame.
    verbatim: bool,
    last_seq: Option<Seq>,
    /// The parts of the record being added, but for its coordinates and
    /// attributes.
    scratch: HeadParts,
    runs: Vec<PathBuf>,
    /// Frame bytes and records this sorter has spilled.
    spilled_frames: u64,
    spilled_records: u64,
    spilled: Arc<AtomicU64>,
}

/// What a shared frame holds, and where it is.
struct Shared {
    offset: usize,
    /// The layer's table index, or `LAYER_VERBATIM`.
    layer: u8,
    sort_key: i64,
    id: u64,
    source: u64,
    feature: u32,
    /// The attributes' `AttrParts::version`.
    attrs: u64,
}

// The largest frame buffer a worker grows to. Frame offsets are 32-bit, and
// one sort of more than this takes long enough to stall the worker's share
// of the rendering noticeably.
const MAX_FRAME_BUDGET: usize = 2 << 30;
// Without an estimate of the compile's size, the workers keep their starting
// buffers until they have spilled this many runs between them. Below it the
// final merge takes every run in one pass, so larger buffers would only add
// memory; above it the compile is headed for more runs than one merge takes.
const GROW_AFTER_RUNS: usize = 64;
/// With an estimate, the workers aim for this many runs in all: three quarters
/// of the final merge's fan-in, which leaves the rest for each worker's last,
/// partial run and for an estimate that falls short. The buffers are most of
/// what a large compile holds, and their size goes with its inverse.
fn target_runs() -> usize {
    merge_fan_in() * 3 / 4
}
// With an estimate, buffers keep the floor until this many runs, so that a
// compile whose estimate is far too large (a small area of a large extract)
// spills a few runs before any buffer grows.
const PLAN_AFTER_RUNS: usize = 16;

/// How large the workers' sort buffers may grow.
///
/// Every worker starts with `floor` frame bytes. Given an estimate of the
/// frame bytes the whole compile spills, a buffer grows only as far as it
/// must for the compile to end near `target_runs` runs: the estimated bytes
/// still to come, spread over the runs still to spill. Near and past the
/// estimate, at least a quarter of what was spilled is taken to be still to
/// come. So the buffers grow with the compile's
/// size divided by the merge's fan-in, not with the compile's size: a
/// country's buffers stay at tens of MiB where they used to grow to half of
/// what the workers had spilled.
///
/// Without an estimate, once the workers have spilled `GROW_AFTER_RUNS`
/// runs between them, each worker's next buffer is as large as everything it
/// has spilled so far.
///
/// Either way a buffer is never more than doubled at once, nor larger than
/// its share of the sort memory. A small extract keeps the floor, its run
/// count and its peak memory; a large one ends with about `target_runs`
/// runs, or, when memory caps the buffers, more, and the merge combines the
/// small early runs first (`Store::finish`), rather than every record twice
/// or more.
#[derive(Debug)]
pub(super) struct SortBudget {
    floor: usize,
    /// Bytes each worker may hold in frames and sort entries together. The
    /// read stage may lower or raise it once the extract is indexed.
    worker_memory: AtomicUsize,
    /// Frame bytes the whole compile is expected to spill.
    expected: Option<u64>,
    /// The runs to end near, given an estimate.
    target: usize,
    runs: AtomicUsize,
    /// Frame bytes all workers have spilled.
    spilled: AtomicU64,
}

impl SortBudget {
    /// `floor` frame bytes per worker, growing as far as `memory` bytes split
    /// among `workers`; `memory` below the floors keeps the floor.
    pub(super) fn new(floor: usize, memory: Option<u64>, workers: usize) -> Self {
        let worker_memory = memory.map_or(0, |memory| {
            usize::try_from(memory / workers.max(1) as u64).unwrap_or(usize::MAX)
        });
        Self {
            floor: floor.max(1),
            worker_memory: AtomicUsize::new(worker_memory),
            expected: None,
            target: target_runs(),
            runs: AtomicUsize::new(0),
            spilled: AtomicU64::new(0),
        }
    }
    /// Lets the buffers together hold `memory` bytes from the next spill on,
    /// split among `workers`. Buffers already larger shrink at their next
    /// spill only as far as `after_spill` brings them, never below the floor.
    pub(super) fn resize(&self, memory: u64, workers: usize) {
        let worker_memory = usize::try_from(memory / workers.max(1) as u64).unwrap_or(usize::MAX);
        self.worker_memory
            .store(worker_memory, AtomicOrdering::Relaxed);
    }
    /// Sizes the buffers for a compile expected to spill about `frames`
    /// frame bytes in all.
    pub(super) fn expecting(mut self, frames: Option<u64>) -> Self {
        self.expected = frames;
        self
    }
    /// A budget that stays at `bytes`.
    #[cfg(test)]
    pub(super) fn fixed(bytes: usize) -> Arc<Self> {
        Arc::new(Self::new(bytes, None, 1))
    }

    /// The frame budget for a sorter's next run, after it spilled a run of
    /// `run_frames` on a budget of `current` (`spilled_*` count all of the
    /// sorter's runs).
    fn after_spill(
        &self,
        current: usize,
        run_frames: u64,
        spilled_frames: u64,
        spilled_records: u64,
    ) -> usize {
        let runs = self.runs.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        let total = self.spilled.fetch_add(run_frames, AtomicOrdering::Relaxed) + run_frames;
        let growing = match self.expected {
            Some(_) => runs >= PLAN_AFTER_RUNS,
            None => runs >= GROW_AFTER_RUNS,
        };
        if !growing || spilled_frames == 0 {
            return current;
        }
        // A record costs its frame and its entry, with room for a quarter
        // more entries than the records so far had for their frames.
        let entry_bytes = max_entries(spilled_frames, spilled_frames, spilled_records) as u128
            * size_of::<SortEntry>() as u128;
        let frames = spilled_frames as u128;
        let worker_memory = self.worker_memory.load(AtomicOrdering::Relaxed);
        let ceiling = worker_memory as u128 * frames / (frames + entry_bytes);
        let ceiling = (ceiling.min(MAX_FRAME_BUDGET as u128) as usize).max(self.floor);
        let doubled = usize::try_from(spilled_frames).unwrap_or(usize::MAX);
        let Some(expected) = self.expected else {
            return doubled.max(current).min(ceiling);
        };
        // However far past the estimate, a quarter more is still to come.
        let expected = expected.max(total.saturating_add(total / 4));
        let slots = self.target.saturating_sub(runs).max(1) as u64;
        let needed = usize::try_from((expected - total).div_ceil(slots)).unwrap_or(usize::MAX);
        if needed <= current {
            return current;
        }
        needed.min(doubled.max(current)).min(ceiling)
    }
}

/// The sort entries to reserve beside `budget` frame bytes, for records like
/// the `records` that took `frames` bytes: a quarter more than they need.
/// Smaller records than that spill by their count, so that a buffer never
/// takes more than its share.
fn max_entries(budget: u64, frames: u64, records: u64) -> usize {
    let entries = u128::from(budget) * u128::from(records) / u128::from(frames.max(1));
    usize::try_from(entries + entries / 4 + 1).unwrap_or(usize::MAX)
}

/// Where a buffered record sorts: its tile and layer, and its frame, which
/// holds the rest of the sort key. A spill orders the entries by tile and
/// layer, then each layer of a tile by what its frames say, so the entries
/// stay small: with the frames they are most of what a compile holds.
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
struct SortEntry {
    /// The tile ID above the layer's table index, or above `LAYER_VERBATIM`
    /// for a named layer.
    tile_layer: u64,
    offset: u32,
}

/// A buffered record, read back from its frame and the shared one.
struct Frame<'a> {
    layer: Option<&'a str>,
    sort_key: i64,
    id: u64,
    seq: Seq,
    parts: [&'a [u8]; PAYLOAD_STREAMS],
}

/// A shared frame, read back. It is the layer's table index (or
/// `LAYER_VERBATIM` and the name), the sort key, the feature ID, the source
/// less the one its ID stands for (`ingest::ordinal_of_feature_id`), the
/// feature's sequence, then the lengths of the attribute keys and values and
/// these.
struct SharedFrame<'a> {
    layer: Option<&'a str>,
    sort_key: i64,
    id: u64,
    rest: Reader<'a>,
}

const FRAME_ERROR: &str = "Sorter frames are written by Sorter::add";

impl<'a> SharedFrame<'a> {
    fn at(frames: &'a [u8]) -> Self {
        let parse = || -> Result<Self, String> {
            let mut reader = Reader::new(frames);
            let layer = match reader.u8()? {
                LAYER_VERBATIM => Some(reader.str()?),
                _ => None,
            };
            Ok(Self {
                layer,
                sort_key: reader.zigzag()?,
                id: reader.varint()?,
                rest: reader,
            })
        };
        parse().expect(FRAME_ERROR)
    }
}

impl<'a> Frame<'a> {
    /// The shared frame of the record whose frame starts at `offset`.
    fn shared(frames: &'a [u8], offset: usize) -> SharedFrame<'a> {
        let back = Reader::new(&frames[offset..]).varint().expect(FRAME_ERROR);
        SharedFrame::at(&frames[offset - back as usize..])
    }

    /// Reads the frame at `offset`, which `Sorter::add` wrote: how far back
    /// its shared frame starts, the record's sequence and the lengths of the
    /// parts before it, which are the coordinates, the counts and the meta.
    fn at(frames: &'a [u8], offset: usize) -> Self {
        let parse = || -> Result<Self, String> {
            let mut reader = Reader::new(&frames[offset..]);
            let mut length = || {
                let value = reader.varint()?;
                usize::try_from(value).map_err(|e| e.to_string())
            };
            let back = length()?;
            let record = length()?;
            let (coords, counts, meta) = (length()?, length()?, length()?);
            let shared = SharedFrame::at(&frames[offset - back..]);
            let mut rest = shared.rest;
            let expected = super::ingest::ordinal_of_feature_id(shared.id).unwrap_or(0);
            let source = expected.wrapping_add(rest.zigzag()? as u64);
            let feature = u32::try_from(rest.varint()?).map_err(|e| e.to_string())?;
            let (keys, values) = (rest.varint()?, rest.varint()?);
            let mut part = |len: u64| rest.take(usize::try_from(len).map_err(|e| e.to_string())?);
            let (keys, values) = (part(keys)?, part(values)?);
            let (parts, meta) = frames[..offset].split_at(offset - meta);
            let (parts, counts) = parts.split_at(parts.len() - counts);
            let coords = &parts[parts.len() - coords..];
            Ok(Self {
                layer: shared.layer,
                sort_key: shared.sort_key,
                id: shared.id,
                seq: Seq {
                    source,
                    feature,
                    record: u32::try_from(record).map_err(|e| e.to_string())?,
                },
                parts: [meta, counts, coords, keys, values],
            })
        };
        parse().expect(FRAME_ERROR)
    }
}

/// Asks for the cache line of `frames` at `offset`, which a spill reads soon:
/// it reads the buffer in sorted order, so nearly every record is somewhere
/// else in memory, and a large buffer is far larger than the caches.
#[inline(always)]
fn prefetch(frames: &[u8], offset: usize) {
    #[cfg(target_arch = "x86_64")]
    if offset < frames.len() {
        // SAFETY: a prefetch only hints the cache; the pointer is in bounds.
        unsafe {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            _mm_prefetch::<_MM_HINT_T0>(frames.as_ptr().add(offset).cast::<i8>());
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (frames, offset);
}

impl SortEntry {
    /// The highest tile ID an entry holds, far above zoom 16's last.
    const MAX_TILE_ID: u64 = u64::MAX >> 8;

    fn new(tile_id: u64, layer: u8, offset: u32) -> Result<Self, String> {
        if tile_id > Self::MAX_TILE_ID {
            return Err(format!("OMT sort tile ID {tile_id} is out of range"));
        }
        Ok(Self {
            tile_layer: tile_id << 8 | u64::from(layer),
            offset,
        })
    }
    fn tile_id(self) -> u64 {
        self.tile_layer >> 8
    }
    fn layer(self) -> u8 {
        self.tile_layer as u8
    }
    fn layer_name(self, frames: &[u8]) -> &str {
        match self.layer() {
            LAYER_VERBATIM => Frame::shared(frames, self.offset as usize)
                .layer
                .unwrap_or_default(),
            id => LAYER_NAMES[usize::from(id)],
        }
    }
    /// Whether `other` is of the same tile and layer.
    fn same_layer(self, other: Self, frames: &[u8]) -> bool {
        self.tile_layer == other.tile_layer
            && (self.layer() != LAYER_VERBATIM
                || self.layer_name(frames) == other.layer_name(frames))
    }

    /// The whole sort key, with what the frame holds of it.
    fn key(self, frame: &Frame<'_>) -> SortKey {
        SortKey {
            tile_id: self.tile_id(),
            layer: frame
                .layer
                .map_or(Layer::Known(self.layer()), |name| Layer::Other(name.into())),
            sort_key: frame.sort_key,
            id: frame.id,
            seq: frame.seq,
        }
    }
}

impl Sorter {
    /// Adds `record`, whose attributes `attrs` holds encoded
    /// (`record_codec::encode_split_attrs`), as records that share them can.
    pub(super) fn add_record(
        &mut self,
        record: &Record,
        seq: Seq,
        attrs: &AttrParts,
    ) -> Result<(), String> {
        #[cfg(debug_assertions)]
        {
            let mut own = AttrParts::default();
            super::record_codec::encode_split_attrs(&record.attrs, &mut own);
            debug_assert!(own.keys == attrs.keys && own.values == attrs.values);
        }
        let attr_bytes = attrs.keys.len() + attrs.values.len();
        self.make_room(
            super::record_codec::head_bytes_bound(record)
                + attr_bytes
                + record.layer.len()
                + MAX_FRAME_OVERHEAD,
        )?;
        let layer = match &self.shared {
            Some(shared)
                if shared.source == seq.source
                    && shared.feature == seq.feature
                    && shared.attrs == attrs.version()
                    && shared.sort_key == record.sort_key
                    && shared.id == record.id =>
            {
                // A feature has one layer.
                debug_assert!(
                    layer_id(&record.layer).is_none_or(|layer| layer == shared.layer),
                    "a feature with records of two layers"
                );
                shared.layer
            }
            _ => {
                let layer = Layer::new(&record.layer);
                let (sort_key, id) = (record.sort_key, record.id);
                self.push_shared(&layer, sort_key, id, seq, &attrs.keys, &attrs.values)?;
                let layer = layer.index();
                self.shared = self.shared.take().map(|shared| Shared {
                    attrs: attrs.version(),
                    ..shared
                });
                layer
            }
        };
        let start = self.frames.len();
        let mut scratch = std::mem::take(&mut self.scratch);
        encode_split_head(record, &mut scratch, &mut self.frames);
        let coords = self.frames.len() - start;
        let bytes = coords + scratch.meta.len() + scratch.counts.len() + attr_bytes;
        let added = if bytes > MAX_RECORD_BYTES {
            self.frames.truncate(start);
            Err("OMT record exceeds bounded record limit".into())
        } else {
            self.push_frame(
                record.tile_id,
                layer,
                seq,
                coords,
                &scratch.counts,
                &scratch.meta,
            )
        };
        self.scratch = scratch;
        added
    }
    #[cfg(test)]
    pub(super) fn add(&mut self, record: EncodedRecord) -> Result<(), String> {
        let (key, [meta, counts, coords, keys, values]) = (&record.key, record.payload.parts());
        self.make_room(record.payload.len() + MAX_LAYER_BYTES + MAX_FRAME_OVERHEAD)?;
        self.push_shared(&key.layer, key.sort_key, key.id, key.seq, keys, values)?;
        self.frames.extend_from_slice(coords);
        let layer = key.layer.index();
        self.push_frame(key.tile_id, layer, key.seq, coords.len(), counts, meta)
    }
    /// Spills the buffer when it might not hold a record of `bytes` more.
    fn make_room(&mut self, bytes: usize) -> Result<(), String> {
        let full = self.frames.len().saturating_add(bytes) > self.budget
            || self.entries.len() >= self.max_entries;
        if full && !self.entries.is_empty() {
            self.spill()?;
        }
        if self.frames.capacity() == 0 {
            // The buffer fills to the budget before it spills; reserving it
            // whole saves growing (and holding up to twice) as it fills.
            // `spill` reserves budgets grown past this.
            self.frames.reserve(self.budget.min(MAX_RECORD_BYTES));
        }
        Ok(())
    }
    /// Writes the shared frame (`SharedFrame`) of the records that follow.
    fn push_shared(
        &mut self,
        layer: &Layer,
        sort_key: i64,
        id: u64,
        seq: Seq,
        keys: &[u8],
        values: &[u8],
    ) -> Result<(), String> {
        self.shared = Some(Shared {
            offset: self.frames.len(),
            layer: layer.index(),
            sort_key,
            id,
            source: seq.source,
            feature: seq.feature,
            attrs: 0,
        });
        let out = &mut self.frames;
        out.push(layer.index());
        if let Layer::Other(name) = layer {
            if name.len() > MAX_LAYER_BYTES {
                return Err("OMT sort layer exceeds frame limit".into());
            }
            put_varint(out, name.len() as u64);
            out.extend_from_slice(name.as_bytes());
            self.verbatim = true;
        }
        put_varint(out, zigzag(sort_key));
        put_varint(out, id);
        let expected = super::ingest::ordinal_of_feature_id(id).unwrap_or(0);
        put_varint(out, zigzag(seq.source.wrapping_sub(expected) as i64));
        put_varint(out, u64::from(seq.feature));
        put_varint(out, keys.len() as u64);
        put_varint(out, values.len() as u64);
        put_part(out, keys);
        put_part(out, values);
        Ok(())
    }
    /// Finishes the frame of the record whose `coords` bytes of coordinates
    /// were written last, after its shared frame (`Frame::at`).
    fn push_frame(
        &mut self,
        tile_id: u64,
        layer: u8,
        seq: Seq,
        coords: usize,
        counts: &[u8],
        meta: &[u8],
    ) -> Result<(), String> {
        let shared = self.shared.as_ref().expect("written before the record");
        let out = &mut self.frames;
        put_part(out, counts);
        put_part(out, meta);
        let offset =
            u32::try_from(out.len()).map_err(|_| "OMT sort buffer exceeds 4 GiB".to_string())?;
        let entry = SortEntry::new(tile_id, layer, offset)?;
        put_varint(out, (out.len() - shared.offset) as u64);
        put_varint(out, u64::from(seq.record));
        put_varint(out, coords as u64);
        put_varint(out, counts.len() as u64);
        put_varint(out, meta.len() as u64);
        self.in_order &= self.last_seq.is_none_or(|last| last < seq);
        self.last_seq = Some(seq);
        self.entries.push(entry);
        Ok(())
    }
    fn spill(&mut self) -> Result<(), String> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let _phase = crate::profiling::Phase::start("omt_spill_sort_write");
        let profiled = crate::stage_profile::enabled().then(std::time::Instant::now);
        let (frames, in_order) = (&self.frames, self.in_order);
        if self.verbatim {
            self.entries.sort_unstable_by(|a, b| {
                a.tile_id().cmp(&b.tile_id()).then_with(|| {
                    if a.layer() != LAYER_VERBATIM && b.layer() != LAYER_VERBATIM {
                        return a.layer().cmp(&b.layer());
                    }
                    a.layer_name(frames).cmp(b.layer_name(frames))
                })
            });
        } else {
            // Every layer is in the table, whose indexes order as its names.
            self.entries.sort_unstable_by_key(|e| e.tile_layer);
        }
        let path = self.directory.join(format!(
            "run-w{:03}-{:06}.bin",
            self.worker,
            self.runs.len()
        ));
        let mut writer = RunWriter::create(&path)?;
        self.runs.push(path);
        // Then each layer of a tile by the rest of the key. Keys are unique
        // (they end in the insertion sequence), and records buffered in
        // sequence order have their sequences in the order of their frames.
        // The frames are fetched ahead, then the shared frames they name.
        const AHEAD: usize = 24;
        let entries = &self.entries[..];
        let fetch = |index: usize| {
            if let Some(entry) = entries.get(index + AHEAD) {
                // The record's parts come before its frame.
                let offset = entry.offset as usize;
                prefetch(frames, offset);
                prefetch(frames, offset.saturating_sub(64));
            }
            if let Some(entry) = entries.get(index + AHEAD / 2) {
                let offset = entry.offset as usize;
                let back = Reader::new(&frames[offset..]).varint().unwrap_or(0);
                prefetch(frames, offset - back as usize);
            }
        };
        let mut layer = Vec::new();
        let mut start = 0;
        while let Some(&first) = entries.get(start) {
            layer.clear();
            let mut end = start;
            while let Some(entry) = entries.get(end)
                && first.same_layer(*entry, frames)
            {
                fetch(end);
                let shared = Frame::shared(frames, entry.offset as usize);
                layer.push((shared.sort_key, shared.id, entry.offset));
                end += 1;
            }
            start = end;
            if in_order {
                layer.sort_unstable();
            } else {
                let seq = |offset: u32| Frame::at(frames, offset as usize).seq;
                layer.sort_unstable_by(|a, b| {
                    (a.0, a.1)
                        .cmp(&(b.0, b.1))
                        .then_with(|| seq(a.2).cmp(&seq(b.2)))
                });
            }
            for (index, &(_, _, offset)) in layer.iter().enumerate() {
                // A layer of many records has pushed its first ones out of
                // the caches again.
                if layer.len() > 1024
                    && let Some(&(_, _, offset)) = layer.get(index + AHEAD)
                {
                    prefetch(frames, offset as usize);
                    prefetch(frames, (offset as usize).saturating_sub(64));
                }
                let frame = Frame::at(frames, offset as usize);
                writer.write_split(&first.key(&frame), frame.parts)?;
            }
        }
        let spilled = writer.finish()?;
        self.spilled.fetch_add(spilled, AtomicOrdering::Relaxed);
        let run_frames = self.frames.len() as u64;
        self.spilled_frames += run_frames;
        self.spilled_records += self.entries.len() as u64;
        if let Some(started) = profiled {
            crate::stage_profile::add(
                crate::stage_profile::Counter::SpillSortWrite,
                started.elapsed(),
                spilled,
            );
        }
        self.entries.clear();
        self.frames.clear();
        self.shared = None;
        self.in_order = true;
        self.verbatim = false;
        self.last_seq = None;
        let budget = self.limits.after_spill(
            self.budget,
            run_frames,
            self.spilled_frames,
            self.spilled_records,
        );
        if budget > self.budget {
            self.budget = budget;
            // Free the old buffer before reserving the new one, so the two
            // are never held together.
            self.frames = Vec::new();
            self.entries = Vec::new();
            self.max_entries =
                max_entries(budget as u64, self.spilled_frames, self.spilled_records);
            self.frames.reserve_exact(budget);
            self.entries.reserve_exact(self.max_entries);
        }
        Ok(())
    }
    /// Spills the remainder and hands the run files to the caller.
    pub(super) fn finish(mut self) -> Result<Vec<PathBuf>, String> {
        self.spill()?;
        Ok(std::mem::take(&mut self.runs))
    }
}
impl Drop for Sorter {
    fn drop(&mut self) {
        for run in &self.runs {
            let _ = fs::remove_file(run);
        }
    }
}

/// A failed or panicking compile removes the sort directory too, unless its
/// runs are checkpointed for a later compile to resume from.
impl Drop for Store {
    fn drop(&mut self) {
        if self.checkpoints.is_none() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

impl Store {
    /// Claims `temp` for one compile. A lock file beside the sort directory
    /// refuses a second compile given the same scratch directory, and tells a
    /// sort directory left by a killed compile, which is replaced, from one in
    /// use. The lock file itself stays: removing it would let two compiles
    /// lock different files.
    pub fn new(temp: &Path) -> Result<Self, String> {
        let (directory, lock) = Self::lock(temp)?;
        if directory.exists() {
            fs::remove_dir_all(&directory).map_err(|e| {
                format!(
                    "Failed to remove {} left by an interrupted compile: {e}",
                    directory.display()
                )
            })?;
        }
        fs::create_dir(&directory)
            .map_err(|e| format!("Failed to create {}: {e}", directory.display()))?;
        Ok(Self {
            directory,
            _lock: lock,
            runs: vec![],
            spilled: Arc::new(AtomicU64::new(0)),
            sequence: 0,
            fields: BTreeMap::new(),
            zooms: BTreeMap::new(),
            checkpoints: None,
        })
    }

    /// Takes up the runs an interrupted compile checkpointed in `temp`,
    /// finishing or undoing the merge pass it was in, and checks that every
    /// run is there, whole. The checkpoint stays in use: the merge goes on
    /// recording its passes.
    pub(crate) fn resume(
        temp: &Path,
        sort: &crate::resume::SortCheckpoint,
        checkpoints: crate::resume::Checkpoints,
    ) -> Result<Self, String> {
        let (directory, lock) = Self::lock(temp)?;
        let invalid = |why: String| format!("the checkpoint cannot be resumed: {why}");
        let mut runs: Vec<String> = sort.runs.iter().map(|(name, _)| name.clone()).collect();
        if !sort.pending.is_empty() {
            let mut done = vec![];
            for (inputs, output) in &sort.pending {
                let output_path = directory.join(output);
                if inputs.iter().all(|run| directory.join(run).is_file()) {
                    // Interrupted before its runs were removed: merged again.
                    let _ = fs::remove_file(&output_path);
                } else if output_path.is_file() {
                    for run in inputs {
                        let _ = fs::remove_file(directory.join(run));
                    }
                    done.push((inputs, output.clone()));
                } else {
                    return Err(invalid(format!("{output} is missing")));
                }
            }
            for (inputs, output) in done {
                runs.retain(|run| !inputs.contains(run));
                runs.push(output);
            }
        }
        let sizes = sort.runs.iter().cloned().collect::<BTreeMap<_, _>>();
        for run in &runs {
            let path = directory.join(run);
            let bytes = fs::metadata(&path)
                .map_err(|e| invalid(format!("{}: {e}", path.display())))?
                .len();
            if sizes.get(run).is_some_and(|expected| *expected != bytes) {
                return Err(invalid(format!("{} was changed", path.display())));
            }
        }
        // Anything else is a merge output an interrupted pass left unfinished.
        for entry in fs::read_dir(&directory).map_err(|e| invalid(e.to_string()))? {
            let entry = entry.map_err(|e| invalid(e.to_string()))?;
            if !runs.iter().any(|run| entry.file_name() == run.as_str()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let store = Self {
            runs: runs.iter().map(|run| directory.join(run)).collect(),
            directory,
            _lock: lock,
            spilled: Arc::new(AtomicU64::new(sort.spilled)),
            sequence: sort.sequence,
            fields: sort.fields.clone(),
            zooms: sort.zooms.clone(),
            checkpoints: Some(checkpoints),
        };
        if !sort.pending.is_empty() {
            store.commit_sort(&[])?;
        }
        Ok(store)
    }

    /// Syncs the runs to disk and returns what a checkpoint of them records.
    /// From then on the merge records each of its passes in `checkpoints`,
    /// and the runs outlive a failed compile.
    pub(crate) fn checkpoint(
        &mut self,
        checkpoints: crate::resume::Checkpoints,
    ) -> Result<crate::resume::SortCheckpoint, String> {
        for run in &self.runs {
            crate::resume::sync_file(run)?;
        }
        self.checkpoints = Some(checkpoints);
        self.sort_checkpoint(&[])
    }

    fn sort_checkpoint(
        &self,
        pending: &[(Vec<PathBuf>, PathBuf)],
    ) -> Result<crate::resume::SortCheckpoint, String> {
        let name = |path: &Path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        Ok(crate::resume::SortCheckpoint {
            runs: self
                .runs
                .iter()
                .map(|run| Ok((name(run), run_sizes(std::slice::from_ref(run))?[0])))
                .collect::<Result<_, String>>()?,
            pending: pending
                .iter()
                .map(|(inputs, output)| {
                    (inputs.iter().map(|run| name(run)).collect(), name(output))
                })
                .collect(),
            sequence: self.sequence,
            spilled: self.spilled.load(AtomicOrdering::Relaxed),
            fields: self.fields.clone(),
            zooms: self.zooms.clone(),
        })
    }

    /// Records the runs, and the merge pass about to start, when checkpointed.
    fn commit_sort(&self, pending: &[(Vec<PathBuf>, PathBuf)]) -> Result<(), String> {
        match &self.checkpoints {
            Some(checkpoints) => checkpoints.commit_sort(self.sort_checkpoint(pending)?),
            None => Ok(()),
        }
    }

    /// Starts a pass of the intermediate merge as `finish_cached` does, and
    /// stops as a kill would: after merging `groups_done` of its groups, and
    /// with the next group's output half written.
    #[cfg(test)]
    pub(super) fn interrupt_merge_pass(&mut self, groups_done: usize) {
        let plan = merge_plan(&run_sizes(&self.runs).unwrap(), merge_fan_in());
        let groups = plan
            .iter()
            .map(|group| group.iter().map(|&run| self.runs[run].clone()).collect())
            .collect::<Vec<Vec<_>>>();
        let outputs = groups.iter().map(|_| self.next_path()).collect::<Vec<_>>();
        assert!(groups.len() > groups_done, "{} groups", groups.len());
        let pending = groups.iter().cloned().zip(outputs.iter().cloned());
        self.commit_sort(&pending.collect::<Vec<_>>()).unwrap();
        let control = Control::detached();
        merge_groups(
            &groups[..groups_done],
            &outputs[..groups_done],
            1,
            &control,
            true,
        )
        .unwrap();
        fs::write(&outputs[groups_done], b"half a run").unwrap();
    }

    /// Locks the sort directory of `temp` for this compile.
    fn lock(temp: &Path) -> Result<(PathBuf, File), String> {
        let directory = temp.join("omt-tile-sort");
        let lock_path = temp.join("omt-tile-sort.lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("Failed to create {}: {e}", lock_path.display()))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(format!("{} is in use by another compile", temp.display()));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(format!("Failed to lock {}: {e}", lock_path.display()));
            }
        }
        Ok((directory, lock))
    }
    pub(super) fn sorter(&self, worker: usize, limits: &Arc<SortBudget>) -> Sorter {
        Sorter {
            directory: self.directory.clone(),
            worker,
            budget: limits.floor,
            limits: limits.clone(),
            frames: vec![],
            entries: vec![],
            max_entries: usize::MAX,
            in_order: true,
            verbatim: false,
            last_seq: None,
            shared: None,
            scratch: HeadParts::default(),
            runs: vec![],
            spilled_frames: 0,
            spilled_records: 0,
            spilled: self.spilled.clone(),
        }
    }
    pub(super) fn add_runs(&mut self, runs: impl IntoIterator<Item = PathBuf>) {
        self.runs.extend(runs);
    }
    fn next_path(&mut self) -> PathBuf {
        let path = self
            .directory
            .join(format!("merge-{:06}.bin", self.sequence));
        self.sequence += 1;
        path
    }
    /// Writes the archive into `archive`, an empty file or partial archive
    /// the caller owns, and returns the sizes of the tiles written.
    #[cfg(test)]
    pub fn finish(
        self,
        archive: &dyn ArchiveTarget,
        header: &ArchiveHeader,
        threads: usize,
        control: &Control,
    ) -> Result<TileStats, String> {
        self.finish_cached(archive, header, threads, control, None)
    }
    /// As `finish`, reusing layers from an earlier archive and writing a
    /// cache index as `cache` says.
    pub fn finish_cached(
        mut self,
        archive: &dyn ArchiveTarget,
        header: &ArchiveHeader,
        threads: usize,
        control: &Control,
        cache: Option<&mut MergeCache>,
    ) -> Result<TileStats, String> {
        let (bounds, center, options) = (&header.bounds, header.center, header.options);
        let (minzoom, maxzoom) = (header.min_zoom, header.max_zoom);
        // The zoom the post-processing treats as the top, where Planetiler's
        // `config.tolerance` and `minFeatureSize` switch to their max zoom
        // values: the archive's highest zoom, and never below 14.
        let top = maxzoom.max(14);
        if threads == 0 {
            return Err("OMT encoder threads must be positive".into());
        }
        #[cfg(feature = "benchmark-profiling")]
        eprintln!(
            "{}",
            serde_json::json!({"benchmark_counts":"omt_spill_bytes",
            "runs":self.runs.len(),
            "raw_bytes":self.spilled.load(AtomicOrdering::Relaxed),
            "bytes":self.runs.iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum::<u64>()})
        );
        // The final merge reads every record once, and each intermediate pass
        // the records of the runs it merges. Progress counts records as
        // frames, before compression; a run's share of them is taken to be
        // its share of the run files' bytes.
        let run_bytes = self.spilled.load(AtomicOrdering::Relaxed);
        let mut sizes = run_sizes(&self.runs)?;
        let file_bytes = sizes.iter().sum::<u64>();
        let fan_in = merge_fan_in();
        let mut intermediate = 0u64;
        while sizes.len() > fan_in {
            let plan = merge_plan(&sizes, fan_in);
            let merged = plan.iter().map(|group| group_bytes(&sizes, group));
            let merged = merged.collect::<Vec<_>>();
            intermediate += merged.iter().sum::<u64>();
            sizes = unmerged(sizes, &plan);
            sizes.extend(merged);
        }
        let intermediate = (u128::from(run_bytes) * u128::from(intermediate)
            / u128::from(file_bytes.max(1))) as u64;
        control.set_total(run_bytes.saturating_add(intermediate));
        let merge_phase = crate::profiling::Phase::start("omt_intermediate_merge");
        let merge_stage = crate::stage_profile::Stage::start("intermediate_merge");
        while self.runs.len() > fan_in {
            let plan = merge_plan(&run_sizes(&self.runs)?, fan_in);
            let groups = plan
                .iter()
                .map(|group| group.iter().map(|&run| self.runs[run].clone()).collect())
                .collect::<Vec<Vec<_>>>();
            let outputs = groups.iter().map(|_| self.next_path()).collect::<Vec<_>>();
            let pending = groups.iter().cloned().zip(outputs.iter().cloned());
            self.commit_sort(&pending.collect::<Vec<_>>())?;
            let durable = self.checkpoints.is_some();
            // Keys are unique, so any grouping merges to the same record order.
            if let Err(error) = merge_groups(&groups, &outputs, threads, control, durable) {
                // A checkpointed pass is finished or undone on resuming.
                if !durable {
                    for path in &outputs {
                        let _ = fs::remove_file(path);
                    }
                }
                return Err(error);
            }
            // `merge_groups` removed the merged runs.
            self.runs = unmerged(std::mem::take(&mut self.runs), &plan);
            self.runs.extend(outputs);
            self.commit_sort(&[])?;
        }
        drop(merge_phase);
        drop(merge_stage);
        let rules = match header.schema {
            None => LayerRules::OpenMapTiles,
            Some(schema) => LayerRules::Schema(schema),
        };
        let metadata = metadata(
            header.layers,
            header.schema,
            (minzoom, maxzoom),
            &self.fields,
            &self.zooms,
            options,
            header.omitted_sources,
            header.osm_data,
            header.data_layers,
        );
        let mut archive = archive.open_writer(&ArchiveSpec {
            bounds,
            center,
            metadata_json: &metadata,
            min_zoom: minzoom,
            max_zoom: maxzoom,
            tile_format: options.tile_format,
            tile_compression: options.tile_compression,
        })?;
        let mut writing = crate::profiling::Accumulator::new("omt_archive_write");
        let mut stats = TileStatsBuilder::new(TILE_WARNING_BYTES);
        let final_merge = crate::profiling::Phase::start("omt_final_merge_encode_write");
        let final_stage = crate::stage_profile::Stage::start("final_merge");
        let (mut reuse, mut writer, counters) = match cache {
            Some(cache) => (
                cache.reuse.as_mut(),
                cache.writer.as_mut(),
                Some(&cache.counters),
            ),
            None => (None, None, None),
        };
        let hashing = reuse.is_some() || writer.is_some();
        let old_archive = reuse.as_ref().map(|reuse| reuse.archive.clone());
        let encoded = encode_ordered(
            threads,
            Limits {
                window: threads.saturating_mul(TILE_WINDOW_PER_THREAD),
                bytes: CHUNK_BYTES,
                wide_window: threads.saturating_mul(WIDE_WINDOW_PER_THREAD),
                wide_bytes: WIDE_WINDOW_BYTES,
                output: PENDING_OUTPUT_BYTES,
            },
            &|(_, tile, _): &(u64, Option<EncodedTile>, Option<TileEntry>)| {
                tile.as_ref().map_or(0, |tile| tile.bytes.len())
            },
            || {
                (
                    EncodeTimings::new(),
                    crate::profiling::Accumulator::new("omt_encode_tile_inclusive"),
                    None::<File>,
                    EncoderScratch::default(),
                )
            },
            |(timings, inclusive, old_file, scratch), job: TileJob| {
                let id = job.tile.id;
                let reuse = old_archive.as_deref().map(|path| (path, old_file));
                crate::stage_profile::time(crate::stage_profile::Counter::EncodeTile, || {
                    inclusive.measure(|| {
                        encode_job(
                            job,
                            hashing,
                            reuse,
                            counters,
                            timings,
                            scratch,
                            // Unzipped again as written: store, don't compress.
                            match options.tile_compression {
                                crate::TileCompression::None => 0,
                                _ => options.gzip_level,
                            },
                            options.tile_format,
                            rules,
                            top,
                            control,
                        )
                    })
                })
                .map(|(bytes, entry)| (id, bytes, entry))
            },
            |(id, tile, entry): (u64, Option<EncodedTile>, Option<TileEntry>)| {
                if let (Some(writer), Some(entry)) = (writer.as_deref_mut(), &entry) {
                    writer.add(entry)?;
                }
                if let Some(tile) = tile {
                    crate::stage_profile::time(
                        crate::stage_profile::Counter::ArchiveWrite,
                        || writing.measure(|| archive.write_tile(id, &tile.bytes)),
                    )?;
                    let layers = tile
                        .layers
                        .iter()
                        .map(|(name, bytes)| (name.as_str(), *bytes))
                        .collect::<Vec<_>>();
                    stats.add(id, tile.bytes.len() as u64, &layers);
                }
                Ok(())
            },
            |stream| {
                // A checkpointed compile keeps its runs whole for resuming.
                let release = self.checkpoints.is_none();
                merge_prefetched(&self.runs, threads, release, control, |tile| {
                    let old = match reuse.as_deref_mut() {
                        Some(reuse) => reuse.take(tile.id)?,
                        None => None,
                    };
                    let weight = tile.weight;
                    stream.send(TileJob { tile, old }, weight)
                })?;
                Ok(())
            },
        );
        drop(final_merge);
        drop(final_stage);
        if let Err(error) = encoded {
            if self.checkpoints.is_none() {
                for path in &self.runs {
                    let _ = fs::remove_file(path);
                }
            }
            return Err(error);
        }
        let finalizing = crate::profiling::Phase::start("omt_archive_finalize");
        let finalize_stage = crate::stage_profile::Stage::start("finalize_archive");
        archive.finalize()?;
        drop(finalizing);
        drop(finalize_stage);
        for path in std::mem::take(&mut self.runs) {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        fs::remove_dir(&self.directory).map_err(|e| e.to_string())?;
        Ok(stats.finish())
    }
}

/// The sizes of the run files at `runs`.
fn run_sizes(runs: &[PathBuf]) -> Result<Vec<u64>, String> {
    runs.iter()
        .map(|run| {
            fs::metadata(run)
                .map(|metadata| metadata.len())
                .map_err(|e| format!("Failed to read {}: {e}", run.display()))
        })
        .collect()
}

/// The runs, of these `sizes`, that the next intermediate pass merges, as
/// groups of indexes: the fewest and smallest runs whose merging leaves at
/// most `fan_in` runs for the final merge, or all of them, in groups
/// of at most `fan_in`, when one pass can't get that far. Growing sort
/// buffers (`SortBudget`) leave many small early runs and few large ones, so
/// a pass usually rewrites a small part of the records rather than all.
fn merge_plan(sizes: &[u64], fan_in: usize) -> Vec<Vec<usize>> {
    let runs = sizes.len();
    if runs <= fan_in {
        return vec![];
    }
    // Each group of k runs turns into one, so g groups taking
    // runs - fan_in + g runs between them leave exactly fan_in.
    let groups = (runs - fan_in).div_ceil(fan_in - 1);
    let (groups, merged) = if groups <= fan_in {
        (groups, runs - fan_in + groups)
    } else {
        (runs.div_ceil(fan_in), runs)
    };
    let mut order = (0..runs).collect::<Vec<_>>();
    order.sort_by_key(|&run| (sizes[run], run));
    (0..groups)
        .map(|group| order[group * merged / groups..(group + 1) * merged / groups].to_vec())
        .collect()
}

fn group_bytes(sizes: &[u64], group: &[usize]) -> u64 {
    group.iter().map(|&run| sizes[run]).sum()
}

/// The items of `items` that no group of `plan` takes, in their order.
fn unmerged<T>(items: Vec<T>, plan: &[Vec<usize>]) -> Vec<T> {
    let mut merged = vec![false; items.len()];
    for &index in plan.iter().flatten() {
        merged[index] = true;
    }
    items
        .into_iter()
        .zip(merged)
        .filter_map(|(item, merged)| (!merged).then_some(item))
        .collect()
}

/// Merges each group of runs into the matching path in `outputs`, at most
/// `threads` groups at a time, and removes a group's runs once it is merged,
/// so a pass needs scratch space for one group's records twice, not all.
fn merge_groups(
    groups: &[Vec<PathBuf>],
    outputs: &[PathBuf],
    threads: usize,
    control: &Control,
    durable: bool,
) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    let merge_group = |group: usize| -> Result<(), String> {
        let batch = &groups[group];
        let mut writer = RunWriter::create(&outputs[group])?;
        merge_controlled(batch, control, |record| writer.write(&record))?;
        writer.finish()?;
        // A checkpointed merge's output is on disk before its runs go.
        if durable {
            crate::resume::sync_file(&outputs[group])?;
        }
        for run in batch {
            fs::remove_file(run).map_err(|e| format!("Failed to remove {}: {e}", run.display()))?;
        }
        Ok(())
    };
    let results = std::thread::scope(|scope| {
        let workers = (0..threads.min(outputs.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = vec![];
                    loop {
                        let group = next.fetch_add(1, AtomicOrdering::Relaxed);
                        if group >= outputs.len() {
                            return done;
                        }
                        let result = merge_group(group);
                        let failed = result.is_err();
                        done.push((group, result));
                        if failed {
                            next.store(outputs.len(), AtomicOrdering::Relaxed);
                            return done;
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect::<Vec<_>>()
    });
    results
        .into_iter()
        .flatten()
        .filter_map(|(group, result)| result.err().map(|error| (group, error)))
        .min()
        .map_or(Ok(()), |(_, error)| Err(error))
}

// Tiles in flight (dispatched but not yet written) are capped at this many per
// encoder thread, so a slow tile blocks writing but not dispatch of later ones.
const TILE_WINDOW_PER_THREAD: usize = 8;
// Past that, up to this many per thread while the tiles in flight hold at most
// `WIDE_WINDOW_BYTES`: small tiles keep the encoders busy behind a heavy one.
// On a coast, a heavy tile among thousands of cheap sea tiles used to stop
// dispatch within milliseconds, leaving the other encoders idle: an area of
// the Baltic and its coasts spent 27% less time in the stage at 256 than at 8,
// with the encoders 3.6 rather than 2.8 of 4 cores busy. Dense land tiles
// stay within the narrow window, and memory where it was.
const WIDE_WINDOW_PER_THREAD: usize = 256;
const WIDE_WINDOW_BYTES: usize = 16 * 1024 * 1024;
// Encoded tiles waiting for an earlier one before they are written are held
// to this many bytes, whatever the window allows.
const PENDING_OUTPUT_BYTES: usize = 32 * 1024 * 1024;

/// How far `encode_ordered` dispatches ahead of the job being written.
#[derive(Clone, Copy)]
struct Limits {
    /// Jobs in flight (dispatched, not yet written), and the input bytes of
    /// those not yet finished: a job larger than `bytes` runs alone.
    window: usize,
    bytes: usize,
    /// More jobs in flight, up to `wide_window`, while their input bytes stay
    /// within `wide_bytes` and the finished results waiting on an earlier one
    /// weigh at most `output` by `encode_ordered`'s `weigh`.
    wide_window: usize,
    wide_bytes: usize,
    output: usize,
}
impl Limits {
    /// `window` jobs and `bytes`, no wider window, no output limit.
    #[cfg(test)]
    fn narrow(window: usize, bytes: usize) -> Self {
        Self {
            window,
            bytes,
            wide_window: window,
            wide_bytes: 0,
            output: usize::MAX,
        }
    }
}

// The byte budget counts input bytes as `TileRecords::weight` does. A single
// oversized tile still runs, alone: the merge loop holds at most one more tile
// while it assembles the next job.
struct TileJob {
    tile: TileRecords,
    /// The tile in the archive being reused, if any.
    old: Option<OldTile>,
}

/// A tile's records as the merge gathers them: from each run that has any, a
/// piece of a block or of several. The pieces are in order each, not yet
/// merged: whoever encodes the tile does that (`TileRecords::layers`), so
/// that the merge handles blocks, not records.
struct TileRecords {
    id: u64,
    slices: Vec<Slice>,
    /// The bytes of the payloads together.
    payload_bytes: usize,
    /// What the tile holds in memory while it waits, as the encode stream's
    /// byte budget counts it: at z14 a record's key and place in its block
    /// can take more than its payload.
    weight: usize,
}

/// The records of one tile in a block: some of the block's groups.
struct Slice {
    block: Arc<RunBlock>,
    groups: std::ops::Range<usize>,
}

/// A record in the block it was read in.
#[derive(Clone, Copy)]
pub(super) struct RecordRef<'a> {
    pub key: &'a RecordKey,
    block: &'a RunBlock,
    index: u32,
}

impl<'a> RecordRef<'a> {
    /// The payload's parts, one per payload stream.
    pub(super) fn parts(&self) -> [&'a [u8]; PAYLOAD_STREAMS] {
        self.block.parts(self.index)
    }
    fn encoded(&self) -> EncodedParts<'a> {
        (self.parts(), self.key.sort_key, self.key.id)
    }
}

impl TileRecords {
    fn new(id: u64) -> Self {
        Self {
            id,
            slices: Vec::new(),
            payload_bytes: 0,
            weight: 0,
        }
    }

    fn push(&mut self, slice: Slice) -> Result<(), String> {
        for group in &slice.block.groups[slice.groups.clone()] {
            let payload = slice.block.payload_bytes(&group.records);
            self.payload_bytes = self.payload_bytes.saturating_add(payload);
            self.weight = self
                .weight
                .saturating_add(payload + group.records.len() * RunBlock::RECORD_BYTES);
        }
        if self.payload_bytes > MAX_TILE_BYTES {
            return Err("OMT tile exceeds bounded 256MiB record budget".into());
        }
        self.slices.push(slice);
        Ok(())
    }

    /// The tile's layers in name order, each with its records in sort order.
    fn layers(&self) -> Result<Vec<(&Layer, Vec<RecordRef<'_>>)>, String> {
        let mut groups = Vec::new();
        for slice in &self.slices {
            for group in &slice.block.groups[slice.groups.clone()] {
                if group.tile_id != self.id {
                    return Err("OMT tile job contains a different tile".into());
                }
                groups.push((group, &*slice.block));
            }
        }
        // One run's groups are in this order already. Groups of one layer
        // stay in the order of the runs, and of each run's blocks.
        groups.sort_by(|a, b| a.0.layer.cmp(&b.0.layer));
        Ok(groups
            .chunk_by(|a, b| a.0.layer == b.0.layer)
            .map(|groups| {
                let count = groups.iter().map(|(group, _)| group.records.len()).sum();
                let mut records = Vec::with_capacity(count);
                for &(group, block) in groups {
                    records.extend(group.records.clone().map(|index| RecordRef {
                        key: &block.keys[index as usize],
                        block,
                        index,
                    }));
                }
                // Keys are unique. The sort finds the pieces that are in
                // order and merges them.
                if groups.len() > 1 {
                    records.sort_by(|a, b| a.key.cmp(b.key));
                }
                (&groups[0].0.layer, records)
            })
            .collect())
    }
}

/// A finished job: its dispatch index, its input bytes and its result.
type Done<R> = (usize, usize, Result<R, String>);

/// Producer side of `encode_ordered`. Results reach the writer in dispatch
/// order; those that finish early wait in `pending`. The first failure, in
/// dispatch order, raises `failed` and is returned from the call that saw it.
struct Stream<'a, J, R, W> {
    jobs: crossbeam_channel::Sender<(usize, usize, J)>,
    done: crossbeam_channel::Receiver<Done<R>>,
    failed: &'a AtomicBool,
    write: W,
    pending: BTreeMap<usize, (Result<R, String>, usize)>,
    sent: usize,
    written: usize,
    queued_bytes: usize,
    limits: Limits,
    /// The weight `weigh` gives the results in `pending`.
    pending_bytes: usize,
    weigh: &'a dyn Fn(&R) -> usize,
}
impl<J, R, W: FnMut(R) -> Result<(), String>> Stream<'_, J, R, W> {
    /// Queues a job of `bytes` input bytes, first writing finished tiles while
    /// the limits are reached. A job larger than the byte limit is queued only
    /// when nothing else is.
    fn send(&mut self, job: J, bytes: usize) -> Result<(), String> {
        loop {
            let (limits, in_flight) = (self.limits, self.sent - self.written);
            let queued = self.queued_bytes.saturating_add(bytes);
            let narrow = in_flight < limits.window.max(1)
                && (self.queued_bytes == 0 || queued <= limits.bytes);
            let wide = in_flight < limits.wide_window && queued <= limits.wide_bytes;
            if narrow || (wide && self.pending_bytes <= limits.output) {
                break;
            }
            self.receive()?;
        }
        self.jobs
            .send((self.sent, bytes, job))
            .map_err(|_| self.stop("OMT tile encoders stopped unexpectedly".into()))?;
        self.sent += 1;
        self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        while let Ok(done) = self.done.try_recv() {
            self.accept(done)?;
        }
        Ok(())
    }
    /// Writes every remaining result.
    fn finish(&mut self) -> Result<(), String> {
        while self.written < self.sent {
            self.receive()?;
        }
        Ok(())
    }
    fn receive(&mut self) -> Result<(), String> {
        let done = self
            .done
            .recv()
            .map_err(|_| self.stop("OMT tile encoders stopped unexpectedly".into()))?;
        self.accept(done)
    }
    fn accept(&mut self, (index, bytes, result): Done<R>) -> Result<(), String> {
        self.queued_bytes -= bytes;
        let weight = result.as_ref().map_or(0, self.weigh);
        self.pending_bytes += weight;
        self.pending.insert(index, (result, weight));
        while let Some((result, weight)) = self.pending.remove(&self.written) {
            self.pending_bytes -= weight;
            if let Err(error) = result.and_then(&mut self.write) {
                return Err(self.stop(error));
            }
            self.written += 1;
        }
        Ok(())
    }
    fn stop(&self, error: String) -> String {
        self.failed.store(true, AtomicOrdering::Relaxed);
        error
    }
}

/// Runs `produce` on this thread to feed jobs to `threads` encoder threads and
/// passes each result to `write` strictly in the order the jobs were sent, as
/// far ahead of the job being written as `limits` allow. Each encoder owns
/// the state `init`
/// builds. `produce` must return any error `Stream::send` gives it. The first
/// error in job order wins, with `produce`'s own error after all queued jobs.
/// A panicking encoder counts as a failed job, so nothing waits forever.
#[allow(clippy::too_many_arguments)]
fn encode_ordered<J: Send, R: Send, S, W: FnMut(R) -> Result<(), String>>(
    threads: usize,
    limits: Limits,
    weigh: &dyn Fn(&R) -> usize,
    init: impl Fn() -> S + Sync,
    encode: impl Fn(&mut S, J) -> Result<R, String> + Sync,
    write: W,
    produce: impl FnOnce(&mut Stream<'_, J, R, W>) -> Result<(), String>,
) -> Result<(), String> {
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (job_sender, job_receiver) = crossbeam_channel::unbounded();
        let (done_sender, done_receiver) = crossbeam_channel::unbounded();
        for worker in 0..threads {
            let (jobs, done) = (job_receiver.clone(), done_sender.clone());
            let (init, encode, failed) = (&init, &encode, &failed);
            std::thread::Builder::new()
                .name(format!("omt-encode-{worker}"))
                .spawn_scoped(scope, move || {
                    let mut state = init();
                    for (index, bytes, job) in jobs {
                        if failed.load(AtomicOrdering::Relaxed) {
                            break;
                        }
                        let result = catch_unwind(AssertUnwindSafe(|| encode(&mut state, job)))
                            .unwrap_or_else(|payload| {
                                let message = crate::panic_message(&*payload);
                                Err(format!("OMT tile encoder panicked: {message}"))
                            });
                        if done.send((index, bytes, result)).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| format!("Start OMT tile encoder: {e}"))?;
        }
        drop((job_receiver, done_sender));
        let mut stream = Stream {
            jobs: job_sender,
            done: done_receiver,
            failed: &failed,
            write,
            pending: BTreeMap::new(),
            sent: 0,
            written: 0,
            queued_bytes: 0,
            limits,
            pending_bytes: 0,
            weigh,
        };
        let produced = produce(&mut stream);
        if failed.load(AtomicOrdering::Relaxed) {
            return produced;
        }
        // A producer error follows every job it queued before failing.
        stream.finish().and(produced)
    })
}

struct Head {
    record: EncodedRecord,
    reader: usize,
}
impl PartialEq for Head {
    fn eq(&self, other: &Self) -> bool {
        self.record.key.cmp(&other.record.key) == Ordering::Equal && self.reader == other.reader
    }
}
impl Eq for Head {}
impl PartialOrd for Head {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Head {
    fn cmp(&self, other: &Self) -> Ordering {
        self.record
            .key
            .cmp(&other.record.key)
            .then(self.reader.cmp(&other.reader))
    }
}

/// A run's next block, or `None` at the end of the run.
type Block = Result<Option<RunBlock>, String>;

/// Where the merge is in a run: the block it reads and the next group in it.
#[derive(Default)]
struct Cursor {
    block: Option<Arc<RunBlock>>,
    group: usize,
    ended: bool,
}

/// Merges sorted runs into the tiles they hold, in tile order, while
/// `decoders` threads read and parse the runs' blocks ahead of the merge.
/// This thread only finds each run's records of a tile, which lie together
/// in its blocks; the tile's encoder orders them (`TileRecords`). Each run
/// has `BLOCKS_AHEAD` blocks requested at a time: the merge asks for another
/// as it starts on one, so the blocks held decoded stay bounded by the runs,
/// not their size. With `release`, the runs are read once and deleted after:
/// their bytes are given back to the file system as the merge reads them.
fn merge_prefetched(
    paths: &[PathBuf],
    decoders: usize,
    release: bool,
    control: &Control,
    mut emit: impl FnMut(TileRecords) -> Result<(), String>,
) -> Result<(), String> {
    const REPORT_BYTES: u64 = 1 << 20;
    let open = if release {
        RunReader::open_releasing
    } else {
        RunReader::open
    };
    let readers = paths
        .iter()
        .map(|p| open(p).map(Mutex::new))
        .collect::<Result<Vec<_>, _>>()?;
    let (block_senders, block_receivers): (Vec<_>, Vec<_>) = (0..paths.len())
        .map(|_| crossbeam_channel::unbounded::<Block>())
        .unzip();
    let (requests, requested) = crossbeam_channel::unbounded::<usize>();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Dropped however this closure returns, which ends the decoders
        // before the scope waits for them.
        let requests = requests;
        let _stop = StopOnDrop(&stop);
        for worker in 0..decoders.max(1).min(paths.len()) {
            let (requested, readers, block_senders, stop) =
                (requested.clone(), &readers, &block_senders, &stop);
            std::thread::Builder::new()
                .name(format!("omt-run-decode-{worker}"))
                .spawn_scoped(scope, move || {
                    for run in requested {
                        if stop.load(AtomicOrdering::Relaxed) {
                            return;
                        }
                        let mut reader = readers[run].lock().unwrap_or_else(|e| e.into_inner());
                        let block = catch_unwind(AssertUnwindSafe(|| reader.next_block()))
                            .unwrap_or_else(|payload| {
                                let message = crate::panic_message(&*payload);
                                Err(format!("OMT run decoder panicked: {message}"))
                            });
                        // Sent while the run is locked, so its blocks arrive in order.
                        if block_senders[run].send(block).is_err() {
                            return;
                        }
                    }
                })
                .map_err(|e| format!("Start OMT run decoder: {e}"))?;
        }
        drop(requested);
        for run in 0..paths.len() {
            for _ in 0..BLOCKS_AHEAD {
                requests
                    .send(run)
                    .map_err(|_| "OMT run decoders stopped unexpectedly")?;
            }
        }
        let mut cursors = (0..paths.len())
            .map(|_| Cursor::default())
            .collect::<Vec<_>>();
        // Progress counts a block's bytes as the merge starts on it.
        let mut merged = 0;
        // The run's records of the next tile in its block, and that tile.
        let mut next = |run: usize| -> Result<Option<(u64, Slice)>, String> {
            let cursor = &mut cursors[run];
            loop {
                if let Some(block) = &cursor.block
                    && let Some(first) = block.groups.get(cursor.group)
                {
                    let tile_id = first.tile_id;
                    let start = cursor.group;
                    while block
                        .groups
                        .get(cursor.group)
                        .is_some_and(|group| group.tile_id == tile_id)
                    {
                        cursor.group += 1;
                    }
                    let slice = Slice {
                        block: block.clone(),
                        groups: start..cursor.group,
                    };
                    return Ok(Some((tile_id, slice)));
                }
                cursor.block = None;
                if cursor.ended {
                    return Ok(None);
                }
                let block = block_receivers[run]
                    .recv()
                    .map_err(|_| "OMT run decoders stopped unexpectedly")??;
                let Some(block) = block else {
                    cursor.ended = true;
                    return Ok(None);
                };
                requests
                    .send(run)
                    .map_err(|_| "OMT run decoders stopped unexpectedly")?;
                merged += block.raw_bytes;
                if merged >= REPORT_BYTES {
                    control.add_done(merged);
                    merged = 0;
                    control.check()?;
                }
                cursor.block = Some(Arc::new(block));
                cursor.group = 0;
            }
        };
        // The runs by the tile each is at, and its records of that tile.
        let mut heap = BinaryHeap::new();
        let mut heads = Vec::with_capacity(paths.len());
        for run in 0..paths.len() {
            heads.push(None);
            if let Some((tile_id, slice)) = next(run)? {
                heads[run] = Some(slice);
                heap.push(Reverse((tile_id, run)));
            }
        }
        let mut tile = None::<TileRecords>;
        // A run's next tile replaces its last in place: one sift instead of
        // a pop and a push. A tile that goes on in the run's next block comes
        // up again right away, as the least run of the least tile.
        while let Some(mut top) = heap.peek_mut() {
            let Reverse((tile_id, run)) = *top;
            if tile.as_ref().is_some_and(|tile| tile.id != tile_id)
                && let Some(tile) = tile.take()
            {
                emit(tile)?;
            }
            let slice = heads[run].take().expect("a run in the heap has a head");
            tile.get_or_insert_with(|| TileRecords::new(tile_id))
                .push(slice)?;
            match next(run)? {
                Some((tile_id, slice)) => {
                    heads[run] = Some(slice);
                    *top = Reverse((tile_id, run));
                }
                None => {
                    PeekMut::pop(top);
                }
            }
        }
        if let Some(tile) = tile {
            emit(tile)?;
        }
        drop(next);
        control.add_done(merged);
        Ok(())
    })
}

/// Raises its flag when dropped, so that threads still working stop early.
struct StopOnDrop<'a>(&'a AtomicBool);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, AtomicOrdering::Relaxed);
    }
}

#[cfg(test)]
fn merge(
    paths: &[PathBuf],
    emit: impl FnMut(EncodedRecord) -> Result<(), String>,
) -> Result<(), String> {
    merge_controlled(paths, &Control::detached(), emit)
}

/// Merges sorted runs, adding the bytes merged to `control`'s progress and
/// stopping on a cancel within a MiB of records.
fn merge_controlled(
    paths: &[PathBuf],
    control: &Control,
    mut emit: impl FnMut(EncodedRecord) -> Result<(), String>,
) -> Result<(), String> {
    const REPORT_BYTES: u64 = 1 << 20;
    let mut readers = paths
        .iter()
        .map(|p| RunReader::open(p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut heap = BinaryHeap::new();
    for (index, reader) in readers.iter_mut().enumerate() {
        if let Some(record) = reader.next()? {
            heap.push(Reverse(Head {
                record,
                reader: index,
            }));
        }
    }
    let mut merged = 0;
    while let Some(Reverse(head)) = heap.pop() {
        merged += readers[head.reader].take_bytes_read();
        if merged >= REPORT_BYTES {
            control.add_done(merged);
            merged = 0;
            control.check()?;
        }
        emit(head.record)?;
        if let Some(record) = readers[head.reader].next()? {
            heap.push(Reverse(Head {
                record,
                reader: head.reader,
            }));
        }
    }
    control.add_done(merged);
    Ok(())
}

/// The metadata a header gives, parsed, with no layer fields or zooms.
#[cfg(test)]
pub(super) fn metadata_for_test(header: &ArchiveHeader) -> serde_json::Value {
    serde_json::from_str(&metadata(
        header.layers,
        header.schema,
        (header.min_zoom, header.max_zoom),
        &BTreeMap::new(),
        &BTreeMap::new(),
        header.options,
        header.omitted_sources,
        header.osm_data,
        header.data_layers,
    ))
    .unwrap()
}

/// The metadata's `generator`: this crate and its version.
pub(crate) const GENERATOR: &str = concat!("osm-tile-compiler ", env!("CARGO_PKG_VERSION"));

#[allow(clippy::too_many_arguments)]
fn metadata(
    layers: &[&str],
    schema: Option<&super::schema::Schema>,
    (min, max): (u8, u8),
    fields: &BTreeMap<String, BTreeMap<String, String>>,
    zooms: &BTreeMap<String, (u8, u8)>,
    options: &ArchiveOptions,
    omitted_sources: &[&str],
    osm_data: &super::OsmDataInfo,
    data_layers: &[serde_json::Value],
) -> String {
    if let Some(schema) = schema {
        return schema_metadata(
            schema,
            layers,
            (min, max),
            (fields, zooms),
            options,
            omitted_sources,
            osm_data,
            data_layers,
        );
    }
    let layers_written = layers;
    let layers = layers
        .iter()
        .map(|id| {
            let (lo, hi) = zooms.get(*id).copied().unwrap_or((min, max));
            serde_json::json!({
                "id": id,
                "minzoom": lo,
                "maxzoom": hi,
                "fields": fields.get(*id).cloned().unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    let mut metadata = serde_json::json!({
        "name": options.name,
        "version": super::OMT_SCHEMA_VERSION,
        "type": "baselayer",
        "format": options.tile_format.metadata_format(),
        "minzoom": min,
        "maxzoom": max,
        "description": options.description,
        "attribution": options.attribution,
        "planetiler_openmaptiles_profile_commit": super::PROFILE_REVISION,
        "generator": GENERATOR,
        "vector_layers": layers,
    });
    osm_metadata(&mut metadata, osm_data);
    // Only an archive built without some supplemental datasets says so, so
    // a full build's metadata is as before.
    if !omitted_sources.is_empty() {
        metadata["omitted_sources"] = serde_json::json!(omitted_sources);
    }
    // And only one with data layers says where they came from.
    if !data_layers.is_empty() {
        metadata["data_layers"] = serde_json::json!(data_layers);
    }
    // Likewise only an archive with the opt-in layer names its schema.
    if layers_written.contains(&super::sar::LAYER) {
        metadata["sar_schema"] = serde_json::json!(super::sar::SCHEMA_VERSION);
    }
    metadata.to_string()
}

/// Adds how current the OSM data is: each key only when the extract's
/// header gives it.
fn osm_metadata(metadata: &mut serde_json::Value, osm_data: &super::OsmDataInfo) {
    osm_data.add_to(metadata);
}

/// The metadata of an archive a configured schema made. Its name,
/// description and attribution are the schema's unless the request set
/// them; there is no OpenMapTiles version or Planetiler commit to give.
#[allow(clippy::too_many_arguments)]
fn schema_metadata(
    schema: &super::schema::Schema,
    layers: &[&str],
    (min, max): (u8, u8),
    (fields, zooms): (&LayerFields, &BTreeMap<String, (u8, u8)>),
    options: &ArchiveOptions,
    omitted_sources: &[&str],
    osm_data: &super::OsmDataInfo,
    data_layers: &[serde_json::Value],
) -> String {
    let defaults = ArchiveOptions::default();
    let pick = |set: &str, default: &str, own: Option<&str>, fallback: &str| -> String {
        if set != default {
            set.to_owned()
        } else {
            own.unwrap_or(fallback).to_owned()
        }
    };
    let layers = layers
        .iter()
        .map(|id| {
            let (lo, hi) = zooms.get(*id).copied().unwrap_or((min, max));
            serde_json::json!({
                "id": id,
                "minzoom": lo,
                "maxzoom": hi,
                "fields": fields.get(*id).cloned().unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    let mut metadata = serde_json::json!({
        "name": pick(&options.name, &defaults.name, Some(schema.name()), ""),
        "type": if schema.overlay { "overlay" } else { "baselayer" },
        "format": options.tile_format.metadata_format(),
        "minzoom": min,
        "maxzoom": max,
        "description": pick(
            &options.description,
            &defaults.description,
            schema.description.as_deref(),
            &format!("{} schema", schema.name()),
        ),
        "attribution": pick(
            &options.attribution,
            &defaults.attribution,
            schema.attribution.as_deref(),
            OSM_ATTRIBUTION,
        ),
        "schema": schema.name(),
        "schema_digest": schema.digest,
        "generator": GENERATOR,
        "vector_layers": layers,
    });
    if let Some(version) = &schema.version {
        metadata["version"] = serde_json::json!(version);
    }
    osm_metadata(&mut metadata, osm_data);
    if !omitted_sources.is_empty() {
        metadata["omitted_sources"] = serde_json::json!(omitted_sources);
    }
    if !data_layers.is_empty() {
        metadata["data_layers"] = serde_json::json!(data_layers);
    }
    metadata.to_string()
}

/// Each layer's attribute names and their types, as the metadata lists them.
type LayerFields = BTreeMap<String, BTreeMap<String, String>>;

/// The attribution of a schema that gives none: the data's own.
pub(super) const OSM_ATTRIBUTION: &str = "<a href=\"https://www.openstreetmap.org/copyright\" \
target=\"_blank\">&copy; OpenStreetMap contributors</a>";

struct EncodeTimings {
    decode: crate::profiling::Accumulator,
    density: crate::profiling::Accumulator,
    geometry: crate::profiling::Accumulator,
    dictionaries: crate::profiling::Accumulator,
    protobuf_gzip: crate::profiling::Accumulator,
    hash: crate::profiling::Accumulator,
    reuse: crate::profiling::Accumulator,
    mlt: crate::profiling::Accumulator,
}
impl EncodeTimings {
    fn new() -> Self {
        Self {
            decode: crate::profiling::Accumulator::new("omt_tile_record_decode"),
            density: crate::profiling::Accumulator::new("omt_point_density"),
            geometry: crate::profiling::Accumulator::new("omt_merge_geometries"),
            dictionaries: crate::profiling::Accumulator::new("omt_mvt_geometry_dictionaries"),
            protobuf_gzip: crate::profiling::Accumulator::new("omt_protobuf_gzip"),
            hash: crate::profiling::Accumulator::new("omt_merge_cache_hash"),
            reuse: crate::profiling::Accumulator::new("omt_merge_cache_read"),
            mlt: crate::profiling::Accumulator::new("omt_mlt_transcode"),
        }
    }
}
/// An encoded tile and the uncompressed size of each of its layers.
struct EncodedTile {
    bytes: Vec<u8>,
    layers: Vec<(String, u64)>,
}

/// A tile's layer fields as they are encoded, one after another.
#[derive(Default)]
struct TileBody {
    /// The layers before those in `mvt`.
    encoded: Vec<u8>,
    /// The layers last written. The writer keeps its buffers from layer to
    /// layer.
    mvt: MvtTileBuilder,
}

impl TileBody {
    fn len(&self) -> usize {
        self.encoded.len() + self.mvt.encoded_len()
    }

    /// Adds a layer that is already encoded.
    fn push(&mut self, layer: &[u8]) {
        let written = std::mem::take(&mut self.mvt).encode();
        self.encoded.extend_from_slice(&written);
        self.encoded.extend_from_slice(layer);
    }

    fn finish(self) -> Vec<u8> {
        let written = self.mvt.encode();
        if self.encoded.is_empty() {
            return written;
        }
        let mut encoded = self.encoded;
        encoded.extend_from_slice(&written);
        encoded
    }
}

/// How a tile's layers are post-processed: OpenMapTiles' rules go by its layer
/// names, which another schema's layers may share.
#[derive(Clone, Copy)]
enum LayerRules<'a> {
    OpenMapTiles,
    Schema(&'a super::schema::Schema),
}

impl<'a> LayerRules<'a> {
    /// What of the rules is not in the build's fingerprint, for the merge
    /// cache.
    fn digest(self) -> Option<&'a str> {
        match self {
            Self::OpenMapTiles => None,
            Self::Schema(schema) => Some(&schema.digest),
        }
    }
}

/// Merges a layer's records and adds them to `tile` as its next layer field,
/// or nothing when no feature is left.
#[allow(clippy::too_many_arguments)]
fn encode_layer_records(
    tile: &mut TileBody,
    name: &str,
    mut records: Vec<Record>,
    timings: &mut EncodeTimings,
    tile_format: TileFormat,
    rules: LayerRules,
    top: u8,
    control: &Control,
) -> Result<(), String> {
    control.check()?;
    records.sort_by(order);
    match rules {
        LayerRules::OpenMapTiles => {
            records = timings.density.measure(|| point_density(records));
            records = timings
                .geometry
                .measure(|| merge_geometries_controlled(records, top, control))?;
        }
        LayerRules::Schema(schema) => {
            if let Some(rules) = schema.post_process(name) {
                records = timings
                    .geometry
                    .measure(|| super::schema_merge::merge_layer(records, rules, control))?;
            }
        }
    }
    let failed = |e: fast_mvt::MvtError| format!("Failed to encode layer {name}: {e}");
    match tile_format {
        TileFormat::Mvt => {
            let written = std::mem::take(&mut tile.mvt);
            tile.mvt = timings
                .dictionaries
                .measure(|| encode_layer(written, name, &records))
                .map_err(failed)?;
        }
        // The MVT layer is transcoded, so that both formats hold the same
        // features down to the coordinate.
        TileFormat::Mlt => {
            let mvt = timings
                .dictionaries
                .measure(|| encode_layer(MvtTileBuilder::new(), name, &records))
                .map_err(failed)?
                .encode();
            if !mvt.is_empty() {
                let mlt = timings
                    .mlt
                    .measure(|| crate::mlt::from_mvt(&mvt))
                    .map_err(|e| format!("Failed to encode layer {name} as MLT: {e}"))?;
                tile.push(&mlt);
            }
        }
    }
    Ok(())
}

/// Gzips a tile's layers; `None` when it has none.
fn finish_tile(
    tile: Vec<u8>,
    sizes: Vec<(String, u64)>,
    timings: &mut EncodeTimings,
    gzip: &mut crate::tile_gzip::TileGzip,
) -> Result<Option<EncodedTile>, String> {
    if sizes.is_empty() {
        return Ok(None);
    }
    let bytes = timings
        .protobuf_gzip
        .measure(|| gzip.gzip(&tile))
        .map_err(|e| format!("Failed to gzip a tile: {e}"))?;
    Ok(Some(EncodedTile {
        bytes,
        layers: sizes,
    }))
}

/// Encodes a tile job. With `hashing`, also returns the tile's cache entry;
/// with `reuse` (the old archive and this worker's handle on it), layers
/// whose records match the old tile's are taken from it.
#[allow(clippy::too_many_arguments)]
fn encode_job(
    job: TileJob,
    hashing: bool,
    reuse: Option<(&Path, &mut Option<File>)>,
    counters: Option<&merge_cache::Counters>,
    timings: &mut EncodeTimings,
    scratch: &mut EncoderScratch,
    gzip_level: u32,
    tile_format: TileFormat,
    rules: LayerRules,
    top: u8,
    control: &Control,
) -> Result<(Option<EncodedTile>, Option<TileEntry>), String> {
    let id = job.tile.id;
    // Records arrive in pieces of runs, merged here.
    let layers = job.tile.layers()?;
    // A small tile whose records match one this thread encoded recently, but
    // for the tile id, gets that tile's bytes: nothing the encoding reads
    // depends on the tile id (zoom is part of each record's payload). Open
    // sea and land far from any feature repeat the same few tiles millions
    // of times on a continent. Not with a merge cache, whose entries need
    // the per-layer work.
    let memo_key = (!hashing && reuse.is_none() && job.old.is_none())
        .then(|| TileMemo::key(&job.tile, &layers))
        .flatten();
    if let Some(key) = &memo_key
        && let Some(tile) = scratch.memo.get(key)
    {
        return Ok((tile, None));
    }
    let keys = if hashing {
        timings.hash.measure(|| {
            layers
                .iter()
                .map(|(layer, records)| {
                    merge_cache::layer_key(id, top, rules.digest(), layer.name(), records)
                })
                .collect::<Result<Vec<_>, _>>()
        })?
    } else {
        Vec::new()
    };
    let old = job.old.as_ref().filter(|_| hashing);
    let count = |counter: fn(&merge_cache::Counters) -> &AtomicU64, n: usize| {
        if let Some(counters) = counters {
            merge_cache::Counters::add(counter(counters), n as u64);
        }
    };
    let (path, mut file) = match reuse {
        Some((path, file)) => (Some(path), Some(file)),
        None => (None, None),
    };
    // Every layer the same as before: the old tile, as it is stored.
    if let (Some(old), Some(path), Some(file)) = (old, path, file.as_deref_mut())
        && old.copy
        && old.entry.layers.len() == layers.len()
        && old
            .entry
            .layers
            .iter()
            .zip(layers.iter().zip(&keys))
            .all(|(entry, ((layer, _), key))| *entry.name == *layer.name() && entry.key == *key)
    {
        let tile = if old.entry.stored == 0 {
            None
        } else {
            let bytes = timings
                .reuse
                .measure(|| merge_cache::read_stored(file, path, old))?;
            Some(EncodedTile {
                bytes,
                layers: old
                    .entry
                    .layers
                    .iter()
                    .filter(|layer| layer.size > 0)
                    .map(|layer| (layer.name.to_string(), u64::from(layer.size)))
                    .collect(),
            })
        };
        count(|c| &c.tiles_reused, 1);
        count(|c| &c.layers_reused, layers.len());
        return Ok((tile, Some(old.entry.clone())));
    }
    let mut old_layers: Option<Vec<u8>> = None;
    let mut tile = TileBody::default();
    let mut sizes = Vec::new();
    let mut entries = Vec::with_capacity(if hashing { layers.len() } else { 0 });
    for (index, (layer, records)) in layers.iter().enumerate() {
        let name = layer.name();
        // The same layer in the old tile, and where its bytes start there.
        let hit = old.and_then(|old| {
            let mut start = 0usize;
            for entry in &old.entry.layers {
                if *entry.name == *name {
                    return (entry.key == keys[index]).then_some((old, start, entry.size));
                }
                start += entry.size as usize;
            }
            None
        });
        let start = tile.len();
        match (hit, path, file.as_deref_mut()) {
            (Some((old, start, size)), Some(path), Some(file)) => {
                count(|c| &c.layers_reused, 1);
                if size > 0 {
                    if old_layers.is_none() {
                        old_layers = Some(
                            timings
                                .reuse
                                .measure(|| merge_cache::read_layers(file, path, old))?,
                        );
                    }
                    let all = old_layers.as_ref().expect("read above");
                    tile.push(&all[start..start + size as usize]);
                }
            }
            _ => {
                count(|c| &c.layers_encoded, 1);
                let records = timings
                    .decode
                    .measure(|| decode_layer(id, layer, records.iter().map(RecordRef::encoded)))?;
                encode_layer_records(
                    &mut tile,
                    name,
                    records,
                    timings,
                    tile_format,
                    rules,
                    top,
                    control,
                )?;
            }
        }
        let size = tile.len() - start;
        if hashing {
            entries.push(LayerEntry {
                name: name.into(),
                key: keys[index],
                size: u32::try_from(size).map_err(|_| "OMT tile layer exceeds 4 GiB")?,
            });
        }
        if size > 0 {
            sizes.push((name.to_string(), size as u64));
        }
    }
    let tile = finish_tile(tile.finish(), sizes, timings, scratch.gzip(gzip_level))?;
    if let Some(key) = memo_key {
        scratch.memo.insert(key, &tile);
    }
    let entry = hashing.then(|| TileEntry {
        tile_id: id,
        stored: tile.as_ref().map_or(0, |tile| tile.bytes.len() as u32),
        layers: entries,
    });
    Ok((tile, entry))
}

/// Adds the layer to `tile` with its features in `records` order, unless none
/// has a shape left. Attributes starting with `_` are the compiler's own and
/// are left out.
fn encode_layer(
    tile: MvtTileBuilder,
    name: &str,
    records: &[Record],
) -> fast_mvt::MvtResult<MvtTileBuilder> {
    let mut shaped = records
        .iter()
        .filter_map(|record| Some((record, record.geometry.mvt_shape()?)))
        .peekable();
    if shaped.peek().is_none() {
        return Ok(tile);
    }
    let mut layer = tile.layer(name)?;
    for (record, shape) in shaped {
        let mut feature = layer.feature_of(record.geometry.geometry_type());
        feature.id((record.id != 0).then_some(record.id));
        for (key, value) in &record.attrs {
            if !key.starts_with('_') {
                feature.tag_ref(key, value.mvt())?;
            }
        }
        shape.write(&mut feature)?;
        layer = feature.end();
    }
    Ok(layer.end())
}

/// An encoder thread's state that outlives a tile: its gzip compressor and
/// its recently encoded small tiles.
#[derive(Default)]
struct EncoderScratch {
    gzip: Option<crate::tile_gzip::TileGzip>,
    memo: TileMemo,
}
impl EncoderScratch {
    fn gzip(&mut self, level: u32) -> &mut crate::tile_gzip::TileGzip {
        if self.gzip.as_ref().is_none_or(|gzip| gzip.level() != level) {
            self.gzip = Some(crate::tile_gzip::TileGzip::new(level));
        }
        self.gzip.as_mut().expect("set above")
    }
}

/// An encoder thread's recently encoded small tiles, by their records but
/// for the tile id and insertion sequence (see `encode_job`). Keys are the
/// records' bytes themselves, compared whole, so a hit can't be a
/// collision.
#[derive(Default)]
struct TileMemo {
    tiles: FxHashMap<Box<[u8]>, Option<MemoTile>>,
}
#[derive(Clone)]
struct MemoTile {
    bytes: Arc<[u8]>,
    layers: Arc<[(String, u64)]>,
}
impl TileMemo {
    /// Tiles whose records take more payload bytes than this aren't kept:
    /// repeated tiles are the near-empty ones, and a larger key costs more
    /// to build and compare than it is likely to save.
    const MAX_PAYLOAD_BYTES: usize = 1024;
    /// At most this many tiles are kept; the memo starts over when full.
    const MAX_TILES: usize = 4096;

    /// The memo key of a tile's records, or `None` when they are too large.
    fn key(tile: &TileRecords, layers: &[(&Layer, Vec<RecordRef>)]) -> Option<Box<[u8]>> {
        if tile.payload_bytes > Self::MAX_PAYLOAD_BYTES {
            return None;
        }
        let records = layers.iter().map(|(_, records)| records.len());
        let mut key = Vec::with_capacity(tile.payload_bytes + records.sum::<usize>() * 48);
        for (layer, records) in layers {
            let name = layer.name();
            for record in records {
                key.extend_from_slice(&(name.len() as u32).to_le_bytes());
                key.extend_from_slice(name.as_bytes());
                key.extend_from_slice(&record.key.sort_key.to_le_bytes());
                key.extend_from_slice(&record.key.id.to_le_bytes());
                for part in record.parts() {
                    key.extend_from_slice(&(part.len() as u32).to_le_bytes());
                    key.extend_from_slice(part);
                }
            }
        }
        Some(key.into_boxed_slice())
    }

    /// The tile encoded from records with this key, if kept; `Some(None)`
    /// for one that encoded to no tile.
    fn get(&self, key: &[u8]) -> Option<Option<EncodedTile>> {
        self.tiles.get(key).map(|tile| {
            tile.as_ref().map(|tile| EncodedTile {
                bytes: tile.bytes.to_vec(),
                layers: tile.layers.to_vec(),
            })
        })
    }

    fn insert(&mut self, key: Box<[u8]>, tile: &Option<EncodedTile>) {
        if self.tiles.len() >= Self::MAX_TILES {
            self.tiles.clear();
        }
        let tile = tile.as_ref().map(|tile| MemoTile {
            bytes: tile.bytes.as_slice().into(),
            layers: tile.layers.as_slice().into(),
        });
        self.tiles.insert(key, tile);
    }
}

fn point_density(records: Vec<Record>) -> Vec<Record> {
    // Without points or housenumbers nothing is counted, ranked or dropped,
    // and records sorted by `order` stay as they are.
    if !records
        .iter()
        .any(|r| matches!(r.geometry, TileGeometry::Point(_)) || r.layer == "housenumber")
        && records.is_sorted_by(|a, b| order(a, b).is_le())
    {
        return records;
    }
    let mut grids: BTreeMap<(i64, i64), usize> = BTreeMap::new();
    // Every partition in encounter order: groupingBy's computeIfAbsent can
    // resize the map even on a call that finds an existing key. `houses`
    // holds the housenumber of each, until one per partition is kept.
    let mut house_partitions = vec![];
    let mut houses = vec![];
    let mut ordinary = Vec::with_capacity(records.len());
    for record in records {
        if record.layer == "housenumber"
            && let Some(AttrValue::String(partition)) = record.attrs.get("__housenumber_partition")
        {
            house_partitions.push(partition.clone());
            houses.push(Some(record));
            continue;
        }
        ordinary.push(record);
    }
    ordinary.sort_by(order);
    if !houses.is_empty() {
        let has_name = |record: &Option<Record>| {
            matches!(
                record
                    .as_ref()
                    .and_then(|r| r.attrs.get("__housenumber_has_name")),
                Some(AttrValue::Bool(true))
            )
        };
        // Each partition keeps its first housenumber, unless that has a name
        // and a later one has none.
        let mut best: FxHashMap<&str, usize> =
            FxHashMap::with_capacity_and_hasher(houses.len(), Default::default());
        for (index, partition) in house_partitions.iter().enumerate() {
            match best.entry(partition.as_str()) {
                hash_map::Entry::Vacant(entry) => {
                    entry.insert(index);
                }
                hash_map::Entry::Occupied(mut entry) => {
                    if !has_name(&houses[index]) && has_name(&houses[*entry.get()]) {
                        entry.insert(index);
                    }
                }
            }
        }
        for index in super::java_hashmap::grouping_by_partition_order(&house_partitions) {
            let kept = best[house_partitions[index].as_str()];
            ordinary.push(
                houses[kept]
                    .take()
                    .expect("one selected housenumber per partition"),
            );
        }
    }
    // Kept in place, in order: the counts depend on it.
    ordinary.retain_mut(|record| {
        // Park.postProcess counts and ranks only the points in a label grid
        // group, which ends at z14; above it a park point has no rank.
        if record.layer == "park" && record.grid_cell.is_none() {
            return true;
        }
        if let TileGeometry::Point(points) = &record.geometry
            && let Some(point) = points.first()
        {
            let count = if let Some((x, y)) = record.grid_cell {
                let key = (i64::from(x), i64::from(y));
                let count = grids.entry(key).or_default();
                *count += 1;
                *count
            } else {
                // Planetiler's ungrouped feature.group() is zero; the
                // postprocessor still increments this shared group.
                let count = grids.entry((0, 0)).or_default();
                *count += 1;
                *count
            };
            if record.grid_limit > 0 && record.grid_cell.is_some() && count > record.grid_limit {
                return false;
            }
            if (record.rank || matches!(&*record.layer, "place" | "mountain_peak"))
                && !record.attrs.contains_key("rank")
            {
                record.attrs.insert(
                    "rank".into(),
                    AttrValue::Int(count as i64 + if record.layer == "place" { 10 } else { 0 }),
                );
            }
            if record.layer == "mountain_peak" && !(-1024..=5120).contains(&point.x) {
                return false;
            }
            if record.layer == "mountain_peak" && !(-1024..=5120).contains(&point.y) {
                return false;
            }
        }
        true
    });
    ordinary
}

#[cfg(test)]
fn merge_geometries(records: Vec<Record>) -> Result<Vec<Record>, String> {
    merge_geometries_controlled(records, 14, &Control::detached())
}

/// Merges a layer's features as the profile's post-processing does,
/// stopping on a cancel between merge groups. `top` is the zoom whose
/// tolerance and minimum size are Planetiler's max zoom values.
fn merge_geometries_controlled(
    records: Vec<Record>,
    top: u8,
    control: &Control,
) -> Result<Vec<Record>, String> {
    // Water.postProcess returns a one-feature layer unchanged. Running the
    // merge pipeline here would remove small components from that feature.
    if records.len() == 1 && records[0].layer == "water" {
        return Ok(records);
    }
    // Groups by key in first-seen order; they are merged in key order, as a
    // map by key would hold them, and each keeps its records' order.
    let mut keys = GroupKeys::default();
    // Of all but its first record, a group needs only the geometry.
    let mut grouped: Vec<Option<(Record, Vec<TileGeometry>)>> = Vec::new();
    // The last record whose key is only its geometry type and attributes:
    // those, and its group.
    let mut last = None::<(u8, AttrMap, usize)>;
    let mut key_scratch = Vec::new();
    let mut output = Vec::with_capacity(records.len());
    for mut record in records {
        if record.layer == "housenumber" {
            record.attrs.retain(|k, _| !k.starts_with('_'));
        }
        let cover_merge = if record.layer == "landcover" {
            let count = record.attrs.remove("_numpoints").and_then(|v| match v {
                AttrValue::Int(v) => Some(v as u64),
                AttrValue::UInt(v) => Some(v),
                _ => None,
            });
            let forest = matches!(record.attrs.get("subclass"),Some(AttrValue::String(s)) if s=="wood"||s=="forest");
            match (record.zoom, count) {
                (7, Some(_)) => true,
                (8 | 9, Some(count)) if forest => {
                    record
                        .attrs
                        .insert("__cover_group".into(), AttrValue::Bool(count < 300));
                    true
                }
                (10..=13, Some(count)) if forest && count < 300 => true,
                _ => false,
            }
        } else {
            false
        };
        let merge = match &record.geometry {
            TileGeometry::Polygon(_) => match &*record.layer {
                "water" | "building" => true,
                "landcover" => cover_merge,
                "landuse" => {
                    matches!(record.attrs.get("class"),Some(AttrValue::String(s)) if s=="residential")
                }
                "park" => record.zoom <= 4,
                _ => false,
            },
            TileGeometry::Line { .. } => {
                matches!(
                    &*record.layer,
                    "transportation" | "transportation_name" | "boundary" | "sar"
                ) || (record.layer == "waterway" && (6..=11).contains(&record.zoom))
            }
            TileGeometry::Point(_) => record.layer == "housenumber",
            _ => false,
        };
        if merge {
            let unique = if record.layer == "transportation"
                && matches!(
                    record.attrs.get("oneway"),
                    Some(AttrValue::Int(1 | -1)) | Some(AttrValue::UInt(1))
                ) {
                Some(record.id)
            } else {
                None
            };
            // Shared attributes give the same key without writing it.
            let geometry_type = record.geometry.geometry_type_id();
            if unique.is_none()
                && let Some((last_type, attrs, index)) = &last
                && *last_type == geometry_type
                && attrs.is_shared_with(&record.attrs)
                && let Some(Some((_, others))) = grouped.get_mut(*index)
            {
                others.push(record.geometry);
                continue;
            }
            write_group_key(&mut key_scratch, &record, unique);
            let attrs = unique.is_none().then(|| record.attrs.shared()).flatten();
            let index = keys.group(&key_scratch);
            if let Some(Some((_, others))) = grouped.get_mut(index) {
                others.push(record.geometry);
            } else {
                grouped.push(Some((record, vec![])));
            }
            last = attrs.map(|attrs| (geometry_type, attrs, index));
        } else {
            output.push(record);
        }
    }
    for index in keys.in_order() {
        control.check()?;
        let Some((mut first, others)) = grouped[index].take() else {
            continue;
        };
        if !others.is_empty() {
            first.id = (first.id / 10) * 10;
        }
        match &mut first.geometry {
            TileGeometry::Polygon(groups) => {
                let policy = polygon_merge_policy(&first.layer, first.zoom, top);
                // Combine puts all rings in one list; a dissolve needs to know
                // whose they are.
                let dissolve = matches!(policy, PolygonMerge::Dissolve { .. });
                let mut originals = Vec::new();
                let mut original_groups = std::mem::take(groups);
                if dissolve {
                    originals.push(std::mem::take(&mut original_groups));
                }
                for other in others {
                    if let TileGeometry::Polygon(g) = other {
                        if dissolve {
                            originals.push(g);
                        } else {
                            original_groups.extend(g);
                        }
                    }
                }
                *groups = match policy {
                    PolygonMerge::Combine => original_groups,
                    PolygonMerge::Dissolve {
                        min_area,
                        min_hole_area,
                        distance,
                    } => {
                        #[cfg(feature = "benchmark-profiling")]
                        merge_dump::record(
                            &first.layer,
                            first.zoom,
                            first.tile_id,
                            distance,
                            &originals,
                        );
                        dissolve_members(originals, distance, min_area, min_hole_area)
                    }
                };
            }
            TileGeometry::Line { paths, scale_exp } => {
                for other in others {
                    if let TileGeometry::Line {
                        paths: other,
                        scale_exp: other_scale,
                    } = other
                    {
                        if other_scale != *scale_exp {
                            return Err("OMT line merge encountered inconsistent precision".into());
                        }
                        paths.extend(other);
                    }
                }
                let plan = LinePlan::new(&first.layer, first.zoom, top, &first.attrs);
                merge_line_paths(paths, *scale_exp, &plan);
                *scale_exp = 0;
            }
            TileGeometry::Point(points) => {
                for other in others {
                    if let TileGeometry::Point(p) = other {
                        points.extend(p);
                    }
                }
            }
            _ => {}
        }
        first.attrs.remove("__cover_group");
        output.push(first);
    }
    output.sort_by(order);
    Ok(output)
}

/// How one group of lines is merged, from its layer, zoom and attributes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LinePlan {
    /// Transportation, its name layer, boundary and waterway node the whole
    /// graph; other layers join paths end to end.
    full_graph: bool,
    boundary: bool,
    tolerance: f64,
    /// The minimum length and buffer, in pixels, when the layer has them.
    policy: Option<(f64, f64)>,
}

impl LinePlan {
    fn new(layer: &str, zoom: u8, top: u8, attrs: &AttrMap) -> Self {
        // Transportation, its name layer, and waterway use the same graph with their
        // zoom-dependent loop, stub, and final length thresholds.
        Self {
            full_graph: matches!(
                layer,
                "boundary" | "transportation" | "transportation_name" | "waterway"
            ),
            boundary: layer == "boundary",
            tolerance: if zoom >= top { 1. } else { 1.6 },
            policy: line_merge_policy(layer, zoom, attrs),
        }
    }
}

/// Merges one group's lines, given at `scale_exp` extra bits of precision,
/// into lines on the tile grid.
fn merge_line_paths(paths: &mut Vec<Vec<TilePoint>>, scale_exp: u8, plan: &LinePlan) {
    // The unpruned line graph must snap and node before degree-two
    // merging, matching the pinned LoopLineMerger stage order.
    if !plan.full_graph {
        *paths = join_paths(std::mem::take(paths));
    }
    snap_line_paths(paths, scale_exp);
    let tolerance = plan.tolerance;
    if let Some((minimum, buffer)) = plan.policy {
        if plan.full_graph {
            if plan.boundary || minimum <= 0. {
                super::line_merge::merge_graph_without_pruning(paths, tolerance);
            } else {
                super::line_merge::merge_graph_with_pruning(
                    paths,
                    tolerance,
                    (minimum * 16.).min(f64::MAX),
                );
            }
        } else {
            simplify_and_filter_lines(paths, tolerance, minimum * 16.);
        }
        drop_detail_outside(paths, buffer);
    }
}

/// Cuts the parts of lines that stay more than `buffer` pixels outside the
/// tile.
pub(super) fn drop_detail_outside(paths: &mut Vec<Vec<TilePoint>>, buffer: f64) {
    let (min, max) = (-buffer * 16., 4096. + buffer * 16.);
    let mut kept = Vec::with_capacity(paths.len());
    for path in paths.drain(..) {
        // A line wholly inside the buffer comes out of remove_detail_outside
        // as itself.
        if path.len() >= 2
            && path.iter().all(|p| {
                let (x, y) = (f64::from(p.x), f64::from(p.y));
                x >= min && x <= max && y >= min && y <= max
            })
        {
            kept.push(path);
        } else {
            kept.extend(remove_detail_outside(&path, min, max));
        }
    }
    *paths = kept;
}

/// The distinct keys of a layer's merge groups, numbered as they come up: all
/// in one buffer, as most groups of a large layer are one housenumber or road
/// each and a key of its own would cost each an allocation or two.
#[derive(Default)]
pub(super) struct GroupKeys {
    bytes: Vec<u8>,
    /// Where each group's key ends in `bytes`.
    ends: Vec<usize>,
    /// The last group with each hash, and for each group the one before it
    /// with the same hash.
    last: FxHashMap<u64, usize>,
    before: Vec<Option<usize>>,
}

impl GroupKeys {
    fn key(&self, group: usize) -> &[u8] {
        let start = group.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.bytes[start..self.ends[group]]
    }

    /// The group of `key`, which is the number of groups before when it is
    /// new.
    pub(super) fn group(&mut self, key: &[u8]) -> usize {
        let mut hasher = rustc_hash::FxHasher::default();
        hasher.write(key);
        let hash = hasher.finish();
        let last = self.last.get(&hash).copied();
        let mut candidate = last;
        while let Some(group) = candidate {
            if self.key(group) == key {
                return group;
            }
            candidate = self.before[group];
        }
        let group = self.ends.len();
        self.bytes.extend_from_slice(key);
        self.ends.push(self.bytes.len());
        self.before.push(last);
        self.last.insert(hash, group);
        group
    }

    /// The groups in the order of their keys.
    fn in_order(&self) -> Vec<usize> {
        let mut groups: Vec<usize> = (0..self.ends.len()).collect();
        // Keys are distinct, so an unstable sort orders them the same way.
        groups.sort_unstable_by(|&a, &b| self.key(a).cmp(self.key(b)));
        groups
    }
}

/// Writes the bytes that group records with the same geometry type, attributes
/// and `unique` value. Grouping compares these bytes, so their order decides
/// feature order: they are exactly what bincode 1 (default options) wrote for
/// `(geometry_type_id, attrs, unique)`, which the test
/// `scratch_group_keys_match_original_serialization_after_reuse` checks
/// against bincode itself.
pub(super) fn write_group_key(scratch: &mut Vec<u8>, record: &Record, unique: Option<u64>) {
    fn length(out: &mut Vec<u8>, len: usize) {
        out.extend_from_slice(&(len as u64).to_le_bytes());
    }
    scratch.clear();
    scratch.push(record.geometry.geometry_type_id());
    length(scratch, record.attrs.len());
    for (key, value) in &record.attrs {
        length(scratch, key.len());
        scratch.extend_from_slice(key.as_bytes());
        // The enum's variant index, as serde's derive numbers them.
        let (variant, payload): (u32, [u8; 8]) = match value {
            AttrValue::String(text) => {
                scratch.extend_from_slice(&0u32.to_le_bytes());
                length(scratch, text.len());
                scratch.extend_from_slice(text.as_bytes());
                continue;
            }
            AttrValue::Int(v) => (1, v.to_le_bytes()),
            AttrValue::UInt(v) => (2, v.to_le_bytes()),
            AttrValue::Double(v) => (3, v.to_bits().to_le_bytes()),
            AttrValue::Bool(v) => {
                scratch.extend_from_slice(&4u32.to_le_bytes());
                scratch.push(u8::from(*v));
                continue;
            }
        };
        scratch.extend_from_slice(&variant.to_le_bytes());
        scratch.extend_from_slice(&payload);
    }
    match unique {
        None => scratch.push(0),
        Some(v) => {
            scratch.push(1);
            scratch.extend_from_slice(&v.to_le_bytes());
        }
    }
}

#[derive(Clone, Copy)]
enum PolygonMerge {
    Combine,
    Dissolve {
        min_area: f64,
        min_hole_area: f64,
        distance: f64,
    },
}
fn polygon_merge_policy(layer: &str, zoom: u8, top: u8) -> PolygonMerge {
    match layer {
        "building" if zoom == 13 => PolygonMerge::Dissolve {
            min_area: 4.,
            min_hole_area: 4.,
            distance: 0.5,
        },
        "building" => PolygonMerge::Combine,
        "landuse" if zoom >= 13 => PolygonMerge::Combine,
        "landuse" => PolygonMerge::Dissolve {
            min_area: 1.,
            min_hole_area: 1.,
            distance: match zoom {
                0..=5 => 0.1,
                6 => 0.5,
                7 => 0.25,
                8 => 0.125,
                _ => 0.1,
            },
        },
        "landcover" => PolygonMerge::Dissolve {
            min_area: 4.,
            min_hole_area: 0.,
            distance: 0.,
        },
        "park" => PolygonMerge::Dissolve {
            min_area: 0.,
            min_hole_area: 0.,
            distance: 0.,
        },
        _ => PolygonMerge::Dissolve {
            min_area: if zoom >= top { 0.0625 } else { 1. },
            min_hole_area: 0.,
            distance: 0.,
        },
    }
}

pub(super) fn filter_tile_polygon_areas(
    mut groups: Vec<TileRingGroup>,
    minimum: f64,
    hole_minimum: f64,
) -> Vec<TileRingGroup> {
    let ring_area = |ring: &[TilePoint]| {
        let Some(origin) = ring.first() else {
            return 0.;
        };
        ring.windows(2)
            .map(|edge| {
                (i64::from(edge[0].x) - i64::from(origin.x))
                    * (i64::from(edge[1].y) - i64::from(origin.y))
                    - (i64::from(edge[1].x) - i64::from(origin.x))
                        * (i64::from(edge[0].y) - i64::from(origin.y))
            })
            .sum::<i64>()
            .unsigned_abs() as f64
            / 2.
    };
    groups.retain_mut(|group| {
        // Not `<=`: a NaN comparison must drop the group too.
        let exterior_area = ring_area(&group.exterior);
        let large_enough = exterior_area > minimum;
        if !large_enough {
            return false;
        }
        if hole_minimum > 0. {
            // Pinned extractPolygons compares holes against minArea when its
            // minHoleArea gate is enabled.
            group.holes.retain(|hole| ring_area(hole) > minimum);
        }
        if let Some(fill) = fill_square(exterior_area, &group.exterior) {
            group.exterior = fill;
        }
        true
    });
    groups
}

/// `FeatureMerge.isFill` and `createFill`: an exterior ring that goes round
/// the whole tile, beyond every edge and without crossing the tile, becomes a
/// canonical square overhanging each edge by the same amount, so filled tiles
/// (open sea, a city's residential area) are byte for byte alike. Planetiler
/// works in tile pixels: `area` and the ring's MVT units are divided by 256
/// and 16 (exactly, powers of two), and the square is encoded as
/// `Math.round(x * 4096 / 256)`.
fn fill_square(area: f64, ring: &[TilePoint]) -> Option<Vec<TilePoint>> {
    const LEFT: u8 = 1;
    const RIGHT: u8 = 2;
    const TOP: u8 = 4;
    const BOTTOM: u8 = 8;
    let area = area / 256.;
    if area < 256. * 256. {
        return None;
    }
    let buffer = (area.sqrt() - 256.) / 2.;
    let (min, max) = (-(buffer * 0.9), 256. + buffer * 0.9);
    let side = |p: &TilePoint| {
        let (x, y) = (f64::from(p.x) / 16., f64::from(p.y) / 16.);
        (if x < min {
            LEFT
        } else if x > max {
            RIGHT
        } else {
            0
        }) | (if y < min {
            TOP
        } else if y > max {
            BOTTOM
        } else {
            0
        })
    };
    let mut visited = 0;
    for edge in ring.windows(2) {
        let (a, b) = (side(&edge[0]), side(&edge[1]));
        visited |= a;
        // VectorGeometry.segmentCrossesTile: the segment may enter the tile.
        if a & b == 0 {
            return None;
        }
    }
    if visited != LEFT | RIGHT | TOP | BOTTOM {
        return None;
    }
    // Math.round: the nearest integer, ties towards positive infinity.
    let round = |v: f64| {
        let floor = v.floor();
        (if v - floor >= 0.5 { floor + 1. } else { floor }) as i32
    };
    let (low, high) = (round(-buffer * 16.), round((buffer + 256.) * 16.));
    Some(vec![
        TilePoint::new(low, low),
        TilePoint::new(high, low),
        TilePoint::new(high, high),
        TilePoint::new(low, high),
        TilePoint::new(low, low),
    ])
}

/// `FeatureMerge.mergeNearbyPolygons` over a group's members, in tile units:
/// members within `distance` pixels of each other become one, and polygons and
/// holes below the areas, in square pixels, are dropped.
pub(super) fn dissolve_members(
    mut members: Vec<Vec<TileRingGroup>>,
    distance: f64,
    min_area: f64,
    min_hole_area: f64,
) -> Vec<TileRingGroup> {
    let (min_area, min_hole_area) = (min_area * 256., min_hole_area * 256.);
    // Clusters whose output the area filter below is certain to drop skip
    // union and unbuffer.
    let drop_below = if std::env::var_os("OTC_NO_DROP_BOUND").is_none() {
        min_area
    } else {
        0.
    };
    let clusters = Members::from_groups(&members).clusters(distance * 16.);
    let mut result = Vec::new();
    let mut cluster_ids = Vec::new();
    for (cluster_id, cluster) in clusters.iter().enumerate() {
        let rings = if let [single] = *cluster {
            // Pinned FeatureMerge leaves singleton clusters encoded as-is,
            // without another precision repair.
            std::mem::take(&mut members[single as usize])
        } else {
            let cluster = cluster
                .iter()
                .map(|&member| to_polygons(&members[member as usize]))
                .collect::<Vec<_>>();
            let (merged, jts) = merge_cluster(&cluster, distance * 16., drop_below);
            if distance > 0. || jts {
                snapped_rings(merged, min_area)
            } else {
                // Its snap/fix and area extraction are scoped to each
                // proximity cluster, not the entire tile.
                from_polygons(merged)
            }
        };
        let filtered = filter_tile_polygon_areas(rings, min_area, min_hole_area);
        if distance > 0. {
            cluster_ids.extend(std::iter::repeat_n(cluster_id, filtered.len()));
        }
        result.extend(filtered);
    }
    if distance > 0. {
        repair_cross_cluster_contacts(result, &cluster_ids)
    } else {
        result
    }
}

/// A merged cluster on the tile grid: nothing where its envelope is below the
/// minimum area, else snapped as `GeoUtils.snapAndFixPolygon` does.
fn snapped_rings(merged: MultiPolygon<f64>, min_area: f64) -> Vec<TileRingGroup> {
    let envelope = merged
        .bounding_rect()
        .map_or(0., |r| r.width() * r.height());
    if envelope < min_area {
        return vec![];
    }
    super::jts_buffer::snap_and_fix(&merged)
        .map(from_grid_polygons)
        .unwrap_or_else(|| from_polygons(merged))
}

/// The polygons of a cluster of two or more members, and whether they came
/// through a buffer. Empty where every exterior is certain to cover
/// `drop_below` or less.
fn merge_cluster(
    cluster: &[MultiPolygon<f64>],
    distance: f64,
    drop_below: f64,
) -> (MultiPolygon<f64>, bool) {
    if distance > 0. {
        // FeatureMerge.bufferUnionUnbuffer, through the port of the pinned
        // JTS buffer and union; the integer overlay remains for inputs
        // outside the port's bounds.
        let merged = super::jts_buffer::buffer_union_unbuffer(cluster, distance, drop_below)
            .unwrap_or_else(|| overlay_buffer_union_unbuffer(cluster, distance, mitre_buffer));
        return (merged, true);
    }
    // Pinned mergeOverlappingPolygons uses minDist=buffer=0: a zero buffer of
    // each connected cluster's collection, through the port of the pinned JTS
    // buffer. Outside the port's bounds, the integer overlay's union with
    // restored source vertices.
    let collection = MultiPolygon(cluster.iter().flat_map(|g| g.0.iter().cloned()).collect());
    match super::jts_buffer::buffer(&collection, 0.) {
        Some(merged) => (merged, true),
        None => (
            super::float_repair::union_with_provenance(cluster)
                .unwrap_or_else(|| unary_union(cluster)),
            false,
        ),
    }
}

fn mitre_buffer(g: &MultiPolygon<f64>, amount: f64) -> MultiPolygon<f64> {
    g.buffer_with_style(
        BufferStyle::new(amount).line_join(LineJoin::Miter(2. * (1_f64 / 5.).asin())),
    )
}

/// Every cluster of `geometries` with its members, merged where it has more
/// than one, and whether through a buffer.
#[cfg(test)]
fn merge_nearby(
    geometries: &[MultiPolygon<f64>],
    distance: f64,
) -> Vec<(Vec<usize>, MultiPolygon<f64>, bool)> {
    nearby_members(geometries, distance)
        .into_iter()
        .map(|members| {
            if let [single] = *members {
                return (members, geometries[single].clone(), false);
            }
            let cluster = members
                .iter()
                .map(|&member| geometries[member].clone())
                .collect::<Vec<_>>();
            let (merged, buffered) = merge_cluster(&cluster, distance, 0.);
            (members, merged, buffered)
        })
        .collect()
}

/// The members of each cluster of `geometries`.
#[cfg(test)]
fn nearby_members(geometries: &[MultiPolygon<f64>], distance: f64) -> Vec<Vec<usize>> {
    let clusters = Members::from_polygons(geometries).clusters(distance);
    let indices = |cluster: &[u32]| cluster.iter().map(|&member| member as usize).collect();
    clusters.iter().map(indices).collect()
}

fn overlay_buffer_union_unbuffer(
    cluster: &[MultiPolygon<f64>],
    distance: f64,
    buffer: impl Fn(&MultiPolygon<f64>, f64) -> MultiPolygon<f64>,
) -> MultiPolygon<f64> {
    let expanded = cluster
        .iter()
        .map(|g| buffer(g, distance))
        .collect::<Vec<_>>();
    let mut merged = buffer(&unary_union(&expanded), -distance);
    let largest = cluster
        .iter()
        .map(Area::unsigned_area)
        .fold(0_f64, f64::max);
    // FeatureMerge.bufferUnionUnbuffer: when the result lost area, unbuffer
    // the buffered members before their union instead, and failing that
    // union the members as they are, as jts_buffer::buffer_union_unbuffer.
    if largest > 100. * 256. && merged.unsigned_area() < largest * 0.95 {
        let collection = MultiPolygon(expanded.into_iter().flat_map(|g| g.0).collect());
        let alternate = buffer(&collection, -distance);
        if alternate.unsigned_area() < largest * 0.95 {
            merged = unary_union(cluster);
        } else if alternate.unsigned_area() > merged.unsigned_area() {
            merged = alternate;
        }
    }
    merged
}

fn line_merge_policy(layer: &str, zoom: u8, attrs: &AttrMap) -> Option<(f64, f64)> {
    let pixels = |meters: f64| {
        meters / super::types::EARTH_CIRCUMFERENCE * 256. * 2_f64.powi(i32::from(zoom))
    };
    match layer {
        "waterway" if (6..=11).contains(&zoom) => Some((
            if zoom <= 8 {
                1.
            } else {
                super::water::merge_min_length_pixels(zoom).unwrap_or(1.)
            },
            4.,
        )),
        "transportation" => Some((
            pixels(match zoom {
                4 => 1000.,
                5 => 500.,
                6 => 100.,
                7 => 50.,
                _ => 0.,
            }),
            4.,
        )),
        "boundary" => Some((1. / 16., 4.)),
        // Trails, power lines and cliffs with the same attributes join into
        // one line, as roads do at zoom 8 and above.
        "sar" => Some((0., 4.)),
        "transportation_name" => {
            let minimum = match zoom {
                6 | 7 => pixels(20_000.),
                8 => pixels(14_000.),
                9 => pixels(8_000.),
                10 => pixels(4_000.),
                11 => pixels(2_000.),
                12 | 13 => attrs
                    .get("name")
                    .or_else(|| attrs.get("ref"))
                    .and_then(|v| {
                        if let AttrValue::String(v) = v {
                            Some(v.encode_utf16().count() as f64 * 6.)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(f64::MAX),
                _ => 0.,
            };
            Some((minimum, 8.))
        }
        _ => None,
    }
}

pub(super) fn snap_line_paths(paths: &mut Vec<Vec<TilePoint>>, scale_exp: u8) {
    for path in paths.iter_mut() {
        if scale_exp != 0 {
            // JTS PrecisionModel rounds half ties toward positive infinity:
            // floor(v / 2^e + 0.5), which is exact in integers as
            // (v + 2^(e-1)) >> e.
            let half = 1_i64 << (scale_exp - 1);
            let snap = |v: i32| ((i64::from(v) + half) >> scale_exp) as i32;
            for p in path.iter_mut() {
                p.x = snap(p.x);
                p.y = snap(p.y);
            }
        }
        path.dedup();
    }
    paths.retain(|p| p.len() >= 2);
}

fn simplify_and_filter_lines(paths: &mut Vec<Vec<TilePoint>>, tolerance: f64, minimum: f64) {
    // LoopLineMerger keeps Edge.length from the snapped, unsimplified graph.
    // Recomputing it after DP incorrectly drops names near the length cutoff.
    let retain: Vec<_> = if minimum > 0. {
        paths
            .iter()
            .map(|p| super::line_merge::path_length(p) >= minimum)
            .collect()
    } else {
        vec![]
    };
    simplify_merged_lines(paths, tolerance);
    if minimum > 0. {
        let mut i = 0;
        paths.retain(|_| {
            let keep = retain[i];
            i += 1;
            keep
        });
    }
}

fn simplify_merged_lines(paths: &mut [Vec<TilePoint>], tolerance: f64) {
    // Shared interior vertices (including a loop's return point) must become
    // graph endpoints before simplification, or a branch can be disconnected.
    let mut counts = BTreeMap::<TilePoint, usize>::new();
    for point in paths.iter().flatten() {
        *counts.entry(*point).or_default() += 1;
    }
    for path in paths {
        let mut result = Vec::new();
        let mut start = 0;
        for i in 1..path.len().saturating_sub(1) {
            if counts[&path[i]] > 1 {
                let mut segment = path[start..=i].to_vec();
                simplify_merged_line(&mut segment, tolerance);
                segment.pop();
                result.extend(segment);
                start = i;
            }
        }
        if start == 0 {
            simplify_merged_line(path, tolerance);
        } else {
            let mut segment = path[start..].to_vec();
            simplify_merged_line(&mut segment, tolerance);
            result.extend(segment);
            *path = result;
        }
    }
}

fn simplify_merged_line(points: &mut Vec<TilePoint>, tolerance: f64) {
    if points.len() <= 2 {
        return;
    }
    // Iterative Douglas-Peucker avoids recursion proportional to input size.
    // Strict comparison preserves the first farthest point and drops points
    // exactly at tolerance, matching the pinned line-merger policy.
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut pending = vec![(0, points.len() - 1)];
    while let Some((first, last)) = pending.pop() {
        let a = points[first];
        let b = points[last];
        let (dx, dy) = (
            f64::from(b.x) - f64::from(a.x),
            f64::from(b.y) - f64::from(a.y),
        );
        let mut maximum = tolerance * tolerance;
        let mut selected = None;
        for (i, p) in points.iter().enumerate().take(last).skip(first + 1) {
            let (mut x, mut y) = (f64::from(a.x), f64::from(a.y));
            if dx != 0. || dy != 0. {
                let t =
                    ((f64::from(p.x) - x) * dx + (f64::from(p.y) - y) * dy) / (dx * dx + dy * dy);
                if t > 1. {
                    x = f64::from(b.x);
                    y = f64::from(b.y);
                } else if t > 0. {
                    x += dx * t;
                    y += dy * t;
                }
            }
            let (px, py) = (f64::from(p.x) - x, f64::from(p.y) - y);
            let distance = px * px + py * py;
            if distance > maximum {
                maximum = distance;
                selected = Some(i);
            }
        }
        if let Some(i) = selected {
            keep[i] = true;
            if i > first + 1 {
                pending.push((first, i));
            }
            if last > i + 1 {
                pending.push((i, last));
            }
        }
    }
    let mut i = 0;
    points.retain(|_| {
        let retained = keep[i];
        i += 1;
        retained
    });
}

fn join_paths(mut paths: Vec<Vec<TilePoint>>) -> Vec<Vec<TilePoint>> {
    // Endpoint adjacency, preserving branch nodes rather than arbitrarily pairing junctions.
    let mut ends: BTreeMap<TilePoint, Vec<usize>> = BTreeMap::new();
    for (i, p) in paths.iter().enumerate() {
        if p.len() > 1 {
            ends.entry(p[0]).or_default().push(i);
            ends.entry(*p.last().unwrap()).or_default().push(i);
        }
    }
    let mut output = vec![];
    for index in 0..paths.len() {
        let mut line = std::mem::take(&mut paths[index]);
        if line.len() < 2 {
            continue;
        }
        for _ in 0..2 {
            loop {
                let endpoint = *line.last().unwrap();
                let Some(neighbors) = ends.get(&endpoint).filter(|v| v.len() == 2) else {
                    break;
                };
                let Some(next) = neighbors.iter().copied().find(|i| !paths[*i].is_empty()) else {
                    break;
                };
                let mut continuation = std::mem::take(&mut paths[next]);
                if continuation[0] != endpoint {
                    continuation.reverse();
                }
                line.extend(continuation.into_iter().skip(1));
            }
            line.reverse();
        }
        output.push(line);
    }
    output
}

fn remove_detail_outside(points: &[TilePoint], min: f64, max: f64) -> Vec<Vec<TilePoint>> {
    if points.len() < 2 {
        return vec![];
    }
    let mut result = vec![];
    let mut current = vec![];
    let mut was_in = false;
    for pair in points.windows(2) {
        let now_in = f64::from(pair[0].x.min(pair[1].x)) <= max
            && f64::from(pair[0].x.max(pair[1].x)) >= min
            && f64::from(pair[0].y.min(pair[1].y)) <= max
            && f64::from(pair[0].y.max(pair[1].y)) >= min;
        if now_in || was_in {
            current.push(pair[0]);
        } else if !current.is_empty() {
            if current.len() >= 2 {
                result.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
        was_in = now_in;
    }
    let last = *points.last().unwrap();
    if was_in
        || (f64::from(last.x) >= min
            && f64::from(last.x) <= max
            && f64::from(last.y) >= min
            && f64::from(last.y) <= max)
    {
        current.push(last);
    }
    if current.len() >= 2 {
        result.push(current);
    }
    result
}

fn to_polygons(groups: &[TileRingGroup]) -> MultiPolygon<f64> {
    let line = |points: &[TilePoint]| {
        LineString(
            points
                .iter()
                .map(|p| Coord {
                    x: f64::from(p.x),
                    y: f64::from(p.y),
                })
                .collect(),
        )
    };
    MultiPolygon(
        groups
            .iter()
            .map(|g| Polygon::new(line(&g.exterior), g.holes.iter().map(|p| line(p)).collect()))
            .collect(),
    )
}

// Positive-distance dissolve is performed per source-proximity cluster. Snapping
// two independently valid clusters can nevertheless leave a small overlap or a
// shared boundary segment in the final MultiPolygon. Repair only those touching
// cross-cluster components; all other rings retain their exact order and bytes.
fn repair_cross_cluster_contacts(
    groups: Vec<TileRingGroup>,
    cluster_ids: &[usize],
) -> Vec<TileRingGroup> {
    let count = groups.len();
    if count < 2 || cluster_ids.len() != count {
        return groups;
    }
    let polygons = to_polygons(&groups).0;
    let bounds = polygons
        .iter()
        .map(BoundingRect::bounding_rect)
        .collect::<Vec<_>>();
    let mut order = (0..count).collect::<Vec<_>>();
    order.sort_by(|&a, &b| {
        bounds[a]
            .as_ref()
            .map(|r| r.min().x)
            .unwrap_or(f64::INFINITY)
            .total_cmp(
                &bounds[b]
                    .as_ref()
                    .map(|r| r.min().x)
                    .unwrap_or(f64::INFINITY),
            )
    });
    let mut parent = (0..count).collect::<Vec<_>>();
    fn root(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        index
    }
    let mut has_contact = false;
    for (position, &a) in order.iter().enumerate() {
        let Some(ra) = bounds[a] else { continue };
        for &b in &order[position + 1..] {
            let Some(rb) = bounds[b] else { continue };
            if rb.min().x > ra.max().x {
                break;
            }
            if cluster_ids[a] == cluster_ids[b]
                || rb.min().y > ra.max().y
                || ra.min().y > rb.max().y
            {
                continue;
            }
            let related = || {
                let relation = polygons[a].relate(&polygons[b]);
                let overlap =
                    relation.get(CoordPos::Inside, CoordPos::Inside) == Dimensions::TwoDimensional;
                let shared_edge = relation.get(CoordPos::OnBoundary, CoordPos::OnBoundary)
                    == Dimensions::OneDimensional;
                overlap || shared_edge
            };
            let direct = boundaries_apart_contact(&groups[a], &groups[b], ra, rb);
            #[cfg(test)]
            contact_stats::count(direct, &related);
            if direct.unwrap_or_else(related) {
                let ra = root(&mut parent, a);
                let rb = root(&mut parent, b);
                parent[rb] = ra;
                has_contact = true;
            }
        }
    }
    if !has_contact {
        return groups;
    }
    let mut components = BTreeMap::<usize, Vec<usize>>::new();
    for index in 0..count {
        components
            .entry(root(&mut parent, index))
            .or_default()
            .push(index);
    }
    let mut replacements = BTreeMap::<usize, Vec<TileRingGroup>>::new();
    let mut skip = vec![false; count];
    for members in components.into_values().filter(|members| members.len() > 1) {
        let candidate =
            super::repair::repair_groups(members.iter().map(|&i| groups[i].clone()).collect());
        if candidate.is_empty() || !super::polygon_validity::is_valid(&to_polygons(&candidate)) {
            continue;
        }
        let first = members[0];
        for &index in &members[1..] {
            skip[index] = true;
        }
        replacements.insert(first, candidate);
    }
    let mut output = Vec::with_capacity(count);
    let original = groups.clone();
    for (index, group) in groups.into_iter().enumerate() {
        if let Some(repaired) = replacements.remove(&index) {
            output.extend(repaired);
        } else if !skip[index] {
            output.push(group);
        }
    }
    // A repaired component can round into an otherwise untouched neighbor.
    // Accept the local substitutions only if the final collection is valid.
    if super::polygon_validity::is_valid(&to_polygons(&output)) {
        output
    } else {
        original
    }
}

/// Whether two polygons of different clusters overlap or share an edge, when
/// that can be read off without their full relation: `Some(true)` where two
/// boundary segments cross properly, `Some(false)` or `Some(true)` where the
/// boundaries stay apart (disjoint, or one polygon inside the other), and
/// `None` where they touch at a point or along a line, which is left to the
/// relation matrix. Only segments that reach the overlap of the two boxes
/// `ra` and `rb` can meet.
fn boundaries_apart_contact(
    a: &TileRingGroup,
    b: &TileRingGroup,
    ra: Rect<f64>,
    rb: Rect<f64>,
) -> Option<bool> {
    type Segment = (TilePoint, TilePoint);
    thread_local! {
        static SEGMENTS: std::cell::RefCell<(Vec<Segment>, Vec<Segment>)> =
            const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
    }
    let min_x = ra.min().x.max(rb.min().x) as i32;
    let max_x = ra.max().x.min(rb.max().x) as i32;
    let min_y = ra.min().y.max(rb.min().y) as i32;
    let max_y = ra.max().y.min(rb.max().y) as i32;
    let collect = |g: &TileRingGroup, out: &mut Vec<Segment>| {
        out.clear();
        for ring in std::iter::once(&g.exterior).chain(&g.holes) {
            for pair in ring.windows(2) {
                let (p, q) = (pair[0], pair[1]);
                if p.x.max(q.x) >= min_x
                    && p.x.min(q.x) <= max_x
                    && p.y.max(q.y) >= min_y
                    && p.y.min(q.y) <= max_y
                {
                    out.push((p, q));
                }
            }
        }
    };
    let side = |p: TilePoint, q: TilePoint, r: TilePoint| {
        let cross = i64::from(q.x - p.x) * i64::from(r.y - p.y)
            - i64::from(q.y - p.y) * i64::from(r.x - p.x);
        cross.signum()
    };
    let in_box = |(p, q): Segment, r: TilePoint| {
        r.x >= p.x.min(q.x) && r.x <= p.x.max(q.x) && r.y >= p.y.min(q.y) && r.y <= p.y.max(q.y)
    };
    // 2 for a proper crossing, 1 for any other contact, 0 for none.
    let meet = |s: Segment, t: Segment| {
        if s.0.x.max(s.1.x) < t.0.x.min(t.1.x)
            || t.0.x.max(t.1.x) < s.0.x.min(s.1.x)
            || s.0.y.max(s.1.y) < t.0.y.min(t.1.y)
            || t.0.y.max(t.1.y) < s.0.y.min(s.1.y)
        {
            return 0;
        }
        let (d1, d2) = (side(t.0, t.1, s.0), side(t.0, t.1, s.1));
        let (d3, d4) = (side(s.0, s.1, t.0), side(s.0, s.1, t.1));
        if d1 * d2 < 0 && d3 * d4 < 0 {
            2
        } else {
            u8::from(
                (d1 == 0 && in_box(t, s.0))
                    || (d2 == 0 && in_box(t, s.1))
                    || (d3 == 0 && in_box(s, t.0))
                    || (d4 == 0 && in_box(s, t.1)),
            )
        }
    };
    let touching = SEGMENTS.with_borrow_mut(|(sa, sb)| {
        collect(a, sa);
        if sa.is_empty() {
            return Some(false);
        }
        collect(b, sb);
        let mut touching = false;
        if sa.len() * sb.len() <= DIRECT_SCAN_PAIRS {
            for &s in sa.iter() {
                for &t in sb.iter() {
                    match meet(s, t) {
                        2 => return None,
                        1 => touching = true,
                        _ => {}
                    }
                }
            }
            return Some(touching);
        }
        // Both lists by their left end; each segment meets the later-starting
        // ones of the other list that begin before it ends.
        let left = |s: &Segment| s.0.x.min(s.1.x);
        sa.sort_unstable_by_key(left);
        sb.sort_unstable_by_key(left);
        let (mut i, mut j) = (0, 0);
        while i < sa.len() && j < sb.len() {
            let (first, rest, advance_a) = if left(&sa[i]) <= left(&sb[j]) {
                (sa[i], &sb[j..], true)
            } else {
                (sb[j], &sa[i..], false)
            };
            let end = first.0.x.max(first.1.x);
            for &other in rest {
                if left(&other) > end {
                    break;
                }
                match meet(first, other) {
                    2 => return None,
                    1 => touching = true,
                    _ => {}
                }
            }
            if advance_a {
                i += 1;
            } else {
                j += 1;
            }
        }
        Some(touching)
    });
    match touching {
        // A proper crossing: the interiors overlap around it.
        None => return Some(true),
        Some(true) => return None,
        Some(false) => {}
    }
    // Boundaries that never meet: the interiors overlap only if one polygon
    // holds the other, and then it holds the other's first vertex.
    let holds = |g: &TileRingGroup, r: Rect<f64>, point: TilePoint| {
        let (x, y) = (f64::from(point.x), f64::from(point.y));
        if x < r.min().x || x > r.max().x || y < r.min().y || y > r.max().y {
            return false;
        }
        let mut inside = false;
        for ring in std::iter::once(&g.exterior).chain(&g.holes) {
            for pair in ring.windows(2) {
                let (p, q) = (pair[0], pair[1]);
                if (p.y > point.y) != (q.y > point.y) {
                    let turn = side(p, q, point);
                    if (q.y > p.y) == (turn > 0) {
                        inside = !inside;
                    }
                }
            }
        }
        inside
    };
    let (Some(&first_a), Some(&first_b)) = (a.exterior.first(), b.exterior.first()) else {
        return None;
    };
    Some(holds(b, rb, first_a) || holds(a, ra, first_b))
}

#[cfg(test)]
mod contact_stats {
    thread_local! {
        /// Whether to compare every direct answer with the relation matrix.
        pub(super) static VERIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Pairs answered directly as apart, as in contact, left to the
        /// matrix, and answered differently from the matrix.
        pub(super) static COUNTS: std::cell::Cell<[usize; 4]> = const { std::cell::Cell::new([0; 4]) };
    }

    pub(super) fn count(direct: Option<bool>, related: &dyn Fn() -> bool) {
        let mut counts = COUNTS.get();
        match direct {
            Some(false) => counts[0] += 1,
            Some(true) => counts[1] += 1,
            None => counts[2] += 1,
        }
        if VERIFY.get() && direct.is_some_and(|d| d != related()) {
            counts[3] += 1;
        }
        COUNTS.set(counts);
    }
}

/// Polygons already on the MVT grid, in tile ring orientation.
pub(super) fn from_grid_polygons(polygons: MultiPolygon<f64>) -> Vec<TileRingGroup> {
    let ring = |line: &LineString<f64>, positive: bool| {
        let mut p = line
            .0
            .iter()
            .map(|c| TilePoint::new(c.x as i32, c.y as i32))
            .collect::<Vec<_>>();
        p.dedup();
        let area = p
            .windows(2)
            .map(|w| i64::from(w[0].x) * i64::from(w[1].y) - i64::from(w[1].x) * i64::from(w[0].y))
            .sum::<i64>();
        if area != 0 && (area > 0) != positive {
            p.reverse();
        }
        p
    };
    polygons
        .0
        .iter()
        .map(|p| TileRingGroup {
            exterior: ring(p.exterior(), true),
            holes: p.interiors().iter().map(|h| ring(h, false)).collect(),
        })
        .filter(|g| g.exterior.len() >= 4)
        .collect()
}

fn from_polygons(polygons: MultiPolygon<f64>) -> Vec<TileRingGroup> {
    fn ring(line: &LineString<f64>, positive: bool) -> Vec<TilePoint> {
        let mut p = line
            .0
            .iter()
            // Match the pinned JTS PrecisionModel at negative buffer coordinates:
            // half ties round toward positive infinity, as in the renderer.
            .map(|c| TilePoint::new((c.x + 0.5).floor() as i32, (c.y + 0.5).floor() as i32))
            .collect::<Vec<_>>();
        p.dedup();
        let area = p
            .windows(2)
            .map(|w| i64::from(w[0].x) * i64::from(w[1].y) - i64::from(w[1].x) * i64::from(w[0].y))
            .sum::<i64>();
        if area == 0 {
            return vec![];
        }
        if (area > 0) != positive {
            p.reverse();
        }
        p
    }
    let groups = polygons
        .0
        .into_iter()
        .filter(|p| p.unsigned_area() > 0.)
        .filter_map(|p| {
            let exterior = ring(p.exterior(), true);
            if exterior.len() < 4 {
                return None;
            }
            Some(TileRingGroup {
                exterior,
                holes: p
                    .interiors()
                    .iter()
                    .map(|h| ring(h, false))
                    .filter(|h| h.len() >= 4)
                    .collect(),
            })
        })
        .collect();
    super::repair::repair_groups(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    #[test]
    fn actual_landuse_cross_cluster_overlap_repairs_only_contacting_component() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-landuse-18255700-cross-cluster.json"
        ))
        .unwrap();
        let mut groups = fixture["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                serde_json::from_value::<TileRingGroup>(entry["geometry"].clone()).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(groups.len(), 2);
        let before_area = to_polygons(&groups).unsigned_area();
        assert!(groups.iter().all(
            |group| super::super::polygon_validity::is_valid(&to_polygons(std::slice::from_ref(
                group
            )))
        ));
        assert!(!super::super::polygon_validity::is_valid(&to_polygons(
            &groups
        )));
        let untouched = TileRingGroup {
            exterior: vec![(0, 0), (40, 0), (40, 40), (0, 40), (0, 0)]
                .into_iter()
                .map(|(x, y)| TilePoint::new(x, y))
                .collect(),
            holes: vec![
                vec![(10, 10), (10, 20), (20, 20), (20, 10), (10, 10)]
                    .into_iter()
                    .map(|(x, y)| TilePoint::new(x, y))
                    .collect(),
            ],
        };
        groups.insert(1, untouched.clone());
        let repaired = repair_cross_cluster_contacts(groups, &[8, 999, 211]);
        assert!(super::super::polygon_validity::is_valid(&to_polygons(
            &repaired
        )));
        let repaired_pair_area = to_polygons(&[repaired[0].clone()]).unsigned_area();
        assert!((before_area - repaired_pair_area).abs() < 2.);
        assert_eq!(repaired[1], untouched);
        assert_eq!(repaired[1].holes.len(), 1);
        assert!(repaired.iter().all(|group| {
            group
                .exterior
                .windows(2)
                .map(|w| {
                    i64::from(w[0].x) * i64::from(w[1].y) - i64::from(w[1].x) * i64::from(w[0].y)
                })
                .sum::<i64>()
                > 0
                && group.holes.iter().all(|hole| {
                    hole.windows(2)
                        .map(|w| {
                            i64::from(w[0].x) * i64::from(w[1].y)
                                - i64::from(w[1].x) * i64::from(w[0].y)
                        })
                        .sum::<i64>()
                        < 0
                })
        }));
    }

    #[test]
    fn cross_cluster_guard_keeps_valid_point_contacts_and_disjoint_holes_exactly() {
        let square = |x: i32, y: i32| TileRingGroup {
            exterior: vec![(x, y), (x + 40, y), (x + 40, y + 40), (x, y + 40), (x, y)]
                .into_iter()
                .map(|(x, y)| TilePoint::new(x, y))
                .collect(),
            holes: vec![],
        };
        let mut holed = square(100, 100);
        holed.holes.push(
            vec![(110, 110), (110, 120), (120, 120), (120, 110), (110, 110)]
                .into_iter()
                .map(|(x, y)| TilePoint::new(x, y))
                .collect(),
        );
        let groups = vec![square(0, 0), square(40, 40), holed];
        assert!(super::super::polygon_validity::is_valid(&to_polygons(
            &groups
        )));
        assert_eq!(
            repair_cross_cluster_contacts(groups.clone(), &[0, 1, 2]),
            groups
        );
        assert_eq!(
            repair_cross_cluster_contacts(groups.clone(), &[0, 0, 2]),
            groups
        );
    }

    #[test]
    fn direct_contact_answers_agree_with_the_relation_matrix() {
        let ring = |points: &[(i32, i32)]| {
            points
                .iter()
                .map(|&(x, y)| TilePoint::new(x, y))
                .collect::<Vec<_>>()
        };
        let square = |x: i32, y: i32, side: i32| TileRingGroup {
            exterior: ring(&[
                (x, y),
                (x + side, y),
                (x + side, y + side),
                (x, y + side),
                (x, y),
            ]),
            holes: vec![],
        };
        let mut frame = square(0, 0, 100);
        frame
            .holes
            .push(ring(&[(20, 20), (20, 80), (80, 80), (80, 20), (20, 20)]));
        let diamond = TileRingGroup {
            exterior: ring(&[(50, -10), (110, 50), (50, 110), (-10, 50), (50, -10)]),
            holes: vec![],
        };
        // An L whose box holds the square in its notch.
        let corner = TileRingGroup {
            exterior: ring(&[
                (0, 0),
                (100, 0),
                (100, 10),
                (10, 10),
                (10, 100),
                (0, 100),
                (0, 0),
            ]),
            holes: vec![],
        };
        let cases = [
            (
                "far apart",
                square(0, 0, 10),
                square(50, 50, 10),
                Some(false),
            ),
            ("in the notch", corner, square(40, 40, 20), Some(false)),
            ("crossing", square(0, 0, 100), diamond, Some(true)),
            ("inside", square(0, 0, 100), square(40, 40, 20), Some(true)),
            (
                "in the hole",
                frame.clone(),
                square(40, 40, 20),
                Some(false),
            ),
            ("in the ring", frame.clone(), square(5, 5, 10), Some(true)),
            (
                "around the hole",
                frame.clone(),
                square(10, 10, 80),
                Some(true),
            ),
            ("shared edge", square(0, 0, 20), square(20, 0, 20), None),
            ("shared corner", square(0, 0, 20), square(20, 20, 20), None),
            (
                "corner on an edge",
                square(0, 0, 20),
                square(20, 10, 20),
                None,
            ),
            ("same square", square(0, 0, 20), square(0, 0, 20), None),
            ("on the hole", frame, square(20, 20, 60), None),
        ];
        for (name, a, b, expected) in cases {
            let polygons = to_polygons(&[a.clone(), b.clone()]).0;
            let rect = |p: &Polygon<f64>| p.bounding_rect().unwrap();
            let (ra, rb) = (rect(&polygons[0]), rect(&polygons[1]));
            let relation = polygons[0].relate(&polygons[1]);
            let related = relation.get(CoordPos::Inside, CoordPos::Inside)
                == Dimensions::TwoDimensional
                || relation.get(CoordPos::OnBoundary, CoordPos::OnBoundary)
                    == Dimensions::OneDimensional;
            for direct in [
                boundaries_apart_contact(&a, &b, ra, rb),
                boundaries_apart_contact(&b, &a, rb, ra),
            ] {
                assert_eq!(direct, expected, "{name}");
                if let Some(direct) = direct {
                    assert_eq!(direct, related, "{name}");
                }
            }
        }
        // Long rings take the sweep over sorted segments: two combs whose
        // teeth interleave without touching, then shifted until they cross.
        let comb = |x: i32, y: i32, up: bool| {
            let mut points = vec![(x, y)];
            let tip = if up { y + 100 } else { y - 100 };
            for tooth in 0..80 {
                let left = x + tooth * 20;
                points.extend([(left, tip), (left + 5, tip), (left + 5, y)]);
                points.push((left + 20, y));
            }
            let back = if up { y - 5 } else { y + 5 };
            points.extend([(x + 1600, back), (x, back), (x, y)]);
            TileRingGroup {
                exterior: ring(&points),
                holes: vec![],
            }
        };
        let rect = |g: &TileRingGroup| {
            to_polygons(std::slice::from_ref(g))
                .bounding_rect()
                .unwrap()
        };
        let (lower, apart, crossing) =
            (comb(0, 0, true), comb(10, 110, false), comb(3, 110, false));
        assert!(lower.exterior.len() * apart.exterior.len() > DIRECT_SCAN_PAIRS);
        assert_eq!(
            boundaries_apart_contact(&lower, &apart, rect(&lower), rect(&apart)),
            Some(false)
        );
        assert_eq!(
            boundaries_apart_contact(&lower, &crossing, rect(&lower), rect(&crossing)),
            Some(true)
        );
    }

    #[test]
    fn cross_cluster_shared_edge_repair_keeps_unrelated_hole() {
        let ring = |points: &[(i32, i32)]| {
            points
                .iter()
                .map(|&(x, y)| TilePoint::new(x, y))
                .collect::<Vec<_>>()
        };
        let left = TileRingGroup {
            exterior: ring(&[(0, 0), (20, 0), (20, 20), (0, 20), (0, 0)]),
            holes: vec![],
        };
        let right = TileRingGroup {
            exterior: ring(&[(20, 0), (40, 0), (40, 20), (20, 20), (20, 0)]),
            holes: vec![],
        };
        let untouched = TileRingGroup {
            exterior: ring(&[(100, 100), (140, 100), (140, 140), (100, 140), (100, 100)]),
            holes: vec![ring(&[
                (110, 110),
                (110, 120),
                (120, 120),
                (120, 110),
                (110, 110),
            ])],
        };
        let groups = vec![left, untouched.clone(), right];
        assert!(!super::super::polygon_validity::is_valid(&to_polygons(
            &groups
        )));
        let result = repair_cross_cluster_contacts(groups, &[0, 2, 1]);
        assert!(super::super::polygon_validity::is_valid(&to_polygons(
            &result
        )));
        assert_eq!(result[1], untouched);
    }

    #[test]
    fn actual_forest_union_preserves_reference_collinear_vertices() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-landcover-union-1940350350.json"
        ))
        .unwrap();
        let mut records: Vec<Record> = serde_json::from_value(fixture["input"].clone()).unwrap();
        // Captured after the group predicate consumed _numpoints. All six
        // records already passed the z13 forest <300-point predicate.
        for record in &mut records {
            record.attrs.insert("_numpoints".into(), AttrValue::Int(0));
        }
        let expected: Vec<TileRingGroup> =
            serde_json::from_value(fixture["expected"].clone()).unwrap();
        let merged = merge_geometries(records).unwrap();
        assert_eq!(merged.len(), 1);
        let TileGeometry::Polygon(actual) = &merged[0].geometry else {
            panic!("polygon");
        };
        let canonical_ring = |points: &[TilePoint]| {
            let open = &points[..points.len() - 1];
            let mut candidates = Vec::new();
            for reverse in [false, true] {
                let mut ring = open.to_vec();
                if reverse {
                    ring.reverse();
                }
                for i in 0..ring.len() {
                    candidates.push(
                        ring[i..]
                            .iter()
                            .chain(&ring[..i])
                            .copied()
                            .collect::<Vec<_>>(),
                    );
                }
            }
            candidates.into_iter().min().unwrap()
        };
        let canonical = |groups: &[TileRingGroup]| {
            let mut result = groups
                .iter()
                .map(|g| {
                    let mut holes = g
                        .holes
                        .iter()
                        .map(|r| canonical_ring(r))
                        .collect::<Vec<_>>();
                    holes.sort();
                    (canonical_ring(&g.exterior), holes)
                })
                .collect::<Vec<_>>();
            result.sort();
            result
        };
        assert_eq!(canonical(actual), canonical(&expected));
    }
    #[test]
    fn lone_water_feature_keeps_small_components() {
        let mut record = polygon_record("water", 11, 1232, 0);
        record.geometry = TileGeometry::Polygon(vec![TileRingGroup {
            exterior: vec![
                TilePoint::new(0, 0),
                TilePoint::new(8, 0),
                TilePoint::new(8, 8),
                TilePoint::new(0, 8),
                TilePoint::new(0, 0),
            ],
            holes: vec![],
        }]);
        let expected = record.geometry.clone();
        let output = merge_geometries(vec![record]).unwrap();
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].geometry, expected);
        assert_eq!(output[0].id, 1232);
    }
    #[test]
    fn water_singleton_postmerge_retains_actual_collinear_ring_vertex() {
        use geo_types::Geometry;
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-water-collinear-833626865.json"
        ))
        .unwrap();
        let coordinates = fixture["coordinates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|point| (point[0].as_f64().unwrap(), point[1].as_f64().unwrap()))
            .collect::<Vec<_>>();
        let source = super::super::types::Source {
            id: 8336268652,
            osm_id: 833626865,
            kind: super::super::types::SourceKind::Way,
            source_layer: "osm".into(),
            tags: BTreeMap::from([("natural".into(), "water".into())]).into(),
            geometry: Geometry::Polygon(Polygon::new(LineString::from(coordinates), vec![])),
            relations: vec![],
        };
        let mut features = Vec::new();
        super::super::water::State::default().process(&source, &mut features);
        let feature = features
            .into_iter()
            .find(|feature| feature.layer == "water" && feature.min_zoom == 12)
            .unwrap();
        let tile = pmtiles::TileId::from(pmtiles::TileCoord::new(12, 2272, 1389).unwrap()).value();
        let mut records = Vec::new();
        super::super::render::emit_with_record_sink(
            feature,
            &CompileBounds::new(51., 49., 21., 18.).into(),
            12,
            12,
            &mut |record| {
                records.push(record);
                Ok(())
            },
        )
        .unwrap();
        let input = records
            .into_iter()
            .find(|record| record.tile_id == tile)
            .unwrap();
        let expected = input.geometry.clone();
        let merged = merge_geometries(vec![input]).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].geometry, expected);
    }

    #[test]
    fn rings_round_the_whole_tile_become_the_canonical_fill_square() {
        let ring = |points: &[(i32, i32)]| {
            points
                .iter()
                .map(|&(x, y)| TilePoint::new(x, y))
                .collect::<Vec<_>>()
        };
        // An ocean polygon from a 4-pixel buffer (64 MVT units) with collinear
        // nodes left on two edges by the union, as Pomorskie's open sea tiles
        // had: 7 points become Planetiler's 5.
        let sea = TileRingGroup {
            exterior: ring(&[
                (-64, -64),
                (2000, -64),
                (4160, -64),
                (4160, 4160),
                (-64, 4160),
                (-64, 1000),
                (-64, -64),
            ]),
            holes: vec![ring(&[
                (100, 100),
                (100, 200),
                (200, 200),
                (200, 100),
                (100, 100),
            ])],
        };
        let kept = filter_tile_polygon_areas(vec![sea.clone()], 256., 0.);
        assert_eq!(
            kept[0].exterior,
            ring(&[
                (-64, -64),
                (4160, -64),
                (4160, 4160),
                (-64, 4160),
                (-64, -64)
            ])
        );
        assert_eq!(kept[0].holes, sea.holes, "holes are kept");
        // The overhang comes from the area: a ring slightly inside the
        // buffer on one side still fills, with a square of the same area.
        let uneven = TileRingGroup {
            exterior: ring(&[
                (-64, -60),
                (4160, -60),
                (4160, 4160),
                (-64, 4160),
                (-64, -60),
            ]),
            holes: vec![],
        };
        let square = &filter_tile_polygon_areas(vec![uneven], 256., 0.)[0].exterior;
        // 4224 by 4220 units is 69,630 px², a 263.875 px square: 3.9375 px
        // (63 units) over each edge.
        assert_eq!(square[0], TilePoint::new(-63, -63));
        assert_eq!(square[2], TilePoint::new(4159, 4159));
        // Not a fill: the ring dips into the tile on its right side.
        let notched = TileRingGroup {
            exterior: ring(&[
                (-64, -64),
                (4160, -64),
                (4160, 2000),
                (3000, 2048),
                (4160, 2100),
                (4160, 4160),
                (-64, 4160),
                (-64, -64),
            ]),
            holes: vec![],
        };
        assert_eq!(
            filter_tile_polygon_areas(vec![notched.clone()], 256., 0.)[0].exterior,
            notched.exterior
        );
        // Not a fill: smaller than the tile.
        let small = TileRingGroup {
            exterior: ring(&[(0, 0), (4000, 0), (4000, 4000), (0, 4000), (0, 0)]),
            holes: vec![],
        };
        assert_eq!(
            filter_tile_polygon_areas(vec![small.clone()], 256., 0.)[0].exterior,
            small.exterior
        );
    }

    #[test]
    fn polygon_singletons_preserve_encoded_rings_and_zero_distance_clusters() {
        let ring = |x: i32| {
            vec![
                TilePoint::new(x, 0),
                TilePoint::new(x + 32, 0),
                TilePoint::new(x + 32, 32),
                TilePoint::new(x, 32),
                TilePoint::new(x, 0),
            ]
        };
        let first = TileRingGroup {
            exterior: ring(100),
            holes: vec![ring(108)],
        };
        let second = TileRingGroup {
            exterior: ring(200),
            holes: vec![],
        };
        let mut records = Vec::new();
        for (id, geometry) in [(11, first.clone()), (22, second.clone())] {
            let mut item = record(id);
            item.layer = "water".into();
            item.geometry = TileGeometry::Polygon(vec![geometry]);
            records.push(item);
        }
        let merged = merge_geometries(records).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, 10);
        assert_eq!(
            merged[0].geometry,
            TileGeometry::Polygon(vec![first, second])
        );

        // Pinned mergeOverlappingPolygons uses minDist=0; touching polygons
        // must be connected, while distant ones remain singleton clusters.
        let clusters = merge_nearby(
            &[
                to_polygons(&[TileRingGroup {
                    exterior: ring(0),
                    holes: vec![],
                }]),
                to_polygons(&[TileRingGroup {
                    exterior: ring(32),
                    holes: vec![],
                }]),
                to_polygons(&[TileRingGroup {
                    exterior: ring(100),
                    holes: vec![],
                }]),
            ],
            0.,
        );
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].0, vec![0, 1]);
        assert_eq!(clusters[1].0, vec![2]);
    }

    #[test]
    fn captured_landuse_merge_replays_ordered_257_source_records() {
        let records: Vec<Record> = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-landuse-202730640-premerge.json"
        ))
        .unwrap();
        assert_eq!(records.len(), 257);
        let clusters = merge_nearby(
            &records
                .iter()
                .map(|record| match &record.geometry {
                    TileGeometry::Polygon(groups) => to_polygons(groups),
                    _ => panic!("captured input must be polygon"),
                })
                .collect::<Vec<_>>(),
            1.6,
        );
        // Pinned FeatureMerge.groupPolygonsByProximity gives 213 clusters,
        // including 185 singletons, on these exact rendered input records.
        assert_eq!(clusters.len(), 213);
        assert_eq!(
            clusters
                .iter()
                .filter(|(members, ..)| members.len() == 1)
                .count(),
            185
        );
        let merged = merge_geometries(records).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, 202730640);
        let TileGeometry::Polygon(groups) = &merged[0].geometry else {
            panic!("landuse merge must produce polygons");
        };
        assert!(groups.iter().all(|g| g.exterior.len() >= 4));
        assert!(
            groups
                .iter()
                .all(|g| g.exterior.first() == g.exterior.last())
        );
        // The pinned merge of these records, which is also the reference
        // archive's feature: 205 components, two holes, 2005 ring points
        // and 1,217,277 MVT units squared.
        let area2 = |r: &[TilePoint]| {
            r.windows(2)
                .map(|w| {
                    i64::from(w[0].x) * i64::from(w[1].y) - i64::from(w[1].x) * i64::from(w[0].y)
                })
                .sum::<i64>()
        };
        assert_eq!(groups.len(), 205);
        assert_eq!(groups.iter().map(|g| g.holes.len()).sum::<usize>(), 2);
        assert_eq!(groups.iter().map(|g| g.exterior.len()).sum::<usize>(), 2005);
        assert_eq!(
            groups
                .iter()
                .map(|g| area2(&g.exterior) + g.holes.iter().map(|h| area2(h)).sum::<i64>())
                .sum::<i64>(),
            2 * 1_217_277
        );
    }

    #[test]
    fn merged_clusters_match_pinned_feature_merge() {
        // Each case exercises one JTS behaviour: the union's ring start, which
        // the erosion's input simplification never deletes; BufferOp's
        // reduced-precision retry; snapAndFixPolygon's precision reducer with
        // a hole that touches its shell; an EdgeEndStar end replaced by a
        // collinear one, which makes JTS retry the erosion; the zero-buffer
        // repair of an invalid erosion before the precision reducer; a
        // collapsed vertex made a node by SegmentNodeList; the limited mitre
        // join's bevel; and the zero-distance buffer of landcover, whose
        // pointwise rounding leaves a collinear ring that JTS rejects.
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-merge-jts-clusters.json"
        ))
        .unwrap();
        let normalize = |rings: Vec<Vec<(i32, i32)>>| {
            let mut rings = rings
                .into_iter()
                .enumerate()
                .map(|(i, mut ring)| {
                    if ring.first() == ring.last() {
                        ring.pop();
                    }
                    let area = (0..ring.len())
                        .map(|k| {
                            let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
                            i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1)
                        })
                        .sum::<i64>();
                    if (area > 0) != (i == 0) {
                        ring.reverse();
                    }
                    let start = (0..ring.len()).min_by_key(|&k| ring[k]).unwrap();
                    ring.rotate_left(start);
                    ring
                })
                .collect::<Vec<_>>();
            rings[1..].sort();
            rings
        };
        for case in fixture["cases"].as_array().unwrap() {
            let records: Vec<Record> = serde_json::from_value(case["records"].clone()).unwrap();
            let merged = merge_geometries(records).unwrap();
            assert_eq!(merged.len(), 1, "{}", case["name"]);
            let TileGeometry::Polygon(groups) = &merged[0].geometry else {
                panic!("merged cluster must be polygonal");
            };
            let mut actual = groups
                .iter()
                .map(|g| {
                    normalize(
                        std::iter::once(&g.exterior)
                            .chain(&g.holes)
                            .map(|r| r.iter().map(|p| (p.x, p.y)).collect())
                            .collect(),
                    )
                })
                .collect::<Vec<_>>();
            let mut expected = case["expected"]
                .as_array()
                .unwrap()
                .iter()
                .map(|polygon| {
                    let rings: Vec<Vec<[i32; 2]>> =
                        serde_json::from_value(polygon.clone()).unwrap();
                    normalize(
                        rings
                            .into_iter()
                            .map(|r| r.into_iter().map(|p| (p[0], p[1])).collect())
                            .collect(),
                    )
                })
                .collect::<Vec<_>>();
            actual.sort();
            expected.sort();
            assert_eq!(actual, expected, "{}", case["name"]);
        }
    }

    #[test]
    fn merged_polygon_rounding_matches_jts_at_negative_half_coordinates() {
        let polygon = Polygon::new(
            LineString::from(vec![
                (-0.5, -0.5),
                (15.5, -0.5),
                (15.5, 15.5),
                (-0.5, 15.5),
                (-0.5, -0.5),
            ]),
            vec![],
        );
        let groups = from_polygons(MultiPolygon(vec![polygon]));
        assert_eq!(groups.len(), 1);
        assert!(groups[0].holes.is_empty());
        assert_eq!(groups[0].exterior.len(), 5);
        for point in [
            TilePoint::new(0, 0),
            TilePoint::new(16, 0),
            TilePoint::new(16, 16),
            TilePoint::new(0, 16),
        ] {
            assert!(groups[0].exterior.contains(&point));
        }
    }

    #[test]
    fn records_that_repeat_attributes_share_them_without_a_difference() {
        // Runs of equal attributes, some coming back later, in layers that
        // merge by them, change them, or do neither.
        for (layer, zoom) in [
            ("building", 14),
            ("building", 13),
            ("landcover", 9),
            ("transportation", 14),
            ("poi", 14),
        ] {
            let encoded = (0..60_u64)
                .map(|i| {
                    let mut r = polygon_record(layer, zoom, i, i as i32 * 70);
                    if layer == "transportation" {
                        r.geometry = TileGeometry::Line {
                            scale_exp: 0,
                            paths: vec![vec![
                                TilePoint::new(i as i32 * 9, 0),
                                TilePoint::new(i as i32 * 9 + 5, 40),
                            ]],
                        };
                        r.attrs
                            .insert("oneway".into(), AttrValue::Int((i / 20) as i64));
                    } else if layer == "poi" {
                        r.geometry = record(i).geometry;
                        r.rank = true;
                    }
                    r.attrs
                        .insert("class".into(), AttrValue::String("a class".into()));
                    r.attrs.insert(
                        "subclass".into(),
                        AttrValue::String(if i % 30 < 15 { "wood" } else { "grass" }.into()),
                    );
                    r.attrs.insert(
                        "_numpoints".into(),
                        AttrValue::Int((i / 5 % 3) as i64 * 200),
                    );
                    r
                })
                .map(|r| EncodedRecord::encode(&r, seq(r.id)).unwrap())
                .collect::<Vec<_>>();
            let json = |records: &[Record]| {
                records
                    .iter()
                    .map(|r| serde_json::to_string(r).unwrap())
                    .collect::<Vec<_>>()
            };
            let key = &encoded[0].key;
            let parts = encoded
                .iter()
                .map(|r| (r.payload.parts(), r.key.sort_key, r.key.id));
            let shared = decode_layer(key.tile_id, &key.layer, parts).unwrap();
            let alone = encoded
                .into_iter()
                .map(|r| r.decode().unwrap())
                .collect::<Vec<_>>();
            let handles = shared
                .windows(2)
                .filter(|w| w[0].attrs.is_shared_with(&w[1].attrs))
                .count();
            assert_eq!(handles, 48, "{layer}");
            assert_eq!(json(&shared), json(&alone), "{layer}");
            let merged = |records| merge_geometries(point_density(records)).unwrap();
            assert_eq!(json(&merged(shared)), json(&merged(alone)), "{layer}");
        }
    }

    #[test]
    fn scratch_group_keys_match_original_serialization_after_reuse() {
        let mut scratch = vec![255; 4096];
        for unique in [None, Some(0), Some(u64::MAX)] {
            for variant in 0..4 {
                let mut r = record(12);
                r.attrs.clear();
                if variant != 0 {
                    r.attrs.insert(
                        "text".into(),
                        AttrValue::String("żółć".repeat(variant * 32).into()),
                    );
                    r.attrs.insert("signed".into(), AttrValue::Int(i64::MIN));
                    r.attrs.insert("unsigned".into(), AttrValue::UInt(u64::MAX));
                    r.attrs.insert("flag".into(), AttrValue::Bool(true));
                    r.attrs.insert("zero".into(), AttrValue::Double(-0.));
                    r.attrs.insert(
                        "nan".into(),
                        AttrValue::Double(f64::from_bits(0x7ff8_0000_0000_0001)),
                    );
                }
                let expected =
                    bincode::serialize(&(r.geometry.geometry_type_id(), &r.attrs, unique)).unwrap();
                write_group_key(&mut scratch, &r, unique);
                assert_eq!(scratch, expected);
            }
        }
    }
    #[test]
    fn group_keys_number_and_order_keys_as_a_map_does() {
        let mut keys = GroupKeys::default();
        let mut expected = BTreeMap::new();
        for i in 0..3_000_u32 {
            // Each key comes up several times, some are the start of others,
            // and the empty one is a key too.
            let key = "7".repeat((i % 5) as usize) + &(i * i % 701).to_string();
            let key = &key.as_bytes()[..key.len() - (i % 3) as usize % key.len()];
            let next = expected.len();
            assert_eq!(
                keys.group(key),
                *expected.entry(key.to_vec()).or_insert(next)
            );
        }
        assert_eq!(keys.group(b""), expected.len());
        expected.insert(Vec::new(), expected.len());
        assert_eq!(keys.in_order(), expected.into_values().collect::<Vec<_>>());
    }
    #[test]
    fn group_keys_with_one_hash_stay_apart() {
        let mut keys = GroupKeys::default();
        assert_eq!(keys.group(b"b"), 0);
        // As if "a" had the hash of "b".
        let hash = {
            let mut hasher = rustc_hash::FxHasher::default();
            hasher.write(b"a");
            hasher.finish()
        };
        keys.last.insert(hash, 0);
        assert_eq!(keys.group(b"a"), 1);
        assert_eq!(keys.group(b"a"), 1);
        assert_eq!(keys.in_order(), [1, 0]);
    }
    #[test]
    fn tile_body_keeps_copied_and_written_layers_in_order() {
        let layer = |tile: MvtTileBuilder, name: &str| {
            encode_layer(tile, name, &[record(1)]).expect("layer")
        };
        let alone = |name: &str| layer(MvtTileBuilder::new(), name).encode();
        let mut tile = TileBody::default();
        let mut expected = Vec::new();
        for (name, copied) in [
            ("a", true),
            ("b", false),
            ("c", false),
            ("d", true),
            ("e", false),
        ] {
            if copied {
                tile.push(&alone(name));
            } else {
                tile.mvt = layer(std::mem::take(&mut tile.mvt), name);
            }
            expected.extend(alone(name));
            assert_eq!(tile.len(), expected.len());
        }
        assert_eq!(tile.finish(), expected);
    }
    #[test]
    fn merged_polygon_area_threshold_uses_snapped_integer_rings() {
        let square = |x: f64, side: f64| {
            Polygon::new(
                LineString::from(vec![
                    (x, 0.),
                    (x + side, 0.),
                    (x + side, side),
                    (x, side),
                    (x, 0.),
                ]),
                vec![],
            )
        };
        // Pinned Java PolygonAreaOrderOracle: the first shell has floating
        // area > 256, but JTS precision snapping gives exactly 16*16 = 256.
        let polygons = MultiPolygon(vec![square(0., 16.01), square(40., 17.)]);
        assert!(polygons.0[0].unsigned_area() > 256.);
        let snapped = from_polygons(polygons);
        assert_eq!(snapped.len(), 2);
        let kept = filter_tile_polygon_areas(snapped, 256., 0.);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].exterior[0].x, 40);

        // The upstream minHoleArea gate uses minArea for the actual hole
        // comparison. A hole exactly at the strict boundary must be removed.
        let shell = vec![
            TilePoint::new(0, 0),
            TilePoint::new(50, 0),
            TilePoint::new(50, 50),
            TilePoint::new(0, 50),
            TilePoint::new(0, 0),
        ];
        let hole = vec![
            TilePoint::new(10, 10),
            TilePoint::new(26, 10),
            TilePoint::new(26, 26),
            TilePoint::new(10, 26),
            TilePoint::new(10, 10),
        ];
        let group = TileRingGroup {
            exterior: shell,
            holes: vec![hole],
        };
        let kept = filter_tile_polygon_areas(vec![group.clone()], 256., 1.);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].holes.is_empty());
        assert_eq!(
            filter_tile_polygon_areas(vec![group], 256., 0.)[0]
                .holes
                .len(),
            1
        );
    }
    #[test]
    fn runs_preserve_keys_and_arbitrary_layer_names() {
        let mut names = super::super::LAYERS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        names.extend([
            String::new(),
            "custom-é".into(),
            "z".repeat(65),
            "水".repeat(42),
        ]);
        for name in names {
            let mut r = record(17);
            r.layer = name.clone().into();
            r.tile_id = 42;
            r.sort_key = -9;
            let encoded = EncodedRecord::encode(
                &r,
                Seq {
                    source: 4,
                    feature: 5,
                    record: 6,
                },
            )
            .unwrap();
            let known = LAYER_NAMES.iter().position(|n| *n == name);
            assert_eq!(
                known.is_some(),
                super::super::LAYERS.contains(&name.as_str())
            );
            let mut replayed = read_run(&run_bytes(&[&encoded])).unwrap();
            assert_eq!(replayed.len(), 1);
            let replayed = replayed.pop().unwrap();
            assert_eq!(replayed.key, encoded.key);
            assert_eq!(replayed.payload, encoded.payload);
            assert_eq!(
                matches!(replayed.key.layer, Layer::Known(_)),
                known.is_some()
            );
            let decoded = replayed.decode().unwrap();
            assert_eq!(decoded.layer, name);
            assert_eq!(
                (decoded.tile_id, decoded.sort_key, decoded.id),
                (42, -9, 17)
            );
        }
        let mut long = record(17);
        long.layer = "z".repeat(MAX_LAYER_BYTES + 1).into();
        assert!(EncodedRecord::encode(&long, seq(0)).is_err());
    }
    #[test]
    fn layer_ids_order_like_layer_names() {
        let mut names = super::super::LAYERS.to_vec();
        names.extend([
            "", "a", "poi", "poi2", "pois", "water_", "waterx", "zzz", "Water",
        ]);
        for a in &names {
            for b in &names {
                let key = |name: &str| {
                    let mut r = record(17);
                    r.layer = name.to_owned().into();
                    SortKey::of(&r, seq(0))
                };
                assert_eq!(key(a).cmp(&key(b)), a.cmp(b), "{a} vs {b}");
            }
        }
    }
    #[test]
    fn minimum_length_zero_and_positive_match_previous_filter() {
        let paths = vec![
            vec![],
            vec![TilePoint::new(0, 0)],
            vec![TilePoint::new(0, 0), TilePoint::new(3, 4)],
            vec![
                TilePoint::new(i32::MIN, i32::MIN),
                TilePoint::new(i32::MAX, i32::MAX),
            ],
        ];
        for threshold in [0., 0.1, 5., 5.1] {
            let mut expected = paths.clone();
            expected.retain(|p| super::super::line_merge::path_length(p) >= threshold);
            let mut actual = paths.clone();
            simplify_and_filter_lines(&mut actual, 0., threshold);
            assert_eq!(actual, expected);
        }
        assert_eq!(
            line_merge_policy("transportation", 8, &AttrMap::new())
                .unwrap()
                .0,
            0.
        );
        assert!(
            line_merge_policy("transportation", 7, &AttrMap::new())
                .unwrap()
                .0
                > 0.
        );
    }

    #[test]
    fn worker_decode_preserves_record_order_and_rejects_corrupt_records() {
        let decode = |records: Vec<EncodedRecord>| -> Result<Vec<Record>, String> {
            let tile = tile_of(0, vec![records]);
            let mut decoded = vec![];
            for (layer, records) in tile.layers()? {
                let records = records.iter().map(RecordRef::encoded);
                decoded.extend(decode_layer(tile.id, layer, records)?);
            }
            Ok(decoded)
        };
        let decoded = decode(vec![
            EncodedRecord::encode(&record(9), seq(0)).unwrap(),
            EncodedRecord::encode(&record(2), seq(0)).unwrap(),
        ])
        .unwrap();
        assert_eq!(decoded.iter().map(|r| r.id).collect::<Vec<_>>(), vec![9, 2]);
        let mut corrupt = EncodedRecord::encode(&record(9), seq(0)).unwrap();
        corrupt.payload = corrupt.payload.edited(|parts| parts[0].truncate(1));
        assert!(decode(vec![corrupt]).is_err());
        let mut wrong_tile = EncodedRecord::encode(&record(9), seq(0)).unwrap();
        wrong_tile.key.tile_id = 1;
        assert!(
            decode(vec![wrong_tile])
                .unwrap_err()
                .contains("different tile")
        );
    }

    /// The tile `id` of the records each of `runs` has of it.
    fn tile_of(id: u64, runs: Vec<Vec<EncodedRecord>>) -> TileRecords {
        let mut tile = TileRecords::new(id);
        for records in runs {
            let block = RunBlock::of_records(records);
            let groups = 0..block.groups.len();
            tile.push(Slice {
                block: Arc::new(block),
                groups,
            })
            .unwrap();
        }
        tile
    }
    /// A tile's records in the order its encoder has them.
    fn records_of(tile: &TileRecords) -> Vec<(SortKey, Payload)> {
        let mut found = vec![];
        for (layer, records) in tile.layers().unwrap() {
            for record in records {
                let key = SortKey {
                    tile_id: tile.id,
                    layer: layer.clone(),
                    sort_key: record.key.sort_key,
                    id: record.key.id,
                    seq: record.key.seq,
                };
                found.push((key, Payload::of_parts(record.parts())));
            }
        }
        found
    }
    #[test]
    fn a_tile_merges_what_each_run_has_of_it() {
        // Layers some runs lack, named ones among them, and keys equal but
        // for the sequence.
        let layers = ["poi", "zzz_custom", "building", "aaa_custom", "water"];
        let mut runs = (0..5).map(|_| vec![]).collect::<Vec<_>>();
        for i in 0..400u64 {
            let mut r = record(i % 7);
            r.layer = layers[(i as usize * 3) % layers.len()].into();
            r.sort_key = (i % 5) as i64 - 2;
            let run = (i * i % 11 % 4) as usize;
            runs[run].push(EncodedRecord::encode(&r, seq(i * 29 % 401)).unwrap());
        }
        let mut expected = vec![];
        for run in &mut runs {
            run.sort_by(|a, b| a.key.cmp(&b.key));
            expected.extend(run.iter().map(|r| (r.key.clone(), r.payload.clone())));
        }
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        let bytes: usize = expected.iter().map(|(_, payload)| payload.len()).sum();
        let tile = tile_of(0, runs);
        assert_eq!(tile.payload_bytes, bytes);
        assert_eq!(records_of(&tile), expected);
    }

    #[test]
    fn combine_keeps_integer_ring_order_and_holes() {
        let mut a = polygon_record("building", 14, 12, 0);
        let b = polygon_record("building", 14, 22, 100);
        let TileGeometry::Polygon(groups) = &mut a.geometry else {
            unreachable!()
        };
        groups[0].holes.push(vec![
            TilePoint::new(4, 4),
            TilePoint::new(4, 8),
            TilePoint::new(8, 8),
            TilePoint::new(8, 4),
            TilePoint::new(4, 4),
        ]);
        let TileGeometry::Polygon(mut expected) = a.geometry.clone() else {
            unreachable!()
        };
        let TileGeometry::Polygon(second) = b.geometry.clone() else {
            unreachable!()
        };
        expected.extend(second);
        let result = merge_geometries(vec![a, b]).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].geometry, TileGeometry::Polygon(expected));
    }

    #[test]
    fn metadata_is_independent_of_worker_split_and_merge_order() {
        // Reference: fold records one at a time in insertion order.
        type Fields = BTreeMap<String, BTreeMap<String, String>>;
        fn serial(records: &[Record]) -> (Fields, BTreeMap<String, (u8, u8)>) {
            let mut fields: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            let mut zooms: BTreeMap<String, (u8, u8)> = BTreeMap::new();
            for record in records {
                let z = zooms
                    .entry(record.layer.to_string())
                    .or_insert((record.zoom, record.zoom));
                z.0 = z.0.min(record.zoom);
                z.1 = z.1.max(record.zoom);
                let fields = fields.entry(record.layer.to_string()).or_default();
                for (key, value) in &record.attrs {
                    if !key.starts_with('_') {
                        let kind = match value {
                            AttrValue::String(_) => "String",
                            AttrValue::Bool(_) => "Boolean",
                            _ => "Number",
                        };
                        fields
                            .entry(key.to_string())
                            .and_modify(|old| {
                                if old != kind {
                                    *old = "String".into();
                                }
                            })
                            .or_insert_with(|| kind.into());
                    }
                }
                if record.rank {
                    fields
                        .entry("rank".into())
                        .or_insert_with(|| "Number".into());
                }
            }
            (fields, zooms)
        }
        let temp = tempfile::tempdir().unwrap();
        let mut combined = Store::new(temp.path()).unwrap();
        for a in 0..8 {
            for b in 0..8 {
                for c in 0..8 {
                    let records = [a, b, c]
                        .into_iter()
                        .enumerate()
                        .map(|(i, variant)| {
                            let mut r = record(i as u64);
                            r.zoom = [14, 3, 9][i];
                            r.rank = variant & 4 != 0;
                            r.attrs.clear();
                            match variant & 3 {
                                1 => {
                                    r.attrs.insert("rank".into(), AttrValue::Bool(true));
                                }
                                2 => {
                                    r.attrs.insert("rank".into(), AttrValue::Int(2));
                                }
                                3 => {
                                    r.attrs
                                        .insert("rank".into(), AttrValue::String("text".into()));
                                }
                                _ => {}
                            }
                            r.attrs.insert("_private".into(), AttrValue::Bool(true));
                            // Layers and names in the tables and outside.
                            r.attrs.insert("_numpoints".into(), AttrValue::Int(3));
                            if a == 1 {
                                r.layer = "custom".into();
                            }
                            if b & 1 == 1 {
                                r.attrs.insert("a custom name".into(), AttrValue::UInt(3));
                            }
                            r
                        })
                        .collect::<Vec<_>>();
                    let (fields, zooms) = serial(&records);
                    // Every assignment of the three records to two workers,
                    // merged in both orders.
                    for assignment in 0..8u32 {
                        for reversed in [false, true] {
                            let mut parts =
                                [MetadataSummary::default(), MetadataSummary::default()];
                            for (i, r) in records.iter().enumerate() {
                                let mut attrs = AttrParts::default();
                                super::super::record_codec::encode_split_attrs(
                                    &r.attrs, &mut attrs,
                                );
                                parts[(assignment >> i) as usize & 1].observe(
                                    r,
                                    seq(i as u64),
                                    &attrs,
                                );
                            }
                            let [mut x, mut y] = parts;
                            if reversed {
                                std::mem::swap(&mut x, &mut y);
                            }
                            x.merge(y);
                            combined.fields.clear();
                            combined.zooms.clear();
                            x.apply(&mut combined);
                            assert_eq!(
                                fields, combined.fields,
                                "variants {a},{b},{c} assignment {assignment} reversed {reversed}"
                            );
                            assert_eq!(zooms, combined.zooms);
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn opaque_key_matches_record_comparator() {
        let mut records = vec![];
        for tile in [u64::MAX, 0, 1] {
            for layer in ["water", "", "a", "é"] {
                for sort in [i64::MIN, 0, i64::MAX] {
                    for id in [u64::MAX, 0, 3] {
                        let mut r = record(id);
                        r.tile_id = tile;
                        r.layer = layer.into();
                        r.sort_key = sort;
                        records.push(r);
                    }
                }
            }
        }
        for a in &records {
            for b in &records {
                assert_eq!(
                    order(a, b),
                    SortKey::of(a, seq(0)).cmp(&SortKey::of(b, seq(0)))
                );
            }
        }
    }
    fn run_bytes(records: &[&EncodedRecord]) -> Vec<u8> {
        let mut writer = RunWriter::new(vec![]).unwrap();
        for record in records {
            writer.write(record).unwrap();
        }
        writer.into_inner()
    }
    fn read_run(bytes: &[u8]) -> Result<Vec<EncodedRecord>, String> {
        let mut reader = RunReader::new(bytes);
        let mut records = vec![];
        while let Some(record) = reader.next()? {
            records.push(record);
        }
        Ok(records)
    }
    #[test]
    fn runs_reject_truncation_and_bad_payloads() {
        let encoded = EncodedRecord::encode(&record(1), seq(0)).unwrap();
        let bytes = run_bytes(&[&encoded]);
        assert_eq!(read_run(&bytes).unwrap()[0].payload, encoded.payload);
        // A run cut after its magic, between blocks, reads as empty.
        for end in (0..bytes.len()).filter(|&end| end != 4) {
            assert!(read_run(&bytes[..end]).is_err(), "prefix {end}");
        }
        let mut writer = RunWriter::new(vec![]).unwrap();
        let mut bad = EncodedRecord::encode(&record(1), seq(0)).unwrap();
        bad.payload = bad
            .payload
            .edited(|parts| parts.iter_mut().for_each(Vec::clear));
        assert!(writer.write(&bad).is_err());
        writer.write(&encoded).unwrap();
        assert_eq!(
            read_run(&writer.into_inner()).unwrap()[0].payload,
            encoded.payload
        );
        // Parts with a byte too many or too few are refused when decoded,
        // and when read back from a run, where they misplace the parts of
        // the records after them.
        for (stream, extra) in (0..PAYLOAD_STREAMS).flat_map(|s| [(s, true), (s, false)]) {
            let mut damaged = EncodedRecord::encode(&record(1), seq(0)).unwrap();
            let mut changed = false;
            damaged.payload = damaged.payload.edited(|parts| {
                changed = if extra {
                    parts[stream].push(0);
                    true
                } else {
                    parts[stream].pop().is_some()
                };
            });
            if !changed {
                continue;
            }
            let read = read_run(&run_bytes(&[&damaged]));
            assert!(
                read.is_err() || read.unwrap()[0].payload != damaged.payload,
                "stream {stream}, extra {extra}"
            );
            assert!(damaged.decode().is_err(), "stream {stream}, extra {extra}");
        }
    }
    #[test]
    fn sorter_runs_hold_the_records_in_sort_key_order() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        // Table and named layers, equal keys apart from the sequence, and a
        // budget small enough to spill several runs.
        let layers = ["poi", "zzz_custom", "building", "aaa_custom", "water"];
        let mut expected = vec![];
        let mut sorter = store.sorter(0, &SortBudget::fixed(600));
        for i in 0..200u64 {
            let mut r = record(i % 3);
            r.tile_id = (i * 7) % 4;
            r.layer = layers[(i as usize * 3) % layers.len()].into();
            r.sort_key = (i % 5) as i64 - 2;
            let seq = Seq {
                source: (i * 13) % 17,
                feature: (i % 2) as u32,
                record: i as u32,
            };
            let encoded = EncodedRecord::encode(&r, seq).unwrap();
            expected.push((encoded.key.clone(), encoded.payload.clone()));
            sorter.add(encoded).unwrap();
        }
        let runs = sorter.finish().unwrap();
        assert!(runs.len() > 1, "{} runs", runs.len());
        let mut found = vec![];
        for run in &runs {
            let mut reader = RunReader::open(run).unwrap();
            let mut records = vec![];
            while let Some(record) = reader.next().unwrap() {
                records.push((record.key, record.payload));
            }
            assert!(
                records.is_sorted_by(|a, b| a.0 <= b.0),
                "a run out of order"
            );
            found.extend(records);
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(found, expected);
    }

    #[test]
    fn a_features_records_share_its_frame_across_spills() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        // Features of several records each, some with a named layer, whose
        // attributes and sort key change partway; IDs whose source follows
        // from them and others; and buffers that spill inside a feature.
        let mut rng = super::super::record_codec::tests::Lcg(0x51a7);
        for budget in [600, 5_000, 1 << 20] {
            let mut expected = vec![];
            let mut sorter = store.sorter(0, &SortBudget::fixed(budget));
            let mut attrs = AttrParts::default();
            for feature in 0..300u64 {
                let mut r = rng.record();
                r.layer = if feature % 5 == 0 { "custom" } else { "poi" }.into();
                r.id = feature * 10 + feature % 4;
                let source = match super::super::ingest::ordinal_of_feature_id(r.id) {
                    Some(ordinal) if feature % 3 > 0 => ordinal + feature % 3 - 1,
                    _ => feature,
                };
                for index in 0..feature as u32 % 9 {
                    if index % 4 == 0 {
                        r.attrs = rng.record().attrs;
                        attrs.clear();
                        super::super::record_codec::encode_split_attrs(&r.attrs, &mut attrs);
                    }
                    if index == 6 {
                        r.sort_key -= 1;
                    }
                    r.tile_id = u64::from(index) * 7 % 5;
                    r.geometry = rng.record().geometry;
                    let seq = Seq {
                        source,
                        feature: (feature % 2) as u32,
                        record: index,
                    };
                    sorter.add_record(&r, seq, &attrs).unwrap();
                    let encoded = EncodedRecord::encode(&r, seq).unwrap();
                    expected.push((encoded.key, encoded.payload));
                }
            }
            let runs = sorter.finish().unwrap();
            assert_eq!(runs.len() > 1, budget < 1 << 20, "{} runs", runs.len());
            let mut found = vec![];
            merge(&runs, |r| {
                found.push((r.key, r.payload));
                Ok(())
            })
            .unwrap();
            expected.sort_by(|a, b| a.0.cmp(&b.0));
            assert!(found == expected, "budget {budget}");
            for run in runs {
                fs::remove_file(run).unwrap();
            }
        }
    }

    #[test]
    fn merge_plan_merges_only_the_smallest_runs_it_needs() {
        let f = MERGE_FAN_IN;
        assert!(merge_plan(&vec![1; f], f).is_empty());
        // One run too many: the two smallest become one.
        let mut sizes = (0..=f as u64).map(|run| 1000 - run).collect::<Vec<_>>();
        assert_eq!(merge_plan(&sizes, f), vec![vec![f, f - 1]]);
        // Many small early runs and a few large ones: only small ones merge.
        sizes = [vec![8; 3 * f], vec![1 << 20; 40]].concat();
        let plan = merge_plan(&sizes, f);
        assert!(plan.iter().flatten().all(|&run| sizes[run] == 8));
        let left = sizes.len() - plan.iter().map(Vec::len).sum::<usize>() + plan.len();
        assert_eq!(left, f);
        assert!(plan.iter().all(|group| (2..=f).contains(&group.len())));
        // More than one pass can reach: every run, in groups of at most f.
        sizes = vec![1; f * f + 1];
        let plan = merge_plan(&sizes, f);
        assert_eq!(plan.len(), f + 1);
        assert_eq!(plan.iter().map(Vec::len).sum::<usize>(), sizes.len());
        assert!(plan.iter().all(|group| group.len() <= f));
        let mut runs = plan.concat();
        runs.sort_unstable();
        assert!(runs.iter().copied().eq(0..sizes.len()));
    }

    #[test]
    fn sort_budget_grows_after_many_runs_up_to_its_memory() {
        let entry = size_of::<SortEntry>() as u64;
        let budget = SortBudget::new(100, Some(4 * 10_000), 4);
        // Runs below `GROW_AFTER_RUNS` keep the floor.
        for run in 1..GROW_AFTER_RUNS as u64 {
            assert_eq!(budget.after_spill(100, 100, run * 100, run), 100);
        }
        // Then a run is as large as the sorter's earlier ones together.
        assert_eq!(budget.after_spill(100, 100, 300, 3), 300);
        assert_eq!(budget.after_spill(300, 300, 600, 6), 600);
        // Up to the worker's 10,000 bytes, less its entries, a quarter more
        // of them than records of 100 frame bytes need.
        let (frames, records) = (100u64 << 14, 1u64 << 14);
        let entries = (records + records / 4 + 1) * entry;
        let ceiling = (10_000 * frames / (frames + entries)) as usize;
        assert_eq!(budget.after_spill(600, 600, 100 << 14, 1 << 14), ceiling);
        // Never below the floor, however little memory there is.
        let starved = SortBudget::new(100, Some(10), 4);
        starved.runs.store(GROW_AFTER_RUNS, AtomicOrdering::Relaxed);
        assert_eq!(starved.after_spill(100, 100, 1 << 20, 1 << 14), 100);
        // Unknown memory keeps the floor too.
        let unknown = SortBudget::new(100, None, 4);
        unknown.runs.store(GROW_AFTER_RUNS, AtomicOrdering::Relaxed);
        assert_eq!(unknown.after_spill(100, 100, 1 << 20, 1 << 14), 100);
    }

    #[test]
    fn sort_budget_with_an_estimate_grows_only_as_far_as_the_target_needs() {
        let plenty = Some(1 << 40);
        // 100,000 frame bytes expected: runs below `PLAN_AFTER_RUNS` keep
        // the floor.
        let budget = SortBudget::new(100, plenty, 4).expecting(Some(100_000));
        for run in 1..PLAN_AFTER_RUNS as u64 {
            assert_eq!(budget.after_spill(100, 100, 10_000, run), 100);
        }
        // Then the bytes still expected, over the runs left to `target_runs`:
        // 98,400 bytes over some 270 runs. Not what the sorter spilled (10,000).
        let total = PLAN_AFTER_RUNS as u64 * 100;
        let slots = (target_runs() - PLAN_AFTER_RUNS) as u64;
        let needed = (100_000 - total).div_ceil(slots) as usize;
        assert_eq!(budget.after_spill(100, 100, 10_000, 100), needed);
        // A buffer never shrinks, and grows no further while it is enough.
        assert_eq!(budget.after_spill(5_000, 100, 10_000, 100), 5_000);

        // A compile spilling far less than expected (a small area of a large
        // extract) grows at most by doubling, as without an estimate.
        let over = SortBudget::new(100, plenty, 4).expecting(Some(1 << 30));
        over.runs.store(PLAN_AFTER_RUNS, AtomicOrdering::Relaxed);
        assert_eq!(over.after_spill(100, 100, 200, 2), 200);
        assert_eq!(over.after_spill(200, 200, 400, 4), 400);

        // One that spills more than expected has a quarter more to come:
        // 1,700 bytes spilled of an estimate of 1,000 leaves 425.
        let under = SortBudget::new(1, plenty, 4).expecting(Some(1_000));
        under.runs.store(PLAN_AFTER_RUNS, AtomicOrdering::Relaxed);
        under.spilled.store(1_600, AtomicOrdering::Relaxed);
        let slots = (target_runs() - PLAN_AFTER_RUNS - 1) as u64;
        assert_eq!(
            under.after_spill(1, 100, 1 << 20, 100),
            425u64.div_ceil(slots) as usize
        );
        // Past `target_runs` the buffers double, up to the memory share.
        let late = SortBudget::new(100, Some(4 * 10_000), 4).expecting(Some(1_000));
        late.runs.store(target_runs(), AtomicOrdering::Relaxed);
        assert_eq!(late.after_spill(100, 100, 300, 1), 300);
    }

    #[test]
    fn opaque_merge_orders_equal_keys_by_sequence_across_multiple_passes() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::new(temp.path()).unwrap();
        // Equal sort keys; sequences are interleaved across runs and workers.
        for run in 0..20u64 {
            let mut sorter = store.sorter(run as usize, &SortBudget::fixed(usize::MAX));
            for offset in 0..3u64 {
                let sequence = offset * 20 + run;
                let mut r = record(7);
                r.attrs
                    .insert("sequence".into(), AttrValue::Int(sequence as i64));
                sorter
                    .add(EncodedRecord::encode(&r, seq(sequence)).unwrap())
                    .unwrap();
            }
            store.add_runs(sorter.finish().unwrap());
        }
        let mut intermediate = vec![];
        for (index, runs) in store.runs.chunks(3).enumerate() {
            let path = temp.path().join(format!("merge-{index}"));
            let mut writer = RunWriter::create(&path).unwrap();
            merge(runs, |r| writer.write(&r)).unwrap();
            writer.finish().unwrap();
            intermediate.push(path);
        }
        let mut values = vec![];
        merge(&intermediate, |r| {
            let r = r.decode()?;
            values.push(r.attrs["sequence"].clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(values, (0..60).map(AttrValue::Int).collect::<Vec<_>>());
    }
    /// Runs whose records interleave across tiles and runs, each run many
    /// blocks long.
    fn interleaved_runs(temp: &Path) -> Store {
        let mut store = Store::new(temp).unwrap();
        for worker in 0..6u64 {
            let mut sorter = store.sorter(worker as usize, &SortBudget::fixed(400 * 300));
            for i in 0..1500u64 {
                let mut r = record(i);
                r.tile_id = (i * i * 7 + worker * 13) % 9000 / 30;
                r.attrs.insert(
                    "padding".into(),
                    AttrValue::String("x".repeat((i % 97) as usize * 3).into()),
                );
                sorter
                    .add(EncodedRecord::encode(&r, seq(worker * 10_000 + i)).unwrap())
                    .unwrap();
            }
            store.add_runs(sorter.finish().unwrap());
        }
        store
    }

    #[test]
    fn prefetched_merge_gives_the_records_of_one_merge() {
        let temp = tempfile::tempdir().unwrap();
        let store = interleaved_runs(temp.path());
        assert!(store.runs.len() > 6, "{} runs", store.runs.len());
        let mut expected = vec![];
        merge(&store.runs, |r| {
            expected.push((r.key, r.payload));
            Ok(())
        })
        .unwrap();
        assert_eq!(expected.len(), 6 * 1500);
        for decoders in [1, 2, 3, 16] {
            let mut found = vec![];
            let mut last = None;
            merge_prefetched(&store.runs, decoders, false, &Control::detached(), |tile| {
                assert!(last < Some(tile.id), "tiles in order, each once");
                last = Some(tile.id);
                found.extend(records_of(&tile));
                Ok(())
            })
            .unwrap();
            assert!(found == expected, "{decoders} decoders");
        }
        merge_prefetched(&[], 4, false, &Control::detached(), |_| {
            panic!("no records")
        })
        .unwrap();
    }

    #[test]
    fn prefetched_merge_stops_on_the_first_error() {
        let temp = tempfile::tempdir().unwrap();
        let store = interleaved_runs(temp.path());
        // The consumer failing while decoders still run.
        let mut emitted = 0;
        let result = merge_prefetched(&store.runs, 4, false, &Control::detached(), |_| {
            emitted += 1;
            if emitted == 100 {
                Err("writer failed".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("writer failed".into()));
        assert_eq!(emitted, 100);
        // A run damaged past its first block fails the merge where the merge
        // reaches the damage, after every tile before it: the tile at the
        // damage may lack records, and is not passed on.
        let damaged = temp.path().join("damaged");
        let mut bytes = fs::read(&store.runs[1]).unwrap();
        let cut = bytes.len() * 2 / 3;
        bytes.truncate(cut);
        fs::write(&damaged, &bytes).unwrap();
        let mut runs = store.runs.clone();
        runs[1] = damaged;
        let mut serial = vec![];
        let serial_error = merge(&runs, |r| {
            serial.push((r.key, r.payload));
            Ok(())
        })
        .unwrap_err();
        let mut prefetched = vec![];
        let prefetched_error = merge_prefetched(&runs, 3, false, &Control::detached(), |tile| {
            prefetched.extend(records_of(&tile));
            Ok(())
        })
        .unwrap_err();
        assert_eq!(prefetched_error, serial_error);
        assert!(!prefetched.is_empty());
        let damaged = serial.last().unwrap().0.tile_id;
        serial.retain(|(key, _)| key.tile_id < damaged);
        prefetched.retain(|(key, _)| key.tile_id < damaged);
        assert!(prefetched == serial);
        // A run that cannot be opened.
        let mut runs = store.runs.clone();
        runs[2] = temp.path().join("missing");
        assert!(
            merge_prefetched(&runs, 2, true, &Control::detached(), |_| Ok(()))
                .unwrap_err()
                .contains("missing")
        );
    }

    /// A test job: sleep `millis`, then succeed or fail with `error`
    /// (`"panic"` panics). The job's index is its result.
    type TestJob = (usize, u64, Option<&'static str>);
    fn run_job(_: &mut (), (index, millis, error): TestJob) -> Result<usize, String> {
        std::thread::sleep(std::time::Duration::from_millis(millis));
        match error {
            Some("panic") => panic!("injected"),
            Some(error) => Err(error.to_string()),
            None => Ok(index),
        }
    }
    /// Sends `jobs` (with their input bytes) through `encode_ordered`, then
    /// `producer_error`. Returns the written indices and the outcome.
    fn run_encoder(
        threads: usize,
        window: usize,
        byte_budget: usize,
        jobs: &[(u64, usize, Option<&'static str>)],
        producer_error: Option<&str>,
    ) -> (Vec<usize>, Result<(), String>) {
        let mut written = vec![];
        let result = encode_ordered(
            threads,
            Limits::narrow(window, byte_budget),
            &|_| 0,
            || (),
            run_job,
            |index| {
                written.push(index);
                Ok(())
            },
            |stream| {
                for (index, &(millis, bytes, error)) in jobs.iter().enumerate() {
                    stream.send((index, millis, error), bytes)?;
                }
                producer_error.map_or(Ok(()), |error| Err(error.to_string()))
            },
        );
        (written, result)
    }
    #[test]
    fn encoder_writes_in_order_when_workers_finish_out_of_order() {
        // The slow first job finishes last; later jobs are not held back by it.
        let jobs = [(150, 1, None), (1, 1, None), (30, 1, None), (1, 1, None)];
        for threads in [1, 3] {
            let (written, result) = run_encoder(threads, 8, usize::MAX, &jobs, None);
            result.unwrap();
            assert_eq!(written, vec![0, 1, 2, 3]);
        }
    }
    #[test]
    fn encoder_dispatches_past_a_straggler_up_to_the_window() {
        use std::sync::atomic::AtomicUsize;
        let started = AtomicUsize::new(0);
        let started_when_straggler_ends = AtomicUsize::new(0);
        encode_ordered(
            4,
            Limits::narrow(3, usize::MAX),
            &|_| 0,
            || (),
            |_, index: usize| {
                started.fetch_add(1, AtomicOrdering::SeqCst);
                if index == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    started_when_straggler_ends
                        .store(started.load(AtomicOrdering::SeqCst), AtomicOrdering::SeqCst);
                }
                Ok(())
            },
            |_| Ok(()),
            |stream| (0..8).try_for_each(|index| stream.send(index, 1)),
        )
        .unwrap();
        // Jobs 1 and 2 ran beside job 0; job 3 had to wait for job 0's write.
        assert_eq!(started_when_straggler_ends.load(AtomicOrdering::SeqCst), 3);
        assert_eq!(started.load(AtomicOrdering::SeqCst), 8);
    }
    #[test]
    fn encoder_widens_its_window_for_small_jobs_within_their_budgets() {
        use std::sync::atomic::AtomicUsize;
        // Narrow window of 2; wider to 6 while at most 10 bytes are queued.
        let limits = Limits {
            window: 2,
            bytes: 100,
            wide_window: 6,
            wide_bytes: 10,
            output: usize::MAX,
        };
        for (bytes, expected) in [(1, 6), (20, 2)] {
            let started = AtomicUsize::new(0);
            let started_when_straggler_ends = AtomicUsize::new(0);
            encode_ordered(
                8,
                limits,
                &|_| 0,
                || (),
                |_, index: usize| {
                    started.fetch_add(1, AtomicOrdering::SeqCst);
                    if index == 0 {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        started_when_straggler_ends
                            .store(started.load(AtomicOrdering::SeqCst), AtomicOrdering::SeqCst);
                    }
                    Ok(())
                },
                |_| Ok(()),
                |stream| (0..10).try_for_each(|index| stream.send(index, bytes)),
            )
            .unwrap();
            // 1-byte jobs fill the wide window behind job 0; 20-byte ones,
            // past the wide budget, only the narrow one.
            let seen = started_when_straggler_ends.load(AtomicOrdering::SeqCst);
            assert_eq!(seen, expected, "{bytes}-byte jobs");
            assert_eq!(started.load(AtomicOrdering::SeqCst), 10);
        }
    }
    #[test]
    fn encoder_holds_dispatch_while_waiting_results_exceed_the_output_budget() {
        use std::sync::atomic::AtomicUsize;
        let started = AtomicUsize::new(0);
        let finished = AtomicUsize::new(0);
        let started_when_straggler_ends = AtomicUsize::new(0);
        let wait_for = |count: &AtomicUsize, at_least: usize| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while count.load(AtomicOrdering::SeqCst) < at_least {
                assert!(std::time::Instant::now() < deadline, "jobs stalled");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        encode_ordered(
            4,
            Limits {
                window: 1,
                bytes: usize::MAX,
                wide_window: 100,
                wide_bytes: usize::MAX,
                output: 10,
            },
            &|weight: &usize| *weight,
            || (),
            |_, index: usize| {
                started.fetch_add(1, AtomicOrdering::SeqCst);
                if index == 0 {
                    // Held until jobs 1 to 4 are done, then long enough for
                    // job 5 to start if dispatch did not wait.
                    wait_for(&finished, 4);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    started_when_straggler_ends
                        .store(started.load(AtomicOrdering::SeqCst), AtomicOrdering::SeqCst);
                } else {
                    finished.fetch_add(1, AtomicOrdering::SeqCst);
                }
                Ok(3)
            },
            |_| Ok(()),
            |stream| {
                (0..8).try_for_each(|index| {
                    // Each job's result is taken in before the next is sent,
                    // so the waiting weight the dispatch sees is exact: 3
                    // bytes for each of jobs 1 to index - 1. A result left in
                    // the channel would count only once a later send took
                    // it, and a job finished early could tip the budget a
                    // job too soon.
                    if (2..=5).contains(&index) {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(30);
                        while stream.pending.len() < index - 1 {
                            let left =
                                deadline.saturating_duration_since(std::time::Instant::now());
                            let done = stream.done.recv_timeout(left).expect("jobs stalled");
                            stream.accept(done)?;
                        }
                    }
                    stream.send(index, 1)
                })
            },
        )
        .unwrap();
        // Jobs 1 to 4 finished behind job 0, 12 bytes waiting: past the
        // budget of 10, job 5 waited for job 0, though the wide window had
        // room. With jobs 1 to 3, 9 bytes, job 4 did not.
        assert_eq!(started_when_straggler_ends.load(AtomicOrdering::SeqCst), 5);
        assert_eq!(started.load(AtomicOrdering::SeqCst), 8);
    }
    #[test]
    fn encoder_runs_an_oversized_job_alone_but_overlaps_small_ones() {
        let run = |first_bytes: usize, expect_overlap: bool| {
            let events = Mutex::new(vec![]);
            let mut written = vec![];
            let (started_tx, started_rx) = crossbeam_channel::bounded(1);
            let (finished_tx, finished_rx) = crossbeam_channel::bounded(1);
            let timeout = std::time::Duration::from_secs(30);
            encode_ordered(
                2,
                Limits::narrow(8, 10),
                &|_| 0,
                || (),
                |_, index: usize| {
                    events.lock().unwrap().push(format!("start {index}"));
                    if expect_overlap {
                        if index == 0 {
                            started_tx.send(()).map_err(|e| e.to_string())?;
                            finished_rx
                                .recv_timeout(timeout)
                                .map_err(|e| format!("small job 1 did not finish: {e}"))?;
                        } else {
                            started_rx
                                .recv_timeout(timeout)
                                .map_err(|e| format!("small job 0 did not start: {e}"))?;
                        }
                    } else if index == 0 {
                        // Give a wrongly admitted follower time to overlap.
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                    events.lock().unwrap().push(format!("end {index}"));
                    if expect_overlap && index == 1 {
                        finished_tx.send(()).map_err(|e| e.to_string())?;
                    }
                    Ok(index)
                },
                |index| {
                    written.push(index);
                    Ok(())
                },
                |stream| {
                    stream.send(0, first_bytes)?;
                    stream.send(1, 1)
                },
            )
            .unwrap();
            assert_eq!(written, [0, 1]);
            events.into_inner().unwrap()
        };
        assert_eq!(run(11, false), ["start 0", "end 0", "start 1", "end 1"]);
        // Either worker may enter first, but job 1 ends while job 0 is active.
        let events = run(1, true);
        let at = |event: &str| events.iter().position(|e| e == event).unwrap();
        assert!(
            at("start 0") < at("end 1") && at("end 1") < at("end 0"),
            "{events:?}"
        );
    }
    #[test]
    fn encoder_returns_the_first_error_in_job_order_without_hanging() {
        // Job 2 fails before slow job 0 ends, but job 1 is earlier in order.
        let jobs = [
            (100, 1, None),
            (1, 1, Some("failure 1")),
            (1, 1, Some("failure 2")),
            (1, 1, None),
        ];
        let (written, result) = run_encoder(3, 8, usize::MAX, &jobs, None);
        assert_eq!(result.unwrap_err(), "failure 1");
        assert_eq!(written, vec![0]);
        // A failure with more jobs than the window still ends the run.
        let mut jobs = vec![(1, 1, None); 40];
        jobs[5].2 = Some("failure 5");
        let (written, result) = run_encoder(2, 2, usize::MAX, &jobs, Some("producer"));
        assert_eq!(result.unwrap_err(), "failure 5");
        assert_eq!(written, vec![0, 1, 2, 3, 4]);
    }
    #[test]
    fn encoder_panic_fails_the_job_instead_of_hanging() {
        let mut jobs = vec![(1, 1, None); 20];
        jobs[1].2 = Some("panic");
        for threads in [1, 2] {
            let (written, result) = run_encoder(threads, 2, usize::MAX, &jobs, None);
            assert!(result.unwrap_err().contains("panicked"));
            assert_eq!(written, vec![0]);
        }
    }
    #[test]
    fn encoder_writes_queued_jobs_before_a_producer_error() {
        let jobs = [(20, 1, None), (1, 1, None), (1, 1, None)];
        let (written, result) = run_encoder(3, 8, usize::MAX, &jobs, Some("producer"));
        assert_eq!(result.unwrap_err(), "producer");
        assert_eq!(written, vec![0, 1, 2]);
        // A job error precedes the producer's.
        let jobs = [(1, 1, None), (1, 1, Some("failure 1"))];
        let (written, result) = run_encoder(3, 8, usize::MAX, &jobs, Some("producer"));
        assert_eq!(result.unwrap_err(), "failure 1");
        assert_eq!(written, vec![0]);
    }
    #[test]
    fn scratch_directory_is_claimed_by_one_compile() {
        let temp = tempfile::tempdir().unwrap();
        // A sort directory a killed compile left is replaced.
        let stale = temp.path().join("omt-tile-sort");
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("run-w000-000000.bin"), b"stale").unwrap();
        let store = Store::new(temp.path()).unwrap();
        assert_eq!(fs::read_dir(&stale).unwrap().count(), 0);
        // A second compile is refused while the first holds it.
        let refused = Store::new(temp.path()).err().unwrap();
        assert!(refused.contains("in use by another compile"), "{refused}");
        assert!(stale.exists());
        drop(store);
        assert!(!stale.exists());
        drop(Store::new(temp.path()).unwrap());
    }
    #[test]
    fn serial_and_parallel_archives_are_identical() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(51., 49., 21., 19.);
        let mut outputs = vec![];
        for threads in [1, 3] {
            let workspace = temp.path().join(format!("work-{threads}"));
            std::fs::create_dir(&workspace).unwrap();
            let mut store = Store::new(&workspace).unwrap();
            let mut records = vec![];
            for tile in (0..21).rev() {
                for id in (0..4).rev() {
                    let mut r = record(id);
                    r.tile_id = tile;
                    r.grid_limit = 4;
                    r.attrs.insert(
                        "name".into(),
                        AttrValue::String(format!("name-{id}").into()),
                    );
                    records.push(r);
                }
            }
            add_run(&mut store, 0, 0, records);
            let output = temp.path().join(format!("out-{threads}.pmtiles"));
            let archive = File::create(&output).unwrap();
            assert_eq!(
                store
                    .finish(
                        &archive,
                        &ArchiveHeader::for_test(bounds, 0, 2),
                        threads,
                        &crate::control::Control::detached()
                    )
                    .unwrap()
                    .tiles(),
                21
            );
            outputs.push(std::fs::read(output).unwrap());
        }
        assert_eq!(outputs[0], outputs[1]);
    }
    #[test]
    fn university_point_source_is_filtered_through_zoom_thirteen() {
        use super::super::{
            render,
            types::{Feature, Source, SourceKind},
        };
        let geometry = geo_types::Geometry::Point(geo_types::Point::new(20.0, 50.0));
        let source = Source {
            id: 11,
            osm_id: 1,
            kind: SourceKind::Node,
            source_layer: "osm".into(),
            tags: BTreeMap::new().into(),
            geometry: geometry.clone(),
            relations: vec![],
        };
        let mut feature = Feature::new(&source, "poi", geometry.clone(), 10, 14);
        feature.min_size_source_geometry = Some(geometry);
        feature
            .attrs
            .insert("__university_min_size".into(), serde_json::json!(80));
        let mut zooms = std::collections::BTreeSet::new();
        render::emit_with_record_sink(
            feature,
            &CompileBounds::new(51.0, 49.0, 21.0, 19.0).into(),
            0,
            14,
            &mut |r| {
                zooms.insert(r.zoom);
                Ok(())
            },
        )
        .unwrap();
        // ZoomFunction.maxZoom(13, 80) includes z13 in the size override.
        assert_eq!(zooms, [14].into_iter().collect());
    }
    fn seq(source: u64) -> Seq {
        Seq {
            source,
            feature: 0,
            record: 0,
        }
    }
    #[test]
    fn repeated_tiles_but_for_their_id_are_encoded_once_with_the_same_bytes() {
        let encoded = |tile_id: u64, source: u64, x: i32| {
            let mut r = polygon_record("water", 14, 0, x);
            r.tile_id = tile_id;
            let mut other = polygon_record("landcover", 14, 3, x + 1);
            other.tile_id = tile_id;
            vec![
                EncodedRecord::encode(&other, seq(source)).unwrap(),
                EncodedRecord::encode(&r, seq(source + 1)).unwrap(),
            ]
        };
        let memo_key = |id: u64, records: Vec<EncodedRecord>| {
            let tile = tile_of(id, vec![records]);
            TileMemo::key(&tile, &tile.layers().unwrap())
        };
        let key = |id: u64, source: u64, x: i32| memo_key(id, encoded(id, source, x)).unwrap();
        // Tile ids and insertion sequences don't count; contents do.
        assert_eq!(key(5, 1, 0), key(900, 40, 0));
        assert_ne!(key(5, 1, 0), key(5, 1, 2));
        // Large tiles aren't kept.
        let mut big = polygon_record("water", 14, 0, 0);
        if let TileGeometry::Polygon(groups) = &mut big.geometry {
            groups[0].exterior = (0..600).map(|i| TilePoint::new(i, i * i % 4096)).collect();
        }
        assert!(memo_key(0, vec![EncodedRecord::encode(&big, seq(0)).unwrap()]).is_none());
        let encode = |scratch: &mut EncoderScratch, tile_id: u64| {
            let job = TileJob {
                tile: tile_of(tile_id, vec![encoded(tile_id, tile_id, 0)]),
                old: None,
            };
            let (tile, _) = encode_job(
                job,
                false,
                None,
                None,
                &mut EncodeTimings::new(),
                scratch,
                6,
                TileFormat::Mvt,
                LayerRules::OpenMapTiles,
                14,
                &Control::detached(),
            )
            .unwrap();
            let tile = tile.unwrap();
            (tile.bytes, tile.layers)
        };
        let fresh = encode(&mut EncoderScratch::default(), 77);
        let mut scratch = EncoderScratch::default();
        assert_eq!(encode(&mut scratch, 5), fresh);
        assert_eq!(scratch.memo.tiles.len(), 1);
        // The second tile comes from the memo, byte for byte.
        assert_eq!(encode(&mut scratch, 6), fresh);
        assert_eq!(scratch.memo.tiles.len(), 1);
    }
    /// Sorts records into one run owned by `store`; the position in `records`
    /// plus `first` is the insertion sequence.
    fn add_run(store: &mut Store, worker: usize, first: u64, records: Vec<Record>) {
        let mut sorter = store.sorter(worker, &SortBudget::fixed(usize::MAX));
        for (offset, r) in records.iter().enumerate() {
            sorter
                .add(EncodedRecord::encode(r, seq(first + offset as u64)).unwrap())
                .unwrap();
        }
        store.add_runs(sorter.finish().unwrap());
    }
    fn record(id: u64) -> Record {
        Record {
            tile_id: 0,
            zoom: 0,
            id,
            layer: "poi".into(),
            geometry: TileGeometry::Point(vec![TilePoint::new(20, 20)]),
            attrs: AttrMap::new(),
            sort_key: 0,
            grid_size: 64.,
            grid_cell: Some((0, 0)),
            grid_limit: 1,
            rank: true,
        }
    }
    fn polygon_record(layer: &str, zoom: u8, id: u64, x: i32) -> Record {
        let mut r = record(id);
        r.layer = layer.to_owned().into();
        r.zoom = zoom;
        r.grid_size = 0.;
        r.grid_cell = None;
        r.rank = false;
        r.geometry = TileGeometry::Polygon(vec![TileRingGroup {
            exterior: vec![
                TilePoint::new(x, 0),
                TilePoint::new(x + 64, 0),
                TilePoint::new(x + 64, 64),
                TilePoint::new(x, 64),
                TilePoint::new(x, 0),
            ],
            holes: vec![],
        }]);
        r
    }
    #[test]
    fn density_uses_source_cell_even_when_quantized_coordinates_coincide() {
        let mut a = record(19120068671);
        a.layer = "place".into();
        a.grid_limit = 1;
        a.geometry = TileGeometry::Point(vec![TilePoint::new(5995, 4096)]);
        a.grid_cell = Some((566, 347));
        let mut b = a.clone();
        b.id = 22812815521;
        b.grid_cell = Some((566, 348));
        let out = point_density(vec![a, b]);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| r.attrs["rank"] == AttrValue::Int(11)));
    }
    #[test]
    fn previous_record_schema_is_rejected_before_payload_decode() {
        let mut bytes = run_bytes(&[&EncodedRecord::encode(&record(1), seq(0)).unwrap()]);
        bytes[3] = b'1';
        assert!(read_run(&bytes).is_err());
    }
    #[test]
    fn default_group_ranks_continue_when_density_grid_is_disabled() {
        for (layer, offset) in [("place", 10), ("mountain_peak", 0)] {
            let input = (1..=3)
                .map(|id| {
                    let mut r = record(id);
                    r.layer = layer.into();
                    r.grid_size = 0.;
                    r.grid_cell = None;
                    r.grid_limit = 0;
                    r
                })
                .collect();
            let out = point_density(input);
            assert_eq!(
                out.iter()
                    .map(|r| r.attrs["rank"].clone())
                    .collect::<Vec<_>>(),
                vec![
                    AttrValue::Int(1 + offset),
                    AttrValue::Int(2 + offset),
                    AttrValue::Int(3 + offset)
                ]
            );
        }
    }
    #[test]
    fn landcover_merges_only_source_policy_groups() {
        let feature = |zoom, count, id| {
            let mut r = polygon_record("landcover", zoom, id, 0);
            r.attrs
                .insert("subclass".into(), AttrValue::String("forest".into()));
            r.attrs.insert("_numpoints".into(), AttrValue::Int(count));
            r
        };
        for zoom in [10, 13, 14] {
            let out = merge_geometries(vec![
                feature(zoom, 100, 12),
                feature(zoom, 100, 22),
                feature(zoom, 301, 32),
            ])
            .unwrap();
            assert_eq!(out.len(), if zoom == 14 { 3 } else { 2 });
            assert!(out.iter().all(|r| !r.attrs.contains_key("_numpoints")));
        }
        let out = merge_geometries(vec![feature(8, 100, 12), feature(8, 301, 22)]).unwrap();
        assert_eq!(out.len(), 2);
    }
    #[test]
    fn nonresidential_landuse_is_not_merged_and_buildings_are_grouped() {
        let mut a = polygon_record("landuse", 14, 12, 0);
        a.attrs
            .insert("class".into(), AttrValue::String("industrial".into()));
        let mut b = a.clone();
        b.id = 22;
        assert_eq!(merge_geometries(vec![a, b]).unwrap().len(), 2);
        let out = merge_geometries(vec![
            polygon_record("building", 14, 12, 0),
            polygon_record("building", 14, 22, 100),
        ])
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, 10);
        assert!(matches!(&out[0].geometry,TileGeometry::Polygon(p) if p.len()==2));
    }
    #[test]
    fn nearby_building_grouping_obeys_distance_not_double_buffer() {
        let close = merge_geometries(vec![
            polygon_record("building", 13, 12, 0),
            polygon_record("building", 13, 22, 70),
        ])
        .unwrap();
        assert!(matches!(&close[0].geometry,TileGeometry::Polygon(p) if p.len()==1));
        let far = merge_geometries(vec![
            polygon_record("building", 13, 12, 0),
            polygon_record("building", 13, 22, 76),
        ])
        .unwrap();
        assert!(matches!(&far[0].geometry,TileGeometry::Polygon(p) if p.len()==2));
    }
    #[test]
    fn typed_roundtrip_and_truncation() {
        let mut r = record(1);
        r.attrs
            .insert("class".into(), AttrValue::String("cafe".into()));
        let bytes = run_bytes(&[&EncodedRecord::encode(&r, seq(0)).unwrap()]);
        let got = read_run(&bytes).unwrap().pop().unwrap().decode().unwrap();
        assert_eq!(got.attrs, r.attrs);
        assert!(read_run(&bytes[..bytes.len() - 1]).is_err());
    }
    #[test]
    fn density_applies_order_and_adds_rank() {
        let result = point_density(vec![record(1), record(2)]);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].attrs["rank"], AttrValue::Int(1));
    }
    #[test]
    fn housenumber_merge_id_uses_java_partition_iteration_order() {
        let house = |id, partition: &str| {
            let mut r = record(id);
            r.layer = "housenumber".into();
            r.zoom = 14;
            r.rank = false;
            r.grid_cell = None;
            r.grid_limit = 0;
            r.attrs
                .insert("housenumber".into(), AttrValue::String("7".into()));
            r.attrs.insert(
                "__housenumber_partition".into(),
                AttrValue::String(partition.into()),
            );
            r.attrs
                .insert("__housenumber_has_name".into(), AttrValue::Bool(false));
            r
        };
        // Java String hashes for Aa and BB collide. HashMap.computeIfAbsent
        // inserts BB at the bin head, so FeatureMerge uses its ID first.
        let records = point_density(vec![house(11, "Aa"), house(21, "BB")]);
        assert_eq!(records.iter().map(|r| r.id).collect::<Vec<_>>(), [21, 11]);
        let merged = merge_geometries(records).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, 20);
        assert_eq!(
            merged[0].attrs["housenumber"],
            AttrValue::String("7".into())
        );
    }
    #[test]
    fn external_runs_merge_in_tile_order() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::new(temp.path()).unwrap();
        let mut b = record(2);
        b.tile_id = 2;
        add_run(&mut store, 0, 0, vec![b]);
        add_run(&mut store, 1, 1, vec![record(1)]);
        let mut ids = vec![];
        merge(&store.runs, |r| {
            ids.push(r.key.tile_id);
            Ok(())
        })
        .unwrap();
        assert_eq!(ids, vec![0, 2]);
    }
    #[test]
    fn subgrid_branch_does_not_split_an_existing_long_label_path() {
        let p = TilePoint::new;
        let input = vec![
            vec![p(0, 0), p(20, 0)],
            vec![p(20, 0), p(40, 0)],
            vec![p(19, 0), p(19, 10)],
        ];
        let mut paths = join_paths(input);
        snap_line_paths(&mut paths, 1);
        simplify_and_filter_lines(&mut paths, 1.6, 15.);
        assert_eq!(paths, vec![vec![p(0, 0), p(10, 0), p(20, 0)]]);
    }

    #[test]
    fn waterway_rejoins_surviving_edges_after_precision_snap() {
        // At z9, both source edges exceed the minimum merged length. Their
        // pre-snap endpoints differ by one subgrid unit, but the pinned JTS
        // precision model places both at the same final coordinate. The
        // earlier native endpoint join cannot see that shared point.
        let p = TilePoint::new;
        let mut first = record(1);
        first.layer = "waterway".into();
        first.zoom = 9;
        first.rank = false;
        first.geometry = TileGeometry::Line {
            paths: vec![vec![p(0, 0), p(999, 10)]],
            scale_exp: 1,
        };
        let mut second = first.clone();
        second.id = 2;
        second.geometry = TileGeometry::Line {
            paths: vec![vec![p(1000, 10), p(2000, 0)]],
            scale_exp: 1,
        };
        let merged = merge_geometries(vec![first, second]).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].geometry,
            TileGeometry::Line {
                paths: vec![vec![p(0, 0), p(500, 5), p(1000, 0)]],
                scale_exp: 0,
            }
        );
    }

    #[test]
    fn waterway_short_snapped_prefix_survives_when_joined_length_passes() {
        // Pinned LoopLineMerger snaps before its final min-length removal.
        // Java oracle ShortWaterwayPrefixOracle produces (0,0),
        // (3.125,0.625), (34.375,0) pixels for these two edges at z9.
        let p = TilePoint::new;
        let mut first = record(1);
        first.layer = "waterway".into();
        first.zoom = 9;
        first.rank = false;
        first.geometry = TileGeometry::Line {
            paths: vec![vec![p(0, 0), p(99, 20)]],
            scale_exp: 1,
        };
        let mut second = first.clone();
        second.id = 2;
        second.geometry = TileGeometry::Line {
            paths: vec![vec![p(100, 20), p(1100, 0)]],
            scale_exp: 1,
        };
        let merged = merge_geometries(vec![first, second]).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].geometry,
            TileGeometry::Line {
                paths: vec![vec![p(0, 0), p(50, 10), p(550, 0)]],
                scale_exp: 0,
            }
        );
    }

    #[test]
    fn merged_line_length_filter_uses_unsimplified_length() {
        let p = TilePoint::new;
        let mut paths = vec![vec![p(0, 0), p(10, 1), p(20, 0)]];
        simplify_and_filter_lines(&mut paths, 1.6, 20.05);
        assert_eq!(paths, vec![vec![p(0, 0), p(20, 0)]]);
        let mut short = vec![vec![p(0, 0), p(10, 1), p(20, 0)]];
        simplify_and_filter_lines(&mut short, 1.6, 20.2);
        assert!(short.is_empty());
    }

    #[test]
    fn merged_line_simplification_matches_kamieniec_java_oracle() {
        // Malopolskie way176240791, z14/9065/5555. The shared return point
        // anchors a loop; the pinned merger removes only the near-collinear
        // (4061,49) vertex after the renderer has quantized the line.
        let source = [
            (4160, -1),
            (4120, 20),
            (4075, 41),
            (4061, 49),
            (4049, 57),
            (4045, 65),
            (4045, 74),
            (4056, 88),
            (4074, 89),
            (4088, 78),
            (4101, 58),
            (4120, 20),
        ];
        let mut paths = vec![source.iter().map(|&(x, y)| TilePoint::new(x, y)).collect()];
        simplify_merged_lines(&mut paths, 1.);
        let expected: Vec<_> = source
            .iter()
            .filter(|&&p| p != (4061, 49))
            .map(|&(x, y)| TilePoint::new(x, y))
            .collect();
        assert_eq!(paths, vec![expected]);
    }

    #[test]
    fn merged_line_simplification_preserves_interior_junctions() {
        let p = TilePoint::new;
        let mut paths = vec![vec![p(0, 0), p(10, 1), p(20, 0)], vec![p(10, 1), p(10, 20)]];
        let expected = paths.clone();
        simplify_merged_lines(&mut paths, 1.6);
        assert_eq!(paths, expected);
        let mut no_branch = vec![expected[0].clone()];
        simplify_merged_lines(&mut no_branch, 1.6);
        assert_eq!(no_branch, vec![vec![p(0, 0), p(20, 0)]]);
    }

    #[test]
    fn merger_snaps_before_simplification_with_java_half_ties() {
        let p = TilePoint::new;
        let mut paths = vec![
            vec![p(-1, -1), p(0, 0), p(1, 1), p(8, 0)],
            vec![p(0, 0), p(-1, -1)],
        ];
        snap_line_paths(&mut paths, 1);
        assert_eq!(paths, vec![vec![p(0, 0), p(1, 1), p(4, 0)]]);
        simplify_merged_lines(&mut paths, 1.6);
        assert_eq!(paths, vec![vec![p(0, 0), p(4, 0)]]);
        assert_eq!(
            line_merge_policy("boundary", 8, &AttrMap::new()),
            Some((1. / 16., 4.))
        );
    }

    #[test]
    fn transportation_name_length_threshold_matches_pinned_profile() {
        let mut attrs = AttrMap::new();
        attrs.insert("name".into(), AttrValue::String("A😀".into()));
        assert_eq!(
            line_merge_policy("transportation_name", 12, &attrs),
            Some((18., 8.))
        );
        assert_eq!(
            line_merge_policy("transportation_name", 14, &attrs),
            Some((0., 8.))
        );
        attrs.clear();
        attrs.insert("ref".into(), AttrValue::String("DW7".into()));
        assert_eq!(
            line_merge_policy("transportation_name", 13, &attrs),
            Some((18., 8.))
        );
        attrs.clear();
        assert_eq!(
            line_merge_policy("transportation_name", 12, &attrs),
            Some((f64::MAX, 8.))
        );
    }

    #[test]
    fn joins_degree_two_but_preserves_branch() {
        let p = |x, y| TilePoint::new(x, y);
        let result = join_paths(vec![vec![p(0, 0), p(1, 0)], vec![p(1, 0), p(2, 0)]]);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].len(), 3);
        let branch = join_paths(vec![
            vec![p(0, 0), p(1, 0)],
            vec![p(1, 0), p(2, 0)],
            vec![p(1, 0), p(1, 1)],
        ]);
        assert_eq!(branch.len(), 3);
    }

    #[test]
    #[ignore = "diagnostic: writes native buffer and snap stages for captured building inputs"]
    fn captured_building_float_merge_stages() {
        use crate::coordinate_groups::{WorldPoint, WorldRingGroup};
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-building-10954906650-merge.json"
        ))
        .unwrap();
        let records: Vec<Record> = serde_json::from_value(fixture["records"].clone()).unwrap();
        let geometries = records
            .iter()
            .map(|r| match &r.geometry {
                TileGeometry::Polygon(groups) => to_polygons(groups),
                _ => panic!("building fixture must contain polygons"),
            })
            .collect::<Vec<_>>();
        let buffer = |g: &MultiPolygon<f64>, amount: f64| {
            g.buffer_with_style(
                BufferStyle::new(amount).line_join(LineJoin::Miter(2. * (1_f64 / 5.).asin())),
            )
        };
        let expanded = geometries.iter().map(|g| buffer(g, 8.)).collect::<Vec<_>>();
        let unioned = unary_union(&expanded);
        let contracted = buffer(&unioned, -8.);
        let merged = merge_nearby(&geometries, 8.);
        assert_eq!(merged.len(), 1);
        let (_, merged, _) = &merged[0];
        let buffered_zero = buffer(merged, 0.);
        let unioned_zero = unary_union(&merged.0);
        let convert = |ring: &LineString<f64>| {
            ring.0
                .iter()
                .map(|p| WorldPoint::new(p.x, p.y))
                .collect::<Vec<_>>()
        };
        let tile_groups = |polygons: &MultiPolygon<f64>| {
            polygons
                .0
                .iter()
                .map(|p| WorldRingGroup {
                    exterior: convert(p.exterior()),
                    holes: p.interiors().iter().map(&convert).collect(),
                })
                .collect()
        };
        let hot = super::super::render::snap_float_polygon_groups(tile_groups(merged));
        let hot_buffered_zero =
            super::super::render::snap_float_polygon_groups(tile_groups(&buffered_zero));
        let hot_unioned_zero =
            super::super::render::snap_float_polygon_groups(tile_groups(&unioned_zero));
        let output = serde_json::json!({
            "expanded": expanded,
            "unioned": unioned,
            "contracted": contracted,
            "merged": merged,
            "naive": from_polygons(merged.clone()),
            "hot_pixel": hot,
            "buffered_zero": buffered_zero,
            "unioned_zero": unioned_zero,
            "hot_buffered_zero": hot_buffered_zero,
            "hot_unioned_zero": hot_unioned_zero,
        });
        let path = std::env::var("OSM_TILE_COMPILER_BUILDING_STAGES").unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(&output).unwrap()).unwrap();
    }
}

/// With the `benchmark-profiling` feature and `OTC_MERGE_DUMP=<path>`, every
/// dissolve group is appended to that file as one JSON line, for the offline
/// merge benchmark (`merge_replay` below).
#[cfg(feature = "benchmark-profiling")]
pub(super) mod merge_dump {
    use crate::tile_geometry::TileRingGroup;
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();

    pub(in crate::omt) fn record(
        layer: &str,
        zoom: u8,
        tile_id: u64,
        distance: f64,
        members: &[Vec<TileRingGroup>],
    ) {
        let Some(file) = FILE.get_or_init(|| {
            std::env::var_os("OTC_MERGE_DUMP").map(|p| {
                Mutex::new(std::io::BufWriter::new(
                    std::fs::File::create(p).expect("merge dump file"),
                ))
            })
        }) else {
            return;
        };
        let geoms: Vec<Vec<Vec<Vec<[i32; 2]>>>> = members
            .iter()
            .map(|groups| {
                groups
                    .iter()
                    .map(|g| {
                        std::iter::once(&g.exterior)
                            .chain(g.holes.iter())
                            .map(|r| r.iter().map(|p| [p.x, p.y]).collect())
                            .collect()
                    })
                    .collect()
            })
            .collect();
        let line = serde_json::json!({
            "layer": layer, "zoom": zoom, "tile": tile_id, "distance": distance, "geoms": geoms
        });
        let mut f = file.lock().unwrap();
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
    }
}

/// With the `benchmark-profiling` feature and `OTC_SNAP_DUMP=<path>`, every
/// tile slice the renderer hands to `snap_and_fix` is appended to that file
/// as one JSON line of coordinate bits, for the offline replay
/// (`snap_replay` in `jts_buffer`).
#[cfg(feature = "benchmark-profiling")]
pub(super) mod snap_dump {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();

    pub(in crate::omt) fn record(site: &str, input: &geo_types::MultiPolygon<f64>) {
        let Some(file) = FILE.get_or_init(|| {
            std::env::var_os("OTC_SNAP_DUMP").map(|p| {
                Mutex::new(std::io::BufWriter::new(
                    std::fs::File::create(p).expect("snap dump file"),
                ))
            })
        }) else {
            return;
        };
        let polygons: Vec<Vec<Vec<[u64; 2]>>> = input
            .0
            .iter()
            .map(|polygon| {
                std::iter::once(polygon.exterior())
                    .chain(polygon.interiors())
                    .map(|r| r.0.iter().map(|c| [c.x.to_bits(), c.y.to_bits()]).collect())
                    .collect()
            })
            .collect();
        let line = serde_json::json!({ "site": site, "polygons": polygons });
        let mut f = file.lock().unwrap();
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
    }
}

/// Offline replay of dissolve groups dumped with `OTC_MERGE_DUMP`:
/// `OTC_BENCH_GROUPS=<file> [OTC_BENCH_LAYER=building] cargo test --release
/// --lib merge_replay -- --ignored --nocapture`.
#[cfg(test)]
mod merge_replay {
    use super::*;
    use std::time::Instant;

    // The binary's allocator, so that replay timings match a compile's.
    #[cfg(feature = "mimalloc")]
    #[global_allocator]
    static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

    #[derive(Deserialize)]
    struct Group {
        layer: String,
        distance: f64,
        geoms: Vec<Vec<Vec<Vec<[i32; 2]>>>>,
    }

    fn to_geo(member: &[Vec<Vec<[i32; 2]>>]) -> MultiPolygon<f64> {
        let line = |r: &Vec<[i32; 2]>| {
            LineString(
                r.iter()
                    .map(|p| Coord {
                        x: f64::from(p[0]),
                        y: f64::from(p[1]),
                    })
                    .collect(),
            )
        };
        MultiPolygon(
            member
                .iter()
                .map(|rings| Polygon::new(line(&rings[0]), rings[1..].iter().map(line).collect()))
                .collect(),
        )
    }

    fn groups() -> Option<Vec<(f64, Vec<MultiPolygon<f64>>)>> {
        let path = std::env::var("OTC_BENCH_GROUPS").ok()?;
        let only = std::env::var("OTC_BENCH_LAYER").ok();
        let text = fs::read_to_string(path).unwrap();
        Some(
            text.lines()
                .map(|line| serde_json::from_str::<Group>(line).unwrap())
                .filter(|g| only.as_ref().is_none_or(|l| *l == g.layer))
                .map(|g| {
                    (
                        g.distance * 16.,
                        g.geoms.iter().map(|m| to_geo(m)).collect(),
                    )
                })
                .collect(),
        )
    }

    #[test]
    #[ignore]
    fn merge_replay_single_ring_matches_build() {
        let Some(groups) = groups() else { return };
        let (mut members, mut applied, mut mismatched) = (0usize, 0usize, 0usize);
        for (distance, geoms) in &groups {
            if *distance <= 0. {
                continue;
            }
            for g in geoms {
                members += 1;
                for d in [*distance, -*distance] {
                    let (used, same) = super::super::jts_buffer::single_ring_check(g, d);
                    applied += usize::from(used);
                    if !same {
                        mismatched += 1;
                        if mismatched <= 3 {
                            println!("mismatch at distance {d}: {g:?}");
                        }
                    }
                }
            }
        }
        println!("members {members}, fast path {applied}, mismatched {mismatched}");
        assert_eq!(mismatched, 0);
    }

    /// Every pair of members whose boxes come within the distance gets the
    /// same answer from `Members::within` as from geo's distance.
    #[test]
    #[ignore]
    fn merge_replay_proximity_matches_geo() {
        let Some(groups) = groups() else { return };
        let (mut pairs, mut differ) = (0usize, 0usize);
        let (mut geo_secs, mut ours_secs) = (0., 0.);
        for (distance, geoms) in &groups {
            let members = Members::from_polygons(geoms);
            let bounds: Vec<_> = geoms.iter().map(|g| g.bounding_rect()).collect();
            for i in 0..geoms.len() {
                for j in i + 1..geoms.len() {
                    let (Some(a), Some(b)) = (bounds[i], bounds[j]) else {
                        continue;
                    };
                    if b.min().x > a.max().x + distance
                        || a.min().x > b.max().x + distance
                        || b.min().y > a.max().y + distance
                        || b.max().y < a.min().y - distance
                    {
                        continue;
                    }
                    pairs += 1;
                    let started = Instant::now();
                    let reference = Euclidean.distance(&geoms[i], &geoms[j]) <= *distance;
                    geo_secs += started.elapsed().as_secs_f64();
                    let started = Instant::now();
                    let ours = members.within(i, j, *distance);
                    ours_secs += started.elapsed().as_secs_f64();
                    if ours != reference {
                        differ += 1;
                        if differ <= 5 {
                            println!("differs (geo {reference}): {:?} {:?}", geoms[i], geoms[j]);
                        }
                    }
                }
            }
        }
        println!("pairs {pairs}, differing {differ}, geo {geo_secs:.2}s, ours {ours_secs:.2}s");
        assert_eq!(differ, 0);
    }

    /// Times the full dissolve (proximity, buffer, union, unbuffer, snap)
    /// over the dumped groups on one thread.
    #[test]
    #[ignore]
    fn merge_replay_timing() {
        use std::hash::{Hash, Hasher};
        let Some(groups) = groups() else { return };
        // A digest of every merged cluster's coordinates, in order, so that two
        // builds can be compared bit for bit.
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        let hash = |digest: &mut std::collections::hash_map::DefaultHasher,
                    g: &MultiPolygon<f64>| {
            for p in &g.0 {
                for ring in std::iter::once(p.exterior()).chain(p.interiors()) {
                    ring.0.len().hash(digest);
                    for c in &ring.0 {
                        (c.x.to_bits(), c.y.to_bits()).hash(digest);
                    }
                }
            }
        };
        let only_small = std::env::var_os("OTC_BENCH_SMALL").is_some();
        let mut total = 0.;
        for (distance, geoms) in groups.iter().cloned() {
            let geoms = if only_small {
                // Clusters of at most five members, each run on its own.
                let mut out = Vec::new();
                for members in nearby_members(&geoms, distance) {
                    if (2..=5).contains(&members.len()) {
                        out.push(members.iter().map(|&i| geoms[i].clone()).collect());
                    }
                }
                out
            } else {
                vec![geoms]
            };
            for geoms in geoms {
                let started = Instant::now();
                let clusters = merge_nearby(&geoms, distance);
                let mut snapped = Vec::new();
                for (members, merged, jts) in &clusters {
                    if members.len() > 1 && *jts {
                        snapped.push(super::super::jts_buffer::snap_and_fix(merged));
                    }
                }
                total += started.elapsed().as_secs_f64();
                for (members, merged, jts) in &clusters {
                    members.hash(&mut digest);
                    jts.hash(&mut digest);
                    hash(&mut digest, merged);
                }
                for s in snapped.iter().flatten() {
                    hash(&mut digest, s);
                }
            }
        }
        println!(
            "dissolve total {total:.2}s, digest {:016x}",
            digest.finish()
        );
    }

    /// Stage times of the positive-distance dissolve, by cluster size and by
    /// whether the area filter then drops the whole cluster, and how often
    /// cheap bounds on the output's area would have predicted the drop.
    #[test]
    #[ignore]
    fn merge_replay_stages() {
        use super::super::jts_buffer as jts;
        use geo::ConvexHull;
        let Some(groups) = groups() else { return };
        let min_area: f64 = std::env::var("OTC_BENCH_MIN_AREA")
            .ok()
            .map_or(4., |v| v.parse().unwrap())
            * 256.;
        #[derive(Default, Clone)]
        struct Row {
            clusters: usize,
            buffer: f64,
            union: f64,
            unbuffer: f64,
            snap: f64,
            hull: f64,
            hull_pred: usize,
            hull_pred_secs: f64,
            env_pred: usize,
            sum_pred: usize,
        }
        // [bucket][dropped]
        let mut rows = vec![[Row::default(), Row::default()]; 5];
        let mut proximity = 0.;
        let (mut singles, mut singles_dropped) = (0usize, 0usize);
        let mut worst_ratio = 0_f64;
        let mut violations = 0usize;
        let mut worst_excess = f64::MIN;
        let mut ratio_hist = [0usize; 12];
        let mut sound = [[(0usize, 0f64, 0usize, 0usize); 3]; 3];
        let mut sound_cost = 0.;
        const THRESHOLDS: [f64; 8] = [0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.0, 1.25];
        let mut sweep = [[(0usize, 0f64, 0f64); 8]; 3];
        for (distance, geoms) in &groups {
            if *distance <= 0. {
                continue;
            }
            let started = Instant::now();
            let clusters = nearby_members(geoms, *distance);
            proximity += started.elapsed().as_secs_f64();
            for members in clusters {
                if members.len() == 1 {
                    singles += 1;
                    let a = geoms[members[0]]
                        .0
                        .iter()
                        .map(|p| Polygon::new(p.exterior().clone(), vec![]).unsigned_area())
                        .fold(0., f64::max);
                    if a <= min_area {
                        singles_dropped += 1;
                    }
                    continue;
                }
                let cluster: Vec<MultiPolygon<f64>> =
                    members.iter().map(|&i| geoms[i].clone()).collect();
                let t0 = Instant::now();
                let expanded = cluster
                    .iter()
                    .map(|g| jts::buffer(g, *distance))
                    .collect::<Option<Vec<_>>>();
                let t1 = Instant::now();
                let Some(expanded) = expanded else { continue };
                let Some(u) = jts::union(&expanded) else {
                    continue;
                };
                let t2 = Instant::now();
                let Some(merged) = jts::buffer(&u, -*distance) else {
                    continue;
                };
                let t3 = Instant::now();
                let envelope = merged
                    .bounding_rect()
                    .map_or(0., |r| r.width() * r.height());
                let rings = if envelope < min_area {
                    vec![]
                } else {
                    jts::snap_and_fix(&merged)
                        .map(from_grid_polygons)
                        .unwrap_or_else(|| from_polygons(merged.clone()))
                };
                let t4 = Instant::now();
                // largest exterior area out
                let out_max = to_polygons(&rings)
                    .0
                    .iter()
                    .map(|p| Polygon::new(p.exterior().clone(), vec![]).unsigned_area())
                    .fold(0., f64::max);
                let dropped = filter_tile_polygon_areas(rings, min_area, min_area).is_empty();
                // bounds
                let t5 = Instant::now();
                let all = geo::MultiPoint::from(
                    cluster
                        .iter()
                        .flat_map(|g| {
                            g.0.iter()
                                .flat_map(|p| p.exterior().0.iter().map(|c| geo::Point::from(*c)))
                        })
                        .collect::<Vec<_>>(),
                );
                let hull = all.convex_hull();
                let hull_area = hull.unsigned_area();
                let t6 = Instant::now();
                let perimeter: f64 = hull
                    .exterior()
                    .0
                    .windows(2)
                    .map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y))
                    .sum();
                let hull_bound = hull_area + perimeter * 1. + 4.;
                let env = all.bounding_rect().map_or(0., |r| r.width() * r.height());
                let sum_buffered: f64 = expanded.iter().map(|g| g.unsigned_area()).sum();
                // Sound bounds from the buffered members (see findings): the
                // unbuffered union lies in the erosion of any convex superset.
                let t7 = Instant::now();
                let dd = *distance - 1.;
                let bpts = geo::MultiPoint::from(
                    expanded
                        .iter()
                        .flat_map(|g| {
                            g.0.iter()
                                .flat_map(|p| p.exterior().0.iter().map(|c| geo::Point::from(*c)))
                        })
                        .collect::<Vec<_>>(),
                );
                let bhull = bpts.convex_hull();
                let bhull_area = bhull.unsigned_area();
                let iso_bound = (bhull_area.sqrt() - dd * std::f64::consts::PI.sqrt())
                    .max(0.)
                    .powi(2);
                // The hull eroded by the distance less 0.8 (rounding and input
                // simplification slack): its edges' half-planes moved inwards.
                // Andrew's monotone chain, strictly convex, counter-clockwise.
                let chain = {
                    let mut pts: Vec<Coord<f64>> = bpts.0.iter().map(|p| p.0).collect();
                    pts.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
                    pts.dedup();
                    let cross = |o: Coord<f64>, a: Coord<f64>, b: Coord<f64>| {
                        (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x)
                    };
                    let mut h: Vec<Coord<f64>> = Vec::with_capacity(pts.len() + 1);
                    for pass in 0..2 {
                        let start = h.len();
                        let it: Box<dyn Iterator<Item = &Coord<f64>>> = if pass == 0 {
                            Box::new(pts.iter())
                        } else {
                            Box::new(pts.iter().rev())
                        };
                        for &p in it {
                            while h.len() >= start + 2
                                && cross(h[h.len() - 2], h[h.len() - 1], p) <= 0.
                            {
                                h.pop();
                            }
                            h.push(p);
                        }
                        h.pop();
                    }
                    let first = h[0];
                    h.push(first);
                    h
                };
                let erode = |amount: f64| {
                    let ring = &chain;
                    let sign = 1.;
                    let mut poly: Vec<Coord<f64>> = ring[..ring.len() - 1].to_vec();
                    for e in ring.windows(2) {
                        let (dx, dy) = (e[1].x - e[0].x, e[1].y - e[0].y);
                        let len = dx.hypot(dy);
                        if len == 0. {
                            continue;
                        }
                        let (nx, ny) = (-dy / len * sign, dx / len * sign);
                        let side =
                            |c: &Coord<f64>| (c.x - e[0].x) * nx + (c.y - e[0].y) * ny - amount;
                        let mut next = Vec::with_capacity(poly.len() + 1);
                        for i in 0..poly.len() {
                            let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
                            let (sp, sq) = (side(&p), side(&q));
                            if sp >= 0. {
                                next.push(p);
                            }
                            if (sp >= 0.) != (sq >= 0.) {
                                let t = sp / (sp - sq);
                                next.push(Coord {
                                    x: p.x + t * (q.x - p.x),
                                    y: p.y + t * (q.y - p.y),
                                });
                            }
                        }
                        poly = next;
                        if poly.len() < 3 {
                            return 0.;
                        }
                    }
                    let mut twice = 0.;
                    for i in 0..poly.len() {
                        let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
                        twice += p.x * q.y - q.x * p.y;
                    }
                    twice.abs() / 2.
                };
                let env_bound = erode(*distance - 0.8);
                let iso_bound = iso_bound.min(erode(*distance - 2.));
                let t8 = Instant::now();
                let size = usize::from(members.len() > 2) + usize::from(members.len() > 5);
                for (k, bound) in [env_bound, iso_bound, env_bound.min(iso_bound)]
                    .into_iter()
                    .enumerate()
                {
                    if bound <= min_area {
                        sound[size][k].0 += 1;
                        sound[size][k].1 += (t4 - t1).as_secs_f64();
                        if !dropped {
                            sound[size][k].2 += 1;
                        }
                    }
                    if out_max > bound {
                        sound[size][k].3 += 1;
                    }
                }
                sound_cost += (t8 - t7).as_secs_f64();
                if out_max > env_bound.min(iso_bound) + 1e-9 {
                    println!(
                        "VIOLATION members {} out_max {out_max} hull-erode(d-0.8) {env_bound} other {iso_bound} hull {bhull_area}",
                        members.len()
                    );
                    println!(
                        "INPUT {}",
                        serde_json::to_string(
                            &cluster
                                .iter()
                                .map(|g| g
                                    .0
                                    .iter()
                                    .map(|p| std::iter::once(p.exterior())
                                        .chain(p.interiors())
                                        .map(|r| r.0.iter().map(|c| [c.x, c.y]).collect::<Vec<_>>())
                                        .collect::<Vec<_>>())
                                    .collect::<Vec<_>>())
                                .collect::<Vec<_>>()
                        )
                        .unwrap()
                    );
                    for (name, g) in [("UNION", &u), ("MERGED", &merged)] {
                        println!(
                            "{name} {}",
                            serde_json::to_string(
                                &g.0.iter()
                                    .map(|p| std::iter::once(p.exterior())
                                        .chain(p.interiors())
                                        .map(|r| r.0.iter().map(|c| [c.x, c.y]).collect::<Vec<_>>())
                                        .collect::<Vec<_>>())
                                    .collect::<Vec<_>>()
                            )
                            .unwrap()
                        );
                    }
                }
                let bucket = match members.len() {
                    2 => 0,
                    3..=5 => 1,
                    6..=20 => 2,
                    21..=100 => 3,
                    _ => 4,
                };
                let row = &mut rows[bucket][usize::from(dropped)];
                row.clusters += 1;
                row.buffer += (t1 - t0).as_secs_f64();
                row.union += (t2 - t1).as_secs_f64();
                row.unbuffer += (t3 - t2).as_secs_f64();
                row.snap += (t4 - t3).as_secs_f64();
                row.hull += (t6 - t5).as_secs_f64();
                if hull_bound <= min_area {
                    row.hull_pred += 1;
                    row.hull_pred_secs += (t4 - t0).as_secs_f64();
                    if !dropped {
                        violations += 1;
                    }
                }
                if env <= min_area {
                    row.env_pred += 1;
                }
                if sum_buffered <= min_area {
                    row.sum_pred += 1;
                }
                {
                    let secs = (t4 - t0).as_secs_f64();
                    let size = usize::from(members.len() > 2) + usize::from(members.len() > 5);
                    for (k, t) in THRESHOLDS.iter().enumerate() {
                        if hull_bound <= *t * min_area {
                            sweep[size][k].0 += 1;
                            sweep[size][k].1 += secs;
                            sweep[size][k].2 = sweep[size][k].2.max(out_max);
                        }
                    }
                }
                if hull_area > 0. {
                    let ratio = out_max / hull_area;
                    worst_ratio = worst_ratio.max(ratio);
                    worst_excess = worst_excess.max(out_max - hull_bound);
                    let slot = ((ratio * 10.) as usize).min(11);
                    ratio_hist[slot] += 1;
                }
            }
        }
        println!(
            "proximity {proximity:.2}s; singletons {singles}, of which dropped by area {singles_dropped}"
        );
        println!(
            "bucket dropped clusters buffer union unbuffer snap | hull_time hull_pred hull_pred_secs env_pred sumbuf_pred"
        );
        for (b, name) in ["2", "3-5", "6-20", "21-100", ">100"].iter().enumerate() {
            for (d, r) in rows[b].iter().enumerate() {
                println!(
                    "{name:>7} {d} {:>7} {:6.2} {:6.2} {:6.2} {:6.2} | {:5.2} {:>7} {:6.2} {:>7} {:>7}",
                    r.clusters,
                    r.buffer,
                    r.union,
                    r.unbuffer,
                    r.snap,
                    r.hull,
                    r.hull_pred,
                    r.hull_pred_secs,
                    r.env_pred,
                    r.sum_pred
                );
            }
        }
        for (size, name) in ["2", "3-5", ">5"].iter().enumerate() {
            for (k, t) in THRESHOLDS.iter().enumerate() {
                let (n, secs, max_out) = sweep[size][k];
                println!(
                    "members {name}: hull_bound <= {t} x min_area: {n} clusters, {secs:.2}s, largest output exterior {:.3} x min_area",
                    max_out / min_area
                );
            }
        }
        for (size, name) in ["2", "3-5", ">5"].iter().enumerate() {
            for (k, bound) in ["hull eroded d-0.8", "iso or hull eroded d-2", "either"]
                .iter()
                .enumerate()
            {
                let (n, secs, wrong, exceeded) = sound[size][k];
                println!(
                    "sound {bound}, members {name}: {n} clusters skip union+unbuffer+snap, {secs:.2}s saved, {wrong} wrongly skipped, {exceeded} outputs above the bound"
                );
            }
        }
        println!("sound bounds cost {sound_cost:.2}s");
        println!(
            "hull bound violations {violations}; worst out/hull area ratio {worst_ratio:.4}; worst out - hull_bound {worst_excess:.2}; ratio histogram {ratio_hist:?}"
        );
    }

    /// Checks the early-out on every merged cluster of the dumped groups: no
    /// polygon the full dissolve keeps may have an exterior above any of the
    /// bounds, and no skipped cluster may keep a polygon.
    #[test]
    #[ignore]
    fn merge_replay_drop_bounds() {
        use super::super::jts_buffer as jts;
        let Some(groups) = groups() else { return };
        let min_area: f64 = std::env::var("OTC_BENCH_MIN_AREA")
            .ok()
            .map_or(4., |v| v.parse().unwrap())
            * 256.;
        let (mut merged_clusters, mut skipped, mut kept_clusters) = (0usize, 0usize, 0usize);
        let (mut skipped_secs, mut check_secs, mut total_secs) = (0., 0., 0.);
        let (mut wrong, mut above, mut worst) = (0usize, [0usize; 3], [0_f64; 3]);
        for (distance, geoms) in &groups {
            if *distance <= 1. {
                continue;
            }
            for members in nearby_members(geoms, *distance) {
                if members.len() == 1 {
                    continue;
                }
                merged_clusters += 1;
                let cluster: Vec<MultiPolygon<f64>> =
                    members.iter().map(|&i| geoms[i].clone()).collect();
                let t0 = Instant::now();
                let skip = jts::certainly_below(&cluster, *distance, min_area);
                let t1 = Instant::now();
                let (merged, _) = merge_cluster(&cluster, *distance, 0.);
                let rings = snapped_rings(merged, min_area);
                let secs = t1.elapsed().as_secs_f64();
                check_secs += (t1 - t0).as_secs_f64();
                total_secs += secs;
                let kept = filter_tile_polygon_areas(rings, min_area, min_area);
                kept_clusters += usize::from(!kept.is_empty());
                if skip {
                    skipped += 1;
                    skipped_secs += secs;
                    wrong += usize::from(!kept.is_empty());
                }
                let largest = to_polygons(&kept)
                    .0
                    .iter()
                    .map(|p| Polygon::new(p.exterior().clone(), vec![]).unsigned_area())
                    .fold(0., f64::max);
                if largest > 0. {
                    for (k, bound) in jts::area_bounds(&cluster, *distance).iter().enumerate() {
                        above[k] += usize::from(largest > bound + 1e-9);
                        worst[k] = worst[k].max(largest / bound);
                    }
                }
            }
        }
        println!(
            "{merged_clusters} merged clusters, {kept_clusters} kept, {skipped} skipped, {wrong} of them wrongly"
        );
        println!(
            "buffer to snap {total_secs:.2}s, {skipped_secs:.2}s of it skipped by checks of {check_secs:.2}s"
        );
        println!(
            "by hull, rows along x, rows along y: outputs above the bound {above:?}, largest output/bound {worst:.4?}"
        );
        assert_eq!((wrong, above), (0, [0; 3]));
    }

    /// The production dissolve per layer and zoom on one thread: proximity
    /// alone, then the whole dissolve with the early-out, snapping and the
    /// area filter, with a digest of the kept rings.
    #[test]
    #[ignore]
    fn merge_replay_layers() {
        use std::hash::{Hash, Hasher};
        #[derive(Deserialize)]
        struct Full {
            layer: String,
            zoom: u8,
            distance: f64,
            geoms: Vec<Vec<Vec<Vec<[i32; 2]>>>>,
        }
        let Ok(path) = std::env::var("OTC_BENCH_GROUPS") else {
            return;
        };
        let only = std::env::var("OTC_BENCH_LAYER").ok();
        let text = fs::read_to_string(path).unwrap();
        // OTC_TRACE: 0 the graph build only, 1 tracing (default), 2 tracing
        // with every traced result compared with the graph build's.
        let trace_mode: u8 = std::env::var("OTC_TRACE")
            .ok()
            .map_or(1, |v| v.parse().unwrap());
        super::super::jts_buffer::TRACE_MODE.with(|m| m.set(trace_mode));
        // OTC_CONTACT_VERIFY: compare every direct contact answer with the
        // relation matrix.
        contact_stats::VERIFY.set(std::env::var_os("OTC_CONTACT_VERIFY").is_some());
        contact_stats::COUNTS.set([0; 4]);
        #[derive(Default)]
        struct Row {
            groups: usize,
            members: usize,
            clusters: usize,
            proximity: f64,
            total: f64,
        }
        let mut rows: BTreeMap<(String, u8), Row> = BTreeMap::new();
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        for line in text.lines() {
            let g: Full = serde_json::from_str(line).unwrap();
            if only.as_ref().is_some_and(|l| *l != g.layer) {
                continue;
            }
            let PolygonMerge::Dissolve {
                min_area,
                min_hole_area,
                distance,
            } = polygon_merge_policy(&g.layer, g.zoom, 14)
            else {
                continue;
            };
            assert_eq!(distance, g.distance);
            let row = rows.entry((g.layer.clone(), g.zoom)).or_default();
            row.groups += 1;
            row.members += g.geoms.len();
            let originals: Vec<Vec<TileRingGroup>> = g
                .geoms
                .iter()
                .map(|member| {
                    let ring = |r: &Vec<[i32; 2]>| {
                        r.iter().map(|p| TilePoint { x: p[0], y: p[1] }).collect()
                    };
                    member
                        .iter()
                        .map(|rings| TileRingGroup {
                            exterior: ring(&rings[0]),
                            holes: rings[1..].iter().map(ring).collect(),
                        })
                        .collect()
                })
                .collect();
            let started = Instant::now();
            let clusters = Members::from_groups(&originals).clusters(distance * 16.);
            row.proximity += started.elapsed().as_secs_f64();
            row.clusters += clusters.iter().filter(|c| c.len() > 1).count();
            let started = Instant::now();
            let result = dissolve_members(originals, distance, min_area, min_hole_area);
            row.total += started.elapsed().as_secs_f64();
            for group in &result {
                for ring in std::iter::once(&group.exterior).chain(&group.holes) {
                    ring.len().hash(&mut digest);
                    for p in ring {
                        (p.x, p.y).hash(&mut digest);
                    }
                }
            }
        }
        println!("layer zoom groups members merged_clusters proximity_s total_s");
        let (mut proximity, mut total) = (0., 0.);
        for ((layer, zoom), r) in &rows {
            println!(
                "{layer} z{zoom} {} {} {} {:.2} {:.2}",
                r.groups, r.members, r.clusters, r.proximity, r.total
            );
            proximity += r.proximity;
            total += r.total;
        }
        println!(
            "all: proximity {proximity:.2}s, total {total:.2}s, digest {:016x}",
            digest.finish()
        );
        println!(
            "contact pairs [apart, in contact, left to relate, mismatches]: {:?}",
            contact_stats::COUNTS.get()
        );
        contact_stats::VERIFY.set(false);
        println!(
            "trace mode {trace_mode}: (calls, traced) {:?}, mismatches {}",
            super::super::jts_buffer::trace_stats(),
            super::super::jts_buffer::TRACE_MISMATCHES.with(std::cell::Cell::get)
        );
        println!(
            "sites (calls, traced, tracer seconds): buffer {:?}, unbuffer {:?}, union {:?}",
            super::super::jts_buffer::TRACE_SITES.with(std::cell::Cell::get)[0],
            super::super::jts_buffer::TRACE_SITES.with(std::cell::Cell::get)[1],
            super::super::jts_buffer::TRACE_SITES.with(std::cell::Cell::get)[2]
        );
        super::super::jts_buffer::TRACE_MODE.with(|m| m.set(1));
    }

    /// Stage seconds of the positive-distance dissolve as production runs it
    /// (with the early-out), per layer, cluster size and kept or dropped.
    #[test]
    #[ignore]
    fn merge_replay_stage_table() {
        #[derive(Deserialize)]
        struct Full {
            layer: String,
            zoom: u8,
            geoms: Vec<Vec<Vec<Vec<[i32; 2]>>>>,
        }
        /// Clusters, vertices, seconds in [curves, buffers, union,
        /// unbuffer], seconds in the snap.
        type Row = (usize, usize, [f64; 4], f64);
        let Ok(path) = std::env::var("OTC_BENCH_GROUPS") else {
            return;
        };
        let text = fs::read_to_string(path).unwrap();
        // By (layer, bucket, state).
        let mut rows: BTreeMap<(String, usize, usize), Row> = BTreeMap::new();
        for line in text.lines() {
            let g: Full = serde_json::from_str(line).unwrap();
            let PolygonMerge::Dissolve {
                min_area,
                min_hole_area,
                distance,
            } = polygon_merge_policy(&g.layer, g.zoom, 14)
            else {
                continue;
            };
            if distance <= 0. {
                continue;
            }
            let geoms: Vec<MultiPolygon<f64>> = g.geoms.iter().map(|m| to_geo(m)).collect();
            for members in nearby_members(&geoms, distance * 16.) {
                if members.len() == 1 {
                    continue;
                }
                let cluster: Vec<MultiPolygon<f64>> =
                    members.iter().map(|&i| geoms[i].clone()).collect();
                let vertices: usize = cluster
                    .iter()
                    .flat_map(|g| &g.0)
                    .map(|p| p.exterior().0.len())
                    .sum();
                let mut times = [0.; 4];
                let Some(merged) = super::super::jts_buffer::buffer_union_unbuffer_timed(
                    &cluster,
                    distance * 16.,
                    min_area * 256.,
                    &mut times,
                ) else {
                    continue;
                };
                let skipped = times[1] == 0.;
                let started = Instant::now();
                let envelope = merged
                    .bounding_rect()
                    .map_or(0., |r| r.width() * r.height());
                let rings = if envelope < min_area * 256. {
                    vec![]
                } else {
                    super::super::jts_buffer::snap_and_fix(&merged)
                        .map(from_grid_polygons)
                        .unwrap_or_else(|| from_polygons(merged))
                };
                let kept = !filter_tile_polygon_areas(rings, min_area * 256., min_hole_area * 256.)
                    .is_empty();
                let snap = started.elapsed().as_secs_f64();
                let bucket = match members.len() {
                    2 => 0,
                    3..=5 => 1,
                    6..=20 => 2,
                    21..=100 => 3,
                    _ => 4,
                };
                let state = if skipped { 0 } else { 1 + usize::from(kept) };
                let row = rows.entry((g.layer.clone(), bucket, state)).or_default();
                row.0 += 1;
                row.1 += vertices;
                for (sum, time) in row.2.iter_mut().zip(times) {
                    *sum += time;
                }
                row.3 += snap;
            }
        }
        println!(
            "layer members state clusters vertices | curves+bound buffers union unbuffer snap"
        );
        for ((layer, bucket, state), (n, v, t, snap)) in &rows {
            println!(
                "{layer} {:>6} {:>8} {n:>7} {v:>9} | {:6.2} {:6.2} {:6.2} {:6.2} {:6.2}",
                ["2", "3-5", "6-20", "21-100", ">100"][*bucket],
                ["skipped", "dropped", "kept"][*state],
                t[0],
                t[1],
                t[2],
                t[3],
                snap
            );
        }
    }
}
