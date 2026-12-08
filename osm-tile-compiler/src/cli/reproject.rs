//! `reproject`: points, vector files and rasters from one coordinate
//! system to another.
//!
//! - Points: `X Y` pairs on the command line, or lines of a CSV, TSV or
//!   text file or of stdin whose first two fields are coordinates; written
//!   to stdout (or `--output`) with those two fields replaced. With
//!   `--to tile:Z` they become the `Z/X/Y` of the tile holding the point.
//! - Vector files (GeoJSON, Shapefile, GeoPackage, FlatGeobuf, GeoParquet):
//!   read as `compile --data` reads them and written as GeoJSON.
//! - Rasters (GeoTIFF, COG, directories, URLs): warped to a float32 Cloud
//!   Optimized GeoTIFF, optionally on the Web Mercator tile grid.
use super::Command;
use super::args::{number, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_raster::crs::Crs;
use osm_raster::reproject::{
    Align, ReprojectOptions, ReprojectProgress, lonlat_to_tile, reproject_raster,
};
use osm_raster::warp::Resampling;
use osm_tile_compiler::{DataFormat, DataInput, PropertyValue};
use std::ffi::OsString;
use std::io::{BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What the points become.
#[derive(Debug)]
enum Target {
    Crs(String),
    /// The tile of this zoom holding each point.
    Tile(u8),
}

#[derive(Debug)]
enum Input {
    /// Coordinates from the command line.
    Pairs(Vec<(f64, f64)>),
    /// Lines of a file, or of stdin for `None`.
    Lines(Option<PathBuf>),
    Vector(PathBuf),
    Raster(Vec<String>),
}

#[derive(Debug)]
pub(super) struct ReprojectArgs {
    input: Input,
    from: Option<String>,
    to: Option<Target>,
    output: Option<PathBuf>,
    raster: ReprojectOptions,
    json: bool,
}

/// Whether an argument names rasters: a GeoTIFF, a directory or a URL,
/// optionally followed by source keys (`,vertical=...` and so on).
fn is_raster(text: &str) -> bool {
    let text = osm_raster::source::SourceSpec::parse(text)
        .map(|spec| spec.location)
        .unwrap_or_else(|_| text.to_string());
    let text = text.as_str();
    let lower = text.to_ascii_lowercase();
    osm_raster::source::is_url(text)
        || lower.ends_with(".tif")
        || lower.ends_with(".tiff")
        || Path::new(text).is_dir()
}

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut from = None;
    let mut to = None;
    let mut output = None;
    let mut raster = ReprojectOptions::default();
    let mut json = false;
    let mut align = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        // Negative coordinates and `-` (stdin) are not options.
        if !text.starts_with('-') || text == "-" || text.parse::<f64>().is_ok() {
            positional.push(text.into_owned());
            continue;
        }
        let flag = text.into_owned();
        let text_value = |args: &mut std::slice::Iter<'_, OsString>| {
            value(args, &flag).map(|v| v.to_string_lossy().into_owned())
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--from" => from = Some(text_value(&mut args)?),
            "--to" => {
                let text = text_value(&mut args)?;
                to = Some(match text.strip_prefix("tile:") {
                    Some(zoom) => {
                        let zoom: u8 = zoom
                            .parse()
                            .ok()
                            .filter(|z| *z <= osm_raster::mercator::MAX_ZOOM)
                            .ok_or_else(|| {
                                format!("--to tile:Z takes a zoom from 0 to 24, got '{text}'")
                            })?;
                        Target::Tile(zoom)
                    }
                    None => Target::Crs(text),
                });
            }
            "-o" | "--output" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--align" => {
                align = Some(match text_value(&mut args)?.as_str() {
                    "pixels" => Align::Pixels,
                    "web-mercator" | "webmercator" | "tiles" => Align::WebMercator,
                    other => {
                        return Err(format!(
                            "--align takes pixels or web-mercator, got '{other}'"
                        ));
                    }
                });
            }
            "--zoom" => {
                let text = text_value(&mut args)?;
                if text != "auto" {
                    let zoom: u8 = number(&OsString::from(&text), &flag)?;
                    if zoom > osm_raster::mercator::MAX_ZOOM {
                        return Err("--zoom must be at most 24".into());
                    }
                    raster.zoom = Some(zoom);
                }
            }
            "--resolution" => {
                let resolution: f64 = number(value(&mut args, &flag)?, &flag)?;
                if !(resolution.is_finite() && resolution > 0.0) {
                    return Err("--resolution must be above 0".into());
                }
                raster.resolution = Some(resolution);
            }
            "--bounds" => {
                let bounds = parse_bounds(&mut args, &flag)?;
                if bounds.west > bounds.east {
                    return Err("reproject --bounds cannot cross the antimeridian".into());
                }
                raster.bounds = Some([bounds.west, bounds.south, bounds.east, bounds.north]);
            }
            "--resampling" => {
                let text = text_value(&mut args)?;
                raster.resampling = Resampling::from_id(&text).ok_or_else(|| {
                    format!("--resampling takes nearest, bilinear or cubic, got '{text}'")
                })?;
            }
            "--block-size" => {
                let size: usize = number(value(&mut args, &flag)?, &flag)?;
                if !matches!(size, 256 | 512) {
                    return Err("--block-size must be 256 or 512".into());
                }
                raster.block_size = size;
            }
            "--no-overviews" => raster.overviews = false,
            "--band" => {
                let band: usize = number(value(&mut args, &flag)?, &flag)?;
                if band == 0 {
                    return Err("--band counts from 1".into());
                }
                raster.source.band = band;
            }
            "--source-nodata" => {
                raster.source.nodata = Some(number(value(&mut args, &flag)?, &flag)?)
            }
            "--blend" => {
                raster.source.blend = super::raster::blend(value(&mut args, &flag)?, &flag)?
            }
            "--geoid" => raster.source.geoid = Some(text_value(&mut args)?),
            "--cache" => {
                let text = text_value(&mut args)?;
                let bytes = super::args::parse_memory(&text).ok_or_else(|| {
                    format!("--cache takes a size such as 2G or 512M, got '{text}'")
                })?;
                raster.cache_mib = (bytes >> 20).max(16) as usize;
            }
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                raster.threads = Some(count);
            }
            "--json" => json = true,
            _ => return Err(format!("unknown reproject option '{flag}'")),
        }
    }

    let input = if positional.iter().all(|p| p.parse::<f64>().is_ok()) && !positional.is_empty() {
        if !positional.len().is_multiple_of(2) {
            return Err("reproject takes coordinates in pairs: X Y [X Y ...]".into());
        }
        let numbers: Vec<f64> = positional.iter().map(|p| p.parse().unwrap()).collect();
        Input::Pairs(numbers.chunks(2).map(|pair| (pair[0], pair[1])).collect())
    } else if positional.is_empty() || positional == ["-"] {
        Input::Lines(None)
    } else if positional.iter().all(|p| is_raster(p) || is_raster_list(p)) {
        Input::Raster(positional)
    } else if let [path] = positional.as_slice() {
        let lower = path.to_ascii_lowercase();
        if [".csv", ".tsv", ".txt"].iter().any(|e| lower.ends_with(e)) {
            Input::Lines(Some(PathBuf::from(path)))
        } else if DataFormat::from_path(Path::new(path)).is_some() {
            Input::Vector(PathBuf::from(path))
        } else {
            return Err(format!(
                "reproject cannot tell what '{path}' holds: give a GeoTIFF (.tif), a vector \
                 file, a CSV of coordinates or X Y pairs"
            ));
        }
    } else {
        return Err("reproject takes one vector or CSV file, rasters, or X Y pairs".into());
    };

    match &input {
        Input::Raster(sources) => {
            for source in sources {
                super::raster::source_arg(&OsString::from(source))?;
            }
            raster.sources = sources.clone();
            raster.output = output
                .clone()
                .ok_or("reproject needs --output for a raster")?;
            raster.source.crs = from.clone();
            if let Some(align) = align {
                raster.align = align;
            }
            match &to {
                Some(Target::Crs(crs)) => raster.to = crs.clone(),
                Some(Target::Tile(_)) => {
                    return Err(
                        "--to tile:Z is for points; rasters take --align web-mercator".into(),
                    );
                }
                None => {}
            }
        }
        _ => {
            if to.is_none() {
                return Err(
                    "reproject needs --to: EPSG:<code>, a PROJ string, WKT or tile:Z".into(),
                );
            }
            if align.is_some() || raster.zoom.is_some() || raster.resolution.is_some() {
                return Err("--align, --zoom and --resolution are for rasters".into());
            }
        }
    }
    if matches!(input, Input::Vector(_)) {
        if output.is_none() {
            return Err(
                "reproject needs --output for a vector file: a .geojson or .geojsonl".into(),
            );
        }
        if matches!(to, Some(Target::Tile(_))) {
            return Err("--to tile:Z is for points".into());
        }
    }
    if matches!(input, Input::Pairs(_) | Input::Lines(_)) && from.is_none() {
        return Err("reproject needs --from for coordinates".into());
    }
    Ok(Command::Reproject(Box::new(ReprojectArgs {
        input,
        from,
        to,
        output,
        raster,
        json,
    })))
}

