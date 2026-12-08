//! Reprojection: points between coordinate systems, and rasters to a new
//! Cloud Optimized GeoTIFF, optionally on the Web Mercator tile grid.

use crate::cog::{CogWriter, Georeference};
use crate::crs::Crs;
use crate::dem::{DemProgress, expand_sources, open_sources};
use crate::mercator::{self, Tile};
use crate::source::{RasterSource, SourceInfo, SourceOptions};
use crate::warp::{Grid, Resampling, WarpOptions, WarpStats, warp};
use crate::{RasterError, Result};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Transforms points from one system to another in place, in parallel for
/// long slices. A point that cannot be transformed becomes NaN, NaN.
pub fn reproject_points(from: &Crs, to: &Crs, points: &mut [(f64, f64)]) {
    let transform = |point: &mut (f64, f64)| {
        *point = from
            .transform_to(to, point.0, point.1)
            .unwrap_or((f64::NAN, f64::NAN));
    };
    if points.len() >= 4096 {
        points.par_iter_mut().for_each(transform);
    } else {
        points.iter_mut().for_each(transform);
    }
}

/// The XYZ tile of zoom `z` holding a WGS84 point; `None` outside the Web
/// Mercator square.
pub fn lonlat_to_tile(lon: f64, lat: f64, z: u8) -> Option<Tile> {
    if !(lon.is_finite() && lat.is_finite()) || lat.abs() > 85.051_128_78 {
        return None;
    }
    let (x, y) = crate::crs::lonlat_to_mercator(lon, lat);
    let size = Tile::size_m(z);
    let n = i64::from(1u32 << z);
    let col = (((x + mercator::EXTENT) / size).floor() as i64).clamp(0, n - 1);
    let row = (((mercator::EXTENT - y) / size).floor() as i64).clamp(0, n - 1);
    Some(Tile::new(z, col as u32, row as u32))
}

/// Where a reprojected raster's pixels lie.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    /// Pixels of the target resolution, on multiples of it (gdalwarp -tap).
    Pixels,
    /// The Web Mercator tile grid: pixels of one zoom's tiles, and blocks
    /// that are those tiles, so each block of the COG is an XYZ tile and
    /// each overview a lower zoom (GDAL's GoogleMapsCompatible scheme).
    WebMercator,
}

/// What [`reproject_raster`] writes.
#[derive(Debug, Clone)]
pub struct ReprojectOptions {
    /// GeoTIFF or COG files, directories of them, URLs or `.txt` lists, as
    /// [`crate::dem::DemOptions::sources`] takes; mosaicked by priority,
    /// first wins or blended.
    pub sources: Vec<String>,
    pub output: PathBuf,
    /// The target system; an EPSG code, since the GeoTIFF names it by one.
    pub to: String,
    pub align: Align,
    /// The zoom whose pixels a Web Mercator alignment takes [default: the
    /// first as fine as the finest source's].
    pub zoom: Option<u8>,
    /// The pixel size in target units [default: the finest source's
    /// pixel, measured in the target at its centre]. Not with
    /// [`Align::WebMercator`].
    pub resolution: Option<f64>,
    /// Only this WGS84 box, `[west, south, east, north]`.
    pub bounds: Option<[f64; 4]>,
    pub resampling: Resampling,
    /// Block (tile) size of the COG: 256 or 512.
    pub block_size: usize,
    /// Write overviews down to one block.
    pub overviews: bool,
    pub source: SourceOptions,
    pub cache_mib: usize,
    pub threads: Option<usize>,
}

impl Default for ReprojectOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            output: PathBuf::from("reprojected.tif"),
            to: "EPSG:3857".into(),
            align: Align::Pixels,
            zoom: None,
            resolution: None,
            bounds: None,
            resampling: Resampling::Bilinear,
            block_size: 256,
            overviews: true,
            source: SourceOptions::default(),
            cache_mib: 1024,
            threads: None,
        }
    }
}

/// Progress of [`reproject_raster`].
#[derive(Debug, Clone, Copy)]
pub enum ReprojectProgress {
    Opening { opened: usize, total: usize },
    Blocks { done: u64, total: u64 },
    Overviews,
}

