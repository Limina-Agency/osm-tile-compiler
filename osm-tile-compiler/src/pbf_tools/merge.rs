//! `pbf-merge`: several extracts as one sorted PBF, as `osmium merge` writes
//! it (`osm_pbf_ingest::changes::merge_files`).

use super::{PendingOutput, ingest_error, run_job};
use crate::CompileError;
use osm_pbf_ingest::changes::{BaseIndex, MergeOptions, merge_files_with_progress};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PbfMergeRequest {
    /// Two or more PBFs sorted by type then id. Where they hold the same
    /// object, the first that holds it wins.
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    /// Replace an existing output.
    #[serde(default)]
    pub overwrite: bool,
    /// [default: every core]
    #[serde(default)]
    pub threads: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PbfMergeReport {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    /// Objects written.
    pub objects: usize,
    /// Objects left out because an earlier input held them too.
    pub duplicates: usize,
    /// Blocks copied unchanged from an input.
    pub blobs_copied: usize,
    /// Blocks written from decoded objects.
    pub blobs_written: usize,
    pub output_bytes: u64,
    pub seconds: f64,
}

/// Scans each input (stage `scan`), then merges them (stage `merge`, its
/// fraction the input blocks read).
pub fn run_pbf_merge(
    request: &PbfMergeRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<PbfMergeReport, CompileError> {
    let started = Instant::now();
    if request.inputs.len() < 2 {
        return Err(CompileError::InvalidRequest(
            "merging needs two or more PBFs".into(),
        ));
    }
    for input in &request.inputs {
        if !input.is_file() {
            return Err(CompileError::InvalidRequest(format!(
                "{} does not exist",
                input.display()
            )));
        }
        if *input == request.output {
            return Err(CompileError::InvalidRequest(format!(
                "{} is both an input and the output",
                input.display()
            )));
        }
    }
    let output = PendingOutput::new(&request.output, request.overwrite)?;
    let report = run_job(request.threads, progress, cancelled, |job| {
        let mut indexes = Vec::with_capacity(request.inputs.len());
        for (index, input) in request.inputs.iter().enumerate() {
            job.check()?;
            job.report(
                "scan",
                format!("Scanning {}", input.display()),
                Some(index as f64 / request.inputs.len() as f64),
            );
            let base = BaseIndex::scan(input, false).map_err(|message| {
                CompileError::InvalidRequest(format!("{}: {message}", input.display()))
            })?;
            indexes.push(base);
        }
        job.check()?;
        let inputs: Vec<&BaseIndex> = indexes.iter().collect();
        let options = MergeOptions {
            writing_program: Some(
                concat!("osm-tile-compiler ", env!("CARGO_PKG_VERSION")).to_string(),
            ),
        };
        job.report("merge", "Merging", Some(0.0));
        merge_files_with_progress(&inputs, output.partial(), &options, |read, total| {
            job.report(
                "merge",
                format!("Merging: {read} of {total} blocks read"),
                Some(read as f64 / total.max(1) as f64),
            );
            if job.is_cancelled() {
                Err(osm_pbf_ingest::INGEST_CANCELLED.to_string())
            } else {
                Ok(())
            }
        })
        .map_err(|message| {
            if message.contains("not sorted") || message.contains("locations on its ways") {
                CompileError::InvalidRequest(message)
            } else {
                ingest_error(job, message)
            }
        })
    })?;
    output.commit()?;
    Ok(PbfMergeReport {
        inputs: request.inputs.clone(),
        output: request.output.clone(),
        objects: report.objects,
        duplicates: report.duplicates,
        blobs_copied: report.blobs_copied,
        blobs_written: report.blobs_written,
        output_bytes: report.output_bytes,
        seconds: started.elapsed().as_secs_f64(),
    })
}
