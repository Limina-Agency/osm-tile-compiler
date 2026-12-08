//! Applying the edits field teams make in QGIS to `osm-layers` GeoPackages
//! back to the extract they came from ([`run_osm_edits`]): changed tags,
//! moved points, reshaped ways, new and deleted features become an OSM
//! change, which is applied to a copy of the extract (the normal compile
//! then renders it) and optionally written as `.osc` files, one of them
//! without the team's `field:*` tags, to upload with JOSM. See
//! `docs/osm-edits.md`.
mod change;
mod context;
mod diff;
mod ids;
mod osc;
mod read;

use crate::CompileError;
use change::{Change, Object};
use context::Interest;
use diff::{NodeRef, Unit};
use osm_pbf_ingest::changes::{
    ApplyOptions, BaseIndex, ChangeAction, ChangeSet, OsmNode, OsmObject, OsmRelation, OsmWay,
};
use osm_pbf_ingest::{NormalizedRelationMember, RelationMemberType, Role, Tags};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The first id of the objects an edit creates in the edited extract (their
/// change files give them negative ids, as new objects have before upload).
/// They continue after the extract's highest id when that is higher, as in
/// an extract an earlier run wrote.
pub const LOCAL_ID_BASE: i64 = 1_000_000_000_000;

/// An OSM object type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum OsmType {
    Node,
    Way,
    Relation,
}

impl OsmType {
    fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "node" => Some(Self::Node),
            "way" => Some(Self::Way),
            "relation" => Some(Self::Relation),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Way => "way",
            Self::Relation => "relation",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

impl serde::Serialize for OsmType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// What [`run_osm_edits`] applies. See `docs/osm-edits.md`.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OsmEditsRequest {
    /// The `.osm.pbf` the edits files were extracted from.
    pub extract: PathBuf,
    /// GeoPackages `osm-layers` wrote, as edited.
    pub edits: Vec<PathBuf>,
    /// The edited extract to write (`.osm.pbf`); replaced if it exists.
    /// Needed unless `dry_run`.
    #[serde(default)]
    pub output: Option<PathBuf>,
    /// Also write the change as an OsmChange file (`.osc`), with the
    /// `field:*` tags.
    #[serde(default)]
    pub change_output: Option<PathBuf>,
    /// Also write the change for upload to OSM (with JOSM): without any
    /// `field:*` tag, and without the objects whose only changes were
    /// `field:*` tags.
    #[serde(default)]
    pub upload_change_output: Option<PathBuf>,
    /// Report what would change, and write nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Threads; `None` for every core.
    #[serde(default)]
    pub threads: Option<usize>,
}

impl OsmEditsRequest {
    pub fn new(
        extract: impl Into<PathBuf>,
        edits: Vec<PathBuf>,
        output: impl Into<PathBuf>,
    ) -> Self {
        Self {
            extract: extract.into(),
            edits,
            output: Some(output.into()),
            change_output: None,
            upload_change_output: None,
            dry_run: false,
            threads: None,
        }
    }
}

/// Objects by type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct OsmObjectCounts {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
}

impl OsmObjectCounts {
    fn of<'a>(objects: impl Iterator<Item = &'a Object>) -> Self {
        let mut counts = Self::default();
        for object in objects {
            match object.kind() {
                OsmType::Node => counts.nodes += 1,
                OsmType::Way => counts.ways += 1,
                OsmType::Relation => counts.relations += 1,
            }
        }
        counts
    }
}

/// An edit left out (`skipped`), or applied with something to know
/// (`notes`).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmEditIssue {
    /// The edits file.
    pub file: PathBuf,
    pub layer: String,
    /// `node`, `way` or `relation`; null for a new feature.
    pub osm_type: Option<String>,
    pub osm_id: Option<i64>,
    pub reason: String,
}

/// An object two or more edits files change differently: none of their
/// edits that touch it are applied.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmEditConflict {
    pub osm_type: String,
    pub osm_id: i64,
    pub files: Vec<PathBuf>,
}

