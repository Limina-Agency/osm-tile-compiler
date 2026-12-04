//! `building-levels`.
use super::Command;
use super::args::{number, option, value};
use super::status::{Status, megabytes, write_profile};
use crate::interrupt;
use osm_tile_compiler::{BuildingLevelsReport, CompileError, write_building_levels_cancellable};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct BuildingLevelsArgs {
    input: PathBuf,
    output: PathBuf,
    threads: Option<usize>,
    profile: Option<PathBuf>,
}

pub(super) fn parse_building_levels(args: &[OsString]) -> Result<Command, String> {
    let mut paths = Vec::new();
    let mut threads = None;
    let mut profile = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            paths.push(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--profile" => profile = Some(PathBuf::from(value(&mut args, &flag)?)),
            _ => return Err(format!("unknown building-levels option '{flag}'")),
        }
    }
    let mut paths = paths.into_iter();
    match (paths.next(), paths.next(), paths.next()) {
        (Some(input), Some(output), None) => Ok(Command::BuildingLevels(BuildingLevelsArgs {
            input,
            output,
            threads,
            profile,
        })),
        (_, _, Some(extra)) => Err(format!(
            "unexpected argument '{}': building-levels takes two archives",
            extra.display()
        )),
        _ => Err("building-levels needs an input and an output archive".into()),
    }
}

/// Reports what was written, on `status`.
pub(super) fn report_levels(status: &mut Status, path: &Path, report: &BuildingLevelsReport) {
    status.line(&format!(
        "Wrote {} in {:.1} s",
        path.display(),
        report.seconds
    ));
    for level in &report.levels {
        status.line(&format!(
            "  z{}: {} tiles, {} boxes, {} raw, {} gzipped, {:.1}% of the area",
            level.zoom,
            level.tiles,
            level.boxes,
            megabytes(level.raw_bytes),
            megabytes(level.gz_bytes),
            level.area_kept * 100.0
        ));
    }
}

pub(super) fn building_levels(args: BuildingLevelsArgs) -> Result<(), String> {
    let mut status = Status::new();
    let threads = args
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    status.line(&format!(
        "Writing the building levels of {} into {} ({threads} threads)",
        args.input.display(),
        args.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    if args.profile.is_some() {
        osm_tile_compiler::stage_profile::start(threads);
    }
    let report =
        write_building_levels_cancellable(&args.input, &args.output, threads, interrupt::requested);
    let profile = osm_tile_compiler::stage_profile::finish();
    let report = report.map_err(|error| match error {
        CompileError::Cancelled => {
            format!("cancelled; {} was not written", args.output.display())
        }
        error => error.to_string(),
    })?;
    report_levels(&mut status, &args.output, &report);
    write_profile(&mut status, args.profile.as_deref(), profile)
}
