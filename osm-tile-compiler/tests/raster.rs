//! The raster commands: `dem` on a small Cloud Optimized GeoTIFF in the
//! Polish national grid (EPSG:2180, made with GDAL), `inspect` and `verify`
//! on the archive it writes, `contours` on it, `style` with relief, and
//! `reproject` on coordinates, a vector file and that raster.
#![cfg(feature = "raster")]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

#[test]
fn contours_write_a_vector_archive() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("contours.pmtiles");
    let output = output.to_str().unwrap();
    let result = run(&[
        "contours",
        &fixture(),
        "-o",
        output,
        "--interval",
        "10:50",
        "--min-zoom",
        "10",
        "--max-zoom",
        "12",
        "--json",
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        (report["min_zoom"].as_u64(), report["max_zoom"].as_u64()),
        (Some(10), Some(12))
    );
    assert!(report["lines"].as_u64().unwrap() > 0, "{report}");

    let inspect = run(&["inspect", output]);
    let text = stdout(&inspect);
    assert!(text.contains("mvt tiles (gzip)"), "{text}");
    assert!(text.contains("layers: contour"), "{text}");
    assert!(text.contains("No problems found."), "{text}");
    assert!(!text.contains("OSM data"), "{text}");
    assert!(run(&["verify", output]).status.success());

    for (args, message) in [
        (&["contours", "-o", "x.pmtiles"][..], "at least one source"),
        (&["contours", "a.tif"], "needs an output archive"),
        (
            &[
                "contours",
                "a.tif",
                "-o",
                "x.pmtiles",
                "--interval",
                "50:10",
            ],
            "MINOR:MAJOR",
        ),
        (
            &["contours", "a.tif", "-o", "x.pmtiles", "--min-zoom", "15"],
            "above --max-zoom",
        ),
        (
            &["contours", "a.tif", "-o", "x.pmtiles", "--wat"],
            "unknown contours option",
        ),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

#[test]
fn style_adds_relief() {
    let style = stdout(&run(&[
        "style",
        "basemap.pmtiles",
        "--terrain",
        "terrain.pmtiles",
        "--dem-encoding",
        "mapbox",
        "--contours",
        "contours.pmtiles",
    ]));
    let style: serde_json::Value = serde_json::from_str(&style).unwrap();
    assert_eq!(style["sources"]["relief-dem"]["encoding"], "mapbox");
    assert_eq!(
        style["sources"]["relief-contours"]["url"],
        "pmtiles://contours.pmtiles"
    );
    assert_eq!(style["terrain"]["source"], "relief-terrain");
    let ids: Vec<&str> = style["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    for id in [
        "hillshade",
        "contour-minor",
        "contour-major",
        "contour-label",
    ] {
        assert!(ids.contains(&id), "{id}");
    }
    for (args, message) in [
        (
            &["style", "b.pmtiles", "--hillshade", "a", "--terrain", "b"][..],
            "one of --hillshade and --terrain",
        ),
        (
            &["style", "b.pmtiles", "--dem-encoding", "mapbox"],
            "needs --hillshade",
        ),
        (
            &["style", "b.pmtiles", "--contour-layer", "c"],
            "needs --contours",
        ),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn reproject_coordinates() {
    // gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32634: 426857.988 5427937.523
    let out = run(&[
        "reproject",
        "426857.988",
        "5427937.523",
        "--from",
        "EPSG:32634",
        "--to",
        "EPSG:4326",
    ]);
    assert_eq!(stdout(&out), "20.00000000 49.00000000\n");
    // Negative coordinates are not options.
    let out = run(&[
        "reproject",
        "-73.9857",
        "40.7484",
        "--from",
        "EPSG:4326",
        "--to",
        "EPSG:3857",
    ]);
    assert_eq!(stdout(&out), "-8236050.450 4975301.254\n");
    let out = run(&[
        "reproject",
        "-73.9857",
        "40.7484",
        "--from",
        "EPSG:4326",
        "--to",
        "tile:10",
    ]);
    assert_eq!(stdout(&out), "10/301/384\n");

    // CSV on stdin: the header passes through, the other fields stay.
    let mut child = Command::new(env!("CARGO_BIN_EXE_osm-tile-compiler"))
        .args([
            "reproject",
            "-",
            "--from",
            "EPSG:32634",
            "--to",
            "EPSG:4326",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"x,y,name\n426857.988,5427937.523,a\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(stdout(&out), "x,y,name\n20.00000000,49.00000000,a\n");
}

#[test]
fn reproject_a_vector_file() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("peak.geojson");
    std::fs::write(
        &input,
        r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Kasprowy"},"geometry":{"type":"Point","coordinates":[19.9817,49.2319]}}]}"#,
    )
    .unwrap();
    let output = dir.path().join("peak-2180.geojson");
    let out = run(&[
        "reproject",
        input.to_str().unwrap(),
        "--to",
        "EPSG:2180",
        "-o",
        output.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{out:?}");
    let geojson: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
    assert_eq!(
        geojson["crs"]["properties"]["name"],
        "urn:ogc:def:crs:EPSG::2180"
    );
    let feature = &geojson["features"][0];
    assert_eq!(feature["properties"]["name"], "Kasprowy");
    // ogr2ogr -t_srs EPSG:2180 gives 571448.110 152062.493.
    assert_eq!(
        feature["geometry"]["coordinates"],
        serde_json::json!([571448.11, 152062.493])
    );
}

#[test]
fn reproject_a_raster_to_the_tile_grid() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("mercator.tif");
    let out = run(&[
        "reproject",
        &fixture(),
        "-o",
        output.to_str().unwrap(),
        "--align",
        "web-mercator",
        "--json",
    ]);
    let report: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(report["crs"], "EPSG:3857");
    // 30 m pixels at 49.6°N are 46 m of Web Mercator: z12's 256 px tiles.
    assert_eq!(report["zoom"], 12);
    assert_eq!(report["width"].as_u64().unwrap() % 256, 0);
    // The result is a source like any other.
    let archive = dir.path().join("terrain.pmtiles");
    let out = run(&[
        "dem",
        output.to_str().unwrap(),
        "-o",
        archive.to_str().unwrap(),
        "--json",
    ]);
    let report: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(report["max_zoom"], 11);
}

#[test]
fn reproject_usage_errors() {
    for (args, message) in [
        (
            &["reproject", "1", "2", "--to", "EPSG:3857"][..],
            "needs --from",
        ),
        (
            &[
                "reproject",
                "1",
                "2",
                "3",
                "--from",
                "EPSG:4326",
                "--to",
                "EPSG:3857",
            ],
            "in pairs",
        ),
        (
            &["reproject", "1", "2", "--from", "EPSG:4326"],
            "needs --to",
        ),
        (
            &["reproject", "a.tif", "--to", "EPSG:3857"],
            "needs --output",
        ),
        (
            &["reproject", "a.tif", "-o", "b.tif", "--to", "tile:3"],
            "for points",
        ),
        (
            &["reproject", "a.geojson", "--to", "EPSG:3857"],
            "needs --output",
        ),
        (
            &[
                "reproject",
                "1",
                "2",
                "--from",
                "EPSG:4326",
                "--to",
                "tile:30",
            ],
            "zoom from 0 to 24",
        ),
        (
            &["reproject", "a.tif", "-o", "b.tif", "--align", "grid"],
            "pixels or web-mercator",
        ),
        (&["reproject", "x.docx", "--to", "EPSG:3857"], "cannot tell"),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

#[test]
fn sources_take_vertical_keys_and_seams_blend() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("terrain.pmtiles");
    let source = format!("{},vertical=ellipsoid,offset=-1.5,priority=3", fixture());
    let result = run(&[
        "dem",
        &source,
        &fixture(),
        "-o",
        output.to_str().unwrap(),
        "--blend",
        "60",
        "--max-zoom",
        "10",
        "--json",
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["blend"], 60.0);
    let first = &report["source_info"][0];
    assert_eq!(first["vertical_datum"], "ellipsoid");
    assert_eq!(first["vertical_offset"], -1.5);
    assert_eq!(first["priority"], 3);
    assert_eq!(first["geoid"], "EGM2008 (15' grid)");
    assert_eq!(report["source_info"][1]["vertical_datum"], "geoid");

    // The same keys on reproject's rasters, which still tell rasters from
    // vector files by the path before the keys.
    let tif = dir.path().join("mosaic.tif");
    let result = run(&[
        "reproject",
        &format!("{},offset=10", fixture()),
        "--output",
        tif.to_str().unwrap(),
        "--blend",
        "30",
        "--json",
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["source_info"][0]["vertical_offset"], 10.0);

    for (args, needle) in [
        (
            vec!["dem", "a.tif,vertical=sea", "-o", "x.pmtiles"],
            "vertical takes",
        ),
        (
            vec!["dem", "a.tif", "-o", "x.pmtiles", "--blend", "-5"],
            "--blend",
        ),
        (
            vec!["contours", "a.tif,offset=x", "-o", "x.pmtiles"],
            "offset takes",
        ),
    ] {
        let result = run(&args);
        assert!(!result.status.success());
        let text = String::from_utf8_lossy(&result.stderr);
        assert!(text.contains(needle), "{text}");
    }
}
