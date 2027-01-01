//! Schema-independent OSM source reconstruction for the native OMT profile.
//! Incomplete ways are dropped rather than bridging missing nodes; relations
//! retain available closed rings, matching OsmMultipolygon's partial assembly.
//! Ring joins retain OSM node identity; nested relation members and the
//! reference's sub-metre damaged-ring repair remain explicit limitations.
use super::{
    input_area::{Extent, InputArea},
    member_ways::{MemberWayCollector, MemberWays},
    pipeline::{Pipeline, lock},
    profile::{Profile, RelationTest},
    types::{Source, SourceKind, Tags},
};
use crate::control::{CompileStage, Control};
use crate::osm_layers::slots::FilterSlot;
use geo::coordinate_position::CoordPos;
use geo::{Area, BoundingRect, Contains, CoordinatePosition, Intersects};
use geo_types::{Coord, Geometry, Line, LineString, MultiPolygon, Point, Polygon, Rect};
use osm_pbf_ingest::IngestStage;
use osm_pbf_ingest::blob_index::{ObjectKind, PbfFileHeader};
use osm_pbf_ingest::node_store::DecimicroBox;
use osm_pbf_ingest::{
    IngestBuildProfile, NodeBatch, NodeTags, NormalizedNode, NormalizedRelation, Pass2Options,
    Pass2Sink, PrepareOptions, PreparedIngestIndex, RelationBatch, RelationMemberType, TagLookup,
    TagsRef, WayBatch, WayRef, prepare_ingest_index_with_options, run_pass2_with_options,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn tags(input: NodeTags) -> Tags {
    let (text, ends) = input.into_parts();
    Tags::from_parts(text, ends)
}
fn encoded_id(id: i64, kind: SourceKind) -> Result<u64, String> {
    let id = u64::try_from(id).map_err(|_| format!("Negative OSM ID {id} is unsupported"))?;
    id.checked_mul(10)
        .and_then(|v| {
            v.checked_add(match kind {
                SourceKind::Node => 1,
                SourceKind::Way => 2,
                SourceKind::Relation => 3,
                SourceKind::Supplement => 0,
            })
        })
        .ok_or_else(|| format!("OSM ID {id} overflows feature ID"))
}

fn skip_way_geometry(tags_empty: bool, parents_empty: bool, polygon_member: bool) -> bool {
    tags_empty && parents_empty && !polygon_member
}

// TransportationName.HighwayClass recognizes these six exact highway tags
// when assigning a class to a motorway junction. In particular, *_link ways
// do not participate even when their parent highway has a higher class.
fn junction_highway_rank(highway: &str) -> u8 {
    match highway {
        "motorway" => 6,
        "trunk" => 5,
        "primary" => 4,
        "secondary" => 3,
        "tertiary" => 2,
        "unclassified" => 1,
        _ => 0,
    }
}

// Match the four OMT preprocessOsmRelation handlers. OsmReader only adds way
// memberships to its multimap when at least one handler returns relation info.
fn profile_relation_eligible(relation: &NormalizedRelation) -> bool {
    profile_relation_tags_eligible(&relation.tags)
}

/// [`profile_relation_eligible`] by the relation's tags: whether the
/// membership index, whose size orders every way's relations, counts it.
pub(crate) fn profile_relation_tags_eligible<T: TagLookup + ?Sized>(tags: &T) -> bool {
    let tag = |key| tags.tag(key);
    let building = tag("type") == Some("building");
    let waterway =
        tag("waterway") == Some("river") && tag("name").is_some_and(|name| !name.is_empty());
    let boundary = tag("type") == Some("boundary")
        && tag("boundary") == Some("administrative")
        && tag("admin_level")
            .and_then(java_parse_round_int)
            .is_some_and(|level| (2..=10).contains(&level));
    building || waterway || boundary || profile_route_relation(tags)
}

/// A route whose name, ref and colour `transportation_name` lists on its
/// ways as `route_1`, `route_2`, ..., in the membership index's order.
pub(crate) fn profile_route_relation<T: TagLookup + ?Sized>(tags: &T) -> bool {
    matches!(tags.tag("route"), Some("road" | "hiking"))
        && (tags.has_tag("network") || tags.has_tag("osmc:symbol") || tags.has_tag("colour"))
}

/// Whether the read stage needs the relation: an area `Index::relation`
/// assembles, or one whose memberships the profile reads. Pass 1 drops the
/// rest (in Poland 40% of the relations and two thirds of their members:
/// bus and bicycle routes, restrictions, public transport).
pub(crate) fn read_stage_relation(tags: &TagsRef<'_>) -> bool {
    is_area_relation(tags) || profile_relation_tags_eligible(tags)
}

/// Whether the read stage joins the relation's member ways into an area.
pub(crate) fn is_area_relation<T: TagLookup + ?Sized>(tags: &T) -> bool {
    matches!(
        tags.tag("type"),
        Some("multipolygon" | "boundary" | "land_area")
    )
}

pub(super) fn java_parse_round_int(value: &str) -> Option<i32> {
    // Parse.parseRoundInt uses ^(-?[\\d.]+)(\\D|$), Float.parseFloat,
    // and Math.round. The greedy capture is parsed once; malformed decimals
    // are not rescued by trying a shorter prefix.
    let bytes = value.as_bytes();
    let start = usize::from(bytes.first() == Some(&b'-'));
    let mut max = start;
    while bytes
        .get(max)
        .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'.')
    {
        max += 1;
    }
    if max == start {
        return None;
    }
    let parsed = value[..max].parse::<f32>().ok()?;
    Some((parsed + 0.5).floor() as i32)
}

/// One way membership of an eligible relation, by index so the index can be
/// shared across threads together with the relations it describes.
#[derive(Clone, Copy)]
struct ProfileMembership {
    relation: u32,
    member: u32,
}

struct ProfileMembershipIndex {
    /// The way of each entry, sorted. Apart from `entries`, so that the
    /// search for a way, which most ways end empty-handed, reads less.
    way_ids: Vec<i64>,
    entries: Vec<ProfileMembership>,
    /// Where Java's binary search lands in the whole input's array, when this
    /// read holds only some of its relations.
    global: Option<GlobalOrder>,
}

/// What a read of part of an input knows of the whole input's membership
/// array. Java's binary search lands on a position in the whole array, so a
/// part holding fewer relations would order a way's memberships differently
/// without it.
#[derive(Debug, Clone)]
pub(crate) enum GlobalOrder {
    /// Experiment (spatial sharding): the way IDs of every profile membership
    /// in the whole input, sorted.
    Keys(Arc<Vec<i64>>),
    /// A split extract's: where the search lands, for each way.
    Hits(Arc<crate::split_extract::RouteOrder>),
    /// No search: a way's memberships come as the index lists them. For a
    /// configured schema's relations ([`Profile::relations`]).
    AsListed,
}

// Java Arrays.binarySearch returns the first midpoint it hits in the full
// sorted key array; it does not find the beginning of a run of equal keys.
fn java_duplicate_key_hit(total: usize, lower: usize, upper: usize) -> Option<usize> {
    if lower >= upper || upper > total {
        return None;
    }
    let mut low = 0usize;
    let mut high = total.checked_sub(1)?;
    while low <= high {
        let mid = low + (high - low) / 2;
        if mid < lower {
            low = mid + 1;
        } else if mid >= upper {
            high = mid.checked_sub(1)?;
        } else {
            return Some(mid);
        }
    }
    None
}

impl ProfileMembershipIndex {
    /// `relations_in_source_order` pairs each relation with its index.
    fn new<'a>(
        relations_in_source_order: impl IntoIterator<Item = (usize, &'a NormalizedRelation)>,
        eligible: impl Fn(&NormalizedRelation) -> bool,
    ) -> Self {
        let mut entries = Vec::new();
        for (index, relation) in relations_in_source_order {
            if !eligible(relation) {
                continue;
            }
            for (member_index, member) in relation.members.iter().enumerate() {
                if member.member_type == RelationMemberType::Way {
                    entries.push((
                        member.member_id,
                        ProfileMembership {
                            relation: u32::try_from(index).expect("relation index fits u32"),
                            member: u32::try_from(member_index).expect("member index fits u32"),
                        },
                    ));
                }
            }
        }
        // Java sorts only keys, filling corresponding values in original
        // append order for each key. Stable sort by way ID has that effect.
        entries.sort_by_key(|(way_id, _)| *way_id);
        let (way_ids, entries) = entries.into_iter().unzip();
        Self {
            way_ids,
            entries,
            global: None,
        }
    }

    /// Experiment: the sorted way IDs of `relations`' profile memberships.
    fn keys<'a>(relations: impl IntoIterator<Item = &'a NormalizedRelation>) -> Vec<i64> {
        let mut keys = relations
            .into_iter()
            .filter(|relation| profile_relation_eligible(relation))
            .flat_map(|relation| {
                relation
                    .members
                    .iter()
                    .filter(|member| member.member_type == RelationMemberType::Way)
                    .map(|member| member.member_id)
            })
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys
    }

    /// A way's memberships in Java's order. `hint` is where the last
    /// lookup ended and its way: for ways in increasing order, as a block
    /// lists them, each search goes on from there.
    fn get(&self, way_id: i64, hint: &mut (usize, i64)) -> Vec<&ProfileMembership> {
        let from = if way_id >= hint.1 { hint.0 } else { 0 };
        let lower = gallop(&self.way_ids, from, way_id);
        *hint = (lower, way_id);
        if self.way_ids.get(lower) != Some(&way_id) {
            return Vec::new();
        }
        let upper = match way_id.checked_add(1) {
            Some(next) => gallop(&self.way_ids, lower, next),
            None => self.way_ids.len(),
        };
        let hit = match &self.global {
            // The run of this way's memberships is the same in the shard as in
            // the whole input; only its position in the array differs.
            Some(GlobalOrder::Hits(order)) => {
                (upper > lower).then(|| lower + order.hit(way_id).min(upper - lower - 1))
            }
            Some(GlobalOrder::AsListed) => Some(lower),
            Some(GlobalOrder::Keys(global)) if upper > lower => {
                let global_lower = global.partition_point(|id| *id < way_id);
                let global_upper = global.partition_point(|id| *id <= way_id);
                if global_upper - global_lower != upper - lower {
                    panic!(
                        "way {way_id}: {} memberships in the shard, {} in the input",
                        upper - lower,
                        global_upper - global_lower
                    );
                }
                java_duplicate_key_hit(global.len(), global_lower, global_upper)
                    .map(|hit| lower + (hit - global_lower))
            }
            _ => java_duplicate_key_hit(self.entries.len(), lower, upper),
        };
        let Some(hit) = hit else {
            return Vec::new();
        };
        self.entries[hit..upper]
            .iter()
            .chain(self.entries[lower..hit].iter().rev())
            .collect()
    }
}
/// A way's coordinates from its nodes' locations, `(lat, lng)`, or `None`
/// when one is missing.
/// The first position in `values`, sorted, holding `value` or more, given
/// that every value before `from` is less: a search that costs little when
/// the answer lies near `from`.
fn gallop(values: &[i64], from: usize, value: i64) -> usize {
    let (mut start, mut end, mut step) = (from, from, 1);
    while end < values.len() && values[end] < value {
        start = end;
        end = from + step;
        step *= 2;
    }
    let end = end.min(values.len());
    start + values[start..end].partition_point(|&found| found < value)
}

