//! The raster commands as jobs, following the jobs convention: `dem`
//! (raster-dem tiles), `contours` (contour lines as vector tiles) and
//! `raster_mosaic` (sources mosaicked into one float32 COG, the raster form
//! of `reproject`).
//!
//! Requests mirror the command-line options in camelCase. `sources` entries
//! are paths, directories, URLs or `.txt` lists as strings, or objects
//! `{"path", "verticalDatum", "verticalOffset", "priority"}`. The work runs
//! on a thread of its own; this thread relays its progress and polls
//! `cancelled`, so neither callback needs to be `Send`.

use crate::{CompileBounds, CompileError};
use osm_raster::archive::ArchiveFormat;
use osm_raster::contour::{ContourOptions, Intervals};
use osm_raster::dem::{DemOptions, DemProgress};
use osm_raster::encode::{DemEncoding, ImageFormat, Precision};
use osm_raster::reproject::{Align, ReprojectOptions, ReprojectProgress};
use osm_raster::source::{SourceInfo, SourceOptions, SourceSpec};
use osm_raster::warp::Resampling;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Stage ids the progress callback receives.
const STAGE_OPEN: &str = "open";
const STAGE_TILES: &str = "tiles";
const STAGE_BLOCKS: &str = "blocks";
const STAGE_WRITE: &str = "write";

/// What a source's heights are measured from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum VerticalDatum {
    /// The geoid or a national height system (GLO-30, most national DEMs):
    /// heights are kept.
    #[default]
    Geoid,
    /// The WGS84 ellipsoid (GNSS-referenced drone and LiDAR surveys):
    /// heights are moved onto the geoid.
    Ellipsoid,
}

impl From<VerticalDatum> for osm_raster::vertical::VerticalDatum {
    fn from(datum: VerticalDatum) -> Self {
        match datum {
            VerticalDatum::Geoid => Self::Geoid,
            VerticalDatum::Ellipsoid => Self::Ellipsoid,
        }
    }
}

impl From<osm_raster::vertical::VerticalDatum> for VerticalDatum {
    fn from(datum: osm_raster::vertical::VerticalDatum) -> Self {
        match datum {
            osm_raster::vertical::VerticalDatum::Geoid => Self::Geoid,
            osm_raster::vertical::VerticalDatum::Ellipsoid => Self::Ellipsoid,
        }
    }
}

/// One `sources` entry: a GeoTIFF or COG path, a directory of them, an
/// `http(s)://` URL or a `.txt` list, with what its heights mean. In JSON,
/// a plain string or `{"path", "verticalDatum", "verticalOffset",
/// "priority"}`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RasterSource {
    pub path: String,
    pub vertical_datum: VerticalDatum,
    /// Metres added to every height, after the datum change.
    pub vertical_offset: f64,
    /// Higher priorities win where sources overlap; equal ones keep the
    /// order given, the first winning [default: 0].
    pub priority: i32,
}

impl RasterSource {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            vertical_datum: VerticalDatum::Geoid,
            vertical_offset: 0.0,
            priority: 0,
        }
    }

    /// Reads the command line's form: a path, directory, URL or list, then
    /// optionally `,vertical=geoid|ellipsoid`, `,offset=<metres>` and
    /// `,priority=<integer>`.
    pub fn parse(text: &str) -> Result<Self, CompileError> {
        let spec = SourceSpec::parse(text).map_err(|e| invalid(e.0))?;
        Ok(Self {
            path: spec.location,
            vertical_datum: spec.vertical_datum.into(),
            vertical_offset: spec.vertical_offset,
            priority: spec.priority,
        })
    }

    fn spec(&self) -> SourceSpec {
        SourceSpec {
            location: self.path.clone(),
            vertical_datum: self.vertical_datum.into(),
            vertical_offset: self.vertical_offset,
            priority: self.priority,
        }
    }
}

impl<'de> Deserialize<'de> for RasterSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Object {
            path: String,
            #[serde(default)]
            vertical_datum: VerticalDatum,
            #[serde(default)]
            vertical_offset: f64,
            #[serde(default)]
            priority: i32,
        }
        match Value::deserialize(deserializer)? {
            Value::String(path) => Ok(Self::new(path)),
            value @ Value::Object(_) => {
                let object: Object = serde_json::from_value(value)
                    .map_err(|e| serde::de::Error::custom(format!("a source object: {e}")))?;
                if !object.vertical_offset.is_finite() {
                    return Err(serde::de::Error::custom(
                        "a source's verticalOffset must be a finite number of metres",
                    ));
                }
                Ok(Self {
                    path: object.path,
                    vertical_datum: object.vertical_datum,
                    vertical_offset: object.vertical_offset,
                    priority: object.priority,
                })
            }
            _ => Err(serde::de::Error::custom(
                "a source is a path, URL or list file as a string, or an object \
                 {\"path\", \"verticalDatum\", \"verticalOffset\", \"priority\"}",
            )),
        }
    }
}

/// A number, or a word such as `"auto"`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum NumberOr {
    Number(f64),
    Text(String),
}

