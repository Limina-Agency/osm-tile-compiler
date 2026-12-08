//! `dem` and `contours`: DEM rasters (GeoTIFF or COG, local or over HTTP)
//! to raster-dem tiles, or to contour lines as vector tiles, in one archive.
use super::Command;
use super::args::{number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_raster::archive::ArchiveFormat;
use osm_raster::contour::{self, ContourOptions, Intervals};
use osm_raster::dem::{DemOptions, DemProgress, run};
use osm_raster::encode::{DemEncoding, ImageFormat, Precision};
use osm_raster::source::SourceSpec;
use osm_raster::warp::Resampling;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug)]
pub(super) struct DemArgs {
    options: DemOptions,
    json: bool,
}

fn choice<T>(
    arg: &OsString,
    flag: &str,
    parse: impl Fn(&str) -> Option<T>,
    choices: &str,
) -> Result<T, String> {
    let text = arg.to_string_lossy();
    parse(&text).ok_or_else(|| format!("{flag} takes {choices}, got '{text}'"))
}

pub(super) fn parse_dem(args: &[OsString]) -> Result<Command, String> {
    let mut options = DemOptions::default();
    let mut output = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            options.sources.push(source_arg(arg)?);
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "-o" | "--output" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--encoding" => {
                options.encoding = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    DemEncoding::from_id,
                    "terrarium or mapbox",
                )?;
            }
            "--format" => {
                options.format = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    ImageFormat::from_id,
                    "webp or png",
                )?;
            }
            "--precision" => {
                options.precision = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    Precision::parse,
                    "auto, full or a step in metres",
                )?;
            }
            "--archive" => {
                options.archive = Some(choice(
                    value(&mut args, &flag)?,
                    &flag,
                    ArchiveFormat::from_id,
                    "pmtiles or mbtiles",
                )?);
            }
            "--tile-size" => {
                let size: usize = number(value(&mut args, &flag)?, &flag)?;
                if !matches!(size, 256 | 512) {
                    return Err("--tile-size must be 256 or 512".into());
                }
                options.tile_size = size;
            }
            "--min-zoom" => options.min_zoom = zoom(value(&mut args, &flag)?, &flag)?,
            "--max-zoom" => {
                let text = value(&mut args, &flag)?;
                options.max_zoom = if text == "auto" {
                    None
                } else {
                    Some(zoom(text, &flag)?)
                };
            }
            "--bounds" => {
                let bounds = parse_bounds(&mut args, &flag)?;
                if bounds.west > bounds.east {
                    return Err("dem --bounds cannot cross the antimeridian".into());
                }
                options.bounds = Some([bounds.west, bounds.south, bounds.east, bounds.north]);
            }
            "--resampling" => {
                options.resampling = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    Resampling::from_id,
                    "nearest, bilinear or cubic",
                )?;
            }
            "--nodata-height" => options.nodata_height = number(value(&mut args, &flag)?, &flag)?,
            "--band" => {
                let band: usize = number(value(&mut args, &flag)?, &flag)?;
                if band == 0 {
                    return Err("--band counts from 1".into());
                }
                options.source.band = band;
            }
            "--source-crs" => {
                options.source.crs = Some(value(&mut args, &flag)?.to_string_lossy().into_owned())
            }
            "--source-nodata" => {
                options.source.nodata = Some(number(value(&mut args, &flag)?, &flag)?)
            }
            "--blend" => options.source.blend = blend(value(&mut args, &flag)?, &flag)?,
            "--geoid" => {
                options.source.geoid = Some(value(&mut args, &flag)?.to_string_lossy().into_owned())
            }
            "--cache" => {
                let text = value(&mut args, &flag)?.to_string_lossy().into_owned();
                let bytes = super::args::parse_memory(&text).ok_or_else(|| {
                    format!("--cache takes a size such as 2G or 512M, got '{text}'")
                })?;
                options.cache_mib = (bytes >> 20).max(16) as usize;
            }
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                options.threads = Some(count);
            }
            "--scratch" => options.scratch = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--name" => {
                options.name = Some(value(&mut args, &flag)?.to_string_lossy().into_owned())
            }
            "--description" => {
                options.description = Some(value(&mut args, &flag)?.to_string_lossy().into_owned())
            }
            "--attribution" => {
                options.attribution = Some(value(&mut args, &flag)?.to_string_lossy().into_owned())
            }
            "--json" => json = true,
            _ => return Err(format!("unknown dem option '{flag}'")),
        }
    }
    if options.sources.is_empty() {
        return Err(
            "dem needs at least one source: a GeoTIFF, a directory, a URL or a .txt list".into(),
        );
    }
    options.output = output.ok_or("dem needs an output archive: -o terrain.pmtiles")?;
    if let Some(max) = options.max_zoom
        && options.min_zoom > max
    {
        return Err(format!(
            "--min-zoom {} is above --max-zoom {max}",
            options.min_zoom
        ));
    }
    Ok(Command::Dem(Box::new(DemArgs { options, json })))
}

