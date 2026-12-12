//! `osm-layers` and `osm-tags`: tag-filtered GIS layers from a PBF, and a
//! census of its tags.
use super::Command;
use super::args::{list, number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_tile_compiler::{
    CompileBounds, CompileError, OsmGeometry, OsmLayersRequest, OsmTagCensusReport,
    OsmTagCensusRequest, run_osm_layers, run_osm_tag_census,
};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct OsmLayersArgs {
    request: Box<OsmLayersRequest>,
    json: bool,
}

#[derive(Debug)]
pub(super) struct OsmTagsArgs {
    request: OsmTagCensusRequest,
    json: bool,
}

/// `--bounds W S E N` or `--polygon FILE`, not both.
fn check_area(
    bounds: Option<CompileBounds>,
    polygon: Option<&PathBuf>,
    command: &str,
) -> Result<(), String> {
    if bounds.is_some() && polygon.is_some() {
        return Err(format!("{command} takes --bounds or --polygon, not both"));
    }
    Ok(())
}

pub(super) fn parse_osm_layers(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut output = None;
    let mut filters = Vec::new();
    let mut bounds = None;
    let mut polygon = None;
    let mut tags = Vec::new();
    let mut all_tags = None;
    let mut geometry = None;
    let mut routes = Vec::new();
    let mut threads = None;
    let mut temp_dir = None;
    let mut overwrite = false;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err(format!(
                    "unexpected argument '{}': osm-layers takes one PBF",
                    arg.to_string_lossy()
                ));
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, "--output")?)),
            "--filter" => {
                let filter = value(&mut args, &flag)?.to_string_lossy().into_owned();
                osm_tile_compiler::parse_tag_filter(&filter).map_err(|e| e.to_string())?;
                filters.push(filter);
            }
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--polygon" => polygon = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--tags" => tags.extend(list(value(&mut args, &flag)?)),
            "--all-tags" => all_tags = Some(true),
            "--geometry" => {
                let mut kinds = Vec::new();
                for word in list(value(&mut args, &flag)?) {
                    if word == "none" {
                        continue;
                    }
                    kinds.push(OsmGeometry::from_id(&word).ok_or_else(|| {
                        format!("--geometry takes point, line, polygon or none, got '{word}'")
                    })?);
                }
                geometry = Some(kinds);
            }
            "--routes" => routes.extend(list(value(&mut args, &flag)?)),
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--temp-dir" => temp_dir = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--overwrite" => overwrite = true,
            "--json" => json = true,
            _ => return Err(format!("unknown osm-layers option '{flag}'")),
        }
    }
    check_area(bounds, polygon.as_ref(), "osm-layers")?;
    let input = input.ok_or("osm-layers needs a PBF")?;
    let output = output.ok_or("osm-layers needs --output <FILE.gpkg|FILE.geojson>")?;
    if geometry.as_ref().is_some_and(Vec::is_empty) && routes.is_empty() {
        return Err("osm-layers has nothing to write: --geometry none without --routes".into());
    }
    let mut request = OsmLayersRequest::new(input, output);
    request.filters = filters;
    request.bounds = bounds;
    request.polygon = polygon;
    request.tags = tags;
    request.all_tags = all_tags;
    request.geometry = geometry;
    request.routes = routes;
    request.threads = threads;
    request.temp_dir = temp_dir;
    request.overwrite = overwrite;
    Ok(Command::OsmLayers(OsmLayersArgs {
        request: Box::new(request),
        json,
    }))
}

pub(super) fn parse_osm_tags(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut bounds = None;
    let mut polygon = None;
    let mut key = None;
    let mut top = None;
    let mut threads = None;
    let mut temp_dir = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err(format!(
                    "unexpected argument '{}': osm-tags takes one PBF",
                    arg.to_string_lossy()
                ));
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--polygon" => polygon = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--key" => key = Some(value(&mut args, &flag)?.to_string_lossy().into_owned()),
            "--top" => top = Some(number(value(&mut args, &flag)?, &flag)?),
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--temp-dir" => temp_dir = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--json" => json = true,
            _ => return Err(format!("unknown osm-tags option '{flag}'")),
        }
    }
    check_area(bounds, polygon.as_ref(), "osm-tags")?;
    let mut request = OsmTagCensusRequest::new(input.ok_or("osm-tags needs a PBF")?);
    request.bounds = bounds;
    request.polygon = polygon;
    request.key = key;
    request.top = top;
    request.threads = threads;
    request.temp_dir = temp_dir;
    Ok(Command::OsmTags(OsmTagsArgs { request, json }))
}

/// Progress lines: one per stage, transient updates within it.
pub(super) fn reporter(status: &mut Status) -> impl FnMut(&str, &str, Option<f64>) + '_ {
    let mut last_stage = String::new();
    move |stage: &str, message: &str, fraction: Option<f64>| {
        if stage != last_stage {
            last_stage = stage.to_string();
            status.line(message);
        } else if let Some(fraction) = fraction {
            status.update(&format!("{message}: {:.0}%", fraction * 100.0));
        }
    }
}

pub(super) fn cancelled_message(error: CompileError, what: &str) -> String {
    match error {
        CompileError::Cancelled => format!("cancelled; {what}"),
        error => error.to_string(),
    }
}

pub(super) fn osm_layers(args: OsmLayersArgs) -> Result<(), String> {
    let mut status = Status::new();
    let request = args.request;
    status.line(&format!(
        "Extracting layers from {} into {}",
        request.input.display(),
        request.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    let report = {
        let mut progress = reporter(&mut status);
        run_osm_layers(&request, &mut progress, &interrupt::requested).map_err(|error| {
            cancelled_message(
                error,
                &format!("{} was not written", request.output.display()),
            )
        })?
    };
    let layers = report
        .layers
        .iter()
        .map(|layer| format!("{} {}", layer.name, layer.features))
        .collect::<Vec<_>>();
    status.line(&format!(
        "Wrote {}: {} in {:.1} s ({})",
        report.output.display(),
        megabytes(report.bytes),
        report.seconds,
        layers.join(", ")
    ));
    if report.incomplete_ways > 0 || report.incomplete_relations > 0 {
        status.line(&format!(
            "Left out what the extract holds incomplete: {} ways, {} relations",
            report.incomplete_ways, report.incomplete_relations
        ));
    }
    if args.json {
        print_json(&report)?;
    }
    Ok(())
}

pub(super) fn osm_tags(args: OsmTagsArgs) -> Result<(), String> {
    let mut status = Status::new();
    let request = args.request;
    status.line(&format!("Counting the tags of {}", request.input.display()));
    let _cooperating = interrupt::cooperate();
    let report = {
        let mut progress = reporter(&mut status);
        run_osm_tag_census(&request, &mut progress, &interrupt::requested)
            .map_err(|error| cancelled_message(error, "nothing was counted"))?
    };
    status.line(&format!("Counted in {:.1} s", report.seconds));
    if args.json {
        return print_json(&report);
    }
    print_census(&report);
    Ok(())
}

fn print_census(report: &OsmTagCensusReport) {
    println!(
        "{} tagged nodes, {} ways, {} relations",
        report.nodes, report.ways, report.relations
    );
    for key in &report.keys {
        println!(
            "\n{}  {} (nodes {}, ways {}, relations {}), {} values",
            key.key, key.count, key.nodes, key.ways, key.relations, key.distinct_values
        );
        for value in &key.values {
            println!("  {:>9}  {}", value.count, value.value);
        }
    }
}