/// `dem`: raster-dem tiles (Terrarium or Terrain-RGB) in one archive.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct DemRequest {
    pub sources: Vec<RasterSource>,
    /// The archive to write; replaced if it exists.
    pub output: PathBuf,
    /// `pmtiles` or `mbtiles` [default: from the output's extension].
    #[serde(default)]
    pub archive: Option<String>,
    /// `terrarium` or `mapbox` [default: terrarium].
    #[serde(default)]
    pub encoding: Option<String>,
    /// `png` or `webp` [default: png].
    #[serde(default)]
    pub format: Option<String>,
    /// `"auto"`, `"full"` or a step in metres [default: auto].
    #[serde(default)]
    pub precision: Option<NumberOr>,
    /// 256 or 512 [default: 512].
    #[serde(default)]
    pub tile_size: Option<usize>,
    #[serde(default)]
    pub min_zoom: Option<u8>,
    /// A zoom or `"auto"` [default: auto, from the finest source].
    #[serde(default)]
    pub max_zoom: Option<NumberOr>,
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// `nearest`, `bilinear` or `cubic` [default: bilinear].
    #[serde(default)]
    pub resampling: Option<String>,
    /// The height written where no source has data [default: 0].
    #[serde(default)]
    pub nodata_height: Option<f32>,
    /// The band holding heights, from 1 [default: 1].
    #[serde(default)]
    pub band: Option<usize>,
    /// Every source's coordinate system, over what its GeoKeys say.
    #[serde(default)]
    pub source_crs: Option<String>,
    /// Every source's nodata value, over its GDAL_NODATA tag.
    #[serde(default)]
    pub source_nodata: Option<f64>,
    /// Memory for source blocks: `"2G"`, `"512M"`, or a number of MiB
    /// [default: 1G].
    #[serde(default)]
    pub cache: Option<NumberOr>,
    /// Worker threads [default: available cores].
    #[serde(default)]
    pub threads: Option<usize>,
    /// Metres over which a source fades into the ones below it where it
    /// ends [default: 0, the first source wins up to its edge].
    #[serde(default)]
    pub blend: f64,
    /// The geoid for `ellipsoid` sources: `"egm2008"` or `"egm96"`
    /// (bundled 15' grids) or a GeoTIFF of undulations in metres [default:
    /// egm2008].
    #[serde(default)]
    pub geoid: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub attribution: Option<String>,
}

impl DemRequest {
    /// Terrarium PNG tiles of `sources` at the zooms they support.
    pub fn new(sources: Vec<RasterSource>, output: impl Into<PathBuf>) -> Self {
        Self {
            sources,
            output: output.into(),
            archive: None,
            encoding: None,
            format: None,
            precision: None,
            tile_size: None,
            min_zoom: None,
            max_zoom: None,
            bounds: None,
            resampling: None,
            nodata_height: None,
            band: None,
            source_crs: None,
            source_nodata: None,
            cache: None,
            threads: None,
            geoid: None,
            name: None,
            description: None,
            attribution: None,
            blend: 0.0,
        }
    }

    /// Checks everything that needs no reading: the options and the output's
    /// place. [`run_dem`] runs it first.
    pub fn validate(&self) -> Result<(), CompileError> {
        dem_options(self).map(drop)
    }
}

/// The options every raster kind shares: how sources are read and
/// mosaicked.
struct MosaicOptions<'a> {
    band: Option<usize>,
    source_crs: Option<&'a String>,
    source_nodata: Option<f64>,
    cache: Option<&'a NumberOr>,
    threads: Option<usize>,
    blend: f64,
    geoid: Option<&'a String>,
}

macro_rules! mosaic_options {
    ($request:expr) => {
        MosaicOptions {
            band: $request.band,
            source_crs: $request.source_crs.as_ref(),
            source_nodata: $request.source_nodata,
            cache: $request.cache.as_ref(),
            threads: $request.threads,
            blend: $request.blend,
            geoid: $request.geoid.as_ref(),
        }
    };
}

/// `contours`: contour lines as one MVT layer in an archive.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ContoursRequest {
    pub sources: Vec<RasterSource>,
    pub output: PathBuf,
    #[serde(default)]
    pub archive: Option<String>,
    /// [default: 9]
    #[serde(default)]
    pub min_zoom: Option<u8>,
    /// [default: 14]
    #[serde(default)]
    pub max_zoom: Option<u8>,
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// `"auto"`, a minor interval in metres (majors every fifth line) or
    /// `"MINOR:MAJOR"` [default: auto].
    #[serde(default)]
    pub interval: Option<NumberOr>,
    /// Douglas-Peucker tolerance in 256 px tile pixels [default: 0.5].
    #[serde(default)]
    pub simplify: Option<f64>,
    /// The layer's name [default: contour].
    #[serde(default)]
    pub layer: Option<String>,
    #[serde(default)]
    pub resampling: Option<String>,
    /// The band holding heights, from 1 [default: 1].
    #[serde(default)]
    pub band: Option<usize>,
    /// Every source's coordinate system, over what its GeoKeys say.
    #[serde(default)]
    pub source_crs: Option<String>,
    /// Every source's nodata value, over its GDAL_NODATA tag.
    #[serde(default)]
    pub source_nodata: Option<f64>,
    /// Memory for source blocks: `"2G"`, `"512M"`, or a number of MiB
    /// [default: 1G].
    #[serde(default)]
    pub cache: Option<NumberOr>,
    /// Worker threads [default: available cores].
    #[serde(default)]
    pub threads: Option<usize>,
    /// Metres over which a source fades into the ones below it where it
    /// ends [default: 0, the first source wins up to its edge].
    #[serde(default)]
    pub blend: f64,
    /// The geoid for `ellipsoid` sources: `"egm2008"` or `"egm96"`
    /// (bundled 15' grids) or a GeoTIFF of undulations in metres [default:
    /// egm2008].
    #[serde(default)]
    pub geoid: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub attribution: Option<String>,
}

