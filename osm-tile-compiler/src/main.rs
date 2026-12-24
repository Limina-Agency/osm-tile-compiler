#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// On Linux, mimalloc commits its arenas eagerly (the OS overcommits) and
/// then purges freed pages by resetting them, which leaves them counted as
/// resident until the system needs the memory. Committing on demand lets a
/// purge decommit, so freed memory leaves the RSS. The option only affects
/// arenas reserved after it is set, so it is set before main, ahead of the
/// first allocation.
#[cfg(all(feature = "mimalloc", any(target_os = "linux", target_os = "android")))]
#[used]
#[unsafe(link_section = ".init_array")]
static TUNE_ALLOCATOR: extern "C" fn() = {
    extern "C" fn tune() {
        /// `mi_option_arena_eager_commit` in mimalloc.h.
        const ARENA_EAGER_COMMIT: libmimalloc_sys::mi_option_t = 4;
        // SAFETY: setting an option has no preconditions.
        unsafe { libmimalloc_sys::mi_option_set(ARENA_EAGER_COMMIT, 0) };
    }
    tune
};

mod cli;
mod completions;
mod interrupt;
mod worker_request;
use osm_tile_compiler::jobs::{self, JobError, PROTOCOL_VERSION, Progress};
use osm_tile_compiler::{CompileError, CompileStage, compile_basemap};
use serde_json::json;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A job's progress events are written at most this often, but each new
/// stage at once.
const JOB_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Raised when the host closes stdin: the compile stops and cleans up.
static CANCELLED: AtomicBool = AtomicBool::new(false);

fn emit(event: serde_json::Value) -> Result<(), String> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer(&mut output, &event)
        .map_err(|error| format!("Failed to encode compiler event: {error}"))?;
    output
        .write_all(b"\n")
        .map_err(|error| format!("Failed to write compiler event: {error}"))?;
    output
        .flush()
        .map_err(|error| format!("Failed to flush compiler event: {error}"))
}

fn progress(message: &str, percent: Option<f64>) {
    let _ = emit(json!({
        "protocolVersion": PROTOCOL_VERSION, "event": "progress",
        "stage": message, "percent": percent, "message": message,
    }));
}

/// Why the worker stopped: the error event's `message` and `errorKind`
/// (one of [`CompileError::kind`]'s identifiers, or `internal`), and for an
/// envelope, the job's kind and the stage it failed in.
struct WorkerError {
    kind: &'static str,
    message: String,
    /// Whether the request was an envelope, whose error event also carries
    /// `kind` and `stage`.
    envelope: bool,
    /// The envelope's kind, once it is known.
    job: Option<&'static str>,
    stage: Option<&'static str>,
}

impl WorkerError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: "invalid_request",
            message: message.into(),
            envelope: false,
            job: None,
            stage: None,
        }
    }

    fn job(job: Option<&'static str>, error: JobError) -> Self {
        Self {
            kind: error.kind,
            message: error.message,
            envelope: true,
            job,
            stage: error.stage,
        }
    }
}

impl From<String> for WorkerError {
    fn from(message: String) -> Self {
        Self {
            kind: "failed",
            message,
            envelope: false,
            job: None,
            stage: None,
        }
    }
}

impl From<CompileError> for WorkerError {
    fn from(error: CompileError) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string(),
            envelope: false,
            job: None,
            stage: None,
        }
    }
}

fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed) || interrupt::requested()
}

/// Runs the job an envelope asks for: progress events while it runs, then
/// one `result` event, or the error.
fn run_job(text: &str) -> Result<(), WorkerError> {
    // A request refused before it runs still names its kind, when known.
    let named = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|envelope| {
            let kind = envelope.get("kind")?.as_str()?.to_string();
            jobs::KINDS.iter().copied().find(|known| *known == kind)
        });
    let (kind, work) = jobs::parse(text).map_err(|e| WorkerError::job(named, e))?;
    // The last event's stage and when it was written.
    let last: Mutex<Option<(Option<String>, Instant)>> = Mutex::new(None);
    let report = |progress: Progress| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        let stage = progress.stage.as_deref().map(str::to_string);
        if let Some((last_stage, at)) = &*last
            && *last_stage == stage
            && at.elapsed() < JOB_PROGRESS_INTERVAL
        {
            return;
        }
        let _ = emit(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "event": "progress",
            "kind": kind,
            "stage": stage,
            "message": progress.message,
            "fraction": progress.fraction,
            "overall": progress.overall,
        }));
        *last = Some((stage, Instant::now()));
    };
    let result =
        jobs::run(work, &report, &cancelled).map_err(|e| WorkerError::job(Some(kind), e))?;
    emit(json!({
        "protocolVersion": PROTOCOL_VERSION,
        "event": "result",
        "kind": kind,
        "result": result,
    }))?;
    Ok(())
}

