//! Height maps: DEM rasters to raster-dem tiles (Terrarium or Mapbox
//! Terrain-RGB) in one PMTiles or MBTiles archive.
//!
//! Only the highest zoom is warped from the sources. Each lower zoom is the
//! 2 × 2 average of the one below, so zooms agree with each other and the
//! sources are read once. The pyramid is built depth first, children in
//! parallel, so memory holds a few tiles per worker and level instead of a
//! whole zoom.

use crate::archive::{ArchiveFormat, ArchiveInfo, TileSink};
use crate::crs::Crs;
use crate::encode::{DemEncoding, ImageFormat, Precision, encode_dem, quantize};
use crate::mercator::{self, Tile, bounds_from_lonlat, bounds_to_lonlat, tile_range};
use crate::source::{RasterSource, SourceInfo, SourceOptions, SourceSpec, is_url};
use crate::vertical::{Geoid, VerticalDatum};
use crate::warp::{Grid, Resampling, WarpOptions, WarpStats, warp};
use crate::{RasterError, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// The zoom at which sources are indexed for lookup.
const INDEX_ZOOM: u8 = 10;
/// The memory, in MiB, all sources' block caches share by default.
const CACHE_BUDGET_MIB: usize = 1024;

/// What `dem` makes and from what.
#[derive(Debug, Clone)]
pub struct DemOptions {
    /// GeoTIFF paths, directories of them, `http(s)://` URLs, or `.txt`
    /// files listing any of those one per line, each optionally followed by
    /// `,vertical=...`, `,offset=...` and `,priority=...` as
    /// [`SourceSpec::parse`] reads them. Where sources overlap, the higher
    /// priority wins, then the first listed.
    pub sources: Vec<String>,
    pub output: PathBuf,
    /// The archive format; from the output's extension when `None`.
    pub archive: Option<ArchiveFormat>,
    pub encoding: DemEncoding,
    pub format: ImageFormat,
    /// How finely heights are written.
    pub precision: Precision,
    /// 512 (the default) or 256 pixels.
    pub tile_size: usize,
    pub min_zoom: u8,
    /// The zoom the sources are warped at; from their resolution when
    /// `None`.
    pub max_zoom: Option<u8>,
    /// WGS84 `[west, south, east, north]` to clip to.
    pub bounds: Option<[f64; 4]>,
    pub resampling: Resampling,
    /// The height written where no source has data, in metres.
    pub nodata_height: f32,
    /// Band, coordinate system and nodata overrides for every source.
    pub source: SourceOptions,
    /// Memory for decoded source blocks, shared by all sources, in MiB.
    pub cache_mib: usize,
    pub threads: Option<usize>,
    /// Where tiles wait before the archive is written; beside the output
    /// when `None`.
    pub scratch: Option<PathBuf>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub attribution: Option<String>,
}

impl Default for DemOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            output: PathBuf::from("terrain.pmtiles"),
            archive: None,
            encoding: DemEncoding::Terrarium,
            format: ImageFormat::Png,
            precision: Precision::Auto,
            tile_size: 512,
            min_zoom: 0,
            max_zoom: None,
            bounds: None,
            resampling: Resampling::Bilinear,
            nodata_height: 0.0,
            source: SourceOptions::default(),
            cache_mib: CACHE_BUDGET_MIB,
            threads: None,
            scratch: None,
            name: None,
            description: None,
            attribution: None,
        }
    }
}

/// Progress while tiles are made.
#[derive(Debug, Clone, Copy)]
pub enum DemProgress {
    /// Sources opened so far, of all.
    Opening { opened: usize, total: usize },
    /// Tiles written so far, and an estimate of all (it counts tiles that
    /// may turn out empty).
    Tiles {
        done: u64,
        estimated: u64,
        bytes: u64,
    },
    /// The archive is being written.
    Writing { tiles: u64 },
}

