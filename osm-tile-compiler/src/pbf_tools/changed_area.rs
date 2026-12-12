//! `changed-area`: where a set of change files changes the map, as GeoJSON
//! boxes and optionally the `z/x/y` tiles they reach, without writing the
//! updated PBF (`osm_pbf_ingest::changes::changed_area_with`). The change
//! files and replication diffs are read and clipped as `update` reads them.

use super::{Job, PendingOutput, run_job};
use crate::tile_list::{self, CHANGED_TILE_BUFFER_PIXELS, Degrees};
use crate::updates::{
    ChangeSources, ClipTo, DEFAULT_MAX_DIFFS, Replication, UpdateEvent, area_options, read_changes,
    tile_clip,
};
use crate::{CompileBounds, CompileError, ZoomRange};
use osm_pbf_ingest::changes::{BaseIndex, changed_area_with};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// How far a box with no width or height is widened, in degrees (the
/// precision OSM stores), so that it is a valid polygon.
const POINT_EXTENT: f64 = 1e-7;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangedAreaRequest {
    /// The PBF the changes apply to.
    pub input: PathBuf,
    /// Change files (`.osc`, `.osc.gz`), oldest first.
    #[serde(default)]
    pub changes: Vec<PathBuf>,
    /// `header`, `minute`, `hour`, `day` or a replication server's URL: also
    /// read the diffs since the input's header, as `update --replication`
    /// does.
    #[serde(default)]
    pub replication: Option<String>,
    /// The last diff to read [default: the server's latest].
    #[serde(default)]
    pub until: Option<u64>,
    /// [default: 2000]
    #[serde(default)]
    pub max_diffs: Option<u64>,
    /// Keep the changes in this box (`{"north", "south", "east", "west"}`,
    /// degrees) [default: the input's header box].
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// Keep every change: for diffs already cut to the input's region.
    #[serde(default)]
    pub no_clip: bool,
    /// The GeoJSON file of boxes.
    pub output: PathBuf,
    /// Also write the tiles the boxes reach, one `z/x/y` per line.
    #[serde(default)]
    pub tiles: Option<PathBuf>,
    /// The tiles' zoom, or with `minZoom` the highest [default: 14].
    #[serde(default)]
    pub zoom: Option<u8>,
    /// The tiles' lowest zoom [default: `zoom`].
    #[serde(default)]
    pub min_zoom: Option<u8>,
    /// Replace existing outputs.
    #[serde(default)]
    pub overwrite: bool,
    /// [default: every core]
    #[serde(default)]
    pub threads: Option<usize>,
}

impl ChangedAreaRequest {
    pub fn new(input: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            changes: Vec::new(),
            replication: None,
            until: None,
            max_diffs: None,
            bounds: None,
            no_clip: false,
            output: output.into(),
            tiles: None,
            zoom: None,
            min_zoom: None,
            overwrite: false,
            threads: None,
        }
    }
}

/// The tile list a [`ChangedAreaRequest`] asked for.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedTilesSummary {
    pub output: PathBuf,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub tiles: u64,
    /// Tiles at each zoom, from zoom 0.
    pub tiles_per_zoom: Vec<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedAreaReport {
    pub input: PathBuf,
    pub output: PathBuf,
    pub change_files: usize,
    /// The replication server asked, when there was one.
    pub replication_url: Option<String>,
    /// The diffs read, first and last sequence number.
    pub diffs: Option<[u64; 2]>,
    /// Changes in the files and diffs, and those the clip kept.
    pub changes_read: usize,
    pub changes_kept: usize,
    /// The kept changes by kind: the latest state of each changed object.
    pub nodes_changed: usize,
    pub ways_changed: usize,
    pub relations_changed: usize,
    pub deletions: usize,
    /// Boxes found, before and after each change; the GeoJSON holds each
    /// distinct box once.
    pub boxes: usize,
    pub features: usize,
    /// The box around them all, west, south, east, north.
    pub bounds: Option<[f64; 4]>,
    /// Ways the changes don't hold whose node moved.
    pub ways_moved: usize,
    /// Multipolygons and boundaries the changes don't hold whose member
    /// changed.
    pub relations_moved: usize,
    /// Ways in two or more routes, whose routes a changed relation can
    /// reorder.
    pub ways_reordered: usize,
    /// Nodes a box needed that neither the input nor the changes place.
    pub nodes_missing: usize,
    pub tiles: Option<ChangedTilesSummary>,
    pub seconds: f64,
}

