//! Every operation as a job: a JSON request in, progress reports while it
//! runs, a cancel check, and a JSON result or error out. The C ABI
//! (`osm-tile-compiler-ffi`) runs jobs on a thread of their own for a host
//! that polls them; the binary's worker (`--request`) runs them in its own
//! process and writes their events as JSON lines. Both take the same
//! envelope, `{"abiVersion": 1, "kind": "...", "request": {...}}`, which
//! [`parse`] turns into the kind and the [`Work`] to run, and both run that
//! work with [`run`].
//!
//! A kind is one arm of [`parse`]'s match and one entry of [`KINDS`]. An
//! operation that follows the `run_foo(request, progress, cancelled)`
//! convention becomes a kind through [`convention_work`].
//!
//! Not a stable Rust API: the JSON is the interface (`docs/c-abi.md`).

mod archive_jobs;
mod fetch_jobs;
mod kinds;
mod kit_job;
mod update_job;

pub use kinds::{KINDS, parse};

use crate::CompileError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::panic::AssertUnwindSafe;

/// The version of the envelope and of the progress, result and error JSON:
/// the C ABI's `OTC_ABI_VERSION`, and what the envelope's `abiVersion` must
/// be. It changes only when a host written for the old version would
/// misbehave; new kinds and new optional fields do not change it.
pub const ABI_VERSION: u32 = 1;

/// The binary's worker protocol (`--request`): the request JSON and the JSON
/// lines on stdout. See `docs/formats.md` for when it changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// Why a job, or a request to start one, did not succeed. `kind` is one of
/// [`CompileError::kind`]'s identifiers, or `internal` for a fault of the
/// job itself (a crash, a thread that could not start).
#[derive(Debug, Clone, PartialEq)]
pub struct JobError {
    pub kind: &'static str,
    pub message: String,
    /// The compile stage it happened in, if one had started.
    pub stage: Option<&'static str>,
}

impl JobError {
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            kind: "invalid_request",
            message: message.into(),
            stage: None,
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: "internal",
            message: message.into(),
            stage: None,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            kind: "cancelled",
            message: "The job was cancelled".into(),
            stage: None,
        }
    }

    /// `{"kind", "message", "stage"}`.
    pub fn to_json(&self) -> Value {
        json!({ "kind": self.kind, "message": self.message, "stage": self.stage })
    }
}

/// One progress report, as the work gives it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    /// A stable stage identifier, such as `read_osm`.
    pub stage: Option<Cow<'static, str>>,
    /// What is happening, in words fit to show.
    pub message: String,
    /// How much of the stage is done, 0 to 1, when it can be told.
    pub fraction: Option<f64>,
    /// How much of the whole job is done, 0 to 1, when it can be told.
    pub overall: Option<f64>,
}

/// What the work may do while it runs: report progress and check for a
/// cancel. Both may be called from any of the work's threads.
#[derive(Clone, Copy)]
pub struct Reporter<'a> {
    progress: &'a (dyn Fn(Progress) + Sync),
    cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl<'a> Reporter<'a> {
    pub fn new(
        progress: &'a (dyn Fn(Progress) + Sync),
        cancelled: &'a (dyn Fn() -> bool + Sync),
    ) -> Self {
        Self {
            progress,
            cancelled,
        }
    }

    pub fn report(&self, progress: Progress) {
        (self.progress)(progress)
    }

    pub fn is_cancelled(&self) -> bool {
        (self.cancelled)()
    }
}

/// The work of a job, parsed and checked: runs once.
pub type Work = Box<dyn FnOnce(&Reporter) -> Result<Value, JobError> + Send>;