/// Whether a `.txt` file lists rasters (its first entry is one).
fn is_raster_list(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".txt")
        && std::fs::read_to_string(path).is_ok_and(|text| {
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .is_some_and(is_raster)
        })
}

pub(super) fn run(args: ReprojectArgs) -> Result<(), String> {
    match &args.input {
        Input::Raster(_) => raster(&args),
        Input::Vector(path) => vector(&args, path),
        Input::Pairs(pairs) => {
            let from = Crs::parse(args.from.as_deref().unwrap_or_default())?;
            let to = target(&args)?;
            let mut out = writer(args.output.as_deref())?;
            for &(x, y) in pairs {
                let line = convert(&from, &to, x, y)
                    .ok_or_else(|| format!("{x} {y} does not reproject"))?;
                writeln!(out, "{}", line.join(" ")).map_err(|e| e.to_string())?;
            }
            out.flush().map_err(|e| e.to_string())
        }
        Input::Lines(path) => {
            let from = Crs::parse(args.from.as_deref().unwrap_or_default())?;
            let to = target(&args)?;
            let reader: Box<dyn BufRead> = match path {
                Some(path) => Box::new(std::io::BufReader::new(
                    std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?,
                )),
                None => Box::new(std::io::stdin().lock()),
            };
            let mut out = writer(args.output.as_deref())?;
            let (mut converted, mut failed) = (0u64, 0u64);
            for line in reader.lines() {
                let line = line.map_err(|e| e.to_string())?;
                let (delimiter, fields): (&str, Vec<&str>) = if line.contains(',') {
                    (",", line.split(',').collect())
                } else if line.contains('\t') {
                    ("\t", line.split('\t').collect())
                } else {
                    (" ", line.split_whitespace().collect())
                };
                let coordinates = match fields.as_slice() {
                    [x, y, ..] => x
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .zip(y.trim().parse::<f64>().ok()),
                    _ => None,
                };
                // Headers, comments and blank lines pass through.
                let Some((x, y)) = coordinates else {
                    writeln!(out, "{line}").map_err(|e| e.to_string())?;
                    continue;
                };
                let mut parts = match convert(&from, &to, x, y) {
                    Some(parts) => {
                        converted += 1;
                        parts
                    }
                    None => {
                        failed += 1;
                        vec![String::new(); if matches!(to, Output::Tile(_)) { 1 } else { 2 }]
                    }
                };
                parts.extend(fields[2..].iter().map(|f| f.to_string()));
                writeln!(out, "{}", parts.join(delimiter)).map_err(|e| e.to_string())?;
            }
            out.flush().map_err(|e| e.to_string())?;
            if failed > 0 {
                eprintln!(
                    "{failed} of {} points did not reproject; their fields are empty",
                    converted + failed
                );
            }
            Ok(())
        }
    }
}

