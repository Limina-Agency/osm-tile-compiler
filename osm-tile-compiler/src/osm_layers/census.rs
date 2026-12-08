//! The tags of an extract or an area of it: how many tagged nodes, ways and
//! relations there are, and per key how many objects carry it and its most
//! common values.
use super::{Scratch, area_test, ingest_error};
use crate::{CompileBounds, CompileError};
use geo_types::{Coord, Geometry, LineString};
use osm_pbf_ingest::node_store::NodeLocationStore;
use osm_pbf_ingest::{
    IngestBuildProfile, NodeBatch, Pass2Options, Pass2Sink, PrepareOptions, RelationBatch,
    RelationMemberType, Tags, WayBatch, prepare_ingest_index_with_options, run_pass2_with_options,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// The values listed per key when the request names no `top`.
pub const DEFAULT_TOP: usize = 20;

/// What [`run_osm_tag_census`] counts.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OsmTagCensusRequest {
    /// The `.osm.pbf` to read.
    pub input: PathBuf,
    /// Count only the objects that intersect this box.
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// Count only the objects that intersect this polygon (GeoJSON or an
    /// Osmosis `.poly` file). Not with `bounds`.
    #[serde(default)]
    pub polygon: Option<PathBuf>,
    /// Count only this key, and list all its values.
    #[serde(default)]
    pub key: Option<String>,
    /// The most common values listed per key; `None` for 20.
    #[serde(default)]
    pub top: Option<usize>,
    /// Decode threads; `None` for every core.
    #[serde(default)]
    pub threads: Option<usize>,
    /// Where the node store goes for large inputs, when an area needs one;
    /// `None` for the system's temporary directory.
    #[serde(default)]
    pub temp_dir: Option<PathBuf>,
}

impl OsmTagCensusRequest {
    pub fn new(input: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            bounds: None,
            polygon: None,
            key: None,
            top: None,
            threads: None,
            temp_dir: None,
        }
    }
}

/// How often one value of a key occurs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmValueCount {
    pub value: String,
    pub count: u64,
}

/// One key: the objects carrying it, by type, and its most common values.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmKeyCount {
    pub key: String,
    pub count: u64,
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    pub distinct_values: u64,
    /// The most common values, most common first (ties by value).
    pub values: Vec<OsmValueCount>,
}

/// What [`run_osm_tag_census`] found.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmTagCensusReport {
    /// Tagged nodes, ways and relations; untagged objects are not counted.
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    /// Every key, or only the requested one, most common first.
    pub keys: Vec<OsmKeyCount>,
    pub seconds: f64,
}

#[derive(Default)]
struct KeyStats {
    by_type: [u64; 3],
    values: HashMap<String, u64>,
}

#[derive(Default)]
struct Census {
    only: Option<String>,
    totals: [u64; 3],
    keys: HashMap<String, KeyStats>,
}

const NODE: usize = 0;
const WAY: usize = 1;
const RELATION: usize = 2;

impl Census {
    fn add(&mut self, kind: usize, tags: &Tags) {
        if tags.is_empty() {
            return;
        }
        self.totals[kind] += 1;
        for (key, value) in tags.iter() {
            if self.only.as_deref().is_some_and(|only| only != key) {
                continue;
            }
            let stats = match self.keys.get_mut(key) {
                Some(stats) => stats,
                None => self.keys.entry(key.to_string()).or_default(),
            };
            stats.by_type[kind] += 1;
            match stats.values.get_mut(value) {
                Some(count) => *count += 1,
                None => {
                    stats.values.insert(value.to_string(), 1);
                }
            }
        }
    }

    fn report(self, top: Option<usize>, started: Instant) -> OsmTagCensusReport {
        let mut keys = self
            .keys
            .into_iter()
            .map(|(key, stats)| {
                let mut values = stats
                    .values
                    .into_iter()
                    .map(|(value, count)| OsmValueCount { value, count })
                    .collect::<Vec<_>>();
                let distinct_values = values.len() as u64;
                values.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.value.cmp(&b.value)));
                if let Some(top) = top {
                    values.truncate(top);
                }
                let [nodes, ways, relations] = stats.by_type;
                OsmKeyCount {
                    key,
                    count: nodes + ways + relations,
                    nodes,
                    ways,
                    relations,
                    distinct_values,
                    values,
                }
            })
            .collect::<Vec<_>>();
        keys.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
        let [nodes, ways, relations] = self.totals;
        OsmTagCensusReport {
            nodes,
            ways,
            relations,
            keys,
            seconds: started.elapsed().as_secs_f64(),
        }
    }
}