fn way_coordinates(located: &[Option<(f64, f64)>]) -> Option<Vec<Coord<f64>>> {
    // At its exact size: collecting into an `Option` would grow the vector.
    let mut coords = Vec::with_capacity(located.len());
    for location in located {
        let (lat, lng) = (*location)?;
        coords.push(Coord { x: lng, y: lat });
    }
    Some(coords)
}

/// Membership tests in a set for values that mostly increase, such as the
/// IDs of a block's ways: each moves on from where the last ended.
struct SortedProbe<'a> {
    set: &'a roaring::RoaringTreemap,
    values: roaring::treemap::Iter<'a>,
    /// The set's first value at or after `last`, if any.
    next: Option<u64>,
    last: Option<u64>,
}

impl<'a> SortedProbe<'a> {
    fn new(set: &'a roaring::RoaringTreemap) -> Self {
        Self {
            set,
            values: set.iter(),
            next: None,
            last: None,
        }
    }

    fn contains(&mut self, value: u64) -> bool {
        match self.last {
            Some(last) if value < last => return self.set.contains(value),
            Some(last) if value == last => return self.next == Some(value),
            _ => {}
        }
        if self.last.is_none() || self.next.is_some_and(|next| next < value) {
            self.values.advance_to(value);
            self.next = self.values.next();
        }
        self.last = Some(value);
        self.next == Some(value)
    }
}

/// Which views of a way the read stage makes: a polygon when it is closed,
/// has at least four nodes and is not tagged `area=no`, and a line unless it
/// is a polygon tagged `area=yes`. `area` is the way's `area` tag, `""`
/// without one. A closed way that is neither is both: each layer then
/// decides. Shared with `osm_layers`.
pub(crate) fn way_area_views(closed: bool, coords: usize, area: &str) -> (bool, bool) {
    let polygon = closed && coords >= 4 && area != "no";
    let line = area != "yes" || !polygon;
    (polygon, line)
}

/// Preserve polygon-first dispatch, cloning only when both views are emitted.
fn way_views(mut source: Source, closed: bool) -> [Option<Source>; 2] {
    let Geometry::LineString(line) = &source.geometry else {
        unreachable!()
    };
    let (polygon, line) = way_area_views(closed, line.0.len(), source.tag("area"));
    if !polygon {
        return [None, Some(source)];
    }
    let line_source = line.then(|| source.clone());
    let Geometry::LineString(coords) = source.geometry else {
        unreachable!()
    };
    source.geometry = Geometry::Polygon(Polygon::new(coords, vec![]));
    [Some(source), line_source]
}

/// Source ordinals are `job << 32 | position in the job`. Jobs are numbered in
/// the order the serial reader would have produced their sources, from 1, so
/// ordinals sort exactly like serial emission and stay above the supplement
/// ordinals (plain counters below 2^32).
const JOB_SHIFT: u32 = 32;

/// Experiment (spatial sharding): ordinals that depend only on the object, so
/// that sources read from several shard extracts sort exactly as a single read
/// of the whole extract would emit them: nodes, then ways (two views each),
/// then motorway junctions, then relations, each by ID, all above the
/// supplement ordinals (below 2^32) and below the deferred features
/// (`u64::MAX`).
const RANK_SHIFT: u32 = 60;
fn node_ordinal(id: i64) -> u64 {
    (1 << RANK_SHIFT) | ((id as u64) << 1)
}
fn way_ordinal(id: i64) -> u64 {
    (2 << RANK_SHIFT) | ((id as u64) << 1)
}
fn junction_ordinal(id: i64) -> u64 {
    (3 << RANK_SHIFT) | ((id as u64) << 1)
}
fn relation_ordinal(id: i64) -> u64 {
    (4 << RANK_SHIFT) | ((id as u64) << 1)
}
/// The ordinal of the source whose features have ID `id` (`encoded_id`), but
/// for a way's second view and a node's junction. None for a supplement's.
pub(super) fn ordinal_of_feature_id(id: u64) -> Option<u64> {
    let object = (id / 10) as i64;
    match id % 10 {
        1 => Some(node_ordinal(object)),
        2 => Some(way_ordinal(object)),
        3 => Some(relation_ordinal(object)),
        _ => None,
    }
}

/// Experiment (spatial sharding): the part of the world whose objects this
/// read renders, west and south inclusive, east and north exclusive. An
/// object belongs to the shard holding its anchor: a node's location, a way's
/// first node, a relation's first member way's first node. Objects of other
/// shards are still read, for relations and junctions, but not rendered.
#[derive(Debug, Clone)]
pub(crate) struct Ownership {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
    /// Experiment (extracts as shards): the extract's polygon, which then
    /// replaces the box; objects inside an earlier shard's polygon belong to
    /// that shard.
    pub polygon: Option<Arc<AreaPoly>>,
    pub earlier: Vec<Arc<AreaPoly>>,
    /// Extracts as shards: an extract holds a relation that crosses its
    /// polygon with only the member ways inside, so an area relation goes to
    /// the first shard that holds it complete; these are the ones rendered so
    /// far and the ones some shard held incomplete.
    pub rendered: Arc<Mutex<HashSet<i64>>>,
    pub deferred: Arc<Mutex<HashSet<i64>>>,
}

/// Which objects one file of a split extract renders, of those that several
/// of the files read hold: see [`crate::split_extract`].
#[derive(Debug, Clone)]
pub(crate) struct PartOwnership {
    /// The boxes of the parts this compile reads, in the order read.
    pub boxes: Arc<Vec<crate::split_extract::PartBox>>,
    /// The part's position among them; for the wide file, read last, their
    /// number.
    pub number: usize,
    /// The area relations rendered so far. Each file that holds one holds it
    /// complete, so the first renders it.
    pub relations: Arc<Mutex<HashSet<i64>>>,
    /// The ways and relations skipped so far, for one warning at the end.
    pub incomplete: Arc<Mutex<Incomplete>>,
}

/// How many objects a read skipped because the extract lacks parts of them.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Incomplete {
    pub ways: usize,
    pub relations: usize,
}

impl Incomplete {
    pub(crate) fn warning(self) -> Option<String> {
        let Self { ways, relations } = self;
        (ways > 0 || relations > 0).then(|| {
            format!(
                "skipped incomplete source geometries: {ways} ways with nodes missing \
                 from the extract, {relations} relations whose rings could not be assembled"
            )
        })
    }
}

impl PartOwnership {
    /// A node belongs to the part whose box it is in: only there are all the
    /// ways through it.
    fn owns_node(&self, lat: f64, lng: f64) -> bool {
        self.boxes
            .get(self.number)
            .is_some_and(|area| crate::split_extract::box_holds(area, lat, lng))
    }

    /// A way belongs to the first part read that has one of its nodes, or
    /// else to the wide file. A file can hold a way without either, to
    /// complete an area relation, but not all of the way's relations then.
    fn owns_way(&self, coords: &[Coord<f64>]) -> bool {
        let first = self.boxes.iter().position(|area| {
            coords
                .iter()
                .any(|c| crate::split_extract::box_holds(area, c.y, c.x))
        });
        first.unwrap_or(self.boxes.len()) == self.number
    }
}

/// The share of the input's objects a read renders.
#[derive(Debug, Clone)]
pub(crate) enum Share {
    Shard(Ownership),
    Part(PartOwnership),
}

impl Ownership {
    fn owns(&self, lat: f64, lng: f64) -> bool {
        match &self.polygon {
            Some(polygon) => {
                polygon.contains(lng, lat) && !self.earlier.iter().any(|p| p.contains(lng, lat))
            }
            None => lng >= self.west && lng < self.east && lat >= self.south && lat < self.north,
        }
    }
}

/// Experiment (extracts as shards): an Osmosis `.poly` area: outer rings
/// and holes, in degrees as (lng, lat).
#[derive(Debug)]
pub(crate) struct AreaPoly {
    outers: Vec<Vec<(f64, f64)>>,
    holes: Vec<Vec<(f64, f64)>>,
    bbox: [f64; 4],
}

impl AreaPoly {
    pub(crate) fn read_poly(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        lines.next(); // the area's name
        let (mut outers, mut holes) = (Vec::new(), Vec::new());
        while let Some(header) = lines.next() {
            if header == "END" {
                break;
            }
            let mut ring = Vec::new();
            for line in lines.by_ref() {
                if line == "END" {
                    break;
                }
                let mut parts = line.split_whitespace().map(|v| v.parse::<f64>());
                if let (Some(Ok(lng)), Some(Ok(lat))) = (parts.next(), parts.next()) {
                    ring.push((lng, lat));
                }
            }
            if header.starts_with('!') {
                holes.push(ring);
            } else {
                outers.push(ring);
            }
        }
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (lng, lat) in outers.iter().flatten() {
            bbox = [
                bbox[0].min(*lng),
                bbox[1].min(*lat),
                bbox[2].max(*lng),
                bbox[3].max(*lat),
            ];
        }
        Ok(Self {
            outers,
            holes,
            bbox,
        })
    }

    fn contains(&self, lng: f64, lat: f64) -> bool {
        if lng < self.bbox[0] || lng > self.bbox[2] || lat < self.bbox[1] || lat > self.bbox[3] {
            return false;
        }
        fn inside(ring: &[(f64, f64)], x: f64, y: f64) -> bool {
            let mut inside = false;
            let mut j = ring.len().wrapping_sub(1);
            for i in 0..ring.len() {
                let (xi, yi) = ring[i];
                let (xj, yj) = ring[j];
                if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                j = i;
            }
            inside
        }
        self.outers.iter().any(|r| inside(r, lng, lat))
            && !self.holes.iter().any(|r| inside(r, lng, lat))
    }
}

/// Relations are queued in runs of about this many members: relation cost
/// tracks size, and a run of small relations should cost about one big one.
const MEMBERS_PER_RELATION_JOB: usize = 256;

/// Everything workers share while assembling OSM sources. It is read-only
/// except for the collectors that ways fill for relation assembly.
pub(super) struct Index {
    prepared: PreparedIngestIndex,
    /// The IDs of the relations tagged `type=boundary`, sorted.
    boundary_relations: Vec<i64>,
    profile_memberships: ProfileMembershipIndex,
    /// Highest-ranked highway touching each motorway junction node.
    junction_classes: Mutex<HashMap<i64, (u8, String)>>,
    /// Node IDs of ways that relations may join and, in an area-only
    /// compile, the way's extent.
    member_ways: MemberWayCollector,
    missing_ways: AtomicUsize,
    missing_relations: AtomicUsize,
    skipped_ways: AtomicUsize,
    skipped_node_references: AtomicUsize,
    /// Ways of an area-only compile that the node store placed outside the
    /// area without resolving their nodes.
    outside_ways: AtomicUsize,
    /// In an area-only compile, the box whose objects become sources.
    area: Option<InputArea>,
    /// `area` rounded outwards to whole 1e-7 degrees, for the node store.
    area_boxes: Vec<DecimicroBox>,
    /// The share of the objects this read renders, or `None` for all.
    own: Option<Share>,
    /// Sources not rendered because they are in another read's share.
    foreign: AtomicUsize,
}

