//! Raster sources: GeoTIFFs and Cloud Optimized GeoTIFFs, read from a file
//! or over HTTP by byte ranges.
//!
//! A source exposes its coordinate system, one geotransform per resolution
//! level (the full image and each overview), its nodata value and windowed
//! reads of one band as `f32`, with nodata as NaN.
//!
//! The georeferencing follows the GeoTIFF 1.1 rules as geotiff-reader
//! (MIT OR Apache-2.0) applies them, rebuilt here on tiff-reader so that a
//! remote file can be read through this crate's own HTTP source.

use crate::crs::Crs;
use crate::mercator::{EXTENT, bounds_from_lonlat, bounds_to_lonlat};
use crate::vertical::{HeightAdjust, VerticalDatum};
use crate::{RasterError, Result};
use geotiff_core::{CrsInfo, GeoKeyDirectory, GeoTransform, ModelType, RasterType};
use std::path::Path;
use std::sync::Arc;
use tiff_reader::{Ifd, OpenOptions, TagValue, TiffFile};

const TAG_NEW_SUBFILE_TYPE: u16 = 254;
const TAG_SUBFILE_TYPE: u16 = 255;
const TAG_MODEL_PIXEL_SCALE: u16 = 33550;
const TAG_MODEL_TIEPOINT: u16 = 33922;
const TAG_MODEL_TRANSFORMATION: u16 = 34264;
const TAG_GEO_KEY_DIRECTORY: u16 = 34735;
const TAG_GEO_DOUBLE_PARAMS: u16 = 34736;
const TAG_GEO_ASCII_PARAMS: u16 = 34737;
const TAG_GDAL_NODATA: u16 = 42113;

/// How a source is opened.
#[derive(Debug, Clone)]
pub struct SourceOptions {
    /// The band to read, counted from 1.
    pub band: usize,
    /// The coordinate system, overriding the file's own: for files with
    /// none, or with one this crate does not know.
    pub crs: Option<String>,
    /// The nodata value, overriding the file's own.
    pub nodata: Option<f64>,
    /// The decoded blocks kept in memory, in MiB.
    pub block_cache_mib: usize,
    /// Where a source ends (its edge or its nodata) over one listed after
    /// it, blend the two over this many metres instead of switching at
    /// once; 0 keeps the first source's heights up to its edge.
    pub blend: f64,
    /// The geoid for sources with ellipsoidal heights: `egm2008` or
    /// `egm96` (bundled 15' grids), or a GeoTIFF of undulations in metres;
    /// the bundled EGM2008 when `None`.
    pub geoid: Option<String>,
}

impl Default for SourceOptions {
    fn default() -> Self {
        Self {
            band: 1,
            crs: None,
            nodata: None,
            block_cache_mib: 256,
            blend: 0.0,
            geoid: None,
        }
    }
}

/// One source as given: a path, directory, URL or list file, and what its
/// heights mean.
///
/// As text (the command line's form), the location may be followed by
/// comma-separated keys: `vertical=geoid|ellipsoid`, `offset=<metres>` and
/// `priority=<integer>`, as in `drone.tif,vertical=ellipsoid,offset=-1.5`.
/// A comma not followed by one of these keys belongs to the location.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SourceSpec {
    pub location: String,
    pub vertical_datum: VerticalDatum,
    /// Metres added to every height (after the datum change).
    pub vertical_offset: f64,
    /// Sources with a higher priority win where they overlap; equal
    /// priorities keep their order, the first listed winning. 0 by default.
    pub priority: i32,
}

impl SourceSpec {
    /// The keys the text form takes after the location.
    pub const KEYS: [&str; 3] = ["vertical", "offset", "priority"];

