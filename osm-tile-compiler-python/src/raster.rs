//! The raster functions: `dem`, `contours`, `warp_raster`, and the point transforms
//! behind `reproject_points` and `point_to_tile`.

use super::{Hooks, Progress, invalid, to_py_err, to_python};
use osm_raster::archive::ArchiveFormat;
use osm_raster::contour::{ContourOptions, Intervals};
use osm_raster::crs::Crs;
use osm_raster::dem::{DemOptions, DemProgress};
use osm_raster::encode::{DemEncoding, ImageFormat, Precision};
use osm_raster::reproject::{Align, ReprojectOptions, ReprojectProgress};
use osm_raster::warp::Resampling;
use osm_tile_compiler::CompileError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use std::path::PathBuf;

/// A raster error, or Cancelled when the hooks asked to stop.
fn raster_error(hooks: &Hooks, error: osm_raster::RasterError) -> CompileError {
    if hooks.cancel_requested() {
        CompileError::Cancelled
    } else {
        CompileError::Failed {
            stage: None,
            message: error.0,
        }
    }
}

fn report(stage: &str, message: String, fraction: Option<f64>) -> Progress {
    Progress {
        stage: stage.to_string(),
        message,
        fraction,
        overall: None,
    }
}

fn parse<T>(
    value: &str,
    what: &str,
    parse: impl Fn(&str) -> Option<T>,
    choices: &str,
) -> Result<T, CompileError> {
    parse(value).ok_or_else(|| invalid(format!("{what} takes {choices}, got '{value}'")))
}

/// `sources` as the library takes them: one path or URL, or several.
fn sources(sources: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    if let Ok(one) = sources.extract::<PathBuf>() {
        return Ok(vec![one.to_string_lossy().into_owned()]);
    }
    let many: Vec<PathBuf> = sources.extract()?;
    Ok(many
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect())
}