/// What [`run_osm_edits`] changed and wrote.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmEditsReport {
    pub created: OsmObjectCounts,
    pub modified: OsmObjectCounts,
    pub deleted: OsmObjectCounts,
    pub skipped: Vec<OsmEditIssue>,
    pub notes: Vec<OsmEditIssue>,
    pub conflicts: Vec<OsmEditConflict>,
    /// Problems with the inputs that did not stop the run, such as an
    /// extract that is not the one the edits files were extracted from.
    pub warnings: Vec<String>,
    /// Objects in the upload change.
    pub upload_changes: u64,
    /// Objects left out of the upload change because their only changes
    /// were `field:*` tags.
    pub field_only: u64,
    /// What was written; null on a dry run and for outputs not asked for.
    pub output: Option<PathBuf>,
    pub change_output: Option<PathBuf>,
    pub upload_change_output: Option<PathBuf>,
    pub dry_run: bool,
    pub seconds: f64,
}

/// An issue before the edits file paths are known.
#[derive(Debug, Clone)]
pub(super) struct Issue {
    file: usize,
    layer: String,
    osm_type: Option<OsmType>,
    osm_id: Option<i64>,
    reason: String,
}

impl Issue {
    fn public(self, request: &OsmEditsRequest) -> OsmEditIssue {
        OsmEditIssue {
            file: request.edits[self.file].clone(),
            layer: self.layer,
            osm_type: self.osm_type.map(|t| t.name().to_string()),
            osm_id: self.osm_id,
            reason: self.reason,
        }
    }
}

