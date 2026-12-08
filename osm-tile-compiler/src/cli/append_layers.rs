//! `append-layers`: data layers added to an archive already compiled.
use super::args::{number, option, print_json, value};
use super::status::{Status, megabytes};
use super::{Command, data_layers};
use crate::interrupt;
use osm_tile_compiler::{AppendDataLayer, AppendLayersRequest, run_append_layers};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct AppendLayersArgs {
    request: AppendLayersRequest,
    json: bool,
}

/// A `--data` value with an optional `merge` or `merge=true|false` among
/// its keys.
fn parse_data(spec: &str) -> Result<AppendDataLayer, String> {
    let mut merge = false;
    let mut kept = Vec::new();
    for (index, token) in spec.split(',').enumerate() {
        let flag = match token {
            "merge" | "merge=true" | "merge=yes" => Some(true),
            "merge=false" | "merge=no" => Some(false),
            _ => None,
        };
        match flag {
            Some(flag) if index > 0 => merge = flag,
            _ => kept.push(token),
        }
    }
    let layer = data_layers::parse(&kept.join(","))?;
    Ok(if merge {
        AppendDataLayer::merging(layer)
    } else {
        AppendDataLayer::new(layer)
    })
}

/// A `--data-layers` file for append-layers: entries may say `"merge": true`.
fn read_file(path: &Path) -> Result<Vec<AppendDataLayer>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let list = match value {
        serde_json::Value::Object(mut object) => object
            .remove("data")
            .or_else(|| object.remove("data_layers"))
            .or_else(|| object.remove("dataLayers"))
            .ok_or_else(|| {
                format!(
                    "--data-layers {}: expected an array, or an object with data",
                    path.display()
                )
            })?,
        array => array,
    };
    let mut layers: Vec<AppendDataLayer> = serde_json::from_value(list)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new(""));
    for entry in &mut layers {
        if entry.layer.source.path.is_relative() {
            entry.layer.source.path = base.join(&entry.layer.source.path);
        }
    }
    Ok(layers)
}

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut archive: Option<PathBuf> = None;
    let mut layers = Vec::new();
    let mut output: Option<PathBuf> = None;
    let (mut min_zoom, mut max_zoom) = (None, None);
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if archive.is_some() {
                return Err(format!(
                    "unexpected argument '{}': append-layers takes one archive",
                    arg.to_string_lossy()
                ));
            }
            archive = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--data" => layers.push(parse_data(&value(&mut args, &flag)?.to_string_lossy())?),
            "--data-layers" => layers.extend(read_file(Path::new(value(&mut args, &flag)?))?),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--min-zoom" => min_zoom = Some(number::<u8>(value(&mut args, &flag)?, &flag)?),
            "--max-zoom" => max_zoom = Some(number::<u8>(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown append-layers option '{flag}'")),
        }
    }
    let archive = archive.ok_or("append-layers needs the archive to add to")?;
    if layers.is_empty() {
        return Err("append-layers needs at least one --data LAYER=FILE".into());
    }
    let output = output.ok_or("append-layers needs --output out.pmtiles or out.mbtiles")?;
    if let (Some(min), Some(max)) = (min_zoom, max_zoom)
        && min > max
    {
        return Err(format!("--min-zoom {min} is above --max-zoom {max}"));
    }
    let mut request = AppendLayersRequest::new(archive, layers, output);
    request.min_zoom = min_zoom;
    request.max_zoom = max_zoom;
    Ok(Command::AppendLayers(Box::new(AppendLayersArgs {
        request,
        json,
    })))
}

pub(super) fn run(args: AppendLayersArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    let report = run_append_layers(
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
    if !report.merged_layers.is_empty() {
        status.line(&format!(
            "Merged into the archive's {}",
            report.merged_layers.join(", ")
        ));
    }
    println!(
        "Wrote {} ({}, {} tiles: {} changed, {} created, {} copied; zooms {}-{}, {}) in {:.1} s",
        report.output.display(),
        report.tile_format.name(),
        report.tiles,
        report.tiles_changed,
        report.tiles_created,
        report.tiles_copied,
        report.min_zoom,
        report.max_zoom,
        megabytes(report.bytes),
        report.seconds
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_is_a_key_of_data_values() {
        let entry = parse_data("field=a.geojson,merge,min-zoom=12").unwrap();
        assert!(entry.merge);
        assert_eq!(entry.layer.min_zoom, Some(12));
        assert_eq!(entry.layer.source.path, PathBuf::from("a.geojson"));
        let entry = parse_data("field=a.geojson,merge=false").unwrap();
        assert!(!entry.merge);
        let entry = parse_data("merge=merge.geojson").unwrap();
        assert!(!entry.merge);
        assert_eq!(entry.layer.layer.as_str(), "merge");
    }
}
