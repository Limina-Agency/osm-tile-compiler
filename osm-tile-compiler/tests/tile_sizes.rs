//! `tile-sizes`: the GeoJSON grid of an archive's tiles, for PMTiles and
//! MBTiles of MVT and MLT tiles: one polygon per tile at its bounds, with
//! its stored bytes and each layer's features.

use osm_tile_compiler::{
    CompileDataLayersRequest, CompileError, DataInput, DataLayer, TileFormat, TileSizeGridRequest,
    run_compile_data_layers, run_tile_size_grid,
};
use std::path::{Path, PathBuf};

/// Points along a line across Monaco, in two layers.
fn archive(dir: &Path, file: &str, format: TileFormat) -> PathBuf {
    let points = (0..20)
        .map(|i| {
            let (lon, lat) = (7.41 + 0.001 * f64::from(i), 43.73 + 0.0005 * f64::from(i));
            format!(
                r#"{{"type":"Feature","properties":{{"n":{i}}},"geometry":{{"type":"Point","coordinates":[{lon},{lat}]}}}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let path = dir.join("points.geojson");
    std::fs::write(
        &path,
        format!(r#"{{"type":"FeatureCollection","features":[{points}]}}"#),
    )
    .unwrap();
    let output = dir.join(file);
    let mut request = CompileDataLayersRequest::new(
        vec![
            DataLayer::new("points", DataInput::new(&path)),
            DataLayer::new("late", DataInput::new(&path)).zooms(13, 14),
        ],
        &output,
    );
    request.tile_format = format;
    request.min_zoom = Some(10);
    run_compile_data_layers(&request, &mut |_, _, _| {}, &|| false).unwrap();
    output
}

fn grid(
    request: &TileSizeGridRequest,
) -> (osm_tile_compiler::TileSizeGridReport, serde_json::Value) {
    let report = run_tile_size_grid(request, &mut |_, _, _| {}, &|| false).unwrap();
    let text = std::fs::read_to_string(&request.output).unwrap();
    (report, serde_json::from_str(&text).unwrap())
}

#[test]
fn tile_sizes_list_every_tile_with_its_layers() {
    let dir = tempfile::tempdir().unwrap();
    for (file, format) in [
        ("mvt.pmtiles", TileFormat::Mvt),
        ("mlt.pmtiles", TileFormat::Mlt),
        ("mvt.mbtiles", TileFormat::Mvt),
        ("mlt.mbtiles", TileFormat::Mlt),
    ] {
        let path = archive(dir.path(), file, format);
        let output = dir.path().join(format!("{file}.geojson"));
        let (report, geojson) = grid(&TileSizeGridRequest::new(&path, &output));
        assert_eq!(report.tile_type, format.id(), "{file}");
        assert_eq!(report.layers, ["points", "late"], "{file}");
        let features = geojson["features"].as_array().unwrap();
        assert_eq!(features.len() as u64, report.tiles, "{file}");
        assert_eq!(
            report.zooms.iter().map(|z| z.zoom).collect::<Vec<_>>(),
            (10..=14).collect::<Vec<u8>>(),
            "{file}"
        );
        let mut points = [0u64; 15];
        let mut late = [0u64; 15];
        for feature in features {
            let p = &feature["properties"];
            let z = p["z"].as_u64().unwrap() as usize;
            assert!(p["bytes"].as_u64().unwrap() > 0);
            assert!(p["raw_bytes"].as_u64().unwrap() > 0);
            assert_eq!(
                p["features"].as_u64().unwrap(),
                p["points_features"].as_u64().unwrap() + p["late_features"].as_u64().unwrap()
            );
            assert!(p["points_bytes"].as_u64().unwrap() > 0);
            points[z] += p["points_features"].as_u64().unwrap();
            late[z] += p["late_features"].as_u64().unwrap();
            // The polygon is the tile's square.
            let ring = feature["geometry"]["coordinates"][0].as_array().unwrap();
            assert_eq!(ring.len(), 5);
            assert_eq!(ring[0], ring[4]);
            let (x, y) = (p["x"].as_u64().unwrap(), p["y"].as_u64().unwrap());
            let west = x as f64 / f64::from(1u32 << z) * 360.0 - 180.0;
            assert!((ring[0][0].as_f64().unwrap() - west).abs() < 1e-6);
            assert_eq!(p["tile"], format!("{z}/{x}/{y}"));
            let _ = y;
        }
        // Each point is in one tile per zoom (none lies within a buffer of
        // a tile edge at these zooms, or it would be counted twice).
        for z in 10..=14 {
            assert!(points[z] >= 20, "{file} z{z}: {}", points[z]);
            assert_eq!(late[z] > 0, z >= 13, "{file} z{z}");
        }
    }
}

#[test]
fn tile_sizes_take_zooms_and_stop_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(dir.path(), "a.pmtiles", TileFormat::Mvt);
    let output = dir.path().join("grid.geojson");
    let mut request = TileSizeGridRequest::new(&path, &output);
    request.zooms = vec![12, 14];
    let (report, geojson) = grid(&request);
    assert_eq!(
        report.zooms.iter().map(|z| z.zoom).collect::<Vec<_>>(),
        [12, 14]
    );
    assert!(
        geojson["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| [12, 14].contains(&f["properties"]["z"].as_u64().unwrap()))
    );

    std::fs::remove_file(&output).unwrap();
    let request = TileSizeGridRequest::new(&path, &output);
    // The callback is asked at the end at the latest.
    let cancelled = run_tile_size_grid(&request, &mut |_, _, _| {}, &|| true);
    assert!(matches!(cancelled, Err(CompileError::Cancelled)));
    let left = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("grid")
        })
        .count();
    assert_eq!(left, 0, "no grid, no partial file");

    let missing = TileSizeGridRequest::new(dir.path().join("missing.pmtiles"), &output);
    assert!(matches!(
        run_tile_size_grid(&missing, &mut |_, _, _| {}, &|| false),
        Err(CompileError::InvalidRequest(_))
    ));
    let request: TileSizeGridRequest = serde_json::from_value(serde_json::json!({
        "archive": "a.pmtiles", "output": "g.geojson", "zooms": [3]
    }))
    .unwrap();
    assert_eq!(request.zooms, [3]);
}