/// A source argument: a path, directory, URL or list, optionally followed
/// by `,vertical=geoid|ellipsoid`, `,offset=<metres>` and
/// `,priority=<integer>`.
pub(super) fn source_arg(arg: &OsString) -> Result<String, String> {
    let text = arg.to_string_lossy().into_owned();
    SourceSpec::parse(&text).map_err(|e| e.to_string())?;
    Ok(text)
}

/// `--blend <METRES>`: 0 or more.
pub(super) fn blend(arg: &OsString, flag: &str) -> Result<f64, String> {
    let metres: f64 = number(arg, flag)?;
    if !(metres.is_finite() && metres >= 0.0) {
        return Err(format!("{flag} takes 0 or more metres"));
    }
    Ok(metres)
}

fn zoom(arg: &OsString, flag: &str) -> Result<u8, String> {
    let zoom: u8 = number(arg, flag)?;
    if zoom > osm_raster::mercator::MAX_ZOOM {
        return Err(format!(
            "{flag} must be at most {}",
            osm_raster::mercator::MAX_ZOOM
        ));
    }
    Ok(zoom)
}

pub(super) fn dem(args: DemArgs) -> Result<(), String> {
    let DemArgs { options, json } = args;
    let status = Mutex::new(Status::new());
    status.lock().unwrap().line(&format!(
        "Making {} raster-dem tiles ({}, {}) from {} source argument(s) into {}",
        options.encoding.id(),
        options.format.id(),
        options.tile_size,
        options.sources.len(),
        options.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    let progress = |event: DemProgress| {
        let mut status = status.lock().unwrap();
        match event {
            DemProgress::Opening { opened, total } => {
                status.update(&format!("Opened {opened} of {total} sources"));
            }
            DemProgress::Tiles {
                done,
                estimated,
                bytes,
            } => status.update(&format!(
                "{done} of about {estimated} tiles, {}",
                megabytes(bytes)
            )),
            DemProgress::Writing { tiles } => {
                status.line(&format!("Writing {tiles} tiles to the archive"));
            }
        }
    };
    let report = run(&options, &progress, &interrupt::requested).map_err(|error| {
        if interrupt::requested() {
            format!("cancelled; {} was not written", options.output.display())
        } else {
            error.to_string()
        }
    })?;
    let mut status = status.into_inner().unwrap();
    if json {
        return print_json(&report);
    }
    status.line(&format!(
        "Wrote {}: {} tiles, z{}–z{}, {} in {:.1} s ({} tiles warped from {} source(s))",
        report.output.display(),
        report.tiles,
        report.min_zoom,
        report.max_zoom,
        megabytes(report.bytes),
        report.seconds,
        report.warped_tiles,
        report.sources
    ));
    if report.http_requests > 0 {
        status.line(&format!(
            "  {} HTTP range requests, {} read",
            report.http_requests,
            megabytes(report.http_bytes)
        ));
    }
    source_lines(&mut status, &report.source_info, report.blend);
    Ok(())
}

#[derive(Debug)]
pub(super) struct ContourArgs {
    options: ContourOptions,
    json: bool,
}

/// `contours`: contour lines from DEM rasters as an MVT layer.
pub(super) fn parse_contours(args: &[OsString]) -> Result<Command, String> {
    let mut options = ContourOptions::default();
    let mut output = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            options.sources.push(source_arg(arg)?);
            continue;
        };
        let text = |args: &mut std::slice::Iter<'_, OsString>| {
            value(args, &flag).map(|v| v.to_string_lossy().into_owned())
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "-o" | "--output" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--interval" => {
                options.intervals = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    Intervals::parse,
                    "auto, a minor interval in metres or MINOR:MAJOR",
                )?;
            }
            "--simplify" => {
                let pixels: f64 = number(value(&mut args, &flag)?, &flag)?;
                if pixels.is_nan() || pixels < 0.0 {
                    return Err("--simplify cannot be negative".into());
                }
                options.simplify = pixels;
            }
            "--layer" => options.layer = text(&mut args)?,
            "--archive" => {
                options.archive = Some(choice(
                    value(&mut args, &flag)?,
                    &flag,
                    ArchiveFormat::from_id,
                    "pmtiles or mbtiles",
                )?);
            }
            "--min-zoom" => options.min_zoom = zoom(value(&mut args, &flag)?, &flag)?,
            "--max-zoom" => options.max_zoom = zoom(value(&mut args, &flag)?, &flag)?,
            "--bounds" => {
                let bounds = parse_bounds(&mut args, &flag)?;
                if bounds.west > bounds.east {
                    return Err("contours --bounds cannot cross the antimeridian".into());
                }
                options.bounds = Some([bounds.west, bounds.south, bounds.east, bounds.north]);
            }
            "--resampling" => {
                options.resampling = choice(
                    value(&mut args, &flag)?,
                    &flag,
                    Resampling::from_id,
                    "nearest, bilinear or cubic",
                )?;
            }
            "--band" => {
                let band: usize = number(value(&mut args, &flag)?, &flag)?;
                if band == 0 {
                    return Err("--band counts from 1".into());
                }
                options.source.band = band;
            }
            "--source-crs" => options.source.crs = Some(text(&mut args)?),
            "--source-nodata" => {
                options.source.nodata = Some(number(value(&mut args, &flag)?, &flag)?)
            }
            "--blend" => options.source.blend = blend(value(&mut args, &flag)?, &flag)?,
            "--geoid" => options.source.geoid = Some(text(&mut args)?),
            "--cache" => {
                let text = text(&mut args)?;
                let bytes = super::args::parse_memory(&text).ok_or_else(|| {
                    format!("--cache takes a size such as 2G or 512M, got '{text}'")
                })?;
                options.cache_mib = (bytes >> 20).max(16) as usize;
            }
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                options.threads = Some(count);
            }
            "--scratch" => options.scratch = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--name" => options.name = Some(text(&mut args)?),
            "--attribution" => options.attribution = Some(text(&mut args)?),
            "--json" => json = true,
            _ => return Err(format!("unknown contours option '{flag}'")),
        }
    }
    if options.sources.is_empty() {
        return Err(
            "contours needs at least one source: a GeoTIFF, a directory, a URL or a .txt list"
                .into(),
        );
    }
    options.output = output.ok_or("contours needs an output archive: -o contours.pmtiles")?;
    if options.min_zoom > options.max_zoom {
        return Err(format!(
            "--min-zoom {} is above --max-zoom {}",
            options.min_zoom, options.max_zoom
        ));
    }
    Ok(Command::Contours(Box::new(ContourArgs { options, json })))
}

