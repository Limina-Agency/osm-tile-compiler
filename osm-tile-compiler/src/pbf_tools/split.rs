//! `pbf-split`: a large extract cut once into parts by place, which small
//! areas then compile from ([`crate::split_extract`] describes the files).
//!
//! osm-pbf-ingest's splitter writes the parts. It gives a part everything
//! with a node in it, so a second step reads each part and collects what
//! reaches over another part without a node there.

use super::{Job, ingest_error, run_job};
use crate::CompileError;
use crate::control::RemoveOnDrop;
use crate::omt::input_area::Extent;
use crate::omt::{global_membership_keys, is_area_relation, read_stage_relation, route_order};
use crate::split_extract::{
    MANIFEST, Manifest, Part, PartBox, ROUTE_ORDER, WIDE, WORLD, box_holds, degrees,
};
use osm_pbf_ingest::blob_index::{ObjectKind, PbfBlobIndex};
use osm_pbf_ingest::changes::{
    ApplyOptions, BaseIndex, ChangeAction, ChangeSet, MAX_SHARDS, OsmNode, OsmObject, OsmRelation,
    OsmWay, SplitCompression, SplitLayout, SplitOptions, apply_changes, split_pbf,
};
use osm_pbf_ingest::extract::{ExtractOptions, extract_pbf};
use osm_pbf_ingest::node_store::NodeLocationStore;
use osm_pbf_ingest::{
    IngestBuildProfile, NodeBatch, NormalizedRelation, Pass2Options, Pass2Sink, PrepareOptions,
    PreparedIngestIndex, RelationBatch, RelationMemberType, WayBatch,
    prepare_ingest_index_with_options, run_pass2_with_options,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Extract bytes per part unless the request says otherwise: a part of this
/// size is read in well under a second.
const PART_BYTES: u64 = 32 << 20;
/// Every how many node blocks the splitter samples to balance the parts.
const STRIDE: usize = 8;

const NOT_SORTED: &str =
    "not sorted by type then id, which splitting needs; `osmium sort` sorts it";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PbfSplitRequest {
    /// The extract, sorted by type then id. It is only read.
    pub input: PathBuf,
    /// The directory to write, which must not exist. It takes about as much
    /// room as the extract, and the same again for a while.
    pub output: PathBuf,
    /// Parts, 1 to 64 [default: one for every 32 MiB of the extract].
    #[serde(default)]
    pub parts: Option<usize>,
    /// [default: every core]
    #[serde(default)]
    pub threads: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PbfSplitReport {
    pub input: PathBuf,
    /// The directory, which a compile takes as its input PBF.
    pub output: PathBuf,
    pub parts: usize,
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    /// Ways and area relations that reach over a part without a node in it.
    pub wide_objects: usize,
    pub output_bytes: u64,
    pub seconds: f64,
}

/// Splits `request.input` (stage `split`), then collects the objects that
/// reach over a part without a node in it (stage `wide`, its fraction the
/// parts read). A cancel during `split` takes effect at its end.
pub fn run_pbf_split(
    request: &PbfSplitRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<PbfSplitReport, CompileError> {
    let started = Instant::now();
    let invalid = CompileError::InvalidRequest;
    if request.output.exists() {
        return Err(invalid(format!(
            "refusing to replace existing {}",
            request.output.display()
        )));
    }
    let index = PbfBlobIndex::scan(&request.input)
        .map_err(|e| invalid(format!("{}: {e}", request.input.display())))?;
    let shards = request.parts.unwrap_or_else(|| {
        usize::try_from(index.file_len().div_ceil(PART_BYTES))
            .unwrap_or(MAX_SHARDS)
            .clamp(1, MAX_SHARDS)
    });
    if !(1..=MAX_SHARDS).contains(&shards) {
        return Err(invalid(format!("the parts must be 1 to {MAX_SHARDS}")));
    }
    let name = request
        .output
        .file_name()
        .ok_or_else(|| invalid(format!("{} is not a name", request.output.display())))?;
    // Written under another name and moved into place when complete.
    let mut partial = name.to_os_string();
    partial.push(format!(".{}.partial", std::process::id()));
    let partial = request.output.with_file_name(partial);
    std::fs::create_dir_all(&partial)
        .map_err(|e| CompileError::other(format!("Failed to create {}: {e}", partial.display())))?;
    let guard = RemoveOnDrop::directory(partial.clone());
    let mut report = run_job(request.threads, progress, cancelled, |job| {
        split(request, &index, shards, &partial, job).map_err(|message| {
            if message == NOT_SORTED {
                CompileError::InvalidRequest(format!("{} is {message}", request.input.display()))
            } else {
                ingest_error(job, message)
            }
        })
    })?;
    std::fs::rename(&partial, &request.output).map_err(|e| {
        CompileError::other(format!(
            "Failed to move {} into place: {e}",
            request.output.display()
        ))
    })?;
    guard.keep();
    report.seconds = started.elapsed().as_secs_f64();
    Ok(report)
}

fn split(
    request: &PbfSplitRequest,
    index: &PbfBlobIndex,
    shards: usize,
    directory: &Path,
    job: &Job,
) -> Result<PbfSplitReport, String> {
    let check = || job.check().map_err(|e| e.to_string());
    // Some extracts are sorted without saying so: those are read to see.
    if !index.header().sorted_type_then_id() {
        job.report("split", "Checking that the extract is sorted", None);
        if !BaseIndex::scan(&request.input, false)?.is_sorted() {
            return Err(NOT_SORTED.into());
        }
        check()?;
    }
    let options = SplitOptions {
        layout: SplitLayout::Balanced {
            shards,
            stride: STRIDE,
        },
        compression: SplitCompression::Zlib(6),
        relations_file: true,
        dry_run: false,
    };
    let written = split_pbf(&request.input, directory, &options, |pass| {
        job.report("split", format!("Splitting: {pass}"), None);
    })?;
    check()?;
    let mut parts = Vec::with_capacity(shards);
    for ((path, area), shard) in written
        .paths
        .iter()
        .zip(&written.boxes)
        .zip(&written.shards)
    {
        let area: PartBox = area.map(|edge| (edge * 1e7).round() as i32);
        // A tiny extract can have fewer places to cut at than parts.
        if shards > 1 && area == WORLD && shard.nodes_own == 0 {
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            continue;
        }
        parts.push(Part {
            file: file_name(path)?,
            bytes: file_len(path)?,
            area,
        });
    }

    // Every relation, which only the membership order needs.
    let relations = directory.join("relations.osm.pbf");
    let scratch = directory.join("scratch");
    std::fs::create_dir_all(&scratch)
        .map_err(|e| format!("Failed to create {}: {e}", scratch.display()))?;
    let keys = global_membership_keys(&relations, &scratch)?;
    route_order(&keys).write(&directory.join(ROUTE_ORDER))?;
    drop(keys);

    let boxes: Vec<PartBox> = parts.iter().map(|part| part.area).collect();
    let mut wide = Wide::default();
    for (number, part) in parts.iter().enumerate() {
        check()?;
        job.report(
            "wide",
            format!(
                "Finding what reaches across parts: {} of {}",
                number + 1,
                parts.len()
            ),
            Some(number as f64 / parts.len() as f64),
        );
        wide.collect(&directory.join(&part.file), number, &boxes, &scratch, job)?;
    }
    check()?;
    let wide_path = directory.join(WIDE);
    wide.write(&relations, &wide_path, directory)?;
    std::fs::remove_file(&relations).map_err(|e| format!("{}: {e}", relations.display()))?;
    std::fs::remove_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;

    let wide_bytes = file_len(&wide_path)?;
    let output_bytes = wide_bytes + parts.iter().map(|part| part.bytes).sum::<u64>();
    let count = parts.len();
    let manifest = Manifest::new(
        file_name(&request.input)?,
        index.file_len(),
        index
            .header()
            .bounds
            .map(|b| [b.west, b.south, b.east, b.north]),
        parts,
        wide_bytes,
    );
    let path = directory.join(MANIFEST);
    let text = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(PbfSplitReport {
        input: request.input.clone(),
        output: request.output.clone(),
        parts: count,
        nodes: written.nodes,
        ways: written.ways,
        relations: written.relations,
        wide_objects: wide.objects,
        output_bytes,
        seconds: 0.0,
    })
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} is not a file", path.display()))
}

fn file_len(path: &Path) -> Result<u64, String> {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Where a way or an area relation lies: its bounding box, and the parts, a
/// bit each, that have a node of it.
#[derive(Debug, Clone, Copy)]
struct Span {
    extent: Extent,
    parts: u64,
}

impl Span {
    const EMPTY: Self = Self {
        extent: Extent::EMPTY,
        parts: 0,
    };

    /// The span of a way's nodes, most of them in part `near`, or `None`
    /// when the store lacks one: such a way is not drawn.
    fn of(locations: &[Option<(f64, f64)>], near: usize, boxes: &[PartBox]) -> Option<Self> {
        let mut span = Self::EMPTY;
        for location in locations {
            let (latitude, longitude) = (*location)?;
            span.extent.add(latitude, longitude);
            let holds = |area: &PartBox| box_holds(area, latitude, longitude);
            let part = if holds(&boxes[near]) {
                Some(near)
            } else {
                boxes.iter().position(holds)
            };
            span.parts |= part.map_or(0, |part| 1 << part);
        }
        Some(span)
    }

    fn join(&mut self, other: &Self) {
        self.extent.extend(&other.extent);
        self.parts |= other.parts;
    }

    /// Whether part `number` is the first that holds the object, so that of
    /// the parts holding it only this one looks at it.
    fn first_in(&self, number: usize) -> bool {
        self.parts != 0 && self.parts.trailing_zeros() as usize == number
    }

    /// Whether the bounding box touches a part without a node of the object.
    fn is_wide(&self, boxes: &[PartBox]) -> bool {
        // All of an object with its nodes in one part lies in that part.
        self.parts.count_ones() > 1
            && boxes.iter().enumerate().any(|(part, area)| {
                self.parts & 1 << part == 0 && self.extent.touches(&degrees(*area))
            })
    }
}

/// What `wide.osm.pbf` holds: the wide ways, the wide area relations with
/// their member ways, all their nodes, and the ways' relations.
#[derive(Default)]
struct Wide {
    found: ChangeSet,
    objects: usize,
}

impl Wide {
    /// Adds the wide objects whose first part is `number`, at `path`.
    fn collect(
        &mut self,
        path: &Path,
        number: usize,
        boxes: &[PartBox],
        scratch: &Path,
        job: &Job,
    ) -> Result<(), String> {
        let prepared = prepare_ingest_index_with_options(
            path,
            IngestBuildProfile::DesktopFull,
            scratch,
            PrepareOptions::new()
                .worker_threads(rayon::current_num_threads())
                .keep_nodes(|_| false)
                .keep_relations(read_stage_relation),
            |_| {},
            || job.is_cancelled(),
        )?;
        let area_relations: Vec<&NormalizedRelation> = prepared
            .supported_relations
            .iter()
            .filter(|relation| is_area_relation(&relation.tags))
            .collect();
        let members: HashSet<i64> = area_relations.iter().flat_map(|r| way_members(r)).collect();
        let mut spans = Spans {
            prepared: &prepared,
            members: &members,
            boxes,
            number,
            wide: HashSet::new(),
            member_spans: HashMap::new(),
        };
        read_ways(path, Pass2Options::new(), &mut spans, job)?;
        let Spans {
            wide, member_spans, ..
        } = spans;
        let wide_relations: Vec<&NormalizedRelation> = area_relations
            .into_iter()
            .filter(|relation| {
                let mut span = Span::EMPTY;
                for member in way_members(relation).filter_map(|id| member_spans.get(&id)) {
                    span.join(member);
                }
                span.first_in(number) && span.is_wide(boxes)
            })
            .collect();
        self.objects += wide.len() + wide_relations.len();
        // The relations of the wide ways too: a way's tiles depend on them.
        let mut relations: HashSet<i64> = wide_relations.iter().map(|r| r.relation_id).collect();
        for &way in &wide {
            relations.extend(prepared.way_relation_memberships.get(way));
        }
        let mut ways = wide;
        ways.extend(wide_relations.iter().flat_map(|r| way_members(r)));
        if ways.is_empty() {
            return Ok(());
        }
        for relation in &prepared.supported_relations {
            if relations.contains(&relation.relation_id) {
                self.add(OsmObject::Relation(OsmRelation {
                    id: relation.relation_id,
                    version: 0,
                    members: relation.members.clone(),
                    tags: relation.tags.clone(),
                }));
            }
        }
        let options =
            Pass2Options::new().keep_ways_where(Arc::new(move |way| ways.contains(&way.way_id)));
        let mut copies = Copies {
            store: &prepared.node_store,
            wide: self,
        };
        read_ways(path, options, &mut copies, job)
    }

    fn add(&mut self, object: OsmObject) {
        self.found.insert(ChangeAction::Create, object);
    }

    /// Writes the objects as a PBF with the header of `like`.
    fn write(&self, like: &Path, output: &Path, directory: &Path) -> Result<(), String> {
        // osm-pbf-ingest writes new objects by applying them to a file; an
        // empty one here.
        let empty = directory.join("empty.osm.pbf");
        let nothing = ExtractOptions::new().keep(|_: ObjectKind, _| false);
        extract_pbf(like, &empty, &nothing, |_| {}, || false)?;
        let options = ApplyOptions {
            writing_program: Some(
                concat!("osm-tile-compiler ", env!("CARGO_PKG_VERSION")).to_string(),
            ),
            ..ApplyOptions::default()
        };
        apply_changes(
            &BaseIndex::scan(&empty, true)?,
            &self.found,
            output,
            &options,
        )?;
        std::fs::remove_file(&empty).map_err(|e| format!("{}: {e}", empty.display()))
    }
}

fn way_members(relation: &NormalizedRelation) -> impl Iterator<Item = i64> + '_ {
    relation
        .members
        .iter()
        .filter(|member| member.member_type == RelationMemberType::Way)
        .map(|member| member.member_id)
}

/// Hands the ways `options` keeps to `sink`.
fn read_ways(
    path: &Path,
    options: Pass2Options,
    sink: &mut impl Pass2Sink,
    job: &Job,
) -> Result<(), String> {
    run_pass2_with_options(
        path,
        IngestBuildProfile::DesktopFull,
        options
            .worker_threads(rayon::current_num_threads())
            .skip_nodes()
            .skip_relations(),
        sink,
        |_| {},
        || job.is_cancelled(),
    )?;
    Ok(())
}

/// Finds a part's wide ways, and the spans of its area relations' members.
struct Spans<'a> {
    prepared: &'a PreparedIngestIndex,
    members: &'a HashSet<i64>,
    boxes: &'a [PartBox],
    number: usize,
    wide: HashSet<i64>,
    member_spans: HashMap<i64, Span>,
}

impl Pass2Sink for Spans<'_> {
    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        let (prepared, members, boxes, number) =
            (self.prepared, self.members, self.boxes, self.number);
        // Each way that counts: whether it is wide, and a member's span.
        let found: Vec<(i64, bool, Option<Span>)> = batch
            .ways
            .par_chunks(1024)
            .flat_map_iter(|ways| {
                let mut memberships = prepared.way_relation_memberships.cursor();
                let mut locations = Vec::new();
                ways.iter().filter_map(move |way| {
                    let member = members.contains(&way.way_id);
                    let parents = memberships.get(way.way_id);
                    let drawn = !way.tags.is_empty() || !parents.is_empty();
                    if !drawn && !member {
                        return None;
                    }
                    prepared.node_store.get_many(&way.node_ids, &mut locations);
                    let span = Span::of(&locations, number, boxes)?;
                    let wide = drawn && span.first_in(number) && span.is_wide(boxes);
                    (wide || member).then_some((way.way_id, wide, member.then_some(span)))
                })
            })
            .collect();
        for (way, wide, span) in found {
            if wide {
                self.wide.insert(way);
            }
            if let Some(span) = span {
                self.member_spans.insert(way, span);
            }
        }
        Ok(())
    }
    fn on_relation_batch(&mut self, _: RelationBatch) -> Result<(), String> {
        Ok(())
    }
    fn on_node_batch(&mut self, _: NodeBatch) -> Result<(), String> {
        Ok(())
    }
}

/// Copies the ways it is given into the wide file, with their nodes. The
/// nodes go without tags: a node is drawn from the part it is in.
struct Copies<'a> {
    store: &'a NodeLocationStore,
    wide: &'a mut Wide,
}

impl Pass2Sink for Copies<'_> {
    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        let mut nodes = self.store.cursor();
        for way in batch.ways {
            for &id in &way.node_ids {
                if let Some((latitude, longitude)) = nodes.get(id) {
                    self.wide.add(OsmObject::Node(OsmNode {
                        id,
                        version: 0,
                        decimicro_lat: (latitude * 1e7).round() as i32,
                        decimicro_lon: (longitude * 1e7).round() as i32,
                        tags: Default::default(),
                    }));
                }
            }
            self.wide.add(OsmObject::Way(OsmWay {
                id: way.way_id,
                version: 0,
                node_ids: way.node_ids,
                tags: way.tags,
            }));
        }
        Ok(())
    }
    fn on_relation_batch(&mut self, _: RelationBatch) -> Result<(), String> {
        Ok(())
    }
    fn on_node_batch(&mut self, _: NodeBatch) -> Result<(), String> {
        Ok(())
    }
}
