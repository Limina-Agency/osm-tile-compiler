//! `dem`: DEM rasters (GeoTIFF or COG, local or over HTTP) to raster-dem
//! tiles in one archive.
use super::Command;
use super::args::{number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_raster::archive::ArchiveFormat;
use osm_raster::dem::{DemOptions, DemProgress, run};
use osm_raster::encode::{DemEncoding, ImageFormat, Precision};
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
            options.sources.push(arg.to_string_lossy().into_owned());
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
    Ok(())
}
