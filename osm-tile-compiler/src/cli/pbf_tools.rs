//! `pbf-info`, `pbf-merge`, `pbf-clip`, `pbf-split` and `changed-area`: thin layers over
//! the library's `run_pbf_*` and `run_changed_area`.
use super::Command;
use super::args::{number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_tile_compiler::{
    ChangedAreaRequest, PbfClipRequest, PbfInfoRequest, PbfMergeRequest, PbfReferences,
    PbfSplitRequest, run_changed_area, run_pbf_clip, run_pbf_info, run_pbf_merge, run_pbf_split,
};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug)]
pub(super) enum PbfCommand {
    Info {
        request: PbfInfoRequest,
        json: bool,
    },
    Merge {
        request: PbfMergeRequest,
        json: bool,
    },
    Clip {
        request: Box<PbfClipRequest>,
        json: bool,
    },
    Split {
        request: PbfSplitRequest,
        json: bool,
    },
    ChangedArea {
        request: Box<ChangedAreaRequest>,
        json: bool,
    },
}

fn threads(arg: &OsString, flag: &str) -> Result<usize, String> {
    let count: usize = number(arg, flag)?;
    if count == 0 {
        return Err("--threads must be at least 1".into());
    }
    Ok(count)
}

pub(super) fn parse_pbf_info(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut json = false;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag) => return Err(format!("unknown pbf-info option '{flag}'")),
            None if input.is_none() => input = Some(PathBuf::from(arg)),
            None => return Err("pbf-info takes one PBF".into()),
        }
    }
    let input = input.ok_or("pbf-info needs a PBF")?;
    Ok(Command::Pbf(PbfCommand::Info {
        request: PbfInfoRequest { input },
        json,
    }))
}

pub(super) fn parse_pbf_merge(args: &[OsString]) -> Result<Command, String> {
    let mut inputs = Vec::new();
    let mut output = None;
    let mut overwrite = false;
    let mut thread_count = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            inputs.push(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--overwrite" => overwrite = true,
            "--threads" => thread_count = Some(threads(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown pbf-merge option '{flag}'")),
        }
    }
    if inputs.len() < 2 {
        return Err("pbf-merge needs two or more PBFs".into());
    }
    let output = output.ok_or("pbf-merge needs --output <OUT.osm.pbf>")?;
    Ok(Command::Pbf(PbfCommand::Merge {
        request: PbfMergeRequest {
            inputs,
            output,
            overwrite,
            threads: thread_count,
        },
        json,
    }))
}

pub(super) fn parse_pbf_clip(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut output = None;
    let mut bounds = None;
    let mut polygon = None;
    let mut filters = Vec::new();
    let mut references = PbfReferences::default();
    let mut overwrite = false;
    let mut thread_count = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err("pbf-clip takes one PBF".into());
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--bounds" => {
                bounds = Some(parse_bounds(&mut args, &flag)?);
            }
            "--polygon" => polygon = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--filter" => filters.push(value(&mut args, &flag)?.to_string_lossy().into_owned()),
            "--references" => {
                references = PbfReferences::parse(&value(&mut args, &flag)?.to_string_lossy())
                    .map_err(|e| format!("{flag}: {e}"))?;
            }
            "--overwrite" => overwrite = true,
            "--threads" => thread_count = Some(threads(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown pbf-clip option '{flag}'")),
        }
    }
    let input = input.ok_or("pbf-clip needs a PBF")?;
    let output = output.ok_or("pbf-clip needs --output <OUT.osm.pbf>")?;
    if bounds.is_some() && polygon.is_some() {
        return Err("pbf-clip takes --bounds or --polygon, not both".into());
    }
    if bounds.is_none() && polygon.is_none() && filters.is_empty() {
        return Err("pbf-clip needs --bounds, --polygon or --filter".into());
    }
    let mut request = PbfClipRequest::new(input, output);
    request.bounds = bounds;
    request.polygon = polygon;
    request.filters = filters;
    request.references = references;
    request.overwrite = overwrite;
    request.threads = thread_count;
    Ok(Command::Pbf(PbfCommand::Clip {
        request: Box::new(request),
        json,
    }))
}

pub(super) fn parse_pbf_split(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut output = None;
    let mut parts = None;
    let mut thread_count = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err("pbf-split takes one PBF".into());
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--parts" => parts = Some(number(value(&mut args, &flag)?, &flag)?),
            "--threads" => thread_count = Some(threads(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown pbf-split option '{flag}'")),
        }
    }
    Ok(Command::Pbf(PbfCommand::Split {
        request: PbfSplitRequest {
            input: input.ok_or("pbf-split needs a PBF")?,
            output: output.ok_or("pbf-split needs --output <DIR>")?,
            parts,
            threads: thread_count,
        },
        json,
    }))
}