/// Reads the input's block layout (stage `scan`), the changes (stage
/// `read_changes`, the share of files and diffs read), finds the boxes
/// (stage `changed_area`), and writes them (stage `write`).
pub fn run_changed_area(
    request: &ChangedAreaRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<ChangedAreaReport, CompileError> {
    let started = Instant::now();
    if !request.input.is_file() {
        return Err(CompileError::InvalidRequest(format!(
            "{} does not exist",
            request.input.display()
        )));
    }
    let replication = request
        .replication
        .as_deref()
        .map(Replication::parse)
        .transpose()
        .map_err(CompileError::InvalidRequest)?;
    if request.changes.is_empty() && replication.is_none() {
        return Err(CompileError::InvalidRequest(
            "no change files and no replication server given".into(),
        ));
    }
    if replication.is_none() && (request.until.is_some() || request.max_diffs.is_some()) {
        return Err(CompileError::InvalidRequest(
            "until and maxDiffs need a replication server".into(),
        ));
    }
    for file in &request.changes {
        if !file.is_file() {
            return Err(CompileError::InvalidRequest(format!(
                "change file {} does not exist",
                file.display()
            )));
        }
    }
    let clip = match (request.bounds, request.no_clip) {
        (Some(_), true) => {
            return Err(CompileError::InvalidRequest(
                "bounds and noClip cannot be combined".into(),
            ));
        }
        (
            Some(CompileBounds {
                north,
                south,
                east,
                west,
            }),
            false,
        ) => {
            if !(south < north && west != east) {
                return Err(CompileError::InvalidRequest(format!(
                    "bounds {west} {south} {east} {north} are not west, south, east, north"
                )));
            }
            ClipTo::Bounds(CompileBounds::new(north, south, east, west))
        }
        (None, true) => ClipTo::Nothing,
        (None, false) => ClipTo::HeaderBounds { fallback: None },
    };
    let max_zoom = request.zoom.unwrap_or(ZoomRange::DEFAULT_MAX_ZOOM);
    let zooms = ZoomRange::new(request.min_zoom.unwrap_or(max_zoom), max_zoom)?;
    if request.tiles.is_none() && (request.zoom.is_some() || request.min_zoom.is_some()) {
        return Err(CompileError::InvalidRequest(
            "zoom and minZoom choose the zooms of the tile list".into(),
        ));
    }
    let output = PendingOutput::new(&request.output, request.overwrite)?;
    let tiles_output = request
        .tiles
        .as_deref()
        .map(|path| PendingOutput::new(path, request.overwrite))
        .transpose()?;
    let sources = ChangeSources {
        files: &request.changes,
        replication: replication.as_ref(),
        until: request.until,
        max_diffs: request.max_diffs.unwrap_or(DEFAULT_MAX_DIFFS),
        clip,
    };
    let mut report = run_job(request.threads, progress, cancelled, |job| {
        find(
            request,
            &sources,
            zooms,
            &output,
            tiles_output.as_ref(),
            job,
        )
    })?;
    output.commit()?;
    if let Some(tiles) = tiles_output {
        tiles.commit()?;
    }
    report.seconds = started.elapsed().as_secs_f64();
    Ok(report)
}

fn find(
    request: &ChangedAreaRequest,
    sources: &ChangeSources<'_>,
    zooms: ZoomRange,
    output: &PendingOutput,
    tiles_output: Option<&PendingOutput>,
    job: &Job,
) -> Result<ChangedAreaReport, CompileError> {
    job.report(
        "scan",
        format!("Reading the blocks of {}", request.input.display()),
        None,
    );
    let clipping = sources.clip != ClipTo::Nothing;
    let base = BaseIndex::scan(&request.input, clipping).map_err(|message| {
        CompileError::InvalidRequest(format!("{}: {message}", request.input.display()))
    })?;
    job.check()?;
    let mut on_event = |event: UpdateEvent<'_>| match event {
        UpdateEvent::Replication {
            url,
            latest,
            first,
            last,
        } => job.report(
            "read_changes",
            if first > last {
                format!("{url} is at {latest}: nothing newer than the input")
            } else {
                format!("{url} is at {latest}: reading diffs {first} to {last}")
            },
            None,
        ),
        UpdateEvent::Read {
            name,
            index,
            total,
            report,
        } => job.report(
            "read_changes",
            format!(
                "[{}/{total}] {name}: kept {} of {} changes",
                index + 1,
                report.kept,
                report.objects
            ),
            Some((index + 1) as f64 / total.max(1) as f64),
        ),
        UpdateEvent::Scanned { .. } | UpdateEvent::Applying { .. } => {}
    };
    let read = read_changes(&base, &request.input, sources, &mut on_event, &|| {
        job.check()
    })?;
    job.check()?;
    job.report(
        "changed_area",
        format!("Finding where {} changes reach", read.changes.len()),
        None,
    );
    let area =
        changed_area_with(&base, &read.changes, area_options()).map_err(CompileError::other)?;
    job.check()?;
    job.report(
        "write",
        format!("Writing {}", request.output.display()),
        None,
    );
    let boxes: Vec<Degrees> = area
        .boxes
        .iter()
        .map(|b| Degrees {
            west: b.west,
            south: b.south,
            east: b.east,
            north: b.north,
        })
        .collect();
    let features = write_geojson(output.partial(), &boxes)?;
    let tiles = match (tiles_output, &request.tiles) {
        (Some(tiles_output), Some(path)) => {
            let tiles = tile_list::tiles_reached(
                &boxes,
                zooms,
                CHANGED_TILE_BUFFER_PIXELS,
                tile_clip(sources.clip, &base),
            );
            let mut tiles_per_zoom = vec![0; usize::from(zooms.max()) + 1];
            for (zoom, _, _) in &tiles {
                tiles_per_zoom[usize::from(*zoom)] += 1;
            }
            let count =
                tile_list::write(tiles_output.partial(), tiles).map_err(CompileError::other)?;
            Some(ChangedTilesSummary {
                output: path.clone(),
                min_zoom: zooms.min(),
                max_zoom: zooms.max(),
                tiles: count,
                tiles_per_zoom,
            })
        }
        _ => None,
    };
    let counts = read.changes.counts();
    let bounds = boxes.iter().fold(None, |bounds: Option<[f64; 4]>, b| {
        Some(match bounds {
            None => [b.west, b.south, b.east, b.north],
            Some([w, s, e, n]) => [w.min(b.west), s.min(b.south), e.max(b.east), n.max(b.north)],
        })
    });
    Ok(ChangedAreaReport {
        input: request.input.clone(),
        output: request.output.clone(),
        change_files: request.changes.len(),
        replication_url: read.replication_url,
        diffs: read.diffs,
        changes_read: read.read,
        changes_kept: read.kept,
        nodes_changed: counts.nodes,
        ways_changed: counts.ways,
        relations_changed: counts.relations,
        deletions: counts.deletions,
        boxes: boxes.len(),
        features,
        bounds,
        ways_moved: area.ways_moved,
        relations_moved: area.relations_moved,
        ways_reordered: area.ways_reordered,
        nodes_missing: area.nodes_missing,
        tiles,
        seconds: 0.0,
    })
}