/// Runs `work`, turning a panic into an `internal` error. Work that fails
/// after a cancel was asked for was cancelled, whatever it says; work that
/// succeeds after a late cancel stands.
pub fn run(
    work: Work,
    progress: &(dyn Fn(Progress) + Sync),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Value, JobError> {
    let reporter = Reporter::new(progress, cancelled);
    let outcome =
        std::panic::catch_unwind(AssertUnwindSafe(|| work(&reporter))).unwrap_or_else(|payload| {
            Err(JobError::internal(format!(
                "The job crashed: {}",
                crate::panic_message(&*payload)
            )))
        });
    match outcome {
        Err(_) if reporter.is_cancelled() => Err(JobError::cancelled()),
        outcome => outcome,
    }
}

/// Parses `kind`'s request, naming the kind in the error.
pub fn request<T: DeserializeOwned>(kind: &str, request: Value) -> Result<T, JobError> {
    serde_json::from_value(request)
        .map_err(|e| JobError::invalid_request(format!("Invalid {kind} request: {e}")))
}

/// The signature of an operation that follows the jobs convention: it
/// reports progress as (stage id, message, fraction of the stage) and
/// returns [`CompileError::Cancelled`] once `cancelled` says so.
pub type ConventionRun<Req, Rep> = fn(
    &Req,
    &mut dyn FnMut(&str, &str, Option<f64>),
    &dyn Fn() -> bool,
) -> Result<Rep, CompileError>;

/// The work for an operation that follows the convention: parses its
/// request now, so a malformed one fails the start, and runs it with its
/// report as the result.
///
/// ```ignore
/// "pbf_info" => Ok(("pbf_info", convention_work("pbf_info", envelope.request, crate::pbf_info::run_pbf_info)?)),
/// ```
pub fn convention_work<Req, Rep>(
    kind: &str,
    request: Value,
    run: ConventionRun<Req, Rep>,
) -> Result<Work, JobError>
where
    Req: DeserializeOwned + Send + 'static,
    Rep: Serialize + 'static,
{
    let request: Req = self::request(kind, request)?;
    Ok(Box::new(move |reporter| {
        let report = run(
            &request,
            &mut |stage, message, fraction| {
                reporter.report(Progress {
                    stage: Some(Cow::Owned(stage.to_string())),
                    message: message.to_string(),
                    fraction,
                    overall: None,
                })
            },
            &|| reporter.is_cancelled(),
        )?;
        to_json(report)
    }))
}

pub(crate) fn to_json(value: impl Serialize) -> Result<Value, JobError> {
    serde_json::to_value(value).map_err(|e| JobError::internal(e.to_string()))
}

/// What this build runs: its version, the protocol and ABI versions, the job
/// kinds, and the tile formats, built-in schemas and archive formats it
/// writes. The `capabilities` kind's result, and what `capabilities --json`
/// prints.
pub fn capabilities() -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": PROTOCOL_VERSION,
        "abiVersion": ABI_VERSION,
        "jobKinds": KINDS,
        "tileFormats": crate::TileFormat::ALL.map(|f| f.id()),
        "schemas": ["openmaptiles", "shortbread"],
        "outputFormats": crate::OutputFormat::ALL.map(|f| f.id()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn quiet(_: Progress) {}

    #[test]
    fn work_reports_and_succeeds() {
        let seen = Mutex::new(Vec::new());
        let work: Work = Box::new(|reporter| {
            reporter.report(Progress {
                stage: Some("one".into()),
                message: "Halfway".into(),
                fraction: Some(0.5),
                overall: Some(0.5),
            });
            Ok(json!({ "answer": 42 }))
        });
        let result = run(work, &|p| seen.lock().unwrap().push(p), &|| false);
        assert_eq!(result, Ok(json!({ "answer": 42 })));
        assert_eq!(seen.lock().unwrap()[0].stage.as_deref(), Some("one"));
    }

    #[test]
    fn a_failure_after_a_cancel_is_a_cancel_and_a_panic_is_internal() {
        let cancel = AtomicBool::new(true);
        let work: Work = Box::new(|_| Err(JobError::internal("stopped")));
        let error = run(work, &quiet, &|| cancel.load(Ordering::Relaxed)).unwrap_err();
        assert_eq!(error.kind, "cancelled");
        let work: Work = Box::new(|_| Ok(json!(null)));
        assert!(run(work, &quiet, &|| true).is_ok());
        let work: Work = Box::new(|_| panic!("boom"));
        let error = run(work, &quiet, &|| false).unwrap_err();
        assert_eq!(error.kind, "internal");
        assert_eq!(error.message, "The job crashed: boom");
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CountRequest {
        up_to: u32,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CountReport {
        counted: u32,
    }

    fn run_count(
        request: &CountRequest,
        progress: &mut dyn FnMut(&str, &str, Option<f64>),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<CountReport, CompileError> {
        for i in 0..request.up_to {
            if cancelled() {
                return Err(CompileError::Cancelled);
            }
            progress(
                "count",
                &format!("{i}"),
                Some(f64::from(i) / f64::from(request.up_to)),
            );
        }
        Ok(CountReport {
            counted: request.up_to,
        })
    }

    #[test]
    fn convention_operations_become_work() {
        let seen = Mutex::new(Vec::new());
        let work = convention_work("count", json!({ "upTo": 3 }), run_count).unwrap();
        let result = run(work, &|p| seen.lock().unwrap().push(p), &|| false).unwrap();
        assert_eq!(result, json!({ "counted": 3 }));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[2].stage.as_deref(), Some("count"));
        let refused = convention_work("count", json!({ "upTo": 3, "x": 1 }), run_count);
        assert!(
            refused
                .err()
                .unwrap()
                .message
                .starts_with("Invalid count request: unknown field `x`")
        );
        let work = convention_work("count", json!({ "upTo": 3 }), run_count).unwrap();
        assert_eq!(run(work, &quiet, &|| true).unwrap_err().kind, "cancelled");
    }

    #[test]
    fn capabilities_list_every_kind() {
        let capabilities = capabilities();
        assert_eq!(capabilities["abiVersion"], 1);
        assert_eq!(capabilities["protocolVersion"], 1);
        assert_eq!(capabilities["tileFormats"], json!(["mvt", "mlt"]));
        assert_eq!(capabilities["outputFormats"], json!(["pmtiles", "mbtiles"]));
        let kinds = capabilities["jobKinds"].as_array().unwrap();
        assert!(kinds.contains(&json!("compile_basemap")));
        assert!(kinds.contains(&json!("capabilities")));
    }
}