impl ContoursRequest {
    /// Contour lines of `sources` at zooms 9 to 14, at intervals chosen by zoom.
    pub fn new(sources: Vec<RasterSource>, output: impl Into<PathBuf>) -> Self {
        Self {
            sources,
            output: output.into(),
            archive: None,
            min_zoom: None,
            max_zoom: None,
            bounds: None,
            interval: None,
            simplify: None,
            layer: None,
            resampling: None,
            band: None,
            source_crs: None,
            source_nodata: None,
            cache: None,
            threads: None,
            geoid: None,
            name: None,
            attribution: None,
            blend: 0.0,
        }
    }
}

/// `raster_mosaic`: sources mosaicked into one float32 Cloud Optimized
/// GeoTIFF, the raster form of `reproject`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RasterMosaicRequest {
    pub sources: Vec<RasterSource>,
    /// The `.tif` to write; replaced if it exists.
    pub output: PathBuf,
    /// The target system as an EPSG code [default: EPSG:3857].
    #[serde(default)]
    pub to: Option<String>,
    /// `pixels` or `web-mercator` [default: pixels].
    #[serde(default)]
    pub align: Option<String>,
    /// With `web-mercator`: a zoom or `"auto"` [default: auto].
    #[serde(default)]
    pub zoom: Option<NumberOr>,
    /// Pixel size in the target's units [default: the finest source's].
    #[serde(default)]
    pub resolution: Option<f64>,
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    #[serde(default)]
    pub resampling: Option<String>,
    /// 256 or 512 [default: 256].
    #[serde(default)]
    pub block_size: Option<usize>,
    /// Write overviews down to one block [default: true].
    #[serde(default)]
    pub overviews: Option<bool>,
    /// The band holding heights, from 1 [default: 1].
    #[serde(default)]
    pub band: Option<usize>,
    /// Every source's coordinate system, over what its GeoKeys say.
    #[serde(default)]
    pub source_crs: Option<String>,
    /// Every source's nodata value, over its GDAL_NODATA tag.
    #[serde(default)]
    pub source_nodata: Option<f64>,
    /// Memory for source blocks: `"2G"`, `"512M"`, or a number of MiB
    /// [default: 1G].
    #[serde(default)]
    pub cache: Option<NumberOr>,
    /// Worker threads [default: available cores].
    #[serde(default)]
    pub threads: Option<usize>,
    /// Metres over which a source fades into the ones below it where it
    /// ends [default: 0, the first source wins up to its edge].
    #[serde(default)]
    pub blend: f64,
    /// The geoid for `ellipsoid` sources: `"egm2008"` or `"egm96"`
    /// (bundled 15' grids) or a GeoTIFF of undulations in metres [default:
    /// egm2008].
    #[serde(default)]
    pub geoid: Option<String>,
}

/// What a report says about one source.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RasterSourceReport {
    pub path: String,
    pub crs: String,
    pub width: u32,
    pub height: u32,
    pub overviews: usize,
    pub sample_type: String,
    pub nodata: Option<f64>,
    /// Ground size of a pixel at the source's centre, in metres.
    pub resolution: Option<f64>,
    pub bounds: CompileBounds,
    pub vertical_datum: VerticalDatum,
    pub vertical_offset: f64,
    pub priority: i32,
    /// The geoid grid an ellipsoidal source was moved with.
    pub geoid: Option<String>,
}

impl From<SourceInfo> for RasterSourceReport {
    fn from(info: SourceInfo) -> Self {
        let [west, south, east, north] = info.bounds;
        Self {
            path: info.location,
            crs: info.crs,
            width: info.width,
            height: info.height,
            overviews: info.overviews,
            sample_type: info.sample_type.to_string(),
            nodata: info.nodata,
            resolution: info.resolution_m,
            bounds: CompileBounds::new(north, south, east, west),
            vertical_datum: info.vertical_datum.into(),
            vertical_offset: info.vertical_offset,
            priority: info.priority,
            geoid: info.geoid,
        }
    }
}

/// What [`run_dem`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DemReport {
    pub output: PathBuf,
    /// `pmtiles` or `mbtiles`.
    pub archive: String,
    pub encoding: String,
    pub format: String,
    /// `"auto"`, `"full"` or the step in metres.
    pub precision: Value,
    pub tile_size: usize,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub bounds: CompileBounds,
    pub tiles: u64,
    pub bytes: u64,
    /// Tiles warped from the sources (the highest zoom).
    pub warped_tiles: u64,
    pub source_pixels_read: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub blend: f64,
    pub seconds: f64,
    /// Each source, in priority order.
    pub sources: Vec<RasterSourceReport>,
}

/// The intervals of one zoom of a [`ContoursReport`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ContourInterval {
    pub zoom: u8,
    pub minor: f64,
    pub major: f64,
}