/// A unit of source assembly that runs on a render worker.
pub(super) struct Job<P> {
    index: Arc<Index>,
    pub profile: Arc<P>,
    pub ordinal: u64,
    task: Task,
}

enum Task {
    Nodes(NodeBatch),
    /// Motorway junction node IDs seen before this batch.
    Ways(WayBatch, Arc<HashSet<i64>>),
    Sources(Vec<Source>),
    /// Relations `first..end`.
    Relations(usize, usize, Arc<MemberWays>),
}

/// Tagged nodes per job when an area-only read hands on pass 1's nodes.
const AREA_NODES_PER_BATCH: usize = 8_000;
/// osm-pbf-ingest's desktop default for pass 2's decoded-block queue.
const PASS2_QUEUE_BLOCKS: usize = 16;

/// Share of the read-OSM stage given to the ways of pass 2; the relations
/// assembled after it have the rest.
const PASS2_SHARE: u64 = 850;
const STAGE_UNITS: u64 = 1000;
/// Share of pass 2 given to its node blocks, which go fast. While they are
/// read their count is unknown, so their part only nears it.
const NODES_SHARE: f64 = 0.1;

/// Pass 1 of [`read_osm`]: an extract's node store and relations, ready for
/// [`render_osm`]. Building one needs neither the pipeline nor the profile,
/// so a sharded compile builds the next shard's while this one renders.
pub(crate) struct Indexed {
    // Declared before the store's directory so that it is dropped first: the
    // store is unmapped before its directory goes, which Windows needs.
    prepared: PreparedIngestIndex,
    node_store_dir: NodeStoreDir,
    header: Option<PbfFileHeader>,
    pass2_area_blobs: f64,
    all_blobs: f64,
}

/// Runs pass 1 over `pbf`, keeping the node store under `temp`. With
/// `report`, its progress is the compile's; a pass 1 that runs beside another
/// shard's render leaves the progress to that render.
#[allow(clippy::too_many_arguments)]
pub(crate) fn index_osm(
    pbf: &Path,
    temp: &Path,
    workers: usize,
    control: &Control,
    area: Option<&InputArea>,
    relations: Option<Arc<RelationTest>>,
    report: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Indexed, String> {
    // The block counts, for the fractions: pass 1 reads the blocks holding
    // nodes or relations, and pass 2 hands on each block's tagged nodes and
    // its ways as one batch, the ways taking most of the time.
    let blobs = osm_pbf_ingest::blob_index::PbfBlobIndex::scan(pbf).ok();
    let count = |kinds: &[ObjectKind]| {
        blobs
            .as_ref()
            .map_or(0, |index| index.blobs_containing_any(kinds).count() as u64)
    };
    let pass1_blobs = count(&[ObjectKind::Node, ObjectKind::Relation]);
    // An area-only read takes the area's tagged nodes from pass 1 and skips
    // the node blobs in pass 2, which then reads these.
    let pass2_area_blobs = count(&[ObjectKind::Way, ObjectKind::Relation]).max(1) as f64;
    // The index cannot tell which blocks hold ways without decoding them, so
    // pass 2 counts them as all blocks but those its nodes came in.
    let all_blobs = blobs.as_ref().map_or(1, |index| index.len()).max(1) as f64;
    // The header says how current the data is, for the archive's metadata.
    let header = blobs.as_ref().map(|index| index.header().clone());
    drop(blobs);
    if report {
        control.set_total(pass1_blobs);
    }
    let node_store_dir = NodeStoreDir(temp.join(NODE_STORE_DIR));
    let prepare_phase = crate::profiling::Phase::start("omt_prepare_index");
    // Stages are flat and timed on the driver, so a pass 1 beside another
    // shard's render is not one: its time is part of that render's stage.
    let index_stage = report.then(|| crate::stage_profile::Stage::start("index_osm"));
    let area_boxes = area.map_or_else(Vec::new, InputArea::decimicro_boxes);
    // Held until pass 1 has read the relations.
    let slot = relations.map(|test| {
        FilterSlot::new(Arc::new(move |tags: &TagsRef<'_>| {
            is_area_relation(tags) || test(tags)
        }))
    });
    let mut options = PrepareOptions::new().worker_threads(workers);
    options = match &slot {
        None => options.keep_relations(read_stage_relation),
        Some(slot) => options.keep_relations(slot.test()),
    };
    if area.is_some() {
        // Every tagged node near the area; `Index::node_in_area` picks.
        options = options.keep_nodes_within(&area_boxes);
    }
    let prepared = prepare_ingest_index_with_options(
        pbf,
        IngestBuildProfile::DesktopFull,
        temp,
        options,
        |progress| {
            if report {
                control.set_done(progress.batches_read as u64);
            }
        },
        || control.is_cancelled() || cancelled(),
    )?;
    drop(slot);
    drop(prepare_phase);
    drop(index_stage);
    Ok(Indexed {
        prepared,
        node_store_dir,
        header,
        pass2_area_blobs,
        all_blobs,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn read_osm<P: Profile>(
    pbf: &Path,
    temp: &Path,
    workers: usize,
    pipeline: &mut Pipeline<P>,
    profile: &Arc<P>,
    control: &Control,
    area: Option<InputArea>,
    budget: Option<&crate::resources::Budget>,
    own: Option<Share>,
    global_memberships: Option<GlobalOrder>,
    progress: &mut dyn FnMut(&str),
    warnings: &mut Vec<String>,
) -> Result<Option<PbfFileHeader>, String> {
    let relations = profile.relations();
    let indexed = index_osm(
        pbf,
        temp,
        workers,
        control,
        area.as_ref(),
        relations,
        true,
        &|| false,
    )?;
    render_osm(
        pbf,
        indexed,
        workers,
        pipeline,
        profile,
        control,
        area,
        budget,
        own,
        global_memberships,
        progress,
        &mut || {},
        warnings,
    )
}

/// Pass 2 of [`read_osm`] and the relations, rendered into `pipeline` from
/// the index pass 1 built. `on_tail` runs once pass 2 has read the last
/// block, while the workers finish its ways and render the relations.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_osm<P: Profile>(
    pbf: &Path,
    indexed: Indexed,
    workers: usize,
    pipeline: &mut Pipeline<P>,
    profile: &Arc<P>,
    control: &Control,
    area: Option<InputArea>,
    budget: Option<&crate::resources::Budget>,
    own: Option<Share>,
    global_memberships: Option<GlobalOrder>,
    progress: &mut dyn FnMut(&str),
    on_tail: &mut dyn FnMut(),
    warnings: &mut Vec<String>,
) -> Result<Option<PbfFileHeader>, String> {
    let Indexed {
        mut prepared,
        node_store_dir,
        header,
        pass2_area_blobs,
        all_blobs,
    } = indexed;
    let mut node_batches = 0.0;
    let area_boxes = area
        .as_ref()
        .map_or_else(Vec::new, InputArea::decimicro_boxes);
    // Pass 1 has built what the read stage keeps; the sort gets what the
    // budget leaves beside it and what pass 2 is still expected to add.
    if let Some(sort) = budget.and_then(crate::resources::Budget::sort_after_index) {
        pipeline.resize_sort_memory(sort);
    }
    let area_nodes = std::mem::take(&mut prepared.tagged_nodes);
    let message = "Reading OSM and preparing vector tiles";
    progress(message);
    control.stage(CompileStage::ReadOsm, message)?;
    control.set_total(STAGE_UNITS);
    let _pass2_phase = crate::profiling::Phase::start("omt_pass2_and_relations");
    let ways_stage = crate::stage_profile::Stage::start("ways");
    let relations = prepared
        .supported_relations
        .iter()
        .enumerate()
        .map(|(index, r)| (r.relation_id, index))
        .collect::<HashMap<_, _>>();
    let profile_memberships = match profile.relations() {
        None => {
            let in_source_order = prepared
                .relation_input_order
                .iter()
                .filter_map(|id| relations.get(id).copied())
                .map(|index| (index, &prepared.supported_relations[index]));
            let mut index = ProfileMembershipIndex::new(in_source_order, profile_relation_eligible);
            index.global = global_memberships;
            index
        }
        Some(test) => {
            // By ID, so that the order is the same whichever part of an
            // extract is read.
            let mut by_id = prepared
                .supported_relations
                .iter()
                .enumerate()
                .collect::<Vec<_>>();
            by_id.sort_by_key(|(_, relation)| relation.relation_id);
            let mut index = ProfileMembershipIndex::new(by_id, |r| test(&r.tags));
            index.global = Some(GlobalOrder::AsListed);
            index
        }
    };
    let mut boundary_relations = relations
        .iter()
        .filter(|&(_, &r)| {
            prepared.supported_relations[r]
                .tags
                .get("type")
                .is_some_and(|t| t == "boundary")
        })
        .map(|(&id, _)| id)
        .collect::<Vec<_>>();
    boundary_relations.sort_unstable();
    let index = Arc::new(Index {
        prepared,
        boundary_relations,
        profile_memberships,
        junction_classes: Mutex::new(HashMap::new()),
        member_ways: MemberWayCollector::new(area.is_some()),
        missing_ways: AtomicUsize::new(0),
        missing_relations: AtomicUsize::new(0),
        skipped_ways: AtomicUsize::new(0),
        skipped_node_references: AtomicUsize::new(0),
        outside_ways: AtomicUsize::new(0),
        area_boxes,
        area,
        own,
        foreign: AtomicUsize::new(0),
    });
    let mut sink = SourceSink {
        pipeline: &mut *pipeline,
        index: index.clone(),
        profile: profile.clone(),
        jobs: 0,
        junctions: HashMap::new(),
        junction_ids: Arc::new(HashSet::new()),
    };
    // The relations come from pass 1; pass 2 would decode them all again
    // for nothing. The render workers are slower than the decode workers, so
    // pass 2's queue of decoded blocks stays full: two blocks per worker,
    // rather than 16 whatever the count, hold fewer of them.
    let mut options = Pass2Options::new()
        .worker_threads(workers)
        .skip_relations()
        .queue_capacity((2 * workers).min(PASS2_QUEUE_BLOCKS));
    if index.area.is_some() {
        // The nodes came from pass 1, in file order as pass 2 would hand them.
        for nodes in area_nodes.chunks(AREA_NODES_PER_BATCH) {
            sink.on_node_batch(NodeBatch {
                nodes: nodes.to_vec(),
                estimated_bytes: 0,
            })?;
        }
        node_batches = all_blobs - pass2_area_blobs;
        let filter = index.clone();
        options = options
            .skip_nodes()
            .keep_ways_where(Arc::new(move |way| !filter.outside_area(way)));
    }
    drop(area_nodes);
    let ways_phase = crate::profiling::Phase::start("omt_pass2_ways");
    run_pass2_with_options(
        pbf,
        IngestBuildProfile::DesktopFull,
        options,
        &mut sink,
        |report| {
            let share = match report.stage {
                IngestStage::IngestPass2Nodes => {
                    node_batches = report.batches_read as f64;
                    NODES_SHARE * node_batches / all_blobs
                }
                IngestStage::IngestPass2Ways => {
                    let way_blobs = (all_blobs - node_batches).max(1.0);
                    NODES_SHARE + (1.0 - NODES_SHARE) * report.batches_read as f64 / way_blobs
                }
                _ => return,
            };
            control.set_done((share.min(1.0) * PASS2_SHARE as f64) as u64);
        },
        || control.is_cancelled(),
    )?;
    control.set_done(PASS2_SHARE);
    on_tail();
    sink.finish()?;
    drop(sink);
    drop(ways_phase);
    drop(ways_stage);
    let _relations_phase = crate::profiling::Phase::start("omt_relations");
    let _relations_stage = crate::stage_profile::Stage::start("relations");
    let first = pipeline.processed();
    pipeline.sync_with(|done, sent| {
        let share = (done - first) as f64 / (sent - first).max(1) as f64;
        control.set_done(PASS2_SHARE + (share * (STAGE_UNITS - PASS2_SHARE) as f64) as u64);
    })?;
    #[cfg(feature = "benchmark-profiling")]
    eprintln!(
        "{}",
        serde_json::json!({"benchmark_counts":"omt_early_way_filter",
        "skipped_ways":index.skipped_ways.load(Ordering::Relaxed),
        "outside_ways":index.outside_ways.load(Ordering::Relaxed),
        "skipped_node_references":index.skipped_node_references.load(Ordering::Relaxed)})
    );
    if matches!(index.own, Some(Share::Shard(_))) {
        eprintln!(
            "{}",
            serde_json::json!({"shard_foreign_sources": index.foreign.load(Ordering::Relaxed)})
        );
    }
    let incomplete = Incomplete {
        ways: index.missing_ways.load(Ordering::Relaxed),
        relations: index.missing_relations.load(Ordering::Relaxed),
    };
    match &index.own {
        Some(Share::Part(own)) => {
            let mut all = lock(&own.incomplete);
            all.ways += incomplete.ways;
            all.relations += incomplete.relations;
        }
        _ => warnings.extend(incomplete.warning()),
    }
    // Every job has finished, so this was the last reference: the node store
    // goes now, not when the compile ends. It is the extract's biggest scratch
    // file (about 2× the extract) and nothing after this stage reads it.
    drop(index);
    drop(node_store_dir);
    Ok(header)
}

/// Experiment (spatial sharding): the sorted way IDs of every profile
/// membership in `pbf`, which need hold only the input's relations.
pub(crate) fn global_membership_keys(pbf: &Path, temp: &Path) -> Result<Vec<i64>, String> {
    let prepared = prepare_ingest_index_with_options(
        pbf,
        IngestBuildProfile::DesktopFull,
        temp,
        PrepareOptions::new().keep_relations(|tags| profile_relation_tags_eligible(tags)),
        |_| {},
        || false,
    )?;
    Ok(ProfileMembershipIndex::keys(
        prepared.supported_relations.iter(),
    ))
}

/// Where Java's binary search over the sorted `keys` of
/// [`global_membership_keys`] lands among each way's memberships, for the
/// ways with several.
pub(crate) fn route_order(keys: &[i64]) -> crate::split_extract::RouteOrder {
    let mut hits = Vec::new();
    let mut lower = 0;
    for run in keys.chunk_by(|a, b| a == b) {
        let upper = lower + run.len();
        if run.len() > 1
            && let Some(hit) = java_duplicate_key_hit(keys.len(), lower, upper)
        {
            let hit = u32::try_from(hit - lower).expect("a way's memberships fit u32");
            hits.push((run[0], hit));
        }
        lower = upper;
    }
    crate::split_extract::RouteOrder::new(hits)
}

/// The directory under the scratch directory where `osm_pbf_ingest` keeps a
/// disk node store (`DiskSortedNodeStore::new`). Extracts over 32 MiB get one.
const NODE_STORE_DIR: &str = "node_store";

/// Deletes the disk node store when dropped, on success, error or cancel.
struct NodeStoreDir(std::path::PathBuf);

impl Drop for NodeStoreDir {
    fn drop(&mut self) {
        // Best effort: a store still mapped elsewhere (only on an error path,
        // and only on Windows) stays until the scratch directory is removed.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Pass 2 callbacks run on the calling thread. They only forward batches to the
/// render workers, apart from the motorway junction nodes: ways need to know
/// which nodes are junctions, and junctions are emitted after all ways.
struct SourceSink<'a, P: Profile> {
    pipeline: &'a mut Pipeline<P>,
    index: Arc<Index>,
    profile: Arc<P>,
    jobs: u64,
    junctions: HashMap<i64, Source>,
    junction_ids: Arc<HashSet<i64>>,
}
impl<P: Profile> SourceSink<'_, P> {
    /// Queues `task` as job number `job`. Jobs are numbered in serial order.
    fn submit(&mut self, job: u64, task: Task) -> Result<(), String> {
        self.pipeline.submit(Job {
            index: self.index.clone(),
            profile: self.profile.clone(),
            ordinal: job << JOB_SHIFT,
            task,
        })
    }

    fn submit_next(&mut self, task: Task) -> Result<(), String> {
        self.jobs += 1;
        self.submit(self.jobs, task)
    }

    /// Waits for pass 2 to finish, then queues the junctions and relations,
    /// which need what the ways collected.
    fn finish(&mut self) -> Result<(), String> {
        self.pipeline.sync()?;
        let mut junctions = self.junctions.drain().collect::<Vec<_>>();
        junctions.sort_by_key(|(id, _)| *id);
        let classes = std::mem::take(&mut *lock(&self.index.junction_classes));
        let junctions = junctions
            .into_iter()
            .map(|(id, mut source)| {
                if let Some((_, highway)) = classes.get(&id) {
                    source
                        .tags
                        .insert("_junction_highway".into(), highway.clone());
                }
                source
            })
            .collect::<Vec<_>>();
        if !junctions.is_empty() {
            self.submit_next(Task::Sources(junctions))?;
        }
        let member_ways = Arc::new(self.index.member_ways.take());
        // Jobs are numbered in relation order but queued heaviest first, so a
        // huge relation does not start last and leave the other workers idle.
        let mut runs = Vec::new();
        let (mut first, mut weight) = (0, 0);
        let relations = &self.index.prepared.supported_relations;
        for (position, relation) in relations.iter().enumerate() {
            weight += relation.members.len() + 1;
            if weight >= MEMBERS_PER_RELATION_JOB || position + 1 == relations.len() {
                runs.push((first, position + 1, weight));
                (first, weight) = (position + 1, 0);
            }
        }
        let first_job = self.jobs + 1;
        self.jobs += runs.len() as u64;
        let mut order = (0..runs.len()).collect::<Vec<_>>();
        order.sort_by_key(|&run| std::cmp::Reverse(runs[run].2));
        for run in order {
            let (first, end, _) = runs[run];
            self.submit(
                first_job + run as u64,
                Task::Relations(first, end, member_ways.clone()),
            )?;
        }
        Ok(())
    }
}
impl<P: Profile> Pass2Sink for SourceSink<'_, P> {
    fn on_relation_batch(&mut self, _: RelationBatch) -> Result<(), String> {
        Ok(())
    }
    fn on_node_batch(&mut self, batch: NodeBatch) -> Result<(), String> {
        for n in &batch.nodes {
            if is_junction(&n.tags) && self.index.node_in_area(n) {
                let source = node_source(n.clone())?;
                Arc::make_mut(&mut self.junction_ids).insert(n.node_id);
                self.junctions.insert(n.node_id, source);
            }
        }
        self.submit_next(Task::Nodes(batch))
    }
    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        let junctions = self.junction_ids.clone();
        self.submit_next(Task::Ways(batch, junctions))
    }
}