    pub fn new(location: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            vertical_datum: VerticalDatum::Geoid,
            vertical_offset: 0.0,
            priority: 0,
        }
    }

    /// Reads `LOCATION[,vertical=...][,offset=...][,priority=...]`.
    pub fn parse(text: &str) -> Result<Self> {
        let mut location = String::new();
        let mut keys: Vec<(&str, &str)> = Vec::new();
        for (index, token) in text.split(',').enumerate() {
            match token.split_once('=') {
                Some((key, value)) if index > 0 && Self::KEYS.contains(&key.trim()) => {
                    keys.push((key.trim(), value.trim()));
                }
                _ if keys.is_empty() => {
                    if index > 0 {
                        location.push(',');
                    }
                    location.push_str(token);
                }
                _ => {
                    return Err(RasterError(format!(
                        "{text}: '{token}' is not one of {}=...",
                        Self::KEYS.join("=..., ")
                    )));
                }
            }
        }
        if location.is_empty() {
            return Err(RasterError(format!("{text}: no source before the options")));
        }
        let mut spec = Self::new(location);
        for (key, value) in keys {
            match key {
                "vertical" => {
                    spec.vertical_datum = VerticalDatum::from_id(value).ok_or_else(|| {
                        RasterError(format!(
                            "{text}: vertical takes geoid or ellipsoid, got '{value}'"
                        ))
                    })?;
                }
                "offset" => {
                    spec.vertical_offset = value
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| {
                            RasterError(format!(
                                "{text}: offset takes metres, such as -1.5, got '{value}'"
                            ))
                        })?;
                }
                _ => {
                    spec.priority = value.parse().map_err(|_| {
                        RasterError(format!("{text}: priority takes an integer, got '{value}'"))
                    })?;
                }
            }
        }
        Ok(spec)
    }

    /// Whether any key differs from its default.
    pub fn has_options(&self) -> bool {
        self.vertical_datum != VerticalDatum::Geoid
            || self.vertical_offset != 0.0
            || self.priority != 0
    }

    /// The same settings for another location.
    pub fn with_location(&self, location: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            ..self.clone()
        }
    }
}

impl std::fmt::Display for SourceSpec {
    /// The text form [`SourceSpec::parse`] reads, with only the keys that
    /// differ from their defaults.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.location)?;
        if self.vertical_datum != VerticalDatum::Geoid {
            write!(f, ",vertical={}", self.vertical_datum.id())?;
        }
        if self.vertical_offset != 0.0 {
            write!(f, ",offset={}", self.vertical_offset)?;
        }
        if self.priority != 0 {
            write!(f, ",priority={}", self.priority)?;
        }
        Ok(())
    }
}

/// What a report says about one opened source.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SourceInfo {
    pub location: String,
    pub crs: String,
    pub width: u32,
    pub height: u32,
    /// Overviews in the file.
    pub overviews: usize,
    /// The sample type, such as `Float32`.
    pub sample_type: &'static str,
    pub nodata: Option<f64>,
    /// The ground size of a full-resolution pixel at the source's centre,
    /// in metres.
    pub resolution_m: Option<f64>,
    /// WGS84 `[west, south, east, north]`, clamped to the Web Mercator
    /// square.
    pub bounds: [f64; 4],
    pub vertical_datum: VerticalDatum,
    pub vertical_offset: f64,
    pub priority: i32,
    /// The geoid grid an ellipsoidal source's heights were moved with.
    pub geoid: Option<String>,
}

/// One resolution of a source: the full image or an overview.
#[derive(Debug, Clone)]
pub struct Level {
    ifd: usize,
    pub width: u32,
    pub height: u32,
    /// From pixel corners (column, row) to the source's coordinates.
    pub transform: GeoTransform,
}

impl Level {
    /// Source coordinates as fractional pixel coordinates of this level, or
    /// `None` when the transform cannot be inverted.
    pub fn to_pixel(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        self.transform.geo_to_pixel(x, y)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sample {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    F32,
    F64,
}

impl Sample {
    fn of(ifd: &Ifd, band: usize) -> Result<Self> {
        let bits = ifd.bits_per_sample().map_err(tiff_error)?;
        let formats = ifd.sample_format().map_err(tiff_error)?;
        let bits = *bits.get(band).or(bits.first()).unwrap_or(&8);
        let format = *formats.get(band).or(formats.first()).unwrap_or(&1);
        Ok(match (format, bits) {
            (1, 8) => Self::U8,
            (2, 8) => Self::I8,
            (1, 16) => Self::U16,
            (2, 16) => Self::I16,
            (1, 32) => Self::U32,
            (2, 32) => Self::I32,
            (3, 32) => Self::F32,
            (3, 64) => Self::F64,
            _ => {
                return Err(RasterError(format!(
                    "{bits}-bit samples of format {format} are not supported; DEMs are read \
                     from 8, 16 or 32-bit integers or 32 or 64-bit floats"
                )));
            }
        })
    }

    fn bytes(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::U8 => "UInt8",
            Self::I8 => "Int8",
            Self::U16 => "UInt16",
            Self::I16 => "Int16",
            Self::U32 => "UInt32",
            Self::I32 => "Int32",
            Self::F32 => "Float32",
            Self::F64 => "Float64",
        }
    }
}

fn tiff_error(error: tiff_reader::TiffError) -> RasterError {
    RasterError(error.to_string())
}

/// A GeoTIFF opened for reading.
pub struct RasterSource {
    location: String,
    tiff: TiffFile,
    crs: Crs,
    levels: Vec<Level>,
    nodata: Option<f64>,
    band: usize,
    bands: usize,
    sample: Sample,
    bounds: [f64; 4],
    mercator_bounds: [f64; 4],
    vertical: Option<u16>,
    http: Option<Arc<crate::http::HttpSource>>,
    spec: SourceSpec,
    heights: Option<HeightAdjust>,
}

impl std::fmt::Debug for RasterSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RasterSource")
            .field("location", &self.location)
            .field("crs", &self.crs)
            .field("width", &self.width())
            .field("height", &self.height())
            .finish()
    }
}