/// What [`run_contours`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ContoursReport {
    pub output: PathBuf,
    pub archive: String,
    pub layer: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub intervals: Vec<ContourInterval>,
    pub bounds: CompileBounds,
    /// Tiles holding lines.
    pub tiles: u64,
    /// Tiles looked at.
    pub tiles_checked: u64,
    pub lines: u64,
    pub bytes: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub blend: f64,
    pub seconds: f64,
    pub sources: Vec<RasterSourceReport>,
}

/// What [`run_raster_mosaic`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RasterMosaicReport {
    pub output: PathBuf,
    /// The target system, such as `EPSG:3857`.
    pub crs: String,
    pub width: usize,
    pub height: usize,
    /// Pixel size in the target's units.
    pub resolution: f64,
    /// `[min x, min y, max x, max y]` in the target's units.
    pub extent: [f64; 4],
    /// The zoom a `web-mercator` alignment took.
    pub zoom: Option<u8>,
    /// Overview factors: 2, 4, 8, ...
    pub overviews: Vec<u32>,
    pub block_size: usize,
    pub blocks: u64,
    /// Blocks no source covers, left out of the file.
    pub empty_blocks: u64,
    pub bytes: u64,
    pub http_requests: u64,
    pub http_bytes: u64,
    pub blend: f64,
    pub seconds: f64,
    pub sources: Vec<RasterSourceReport>,
}

fn invalid(message: impl Into<String>) -> CompileError {
    CompileError::InvalidRequest(message.into())
}

fn choice<T>(
    value: Option<&str>,
    field: &str,
    parse: impl Fn(&str) -> Option<T>,
    choices: &str,
    default: T,
) -> Result<T, CompileError> {
    match value {
        None => Ok(default),
        Some(text) => {
            parse(text).ok_or_else(|| invalid(format!("{field} takes {choices}, got '{text}'")))
        }
    }
}

fn zoom(value: f64, field: &str) -> Result<u8, CompileError> {
    if value.fract() == 0.0 && (0.0..=f64::from(osm_raster::mercator::MAX_ZOOM)).contains(&value) {
        Ok(value as u8)
    } else {
        Err(invalid(format!(
            "{field} takes a zoom from 0 to {}, got {value}",
            osm_raster::mercator::MAX_ZOOM
        )))
    }
}

/// A zoom, `"auto"` (`None`) or nothing (`None`).
fn zoom_or_auto(value: Option<&NumberOr>, field: &str) -> Result<Option<u8>, CompileError> {
    match value {
        None => Ok(None),
        Some(NumberOr::Number(n)) => zoom(*n, field).map(Some),
        Some(NumberOr::Text(text)) if text == "auto" => Ok(None),
        Some(NumberOr::Text(text)) => Err(invalid(format!(
            "{field} takes a zoom or \"auto\", got '{text}'"
        ))),
    }
}

fn check_zoom(value: Option<u8>, field: &str) -> Result<Option<u8>, CompileError> {
    value.map(|z| zoom(f64::from(z), field)).transpose()
}

/// A request's bounds as WGS84 `[west, south, east, north]`.
fn bounds(bounds: Option<CompileBounds>) -> Result<Option<[f64; 4]>, CompileError> {
    let Some(b) = bounds else { return Ok(None) };
    let finite = [b.west, b.south, b.east, b.north]
        .iter()
        .all(|v| v.is_finite());
    if !finite || b.south >= b.north || b.west >= b.east {
        return Err(invalid(
            "bounds must have south below north and west below east (raster bounds cannot \
             cross the antimeridian)",
        ));
    }
    Ok(Some([b.west, b.south, b.east, b.north]))
}

fn memory_mib(value: Option<&NumberOr>) -> Result<usize, CompileError> {
    let mib = match value {
        None => return Ok(1024),
        Some(NumberOr::Number(n)) if n.is_finite() && *n >= 1.0 => *n,
        Some(NumberOr::Text(text)) => parse_memory(text).ok_or_else(|| {
            invalid(format!(
                "cache takes a size such as \"2G\" or \"512M\", got '{text}'"
            ))
        })?,
        Some(NumberOr::Number(n)) => {
            return Err(invalid(format!("cache takes MiB above 0, got {n}")));
        }
    };
    Ok((mib as usize).max(16))
}

/// A size such as `2G`, `512M` or `1.5GiB`, in MiB; a bare number is MiB.
fn parse_memory(text: &str) -> Option<f64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: f64 = number.parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    let scale = match unit.trim_end_matches('b').trim_end_matches('i') {
        "" | "m" => 1.0,
        "k" => 1.0 / 1024.0,
        "g" => 1024.0,
        "t" => 1024.0 * 1024.0,
        _ => return None,
    };
    let mib = number * scale;
    (mib.is_finite() && mib > 0.0).then_some(mib)
}

