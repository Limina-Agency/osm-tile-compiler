//! Progress on stderr.
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// Progress on stderr. On a terminal, transient updates (download counters)
/// rewrite one line; elsewhere they are printed at most every five seconds.
pub(super) struct Status {
    terminal: bool,
    transient: bool,
    last: Instant,
}

impl Status {
    pub(super) fn new() -> Self {
        Self {
            terminal: std::io::stderr().is_terminal(),
            transient: false,
            last: Instant::now(),
        }
    }

    pub(super) fn line(&mut self, text: &str) {
        if self.transient {
            eprint!("\r\x1b[K");
            self.transient = false;
        }
        eprintln!("{text}");
        self.last = Instant::now();
    }

    pub(super) fn update(&mut self, text: &str) {
        if self.terminal {
            eprint!("\r\x1b[K{text}");
            let _ = std::io::stderr().flush();
            self.transient = true;
        } else if self.last.elapsed() >= Duration::from_secs(5) {
            self.line(text);
        }
    }
}

pub(super) fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

/// Prints the stage profile and writes it as JSON to `path`.
pub(super) fn write_profile(
    status: &mut Status,
    path: Option<&Path>,
    profile: Option<osm_tile_compiler::stage_profile::Report>,
) -> Result<(), String> {
    let (Some(path), Some(profile)) = (path, profile) else {
        return Ok(());
    };
    for line in profile.table().lines() {
        status.line(line);
    }
    let json = serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?;
    std::fs::write(path, json + "\n")
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    status.line(&format!("Wrote the stage profile to {}", path.display()));
    Ok(())
}