/// The parsed target of points and vectors.
enum Output {
    Crs(Crs),
    Tile(u8),
}

fn target(args: &ReprojectArgs) -> Result<Output, String> {
    Ok(match &args.to {
        Some(Target::Crs(text)) => Output::Crs(Crs::parse(text)?),
        Some(Target::Tile(zoom)) => Output::Tile(*zoom),
        None => return Err("reproject needs --to".into()),
    })
}

/// A point's new fields: X and Y, or the tile's Z/X/Y.
fn convert(from: &Crs, to: &Output, x: f64, y: f64) -> Option<Vec<String>> {
    match to {
        Output::Tile(zoom) => {
            let (lon, lat) = from.to_lonlat(x, y)?;
            let tile = lonlat_to_tile(lon, lat, *zoom)?;
            Some(vec![tile.to_string()])
        }
        Output::Crs(crs) => {
            let (tx, ty) = from.transform_to(crs, x, y)?;
            // About a centimetre either way.
            let decimals = if crs.is_geographic() { 8 } else { 3 };
            Some(vec![format!("{tx:.decimals$}"), format!("{ty:.decimals$}")])
        }
    }
}

fn writer(path: Option<&Path>) -> Result<Box<dyn Write>, String> {
    Ok(match path {
        Some(path) => Box::new(BufWriter::new(
            std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?,
        )),
        None => Box::new(BufWriter::new(std::io::stdout().lock())),
    })
}

