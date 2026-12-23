//! Contour lines as vector tiles: each tile's heights are warped from the
//! sources with a margin, traced with marching squares, clipped to the
//! tile and its buffer, simplified, and written as an MVT layer `contour`
//! with `ele` (metres) and `level` (1 on major lines, 0 on minor ones).

use crate::archive::{ArchiveFormat, ArchiveInfo, TileFormat, TileSink};
use crate::crs::Crs;
use crate::dem::{DemProgress, expand_sources, mosaic_metadata, open_sources};
use crate::mercator::{self, Tile, bounds_from_lonlat, bounds_to_lonlat, tile_range};
use crate::source::{RasterSource, SourceInfo, SourceOptions};
use crate::warp::{Grid, Resampling, WarpOptions, WarpStats, warp};
use crate::{RasterError, Result};
use rayon::prelude::*;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// [`run`]'s error when the area is too flat for a line.
pub const NO_LINES: &str = "the sources hold no contour lines at these zooms and intervals";

/// Pixels of height per tile side, and the margin warped around them so
/// lines continue across tile edges.
const GRID: usize = 256;
const MARGIN: usize = 8;
/// MVT coordinates per tile side, and per pixel.
const EXTENT: f64 = 4096.0;
const UNITS: f64 = EXTENT / GRID as f64;
/// How far lines reach past the tile edge, in pixels (64 MVT units).
const BUFFER: f64 = 4.0;

/// The vertical spacing of the lines.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intervals {
    /// By zoom: 100 m (major every 500 m) at z9, 50/250 at z10, 25/100 at
    /// z11, 20/100 at z12 and 10/50 from z13.
    Auto,
    /// The same at every zoom: minor and major spacing in metres.
    Fixed { minor: f64, major: f64 },
}

impl Intervals {
    /// `auto`, `MINOR` or `MINOR:MAJOR` (metres); without a major spacing,
    /// every fifth line is major.
    pub fn parse(text: &str) -> Option<Self> {
        if text == "auto" {
            return Some(Self::Auto);
        }
        let (minor, major) = match text.split_once(':') {
            Some((a, b)) => (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?),
            None => {
                let minor = text.parse::<f64>().ok()?;
                (minor, minor * 5.0)
            }
        };
        (minor.is_finite() && minor > 0.0 && major.is_finite() && major >= minor)
            .then_some(Self::Fixed { minor, major })
    }