fn run() -> Result<(), WorkerError> {
    // Ctrl-C, SIGTERM or SIGHUP cancel the compile like closing stdin does.
    let _cooperating = interrupt::cooperate();
    const USAGE: &str = "usage: osm-tile-compiler [--parent-stdin] --request <request.json>";
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().map(|arg| arg.as_os_str()) == Some(std::ffi::OsStr::new("--parent-stdin")) {
        args.next();
        // The native host holds stdin open for the lifetime of this job. EOF
        // also ends the worker if the host crashes or is force-quit: the
        // compile is cancelled, which removes its partial outputs, and the
        // process exits anyway if that takes too long.
        std::thread::spawn(|| {
            let mut byte = [0_u8; 1];
            while let Ok(count) = io::stdin().read(&mut byte) {
                if count == 0 {
                    break;
                }
            }
            CANCELLED.store(true, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(10));
            std::process::exit(130);
        });
    }
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--request")) {
        return Err(WorkerError::invalid(USAGE));
    }
    let Some(request_path) = args.next().map(PathBuf::from) else {
        return Err(WorkerError::invalid(USAGE));
    };
    if args.next().is_some() {
        return Err(WorkerError::invalid(USAGE));
    }
    let bytes = worker_request::read_bytes(&request_path).map_err(WorkerError::invalid)?;
    if worker_request::is_envelope(&bytes) {
        let text = String::from_utf8(bytes)
            .map_err(|_| WorkerError::invalid("The request envelope is not UTF-8"))?;
        return run_job(&text);
    }
    let (compile, manifest_path) =
        worker_request::parse(&bytes, &request_path).map_err(WorkerError::invalid)?;
    // Each stage is reported once, as before; downloads also with their
    // fraction.
    let mut last = None;
    let output = compile_basemap(
        &compile,
        |report| {
            let downloading = report.stage == CompileStage::FetchSources;
            if last.as_ref() != Some(&report.message) {
                progress(&report.message, report.fraction.filter(|_| downloading));
                last = Some(report.message.clone());
            } else if downloading && report.fraction.is_some() {
                progress(&report.message, report.fraction);
            }
        },
        cancelled,
    )?;
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&output.manifest()).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Failed to write compiler manifest: {e}"))?;
    emit(json!({
        "protocolVersion": PROTOCOL_VERSION,
        "event": "complete",
        "tilesWritten": output.result.tiles,
        "featuresEmitted": output.result.profile_features,
    }))?;
    Ok(())
}

/// Lets the process open as many files as a compile's final merge reads at
/// once: macOS starts programs with 256, which the merge would otherwise keep
/// to, with larger sort buffers. A limit already higher stays.
#[cfg(unix)]
fn raise_file_limit() {
    const FILES: libc::rlim_t = 1024;
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
    // SAFETY: `limit` is an rlimit the call fills, read once it succeeded.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) != 0 {
            return;
        }
        let mut limit = limit.assume_init();
        if limit.rlim_cur < FILES {
            limit.rlim_cur = FILES.min(limit.rlim_max);
            // Refused, the merge reads fewer runs at once.
            libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit);
        }
    }
}

fn main() {
    #[cfg(unix)]
    raise_file_limit();
    // The desktop app's worker protocol owns any invocation that starts with
    // its flags; everything else is the command line.
    let worker = std::env::args_os().nth(1).is_some_and(|arg| {
        let arg = arg.to_string_lossy();
        arg.starts_with("--request") || arg.starts_with("--parent-stdin")
    });
    interrupt::install();
    if !worker {
        std::process::exit(cli::main(std::env::args_os().skip(1).collect()));
    }
    // A panic that reaches here would otherwise end the worker without the
    // error event its host waits for; the panic hook still prints the location.
    let result = std::panic::catch_unwind(run).unwrap_or_else(|payload| {
        let message = osm_tile_compiler::panic_message(&*payload);
        Err(format!("The compiler crashed: {message}").into())
    });
    if let Err(WorkerError {
        kind,
        message,
        envelope,
        job,
        stage,
    }) = result
    {
        let mut event = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "event": "error",
            "message": message,
            "errorKind": kind,
        });
        // An envelope's error also names its kind, once known, and stage.
        if envelope {
            event["kind"] = json!(job);
            event["stage"] = json!(stage);
        }
        let _ = emit(event);
        std::process::exit(if cancelled() {
            interrupt::EXIT_STATUS
        } else {
            1
        });
    }
}
