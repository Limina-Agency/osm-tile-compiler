//! The `dem` command on a small Cloud Optimized GeoTIFF in the Polish
//! national grid (EPSG:2180, made with GDAL), and `inspect` and `verify` on
//! the archive it writes.
#![cfg(feature = "raster")]

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_osm-tile-compiler"))
        .args(args)
        .output()
        .unwrap()
}

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pl1992-dem.tif")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn dem_writes_an_archive_that_inspect_and_verify_read() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("terrain.pmtiles");
    let output = output.to_str().unwrap();
    let result = run(&[
        "dem",
        &fixture(),
        "-o",
        output,
        "--json",
        "--name",
        "Test DEM",
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    // 30 m pixels at 49.6°N are 46 m of Web Mercator: z11's 512 px tiles
    // (38 m) are the first as fine.
    assert_eq!(report["max_zoom"], 11);
    assert_eq!(report["encoding"], "terrarium");
    assert_eq!(report["format"], "png");
    assert_eq!(report["sources"], 1);
    assert!(report["tiles"].as_u64().unwrap() >= 12);

    let inspect = run(&["inspect", output]);
    assert!(inspect.status.success(), "{inspect:?}");
    let text = String::from_utf8_lossy(&inspect.stdout);
    assert!(text.contains("png tiles"), "{text}");
    assert!(
        text.contains("Metadata: Test DEM; raster, terrarium heights, 512 px tiles"),
        "{text}"
    );
    assert!(text.contains("No problems found."), "{text}");
    assert!(!text.contains("OSM data"), "{text}");
    let verify = run(&["verify", output]);
    assert!(verify.status.success(), "{verify:?}");

    // MBTiles from the extension, WebP and Terrain-RGB on request.
    let mbtiles = dir.path().join("terrain.mbtiles");
    let result = run(&[
        "dem",
        &fixture(),
        "-o",
        mbtiles.to_str().unwrap(),
        "--format",
        "webp",
        "--encoding",
        "mapbox",
        "--max-zoom",
        "10",
        "--json",
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["archive"], "mbtiles");
    assert_eq!(report["max_zoom"], 10);
}

#[test]
fn dem_usage_errors() {
    for (args, message) in [
        (&["dem", "-o", "x.pmtiles"][..], "at least one source"),
        (&["dem", "a.tif"], "needs an output archive"),
        (
            &["dem", "a.tif", "-o", "x.pmtiles", "--encoding", "rgb"],
            "terrarium or mapbox",
        ),
        (
            &["dem", "a.tif", "-o", "x.pmtiles", "--tile-size", "300"],
            "256 or 512",
        ),
        (
            &[
                "dem",
                "a.tif",
                "-o",
                "x.pmtiles",
                "--min-zoom",
                "9",
                "--max-zoom",
                "4",
            ],
            "above --max-zoom",
        ),
        (
            &[
                "dem",
                "a.tif",
                "-o",
                "x.pmtiles",
                "--bounds",
                "20",
                "49",
                "19",
                "50",
            ],
            "antimeridian",
        ),
        (
            &["dem", "a.tif", "-o", "x.pmtiles", "--wat"],
            "unknown dem option",
        ),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
    let output = run(&["dem", "missing.tif", "-o", "never.pmtiles"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!Path::new("never.pmtiles").exists());
}