fn is_junction(tags: &NodeTags) -> bool {
    tags.get("highway") == Some("motorway_junction")
}

fn node_source(n: NormalizedNode) -> Result<Source, String> {
    Ok(Source {
        id: encoded_id(n.node_id, SourceKind::Node)?,
        osm_id: n.node_id,
        kind: SourceKind::Node,
        source_layer: "osm".into(),
        tags: tags(n.tags),
        geometry: Geometry::Point(Point::new(n.lng, n.lat)),
        relations: vec![],
    })
}

impl<P> Job<P> {
    /// Assembles the job's sources in serial emission order. `emit` receives
    /// each source with its ordinal.
    pub fn run(
        self,
        emit: &mut dyn FnMut(u64, Source) -> Result<(), String>,
    ) -> Result<(), String> {
        let base = self.ordinal;
        match self.task {
            Task::Nodes(batch) => {
                for (position, n) in batch.nodes.into_iter().enumerate() {
                    // Junction nodes are emitted by `SourceSink::finish`.
                    if n.tags.is_empty() || is_junction(&n.tags) || !self.index.node_in_area(&n) {
                        continue;
                    }
                    let _ = position;
                    if !self.index.owns(n.lat, n.lng) {
                        continue;
                    }
                    emit(node_ordinal(n.node_id), node_source(n)?)?;
                }
                Ok(())
            }
            Task::Ways(batch, junctions) => self.index.ways(base, batch, &junctions, emit),
            Task::Sources(sources) => {
                let _ = base;
                for source in sources {
                    if let Geometry::Point(p) = &source.geometry
                        && !self.index.owns(p.y(), p.x())
                    {
                        continue;
                    }
                    emit(junction_ordinal(source.osm_id), source)?;
                }
                Ok(())
            }
            Task::Relations(first, end, member_ways) => {
                let relations = &self.index.prepared.supported_relations[first..end];
                for relation in relations {
                    if !self.index.owns_relation(relation, &member_ways) {
                        continue;
                    }
                    if let Some(source) = self.index.relation(relation, &member_ways)? {
                        emit(relation_ordinal(relation.relation_id), source)?;
                    }
                }
                Ok(())
            }
        }
    }
}

impl Index {
    /// Whether this read renders a node here, or for a shard, any object
    /// anchored here.
    fn owns(&self, lat: f64, lng: f64) -> bool {
        self.tally(match &self.own {
            None => true,
            Some(Share::Shard(own)) => own.owns(lat, lng),
            Some(Share::Part(own)) => own.owns_node(lat, lng),
        })
    }