/// What a run made.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DemReport {
    pub output: PathBuf,
    pub archive: ArchiveFormat,
    pub encoding: DemEncoding,
    pub format: ImageFormat,
    pub precision: Precision,
    pub tile_size: usize,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// WGS84 `[west, south, east, north]`.
    pub bounds: [f64; 4],
    pub sources: usize,
    pub tiles: u64,
    pub bytes: u64,
    /// Tiles warped from the sources (the highest zoom).
    pub warped_tiles: u64,
    pub source_pixels_read: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub seconds: f64,
    /// The blend width, in metres; 0 when sources switch at once.
    pub blend: f64,
    /// Each source opened, in priority order.
    pub source_info: Vec<SourceInfo>,
}

/// Expands paths, directories, URLs and list files, each with its options
/// (see [`SourceSpec::parse`]), into one spec per GeoTIFF, highest priority
/// first and otherwise in the order given. Files found in a directory or a
/// list take the options given with it; a list's line may carry its own.
pub fn expand_sources(inputs: &[String]) -> Result<Vec<SourceSpec>> {
    let specs = inputs
        .iter()
        .map(|input| SourceSpec::parse(input))
        .collect::<Result<Vec<_>>>()?;
    expand_specs(&specs)
}

/// [`expand_sources`] for specs already parsed.
pub fn expand_specs(specs: &[SourceSpec]) -> Result<Vec<SourceSpec>> {
    let mut out = Vec::new();
    for spec in specs {
        let input = &spec.location;
        if is_url(input) {
            out.push(spec.clone());
            continue;
        }
        let path = Path::new(input);
        if path.is_dir() {
            let mut found = Vec::new();
            collect_tiffs(path, &mut found)?;
            if found.is_empty() {
                return Err(RasterError(format!(
                    "{input}: no .tif or .tiff files inside"
                )));
            }
            found.sort();
            out.extend(
                found
                    .into_iter()
                    .map(|p| spec.with_location(p.to_string_lossy().into_owned())),
            );
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
        {
            let text =
                std::fs::read_to_string(path).map_err(|e| RasterError(format!("{input}: {e}")))?;
            let base = path.parent().unwrap_or(Path::new(""));
            for line in text.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let entry =
                    SourceSpec::parse(line).map_err(|e| RasterError(format!("{input}: {e}")))?;
                let mut entry = if entry.has_options() {
                    entry
                } else {
                    spec.with_location(entry.location)
                };
                if !is_url(&entry.location) && !Path::new(&entry.location).is_absolute() {
                    entry.location = base.join(&entry.location).to_string_lossy().into_owned();
                }
                out.push(entry);
            }
        } else {
            out.push(spec.clone());
        }
    }
    if out.is_empty() {
        return Err("no sources given".into());
    }
    // Stable: equal priorities keep their order.
    out.sort_by_key(|spec| std::cmp::Reverse(spec.priority));
    Ok(out)
}