/// Whether a location is a URL read over HTTP.
pub fn is_url(location: &str) -> bool {
    let lower = location.get(..8).unwrap_or(location).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

impl RasterSource {
    /// Opens a GeoTIFF from a path or an `http(s)://` URL.
    pub fn open(location: &str, options: &SourceOptions) -> Result<Self> {
        let open_options = OpenOptions {
            block_cache_bytes: options.block_cache_mib.max(8) * 1024 * 1024,
            block_cache_slots: 4096,
            ..OpenOptions::default()
        };
        let (tiff, http) = if is_url(location) {
            let source = Arc::new(crate::http::HttpSource::open(location)?);
            let tiff = TiffFile::from_source_with_options(source.clone(), open_options)
                .map_err(|e| RasterError(format!("{location}: {e}")))?;
            (tiff, Some(source))
        } else {
            if !Path::new(location).is_file() {
                return Err(RasterError(format!("{location}: no such file")));
            }
            let tiff = TiffFile::open_with_options(location, open_options)
                .map_err(|e| RasterError(format!("{location}: {e}")))?;
            (tiff, None)
        };
        Self::from_tiff(location.to_string(), tiff, http, options)
            .map_err(|e| RasterError(format!("{location}: {e}")))
    }

    fn from_tiff(
        location: String,
        tiff: TiffFile,
        http: Option<Arc<crate::http::HttpSource>>,
        options: &SourceOptions,
    ) -> Result<Self> {
        let ifds = tiff.ifds();
        let metadata_index = ifds
            .iter()
            .position(|ifd| ifd.tag(TAG_GEO_KEY_DIRECTORY).is_some())
            .or_else(|| ifds.iter().position(has_model_georeferencing))
            .ok_or("not a GeoTIFF: no GeoKeys and no georeferencing tags")?;
        let metadata = &ifds[metadata_index];
        let geokeys = geokey_directory(metadata)?;
        let info = CrsInfo::from_geokeys(&geokeys);
        let base_index = if reduced_resolution(metadata) {
            ifds.iter()
                .enumerate()
                .skip(metadata_index + 1)
                .find_map(|(i, ifd)| (!reduced_resolution(ifd)).then_some(i))
                .unwrap_or(metadata_index)
        } else {
            metadata_index
        };
        let base = &ifds[base_index];
        let transform = model_transform(metadata, info.raster_type_enum())?
            .ok_or("the GeoTIFF has no usable geotransform")?;
        if transform.skew_x != 0.0 || transform.skew_y != 0.0 {
            return Err("rotated or skewed rasters are not supported".into());
        }
        let bands = usize::from(base.samples_per_pixel());
        if options.band == 0 || options.band > bands {
            return Err(RasterError(format!(
                "band {} asked for, but the file has {bands}",
                options.band
            )));
        }
        let band = options.band - 1;
        let sample = Sample::of(base, band)?;
        let mut levels = vec![Level {
            ifd: base_index,
            width: base.width(),
            height: base.height(),
            transform,
        }];
        for (index, ifd) in ifds.iter().enumerate() {
            if index == base_index || index == metadata_index || !is_overview(base, ifd) {
                continue;
            }
            let fx = f64::from(base.width()) / f64::from(ifd.width());
            let fy = f64::from(base.height()) / f64::from(ifd.height());
            levels.push(Level {
                ifd: index,
                width: ifd.width(),
                height: ifd.height(),
                transform: GeoTransform {
                    origin_x: transform.origin_x,
                    pixel_width: transform.pixel_width * fx,
                    skew_x: 0.0,
                    origin_y: transform.origin_y,
                    skew_y: 0.0,
                    pixel_height: transform.pixel_height * fy,
                },
            });
        }
        levels[1..].sort_by_key(|level| std::cmp::Reverse(level.width));
        let crs = match &options.crs {
            Some(text) => Crs::parse(text)?,
            None => crs_of(&info, &geokeys)?,
        };
        let nodata = match options.nodata {
            Some(value) => Some(value),
            None => match metadata.tag(TAG_GDAL_NODATA).map(|tag| &tag.value) {
                Some(TagValue::Ascii(text)) => {
                    let text = text.trim_matches(char::from(0)).trim();
                    Some(text.parse::<f64>().map_err(|_| {
                        RasterError(format!("the nodata value '{text}' is not a number"))
                    })?)
                }
                _ => None,
            },
        };
        let bounds = transform.bounds(base.width(), base.height());
        let bounds = [
            bounds[0].min(bounds[2]),
            bounds[1].min(bounds[3]),
            bounds[0].max(bounds[2]),
            bounds[1].max(bounds[3]),
        ];
        let mercator_bounds = mercator_footprint(&crs, bounds)
            .ok_or("the raster's extent does not reproject to Web Mercator")?;
        Ok(Self {
            tiff,
            crs,
            levels,
            nodata,
            band,
            bands,
            sample,
            bounds,
            mercator_bounds,
            vertical: info.vertical_epsg(),
            spec: SourceSpec::new(location.clone()),
            location,
            http,
            heights: None,
        })
    }

    /// The path or URL the source was opened from.
    pub fn location(&self) -> &str {
        &self.location
    }

    pub fn crs(&self) -> &Crs {
        &self.crs
    }

    pub fn width(&self) -> u32 {
        self.levels[0].width
    }

    pub fn height(&self) -> u32 {
        self.levels[0].height
    }

    pub fn band_count(&self) -> usize {
        self.bands
    }

    /// The name of the sample type, such as `Float32`.
    pub fn sample_type(&self) -> &'static str {
        self.sample.name()
    }

    pub fn nodata(&self) -> Option<f64> {
        self.nodata
    }

    /// The full image first, then each overview from the largest down.
    pub fn levels(&self) -> &[Level] {
        &self.levels
    }

    /// The extent in the source's coordinates: `[min x, min y, max x, max y]`.
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    /// The extent in Web Mercator metres, clamped to the tile grid.
    pub fn mercator_bounds(&self) -> [f64; 4] {
        self.mercator_bounds
    }

    /// The EPSG code of the vertical coordinate system the file declares.
    pub fn vertical_epsg(&self) -> Option<u16> {
        self.vertical
    }

    /// The size of a full-resolution pixel in Web Mercator metres at the
    /// centre of the source, the smaller of its two sides.
    pub fn mercator_resolution(&self) -> Option<f64> {
        let level = &self.levels[0];
        let (cx, cy) = (f64::from(level.width) / 2.0, f64::from(level.height) / 2.0);
        let at = |c: f64, r: f64| {
            let (x, y) = level.transform.pixel_to_geo(c, r);
            let (lon, lat) = self.crs.to_lonlat(x, y)?;
            Some(crate::crs::lonlat_to_mercator(lon, lat))
        };
        let origin = at(cx, cy)?;
        let right = at(cx + 1.0, cy)?;
        let down = at(cx, cy + 1.0)?;
        let dx = ((right.0 - origin.0).powi(2) + (right.1 - origin.1).powi(2)).sqrt();
        let dy = ((down.0 - origin.0).powi(2) + (down.1 - origin.1).powi(2)).sqrt();
        let resolution = dx.min(dy);
        (resolution.is_finite() && resolution > 0.0).then_some(resolution)
    }

    /// Sets what the source's heights mean: its datum, offset and priority,
    /// and the geoid grid an ellipsoidal source is moved with.
    pub fn set_spec(&mut self, spec: &SourceSpec, geoid: Option<Arc<crate::vertical::Geoid>>) {
        self.spec = spec.with_location(self.location.clone());
        let adjust = HeightAdjust {
            offset: spec.vertical_offset,
            geoid: match spec.vertical_datum {
                VerticalDatum::Ellipsoid => geoid,
                VerticalDatum::Geoid => None,
            },
        };
        self.heights = (!adjust.is_identity()).then_some(adjust);
    }

    /// The source's settings: datum, offset and priority.
    pub fn spec(&self) -> &SourceSpec {
        &self.spec
    }

    /// What is added to the heights read, if anything.
    pub fn heights(&self) -> Option<&HeightAdjust> {
        self.heights.as_ref()
    }

    /// What a report says about the source.
    pub fn info(&self) -> SourceInfo {
        let bounds = bounds_to_lonlat(self.mercator_bounds);
        let resolution_m = self.mercator_resolution().map(|r| {
            let lat = (bounds[1] + bounds[3]) / 2.0;
            r * lat.to_radians().cos()
        });
        SourceInfo {
            location: self.location.clone(),
            crs: self.crs.name(),
            width: self.width(),
            height: self.height(),
            overviews: self.levels.len() - 1,
            sample_type: self.sample.name(),
            nodata: self.nodata,
            resolution_m,
            bounds,
            vertical_datum: self.spec.vertical_datum,
            vertical_offset: self.spec.vertical_offset,
            priority: self.spec.priority,
            geoid: self
                .heights
                .as_ref()
                .and_then(|h| h.geoid.as_ref())
                .map(|g| g.name().to_string()),
        }
    }

    /// HTTP requests made and bytes read so far, for a remote source.
    pub fn http_stats(&self) -> Option<(u64, u64)> {
        use std::sync::atomic::Ordering;
        self.http.as_ref().map(|http| {
            (
                http.requests.load(Ordering::Relaxed),
                http.bytes_read.load(Ordering::Relaxed),
            )
        })
    }

    /// Pixels `col..col + cols` × `row..row + rows` of a level, row by row,
    /// as `f32` with nodata (and NaN) as NaN.
    pub fn read_window(
        &self,
        level: usize,
        col: u32,
        row: u32,
        cols: u32,
        rows: u32,
    ) -> Result<Vec<f32>> {
        let ifd = self.tiff.ifd(self.levels[level].ifd).map_err(tiff_error)?;
        let bytes = if self.bands == 1 {
            self.tiff.read_window_bytes_from_ifd(
                ifd,
                row as usize,
                col as usize,
                rows as usize,
                cols as usize,
            )
        } else {
            self.tiff.read_band_window_bytes_from_ifd(
                ifd,
                self.band,
                row as usize,
                col as usize,
                rows as usize,
                cols as usize,
            )
        }
        .map_err(|e| RasterError(format!("{}: {e}", self.location)))?;
        let width = self.sample.bytes();
        let expected = cols as usize * rows as usize;
        if bytes.len() < expected * width {
            return Err(RasterError(format!(
                "{}: a window read returned {} bytes for {expected} pixels",
                self.location,
                bytes.len()
            )));
        }
        let nodata = self.nodata;
        let convert = |value: f64| -> f32 {
            match nodata {
                Some(n) if value == n || (n.is_nan() && value.is_nan()) => f32::NAN,
                _ => value as f32,
            }
        };
        let chunks = bytes.chunks_exact(width).take(expected);
        let values = match self.sample {
            Sample::U8 => chunks.map(|b| convert(f64::from(b[0]))).collect(),
            Sample::I8 => chunks.map(|b| convert(f64::from(b[0] as i8))).collect(),
            Sample::U16 => chunks
                .map(|b| convert(f64::from(u16::from_ne_bytes([b[0], b[1]]))))
                .collect(),
            Sample::I16 => chunks
                .map(|b| convert(f64::from(i16::from_ne_bytes([b[0], b[1]]))))
                .collect(),
            Sample::U32 => chunks
                .map(|b| convert(f64::from(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))))
                .collect(),
            Sample::I32 => chunks
                .map(|b| convert(f64::from(i32::from_ne_bytes([b[0], b[1], b[2], b[3]]))))
                .collect(),
            Sample::F32 => chunks
                .map(|b| {
                    let v = f32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
                    // Compared as f64 so that a nodata of -3.4e38 still matches.
                    convert(f64::from(v))
                })
                .collect(),
            Sample::F64 => chunks
                .map(|b| convert(f64::from_ne_bytes(b.try_into().unwrap())))
                .collect(),
        };
        Ok(values)
    }
}