    /// Whether this read renders a way.
    fn owns_way(&self, coords: &[Coord<f64>]) -> bool {
        match &self.own {
            Some(Share::Part(own)) => self.tally(own.owns_way(coords)),
            _ => self.owns(coords[0].y, coords[0].x),
        }
    }

    fn tally(&self, owned: bool) -> bool {
        if !owned {
            self.foreign.fetch_add(1, Ordering::Relaxed);
        }
        owned
    }

    /// Whether this read renders `relation`. A part renders what no file read
    /// before it did. A shard goes by the first node of the relation's first
    /// member way this read holds: a shard extract holds area relations
    /// complete, so every shard that holds one finds the same anchor.
    fn owns_relation(&self, relation: &NormalizedRelation, member_ways: &MemberWays) -> bool {
        let own = match &self.own {
            None => return true,
            Some(Share::Part(own)) => {
                return self.relation_way_ids(relation).is_some_and(|way_ids| {
                    self.relation_in_area(&way_ids, member_ways)
                        && self.tally(lock(&own.relations).insert(relation.relation_id))
                });
            }
            Some(Share::Shard(own)) => own,
        };
        let area = relation
            .tags
            .get("type")
            .is_some_and(|t| t == "multipolygon" || t == "boundary");
        if own.polygon.is_some() && area {
            let id = relation.relation_id;
            let complete = relation
                .members
                .iter()
                .filter(|m| m.member_type == RelationMemberType::Way)
                .all(|m| member_ways.contains(m.member_id));
            if !complete {
                own.deferred.lock().expect("deferred").insert(id);
                return false;
            }
            return own.rendered.lock().expect("rendered").insert(id);
        }
        let mut nodes = self.prepared.node_store.cursor();
        let anchor = relation
            .members
            .iter()
            .filter(|m| m.member_type == RelationMemberType::Way)
            .filter_map(|m| member_ways.first_node(m.member_id))
            .find_map(|id| nodes.get(id));
        match anchor {
            Some((lat, lng)) => self.owns(lat, lng),
            // Not an area this read can assemble; `relation` skips it.
            None => true,
        }
    }

    /// Whether some relation in `parents` is a boundary, whose rings then
    /// need the way.
    fn has_boundary_parent(&self, parents: &[i64]) -> bool {
        parents
            .iter()
            .any(|id| self.boundary_relations.binary_search(id).is_ok())
    }

    /// In an area-only compile, whether pass 2 can drop `way` before it
    /// reaches `ways`: no relation needs it, and the node store places all
    /// its nodes outside the area, so no source and no junction inside the
    /// area comes from it. Ways that `ways` skips anyway stay, for its tally.
    fn outside_area(&self, way: &WayRef<'_>) -> bool {
        let Some(area) = &self.area else {
            return false;
        };
        let polygon_member = self
            .prepared
            .multipolygon_way_ids
            .contains(way.way_id as u64);
        let parents = self.prepared.way_relation_memberships.get(way.way_id);
        if skip_way_geometry(way.tags.is_empty(), parents.is_empty(), polygon_member)
            || polygon_member
            || self.has_boundary_parent(parents)
            || self.may_touch_area(area, way.node_ids)
        {
            return false;
        }
        self.outside_ways.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Whether the way may reach the area: false only when the boxes of the
    /// node store's blocks place the nodes it holds outside, or when the
    /// store holds every node and their extent misses the area, the test
    /// `ways` applies. A way with a node the store lacks stays, so that
    /// `ways` counts it as missing just as a full read does.
    fn may_touch_area(&self, area: &InputArea, node_ids: &[i64]) -> bool {
        let store = &self.prepared.node_store;
        if !store.may_touch(node_ids, &self.area_boxes) {
            return false;
        }
        // The block boxes are loose in an extract, whose consecutive node IDs
        // are scattered over the region: for a city they let through about a
        // third of a region's ways. Looking the nodes up costs little next to
        // turning those ways into sources only for `ways` to drop them.
        let mut nodes = store.cursor();
        let mut extent = Extent::EMPTY;
        for &id in node_ids {
            let Some((lat, lng)) = nodes.get(id) else {
                return true;
            };
            if area.contains(lat, lng) {
                return true;
            }
            extent.add(lat, lng);
        }
        area.intersects(&extent)
    }

    fn node_in_area(&self, node: &NormalizedNode) -> bool {
        self.area
            .as_ref()
            .is_none_or(|area| area.contains(node.lat, node.lng))
    }

    /// Whether the bounding box of the member ways found touches the area.
    /// Without an area, every relation does.
    fn relation_in_area(&self, way_ids: &[i64], member_ways: &MemberWays) -> bool {
        let Some(area) = &self.area else {
            return true;
        };
        let mut extent = Extent::EMPTY;
        for member in way_ids.iter().filter_map(|&id| member_ways.extent(id)) {
            extent.extend(member);
        }
        area.intersects(&extent)
    }

    fn memberships(&self, id: i64, hint: &mut (usize, i64)) -> Vec<Tags> {
        self.profile_memberships
            .get(id, hint)
            .iter()
            .map(|membership| {
                let relation = &self.prepared.supported_relations[membership.relation as usize];
                let id = relation.relation_id.to_string();
                let role = relation.members[membership.member as usize].role;
                // The relation's tags, with these two set.
                let mut pairs = vec![("_id", id.as_str()), ("_role", role.as_str())];
                pairs.extend(
                    (relation.tags.iter()).filter(|(key, _)| !matches!(*key, "_id" | "_role")),
                );
                pairs.sort_unstable_by_key(|&(key, _)| key);
                Tags::from_sorted(pairs.iter().copied())
            })
            .collect()
    }

    /// One way's sources are `base + 2 * position + view`.
    fn ways(
        &self,
        base: u64,
        batch: WayBatch,
        junctions: &HashSet<i64>,
        emit: &mut dyn FnMut(u64, Source) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut classes = Vec::new();
        let mut members = Vec::new();
        let (mut missing, mut skipped, mut skipped_nodes) = (0, 0, 0);
        let _ = base;
        // The nodes of every way that needs its geometry are looked up at
        // once, which lets the store fetch blocks ahead of the lookups.
        let mut node_ids = Vec::new();
        // A block's ways come in ID order, which both lookups follow.
        let mut polygon_members = SortedProbe::new(&self.prepared.multipolygon_way_ids);
        let mut way_parents = self.prepared.way_relation_memberships.cursor();
        let mut membership_hint = (0, i64::MIN);
        let wanted = batch
            .ways
            .iter()
            .map(|way| {
                let polygon_member = polygon_members.contains(way.way_id as u64);
                let parents = way_parents.get(way.way_id);
                // Unlike member ways, these cannot affect rings or junction
                // state. Missing-node diagnostics intentionally cover only
                // relevant ways.
                if skip_way_geometry(way.tags.is_empty(), parents.is_empty(), polygon_member) {
                    return None;
                }
                let start = node_ids.len();
                node_ids.extend_from_slice(&way.node_ids);
                Some((polygon_member, parents, start))
            })
            .collect::<Vec<_>>();
        let mut locations = Vec::new();
        self.prepared.node_store.get_many(&node_ids, &mut locations);
        drop(node_ids);
        for (mut way, wanted) in batch.ways.into_iter().zip(wanted) {
            let ordinal = way_ordinal(way.way_id);
            let Some((polygon_member, parents, start)) = wanted else {
                skipped += 1;
                skipped_nodes += way.node_ids.len();
                continue;
            };
            let member = polygon_member || self.has_boundary_parent(parents);
            let located = &locations[start..start + way.node_ids.len()];
            let Some(coords) = way_coordinates(located) else {
                missing += 1;
                continue;
            };
            if coords.len() < 2 {
                continue;
            }
            let highway = way.tags.get("highway").unwrap_or("");
            let rank = junction_highway_rank(highway);
            if rank > 0 {
                for id in &way.node_ids {
                    if junctions.contains(id) {
                        classes.push((*id, rank, highway.to_string()));
                    }
                }
            }
            let extent = (member || self.area.is_some()).then(|| Extent::of(&coords));
            if member {
                // The relations below need the node IDs, the way nothing more.
                let extent = match self.area {
                    Some(_) => extent.unwrap_or(Extent::EMPTY),
                    None => Extent::EMPTY,
                };
                members.push((
                    way.way_id,
                    ordinal,
                    std::mem::take(&mut way.node_ids),
                    extent,
                ));
            }
            if way.tags.is_empty() && parents.is_empty() {
                continue;
            }
            // Outside the area the way still serves its relations above.
            if let Some(area) = &self.area
                && !area.intersects(&extent.unwrap_or(Extent::EMPTY))
            {
                continue;
            }
            if !self.owns_way(&coords) {
                continue;
            }
            let source = Source {
                id: encoded_id(way.way_id, SourceKind::Way)?,
                osm_id: way.way_id,
                kind: SourceKind::Way,
                source_layer: "osm".into(),
                tags: tags(way.tags),
                geometry: Geometry::LineString(LineString::new(coords)),
                relations: self.memberships(way.way_id, &mut membership_hint),
            };
            for (view, source) in way_views(source, way.is_closed).into_iter().enumerate() {
                if let Some(source) = source {
                    emit(ordinal + view as u64, source)?;
                }
            }
        }
        self.missing_ways.fetch_add(missing, Ordering::Relaxed);
        self.skipped_ways.fetch_add(skipped, Ordering::Relaxed);
        self.skipped_node_references
            .fetch_add(skipped_nodes, Ordering::Relaxed);
        if !classes.is_empty() {
            // A junction's class is its highest-ranked highway; equal ranks are
            // the same highway value, so arrival order cannot matter.
            let mut all = lock(&self.junction_classes);
            for (id, rank, highway) in classes {
                let value = all.entry(id).or_insert((0, String::new()));
                if rank > value.0 {
                    *value = (rank, highway);
                }
            }
        }
        if !members.is_empty() {
            self.member_ways.add(members);
        }
        Ok(())
    }

    /// An area relation's member ways, in member order; `None` for another
    /// relation or one without ways.
    fn relation_way_ids(&self, relation: &NormalizedRelation) -> Option<Vec<i64>> {
        if !is_area_relation(&relation.tags) {
            return None;
        }
        let way_ids = relation
            .members
            .iter()
            .filter(|m| m.member_type == RelationMemberType::Way)
            .map(|m| m.member_id)
            .collect::<Vec<_>>();
        (!way_ids.is_empty()).then_some(way_ids)
    }

    /// Joins and nests the relation's member rings, if it is an area relation.
    fn relation(
        &self,
        relation: &NormalizedRelation,
        member_ways: &MemberWays,
    ) -> Result<Option<Source>, String> {
        let Some(way_ids) = self
            .relation_way_ids(relation)
            .filter(|way_ids| self.relation_in_area(way_ids, member_ways))
        else {
            return Ok(None);
        };
        let Some(geometry) = assemble_area(
            way_ids,
            |id| member_ways.nodes(id),
            &self.prepared.node_store,
        ) else {
            self.missing_relations.fetch_add(1, Ordering::Relaxed);
            return Ok(None);
        };
        Ok(Some(Source {
            id: encoded_id(relation.relation_id, SourceKind::Relation)?,
            osm_id: relation.relation_id,
            kind: SourceKind::Relation,
            source_layer: "osm".into(),
            tags: tags(relation.tags.clone()),
            geometry,
            relations: vec![],
        }))
    }
}

/// The area of a multipolygon or boundary relation whose member ways, in
/// member order, are `way_ids`: their rings joined by node identity, closed
/// when their ends lie within 10 cm, and nested by containment, as
/// Planetiler's OsmMultipolygon does. `way_nodes` gives a member way's node
/// IDs, `None` for a way the extract lacks; a ring with a node the store
/// lacks fails the relation. `None` when no ring could be assembled.
/// Shared with `osm_layers`.
pub(crate) fn assemble_area(
    way_ids: Vec<i64>,
    way_nodes: impl Fn(i64) -> Option<Vec<i64>>,
    store: &osm_pbf_ingest::node_store::NodeLocationStore,
) -> Option<Geometry<f64>> {
    let segments = relation_segments_in_order(way_ids, way_nodes);
    let rings = connect_ring_candidates(segments, true)?;
    let mut polygons = Vec::new();
    let mut located = Vec::new();
    for mut ring in rings {
        if ring.first() != ring.last() {
            let mut nodes = store.cursor();
            if !try_close_ring(&mut ring, |id| nodes.get(id)) {
                continue;
            }
        }
        located.clear();
        store.get_many(&ring, &mut located);
        let coords = way_coordinates(&located)?;
        let p = Polygon::new(LineString::new(coords), vec![]);
        if p.unsigned_area() > 0.0 {
            polygons.push(p);
        }
    }
    (!polygons.is_empty()).then(|| nest_rings(polygons))
}

// OsmReader.computeWorldGeometry walks relation.members() in PBF order and
// keeps only the first occurrence of each way. Join orientation depends on it.
fn relation_segments_in_order(
    ids: Vec<i64>,
    nodes: impl Fn(i64) -> Option<Vec<i64>>,
) -> Vec<Vec<i64>> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(*id))
        .filter_map(nodes)
        .collect()
}

