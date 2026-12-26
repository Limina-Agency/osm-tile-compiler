//! Tools for `.osm.pbf` files themselves, for apps such as the QGIS plugin
//! that have no PBF tools of their own: [`run_pbf_info`] reads a file's
//! header, [`run_pbf_merge`] merges extracts, [`run_pbf_clip`] cuts a box or
//! polygon out of one, optionally keeping only what a tag filter accepts,
//! [`run_pbf_split`] cuts one into parts that small areas compile from, and
//! [`run_changed_area`] says where a set of change files changes the map.
//!
//! Each takes a request that deserializes from the worker's JSON, reports
//! progress as (stage, message, fraction of the stage) and stops with
//! [`CompileError::Cancelled`] when asked, leaving no partial output. See
//! `docs/pbf-tools.md`.

mod changed_area;
mod clip;
mod info;
mod merge;
mod split;

pub use changed_area::{
    ChangedAreaReport, ChangedAreaRequest, ChangedTilesSummary, run_changed_area,
};
pub use clip::{PbfClipReport, PbfClipRequest, PbfReferences, run_pbf_clip};
pub use info::{PbfInfoReport, PbfInfoRequest, run_pbf_info};
pub use merge::{PbfMergeReport, PbfMergeRequest, run_pbf_merge};
pub use split::{PbfSplitReport, PbfSplitRequest, run_pbf_split};

use crate::CompileError;
use crate::control::RemoveOnDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How often the calling thread checks for a cancel while a job runs.
const POLL: Duration = Duration::from_millis(50);

/// What a job's work shares with the thread that called it: its progress
/// reports and the cancel flag.
pub(crate) struct Job {
    reports: crossbeam_channel::Sender<(&'static str, String, Option<f64>)>,
    cancelled: AtomicBool,
}

impl Job {
    pub(crate) fn report(
        &self,
        stage: &'static str,
        message: impl Into<String>,
        fraction: Option<f64>,
    ) {
        let _ = self.reports.send((stage, message.into(), fraction));
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// [`CompileError::Cancelled`] once a cancel was asked for.
    pub(crate) fn check(&self) -> Result<(), CompileError> {
        if self.is_cancelled() {
            Err(CompileError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Runs `work` on a rayon pool of `threads` threads (all cores when `None`)
/// while this thread hands its progress reports to `progress` and polls
/// `cancelled`. Any failure after a cancel is [`CompileError::Cancelled`].
pub(crate) fn run_job<T: Send>(
    threads: Option<usize>,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
    work: impl FnOnce(&Job) -> Result<T, CompileError> + Send,
) -> Result<T, CompileError> {
    let threads = match threads {
        Some(0) => {
            return Err(CompileError::InvalidRequest(
                "threads must be positive".into(),
            ));
        }
        Some(threads) => threads,
        None => std::thread::available_parallelism().map_or(4, |n| n.get()),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| CompileError::Failed {
            stage: None,
            message: format!("Failed to start {threads} threads: {e}"),
        })?;
    let (sender, reports) = crossbeam_channel::unbounded();
    let job = Job {
        reports: sender,
        cancelled: AtomicBool::new(false),
    };
    let finished = AtomicBool::new(false);
    let mut result = None;
    pool.in_place_scope(|scope| {
        let (job, finished, result) = (&job, &finished, &mut result);
        scope.spawn(move |_| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(job)))
                .unwrap_or_else(|payload| {
                    Err(CompileError::other(format!(
                        "The compiler crashed: {}",
                        crate::panic_message(&*payload)
                    )))
                });
            *result = Some(outcome);
            finished.store(true, Ordering::Release);
        });
        loop {
            let done = finished.load(Ordering::Acquire);
            while let Ok((stage, message, fraction)) = reports.try_recv() {
                progress(stage, &message, fraction);
            }
            if !job.is_cancelled() && cancelled() {
                job.cancelled.store(true, Ordering::Relaxed);
            }
            if done {
                break;
            }
            if let Ok((stage, message, fraction)) = reports.recv_timeout(POLL) {
                progress(stage, &message, fraction);
            }
        }
    });
    match result.expect("the work ran to completion") {
        Ok(value) => Ok(value),
        Err(_) if job.is_cancelled() => Err(CompileError::Cancelled),
        Err(error) => Err(error),
    }
}

/// An output file written under a temporary name beside it and moved into
/// place when complete, so that a failed or cancelled job leaves neither a
/// partial file nor, with `overwrite`, a damaged old one.
pub(crate) struct PendingOutput {
    path: PathBuf,
    partial: PathBuf,
    guard: RemoveOnDrop,
}

impl PendingOutput {
    /// Refuses an existing `path` unless `overwrite`.
    pub(crate) fn new(path: &Path, overwrite: bool) -> Result<Self, CompileError> {
        if !overwrite && path.exists() {
            return Err(CompileError::InvalidRequest(format!(
                "refusing to replace existing file {}",
                path.display()
            )));
        }
        if path.is_dir() {
            return Err(CompileError::InvalidRequest(format!(
                "{} is a directory",
                path.display()
            )));
        }
        let mut name = path
            .file_name()
            .ok_or_else(|| {
                CompileError::InvalidRequest(format!("{} is not a file name", path.display()))
            })?
            .to_os_string();
        name.push(".partial");
        let partial = path.with_file_name(name);
        // A leftover of an interrupted run.
        let _ = std::fs::remove_file(&partial);
        Ok(Self {
            path: path.to_path_buf(),
            guard: RemoveOnDrop::file(partial.clone()),
            partial,
        })
    }

    /// Where to write.
    pub(crate) fn partial(&self) -> &Path {
        &self.partial
    }

    /// Moves the written file into place.
    pub(crate) fn commit(self) -> Result<(), CompileError> {
        std::fs::rename(&self.partial, &self.path).map_err(|e| {
            CompileError::other(format!(
                "Failed to move {} into place: {e}",
                self.path.display()
            ))
        })?;
        self.guard.keep();
        Ok(())
    }
}

/// An ingest error, which is a cancel when the job was cancelled.
pub(crate) fn ingest_error(job: &Job, message: String) -> CompileError {
    if job.is_cancelled() || message == osm_pbf_ingest::INGEST_CANCELLED {
        CompileError::Cancelled
    } else {
        CompileError::other(message)
    }
}
