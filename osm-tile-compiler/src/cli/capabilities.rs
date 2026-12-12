//! `capabilities [--json]`: what this build runs, for hosts such as the QGIS
//! plugin that drive it through the worker and hide what it lacks.
use super::Command;
use super::args::{option, print_json};
use std::ffi::OsString;

pub(super) fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut json = false;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag) => return Err(format!("unknown capabilities option '{flag}'")),
            None => {
                return Err(format!(
                    "unexpected argument '{}': capabilities takes no arguments",
                    arg.to_string_lossy()
                ));
            }
        }
    }
    Ok(Command::Capabilities { json })
}

/// Prints [`osm_tile_compiler::jobs::capabilities`], as JSON or as lines.
pub(super) fn run(json: bool) -> Result<(), String> {
    let capabilities = osm_tile_compiler::jobs::capabilities();
    if json {
        return print_json(&capabilities);
    }
    let list = |key: &str| {
        capabilities[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    println!(
        "{} {}",
        super::NAME,
        capabilities["version"].as_str().unwrap_or("")
    );
    println!("Worker protocol: {}", capabilities["protocolVersion"]);
    println!("C ABI: {}", capabilities["abiVersion"]);
    println!("Job kinds: {}", list("jobKinds"));
    println!("Tile formats: {}", list("tileFormats"));
    println!("Schemas: {} (or a YAML schema file)", list("schemas"));
    println!("Output formats: {}", list("outputFormats"));
    Ok(())
}
