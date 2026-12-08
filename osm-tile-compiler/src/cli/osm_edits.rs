//! `osm-edits`: the edits made to `osm-layers` GeoPackages, applied to the
//! extract they came from.
use super::Command;
use super::args::{number, option, print_json, value};
use super::osm_layers::{cancelled_message, reporter};
use super::status::Status;
use crate::interrupt;
use osm_tile_compiler::{OsmEditsReport, OsmEditsRequest, run_osm_edits};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct OsmEditsArgs {
    request: OsmEditsRequest,
    json: bool,
}

pub(super) fn parse_osm_edits(args: &[OsString]) -> Result<Command, String> {
    let mut extract = None;
    let mut edits = Vec::new();
    let mut output = None;
    let mut change = None;
    let mut upload = None;
    let mut dry_run = false;
    let mut threads = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if extract.is_some() {
                return Err(format!(
                    "unexpected argument '{}': osm-edits takes one extract; give each \
                     GeoPackage with --edits",
                    arg.to_string_lossy()
                ));
            }
            extract = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--edits" => edits.push(PathBuf::from(value(&mut args, &flag)?)),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, "--output")?)),
            "--change" => change = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--upload-change" => upload = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--dry-run" => dry_run = true,
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--json" => json = true,
            _ => return Err(format!("unknown osm-edits option '{flag}'")),
        }
    }
    let extract = extract.ok_or("osm-edits needs the extract the layers came from")?;
    if edits.is_empty() {
        return Err("osm-edits needs --edits <FILE.gpkg>".into());
    }
    if output.is_none() && !dry_run {
        return Err("osm-edits needs --output <FILE.osm.pbf>, or --dry-run".into());
    }
    let mut request = OsmEditsRequest::new(extract, edits, PathBuf::new());
    request.output = output;
    request.change_output = change;
    request.upload_change_output = upload;
    request.dry_run = dry_run;
    request.threads = threads;
    Ok(Command::OsmEdits(Box::new(OsmEditsArgs { request, json })))
}

fn counts(report: &OsmEditsReport) -> String {
    let part = |name: &str, c: &osm_tile_compiler::OsmObjectCounts| {
        format!(
            "{name} {} nodes, {} ways, {} relations",
            c.nodes, c.ways, c.relations
        )
    };
    [
        part("created", &report.created),
        part("modified", &report.modified),
        part("deleted", &report.deleted),
    ]
    .join("; ")
}

pub(super) fn osm_edits(args: Box<OsmEditsArgs>) -> Result<(), String> {
    let mut status = Status::new();
    let request = args.request;
    status.line(&format!(
        "Applying {} edits file{} to {}",
        request.edits.len(),
        if request.edits.len() == 1 { "" } else { "s" },
        request.extract.display()
    ));
    let _cooperating = interrupt::cooperate();
    let report = {
        let mut progress = reporter(&mut status);
        run_osm_edits(&request, &mut progress, &interrupt::requested)
            .map_err(|error| cancelled_message(error, "nothing was written"))?
    };
    for warning in &report.warnings {
        status.line(&format!("warning: {warning}"));
    }
    let describe = |issue: &osm_tile_compiler::OsmEditIssue| {
        let object = match (&issue.osm_type, issue.osm_id) {
            (Some(kind), Some(id)) => format!(" {kind} {id}"),
            _ => String::new(),
        };
        format!(
            "{} {}{object}: {}",
            issue.file.display(),
            issue.layer,
            issue.reason
        )
    };
    for issue in &report.skipped {
        status.line(&format!("skipped: {}", describe(issue)));
    }
    for issue in &report.notes {
        status.line(&format!("note: {}", describe(issue)));
    }
    for conflict in &report.conflicts {
        let files = conflict
            .files
            .iter()
            .map(|f| f.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        status.line(&format!(
            "conflict: {} {} is changed differently in {files}; not applied",
            conflict.osm_type, conflict.osm_id
        ));
    }
    let verb = if report.dry_run { "Would have" } else { "Have" };
    status.line(&format!(
        "{verb} {} in {:.1} s",
        counts(&report),
        report.seconds
    ));
    for path in [
        &report.output,
        &report.change_output,
        &report.upload_change_output,
    ]
    .into_iter()
    .flatten()
    {
        status.line(&format!("Wrote {}", path.display()));
    }
    if request.upload_change_output.is_some() || report.field_only > 0 {
        status.line(&format!(
            "The upload change holds {} objects; {} had only field:* changes",
            report.upload_changes, report.field_only
        ));
    }
    if args.json {
        print_json(&report)?;
    }
    Ok(())
}