pub(super) fn contours(args: ContourArgs) -> Result<(), String> {
    let ContourArgs { options, json } = args;
    let status = Mutex::new(Status::new());
    status.lock().unwrap().line(&format!(
        "Making contour lines (layer '{}', z{}–z{}) from {} source argument(s) into {}",
        options.layer,
        options.min_zoom,
        options.max_zoom,
        options.sources.len(),
        options.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    let progress = |event: DemProgress| {
        let mut status = status.lock().unwrap();
        match event {
            DemProgress::Opening { opened, total } => {
                status.update(&format!("Opened {opened} of {total} sources"));
            }
            DemProgress::Tiles {
                done,
                estimated,
                bytes,
            } => status.update(&format!(
                "{done} of {estimated} tiles, {}",
                megabytes(bytes)
            )),
            DemProgress::Writing { tiles } => {
                status.line(&format!("Writing {tiles} tiles to the archive"));
            }
        }
    };
    let report = contour::run(&options, &progress, &interrupt::requested).map_err(|error| {
        if interrupt::requested() {
            format!("cancelled; {} was not written", options.output.display())
        } else {
            error.to_string()
        }
    })?;
    let mut status = status.into_inner().unwrap();
    if json {
        return print_json(&report);
    }
    status.line(&format!(
        "Wrote {}: {} tiles with {} lines, z{}–z{}, {} in {:.1} s ({} tiles checked)",
        report.output.display(),
        report.tiles,
        report.lines,
        report.min_zoom,
        report.max_zoom,
        megabytes(report.bytes),
        report.seconds,
        report.tiles_checked
    ));
    if report.http_requests > 0 {
        status.line(&format!(
            "  {} HTTP range requests, {} read",
            report.http_requests,
            megabytes(report.http_bytes)
        ));
    }
    source_lines(&mut status, &report.source_info, report.blend);
    Ok(())
}

/// One line per source that changes heights, and the blend width.
pub(super) fn source_lines(
    status: &mut Status,
    sources: &[osm_raster::source::SourceInfo],
    blend: f64,
) {
    for source in sources {
        let mut changes = Vec::new();
        if let Some(geoid) = &source.geoid {
            changes.push(format!(
                "ellipsoidal heights moved onto the geoid with {geoid}"
            ));
        }
        if source.vertical_offset != 0.0 {
            changes.push(format!("{:+} m", source.vertical_offset));
        }
        if source.priority != 0 {
            changes.push(format!("priority {}", source.priority));
        }
        if !changes.is_empty() {
            status.line(&format!("  {}: {}", source.location, changes.join(", ")));
        }
    }
    if blend > 0.0 {
        status.line(&format!("  Seams blended over {blend} m"));
    }
}