// Pinned Planetiler OsmMultipolygon.connectPolygonSegments (Apache-2.0):
// endpoint entries reference shared mutable chains, preserving traversal/start.
#[cfg(test)]
fn connect_rings(segments: Vec<Vec<i64>>) -> Option<Vec<Vec<i64>>> {
    connect_ring_candidates(segments, false)
}

fn connect_ring_candidates(segments: Vec<Vec<i64>>, include_open: bool) -> Option<Vec<Vec<i64>>> {
    use std::{cell::RefCell, rc::Rc};
    type Chain = Rc<RefCell<Vec<i64>>>;
    let mut endpoints = BTreeMap::<i64, Chain>::new();
    let mut complete = Vec::new();
    for ids in segments {
        if ids.len() <= 1 {
            continue;
        }
        let first = ids[0];
        let last = *ids.last()?;
        if first == last {
            if ids.len() >= 4 {
                complete.push(ids);
            }
            continue;
        }
        if let Some(chain) = endpoints.remove(&first) {
            {
                let mut matched = chain.borrow_mut();
                if matched[0] == first {
                    matched.reverse();
                }
                matched.extend_from_slice(&ids[1..]);
            }
            let next = endpoints
                .get(&last)
                .filter(|next| !Rc::ptr_eq(next, &chain))
                .cloned();
            if let Some(next) = next {
                endpoints.remove(&last);
                // Distinct shared identities: borrow next while mutating match,
                // copying nodes as Java does, without retaining an obsolete arena.
                let end = {
                    let tail = next.borrow();
                    let mut matched = chain.borrow_mut();
                    if tail[0] == last {
                        matched.extend_from_slice(&tail[1..]);
                    } else {
                        matched.extend(tail.iter().rev().skip(1).copied());
                    }
                    *matched.last()?
                };
                endpoints.insert(end, chain);
            } else {
                endpoints.insert(last, chain);
            }
        } else if let Some(chain) = endpoints.remove(&last) {
            {
                let mut matched = chain.borrow_mut();
                if matched[0] == last {
                    let mut joined = ids[..ids.len() - 1].to_vec();
                    joined.append(&mut matched);
                    *matched = joined;
                } else {
                    matched.extend(ids.iter().rev().skip(1).copied());
                }
            }
            endpoints.insert(first, chain);
        } else {
            let chain = Rc::new(RefCell::new(ids));
            endpoints.insert(first, Rc::clone(&chain));
            endpoints.insert(last, chain);
        }
    }
    // Sorted endpoint traversal preserves reference order and alias behavior.
    // Planetiler forwards one copy of each open chain (at its first endpoint)
    // to getClosedRings, which may close it using the packed World positions.
    for (endpoint, chain) in endpoints {
        let ring = chain.borrow();
        if ring.len() >= 4
            && (ring.first() == ring.last() || (include_open && ring.first() == Some(&endpoint)))
        {
            complete.push(ring.clone());
        }
    }
    (!complete.is_empty()).then_some(complete)
}

fn try_close_ring(ring: &mut [i64], mut coordinate: impl FnMut(i64) -> Option<(f64, f64)>) -> bool {
    // Pinned OsmMultipolygon.tryClose compares decoded packed World coordinates
    // at a 10-cm threshold and replaces, rather than appends, the final ID.
    const MIN_GAP: f64 = 0.1 / super::types::EARTH_CIRCUMFERENCE;
    let Some((&first, &last)) = ring.first().zip(ring.last()) else {
        return false;
    };
    let Some((first_lat, first_lng)) = coordinate(first) else {
        return false;
    };
    let Some((last_lat, last_lng)) = coordinate(last) else {
        return false;
    };
    let project = |lat, lng| {
        let Geometry::Point(point) =
            super::interior_point::projected_osm(&Geometry::Point(Point::new(lng, lat)))
        else {
            unreachable!("projecting a point preserves its geometry type")
        };
        point
    };
    let first_coord = project(first_lat, first_lng);
    let last_coord = project(last_lat, last_lng);
    let dx = first_coord.x() - last_coord.x();
    let dy = first_coord.y() - last_coord.y();
    if (dx * dx + dy * dy).sqrt() <= MIN_GAP {
        *ring.last_mut().expect("nonempty ring") = first;
        true
    } else {
        false
    }
}

fn ring_contains(
    outer: &Polygon<f64>,
    inner: &Polygon<f64>,
    inner_bounds: &Rect<f64>,
    inner_area: f64,
) -> bool {
    let Some(vertex) = inner.exterior().0.first().filter(|_| inner_area > 0.0) else {
        return outer.contains(inner);
    };
    let near = outer
        .exterior()
        .lines()
        .filter(|edge| line_meets_rect(edge, inner_bounds))
        .collect::<Vec<_>>();
    if near.is_empty() || boundaries_apart(&near, inner) {
        outer.coordinate_position(vertex) == CoordPos::Inside
    } else {
        outer.contains(inner)
    }
}

fn line_meets_rect(edge: &Line<f64>, rect: &Rect<f64>) -> bool {
    edge.start.x.min(edge.end.x) <= rect.max().x
        && edge.start.x.max(edge.end.x) >= rect.min().x
        && edge.start.y.min(edge.end.y) <= rect.max().y
        && edge.start.y.max(edge.end.y) >= rect.min().y
}

/// The most pairs of outer edges and inner points or edges that
/// `boundaries_apart` checks before leaving the pair to `contains`.
const APART_CHECKS: usize = 1 << 20;

/// Whether no edge of `near`, the outer edges that reach the inner ring's
/// box, meets the inner ring's boundary or lies inside it. Then the boundaries
/// share no point and neither reaches into the other's ring, so relate labels
/// the inner ring by one of its vertices, as for rings whose boxes are apart,
/// and `contains` is that vertex's position. False when unsure.
fn boundaries_apart(near: &[Line<f64>], inner: &Polygon<f64>) -> bool {
    let points = inner.exterior().0.len();
    if near.len().saturating_mul(points) > APART_CHECKS {
        return false;
    }
    let inner_edges = inner.exterior().lines().collect::<Vec<_>>();
    near.iter().all(|edge| {
        let bounds = edge.bounding_rect();
        inner.coordinate_position(&edge.start) == CoordPos::Outside
            && inner_edges
                .iter()
                .all(|other| !line_meets_rect(other, &bounds) || !other.intersects(edge))
    })
}