/// Writes each distinct box once as a GeoJSON polygon, west to east, and
/// returns how many. A box with no width or height (a node, a straight
/// way) is widened by [`POINT_EXTENT`] and has `"point": true` or
/// `"line": true`.
fn write_geojson(path: &Path, boxes: &[Degrees]) -> Result<usize, CompileError> {
    let mut distinct: Vec<[f64; 4]> = boxes
        .iter()
        .map(|b| [b.west, b.south, b.east, b.north])
        .collect();
    distinct.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    distinct.dedup();
    let file = std::fs::File::create(path)
        .map_err(|e| CompileError::other(format!("Failed to create {}: {e}", path.display())))?;
    let mut out = BufWriter::new(file);
    let round = |value: f64| (value * 1e7).round() / 1e7;
    let mut write = || -> std::io::Result<()> {
        out.write_all(b"{\"type\":\"FeatureCollection\",\"features\":[\n")?;
        for (index, [west, south, east, north]) in distinct.iter().copied().enumerate() {
            let flat = (east - west == 0.0, north - south == 0.0);
            let (west, east) = if flat.0 {
                (west - POINT_EXTENT, east + POINT_EXTENT)
            } else {
                (west, east)
            };
            let (south, north) = if flat.1 {
                (south - POINT_EXTENT, north + POINT_EXTENT)
            } else {
                (south, north)
            };
            let (west, south, east, north) = (round(west), round(south), round(east), round(north));
            let feature = json!({
                "type": "Feature",
                "id": index,
                "properties": {
                    "id": index,
                    "point": flat.0 && flat.1,
                    "line": flat.0 != flat.1,
                },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [west, south], [east, south], [east, north], [west, north], [west, south]
                    ]],
                },
            });
            if index > 0 {
                out.write_all(b",\n")?;
            }
            serde_json::to_writer(&mut out, &feature)?;
        }
        out.write_all(b"\n]}\n")?;
        out.flush()
    };
    write().map_err(|e| CompileError::other(format!("Failed to write {}: {e}", path.display())))?;
    Ok(distinct.len())
}
