//! `data-tiles`: vector tiles from data layers alone.
use super::args::{number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use super::{Command, data_layers};
use crate::interrupt;
use osm_tile_compiler::{CompileDataLayersRequest, TileFormat, kib, run_compile_data_layers};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct DataTilesArgs {
    request: CompileDataLayersRequest,
    json: bool,
}

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut layers = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut tile_format = TileFormat::Mvt;
    let (mut min_zoom, mut max_zoom) = (None, None);
    let mut bounds = None;
    let (mut name, mut description, mut attribution) = (None, None, None);
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            return Err(format!(
                "unexpected argument '{}': data-tiles takes its layers with --data",
                arg.to_string_lossy()
            ));
        };
        let text = |args: &mut std::slice::Iter<'_, OsString>| -> Result<String, String> {
            Ok(value(args, &flag)?.to_string_lossy().into_owned())
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--data" => layers.push(data_layers::parse(&text(&mut args)?)?),
            "--data-layers" => {
                layers.extend(data_layers::read_file(Path::new(value(&mut args, &flag)?))?)
            }
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--tile-format" => {
                let id = text(&mut args)?;
                tile_format = TileFormat::from_id(&id)
                    .ok_or_else(|| format!("--tile-format must be mvt or mlt, got '{id}'"))?;
            }
            "--min-zoom" => min_zoom = Some(number::<u8>(value(&mut args, &flag)?, &flag)?),
            "--max-zoom" => max_zoom = Some(number::<u8>(value(&mut args, &flag)?, &flag)?),
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--name" => name = Some(text(&mut args)?),
            "--description" => description = Some(text(&mut args)?),
            "--attribution" => attribution = Some(text(&mut args)?),
            "--json" => json = true,
            _ => return Err(format!("unknown data-tiles option '{flag}'")),
        }
    }
    if layers.is_empty() {
        return Err("data-tiles needs at least one --data LAYER=FILE".into());
    }
    let output = output.ok_or("data-tiles needs --output out.pmtiles or out.mbtiles")?;
    let mut request = CompileDataLayersRequest::new(layers, output);
    request.tile_format = tile_format;
    request.min_zoom = min_zoom;
    request.max_zoom = max_zoom;
    request.bounds = bounds;
    request.name = name;
    request.description = description;
    request.attribution = attribution;
    request.zoom().map_err(|e| {
        e.message()
            .replace("min zoom", "--min-zoom")
            .replace("max zoom", "--max-zoom")
    })?;
    Ok(Command::DataTiles(Box::new(DataTilesArgs {
        request,
        json,
    })))
}

pub(super) fn run(args: DataTilesArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    let report = run_compile_data_layers(
        &args.request,
        &mut |stage, message, _| match stage {
            "write_tiles" => status.update(message),
            _ => status.line(message),
        },
        &interrupt::requested,
    )
    .map_err(|e| e.message().to_string())?;
    for warning in &report.warnings {
        status.line(&format!("warning: {warning}"));
    }
    if args.json {
        return print_json(&report);
    }
    for layer in &report.data_layers {
        status.line(&format!(
            "{}: {} features from {} ({})",
            layer.layer, layer.read.features, layer.file, layer.format
        ));
    }
    let largest = report
        .tile_stats
        .largest
        .first()
        .map(|tile| format!(", largest tile {} ({})", tile.tile, kib(tile.bytes)))
        .unwrap_or_default();
    println!(
        "Wrote {} ({}, {} tiles, zooms {}-{}, {}{largest}) in {:.1} s",
        report.output.display(),
        report.tile_format.name(),
        report.tiles,
        report.min_zoom,
        report.max_zoom,
        megabytes(report.bytes),
        report.seconds
    );
    Ok(())
}