/// What [`reproject_raster`] wrote.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReprojectReport {
    pub output: PathBuf,
    pub crs: String,
    pub width: usize,
    pub height: usize,
    /// Pixel size in target units.
    pub resolution: f64,
    /// `[min x, min y, max x, max y]` in target units.
    pub bounds: [f64; 4],
    /// The zoom a Web Mercator alignment took.
    pub zoom: Option<u8>,
    pub overviews: Vec<u32>,
    pub block_size: usize,
    pub blocks: u64,
    /// Blocks no source covers, left out of the file.
    pub empty_blocks: u64,
    pub sources: usize,
    pub bytes: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub seconds: f64,
    /// The blend width, in metres; 0 when sources switch at once.
    pub blend: f64,
    /// Each source opened, in priority order.
    pub source_info: Vec<SourceInfo>,
}

/// The EPSG code a system was made from, if any.
fn epsg_code(crs: &Crs) -> Option<u16> {
    crs.name().strip_prefix("EPSG:")?.parse().ok()
}

/// A source's extent in the target: its edges sampled every 1/32 of
/// their length, plus the centre, so curved edges are covered.
fn footprint(source: &RasterSource, target: &Crs) -> Option<[f64; 4]> {
    let level = &source.levels()[0];
    let (w, h) = (f64::from(level.width), f64::from(level.height));
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let steps = 32;
    let mut add = |col: f64, row: f64| {
        let (x, y) = level.transform.pixel_to_geo(col, row);
        if let Some((tx, ty)) = source.crs().transform_to(target, x, y) {
            bounds = [
                bounds[0].min(tx),
                bounds[1].min(ty),
                bounds[2].max(tx),
                bounds[3].max(ty),
            ];
        }
    };
    for i in 0..=steps {
        let t = f64::from(i) / f64::from(steps);
        add(t * w, 0.0);
        add(t * w, h);
        add(0.0, t * h);
        add(w, t * h);
    }
    add(w / 2.0, h / 2.0);
    (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some(bounds)
}

/// A source's full-resolution pixel size measured in the target at its
/// centre: the smaller side.
fn resolution_in(source: &RasterSource, target: &Crs) -> Option<f64> {
    let level = &source.levels()[0];
    let (cx, cy) = (f64::from(level.width) / 2.0, f64::from(level.height) / 2.0);
    let at = |c: f64, r: f64| {
        let (x, y) = level.transform.pixel_to_geo(c, r);
        source.crs().transform_to(target, x, y)
    };
    let (o, right, down) = (at(cx, cy)?, at(cx + 1.0, cy)?, at(cx, cy + 1.0)?);
    let dx = (right.0 - o.0).hypot(right.1 - o.1);
    let dy = (down.0 - o.0).hypot(down.1 - o.1);
    let resolution = dx.min(dy);
    (resolution.is_finite() && resolution > 0.0).then_some(resolution)
}

/// A WGS84 box in the target, its edges sampled.
fn lonlat_box_in(bounds: [f64; 4], target: &Crs) -> Option<[f64; 4]> {
    let [west, south, east, north] = bounds;
    let mut out = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for i in 0..=32 {
        let t = f64::from(i) / 32.0;
        let lon = west + t * (east - west);
        let lat = south + t * (north - south);
        for (x, y) in [(lon, south), (lon, north), (west, lat), (east, lat)] {
            if let Some((tx, ty)) = target.from_lonlat(x, y) {
                out = [
                    out[0].min(tx),
                    out[1].min(ty),
                    out[2].max(tx),
                    out[3].max(ty),
                ];
            }
        }
    }
    (out[0] < out[2] && out[1] < out[3]).then_some(out)
}

/// The output grid: origin (top left), pixel size, width and height.
struct Layout {
    origin: (f64, f64),
    resolution: f64,
    width: usize,
    height: usize,
    zoom: Option<u8>,
}

fn layout(options: &ReprojectOptions, sources: &[RasterSource], target: &Crs) -> Result<Layout> {
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for source in sources {
        let b = footprint(source, target).ok_or_else(|| {
            RasterError(format!(
                "{} does not reproject to {}",
                source.location(),
                target.name()
            ))
        })?;
        bounds = [
            bounds[0].min(b[0]),
            bounds[1].min(b[1]),
            bounds[2].max(b[2]),
            bounds[3].max(b[3]),
        ];
    }
    if let Some(clip) = options.bounds {
        let clip = lonlat_box_in(clip, target).ok_or("the bounds do not reproject")?;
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
    match options.align {
        Align::WebMercator => {
            if !target.is_web_mercator() {
                return Err("--align web-mercator needs --to EPSG:3857".into());
            }
            if options.resolution.is_some() {
                return Err("--align web-mercator takes its pixel size from the zoom".into());
            }
            let zoom = match options.zoom {
                Some(zoom) => zoom,
                None => sources
                    .iter()
                    .filter_map(RasterSource::mercator_resolution)
                    .map(|r| mercator::zoom_for_resolution(r, options.block_size as u32))
                    .max()
                    .ok_or("no source has a resolution to choose a zoom from")?,
            }
            .min(mercator::MAX_ZOOM);
            let (x0, y0, x1, y1) =
                mercator::tile_range(bounds, zoom).ok_or("the sources lie off the tile grid")?;
            let tile = Tile::new(zoom, x0, y0);
            let [west, _, _, north] = tile.bounds();
            let size = options.block_size;
            Ok(Layout {
                origin: (west, north),
                resolution: Tile::size_m(zoom) / size as f64,
                width: (x1 - x0 + 1) as usize * size,
                height: (y1 - y0 + 1) as usize * size,
                zoom: Some(zoom),
            })
        }
        Align::Pixels => {
            let resolution = match options.resolution {
                Some(r) if r.is_finite() && r > 0.0 => r,
                Some(r) => return Err(RasterError(format!("a resolution of {r}"))),
                None => sources
                    .iter()
                    .filter_map(|s| resolution_in(s, target))
                    .reduce(f64::min)
                    .ok_or("no source has a resolution in the target")?,
            };
            let west = (bounds[0] / resolution).floor() * resolution;
            let north = (bounds[3] / resolution).ceil() * resolution;
            let east = (bounds[2] / resolution).ceil() * resolution;
            let south = (bounds[1] / resolution).floor() * resolution;
            Ok(Layout {
                origin: (west, north),
                resolution,
                width: ((east - west) / resolution).round() as usize,
                height: ((north - south) / resolution).round() as usize,
                zoom: None,
            })
        }
    }
}

/// Warps the sources to a single-band float32 Cloud Optimized GeoTIFF in
/// `options.to`, NaN where no source has data, DEFLATE-compressed with the
/// floating-point predictor, with average overviews. The file is written
/// beside the output and renamed onto it at the end.
pub fn reproject_raster(
    options: &ReprojectOptions,
    progress: &(dyn Fn(ReprojectProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<ReprojectReport> {
    let pool = match options.threads {
        Some(threads) => Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads.max(1))
                .build()
                .map_err(|e| RasterError(format!("threads: {e}")))?,
        ),
        None => None,
    };
    let work = || reproject_inner(options, progress, cancel);
    match pool {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

fn reproject_inner(
    options: &ReprojectOptions,
    progress: &(dyn Fn(ReprojectProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<ReprojectReport> {
    let started = Instant::now();
    if !matches!(options.block_size, 256 | 512) {
        return Err("the block size must be 256 or 512".into());
    }
    let target = Crs::parse(&options.to)?;
    let code = epsg_code(&target).ok_or_else(|| {
        RasterError(format!(
            "the target {} has no EPSG code to write in the GeoTIFF; give it as EPSG:<code>",
            target.name()
        ))
    })?;
    let locations = expand_sources(&options.sources)?;
    let sources = open_sources(&locations, &options.source, options.cache_mib, &|event| {
        if let DemProgress::Opening { opened, total } = event {
            progress(ReprojectProgress::Opening { opened, total });
        }
    })?;
    let layout = layout(options, &sources, &target)?;
    let (width, height) = (layout.width, layout.height);
    if width == 0 || height == 0 || width > 1 << 22 || height > 1 << 22 {
        return Err(RasterError(format!(
            "a {width} × {height} pixel output; choose a coarser resolution or zoom, or bounds"
        )));
    }
    let size = options.block_size;
    // Halve until a level fits in one block, as GDAL's COG driver does.
    let mut overviews = Vec::new();
    if options.overviews {
        let mut factor = 2u32;
        while width.max(height).div_ceil(factor as usize / 2) > size {
            overviews.push(factor);
            factor *= 2;
        }
    }

    let output = &options.output;
    let scratch = match output.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => {
            std::fs::create_dir_all(parent)
                .map_err(|e| RasterError(format!("{}: {e}", parent.display())))?;
            parent.to_owned()
        }
        None => PathBuf::from("."),
    };
    let geo = Georeference {
        origin: layout.origin,
        resolution: layout.resolution,
        epsg: code,
        geographic: target.is_geographic(),
    };
    let writer = CogWriter::new(&scratch, width, height, size, overviews.len(), geo)?;
    let (blocks, empty_blocks) = write_blocks(
        writer, output, &sources, &target, &layout, options, progress, cancel,
    )?;
    let bytes = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
    let (http_requests, http_bytes) = sources
        .iter()
        .filter_map(RasterSource::http_stats)
        .fold((0, 0), |(r, b), (r2, b2)| (r + r2, b + b2));
    Ok(ReprojectReport {
        output: output.clone(),
        crs: target.name(),
        width,
        height,
        resolution: layout.resolution,
        bounds: [
            layout.origin.0,
            layout.origin.1 - height as f64 * layout.resolution,
            layout.origin.0 + width as f64 * layout.resolution,
            layout.origin.1,
        ],
        zoom: layout.zoom,
        overviews,
        block_size: size,
        blocks,
        empty_blocks,
        sources: sources.len(),
        bytes,
        http_requests,
        http_bytes,
        seconds: started.elapsed().as_secs_f64(),
        blend: options.source.blend,
        source_info: sources.iter().map(RasterSource::info).collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_blocks(
    mut writer: CogWriter,
    output: &Path,
    sources: &[RasterSource],
    target: &Crs,
    layout: &Layout,
    options: &ReprojectOptions,
    progress: &(dyn Fn(ReprojectProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<(u64, u64)> {
    let size = options.block_size;
    let (across, down) = (writer.blocks_across(), writer.blocks_down());
    let total = (across * down) as u64;
    let sources: Vec<&RasterSource> = sources.iter().collect();
    let warp_options = WarpOptions {
        resampling: options.resampling,
        blend: options.source.blend,
        ..WarpOptions::default()
    };
    let done = AtomicU64::new(0);
    let mut empty = 0u64;
    for row in 0..down {
        if cancel() {
            return Err("cancelled".into());
        }
        let blocks: Vec<Result<Option<Vec<f32>>>> = (0..across)
            .into_par_iter()
            .map(|col| {
                let (x_off, y_off) = (col * size, row * size);
                let w = size.min(layout.width - x_off);
                let h = size.min(layout.height - y_off);
                let grid = Grid {
                    origin: (
                        layout.origin.0 + x_off as f64 * layout.resolution,
                        layout.origin.1 - y_off as f64 * layout.resolution,
                    ),
                    pixel: (layout.resolution, -layout.resolution),
                    width: w,
                    height: h,
                };
                let mut stats = WarpStats::default();
                let pixels = warp(&sources, target, &grid, &warp_options, &mut stats)?;
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(16) {
                    progress(ReprojectProgress::Blocks { done: n, total });
                }
                // Edge blocks are padded with NaN to the full block.
                Ok(pixels.map(|pixels| {
                    if w == size && h == size {
                        return pixels;
                    }
                    let mut block = vec![f32::NAN; size * size];
                    for r in 0..h {
                        block[r * size..r * size + w].copy_from_slice(&pixels[r * w..(r + 1) * w]);
                    }
                    block
                }))
            })
            .collect();
        let blocks = blocks.into_iter().collect::<Result<Vec<_>>>()?;
        empty += blocks.iter().filter(|b| b.is_none()).count() as u64;
        writer.add_row(blocks)?;
    }
    progress(ReprojectProgress::Blocks { done: total, total });
    progress(ReprojectProgress::Overviews);
    writer.finish(output)?;
    Ok((total, empty))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_and_tiles() {
        let utm = Crs::from_epsg(32634).unwrap();
        let mut points = [(20.0, 49.0), (f64::NAN, 1.0)];
        reproject_points(&Crs::Wgs84, &utm, &mut points);
        // The central meridian of zone 34 is 21°E.
        // gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32634 gives
        // 426857.988 5427937.523.
        assert!((points[0].0 - 426_857.988).abs() < 0.01, "{:?}", points[0]);
        assert!(
            (points[0].1 - 5_427_937.523).abs() < 0.01,
            "{:?}",
            points[0]
        );
        assert!(points[1].0.is_nan());
        let tile = lonlat_to_tile(19.94, 50.06, 12).unwrap();
        assert_eq!((tile.x, tile.y), (2274, 1388));
        assert!(lonlat_to_tile(0.0, 89.0, 3).is_none());
    }
}
