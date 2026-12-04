//! The benchmark harness's entry point (`benchmarks/compiler-parity/`): a
//! compile with Planetiler's command-line shape, writing
//! `OUTPUT_DIR/basemap.pmtiles` and the result as
//! `OUTPUT_DIR/compile-result.json`:
//!
//! ```sh
//! cargo run --release --example compile_omt -- INPUT.pbf OUTPUT_DIR SOURCES_DIR \
//!   --bounds W S E N [--min-zoom 0] [--max-zoom 14] [--threads 4]
//! ```
//!
//! Apps call `compile_basemap` directly, as `compile_basemap.rs` shows.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use osm_tile_compiler::{Area, BasemapRequest, CompileBounds, ZoomRange, compile_basemap};
use std::path::PathBuf;

const USAGE: &str = "usage: compile_omt INPUT.pbf OUTPUT_DIR SOURCES_DIR --bounds W S E N \
                     [--min-zoom 0] [--max-zoom 14] [--threads 4]";

fn main() -> Result<(), String> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [input, output, sources, ..] = &args[..] else {
        return Err(USAGE.into());
    };
    let mut bounds = None;
    let (mut min_zoom, mut max_zoom, mut threads) = (0u8, 14u8, 4usize);
    let mut i = 3;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--bounds" => {
                let v = args
                    .get(i + 1..i + 5)
                    .ok_or("--bounds needs W S E N")?
                    .iter()
                    .map(|s| s.parse::<f64>().map_err(|e| format!("--bounds: {e}")))
                    .collect::<Result<Vec<_>, _>>()?;
                // CompileBounds::new takes north, south, east, west.
                bounds = Some(CompileBounds::new(v[3], v[1], v[2], v[0]));
                i += 5;
            }
            "--min-zoom" | "--max-zoom" | "--threads" => {
                let value = args.get(i + 1).ok_or(format!("{flag} needs a value"))?;
                let error = |e: std::num::ParseIntError| format!("{flag}: {e}");
                match flag {
                    "--min-zoom" => min_zoom = value.parse().map_err(error)?,
                    "--max-zoom" => max_zoom = value.parse().map_err(error)?,
                    _ => threads = value.parse().map_err(error)?,
                }
                i += 2;
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    let output = PathBuf::from(output);
    std::fs::create_dir_all(&output)
        .map_err(|e| format!("Failed to create {}: {e}", output.display()))?;
    let mut request = BasemapRequest::new(
        input,
        output.join("basemap.pmtiles"),
        sources,
        output.join("temp"),
    );
    request.area = Area::bounds(bounds.ok_or("--bounds is required")?);
    request.zoom = ZoomRange::new(min_zoom, max_zoom).map_err(|e| e.to_string())?;
    request.threads = threads;
    let result = compile_basemap(&request, |_| {}, || false)
        .map_err(|e| e.to_string())?
        .result;
    let json = serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?;
    std::fs::write(output.join("compile-result.json"), &json)
        .map_err(|e| format!("Failed to write compile-result.json: {e}"))?;
    println!("{json}");
    Ok(())
}