/// A vector file as GeoJSON (a FeatureCollection, or one feature a line
/// for `.geojsonl` and `.ndjson`) in the target system.
fn vector(args: &ReprojectArgs, path: &Path) -> Result<(), String> {
    use geo::MapCoords;
    let Output::Crs(to) = target(args)? else {
        unreachable!("checked when parsed")
    };
    let output = args.output.as_deref().expect("checked when parsed");
    let mut input = DataInput::new(path);
    input.crs = args.from.clone();
    let lower = output.to_string_lossy().to_ascii_lowercase();
    let lines = lower.ends_with(".geojsonl") || lower.ends_with(".ndjson");
    let partial = output.with_extension("partial");
    let mut out = BufWriter::new(
        std::fs::File::create(&partial).map_err(|e| format!("{}: {e}", partial.display()))?,
    );
    let decimals = if to.is_geographic() { 8 } else { 3 };
    let scale = 10f64.powi(decimals);
    let mut first = true;
    let mut failed = 0u64;
    let write = |out: &mut BufWriter<std::fs::File>, text: &str| {
        out.write_all(text.as_bytes()).map_err(|e| e.to_string())
    };
    if !lines {
        let crs = match to.name().strip_prefix("EPSG:") {
            Some(code) if !to.is_wgs84() => format!(
                ",\"crs\":{{\"type\":\"name\",\"properties\":{{\"name\":\"urn:ogc:def:crs:EPSG::{code}\"}}}}"
            ),
            _ => String::new(),
        };
        write(
            &mut out,
            &format!("{{\"type\":\"FeatureCollection\"{crs},\"features\":[\n"),
        )?;
    }
    let report = input
        .read(None, |feature| {
            let reprojected = feature.geometry.try_map_coords(|c| {
                to.from_lonlat(c.x, c.y)
                    .map(|(x, y)| geo::Coord {
                        x: (x * scale).round() / scale,
                        y: (y * scale).round() / scale,
                    })
                    .ok_or(())
            });
            let Ok(geometry) = reprojected else {
                failed += 1;
                return Ok(());
            };
            let properties: serde_json::Map<String, serde_json::Value> = feature
                .properties
                .iter()
                .map(|(k, v)| {
                    let value = match v {
                        PropertyValue::Bool(b) => serde_json::Value::Bool(*b),
                        PropertyValue::Int(i) => serde_json::Value::from(*i),
                        PropertyValue::Float(f) => serde_json::Number::from_f64(*f)
                            .map_or(serde_json::Value::Null, serde_json::Value::Number),
                        PropertyValue::String(s) => serde_json::Value::String(s.clone()),
                    };
                    (k.clone(), value)
                })
                .collect();
            let geojson = geojson::Geometry::new(geojson::GeometryValue::from(&geometry));
            let feature = serde_json::json!({
                "type": "Feature",
                "id": feature.id,
                "properties": properties,
                "geometry": geojson,
            });
            let separator = if lines || first { "" } else { ",\n" };
            first = false;
            write(&mut out, &format!("{separator}{feature}"))?;
            if lines {
                write(&mut out, "\n")?;
            }
            Ok(())
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            e.to_string()
        })?;
    if !lines {
        write(&mut out, "\n]}\n")?;
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);
    std::fs::rename(&partial, output).map_err(|e| format!("{}: {e}", output.display()))?;
    let written = report.features - failed;
    if args.json {
        return print_json(&serde_json::json!({
            "output": output,
            "from": report.crs,
            "to": to.name(),
            "features": written,
            "not_reprojected": failed,
            "without_geometry": report.without_geometry,
        }));
    }
    eprintln!(
        "Wrote {}: {written} features from {} to {}{}",
        output.display(),
        report.crs,
        to.name(),
        if failed > 0 {
            format!("; {failed} did not reproject and were left out")
        } else {
            String::new()
        }
    );
    Ok(())
}

fn raster(args: &ReprojectArgs) -> Result<(), String> {
    let options = &args.raster;
    let status = Mutex::new(Status::new());
    status.lock().unwrap().line(&format!(
        "Reprojecting {} source argument(s) to {}{} into {}",
        options.sources.len(),
        options.to,
        if options.align == Align::WebMercator {
            " on the Web Mercator tile grid"
        } else {
            ""
        },
        options.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    let progress = |event: ReprojectProgress| {
        let mut status = status.lock().unwrap();
        match event {
            ReprojectProgress::Opening { opened, total } => {
                status.update(&format!("Opened {opened} of {total} sources"));
            }
            ReprojectProgress::Blocks { done, total } => {
                status.update(&format!("{done} of {total} blocks"));
            }
            ReprojectProgress::Overviews => status.line("Writing overviews and the COG"),
        }
    };
    let report = reproject_raster(options, &progress, &interrupt::requested).map_err(|error| {
        if interrupt::requested() {
            format!("cancelled; {} was not written", options.output.display())
        } else {
            error.to_string()
        }
    })?;
    let mut status = status.into_inner().unwrap();
    if args.json {
        return print_json(&report);
    }
    status.line(&format!(
        "Wrote {}: {} × {} pixels of {:.3} in {}{}, {} overviews, {} in {:.1} s",
        report.output.display(),
        report.width,
        report.height,
        report.resolution,
        report.crs,
        report
            .zoom
            .map(|z| format!(" (zoom {z}'s tile grid)"))
            .unwrap_or_default(),
        report.overviews.len(),
        megabytes(report.bytes),
        report.seconds
    ));
    super::raster::source_lines(&mut status, &report.source_info, report.blend);
    Ok(())
}