    /// Minor and major spacing at a zoom.
    pub fn at(self, zoom: u8) -> (f64, f64) {
        match self {
            Self::Fixed { minor, major } => (minor, major),
            Self::Auto => match zoom {
                0..=8 => (200.0, 1000.0),
                9 => (100.0, 500.0),
                10 => (50.0, 250.0),
                11 => (25.0, 100.0),
                12 => (20.0, 100.0),
                _ => (10.0, 50.0),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContourOptions {
    /// As [`crate::dem::DemOptions::sources`] takes them.
    pub sources: Vec<String>,
    pub output: PathBuf,
    pub archive: Option<ArchiveFormat>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Only this WGS84 box.
    pub bounds: Option<[f64; 4]>,
    pub intervals: Intervals,
    /// Lines are simplified to within this many pixels of the traced ones.
    pub simplify: f64,
    /// The MVT layer's name.
    pub layer: String,
    pub resampling: Resampling,
    pub source: SourceOptions,
    pub cache_mib: usize,
    pub threads: Option<usize>,
    pub scratch: Option<PathBuf>,
    pub name: Option<String>,
    pub attribution: Option<String>,
}

impl Default for ContourOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            output: PathBuf::from("contours.pmtiles"),
            archive: None,
            min_zoom: 9,
            max_zoom: 14,
            bounds: None,
            intervals: Intervals::Auto,
            simplify: 0.5,
            layer: "contour".into(),
            resampling: Resampling::Bilinear,
            source: SourceOptions::default(),
            cache_mib: 1024,
            threads: None,
            scratch: None,
            name: None,
            attribution: None,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ContourReport {
    pub output: PathBuf,
    pub archive: ArchiveFormat,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub bounds: [f64; 4],
    pub sources: usize,
    /// Tiles holding lines.
    pub tiles: u64,
    /// Tiles looked at.
    pub tiles_checked: u64,
    pub lines: u64,
    pub bytes: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub seconds: f64,
    /// The blend width, in metres; 0 when sources switch at once.
    pub blend: f64,
    /// Each source opened, in priority order.
    pub source_info: Vec<SourceInfo>,
}

/// A polyline in pixel coordinates of the tile (0..256 inside it).
type Polyline = Vec<(f64, f64)>;

/// Cuts a polyline to the box `[lo, hi]²`, as one or more polylines.
fn clip(line: &[(f64, f64)], lo: f64, hi: f64) -> Vec<Polyline> {
    let inside = |p: (f64, f64)| p.0 >= lo && p.0 <= hi && p.1 >= lo && p.1 <= hi;
    // Liang–Barsky on one segment: the part inside, as parameters.
    let cut = |a: (f64, f64), b: (f64, f64)| -> Option<(f64, f64)> {
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        for (p, q) in [
            (-dx, a.0 - lo),
            (dx, hi - a.0),
            (-dy, a.1 - lo),
            (dy, hi - a.1),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
            }
        }
        (t0 <= t1).then_some((t0, t1))
    };
    let mut out = Vec::new();
    let mut current: Polyline = Vec::new();
    for pair in line.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if inside(a) && inside(b) {
            if current.is_empty() {
                current.push(a);
            }
            current.push(b);
            continue;
        }
        match cut(a, b) {
            Some((t0, t1)) => {
                let at = |t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                if current.is_empty() || t0 > 0.0 {
                    if current.len() > 1 {
                        out.push(std::mem::take(&mut current));
                    }
                    current = vec![at(t0)];
                }
                current.push(at(t1));
                if t1 < 1.0 {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => {
                if current.len() > 1 {
                    out.push(std::mem::take(&mut current));
                }
                current.clear();
            }
        }
    }
    if current.len() > 1 {
        out.push(current);
    }
    out
}

/// Douglas–Peucker: the points of `line` that keep it within `tolerance`.
fn simplify(line: &[(f64, f64)], tolerance: f64) -> Polyline {
    if line.len() < 3 || tolerance <= 0.0 {
        return line.to_vec();
    }
    let mut keep = vec![false; line.len()];
    keep[0] = true;
    keep[line.len() - 1] = true;
    let mut stack = vec![(0, line.len() - 1)];
    while let Some((first, last)) = stack.pop() {
        let (a, b) = (line[first], line[last]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = dx.hypot(dy);
        let mut worst = (0.0, 0);
        for (i, p) in line.iter().enumerate().take(last).skip(first + 1) {
            let distance = if length == 0.0 {
                (p.0 - a.0).hypot(p.1 - a.1)
            } else {
                ((p.0 - a.0) * dy - (p.1 - a.1) * dx).abs() / length
            };
            if distance > worst.0 {
                worst = (distance, i);
            }
        }
        if worst.0 > tolerance {
            keep[worst.1] = true;
            stack.push((first, worst.1));
            stack.push((worst.1, last));
        }
    }
    line.iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

/// Splits a polyline where it passes cells with no data, so lines do not
/// trace the edges of holes. `heights` is the warped grid, `size` its side,
/// and the polyline is in tile pixels (the grid's minus the margin).
fn split_at_holes(line: &[(f64, f64)], heights: &[f64], size: usize) -> Vec<Polyline> {
    let hole = |p: (f64, f64)| {
        if !(p.0.is_finite() && p.1.is_finite()) {
            return true;
        }
        let (gx, gy) = (p.0 + MARGIN as f64, p.1 + MARGIN as f64);
        let (c, r) = (gx.floor() as isize, gy.floor() as isize);
        (-1..=1).any(|dr| {
            (-1..=1).any(|dc| {
                let (cc, rr) = (c + dc, r + dr);
                cc >= 0
                    && rr >= 0
                    && (cc as usize) < size
                    && (rr as usize) < size
                    && heights[rr as usize * size + cc as usize].is_nan()
            })
        })
    };
    let mut out = Vec::new();
    let mut current = Vec::new();
    for &p in line {
        if hole(p) {
            if current.len() > 1 {
                out.push(std::mem::take(&mut current));
            }
            current.clear();
        } else {
            current.push(p);
        }
    }
    if current.len() > 1 {
        out.push(current);
    }
    out
}

/// The encoded (uncompressed) MVT of a tile's contour lines, and their
/// count; `None` when it has none.
fn contour_tile(
    sources: &[&RasterSource],
    tile: Tile,
    options: &ContourOptions,
    warp_options: &WarpOptions,
) -> Result<Option<(Vec<u8>, u64)>> {
    use fast_mvt::{MvtCoord, MvtGeomType, MvtTileBuilder};
    let size = GRID + 2 * MARGIN;
    let [west, _, east, north] = tile.bounds();
    let pixel = (east - west) / GRID as f64;
    let grid = Grid {
        origin: (west - MARGIN as f64 * pixel, north + MARGIN as f64 * pixel),
        pixel: (pixel, -pixel),
        width: size,
        height: size,
    };
    let mut stats = WarpStats::default();
    let Some(heights) = warp(sources, &Crs::WebMercator, &grid, warp_options, &mut stats)? else {
        return Ok(None);
    };
    let heights: Vec<f64> = heights.into_iter().map(f64::from).collect();
    let (low, high) = heights
        .iter()
        .filter(|h| !h.is_nan())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &h| {
            (lo.min(h), hi.max(h))
        });
    if low > high {
        return Ok(None);
    }
    let (minor, major) = options.intervals.at(tile.z);
    let first = (low / minor).ceil() as i64;
    let last = (high / minor).floor() as i64;
    if first > last {
        return Ok(None);
    }
    let thresholds: Vec<f64> = (first..=last).map(|k| k as f64 * minor).collect();
    // Holes become a height below every threshold, since interpolating
    // towards NaN would give NaN vertices; the lines this traces around
    // holes are split off below, by the NaN left in `heights`.
    let below = low - 1.0 - (high - low);
    let filled: Vec<f64> = heights
        .iter()
        .map(|&h| if h.is_nan() { below } else { h })
        .collect();
    let builder = contour::ContourBuilder::new(size, size, true)
        .x_origin(-(MARGIN as f64) + 0.5)
        .y_origin(-(MARGIN as f64) + 0.5);
    let lines = builder
        .lines(&filled, &thresholds)
        .map_err(|e| RasterError(format!("contours of {tile}: {e:?}")))?;
    let mut layer = MvtTileBuilder::new()
        .layer(options.layer.as_str())
        .map_err(|e| RasterError(format!("MVT: {e}")))?;
    let mut count = 0u64;
    let to_mvt = |p: &(f64, f64)| MvtCoord {
        x: (p.0 * UNITS).round() as i32,
        y: (p.1 * UNITS).round() as i32,
    };
    for line in &lines {
        let ele = line.threshold();
        let is_major = (ele / major).round() * major == ele;
        for string in &line.geometry().0 {
            let points: Vec<(f64, f64)> = string.0.iter().map(|c| (c.x, c.y)).collect();
            for piece in split_at_holes(&points, &heights, size) {
                for clipped in clip(&piece, -BUFFER, GRID as f64 + BUFFER) {
                    let simplified = simplify(&clipped, options.simplify);
                    let mut coords: Vec<MvtCoord> = simplified.iter().map(to_mvt).collect();
                    coords.dedup();
                    if coords.len() < 2 {
                        continue;
                    }
                    let mut feature = layer.feature_of(MvtGeomType::LineString);
                    let failed = |e: fast_mvt::MvtError| RasterError(format!("MVT: {e}"));
                    feature.line(coords).map_err(failed)?;
                    feature
                        .tag_sint("ele", ele.round() as i64)
                        .map_err(failed)?;
                    feature
                        .tag_sint("level", i64::from(is_major))
                        .map_err(failed)?;
                    layer = feature.end();
                    count += 1;
                }
            }
        }
    }
    if count == 0 {
        return Ok(None);
    }
    Ok(Some((layer.end().encode(), count)))
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    encoder.write_all(bytes).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

/// Writes the contour tiles of every zoom from `min_zoom` to `max_zoom`.
pub fn run(
    options: &ContourOptions,
    progress: &(dyn Fn(DemProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<ContourReport> {
    let pool = match options.threads {
        Some(threads) => Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads.max(1))
                .build()
                .map_err(|e| RasterError(format!("threads: {e}")))?,
        ),
        None => None,
    };
    let work = || run_inner(options, progress, cancel);
    match pool {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

fn run_inner(
    options: &ContourOptions,
    progress: &(dyn Fn(DemProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<ContourReport> {
    let started = Instant::now();
    if options.min_zoom > options.max_zoom || options.max_zoom > mercator::MAX_ZOOM {
        return Err("the zooms must satisfy min <= max <= 24".into());
    }
    let locations = expand_sources(&options.sources)?;
    let sources = open_sources(&locations, &options.source, options.cache_mib, progress)?;
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for source in &sources {
        let b = source.mercator_bounds();
        bounds = [
            bounds[0].min(b[0]),
            bounds[1].min(b[1]),
            bounds[2].max(b[2]),
            bounds[3].max(b[3]),
        ];
    }
    if let Some(clip) = options.bounds {
        let clip = bounds_from_lonlat(clip);
        bounds = [
            bounds[0].max(clip[0]),
            bounds[1].max(clip[1]),
            bounds[2].min(clip[2]),
            bounds[3].min(clip[3]),
        ];
    }
    if !(bounds[0] < bounds[2] && bounds[1] < bounds[3]) {
        return Err("the sources and the bounds do not overlap".into());
    }
    let mut tiles = Vec::new();
    for z in options.min_zoom..=options.max_zoom {
        if let Some((x0, y0, x1, y1)) = tile_range(bounds, z) {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    tiles.push(Tile::new(z, x, y));
                }
            }
        }
    }
    let total = tiles.len() as u64;
    let scratch = match &options.scratch {
        Some(dir) => dir.clone(),
        None => options
            .output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), PathBuf::from),
    };
    let sink = Mutex::new(TileSink::new(&scratch)?);
    let source_refs: Vec<&RasterSource> = sources.iter().collect();
    let warp_options = WarpOptions {
        resampling: options.resampling,
        blend: options.source.blend,
        ..WarpOptions::default()
    };
    let done = AtomicU64::new(0);
    let lines = AtomicU64::new(0);
    tiles.par_iter().try_for_each(|&tile| -> Result<()> {
        if cancel() {
            return Err("cancelled".into());
        }
        if let Some((mvt, count)) = contour_tile(&source_refs, tile, options, &warp_options)? {
            let bytes = gzip(&mvt);
            lines.fetch_add(count, Ordering::Relaxed);
            sink.lock()
                .unwrap_or_else(|e| e.into_inner())
                .add(tile, &bytes)?;
        }
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(64) || n == total {
            let bytes = sink.lock().unwrap_or_else(|e| e.into_inner()).bytes;
            progress(DemProgress::Tiles {
                done: n,
                estimated: total,
                bytes,
            });
        }
        Ok(())
    })?;
    let sink = sink.into_inner().unwrap_or_else(|e| e.into_inner());
    let (written, bytes) = (sink.tiles, sink.bytes);
    if written == 0 {
        return Err(NO_LINES.into());
    }
    progress(DemProgress::Writing { tiles: written });
    let lonlat = bounds_to_lonlat(bounds);
    let center_zoom = options.min_zoom.max(options.max_zoom.saturating_sub(2));
    let center = (
        (lonlat[0] + lonlat[2]) / 2.0,
        (lonlat[1] + lonlat[3]) / 2.0,
        center_zoom,
    );
    let name = options.name.clone().unwrap_or_else(|| {
        options
            .output
            .file_stem()
            .map_or_else(|| "contours".into(), |s| s.to_string_lossy().into_owned())
    });
    let intervals: Vec<serde_json::Value> = (options.min_zoom..=options.max_zoom)
        .map(|z| {
            let (minor, major) = options.intervals.at(z);
            serde_json::json!({ "zoom": z, "minor": minor, "major": major })
        })
        .collect();
    let mut metadata = serde_json::json!({
        "name": name,
        "description": "Contour lines: ele in metres, level 1 on major lines",
        "type": "overlay",
        "format": "pbf",
        "minzoom": options.min_zoom,
        "maxzoom": options.max_zoom,
        "bounds": lonlat,
        "center": [center.0, center.1, center.2],
        "generator": format!("osm-raster {}", env!("CARGO_PKG_VERSION")),
        "vector_layers": [{
            "id": options.layer,
            "description": "Contour lines",
            "minzoom": options.min_zoom,
            "maxzoom": options.max_zoom,
            "fields": { "ele": "Number", "level": "Number" }
        }],
        "contours": { "sources": locations.len(), "intervals": intervals },
    });
    mosaic_metadata(&mut metadata["contours"], &sources, options.source.blend);
    if let Some(attribution) = &options.attribution {
        metadata["attribution"] = attribution.clone().into();
    }
    let archive = options
        .archive
        .unwrap_or_else(|| ArchiveFormat::from_path(&options.output));
    let info = ArchiveInfo {
        format: TileFormat::Mvt,
        min_zoom: options.min_zoom,
        max_zoom: options.max_zoom,
        bounds: lonlat,
        center,
        metadata,
    };
    sink.finish(&options.output, archive, &info)?;
    let (http_requests, http_bytes) = sources
        .iter()
        .filter_map(RasterSource::http_stats)
        .fold((0, 0), |(r, b), (r2, b2)| (r + r2, b + b2));
    Ok(ContourReport {
        output: options.output.clone(),
        archive,
        min_zoom: options.min_zoom,
        max_zoom: options.max_zoom,
        bounds: lonlat,
        sources: sources.len(),
        tiles: written,
        tiles_checked: total,
        lines: lines.into_inner(),
        bytes,
        http_requests,
        http_bytes,
        seconds: started.elapsed().as_secs_f64(),
        blend: options.source.blend,
        source_info: sources.iter().map(RasterSource::info).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_parse() {
        assert_eq!(Intervals::parse("auto"), Some(Intervals::Auto));
        assert_eq!(
            Intervals::parse("20"),
            Some(Intervals::Fixed {
                minor: 20.0,
                major: 100.0
            })
        );
        assert_eq!(
            Intervals::parse("10:50"),
            Some(Intervals::Fixed {
                minor: 10.0,
                major: 50.0
            })
        );
        assert_eq!(Intervals::parse("50:10"), None);
        assert_eq!(Intervals::parse("-5"), None);
        assert_eq!(Intervals::Auto.at(12), (20.0, 100.0));
    }

    #[test]
    fn clipping_cuts_lines_at_the_box() {
        let line = [(-10.0, 5.0), (5.0, 5.0), (5.0, 20.0), (5.0, 5.0)];
        let pieces = clip(&line, 0.0, 10.0);
        assert_eq!(
            pieces,
            vec![
                vec![(0.0, 5.0), (5.0, 5.0), (5.0, 10.0)],
                vec![(5.0, 10.0), (5.0, 5.0)],
            ]
        );
        assert!(clip(&[(20.0, 20.0), (30.0, 30.0)], 0.0, 10.0).is_empty());
    }

    #[test]
    fn simplifying_keeps_corners() {
        let line = [(0.0, 0.0), (1.0, 0.1), (2.0, 0.0), (2.0, 5.0)];
        assert_eq!(
            simplify(&line, 0.5),
            vec![(0.0, 0.0), (2.0, 0.0), (2.0, 5.0)]
        );
    }
}