/// Makes raster-dem elevation tiles from GeoTIFF or COG rasters.
#[pyfunction]
#[pyo3(signature = (
    sources, output, *, encoding = "terrarium", format = "png", precision = None,
    archive = None, tile_size = 512, min_zoom = 0, max_zoom = None, bounds = None,
    resampling = "bilinear", nodata_height = 0.0, band = 1, source_crs = None,
    source_nodata = None, cache_mib = 1024, threads = None, name = None,
    description = None, attribution = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(super) fn dem(
    py: Python<'_>,
    sources: Bound<'_, PyAny>,
    output: PathBuf,
    encoding: &str,
    format: &str,
    precision: Option<Bound<'_, PyAny>>,
    archive: Option<&str>,
    tile_size: usize,
    min_zoom: u8,
    max_zoom: Option<u8>,
    bounds: Option<(f64, f64, f64, f64)>,
    resampling: &str,
    nodata_height: f32,
    band: usize,
    source_crs: Option<String>,
    source_nodata: Option<f64>,
    cache_mib: usize,
    threads: Option<usize>,
    name: Option<String>,
    description: Option<String>,
    attribution: Option<String>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let sources = self::sources(&sources)?;
    let options = (|| {
        let precision = match &precision {
            None => Precision::Auto,
            Some(value) => match value.extract::<f32>() {
                Ok(metres) if metres.is_finite() && metres > 0.0 => Precision::Metres(metres),
                Ok(_) => return Err(invalid("precision must be above 0")),
                Err(_) => {
                    let text: String = value.extract().map_err(|_| {
                        invalid("precision takes \"auto\", \"full\" or a step in metres")
                    })?;
                    parse(
                        &text,
                        "precision",
                        Precision::parse,
                        "\"auto\", \"full\" or metres",
                    )?
                }
            },
        };
        if band == 0 {
            return Err(invalid("band counts from 1"));
        }
        Ok(DemOptions {
            sources,
            output,
            archive: archive
                .map(|a| parse(a, "archive", ArchiveFormat::from_id, "pmtiles or mbtiles"))
                .transpose()?,
            encoding: parse(
                encoding,
                "encoding",
                DemEncoding::from_id,
                "terrarium or mapbox",
            )?,
            format: parse(format, "format", ImageFormat::from_id, "png or webp")?,
            precision,
            tile_size,
            min_zoom,
            max_zoom,
            bounds: bounds.map(|(w, s, e, n)| [w, s, e, n]),
            resampling: parse(
                resampling,
                "resampling",
                Resampling::from_id,
                "nearest, bilinear or cubic",
            )?,
            nodata_height,
            source: osm_raster::source::SourceOptions {
                band,
                crs: source_crs,
                nodata: source_nodata,
                ..Default::default()
            },
            cache_mib,
            threads,
            scratch: None,
            name,
            description,
            attribution,
        })
    })()
    .map_err(|error| to_py_err(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        osm_raster::dem::run(
            &options,
            &|event| {
                hooks.report(match event {
                    DemProgress::Opening { opened, total } => report(
                        "open",
                        format!("Opened {opened} of {total} sources"),
                        Some(opened as f64 / total.max(1) as f64),
                    ),
                    DemProgress::Tiles {
                        done,
                        estimated,
                        bytes,
                    } => report(
                        "tiles",
                        format!("{done} of about {estimated} tiles, {bytes} bytes"),
                        Some((done as f64 / estimated.max(1) as f64).min(1.0)),
                    ),
                    DemProgress::Writing { tiles } => {
                        report("write", format!("Writing {tiles} tiles"), None)
                    }
                })
            },
            &|| hooks.should_cancel(),
        )
        .map_err(|error| raster_error(&hooks, error))
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}

/// Makes contour lines as vector tiles (one MVT layer) from GeoTIFF or COG
/// rasters.
#[pyfunction]
#[pyo3(signature = (
    sources, output, *, interval = None, min_zoom = 9, max_zoom = 14,
    layer = "contour", simplify = 0.5, archive = None, bounds = None,
    resampling = "bilinear", band = 1, source_crs = None, source_nodata = None,
    cache_mib = 1024, threads = None, name = None, attribution = None,
    progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(super) fn contours(
    py: Python<'_>,
    sources: Bound<'_, PyAny>,
    output: PathBuf,
    interval: Option<Bound<'_, PyAny>>,
    min_zoom: u8,
    max_zoom: u8,
    layer: &str,
    simplify: f64,
    archive: Option<&str>,
    bounds: Option<(f64, f64, f64, f64)>,
    resampling: &str,
    band: usize,
    source_crs: Option<String>,
    source_nodata: Option<f64>,
    cache_mib: usize,
    threads: Option<usize>,
    name: Option<String>,
    attribution: Option<String>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let sources = self::sources(&sources)?;
    let options = (|| {
        let intervals = match &interval {
            None => Intervals::Auto,
            Some(value) => {
                let text = match value.extract::<f64>() {
                    Ok(metres) => metres.to_string(),
                    Err(_) => match value.extract::<(f64, f64)>() {
                        Ok((minor, major)) => format!("{minor}:{major}"),
                        Err(_) => value.extract::<String>().map_err(|_| {
                            invalid("interval takes \"auto\", metres or (minor, major)")
                        })?,
                    },
                };
                parse(
                    &text,
                    "interval",
                    Intervals::parse,
                    "\"auto\", metres or (minor, major) with major >= minor > 0",
                )?
            }
        };
        if band == 0 {
            return Err(invalid("band counts from 1"));
        }
        if simplify.is_nan() || simplify < 0.0 {
            return Err(invalid("simplify cannot be negative"));
        }
        if min_zoom > max_zoom || max_zoom > osm_raster::mercator::MAX_ZOOM {
            return Err(invalid("the zooms must satisfy min_zoom <= max_zoom <= 24"));
        }
        Ok(ContourOptions {
            sources,
            output,
            archive: archive
                .map(|a| parse(a, "archive", ArchiveFormat::from_id, "pmtiles or mbtiles"))
                .transpose()?,
            min_zoom,
            max_zoom,
            bounds: bounds.map(|(w, s, e, n)| [w, s, e, n]),
            intervals,
            simplify,
            layer: layer.to_string(),
            resampling: parse(
                resampling,
                "resampling",
                Resampling::from_id,
                "nearest, bilinear or cubic",
            )?,
            source: osm_raster::source::SourceOptions {
                band,
                crs: source_crs,
                nodata: source_nodata,
                ..Default::default()
            },
            cache_mib,
            threads,
            scratch: None,
            name,
            attribution,
        })
    })()
    .map_err(|error| to_py_err(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        osm_raster::contour::run(
            &options,
            &|event| {
                hooks.report(match event {
                    DemProgress::Opening { opened, total } => report(
                        "open",
                        format!("Opened {opened} of {total} sources"),
                        Some(opened as f64 / total.max(1) as f64),
                    ),
                    DemProgress::Tiles {
                        done,
                        estimated,
                        bytes,
                    } => report(
                        "tiles",
                        format!("{done} of {estimated} tiles, {bytes} bytes"),
                        Some((done as f64 / estimated.max(1) as f64).min(1.0)),
                    ),
                    DemProgress::Writing { tiles } => {
                        report("write", format!("Writing {tiles} tiles"), None)
                    }
                })
            },
            &|| hooks.should_cancel(),
        )
        .map_err(|error| raster_error(&hooks, error))
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}

/// Warps rasters to a float32 Cloud Optimized GeoTIFF in another system.
#[pyfunction]
#[pyo3(signature = (
    sources, output, *, to = "EPSG:3857", align = "pixels", zoom = None,
    resolution = None, bounds = None, resampling = "bilinear", block_size = 256,
    overviews = true, band = 1, source_crs = None, source_nodata = None,
    cache_mib = 1024, threads = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(super) fn warp_raster(
    py: Python<'_>,
    sources: Bound<'_, PyAny>,
    output: PathBuf,
    to: &str,
    align: &str,
    zoom: Option<u8>,
    resolution: Option<f64>,
    bounds: Option<(f64, f64, f64, f64)>,
    resampling: &str,
    block_size: usize,
    overviews: bool,
    band: usize,
    source_crs: Option<String>,
    source_nodata: Option<f64>,
    cache_mib: usize,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let sources = self::sources(&sources)?;
    let options = (|| {
        if band == 0 {
            return Err(invalid("band counts from 1"));
        }
        Ok(ReprojectOptions {
            sources,
            output,
            to: to.to_string(),
            align: match align {
                "pixels" => Align::Pixels,
                "web-mercator" | "web_mercator" => Align::WebMercator,
                other => {
                    return Err(invalid(format!(
                        "align takes \"pixels\" or \"web-mercator\", got '{other}'"
                    )));
                }
            },
            zoom,
            resolution,
            bounds: bounds.map(|(w, s, e, n)| [w, s, e, n]),
            resampling: parse(
                resampling,
                "resampling",
                Resampling::from_id,
                "nearest, bilinear or cubic",
            )?,
            block_size,
            overviews,
            source: osm_raster::source::SourceOptions {
                band,
                crs: source_crs,
                nodata: source_nodata,
                ..Default::default()
            },
            cache_mib,
            threads,
        })
    })()
    .map_err(|error| to_py_err(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        osm_raster::reproject::reproject_raster(
            &options,
            &|event| {
                hooks.report(match event {
                    ReprojectProgress::Opening { opened, total } => report(
                        "open",
                        format!("Opened {opened} of {total} sources"),
                        Some(opened as f64 / total.max(1) as f64),
                    ),
                    ReprojectProgress::Blocks { done, total } => report(
                        "blocks",
                        format!("{done} of {total} blocks"),
                        Some(done as f64 / total.max(1) as f64),
                    ),
                    ReprojectProgress::Overviews => {
                        report("write", "Writing overviews and the COG".into(), None)
                    }
                })
            },
            &|| hooks.should_cancel(),
        )
        .map_err(|error| raster_error(&hooks, error))
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}

/// Transforms interleaved little-endian float64 X, Y pairs from one system
/// to another; points that do not transform become NaN. The Python
/// `reproject_points` wraps it for numbers, lists and numpy arrays.
#[pyfunction]
pub(super) fn _reproject_xy<'py>(
    py: Python<'py>,
    xy: &[u8],
    from_crs: &str,
    to_crs: &str,
) -> PyResult<Bound<'py, PyBytes>> {
    let crs = |text: &str| Crs::parse(text).map_err(|e| to_py_err(py, &invalid(e)));
    let (from, to) = (crs(from_crs)?, crs(to_crs)?);
    if !xy.len().is_multiple_of(16) {
        return Err(to_py_err(
            py,
            &invalid("xy must hold whole pairs of float64"),
        ));
    }
    let mut points: Vec<(f64, f64)> = xy
        .as_chunks::<16>()
        .0
        .iter()
        .map(|c| {
            let (x, y) = c.split_at(8);
            (
                f64::from_le_bytes(x.try_into().expect("8 bytes")),
                f64::from_le_bytes(y.try_into().expect("8 bytes")),
            )
        })
        .collect();
    py.detach(|| osm_raster::reproject::reproject_points(&from, &to, &mut points));
    let bytes: Vec<u8> = points
        .iter()
        .flat_map(|(x, y)| x.to_le_bytes().into_iter().chain(y.to_le_bytes()))
        .collect();
    Ok(PyBytes::new(py, &bytes))
}

/// The `(z, x, y)` of the XYZ tile of `zoom` holding a point, or None
/// outside the Web Mercator square.
#[pyfunction]
#[pyo3(signature = (x, y, zoom, crs = "EPSG:4326"))]
pub(super) fn point_to_tile(
    py: Python<'_>,
    x: f64,
    y: f64,
    zoom: u8,
    crs: &str,
) -> PyResult<Option<(u8, u32, u32)>> {
    if zoom > osm_raster::mercator::MAX_ZOOM {
        return Err(to_py_err(py, &invalid("zoom must be at most 24")));
    }
    let crs = Crs::parse(crs).map_err(|e| to_py_err(py, &invalid(e)))?;
    Ok(crs
        .to_lonlat(x, y)
        .and_then(|(lon, lat)| osm_raster::reproject::lonlat_to_tile(lon, lat, zoom))
        .map(|tile| (tile.z, tile.x, tile.y)))
}