fn collect_tiffs(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| RasterError(format!("{}: {e}", dir.display())))?;
    for entry in entries {
        let path = entry
            .map_err(|e| RasterError(format!("{}: {e}", dir.display())))?
            .path();
        if path.is_dir() {
            collect_tiffs(&path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Opens every source, in parallel (remote ones take a round trip each),
/// and applies each spec's datum, offset and priority. The geoid grid is
/// loaded when a source has ellipsoidal heights: `options.geoid`, or the
/// bundled EGM96.
pub fn open_sources(
    specs: &[SourceSpec],
    options: &SourceOptions,
    cache_mib: usize,
    progress: &(dyn Fn(DemProgress) + Sync),
) -> Result<Vec<RasterSource>> {
    if !(options.blend.is_finite() && options.blend >= 0.0) {
        return Err(RasterError(format!(
            "the blend width must be 0 or more metres, got {}",
            options.blend
        )));
    }
    let geoid = if specs
        .iter()
        .any(|s| s.vertical_datum == VerticalDatum::Ellipsoid)
    {
        Some(match &options.geoid {
            Some(location) => std::sync::Arc::new(
                Geoid::open(location).map_err(|e| RasterError(format!("geoid grid: {e}")))?,
            ),
            None => Geoid::egm96(),
        })
    } else {
        None
    };
    let mut options = options.clone();
    options.block_cache_mib = (cache_mib / specs.len().max(1)).max(16);
    let opened = AtomicU64::new(0);
    let total = specs.len();
    specs
        .par_iter()
        .map(|spec| {
            let source = RasterSource::open(&spec.location, &options).map(|mut source| {
                source.set_spec(spec, geoid.clone());
                source
            });
            let done = opened.fetch_add(1, Ordering::Relaxed) + 1;
            progress(DemProgress::Opening {
                opened: done as usize,
                total,
            });
            source
        })
        .collect()
}

/// The `raster` metadata keys for blending and vertical datums, added only
/// when used so that other archives stay as they were.
pub(crate) fn mosaic_metadata(
    metadata: &mut serde_json::Value,
    sources: &[RasterSource],
    blend: f64,
) {
    if blend > 0.0 {
        metadata["blend_m"] = blend.into();
    }
    if sources.iter().any(|s| s.spec().has_options()) {
        metadata["sources"] = sources
            .iter()
            .map(|s| {
                let info = s.info();
                serde_json::json!({
                    "vertical_datum": info.vertical_datum,
                    "vertical_offset": info.vertical_offset,
                    "priority": info.priority,
                    "geoid": info.geoid,
                })
            })
            .collect();
    }
}

/// Finds the sources that may cover a tile.
struct SourceIndex {
    /// Sources by the tile of `INDEX_ZOOM` they touch, in priority order.
    buckets: HashMap<(u32, u32), Vec<usize>>,
    /// Every tile above `INDEX_ZOOM` that holds a bucket.
    ancestors: HashSet<Tile>,
    sources: usize,
}

impl SourceIndex {
    fn new(sources: &[RasterSource], clip: [f64; 4]) -> Self {
        let mut buckets: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        for (index, source) in sources.iter().enumerate() {
            let b = source.mercator_bounds();
            let b = [
                b[0].max(clip[0]),
                b[1].max(clip[1]),
                b[2].min(clip[2]),
                b[3].min(clip[3]),
            ];
            let Some((x0, y0, x1, y1)) = tile_range(b, INDEX_ZOOM) else {
                continue;
            };
            for y in y0..=y1 {
                for x in x0..=x1 {
                    buckets.entry((x, y)).or_default().push(index);
                }
            }
        }
        let mut ancestors = HashSet::new();
        for &(x, y) in buckets.keys() {
            let mut tile = Tile::new(INDEX_ZOOM, x, y);
            while let Some(parent) = tile.parent() {
                if !ancestors.insert(parent) {
                    break;
                }
                tile = parent;
            }
        }
        Self {
            buckets,
            ancestors,
            sources: sources.len(),
        }
    }

    /// Whether any source may cover the tile.
    fn covers(&self, tile: Tile) -> bool {
        if tile.z < INDEX_ZOOM {
            self.ancestors.contains(&tile)
        } else {
            let shift = tile.z - INDEX_ZOOM;
            self.buckets
                .contains_key(&(tile.x >> shift, tile.y >> shift))
        }
    }

    /// The sources that may cover a tile, in priority order.
    fn candidates(&self, tile: Tile) -> Vec<usize> {
        if tile.z < INDEX_ZOOM {
            return (0..self.sources).collect();
        }
        let shift = tile.z - INDEX_ZOOM;
        self.buckets
            .get(&(tile.x >> shift, tile.y >> shift))
            .cloned()
            .unwrap_or_default()
    }
}

struct Pyramid<'a> {
    sources: &'a [RasterSource],
    index: SourceIndex,
    clip: [f64; 4],
    min_zoom: u8,
    max_zoom: u8,
    size: usize,
    encoding: DemEncoding,
    format: ImageFormat,
    precision: Precision,
    nodata_height: f32,
    warp: WarpOptions,
    sink: Mutex<TileSink>,
    done: AtomicU64,
    bytes: AtomicU64,
    warped: AtomicU64,
    pixels_read: AtomicU64,
    estimated: u64,
    progress: &'a (dyn Fn(DemProgress) + Sync),
    cancel: &'a (dyn Fn() -> bool + Sync),
}

impl Pyramid<'_> {
    fn intersects(&self, tile: Tile) -> bool {
        let b = tile.bounds();
        b[0] < self.clip[2] && b[2] > self.clip[0] && b[1] < self.clip[3] && b[3] > self.clip[1]
    }

    /// The tile's heights, written to the archive when its zoom is wanted,
    /// and returned for its parent; `None` when no source covers it.
    fn build(&self, tile: Tile) -> Result<Option<Vec<f32>>> {
        if (self.cancel)() {
            return Err(RasterError("cancelled".into()));
        }
        if !self.intersects(tile) || !self.index.covers(tile) {
            return Ok(None);
        }
        let heights = if tile.z == self.max_zoom {
            let candidates: Vec<&RasterSource> = self
                .index
                .candidates(tile)
                .into_iter()
                .map(|i| &self.sources[i])
                .filter(|s| {
                    let b = s.mercator_bounds();
                    let t = tile.bounds();
                    b[0] < t[2] && b[2] > t[0] && b[1] < t[3] && b[3] > t[1]
                })
                .collect();
            if candidates.is_empty() {
                return Ok(None);
            }
            let mut stats = WarpStats::default();
            let grid = Grid::tile(tile, self.size);
            let heights = warp(
                &candidates,
                &Crs::WebMercator,
                &grid,
                &self.warp,
                &mut stats,
            )?;
            self.warped.fetch_add(1, Ordering::Relaxed);
            self.pixels_read
                .fetch_add(stats.pixels_read, Ordering::Relaxed);
            heights.map(|mut h| {
                // The clip box cuts tiles at the edge, as the sources do.
                self.clip_tile(tile, &mut h);
                h
            })
        } else {
            let children = tile.children();
            let built: Vec<Option<Vec<f32>>> = children
                .par_iter()
                .map(|&child| self.build(child))
                .collect::<Result<_>>()?;
            if built.iter().all(Option::is_none) {
                None
            } else {
                Some(downsample(&built, self.size))
            }
        };
        let Some(heights) = heights else {
            return Ok(None);
        };
        if heights.iter().all(|h| h.is_nan()) {
            return Ok(None);
        }
        if tile.z >= self.min_zoom {
            let mut values: Vec<f32> = heights
                .iter()
                .map(|&h| if h.is_nan() { self.nodata_height } else { h })
                .collect();
            quantize(
                &mut values,
                self.precision.step(self.encoding, self.pixel_m(tile)),
            );
            let bytes = encode_dem(&values, self.size, self.encoding, self.format)?;
            self.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            self.sink.lock().unwrap().add(tile, &bytes)?;
            let done = self.done.fetch_add(1, Ordering::Relaxed) + 1;
            if done.is_multiple_of(64) {
                (self.progress)(DemProgress::Tiles {
                    done,
                    estimated: self.estimated.max(done),
                    bytes: self.bytes.load(Ordering::Relaxed),
                });
            }
        }
        Ok(Some(heights))
    }

    /// The ground width of the tile's pixels at its centre, in metres.
    fn pixel_m(&self, tile: Tile) -> f64 {
        let [_, south, _, north] = tile.bounds();
        let (_, lat) = crate::crs::mercator_to_lonlat(0.0, (south + north) / 2.0);
        Tile::size_m(tile.z) / self.size as f64 * lat.to_radians().cos()
    }

    /// Blanks the pixels of a highest-zoom tile outside the clip box.
    fn clip_tile(&self, tile: Tile, heights: &mut [f32]) {
        let [west, south, east, north] = tile.bounds();
        let clip = self.clip;
        if west >= clip[0] && east <= clip[2] && south >= clip[1] && north <= clip[3] {
            return;
        }
        let pixel = (east - west) / self.size as f64;
        for row in 0..self.size {
            let y = north - (row as f64 + 0.5) * pixel;
            for col in 0..self.size {
                let x = west + (col as f64 + 0.5) * pixel;
                if x < clip[0] || x > clip[2] || y < clip[1] || y > clip[3] {
                    heights[row * self.size + col] = f32::NAN;
                }
            }
        }
    }
}

/// The parent of four child tiles (top left, top right, bottom left, bottom
/// right): each pixel the mean of the two by two child pixels it covers,
/// skipping NaN.
pub fn downsample(children: &[Option<Vec<f32>>], size: usize) -> Vec<f32> {
    let half = size / 2;
    let mut out = vec![f32::NAN; size * size];
    for (quadrant, child) in children.iter().enumerate() {
        let Some(child) = child else { continue };
        let (ox, oy) = ((quadrant % 2) * half, (quadrant / 2) * half);
        for row in 0..half {
            for col in 0..half {
                let (c, r) = (col * 2, row * 2);
                let mut sum = 0.0f32;
                let mut n = 0u32;
                for v in [
                    child[r * size + c],
                    child[r * size + c + 1],
                    child[(r + 1) * size + c],
                    child[(r + 1) * size + c + 1],
                ] {
                    if !v.is_nan() {
                        sum += v;
                        n += 1;
                    }
                }
                if n > 0 {
                    out[(oy + row) * size + ox + col] = sum / n as f32;
                }
            }
        }
    }
    out
}

/// Makes the archive.
pub fn run(
    options: &DemOptions,
    progress: &(dyn Fn(DemProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<DemReport> {
    let started = Instant::now();
    if !matches!(options.tile_size, 256 | 512) {
        return Err("the tile size must be 256 or 512".into());
    }
    let pool = match options.threads {
        Some(threads) => Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads.max(1))
                .build()
                .map_err(|e| RasterError(format!("threads: {e}")))?,
        ),
        None => None,
    };
    let work = || run_inner(options, progress, cancel, started);
    match pool {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

fn run_inner(
    options: &DemOptions,
    progress: &(dyn Fn(DemProgress) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
    started: Instant,
) -> Result<DemReport> {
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
    let max_zoom = match options.max_zoom {
        Some(zoom) => zoom,
        None => sources
            .iter()
            .filter_map(RasterSource::mercator_resolution)
            .map(|r| mercator::zoom_for_resolution(r, options.tile_size as u32))
            .max()
            .ok_or("no source has a resolution to choose a maximum zoom from")?,
    }
    .min(mercator::MAX_ZOOM);
    let min_zoom = options.min_zoom.min(max_zoom);
    // An estimate of the tiles to write: the highest zoom's, and a third
    // more for the zooms above.
    let estimated = sources
        .iter()
        .filter_map(|s| {
            let b = s.mercator_bounds();
            let b = [
                b[0].max(bounds[0]),
                b[1].max(bounds[1]),
                b[2].min(bounds[2]),
                b[3].min(bounds[3]),
            ];
            tile_range(b, max_zoom)
                .map(|(x0, y0, x1, y1)| u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1))
        })
        .sum::<u64>()
        * 4
        / 3;
    let scratch = match &options.scratch {
        Some(dir) => dir.clone(),
        None => options
            .output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
    };
    let pyramid = Pyramid {
        index: SourceIndex::new(&sources, bounds),
        sources: &sources,
        clip: bounds,
        min_zoom,
        max_zoom,
        size: options.tile_size,
        encoding: options.encoding,
        format: options.format,
        precision: options.precision,
        nodata_height: options.nodata_height,
        warp: WarpOptions {
            resampling: options.resampling,
            blend: options.source.blend,
            ..WarpOptions::default()
        },
        sink: Mutex::new(TileSink::new(&scratch)?),
        done: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        warped: AtomicU64::new(0),
        pixels_read: AtomicU64::new(0),
        estimated,
        progress,
        cancel,
    };
    let (x0, y0, x1, y1) =
        tile_range(bounds, min_zoom).ok_or("the area is outside the tile grid")?;
    let roots: Vec<Tile> = (y0..=y1)
        .flat_map(|y| (x0..=x1).map(move |x| Tile::new(min_zoom, x, y)))
        .collect();
    roots
        .par_iter()
        .map(|&tile| pyramid.build(tile).map(|_| ()))
        .collect::<Result<Vec<()>>>()?;
    let Pyramid {
        sink,
        warped,
        pixels_read,
        ..
    } = pyramid;
    let sink = sink.into_inner().unwrap();
    let (tiles, bytes) = (sink.tiles, sink.bytes);
    if tiles == 0 {
        return Err("no source had data inside the area; nothing was written".into());
    }
    progress(DemProgress::Writing { tiles });
    let archive = options
        .archive
        .unwrap_or_else(|| ArchiveFormat::from_path(&options.output));
    let lonlat = bounds_to_lonlat(bounds);
    let center = (
        (lonlat[0] + lonlat[2]) / 2.0,
        (lonlat[1] + lonlat[3]) / 2.0,
        max_zoom.saturating_sub(3).max(min_zoom),
    );
    let vertical = sources.iter().find_map(RasterSource::vertical_epsg);
    let name = options.name.clone().unwrap_or_else(|| {
        options.output.file_stem().map_or_else(
            || "terrain".to_string(),
            |s| s.to_string_lossy().into_owned(),
        )
    });
    let mut metadata = serde_json::json!({
        "name": name,
        "description": options.description.clone().unwrap_or_else(|| format!(
            "Elevation as {} raster-dem tiles", match options.encoding {
                DemEncoding::Terrarium => "Terrarium",
                DemEncoding::Mapbox => "Mapbox Terrain-RGB",
            })),
        "type": "baselayer",
        "format": options.format.id(),
        "encoding": options.encoding.id(),
        "tileSize": options.tile_size,
        "minzoom": min_zoom,
        "maxzoom": max_zoom,
        "bounds": lonlat,
        "center": [center.0, center.1, center.2],
        "generator": concat!("osm-raster ", env!("CARGO_PKG_VERSION")),
        "raster": {
            "sources": sources.len(),
            "resampling": options.resampling.id(),
            "nodata_height": options.nodata_height,
            "precision": match options.precision {
                Precision::Full => serde_json::json!("full"),
                Precision::Auto => serde_json::json!("auto"),
                Precision::Metres(m) => serde_json::json!(m),
            },
            "vertical_crs": vertical.map(|code| format!("EPSG:{code}")),
        },
    });
    mosaic_metadata(&mut metadata["raster"], &sources, options.source.blend);
    if let Some(attribution) = &options.attribution {
        metadata["attribution"] = attribution.clone().into();
    }
    let info = ArchiveInfo {
        format: options.format.into(),
        min_zoom,
        max_zoom,
        bounds: lonlat,
        center,
        metadata,
    };
    sink.finish(&options.output, archive, &info)?;
    let (http_requests, http_bytes) = sources
        .iter()
        .filter_map(RasterSource::http_stats)
        .fold((0, 0), |(r, b), (r2, b2)| (r + r2, b + b2));
    Ok(DemReport {
        output: options.output.clone(),
        archive,
        encoding: options.encoding,
        format: options.format,
        precision: options.precision,
        tile_size: options.tile_size,
        min_zoom,
        max_zoom,
        bounds: lonlat,
        sources: sources.len(),
        tiles,
        bytes,
        warped_tiles: warped.into_inner(),
        source_pixels_read: pixels_read.into_inner(),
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
    fn downsampling_averages_and_skips_nodata() {
        let size = 4;
        let child = |v: f32| Some(vec![v; size * size]);
        let mut holey = vec![10.0; size * size];
        holey[0] = f32::NAN;
        let out = downsample(&[child(1.0), Some(holey), None, child(4.0)], size);
        assert_eq!(out[0], 1.0);
        // Top right: the first pixel averages the three valid values.
        assert_eq!(out[2], 10.0);
        assert!(out[2 * size].is_nan());
        assert_eq!(out[3 * size + 3], 4.0);
    }
}
