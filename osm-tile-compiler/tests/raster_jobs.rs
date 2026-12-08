//! The raster job kinds through their convention functions: `dem`,
//! `contours` and `raster_mosaic` on the small EPSG:2180 fixture, with
//! source objects, progress and cancellation.
#![cfg(feature = "raster")]

use osm_tile_compiler::{
    CompileError, ContoursRequest, DemRequest, RasterMosaicRequest, run_contours, run_dem,
    run_raster_mosaic,
};
use serde_json::json;
use std::path::Path;

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pl1992-dem.tif")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn dem_job_reports_tiles_zooms_and_sources() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("terrain.pmtiles");
    let request: DemRequest = serde_json::from_value(json!({
        "sources": [{"path": fixture(), "verticalDatum": "ellipsoid", "verticalOffset": 0.5}],
        "output": output,
        "maxZoom": "auto",
        "encoding": "mapbox",
        "blend": 30,
        "cache": "64M",
        "geoid": "egm2008",
        "bounds": {"north": 50.0, "south": 49.0, "east": 21.0, "west": 19.0}
    }))
    .unwrap();
    let mut stages = Vec::new();
    let report = run_dem(
        &request,
        &mut |stage, _, _| stages.push(stage.to_string()),
        &|| false,
    )
    .unwrap();
    assert!(output.is_file());
    assert_eq!(report.max_zoom, 11);
    assert!(report.tiles >= 12, "{report:?}");
    assert!(stages.contains(&"open".to_string()), "{stages:?}");
    assert!(stages.contains(&"write".to_string()), "{stages:?}");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["encoding"], "mapbox");
    assert_eq!(json["precision"], "auto");
    assert_eq!(json["blend"], 30.0);
    let source = &json["sources"][0];
    assert_eq!(source["path"], fixture());
    assert_eq!(source["crs"], "EPSG:2180");
    assert_eq!(source["verticalDatum"], "ellipsoid");
    assert_eq!(source["verticalOffset"], 0.5);
    assert_eq!(source["geoid"], "EGM2008 (15' grid)");
    assert!(source["resolution"].as_f64().unwrap() > 20.0);
    assert!(json["bounds"]["north"].as_f64().unwrap() <= 50.0);
}

#[test]
fn contours_and_mosaic_jobs_run() {
    let dir = tempfile::tempdir().unwrap();
    let request: ContoursRequest = serde_json::from_value(json!({
        "sources": [fixture()],
        "output": dir.path().join("contours.pmtiles"),
        "minZoom": 11,
        "maxZoom": 12,
        "interval": "10:50"
    }))
    .unwrap();
    let report = run_contours(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(report.lines > 0 && report.tiles > 0, "{report:?}");
    assert_eq!(report.intervals.len(), 2);
    assert_eq!(report.layer, "contour");

    let output = dir.path().join("mosaic.tif");
    let request: RasterMosaicRequest = serde_json::from_value(json!({
        "sources": [fixture()],
        "output": output,
        "align": "web-mercator",
        "zoom": 11
    }))
    .unwrap();
    let report = run_raster_mosaic(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(output.is_file());
    assert_eq!(report.crs, "EPSG:3857");
    assert_eq!(report.zoom, Some(11));
    assert_eq!(report.sources.len(), 1);
    let json = serde_json::to_value(&report).unwrap();
    assert!(json["emptyBlocks"].is_u64() && json["blockSize"] == 256);
}

#[test]
fn cancelled_jobs_leave_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("terrain.pmtiles");
    let request: DemRequest = serde_json::from_value(json!({
        "sources": [fixture()], "output": output, "maxZoom": 14
    }))
    .unwrap();
    let error = run_dem(&request, &mut |_, _, _| {}, &|| true).unwrap_err();
    assert_eq!(error, CompileError::Cancelled);
    // Cancelled once the work is under way.
    let calls = std::cell::Cell::new(0);
    let error = run_dem(&request, &mut |_, _, _| {}, &|| {
        calls.set(calls.get() + 1);
        calls.get() > 1
    })
    .unwrap_err();
    assert_eq!(error, CompileError::Cancelled);
    let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");

    let missing: DemRequest = serde_json::from_value(json!({
        "sources": ["/nope/dem.tif"], "output": output
    }))
    .unwrap();
    let error = run_dem(&missing, &mut |_, _, _| {}, &|| false).unwrap_err();
    assert_eq!(error.kind(), "invalid_request");
    assert!(error.message().contains("no such file"), "{error}");
}