fn has_model_georeferencing(ifd: &Ifd) -> bool {
    ifd.tag(TAG_MODEL_TRANSFORMATION).is_some()
        || (ifd.tag(TAG_MODEL_TIEPOINT).is_some() && ifd.tag(TAG_MODEL_PIXEL_SCALE).is_some())
}

fn reduced_resolution(ifd: &Ifd) -> bool {
    ifd.tag(TAG_NEW_SUBFILE_TYPE)
        .and_then(|tag| tag.value.as_u64())
        .map(|flags| flags & 1 != 0)
        .or_else(|| {
            ifd.tag(TAG_SUBFILE_TYPE)
                .and_then(|tag| tag.value.as_u16())
                .map(|value| value == 2)
        })
        .unwrap_or(false)
}

fn is_overview(base: &Ifd, candidate: &Ifd) -> bool {
    let smaller = candidate.width() <= base.width()
        && candidate.height() <= base.height()
        && (candidate.width() < base.width() || candidate.height() < base.height());
    smaller
        && candidate.width() > 0
        && candidate.height() > 0
        && candidate.samples_per_pixel() == base.samples_per_pixel()
        && candidate.bits_per_sample().ok() == base.bits_per_sample().ok()
        && candidate.sample_format().ok() == base.sample_format().ok()
        && (reduced_resolution(candidate)
            || (candidate.tag(TAG_NEW_SUBFILE_TYPE).is_none()
                && candidate.tag(TAG_SUBFILE_TYPE).is_none()))
}