fn nest_rings(rings: Vec<Polygon<f64>>) -> Geometry<f64> {
    // Planetiler groups complete projected rings, not a ring's first vertex.
    // A hole may begin on its shell boundary while its interior is contained.
    let mut rings = rings
        .into_iter()
        .map(|ring| {
            let Geometry::Polygon(projected) =
                super::interior_point::projected_osm(&Geometry::Polygon(ring.clone()))
            else {
                unreachable!("projecting a polygon preserves its geometry type")
            };
            (projected.unsigned_area(), ring, projected)
        })
        .collect::<Vec<_>>();
    rings.sort_by(|a, b| b.0.total_cmp(&a.0));
    let areas = rings.iter().map(|ring| ring.0).collect::<Vec<_>>();
    let (rings, projected): (Vec<_>, Vec<_>) = rings
        .into_iter()
        .map(|(_, ring, projected)| (ring, projected))
        .unzip();
    // `contains` implies bounding-rect containment, so the rect test only skips
    // pairs that cannot nest. When no edge of the candidate parent touches the
    // child's rect, the child lies wholly inside or outside it and one vertex
    // decides; full `contains` (a relate over every parent edge) is for the rest.
    let bounds = projected
        .iter()
        .map(|polygon| polygon.bounding_rect().expect("rings are non-empty"))
        .collect::<Vec<_>>();
    let mut parents = vec![None; rings.len()];
    let mut depths = vec![0usize; rings.len()];
    let mut holes = vec![Vec::new(); rings.len()];
    for i in 1..rings.len() {
        for j in (0..i).rev() {
            let (outer, inner) = (&bounds[j], &bounds[i]);
            if outer.min().x <= inner.min().x
                && outer.min().y <= inner.min().y
                && outer.max().x >= inner.max().x
                && outer.max().y >= inner.max().y
                && ring_contains(&projected[j], &projected[i], inner, areas[i])
            {
                parents[i] = Some(j);
                depths[i] = depths[j] + 1;
                if depths[i] % 2 == 1 {
                    holes[j].push(i);
                }
                break;
            }
        }
    }
    let polygons = (0..rings.len())
        .filter(|i| depths[*i] % 2 == 0)
        .map(|i| {
            Polygon::new(
                rings[i].exterior().clone(),
                holes[i]
                    .iter()
                    .map(|j| rings[*j].exterior().clone())
                    .collect(),
            )
        })
        .collect::<Vec<_>>();
    if polygons.len() == 1 {
        Geometry::Polygon(polygons.into_iter().next().unwrap())
    } else {
        Geometry::MultiPolygon(MultiPolygon(polygons))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ring_contains_matches_geo_contains_on_random_rings() {
        use geo::{Area, BoundingRect, Contains};
        use geo_types::{LineString, Polygon};
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |range: i32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % range as u64) as i32
        };
        // Rings on a coarse grid touch, share edges and cross each other
        // often; some are self-intersecting. Adding 0.0 turns the -0.0 that
        // rounding leaves into 0.0: geo 0.34's relate panics ("found partial
        // label") on a ring whose last point differs from its first only in
        // the sign of a zero, which `Polygon::new` leaves unclosed. Projected
        // OSM coordinates are never -0.0.
        let ring = |next: &mut dyn FnMut(i32) -> i32| {
            let (cx, cy, r) = (next(12), next(12), 1 + next(8));
            let n = 3 + next(6) as usize;
            let mut points = (0..n)
                .map(|i| {
                    let a = i as f64 / n as f64 * std::f64::consts::TAU;
                    let radius = f64::from(r) * (0.5 + f64::from(next(3)) / 4.0);
                    (
                        (f64::from(cx) + radius * a.cos()).round() + 0.0,
                        (f64::from(cy) + radius * a.sin()).round() + 0.0,
                    )
                })
                .collect::<Vec<_>>();
            if next(5) == 0 {
                points.swap(0, 1);
            }
            Polygon::new(LineString::from(points), vec![])
        };
        let (mut checked, mut fast) = (0, 0);
        for _ in 0..20_000 {
            let outer = ring(&mut next);
            let inner = ring(&mut next);
            let area = inner.unsigned_area();
            let (Some(a), Some(b)) = (outer.bounding_rect(), inner.bounding_rect()) else {
                continue;
            };
            if area <= 0.0
                || !(a.min().x <= b.min().x
                    && a.min().y <= b.min().y
                    && a.max().x >= b.max().x
                    && a.max().y >= b.max().y)
            {
                continue;
            }
            checked += 1;
            let near = outer
                .exterior()
                .lines()
                .filter(|edge| super::line_meets_rect(edge, &b))
                .collect::<Vec<_>>();
            if !near.is_empty() && super::boundaries_apart(&near, &inner) {
                fast += 1;
            }
            assert_eq!(
                super::ring_contains(&outer, &inner, &b, area),
                outer.contains(&inner),
                "{outer:?} {inner:?}"
            );
        }
        assert!(checked > 1000 && fast > 100, "{checked} {fast}");
    }

    #[test]
    fn node_store_dir_deletes_the_disk_store_osm_pbf_ingest_writes() {
        use osm_pbf_ingest::node_store::{
            NodeLocationStoreBuilder, NodeStoreStrategy, NodeWorkerChunk,
        };
        let temp = tempfile::tempdir().unwrap();
        let guard = super::NodeStoreDir(temp.path().join(super::NODE_STORE_DIR));
        let builder = NodeLocationStoreBuilder::new(NodeStoreStrategy::Disk, temp.path()).unwrap();
        let mut chunk = NodeWorkerChunk::default();
        chunk.push(1, 50.06, 19.94);
        builder.push_chunk(chunk).unwrap();
        let store = builder.finish().unwrap();
        assert_eq!(
            store.get(1).map(|(lat, _)| (lat * 100.0).round()),
            Some(5006.0)
        );
        assert!(guard.0.is_dir(), "the store is where NODE_STORE_DIR says");
        drop(store);
        drop(guard);
        assert!(!temp.path().join(super::NODE_STORE_DIR).exists());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn relation_19960721_nests_boundary_touching_inner_rings_like_planetiler() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-landcover-relation-19960721.json"
        ))
        .unwrap();
        let polygons = fixture["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|member| {
                let coordinates = member["way"]["coordinates_lonlat"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|point| Coord {
                        x: point[0].as_f64().unwrap(),
                        y: point[1].as_f64().unwrap(),
                    })
                    .collect::<Vec<_>>();
                Polygon::new(LineString::new(coordinates), vec![])
            })
            .collect();
        let result = nest_rings(polygons);
        let Geometry::MultiPolygon(result) = result else {
            panic!("reference has two assembled components");
        };
        assert_eq!(result.0.len(), 2);
        assert_eq!(
            result
                .0
                .iter()
                .map(|polygon| polygon.interiors().len())
                .collect::<Vec<_>>(),
            vec![9, 0]
        );
    }

    #[test]
    fn tenczynski_relation19578700_matches_pbf_order_java_traversal() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-relation-19578700.json"
        ))
        .unwrap();
        let ids: Vec<i64> = serde_json::from_value(fixture["member_ids"].clone()).unwrap();
        let ways: HashMap<i64, Vec<i64>> = fixture["ways"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.parse().unwrap(),
                    serde_json::from_value(v["nodes"].clone()).unwrap(),
                )
            })
            .collect();
        let expected: Vec<i64> = serde_json::from_value(fixture["expected_outer"].clone()).unwrap();
        let rings =
            connect_rings(relation_segments_in_order(ids, |id| ways.get(&id).cloned())).unwrap();
        assert_eq!(rings, vec![expected]);
    }

    #[test]
    fn relation_member_sequence_preserves_first_occurrence_not_way_id_order() {
        let ways = HashMap::from([(30, vec![3, 4]), (10, vec![1, 2]), (20, vec![2, 3])]);
        assert_eq!(
            relation_segments_in_order(vec![30, 10, 30, 99, 20, 10], |id| ways.get(&id).cloned()),
            vec![vec![3, 4], vec![1, 2], vec![2, 3]]
        );
    }

    #[test]
    fn newly_closed_indexed_chain_can_be_absorbed_but_preclosed_member_survives() {
        // Pinned endpoint-map behavior retains a newly closed chain in the map:
        // later dangling edges can reopen it. Do not extract these rings early.
        assert!(connect_rings(vec![vec![1, 2], vec![2, 3], vec![3, 1], vec![1, 4]]).is_none());
        assert_eq!(
            connect_rings(vec![vec![1, 2, 3, 1], vec![1, 4]]).unwrap(),
            vec![vec![1, 2, 3, 1]]
        );
        // Degenerate duplicate/reversed edges must not panic or invent a ring.
        assert!(connect_rings(vec![vec![1, 2], vec![1, 2]]).is_none());
        assert!(connect_rings(vec![vec![1, 2], vec![2, 1]]).is_none());
        assert!(connect_rings(vec![vec![1, 1], vec![2, 2, 2]]).is_none());
    }
    #[test]
    fn dolinki_relation19549848_matches_pinned_outer_start_and_traversal() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-relation-19549848.json"
        ))
        .unwrap();
        let segments: Vec<Vec<i64>> = serde_json::from_value(fixture["segments"].clone()).unwrap();
        let expected: Vec<i64> = serde_json::from_value(fixture["expected_outer"].clone()).unwrap();
        let rings = connect_rings(segments).unwrap();
        assert_eq!(rings.len(), 2);
        let outer = rings.iter().find(|r| r.len() == 4155).unwrap();
        assert_eq!(*outer, expected);
        assert_eq!(rings[0].len(), 184); // already-closed inner member precedes joined outer
    }
    #[test]
    fn endpoint_join_reverses_existing_chain_and_bridges_incoming_segments() {
        assert_eq!(
            connect_rings(vec![vec![1, 2, 3], vec![1, 4], vec![4, 3]]).unwrap(),
            vec![vec![3, 2, 1, 4, 3]]
        );
        assert_eq!(
            connect_rings(vec![vec![1, 2], vec![4, 3], vec![2, 3], vec![4, 1]]).unwrap(),
            vec![vec![1, 2, 3, 4, 1]]
        );
        let closed = vec![8, 9, 10, 8];
        assert_eq!(
            connect_rings(vec![closed.clone(), closed.clone(), vec![11, 12]]).unwrap(),
            vec![closed.clone(), closed]
        );
        assert!(connect_rings(vec![vec![], vec![1], vec![2, 3, 4]]).is_none());
    }

    use super::*;
    #[test]
    fn relation_1356150_closes_equal_coordinate_outer_and_keeps_inner_hole() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-relation-1356150-near-close.json"
        ))
        .unwrap();
        let mut ways = HashMap::<i64, Vec<i64>>::new();
        let mut nodes = HashMap::<i64, (f64, f64)>::new();
        for way in fixture["ways"].as_array().unwrap() {
            let id = way["id"].as_i64().unwrap();
            let mut ids = Vec::new();
            for node in way["nodes"].as_array().unwrap() {
                let node_id = node["id"].as_i64().unwrap();
                ids.push(node_id);
                nodes.insert(
                    node_id,
                    (node["lat"].as_f64().unwrap(), node["lon"].as_f64().unwrap()),
                );
            }
            ways.insert(id, ids);
        }
        let outer = ways[&95319986].clone();
        assert_ne!(outer.first(), outer.last());
        assert_eq!(nodes[outer.first().unwrap()], nodes[outer.last().unwrap()]);
        let rings = connect_ring_candidates(
            relation_segments_in_order(vec![95319986, 93277587], |id| ways.get(&id).cloned()),
            true,
        )
        .unwrap();
        assert_eq!(rings.len(), 2);
        let mut polygons = Vec::new();
        for mut ring in rings {
            if ring.first() != ring.last() {
                assert!(try_close_ring(&mut ring, |id| nodes.get(&id).copied()));
            }
            let coordinates = ring
                .iter()
                .map(|id| {
                    let (lat, lng) = nodes[id];
                    Coord { x: lng, y: lat }
                })
                .collect();
            polygons.push(Polygon::new(LineString::new(coordinates), vec![]));
        }
        let Geometry::Polygon(polygon) = nest_rings(polygons) else {
            panic!("outer and inner should form one polygon")
        };
        assert_eq!(polygon.exterior().0.len(), 20);
        assert_eq!(polygon.interiors().len(), 1);
        assert_eq!(polygon.interiors()[0].0.len(), 11);
    }

    #[test]
    fn near_close_uses_packed_world_gap_and_does_not_join_distant_endpoints() {
        let mut exact = vec![1, 2, 3, 4];
        let positions = HashMap::from([
            (1, (50.0, 19.0)),
            (2, (50.0, 19.001)),
            (3, (50.001, 19.001)),
            (4, (50.0, 19.0)),
        ]);
        assert!(try_close_ring(&mut exact, |id| positions.get(&id).copied()));
        assert_eq!(exact, vec![1, 2, 3, 1]);
        let mut far = vec![1, 2, 3, 5];
        let far_positions = HashMap::from([(5, (50.0, 19.00001))]);
        assert!(!try_close_ring(&mut far, |id| {
            positions
                .get(&id)
                .copied()
                .or_else(|| far_positions.get(&id).copied())
        }));
        assert_eq!(far, vec![1, 2, 3, 5]);
        assert!(!try_close_ring(&mut far, |id| positions.get(&id).copied()));
        let candidates =
            connect_ring_candidates(vec![vec![1, 2, 3, 4], vec![6, 7, 8, 6]], true).unwrap();
        assert_eq!(candidates, vec![vec![6, 7, 8, 6], vec![1, 2, 3, 4]]);
        // At the equator two packed-world x units are about 7.5 cm; three
        // are about 11.2 cm. The pinned 10-cm threshold separates them.
        let longitude_unit = 360.0 / 1_073_741_824.0;
        let mut within = vec![1, 2, 3, 4];
        assert!(try_close_ring(&mut within, |id| {
            Some((0.0, if id == 4 { 2.1 * longitude_unit } else { 0.0 }))
        }));
        assert_eq!(within.last(), Some(&1));
        let mut outside = vec![1, 2, 3, 5];
        assert!(!try_close_ring(&mut outside, |id| {
            Some((0.0, if id == 5 { 3.1 * longitude_unit } else { 0.0 }))
        }));
        assert_eq!(outside.last(), Some(&5));
        assert!(connect_ring_candidates(vec![vec![1, 2, 3]], true).is_none());
    }
    #[test]
    fn profile_membership_index_matches_java_duplicate_lookup_order() {
        let relation = |relation_id, way_id, eligible| {
            let mut tags = NodeTags::default();
            if eligible {
                tags.insert("route", "hiking");
                tags.insert("network", "rwn");
            }
            NormalizedRelation {
                relation_id,
                tags,
                members: vec![osm_pbf_ingest::NormalizedRelationMember {
                    member_type: RelationMemberType::Way,
                    member_id: way_id,
                    role: Default::default(),
                }],
            }
        };
        let relations = [
            relation(1, 10, true),
            relation(2, 20, true),
            relation(3, 30, true),
            relation(4, 20, true),
            relation(5, 20, true),
            relation(6, 40, true),
            relation(7, 20, false),
        ];
        let index =
            ProfileMembershipIndex::new(relations.iter().enumerate(), profile_relation_eligible);
        assert_eq!(index.entries.len(), 6);
        assert_eq!(
            index
                .get(20, &mut (0, i64::MIN))
                .iter()
                .map(|entry| relations[entry.relation as usize].relation_id)
                .collect::<Vec<_>>(),
            [4, 5, 2]
        );
        assert!(index.get(99, &mut (0, i64::MIN)).is_empty());
        // Searching on from an earlier lookup, or after a later one, finds
        // the same memberships.
        let mut hint = (0, i64::MIN);
        for way in [10, 20, 20, 30, 40, 99, 20, 10, 40] {
            let on = index.get(way, &mut hint);
            let fresh = index.get(way, &mut (0, i64::MIN));
            assert_eq!(
                on.iter()
                    .map(|m| (m.relation, m.member))
                    .collect::<Vec<_>>(),
                fresh
                    .iter()
                    .map(|m| (m.relation, m.member))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn pbf_route_membership_pivots_match_pinned_java_order() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/omt-route-membership-order.json"
        ))
        .unwrap();
        let total = fixture["eligible_way_memberships"].as_u64().unwrap() as usize;
        for row in fixture["targets"].as_array().unwrap() {
            let lower = row["lower"].as_u64().unwrap() as usize;
            let input = row["insertion_order"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_i64().unwrap())
                .collect::<Vec<_>>();
            let hit = java_duplicate_key_hit(total, lower, lower + input.len()).unwrap();
            let offset = hit - lower;
            let got = input[offset..]
                .iter()
                .chain(input[..offset].iter().rev())
                .copied()
                .collect::<Vec<_>>();
            let expected = row["java_get_order"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_i64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(got, expected, "way {}", row["way_id"]);
        }
    }

    #[test]
    fn profile_relation_eligibility_matches_four_pinned_preprocessors() {
        let relation = |pairs: &[(&str, &str)]| {
            let mut tags = NodeTags::default();
            for (key, value) in pairs {
                tags.insert(key, value);
            }
            NormalizedRelation {
                relation_id: 1,
                tags,
                members: vec![],
            }
        };
        assert!(profile_relation_eligible(&relation(&[(
            "type", "building"
        )])));
        assert!(profile_relation_eligible(&relation(&[
            ("waterway", "river"),
            ("name", "Wisła")
        ])));
        assert!(!profile_relation_eligible(&relation(&[(
            "waterway", "river"
        )])));
        assert!(profile_relation_eligible(&relation(&[
            ("type", "boundary"),
            ("boundary", "administrative"),
            ("admin_level", "4.5x")
        ])));
        assert!(!profile_relation_eligible(&relation(&[
            ("type", "boundary"),
            ("boundary", "administrative"),
            ("admin_level", "11")
        ])));
        assert!(profile_relation_eligible(&relation(&[
            ("route", "hiking"),
            ("network", "")
        ])));
        assert!(!profile_relation_eligible(&relation(&[(
            "route", "hiking"
        )])));
        assert_eq!(java_parse_round_int("2.3.4"), None);
        assert_eq!(java_parse_round_int("2..foo"), None);
        assert_eq!(java_parse_round_int("-1.5"), Some(-1));
    }
    #[test]
    fn junction_highway_rank_matches_pinned_exact_highway_classes() {
        for (highway, rank) in [
            ("motorway", 6),
            ("trunk", 5),
            ("primary", 4),
            ("secondary", 3),
            ("tertiary", 2),
            ("unclassified", 1),
        ] {
            assert_eq!(junction_highway_rank(highway), rank);
        }
        for highway in [
            "motorway_link",
            "trunk_link",
            "primary_link",
            "secondary_link",
            "tertiary_link",
            "residential",
            "",
        ] {
            assert_eq!(junction_highway_rank(highway), 0);
        }
        // A primary touching a motorway ramp remains primary at the junction.
        assert!(junction_highway_rank("primary") > junction_highway_rank("motorway_link"));
    }
    #[test]
    fn early_filter_keeps_member_and_tagged_ways() {
        for tags_empty in [false, true] {
            for parents_empty in [false, true] {
                for polygon_member in [false, true] {
                    assert_eq!(
                        skip_way_geometry(tags_empty, parents_empty, polygon_member),
                        (tags_empty, parents_empty, polygon_member) == (true, true, false)
                    );
                }
            }
        }
        // A tagged highway always reaches the existing junction logic; an
        // untagged member still reaches coordinate validation and retention.
        assert!(!skip_way_geometry(false, true, false));
        assert!(!skip_way_geometry(true, false, true));
    }
    #[test]
    fn gallop_finds_what_a_full_search_finds() {
        let values = (0..500).map(|i| i * 3 - (i % 4) * 2).collect::<Vec<i64>>();
        let mut sorted = values.clone();
        sorted.sort_unstable();
        for value in -5..1_510 {
            let expected = sorted.partition_point(|&v| v < value);
            for from in [0, expected / 2, expected.saturating_sub(1), expected] {
                assert_eq!(
                    gallop(&sorted, from, value),
                    expected,
                    "{value} from {from}"
                );
            }
        }
        assert_eq!(gallop(&[], 0, 7), 0);
    }

    #[test]
    fn missing_member_coordinate_rejects_whole_way_without_joining_survivors() {
        let result = way_coordinates(&[Some((50., 1.)), None, Some((50., 3.))]);
        assert!(result.is_none());
        assert_eq!(
            way_coordinates(&[Some((50., 3.)), Some((50., 1.))]).unwrap(),
            vec![Coord { x: 3., y: 50. }, Coord { x: 1., y: 50. }]
        );
    }
    #[test]
    fn way_views_preserve_eligibility_order_and_owned_metadata() {
        for closed in [false, true] {
            for count in [2, 3, 4, 5] {
                for area in ["", "yes", "no"] {
                    let coords = (0..count)
                        .map(|i| Coord {
                            x: i as f64,
                            y: 50.,
                        })
                        .collect::<Vec<_>>();
                    let source = Source {
                        id: 12,
                        osm_id: 1,
                        kind: SourceKind::Way,
                        source_layer: "osm".into(),
                        tags: BTreeMap::from([("area".into(), area.into())]).into(),
                        geometry: Geometry::LineString(LineString::new(coords.clone())),
                        relations: vec![BTreeMap::from([("_role".into(), "outer".into())]).into()],
                    };
                    let polygon = closed && count >= 4 && area != "no";
                    let line = area != "yes" || !polygon;
                    let views = way_views(source.clone(), closed);
                    assert_eq!(views[0].is_some(), polygon);
                    assert_eq!(views[1].is_some(), line);
                    for view in views.iter().flatten() {
                        assert_eq!(view.id, source.id);
                        assert_eq!(view.tags, source.tags);
                        assert_eq!(view.relations, source.relations);
                    }
                    if let Some(p) = &views[0] {
                        assert_eq!(
                            p.geometry,
                            Geometry::Polygon(Polygon::new(
                                LineString::new(coords.clone()),
                                vec![]
                            ))
                        );
                    }
                    if let Some(l) = &views[1] {
                        assert_eq!(l.geometry, source.geometry);
                    }
                }
            }
        }
    }
    #[test]
    fn ids_preserve_osm_type_namespace() {
        assert_eq!(encoded_id(42, SourceKind::Node).unwrap(), 421);
        assert_eq!(encoded_id(42, SourceKind::Way).unwrap(), 422);
        assert_eq!(encoded_id(42, SourceKind::Relation).unwrap(), 423);
    }
    #[test]
    fn rings_join_by_node_identity_and_reject_missing_members() {
        let rings = connect_rings(vec![vec![1, 2], vec![4, 3], vec![2, 3], vec![4, 1]]).unwrap();
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].len(), 5);
        assert_eq!(rings[0].first(), rings[0].last());
        assert!(connect_rings(vec![vec![1, 2], vec![3, 4]]).is_none());
    }
    #[test]
    fn incomplete_chains_do_not_discard_available_closed_rings() {
        let rings = connect_rings(vec![
            vec![9, 1], // shares endpoint with the closed member
            vec![1, 2, 3, 1],
            vec![20], // reference ignores degenerate members
            vec![30, 31],
            vec![31, 32, 30],
            vec![40, 41, 42], // never invent a closing segment
        ])
        .unwrap();
        assert_eq!(rings, vec![vec![1, 2, 3, 1], vec![30, 31, 32, 30]]);
    }
    #[test]
    fn ring_nesting_preserves_holes_and_islands() {
        fn square(a: f64, b: f64) -> Polygon<f64> {
            Polygon::new(
                LineString::from(vec![(a, a), (b, a), (b, b), (a, b), (a, a)]),
                vec![],
            )
        }
        let Geometry::MultiPolygon(p) =
            nest_rings(vec![square(0., 10.), square(2., 8.), square(4., 6.)])
        else {
            panic!("two islands")
        };
        assert_eq!(p.0.len(), 2);
        assert_eq!(p.0[0].interiors().len(), 1);
        assert!((p.unsigned_area() - 68.).abs() < 1e-9);
    }
}
