//! `pbf-clip`: a box or polygon cut out of a PBF, optionally keeping only
//! what a tag filter accepts, written as a new sorted PBF
//! (`osm_pbf_ingest::extract`), as `osmium extract --strategy complete_ways`
//! and `osmium tags-filter` write them.

use super::{PendingOutput, ingest_error, run_job};
use crate::{CompileArea, CompileBounds, CompileError, TagFilters};
use osm_pbf_ingest::blob_index::PbfHeaderBounds;
use osm_pbf_ingest::extract::{ExtractOptions, References, Region, extract_pbf};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;

/// What a clip adds to the objects the region and the filters keep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PbfReferences {
    /// Nothing: a way crossing the edge keeps only its nodes inside.
    None,
    /// Every node of every kept way, so that no way is cut short.
    #[default]
    WayNodes,
    /// Also every member way, with its nodes, of every kept multipolygon,
    /// so that areas stay closed.
    Multipolygons,
}

impl PbfReferences {
    /// `none`, `way-nodes` or `multipolygons`.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "none" => Ok(Self::None),
            "way-nodes" => Ok(Self::WayNodes),
            "multipolygons" => Ok(Self::Multipolygons),
            _ => Err(format!(
                "unknown references '{text}': give none, way-nodes or multipolygons"
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PbfClipRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    /// The box to keep, as the C ABI's other requests give it
    /// (`{"north", "south", "east", "west"}`, degrees); `west > east`
    /// crosses the antimeridian.
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// A GeoJSON or Osmosis `.poly` polygon, as `compile --polygon` reads.
    #[serde(default)]
    pub polygon: Option<PathBuf>,
    /// Tag filters, OR'ed; each an AND of comma-separated terms (`key`,
    /// `key=value`, `key=v1|v2`, `key!=value`, `!key`, `key=*`).
    #[serde(default)]
    pub filters: Vec<String>,
    #[serde(default)]
    pub references: PbfReferences,
    /// Replace an existing output.
    #[serde(default)]
    pub overwrite: bool,
    /// [default: every core]
    #[serde(default)]
    pub threads: Option<usize>,
}

impl PbfClipRequest {
    pub fn new(input: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            output: output.into(),
            bounds: None,
            polygon: None,
            filters: Vec::new(),
            references: PbfReferences::default(),
            overwrite: false,
            threads: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PbfClipReport {
    pub input: PathBuf,
    pub output: PathBuf,
    /// The box written to the output's header: the region's, or the input's
    /// without one.
    pub bounds: Option<[f64; 4]>,
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    /// Blocks copied unchanged, all of whose objects were kept.
    pub blobs_copied: usize,
    pub blobs_written: usize,
    /// The output is sorted by type then id (the input was).
    pub sorted: bool,
    pub output_bytes: u64,
    pub seconds: f64,
}

/// Cuts `request.input` down to its region and filters. Stages: `nodes`,
/// `ways`, `relations`, `member_ways` (multipolygon members only) and
/// `write`, each with the share of its blocks read.
pub fn run_pbf_clip(
    request: &PbfClipRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<PbfClipReport, CompileError> {
    let started = Instant::now();
    if !request.input.is_file() {
        return Err(CompileError::InvalidRequest(format!(
            "{} does not exist",
            request.input.display()
        )));
    }
    if request.input == request.output {
        return Err(CompileError::InvalidRequest(
            "the output must not be the input".into(),
        ));
    }
    let region = match (request.bounds, &request.polygon) {
        (Some(_), Some(_)) => {
            return Err(CompileError::InvalidRequest(
                "give bounds or a polygon, not both".into(),
            ));
        }
        (Some(b), None) => Region::Bounds(check_bounds([b.west, b.south, b.east, b.north])?),
        (None, Some(path)) => Region::Polygon(rings(&CompileArea::read(path)?)),
        (None, None) if request.filters.is_empty() => {
            return Err(CompileError::InvalidRequest(
                "a clip needs bounds, a polygon or a filter".into(),
            ));
        }
        (None, None) => Region::All,
    };
    let filter = TagFilters::parse(&request.filters)?;
    let mut options = ExtractOptions::new()
        .region(region)
        .references(match request.references {
            PbfReferences::None => References::None,
            PbfReferences::WayNodes => References::WayNodes,
            PbfReferences::Multipolygons => References::Multipolygons,
        })
        .writing_program(concat!("osm-tile-compiler ", env!("CARGO_PKG_VERSION")));
    if !filter.is_empty() {
        options = options.keep(move |_, tags| filter.matches(tags));
    }
    let output = PendingOutput::new(&request.output, request.overwrite)?;
    let report = run_job(request.threads, progress, cancelled, |job| {
        extract_pbf(
            &request.input,
            output.partial(),
            &options,
            |report| {
                let stage = report.stage.as_str();
                job.report(
                    stage,
                    format!(
                        "Clipping, {}: {} of {} blocks",
                        stage.replace('_', " "),
                        report.blobs_read,
                        report.blobs_total
                    ),
                    Some(report.fraction()),
                );
            },
            || job.is_cancelled(),
        )
        .map_err(|message| {
            if message.contains("needs features") {
                CompileError::InvalidRequest(message)
            } else {
                ingest_error(job, message)
            }
        })
    })?;
    output.commit()?;
    let header = osm_pbf_ingest::blob_index::PbfBlobIndex::scan(&request.output)
        .map_err(|e| CompileError::other(e.to_string()))?;
    Ok(PbfClipReport {
        input: request.input.clone(),
        output: request.output.clone(),
        bounds: header
            .header()
            .bounds
            .map(|b| [b.west, b.south, b.east, b.north]),
        nodes: report.nodes,
        ways: report.ways,
        relations: report.relations,
        blobs_copied: report.blobs_copied,
        blobs_written: report.blobs_written,
        sorted: report.sorted,
        output_bytes: report.output_bytes,
        seconds: started.elapsed().as_secs_f64(),
    })
}

fn check_bounds([west, south, east, north]: [f64; 4]) -> Result<PbfHeaderBounds, CompileError> {
    let valid = [west, south, east, north].iter().all(|v| v.is_finite())
        && west != east
        && south < north
        && (-180.0..=180.0).contains(&west)
        && (-180.0..=180.0).contains(&east)
        && (-90.0..=90.0).contains(&south)
        && (-90.0..=90.0).contains(&north);
    if !valid {
        return Err(CompileError::InvalidRequest(format!(
            "bounds {west} {south} {east} {north} are not west, south, east, north in degrees"
        )));
    }
    Ok(PbfHeaderBounds {
        west,
        south,
        east,
        north,
    })
}

/// Every ring of every polygon. A ring running past ±180 is also given
/// shifted by 360 degrees, so the part across the antimeridian is inside
/// too.
fn rings(area: &CompileArea) -> Vec<Vec<[f64; 2]>> {
    let mut rings = Vec::new();
    for polygon in area.polygons() {
        for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
            let points: Vec<[f64; 2]> = ring.coords().map(|c| [c.x, c.y]).collect();
            let (west, east) = points
                .iter()
                .fold((f64::MAX, f64::MIN), |(w, e), p| (w.min(p[0]), e.max(p[0])));
            if east > 180.0 {
                rings.push(points.iter().map(|p| [p[0] - 360.0, p[1]]).collect());
            }
            if west < -180.0 {
                rings.push(points.iter().map(|p| [p[0] + 360.0, p[1]]).collect());
            }
            rings.push(points);
        }
    }
    rings
}