fn geokey_directory(ifd: &Ifd) -> Result<GeoKeyDirectory> {
    let Some(tag) = ifd.tag(TAG_GEO_KEY_DIRECTORY) else {
        return Ok(GeoKeyDirectory::new());
    };
    let TagValue::Short(directory) = &tag.value else {
        return Err("the GeoKey directory is not made of SHORT values".into());
    };
    let doubles = match ifd.tag(TAG_GEO_DOUBLE_PARAMS).map(|t| &t.value) {
        Some(TagValue::Double(values)) => values.as_slice(),
        _ => &[],
    };
    let ascii = match ifd.tag(TAG_GEO_ASCII_PARAMS).map(|t| &t.value) {
        Some(TagValue::Ascii(text)) => text.as_str(),
        _ => "",
    };
    GeoKeyDirectory::parse(directory, doubles, ascii)
        .ok_or("the GeoKey directory is invalid".into())
}

fn doubles(ifd: &Ifd, code: u16) -> Option<Vec<f64>> {
    match &ifd.tag(code)?.value {
        TagValue::Double(values) => Some(values.clone()),
        _ => None,
    }
}

/// The geotransform, with GDAL's precedence: a usable pixel scale and
/// tiepoint before a transformation matrix.
fn model_transform(ifd: &Ifd, raster_type: RasterType) -> Result<Option<GeoTransform>> {
    let tiepoints = doubles(ifd, TAG_MODEL_TIEPOINT).unwrap_or_default();
    let scale = doubles(ifd, TAG_MODEL_PIXEL_SCALE).and_then(|values| match values.as_slice() {
        [x, y] => Some([*x, *y, 0.0]),
        [x, y, z, ..] => Some([*x, *y, *z]),
        _ => None,
    });
    let finite = |values: &[f64]| values.iter().all(|v| v.is_finite());
    if !finite(&tiepoints) || scale.as_ref().is_some_and(|s| !finite(s)) {
        return Err("the georeferencing tags hold values that are not finite".into());
    }
    if let (Some(scale), true) = (scale, tiepoints.len() >= 6)
        && scale[0] != 0.0
        && scale[1] != 0.0
    {
        let tiepoint: [f64; 6] = tiepoints[..6].try_into().unwrap();
        return Ok(Some(
            GeoTransform::from_tiepoint_and_scale_with_raster_type(&tiepoint, &scale, raster_type),
        ));
    }
    if let Some(matrix) = doubles(ifd, TAG_MODEL_TRANSFORMATION)
        && matrix.len() == 16
        && finite(&matrix)
    {
        let matrix: [f64; 16] = matrix.try_into().unwrap();
        let transform =
            GeoTransform::from_transformation_matrix_with_raster_type(&matrix, raster_type);
        if transform
            .geo_to_pixel(transform.origin_x, transform.origin_y)
            .is_some()
        {
            return Ok(Some(transform));
        }
    }
    Ok(None)
}