/// Writes a file through `write`, which gets a path beside `path` that is
/// moved into place when it succeeds, and removed when it fails.
pub(super) fn write_beside(
    path: &Path,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} is not a file path", path.display()))?;
    let mut partial = name.to_os_string();
    partial.push(format!(".partial-{}", std::process::id()));
    let partial = path.with_file_name(partial);
    let _ = std::fs::remove_file(&partial);
    let result = write(&partial).and_then(|()| {
        std::fs::rename(&partial, path).map_err(|e| format!("{}: {e}", path.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn validate(request: &OsmEditsRequest) -> Result<(), CompileError> {
    let invalid = |message: String| Err(CompileError::InvalidRequest(message));
    if !request.extract.is_file() {
        return invalid(format!("{} is not a file", request.extract.display()));
    }
    if request.edits.is_empty() {
        return invalid("no edits files given".into());
    }
    for file in &request.edits {
        if !file.is_file() {
            return invalid(format!("edits file {} is not a file", file.display()));
        }
    }
    if request.threads == Some(0) {
        return invalid("threads must be at least 1".into());
    }
    if request.output.is_none() && !request.dry_run {
        return invalid("an output is needed, unless it is a dry run".into());
    }
    let inputs: HashSet<PathBuf> = std::iter::once(&request.extract)
        .chain(&request.edits)
        .map(|p| absolute(p))
        .collect();
    let mut outputs = HashSet::new();
    for output in [
        &request.output,
        &request.change_output,
        &request.upload_change_output,
    ]
    .into_iter()
    .flatten()
    {
        let path = absolute(output);
        if inputs.contains(&path) {
            return invalid(format!(
                "{} is an input; write the output to another file",
                output.display()
            ));
        }
        if !outputs.insert(path) {
            return invalid(format!("{} is given as two outputs", output.display()));
        }
    }
    Ok(())
}

/// Warnings for edits files extracted from another file than the extract,
/// or from an older or newer version of it.
fn source_warnings(request: &OsmEditsRequest, files: &[read::EditsFile]) -> Vec<String> {
    let metadata = std::fs::metadata(&request.extract).ok();
    let size = metadata.as_ref().map(|m| m.len().to_string());
    let mtime = metadata
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs().to_string());
    let mut warnings = Vec::new();
    for (path, file) in request.edits.iter().zip(files) {
        let recorded = |key: &str| file.source.get(key).cloned().flatten();
        let (recorded_size, recorded_mtime) = (recorded("extract_size"), recorded("extract_mtime"));
        if recorded_size != size || recorded_mtime != mtime {
            warnings.push(format!(
                "{} was extracted from {} ({} bytes, modified at {}), but {} is {} bytes, \
                 modified at {}: if the extract changed since, edits of objects it changed \
                 may be skipped or undo those changes",
                path.display(),
                recorded("extract").as_deref().unwrap_or("an unknown file"),
                recorded_size.as_deref().unwrap_or("?"),
                recorded_mtime
                    .as_deref()
                    .and_then(|t| t.parse().ok())
                    .map_or("?".into(), crate::omt::rfc3339),
                request.extract.display(),
                size.as_deref().unwrap_or("?"),
                mtime
                    .as_deref()
                    .and_then(|t| t.parse().ok())
                    .map_or("?".into(), crate::omt::rfc3339),
            ));
        }
        for (layer, reason) in &file.ignored_layers {
            warnings.push(format!(
                "{}: layer {layer} is left out: {reason}",
                path.display()
            ));
        }
    }
    warnings
}

/// An object two files change differently, and the files that change it.
type Conflict = (OsmType, i64, Vec<usize>);

/// Settles each file's units against one another, then the files':
/// within a file, a unit that disagrees with an earlier one about an
/// object is skipped; across files, every unit that touches an object two
/// files change differently is dropped, and the object listed as a
/// conflict.
fn settle(units: Vec<Unit>, files: usize, issues: &mut Vec<Issue>) -> (Vec<Unit>, Vec<Conflict>) {
    let mut kept = Vec::with_capacity(units.len());
    let mut per_file: Vec<BTreeMap<(OsmType, i64), diff::Edit>> = vec![BTreeMap::new(); files];
    for unit in units {
        let merged = &mut per_file[unit.file];
        let disagreement = unit
            .edits
            .iter()
            .find(|(key, edit)| merged.get(*key).is_some_and(|known| !known.agrees(edit)));
        if let Some(((kind, id), _)) = disagreement {
            issues.push(Issue {
                file: unit.file,
                layer: unit.layer.clone(),
                osm_type: unit.subject.map(|s| s.0),
                osm_id: unit.subject.map(|s| s.1),
                reason: format!(
                    "it changes {} {id} differently from another feature of the same file",
                    kind.name()
                ),
            });
            continue;
        }
        for (key, edit) in &unit.edits {
            merged.entry(*key).or_default().merge(edit);
        }
        kept.push(unit);
    }
    let mut by_object: BTreeMap<(OsmType, i64), Vec<usize>> = BTreeMap::new();
    for (file, merged) in per_file.iter().enumerate() {
        for key in merged.keys() {
            by_object.entry(*key).or_default().push(file);
        }
    }
    let mut conflicts = Vec::new();
    let mut conflicting = HashSet::new();
    for (key, files) in by_object {
        if files.len() < 2 {
            continue;
        }
        let edits: Vec<&diff::Edit> = files.iter().map(|f| &per_file[*f][&key]).collect();
        let agree = edits
            .iter()
            .enumerate()
            .all(|(i, a)| edits[i + 1..].iter().all(|b| a.agrees(b)));
        if !agree {
            conflicting.insert(key);
            conflicts.push((key.0, key.1, files));
        }
    }
    let kept = kept
        .into_iter()
        .filter(|unit| {
            let Some(key) = unit.edits.keys().find(|key| conflicting.contains(*key)) else {
                return true;
            };
            if unit.subject != Some(*key) {
                issues.push(Issue {
                    file: unit.file,
                    layer: unit.layer.clone(),
                    osm_type: unit.subject.map(|s| s.0),
                    osm_id: unit.subject.map(|s| s.1),
                    reason: format!(
                        "it changes {} {}, which another edits file changes differently",
                        key.0.name(),
                        key.1
                    ),
                });
            }
            false
        })
        .collect();
    (kept, conflicts)
}

/// The objects the units touch, by type.
fn interest(units: &[Unit]) -> Interest {
    let mut interest = Interest::default();
    for unit in units {
        for &(kind, id) in unit.edits.keys() {
            match kind {
                OsmType::Node => interest.nodes.insert(id),
                OsmType::Way => interest.ways.insert(id),
                OsmType::Relation => interest.relations.insert(id),
            };
        }
        interest.nodes.extend(unit.orphans.iter().copied());
        let refs = unit
            .edits
            .values()
            .filter_map(|e| e.nodes.as_ref())
            .flatten()
            .chain(unit.new_ways.iter().flat_map(|w| &w.nodes));
        for node in refs {
            if let NodeRef::Existing(id) = node {
                interest.nodes.insert(*id);
            }
        }
        if let Some((way, _)) = &unit.way_nodes_before {
            interest.ways.insert(*way);
        }
    }
    interest
}

fn tags(map: &diff::TagMap) -> Tags {
    map.iter().collect()
}

/// The change as osm-pbf-ingest applies it, with the new objects' negative
/// ids made local ones: `first[type]` and up.
fn change_set(change: &Change, first: [i64; 3]) -> ChangeSet {
    let id = |kind: OsmType, id: i64| {
        if id < 0 {
            first[kind.index()] + (-id - 1)
        } else {
            id
        }
    };
    let object = |object: &Object| match object {
        Object::Node {
            id: node,
            position,
            tags: t,
        } => OsmObject::Node(OsmNode {
            id: id(OsmType::Node, *node),
            version: 0,
            decimicro_lat: position.lat,
            decimicro_lon: position.lon,
            tags: tags(t),
        }),
        Object::Way {
            id: way,
            nodes,
            tags: t,
        } => OsmObject::Way(OsmWay {
            id: id(OsmType::Way, *way),
            version: 0,
            node_ids: nodes.iter().map(|n| id(OsmType::Node, *n)).collect(),
            tags: tags(t),
        }),
        Object::Relation {
            id: relation,
            members,
            tags: t,
        } => OsmObject::Relation(OsmRelation {
            id: id(OsmType::Relation, *relation),
            version: 0,
            members: members
                .iter()
                .map(|m| NormalizedRelationMember {
                    member_type: match m.kind {
                        OsmType::Node => RelationMemberType::Node,
                        OsmType::Way => RelationMemberType::Way,
                        OsmType::Relation => RelationMemberType::Relation,
                    },
                    member_id: id(m.kind, m.id),
                    role: Role::new(&m.role),
                })
                .collect(),
            tags: tags(t),
        }),
    };
    let mut set = ChangeSet::new();
    for created in &change.create {
        set.insert(ChangeAction::Create, object(created));
    }
    for modified in &change.modify {
        set.insert(ChangeAction::Modify, object(&modified.after));
    }
    for deleted in &change.delete {
        set.insert(ChangeAction::Delete, object(deleted));
    }
    set
}

/// Applies the edits in `request.edits` to `request.extract`: see the
/// [module docs](self) and `docs/osm-edits.md`. Progress stages: `read`
/// (the edits files), `scan` (the extract) and `write`. A cancel returns
/// [`CompileError::Cancelled`]; then, as on any error, no output is left.
pub fn run_osm_edits(
    request: &OsmEditsRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<OsmEditsReport, CompileError> {
    let started = Instant::now();
    validate(request)?;
    let threads = request
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| CompileError::other(e.to_string()))?;
    let check = || {
        if cancelled() {
            Err(CompileError::Cancelled)
        } else {
            Ok(())
        }
    };

    progress("read", "Reading the edits", Some(0.0));
    let mut files = Vec::with_capacity(request.edits.len());
    for (index, path) in request.edits.iter().enumerate() {
        check()?;
        files.push(
            read::read(path)
                .map_err(|e| CompileError::InvalidRequest(format!("{}: {e}", path.display())))?,
        );
        progress(
            "read",
            "Reading the edits",
            Some((index + 1) as f64 / request.edits.len() as f64),
        );
    }
    let mut warnings = source_warnings(request, &files);
    let wanted = diff::new_positions(&files);
    let mut snap = HashMap::new();
    for path in &request.edits {
        read::nodes_at(path, &wanted, &mut snap)
            .map_err(|e| CompileError::InvalidRequest(format!("{}: {e}", path.display())))?;
    }
    let mut issues = Vec::new();
    let mut units = Vec::new();
    for (index, file) in files.iter().enumerate() {
        units.extend(diff::diff_file(index, file, &snap, &mut issues));
    }
    drop(files);
    let (units, conflicts) = settle(units, request.edits.len(), &mut issues);
    check()?;

    progress(
        "scan",
        "Reading what the edits touch in the extract",
        Some(0.0),
    );
    let interest = interest(&units);
    let wanted = [
        interest.nodes.clone(),
        interest.ways.clone(),
        interest.relations.clone(),
    ];
    let ids = ids::scan(&request.extract, &wanted, &pool, cancelled).map_err(|e| {
        if cancelled() {
            CompileError::Cancelled
        } else {
            CompileError::InvalidRequest(e)
        }
    })?;
    check()?;
    let context = context::read(
        &request.extract,
        interest,
        threads,
        &mut |fraction| {
            progress(
                "scan",
                "Reading what the edits touch in the extract",
                fraction,
            );
        },
        cancelled,
    )?;
    let mut applied = Vec::with_capacity(units.len());
    for unit in units {
        match change::check(&unit, &context, &ids) {
            Ok(()) => applied.push(unit),
            Err(reason) => issues.push(Issue {
                file: unit.file,
                layer: unit.layer.clone(),
                osm_type: unit.subject.map(|s| s.0),
                osm_id: unit.subject.map(|s| s.1),
                reason,
            }),
        }
    }
    let built = change::build(&applied, &context, &ids);
    let change = built.change;
    let first = std::array::from_fn(|kind| (ids.max[kind] + 1).max(LOCAL_ID_BASE));
    let (upload, filter) = change::upload_change(&change, LOCAL_ID_BASE);
    let mut notes: Vec<Issue> = built.notes;
    if request.upload_change_output.is_some() && !filter.local.is_empty() {
        warnings.push(format!(
            "the upload change leaves out {} changes to objects an earlier osm-edits run \
             created in the extract (ids from {LOCAL_ID_BASE}), which OSM does not have: \
             upload that run's change first, then extract the layers again from OSM data",
            filter.local.len()
        ));
    }
    check()?;

    let mut report = OsmEditsReport {
        created: OsmObjectCounts::of(change.create.iter()),
        modified: OsmObjectCounts::of(change.modify.iter().map(|m| &m.after)),
        deleted: OsmObjectCounts::of(change.delete.iter()),
        skipped: Vec::new(),
        notes: Vec::new(),
        conflicts: conflicts
            .into_iter()
            .map(|(kind, id, files)| OsmEditConflict {
                osm_type: kind.name().to_string(),
                osm_id: id,
                files: files.iter().map(|f| request.edits[*f].clone()).collect(),
            })
            .collect(),
        warnings,
        upload_changes: (upload.create.len() + upload.modify.len() + upload.delete.len()) as u64,
        field_only: filter.field_only,
        output: None,
        change_output: None,
        upload_change_output: None,
        dry_run: request.dry_run,
        seconds: 0.0,
    };
    issues.sort_by_key(|i| i.file);
    notes.sort_by_key(|i| i.file);
    report.skipped = issues.into_iter().map(|i| i.public(request)).collect();
    report.notes = notes.into_iter().map(|i| i.public(request)).collect();

    if !request.dry_run {
        progress("write", "Writing the edited extract", None);
        let mut written: Vec<PathBuf> = Vec::new();
        let result = write_outputs(
            request,
            &change,
            &upload,
            &ids.versions,
            first,
            &pool,
            &mut written,
            cancelled,
        );
        if let Err(error) = result {
            for path in written {
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
        report.output.clone_from(&request.output);
        report.change_output.clone_from(&request.change_output);
        report
            .upload_change_output
            .clone_from(&request.upload_change_output);
    }
    report.seconds = started.elapsed().as_secs_f64();
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn write_outputs(
    request: &OsmEditsRequest,
    change: &Change,
    upload: &Change,
    versions: &HashMap<(OsmType, i64), u32>,
    first: [i64; 3],
    pool: &rayon::ThreadPool,
    written: &mut Vec<PathBuf>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), CompileError> {
    for (path, change) in [
        (&request.change_output, change),
        (&request.upload_change_output, upload),
    ] {
        if let Some(path) = path {
            osc::write(path, &osc::to_xml(change, versions)).map_err(CompileError::other)?;
            written.push(path.clone());
        }
        if cancelled() {
            return Err(CompileError::Cancelled);
        }
    }
    let Some(output) = &request.output else {
        return Ok(());
    };
    let set = change_set(change, first);
    let options = ApplyOptions {
        writing_program: Some(concat!("osm-tile-compiler ", env!("CARGO_PKG_VERSION")).to_string()),
        ..ApplyOptions::default()
    };
    write_beside(output, |partial| {
        let base = pool.install(|| BaseIndex::scan(&request.extract, false))?;
        if cancelled() {
            return Err("cancelled".into());
        }
        pool.install(|| osm_pbf_ingest::changes::apply_changes(&base, &set, partial, &options))
            .map(|_| ())
    })
    .map_err(|message| {
        if cancelled() {
            CompileError::Cancelled
        } else {
            CompileError::classify(message, None)
        }
    })?;
    written.push(output.clone());
    Ok(())
}
