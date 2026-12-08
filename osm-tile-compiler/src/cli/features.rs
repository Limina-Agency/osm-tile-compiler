//! `features`: an archive's tiles read back as GeoParquet, and the report of
//! a compile's `--features`.
use super::Command;
use super::args::{list, number, option, parse_bounds, print_json, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_tile_compiler::CompileError;
use osm_tile_compiler::features::{
    FeatureExport, FeatureExportReport, FeatureQuery, write_archive_features,
};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug)]
pub(super) struct FeaturesArgs {
    input: PathBuf,
    output: PathBuf,
    query: FeatureQuery,
    threads: Option<usize>,
    json: bool,
}

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut output = None;
    let mut query = FeatureQuery::default();
    let mut threads = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err(format!(
                    "unexpected argument '{}': features takes one archive",
                    arg.to_string_lossy()
                ));
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, "--output")?)),
            "--zoom" => query.zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--layers" => query.layers = list(value(&mut args, &flag)?),
            "--bounds" => query.bounds = Some(parse_bounds(&mut args, &flag)?),
            "--no-clip" => query.clip = false,
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--json" => json = true,
            _ => return Err(format!("unknown features option '{flag}'")),
        }
    }
    Ok(Command::Features(FeaturesArgs {
        input: input.ok_or("features needs an archive")?,
        output: output.ok_or("features needs --output <DIR>")?,
        query,
        threads,
        json,
    }))
}

pub(super) fn run(args: FeaturesArgs) -> Result<(), String> {
    let mut status = Status::new();
    let threads = args
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    status.line(&format!(
        "Writing the features of {} as GeoParquet into {} ({threads} threads)",
        args.input.display(),
        args.output.display()
    ));
    let _cooperating = interrupt::cooperate();
    let export = FeatureExport::new(&args.output);
    let report = write_archive_features(
        &args.input,
        &export,
        &args.query,
        threads,
        interrupt::requested,
    )
    .map_err(|error| match error {
        CompileError::Cancelled => format!("cancelled; {} was not written", args.output.display()),
        error => error.to_string(),
    })?;
    report_export(&mut status, &report);
    if args.json {
        print_json(&report)?;
    }
    Ok(())
}

pub(super) fn report_export(status: &mut Status, report: &FeatureExportReport) {
    status.line(&format!(
        "Wrote {} features as GeoParquet into {} ({}):",
        report.features,
        report.directory.display(),
        megabytes(report.bytes)
    ));
    for layer in &report.layers {
        status.line(&format!(
            "  {}: {} features, {} ({})",
            layer.layer,
            layer.features,
            layer.geometry_types.join(", "),
            megabytes(layer.bytes)
        ));
    }
}
