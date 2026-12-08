//! `tile-sizes`: a GeoJSON grid of an archive's tiles and their sizes.
use super::Command;
use super::args::{number, option, print_json, value};
use super::status::Status;
use crate::interrupt;
use osm_tile_compiler::{TileSizeGridRequest, kib, run_tile_size_grid};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct TileSizesArgs {
    request: TileSizeGridRequest,
    json: bool,
}

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut archive = None;
    let mut output = None;
    let mut zooms = Vec::new();
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if archive.is_some() {
                return Err(format!(
                    "unexpected argument '{}': tile-sizes takes one archive",
                    arg.to_string_lossy()
                ));
            }
            archive = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--zoom" => {
                let zoom: u8 = number(value(&mut args, &flag)?, &flag)?;
                if zoom > 30 {
                    return Err(format!("--zoom must be 0 to 30, got {zoom}"));
                }
                zooms.push(zoom);
            }
            "--json" => json = true,
            _ => return Err(format!("unknown tile-sizes option '{flag}'")),
        }
    }
    let archive = archive.ok_or("tile-sizes needs an archive")?;
    let output = output.ok_or("tile-sizes needs --output grid.geojson")?;
    let mut request = TileSizeGridRequest::new(archive, output);
    request.zooms = zooms;
    Ok(Command::TileSizes(TileSizesArgs { request, json }))
}

pub(super) fn run(args: TileSizesArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    let report = run_tile_size_grid(
        &args.request,
        &mut |_, message, _| status.update(message),
        &interrupt::requested,
    )
    .map_err(|e| e.message().to_string())?;
    if args.json {
        return print_json(&report);
    }
    for zoom in &report.zooms {
        status.line(&format!(
            "zoom {:>2}: {:>8} tiles, {:>10}, largest {} ({})",
            zoom.zoom,
            zoom.tiles,
            kib(zoom.bytes),
            zoom.max_tile,
            kib(zoom.max_bytes)
        ));
    }
    println!(
        "Wrote {} tiles of {} to {}",
        report.tiles,
        report.archive.display(),
        report.output.display()
    );
    Ok(())
}