/// The coordinate system the GeoKeys declare.
fn crs_of(info: &CrsInfo, geokeys: &GeoKeyDirectory) -> Result<Crs> {
    if let Some(code) = info.projected_epsg().filter(|c| !matches!(c, 0 | 32767)) {
        return Crs::from_epsg(u32::from(code)).map_err(RasterError);
    }
    if info.model_type_enum() == ModelType::Geographic {
        if let Some(code) = info
            .geodetic_epsg()
            .or(info.geographic_epsg())
            .filter(|c| !matches!(c, 0 | 32767))
        {
            return Crs::from_epsg(u32::from(code)).map_err(RasterError);
        }
        // A geographic system with no code is read as WGS84 when its datum
        // or citation says so.
        let citation = info
            .geodetic_citation()
            .unwrap_or_default()
            .to_ascii_uppercase()
            .replace([' ', '_'], "");
        if citation.is_empty() || citation.contains("WGS84") || citation.contains("WGS1984") {
            return Ok(Crs::Wgs84);
        }
    }
    let citation = info
        .projection_citation()
        .or_else(|| geokeys.get_ascii(1026))
        .unwrap_or("none");
    Err(RasterError(format!(
        "the file declares no EPSG code this build knows (citation: {}); give its coordinate \
         system as EPSG:<code>, a PROJ string or WKT",
        citation.trim_end_matches('|')
    )))
}