/// Counts the tags of `request.input`, or of the objects in its area.
///
/// Without an area it is one pass over the file, building no geometry.
/// With one it is two, as the ways' nodes must be located: pass 1 indexes
/// the node locations, keeping the tagged nodes inside the area's box and
/// the relations; pass 2 reads the ways that may reach the area. A relation
/// counts when one of its member ways or tagged member nodes does. Progress
/// stages: `index` (with an area), `count`. A cancel returns
/// [`CompileError::Cancelled`].
pub fn run_osm_tag_census(
    request: &OsmTagCensusRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<OsmTagCensusReport, CompileError> {
    let started = Instant::now();
    if !request.input.is_file() {
        return Err(CompileError::InvalidRequest(format!(
            "{} is not a file",
            request.input.display()
        )));
    }
    let threads = match request.threads {
        Some(0) => {
            return Err(CompileError::InvalidRequest(
                "threads must be at least 1".into(),
            ));
        }
        Some(threads) => threads,
        None => std::thread::available_parallelism().map_or(4, |n| n.get()),
    };
    let only = request
        .key
        .as_ref()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty());
    // A key asked for lists all its values.
    let top = match (&only, request.top) {
        (Some(_), None) => None,
        (_, top) => Some(top.unwrap_or(DEFAULT_TOP)),
    };
    let area = area_test(request.bounds, request.polygon.as_deref())?;
    let mut census = Census {
        only,
        ..Census::default()
    };
    let Some(area) = area else {
        let blobs = osm_pbf_ingest::blob_index::PbfBlobIndex::scan(&request.input)
            .map_or(1, |index| index.len())
            .max(1) as f64;
        let mut sink = WholeSink(&mut census);
        progress("count", "Counting tags", Some(0.0));
        run_pass2_with_options(
            &request.input,
            IngestBuildProfile::DesktopFull,
            Pass2Options::new()
                .worker_threads(threads)
                .keep_ways_where(Arc::new(|way| !way.tags.is_empty())),
            &mut sink,
            |report| {
                let fraction = report
                    .fraction
                    .unwrap_or(report.batches_read as f64 / blobs)
                    .min(1.0);
                progress("count", "Counting tags", Some(fraction));
            },
            cancelled,
        )
        .map_err(|e| ingest_error(e, cancelled))?;
        return Ok(census.report(top, started));
    };

    let scratch = Scratch::new(request.temp_dir.as_deref(), "osm-tags")?;
    progress("index", "Indexing node locations and relations", Some(0.0));
    let prepared = prepare_ingest_index_with_options(
        &request.input,
        IngestBuildProfile::DesktopFull,
        scratch.path(),
        PrepareOptions::new()
            .worker_threads(threads)
            .keep_nodes_within(area.boxes()),
        |report| {
            progress(
                "index",
                "Indexing node locations and relations",
                report.fraction,
            )
        },
        cancelled,
    )
    .map_err(|e| ingest_error(e, cancelled))?;
    let mut nodes_in = HashSet::new();
    for node in &prepared.tagged_nodes {
        if area.contains(node.lng, node.lat) {
            nodes_in.insert(node.node_id);
            census.add(NODE, &node.tags);
        }
    }
    drop(prepared.tagged_nodes);
    let store = Arc::new(prepared.node_store);
    let area = Arc::new(area);
    let mut sink = AreaSink {
        census: &mut census,
        store: store.clone(),
        area: area.clone(),
        ways_in: HashSet::new(),
    };
    progress("count", "Counting tags", Some(0.0));
    let filter = {
        let (store, area) = (store.clone(), area.clone());
        move |way: &osm_pbf_ingest::WayRef<'_>| store.may_touch(way.node_ids, area.boxes())
    };
    run_pass2_with_options(
        &request.input,
        IngestBuildProfile::DesktopFull,
        Pass2Options::new()
            .worker_threads(threads)
            .skip_nodes()
            .skip_relations()
            .keep_ways_where(Arc::new(filter)),
        &mut sink,
        |report| progress("count", "Counting tags", report.fraction),
        cancelled,
    )
    .map_err(|e| ingest_error(e, cancelled))?;
    let ways_in = std::mem::take(&mut sink.ways_in);
    for relation in &prepared.supported_relations {
        let inside = relation.members.iter().any(|m| match m.member_type {
            RelationMemberType::Way => ways_in.contains(&m.member_id),
            RelationMemberType::Node => nodes_in.contains(&m.member_id),
            _ => false,
        });
        if inside {
            census.add(RELATION, &relation.tags);
        }
    }
    drop(scratch);
    Ok(census.report(top, started))
}

/// Counts every tagged object pass 2 hands on.
struct WholeSink<'a>(&'a mut Census);

impl Pass2Sink for WholeSink<'_> {
    fn on_relation_batch(&mut self, batch: RelationBatch) -> Result<(), String> {
        for relation in &batch.relations {
            self.0.add(RELATION, &relation.tags);
        }
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        for way in &batch.ways {
            self.0.add(WAY, &way.tags);
        }
        Ok(())
    }

    fn on_node_batch(&mut self, batch: NodeBatch) -> Result<(), String> {
        for node in &batch.nodes {
            self.0.add(NODE, &node.tags);
        }
        Ok(())
    }
}

/// Counts the ways that intersect the area, and notes them for the
/// relations.
struct AreaSink<'a> {
    census: &'a mut Census,
    store: Arc<NodeLocationStore>,
    area: Arc<super::AreaTest>,
    ways_in: HashSet<i64>,
}

impl Pass2Sink for AreaSink<'_> {
    fn on_relation_batch(&mut self, _: RelationBatch) -> Result<(), String> {
        Ok(())
    }

    fn on_node_batch(&mut self, _: NodeBatch) -> Result<(), String> {
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        let mut located = Vec::new();
        for way in &batch.ways {
            located.clear();
            self.store.get_many(&way.node_ids, &mut located);
            let coords = located
                .iter()
                .flatten()
                .map(|&(lat, lng)| Coord { x: lng, y: lat })
                .collect::<Vec<_>>();
            let inside = match coords.len() {
                0 => false,
                1 => self.area.contains(coords[0].x, coords[0].y),
                _ => self
                    .area
                    .intersects(&Geometry::LineString(LineString::new(coords))),
            };
            if inside {
                self.ways_in.insert(way.way_id);
                self.census.add(WAY, &way.tags);
            }
        }
        Ok(())
    }
}