pub(super) fn parse_changed_area(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut request = ChangedAreaRequest::new("", "");
    let mut output = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err("changed-area takes one PBF; give change files with --changes".into());
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--changes" => request
                .changes
                .push(PathBuf::from(value(&mut args, &flag)?)),
            "--replication" => {
                let source = value(&mut args, &flag)?.to_string_lossy().into_owned();
                osm_tile_compiler::Replication::parse(&source)
                    .map_err(|e| format!("{flag}: {e}"))?;
                request.replication = Some(source);
            }
            "--until" => request.until = Some(number(value(&mut args, &flag)?, &flag)?),
            "--max-diffs" => request.max_diffs = Some(number(value(&mut args, &flag)?, &flag)?),
            "--bounds" => {
                request.bounds = Some(parse_bounds(&mut args, &flag)?);
            }
            "--no-clip" => request.no_clip = true,
            "--tiles" => request.tiles = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--zoom" => request.zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--min-zoom" => request.min_zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--overwrite" => request.overwrite = true,
            "--threads" => request.threads = Some(threads(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown changed-area option '{flag}'")),
        }
    }
    request.input = input.ok_or("changed-area needs a PBF")?;
    request.output = output.ok_or("changed-area needs --output <BOXES.geojson>")?;
    if request.changes.is_empty() && request.replication.is_none() {
        return Err("changed-area needs --changes or --replication".into());
    }
    if request.replication.is_none() && (request.until.is_some() || request.max_diffs.is_some()) {
        return Err("changed-area: --until and --max-diffs need --replication".into());
    }
    if request.bounds.is_some() && request.no_clip {
        return Err("--bounds and --no-clip cannot be combined".into());
    }
    if request.tiles.is_none() && (request.zoom.is_some() || request.min_zoom.is_some()) {
        return Err("--zoom and --min-zoom choose the zooms of --tiles".into());
    }
    Ok(Command::Pbf(PbfCommand::ChangedArea {
        request: Box::new(request),
        json,
    }))
}

pub(super) fn run(command: PbfCommand) -> Result<(), String> {
    let mut status = Status::new();
    let mut progress = |_stage: &str, message: &str, _fraction: Option<f64>| {
        status.update(message);
    };
    let cancelled = interrupt::requested;
    match command {
        PbfCommand::Info { request, json } => {
            let report = run_pbf_info(&request, &mut |_, _, _| {}, &cancelled)?;
            if json {
                return print_json(&report);
            }
            let or_none = |value: Option<String>| value.unwrap_or_else(|| "none".into());
            println!("File: {}", report.input.display());
            println!(
                "Size: {} in {} blocks",
                megabytes(report.bytes),
                report.blobs
            );
            println!(
                "Bounds: {}",
                or_none(
                    report
                        .bounds
                        .map(|[w, s, e, n]| format!("{w} {s} {e} {n} (W S E N)"))
                )
            );
            println!("Data timestamp: {}", or_none(report.osm_data_time.clone()));
            println!(
                "Replication: {}",
                match (
                    &report.replication_sequence_number,
                    &report.replication_base_url
                ) {
                    (None, None) => "none".to_string(),
                    (sequence, url) => format!(
                        "sequence {} of {}",
                        or_none(sequence.map(|s| s.to_string())),
                        or_none(url.clone())
                    ),
                }
            );
            println!("Required features: {}", report.required_features.join(", "));
            println!("Optional features: {}", report.optional_features.join(", "));
            println!(
                "Writing program: {}",
                or_none(report.writing_program.clone())
            );
            if let Some(source) = &report.source {
                println!("Source: {source}");
            }
            println!(
                "Sorted by type then id: {}",
                if report.sorted_by_type_then_id {
                    "yes"
                } else {
                    "no"
                }
            );
            if !report.unsupported_features.is_empty() {
                println!(
                    "Cannot be read here: needs {}",
                    report.unsupported_features.join(", ")
                );
            }
            Ok(())
        }
        PbfCommand::Merge { request, json } => {
            let report = run_pbf_merge(&request, &mut progress, &cancelled)?;
            status.line(&format!(
                "Wrote {} in {:.1} s: {} objects ({} duplicates left out), {} blocks copied, \
                 {} written, {}",
                report.output.display(),
                report.seconds,
                report.objects,
                report.duplicates,
                report.blobs_copied,
                report.blobs_written,
                megabytes(report.output_bytes)
            ));
            if json { print_json(&report) } else { Ok(()) }
        }
        PbfCommand::Clip { request, json } => {
            let report = run_pbf_clip(&request, &mut progress, &cancelled)?;
            status.line(&format!(
                "Wrote {} in {:.1} s: {} nodes, {} ways, {} relations, {}",
                report.output.display(),
                report.seconds,
                report.nodes,
                report.ways,
                report.relations,
                megabytes(report.output_bytes)
            ));
            if json { print_json(&report) } else { Ok(()) }
        }
        PbfCommand::Split { request, json } => {
            let report = run_pbf_split(&request, &mut progress, &cancelled)?;
            status.line(&format!(
                "Wrote {} in {:.1} s: {} parts and {} objects that reach across them, {}. \
                 Compile an area from it with `compile {} ... --bounds W S E N`",
                report.output.display(),
                report.seconds,
                report.parts,
                report.wide_objects,
                megabytes(report.output_bytes),
                report.output.display(),
            ));
            if json { print_json(&report) } else { Ok(()) }
        }
        PbfCommand::ChangedArea { request, json } => {
            let report = run_changed_area(&request, &mut progress, &cancelled)?;
            status.line(&format!(
                "Wrote {} in {:.1} s: {} boxes from {} changes{}",
                report.output.display(),
                report.seconds,
                report.features,
                report.changes_kept,
                if report.nodes_missing > 0 {
                    format!(
                        "; {} nodes neither file places were left out",
                        report.nodes_missing
                    )
                } else {
                    String::new()
                }
            ));
            if let Some(tiles) = &report.tiles {
                status.line(&format!(
                    "Wrote {}: {} tiles at zoom {}{}",
                    tiles.output.display(),
                    tiles.tiles,
                    tiles.min_zoom,
                    if tiles.max_zoom > tiles.min_zoom {
                        format!(" to {}", tiles.max_zoom)
                    } else {
                        String::new()
                    }
                ));
            }
            if json { print_json(&report) } else { Ok(()) }
        }
    }
}