/// The source specs, in the text form osm-raster's options carry.
fn sources(sources: &[RasterSource]) -> Result<Vec<String>, CompileError> {
    if sources.is_empty() {
        return Err(invalid(
            "sources needs at least one GeoTIFF, directory, URL or .txt list",
        ));
    }
    sources
        .iter()
        .map(|source| {
            if source.path.trim().is_empty() {
                return Err(invalid("a source has an empty path"));
            }
            let text = source.spec().to_string();
            // The text form must read back as the same source: a path
            // holding ",vertical=" and the like cannot be given this way.
            match SourceSpec::parse(&text) {
                Ok(spec) if spec == source.spec() => Ok(text),
                _ => Err(invalid(format!(
                    "the source path '{}' holds a comma followed by vertical=, offset= or \
                     priority=; rename the file",
                    source.path
                ))),
            }
        })
        .collect()
}

fn source_options(mosaic: &MosaicOptions<'_>) -> Result<SourceOptions, CompileError> {
    let band = mosaic.band.unwrap_or(1);
    if band == 0 {
        return Err(invalid("band counts from 1"));
    }
    if !(mosaic.blend.is_finite() && mosaic.blend >= 0.0) {
        return Err(invalid(format!(
            "blend takes 0 or more metres, got {}",
            mosaic.blend
        )));
    }
    if let Some(geoid) = mosaic.geoid
        && !matches!(
            geoid.to_ascii_lowercase().as_str(),
            "egm2008" | "egm08" | "egm96"
        )
        && !osm_raster::source::is_url(geoid)
        && !std::path::Path::new(geoid).is_file()
    {
        return Err(invalid(format!(
            "the geoid grid {geoid} does not exist; give egm2008, egm96 or a GeoTIFF"
        )));
    }
    if let Some(nodata) = mosaic.source_nodata
        && nodata.is_infinite()
    {
        return Err(invalid("sourceNodata must be a finite number or NaN"));
    }
    Ok(SourceOptions {
        band,
        crs: mosaic.source_crs.cloned(),
        nodata: mosaic.source_nodata,
        blend: mosaic.blend,
        geoid: mosaic.geoid.cloned(),
        ..SourceOptions::default()
    })
}

fn threads(mosaic: &MosaicOptions<'_>) -> Result<Option<usize>, CompileError> {
    match mosaic.threads {
        Some(0) => Err(invalid("threads must be at least 1")),
        threads => Ok(threads),
    }
}

fn check_output(output: &std::path::Path) -> Result<(), CompileError> {
    if output.as_os_str().is_empty() || output.is_dir() {
        return Err(invalid(format!(
            "the output {} must be a file path",
            output.display()
        )));
    }
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return Err(invalid(format!(
            "the output's directory {} does not exist",
            parent.display()
        )));
    }
    Ok(())
}

fn resampling(value: Option<&str>) -> Result<Resampling, CompileError> {
    choice(
        value,
        "resampling",
        Resampling::from_id,
        "nearest, bilinear or cubic",
        Resampling::Bilinear,
    )
}

fn archive(value: Option<&str>) -> Result<Option<ArchiveFormat>, CompileError> {
    value
        .map(|text| {
            ArchiveFormat::from_id(text)
                .ok_or_else(|| invalid(format!("archive takes pmtiles or mbtiles, got '{text}'")))
        })
        .transpose()
}

fn source_reports(info: Vec<SourceInfo>) -> Vec<RasterSourceReport> {
    info.into_iter().map(RasterSourceReport::from).collect()
}

fn lonlat_bounds([west, south, east, north]: [f64; 4]) -> CompileBounds {
    CompileBounds::new(north, south, east, west)
}

/// The options [`run_dem`] runs with.
fn dem_options(request: &DemRequest) -> Result<DemOptions, CompileError> {
    check_output(&request.output)?;
    let mosaic = mosaic_options!(request);
    let precision = match &request.precision {
        None => Precision::Auto,
        Some(NumberOr::Number(m)) if m.is_finite() && *m > 0.0 => Precision::Metres(*m as f32),
        Some(NumberOr::Number(m)) => {
            return Err(invalid(format!(
                "precision must be above 0 metres, got {m}"
            )));
        }
        Some(NumberOr::Text(text)) => Precision::parse(text).ok_or_else(|| {
            invalid(format!(
                "precision takes \"auto\", \"full\" or a step in metres, got '{text}'"
            ))
        })?,
    };
    let tile_size = request.tile_size.unwrap_or(512);
    if !matches!(tile_size, 256 | 512) {
        return Err(invalid(format!(
            "tileSize must be 256 or 512, got {tile_size}"
        )));
    }
    let min_zoom = check_zoom(request.min_zoom, "minZoom")?.unwrap_or(0);
    let max_zoom = zoom_or_auto(request.max_zoom.as_ref(), "maxZoom")?;
    if let Some(max) = max_zoom
        && min_zoom > max
    {
        return Err(invalid(format!(
            "minZoom {min_zoom} is above maxZoom {max}"
        )));
    }
    let nodata_height = request.nodata_height.unwrap_or(0.0);
    if !nodata_height.is_finite() {
        return Err(invalid("nodataHeight must be a finite number of metres"));
    }
    Ok(DemOptions {
        sources: sources(&request.sources)?,
        output: request.output.clone(),
        archive: archive(request.archive.as_deref())?,
        encoding: choice(
            request.encoding.as_deref(),
            "encoding",
            DemEncoding::from_id,
            "terrarium or mapbox",
            DemEncoding::Terrarium,
        )?,
        format: choice(
            request.format.as_deref(),
            "format",
            ImageFormat::from_id,
            "png or webp",
            ImageFormat::Png,
        )?,
        precision,
        tile_size,
        min_zoom,
        max_zoom,
        bounds: bounds(request.bounds)?,
        resampling: resampling(request.resampling.as_deref())?,
        nodata_height,
        source: source_options(&mosaic)?,
        cache_mib: memory_mib(mosaic.cache)?,
        threads: threads(&mosaic)?,
        scratch: None,
        name: request.name.clone(),
        description: request.description.clone(),
        attribution: request.attribution.clone(),
    })
}