/// The Web Mercator box that covers a source extent, from points along its
/// edges, clamped to the tile grid.
fn mercator_footprint(crs: &Crs, bounds: [f64; 4]) -> Option<[f64; 4]> {
    if crs.is_web_mercator() {
        return Some([
            bounds[0].max(-EXTENT),
            bounds[1].max(-EXTENT),
            bounds[2].min(EXTENT),
            bounds[3].min(EXTENT),
        ]);
    }
    let [x0, y0, x1, y1] = bounds;
    let steps = 64;
    let mut lonlat = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut any = false;
    for i in 0..=steps {
        let t = f64::from(i) / f64::from(steps);
        for (x, y) in [
            (x0 + (x1 - x0) * t, y0),
            (x0 + (x1 - x0) * t, y1),
            (x0, y0 + (y1 - y0) * t),
            (x1, y0 + (y1 - y0) * t),
        ] {
            if let Some((lon, lat)) = crs.to_lonlat(x, y) {
                lonlat[0] = lonlat[0].min(lon);
                lonlat[1] = lonlat[1].min(lat);
                lonlat[2] = lonlat[2].max(lon);
                lonlat[3] = lonlat[3].max(lat);
                any = true;
            }
        }
    }
    if !any {
        return None;
    }
    let lonlat = [
        lonlat[0].max(-180.0),
        lonlat[1].max(-85.051_128_78),
        lonlat[2].min(180.0),
        lonlat[3].min(85.051_128_78),
    ];
    let mercator = bounds_from_lonlat(lonlat);
    (mercator[0] < mercator[2] && mercator[1] < mercator[3]).then_some(mercator)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_specs_parse_and_print() {
        let spec =
            SourceSpec::parse("drone.tif,vertical=ellipsoid,offset=-1.5,priority=2").unwrap();
        assert_eq!(spec.location, "drone.tif");
        assert_eq!(spec.vertical_datum, VerticalDatum::Ellipsoid);
        assert_eq!(spec.vertical_offset, -1.5);
        assert_eq!(spec.priority, 2);
        assert_eq!(
            spec.to_string(),
            "drone.tif,vertical=ellipsoid,offset=-1.5,priority=2"
        );
        assert_eq!(SourceSpec::parse(&spec.to_string()).unwrap(), spec);
        // A comma not followed by a key belongs to the location.
        let spec = SourceSpec::parse("a,b.tif,offset=2").unwrap();
        assert_eq!(
            (spec.location.as_str(), spec.vertical_offset),
            ("a,b.tif", 2.0)
        );
        let plain = SourceSpec::parse("https://example.org/dem.tif").unwrap();
        assert!(!plain.has_options());
        assert_eq!(plain.to_string(), "https://example.org/dem.tif");
        for bad in [
            "a.tif,vertical=sea",
            "a.tif,offset=x",
            "a.tif,priority=1.5",
            "a.tif,offset=1,b",
            ",offset=1",
        ] {
            assert!(SourceSpec::parse(bad).is_err(), "{bad}");
        }
    }
}