/// Raster-dem tiles from the request's sources: Terrarium or Terrain-RGB,
/// PNG or WebP, in PMTiles or MBTiles. Stages: `open`, `tiles`, `write`.
pub fn run_dem(
    request: &DemRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<DemReport, CompileError> {
    let options = dem_options(request)?;
    let report = relay(
        |progress, cancel| osm_raster::dem::run(&options, progress, cancel),
        |event| dem_event(event, "about "),
        progress,
        cancelled,
    )?;
    Ok(DemReport {
        output: report.output,
        archive: report.archive.id().to_string(),
        encoding: report.encoding.id().to_string(),
        format: report.format.id().to_string(),
        precision: match report.precision {
            Precision::Auto => "auto".into(),
            Precision::Full => "full".into(),
            Precision::Metres(m) => m.into(),
        },
        tile_size: report.tile_size,
        min_zoom: report.min_zoom,
        max_zoom: report.max_zoom,
        bounds: lonlat_bounds(report.bounds),
        tiles: report.tiles,
        bytes: report.bytes,
        warped_tiles: report.warped_tiles,
        source_pixels_read: report.source_pixels_read,
        http_requests: report.http_requests,
        http_bytes: report.http_bytes,
        blend: report.blend,
        seconds: report.seconds,
        sources: source_reports(report.source_info),
    })
}

fn dem_event(event: DemProgress, about: &str) -> Event {
    match event {
        DemProgress::Opening { opened, total } => Event {
            stage: STAGE_OPEN,
            message: format!("Opened {opened} of {total} sources"),
            fraction: Some(opened as f64 / total.max(1) as f64),
            started: false,
        },
        DemProgress::Tiles {
            done,
            estimated,
            bytes,
        } => Event {
            stage: STAGE_TILES,
            message: format!(
                "{done} of {about}{estimated} tiles, {:.1} MB",
                bytes as f64 / 1e6
            ),
            fraction: Some((done as f64 / estimated.max(1) as f64).min(1.0)),
            started: true,
        },
        DemProgress::Writing { tiles } => Event {
            stage: STAGE_WRITE,
            message: format!("Writing {tiles} tiles to the archive"),
            fraction: None,
            started: true,
        },
    }
}

/// The options [`run_contours`] runs with.
fn contour_options(request: &ContoursRequest) -> Result<ContourOptions, CompileError> {
    check_output(&request.output)?;
    let mosaic = mosaic_options!(request);
    let defaults = ContourOptions::default();
    let min_zoom = check_zoom(request.min_zoom, "minZoom")?.unwrap_or(defaults.min_zoom);
    let max_zoom = check_zoom(request.max_zoom, "maxZoom")?.unwrap_or(defaults.max_zoom);
    if min_zoom > max_zoom {
        return Err(invalid(format!(
            "minZoom {min_zoom} is above maxZoom {max_zoom}"
        )));
    }
    let intervals = match &request.interval {
        None => Some(Intervals::Auto),
        Some(NumberOr::Number(minor)) => Intervals::parse(&minor.to_string()),
        Some(NumberOr::Text(text)) => Intervals::parse(text),
    }
    .ok_or_else(|| {
        invalid("interval takes \"auto\", a minor interval in metres or \"MINOR:MAJOR\"")
    })?;
    let simplify = request.simplify.unwrap_or(defaults.simplify);
    if !(simplify.is_finite() && simplify >= 0.0) {
        return Err(invalid("simplify takes 0 or more pixels"));
    }
    let layer = request.layer.clone().unwrap_or(defaults.layer);
    if layer.is_empty() {
        return Err(invalid("layer cannot be empty"));
    }
    Ok(ContourOptions {
        sources: sources(&request.sources)?,
        output: request.output.clone(),
        archive: archive(request.archive.as_deref())?,
        min_zoom,
        max_zoom,
        bounds: bounds(request.bounds)?,
        intervals,
        simplify,
        layer,
        resampling: resampling(request.resampling.as_deref())?,
        source: source_options(&mosaic)?,
        cache_mib: memory_mib(mosaic.cache)?,
        threads: threads(&mosaic)?,
        scratch: None,
        name: request.name.clone(),
        attribution: request.attribution.clone(),
    })
}

/// Contour lines from the request's sources as one MVT layer (`ele`,
/// `level`) in PMTiles or MBTiles. Stages: `open`, `tiles`, `write`.
pub fn run_contours(
    request: &ContoursRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<ContoursReport, CompileError> {
    let options = contour_options(request)?;
    let report = relay(
        |progress, cancel| osm_raster::contour::run(&options, progress, cancel),
        |event| dem_event(event, ""),
        progress,
        cancelled,
    )?;
    Ok(ContoursReport {
        output: report.output,
        archive: report.archive.id().to_string(),
        layer: options.layer.clone(),
        min_zoom: report.min_zoom,
        max_zoom: report.max_zoom,
        intervals: (report.min_zoom..=report.max_zoom)
            .map(|zoom| {
                let (minor, major) = options.intervals.at(zoom);
                ContourInterval { zoom, minor, major }
            })
            .collect(),
        bounds: lonlat_bounds(report.bounds),
        tiles: report.tiles,
        tiles_checked: report.tiles_checked,
        lines: report.lines,
        bytes: report.bytes,
        http_requests: report.http_requests,
        http_bytes: report.http_bytes,
        blend: report.blend,
        seconds: report.seconds,
        sources: source_reports(report.source_info),
    })
}

/// The options [`run_raster_mosaic`] runs with.
fn reproject_options(request: &RasterMosaicRequest) -> Result<ReprojectOptions, CompileError> {
    check_output(&request.output)?;
    let mosaic = mosaic_options!(request);
    let defaults = ReprojectOptions::default();
    let align = match request.align.as_deref() {
        None | Some("pixels") => Align::Pixels,
        Some("web-mercator" | "web_mercator" | "webmercator" | "tiles") => Align::WebMercator,
        Some(other) => {
            return Err(invalid(format!(
                "align takes pixels or web-mercator, got '{other}'"
            )));
        }
    };
    let zoom = zoom_or_auto(request.zoom.as_ref(), "zoom")?;
    if let Some(resolution) = request.resolution
        && !(resolution.is_finite() && resolution > 0.0)
    {
        return Err(invalid("resolution must be above 0"));
    }
    if align == Align::WebMercator && request.resolution.is_some() {
        return Err(invalid(
            "align web-mercator takes its pixel size from the zoom, not resolution",
        ));
    }
    if align == Align::Pixels && zoom.is_some() {
        return Err(invalid("zoom is for align web-mercator"));
    }
    let block_size = request.block_size.unwrap_or(defaults.block_size);
    if !matches!(block_size, 256 | 512) {
        return Err(invalid(format!(
            "blockSize must be 256 or 512, got {block_size}"
        )));
    }
    Ok(ReprojectOptions {
        sources: sources(&request.sources)?,
        output: request.output.clone(),
        to: request.to.clone().unwrap_or(defaults.to),
        align,
        zoom,
        resolution: request.resolution,
        bounds: bounds(request.bounds)?,
        resampling: resampling(request.resampling.as_deref())?,
        block_size,
        overviews: request.overviews.unwrap_or(true),
        source: source_options(&mosaic)?,
        cache_mib: memory_mib(mosaic.cache)?,
        threads: threads(&mosaic)?,
    })
}

/// The request's sources mosaicked (by priority, first wins or blended),
/// optionally reprojected, into one float32 Cloud Optimized GeoTIFF, NaN
/// where no source has data. Stages: `open`, `blocks`, `write`.
pub fn run_raster_mosaic(
    request: &RasterMosaicRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<RasterMosaicReport, CompileError> {
    let options = reproject_options(request)?;
    let report = relay(
        |progress, cancel| osm_raster::reproject::reproject_raster(&options, progress, cancel),
        |event| match event {
            ReprojectProgress::Opening { opened, total } => Event {
                stage: STAGE_OPEN,
                message: format!("Opened {opened} of {total} sources"),
                fraction: Some(opened as f64 / total.max(1) as f64),
                started: false,
            },
            ReprojectProgress::Blocks { done, total } => Event {
                stage: STAGE_BLOCKS,
                message: format!("{done} of {total} blocks"),
                fraction: Some(done as f64 / total.max(1) as f64),
                started: true,
            },
            ReprojectProgress::Overviews => Event {
                stage: STAGE_WRITE,
                message: "Writing overviews and the COG".into(),
                fraction: None,
                started: true,
            },
        },
        progress,
        cancelled,
    )?;
    Ok(RasterMosaicReport {
        output: report.output,
        crs: report.crs,
        width: report.width,
        height: report.height,
        resolution: report.resolution,
        extent: report.bounds,
        zoom: report.zoom,
        overviews: report.overviews,
        block_size: report.block_size,
        blocks: report.blocks,
        empty_blocks: report.empty_blocks,
        bytes: report.bytes,
        http_requests: report.http_requests,
        http_bytes: report.http_bytes,
        blend: report.blend,
        seconds: report.seconds,
        sources: source_reports(report.source_info),
    })
}

/// A progress event in the convention's terms.
struct Event {
    stage: &'static str,
    message: String,
    fraction: Option<f64>,
    /// Whether the work is past opening its sources: a failure from then
    /// on is the run's, before it the request's.
    started: bool,
}

/// Runs `work` on a thread of its own, relaying its progress events to
/// `progress` and `cancelled` to it, from this thread.
fn relay<E: Send, R: Send>(
    work: impl FnOnce(&(dyn Fn(E) + Sync), &(dyn Fn() -> bool + Sync)) -> osm_raster::Result<R> + Send,
    describe: impl Fn(E) -> Event,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<R, CompileError> {
    if cancelled() {
        return Err(CompileError::Cancelled);
    }
    let stop = AtomicBool::new(false);
    let (sender, receiver) = mpsc::channel::<E>();
    let mut started = false;
    let result = std::thread::scope(|scope| {
        let stop = &stop;
        let worker = scope.spawn(move || {
            work(
                &|event| {
                    let _ = sender.send(event);
                },
                &|| stop.load(Ordering::Relaxed),
            )
        });
        loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(event) => {
                    let event = describe(event);
                    started |= event.started;
                    progress(event.stage, &event.message, event.fraction);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if !stop.load(Ordering::Relaxed) && cancelled() {
                stop.store(true, Ordering::Relaxed);
            }
        }
        worker.join()
    });
    match result {
        Ok(Ok(report)) => Ok(report),
        Ok(Err(_)) if stop.load(Ordering::Relaxed) => Err(CompileError::Cancelled),
        Ok(Err(error)) if started => Err(CompileError::other(error.0)),
        Ok(Err(error)) => Err(CompileError::InvalidRequest(error.0)),
        Err(_) => Err(CompileError::other("the raster work panicked".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sources_are_strings_or_objects() {
        let request: DemRequest = serde_json::from_value(json!({
            "sources": [
                "glo30/",
                {"path": "drone.tif", "verticalDatum": "ellipsoid", "verticalOffset": -1.5, "priority": 2},
                {"path": "lidar.tif"}
            ],
            "output": "terrain.pmtiles",
            "maxZoom": "auto",
            "blend": 50,
            "cache": "512M"
        }))
        .unwrap();
        let options = dem_options(&request).unwrap();
        assert_eq!(
            options.sources,
            [
                "glo30/",
                "drone.tif,vertical=ellipsoid,offset=-1.5,priority=2",
                "lidar.tif"
            ]
        );
        assert_eq!(options.max_zoom, None);
        assert_eq!(options.source.blend, 50.0);
        assert_eq!(options.cache_mib, 512);

        for (bad, needle) in [
            (
                json!({"sources": [{"path": "a.tif", "vertical": "x"}], "output": "o.pmtiles"}),
                "unknown field",
            ),
            (
                json!({"sources": [{"path": "a.tif", "verticalDatum": "sea"}], "output": "o.pmtiles"}),
                "unknown variant",
            ),
            (
                json!({"sources": [3], "output": "o.pmtiles"}),
                "a source is",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "tileSize2": 3}),
                "unknown field",
            ),
        ] {
            let error = serde_json::from_value::<DemRequest>(bad)
                .unwrap_err()
                .to_string();
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn bad_requests_fail_before_any_work() {
        let dem = |value: Value| dem_options(&serde_json::from_value(value).unwrap());
        for (value, needle) in [
            (
                json!({"sources": [], "output": "o.pmtiles"}),
                "at least one",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "tileSize": 300}),
                "tileSize",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "maxZoom": 30}),
                "maxZoom",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "maxZoom": "max"}),
                "maxZoom",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "minZoom": 9, "maxZoom": 5}),
                "above",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "blend": -1}),
                "blend",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "encoding": "rgb"}),
                "encoding",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles", "geoid": "/nope/geoid.tif"}),
                "geoid",
            ),
            (
                json!({"sources": ["a.tif"], "output": "/nope/o.pmtiles"}),
                "directory",
            ),
            (
                json!({"sources": ["a.tif"], "output": "o.pmtiles",
                    "bounds": {"north": 1, "south": 0, "east": -170, "west": 170}}),
                "antimeridian",
            ),
            (
                json!({"sources": ["a,offset=1.tif"], "output": "o.pmtiles"}),
                "rename",
            ),
        ] {
            let error = dem(value).unwrap_err();
            assert_eq!(error.kind(), "invalid_request");
            assert!(error.message().contains(needle), "{needle}: {error}");
        }
        let contours = |value: Value| contour_options(&serde_json::from_value(value).unwrap());
        assert!(
            contours(json!({"sources": ["a.tif"], "output": "c.pmtiles", "interval": "50:10"}))
                .is_err()
        );
        let options =
            contours(json!({"sources": ["a.tif"], "output": "c.pmtiles", "interval": 20})).unwrap();
        assert_eq!(
            options.intervals,
            Intervals::Fixed {
                minor: 20.0,
                major: 100.0
            }
        );
        let mosaic = |value: Value| reproject_options(&serde_json::from_value(value).unwrap());
        assert!(mosaic(json!({"sources": ["a.tif"], "output": "m.tif", "align": "web-mercator", "resolution": 10})).is_err());
        assert!(mosaic(json!({"sources": ["a.tif"], "output": "m.tif", "zoom": 12})).is_err());
        let options = mosaic(
            json!({"sources": ["a.tif"], "output": "m.tif", "align": "web-mercator", "zoom": 12}),
        )
        .unwrap();
        assert_eq!(
            (options.align, options.zoom, options.to.as_str()),
            (Align::WebMercator, Some(12), "EPSG:3857")
        );
    }

    #[test]
    fn memory_sizes_read_as_the_command_line_reads_them() {
        assert_eq!(parse_memory("2G"), Some(2048.0));
        assert_eq!(parse_memory("512M"), Some(512.0));
        assert_eq!(parse_memory("1.5GiB"), Some(1536.0));
        assert_eq!(parse_memory("100"), Some(100.0));
        assert_eq!(parse_memory("lots"), None);
    }
}
