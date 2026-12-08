//! `append-layers`: data layers added to a compiled Monaco basemap without
//! recompiling it. The tiles the new features reach hold the basemap's
//! layers as they were and the new layer as `data-tiles` tiles it; tiles the
//! basemap lacked are created, every other tile is copied byte for byte,
//! and the metadata lists the new layer. Also MLT and MBTiles archives, a
//! merge into an existing layer, and the requests it refuses.

use osm_tile_compiler::{
    AppendDataLayer, AppendLayersReport, AppendLayersRequest, BasemapRequest,
    CompileDataLayersRequest, CompileError, DataInput, DataLayer, TileFormat, archive,
    compile_basemap, run_append_layers, run_compile_data_layers,
};
#[allow(dead_code)]
mod common;
#[path = "../src/mlt/decode.rs"]
#[allow(dead_code)]
mod decode;
#[path = "common/mvt.rs"]
mod mvt;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// What a field team found: points (one far outside Monaco, where the
/// basemap has no tiles) and a polygon.
const FIELD: &str = r#"{"type": "FeatureCollection", "features": [
  {"type": "Feature", "id": 1, "properties": {"status": "blocked", "team": "A1"},
   "geometry": {"type": "Point", "coordinates": [7.4246, 43.7384]}},
  {"type": "Feature", "id": 2, "properties": {"status": "open", "team": "A1", "checked": true},
   "geometry": {"type": "Point", "coordinates": [7.4199, 43.7311]}},
  {"type": "Feature", "id": 3, "properties": {"status": "searched", "team": "B2", "hours": 2.5},
   "geometry": {"type": "Polygon", "coordinates": [[[7.415, 43.735], [7.43, 43.735], [7.43, 43.745], [7.415, 43.745], [7.415, 43.735]],
     [[7.42, 43.738], [7.42, 43.742], [7.425, 43.742], [7.425, 43.738], [7.42, 43.738]]]}},
  {"type": "Feature", "id": 4, "properties": {"status": "base camp", "team": "HQ"},
   "geometry": {"type": "Point", "coordinates": [7.62, 43.81]}}
]}"#;

/// One point to merge into `poi`.
const KIOSK: &str = r#"{"type": "Feature", "id": 9, "properties": {"name": "Field kiosk", "class": "shop"},
  "geometry": {"type": "Point", "coordinates": [7.4246, 43.7384]}}"#;

type Layers = BTreeMap<String, Vec<String>>;

/// Every tile's stored bytes, by (z, x, y).
fn stored_tiles(path: &Path) -> BTreeMap<(u8, u32, u32), Vec<u8>> {
    let mut reader = archive::ArchiveReader::open(path).unwrap();
    let mut tiles = BTreeMap::new();
    reader
        .visit_entries(|reader, entry| {
            let stored = reader.tile(&entry)?;
            for id in entry.tile_id..entry.tile_id + u64::from(entry.run_length) {
                let coord = pmtiles::TileCoord::from(pmtiles::TileId::new(id).unwrap());
                tiles.insert((coord.z(), coord.x(), coord.y()), stored.clone());
            }
            Ok(())
        })
        .unwrap();
    tiles
}

fn gunzip(stored: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(stored)
        .read_to_end(&mut raw)
        .unwrap();
    raw
}

fn decode_tile(stored: &[u8], format: TileFormat) -> Layers {
    let raw = gunzip(stored);
    match format {
        TileFormat::Mvt => mvt::decode_tile(&raw)
            .into_iter()
            .map(|(layer, features)| {
                let features = features
                    .into_iter()
                    .map(|f| format!("{} {}", f.attributes, f.geometry))
                    .collect();
                (layer, features)
            })
            .collect(),
        _ => decode::decode(&raw)
            .unwrap()
            .into_iter()
            .map(|layer| {
                let features = layer
                    .features
                    .iter()
                    .map(|f| format!("{:?} {:?}", f.properties, f.geometry))
                    .collect();
                (layer.name, features)
            })
            .collect(),
    }
}

/// The names of the layers of a tile, in tile order.
fn layer_order(stored: &[u8]) -> Vec<String> {
    mvt::decode_tile(&gunzip(stored))
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

fn metadata(path: &Path) -> serde_json::Value {
    let text = archive::ArchiveReader::open(path)
        .unwrap()
        .metadata()
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn basemap(dir: &Path) -> PathBuf {
    let sources = dir.join("sources");
    common::synthetic_sources(&sources);
    let output = dir.join("monaco.pmtiles");
    let mut request =
        BasemapRequest::new(common::monaco_pbf(), &output, &sources, dir.join("temp"));
    request.threads = 2;
    compile_basemap(&request, |_| {}, || false).unwrap();
    output
}

fn field_layer(dir: &Path) -> DataLayer {
    let path = dir.join("field.geojson");
    std::fs::write(&path, FIELD).unwrap();
    let mut layer = DataLayer::new("field", DataInput::new(path));
    layer.attribution = Some("Field team".into());
    layer
}

fn append(request: &AppendLayersRequest) -> Result<AppendLayersReport, CompileError> {
    let mut stages = Vec::new();
    let report = run_append_layers(
        request,
        &mut |stage, _, _| stages.push(stage.to_owned()),
        &|| false,
    )?;
    assert!(stages.contains(&"read_data_layers".to_owned()));
    assert!(stages.contains(&"write_tiles".to_owned()));
    Ok(report)
}

#[test]
fn layers_append_to_a_compiled_basemap() {
    let dir = tempfile::tempdir().unwrap();
    let base = basemap(dir.path());
    let output = dir.path().join("field.pmtiles");
    let field = field_layer(dir.path());
    let request =
        AppendLayersRequest::new(&base, vec![AppendDataLayer::new(field.clone())], &output);
    let report = append(&request).unwrap();
    assert_eq!(report.layers, ["field"]);
    assert!(report.merged_layers.is_empty());
    assert_eq!(report.data_layers[0].read.features, 4);
    assert_eq!((report.min_zoom, report.max_zoom), (0, 14));
    assert!(report.tiles_changed > 0 && report.tiles_created > 0 && report.tiles_copied > 0);
    assert_eq!(
        report.tiles,
        report.tiles_changed + report.tiles_created + report.tiles_copied
    );
    // The base camp lies outside the basemap's bounds, which grow.
    assert!(report.bounds.east >= 7.62 && report.bounds.north >= 43.81);
    assert!(report.warnings.iter().any(|w| w.contains("bounds")));

    let inspected = archive::inspect(&output).unwrap();
    assert_eq!(inspected.problem_count, 0, "{:?}", inspected.problems);
    let base_inspected = archive::inspect(&base).unwrap();
    assert_eq!(inspected.zooms, base_inspected.zooms);
    assert_eq!(inspected.center, base_inspected.center);

    // Metadata: the basemap's, with the new layer, its file and credit.
    let before = metadata(&base);
    let after = metadata(&output);
    let ids = |m: &serde_json::Value| {
        m["vector_layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut expected = ids(&before);
    expected.push("field".into());
    assert_eq!(ids(&after), expected);
    let field_entry = after["vector_layers"].as_array().unwrap().last().unwrap();
    assert_eq!(
        field_entry["fields"],
        serde_json::json!({"checked": "Boolean", "hours": "Number", "status": "String", "team": "String"})
    );
    assert_eq!(
        (
            field_entry["minzoom"].clone(),
            field_entry["maxzoom"].clone()
        ),
        (0.into(), 14.into())
    );
    assert_eq!(after["data_layers"][0]["file"], "field.geojson");
    assert_eq!(after["data_layers"][0]["features"], 4);
    let attribution = after["attribution"].as_str().unwrap();
    assert!(attribution.starts_with(before["attribution"].as_str().unwrap()));
    assert!(attribution.ends_with(" Field team"));
    for key in ["name", "version", "planetiler_openmaptiles_profile_commit"] {
        assert_eq!(after[key], before[key], "{key}");
    }

    // Tiles: untouched ones byte for byte; changed ones keep every basemap
    // layer's features and add `field` last; created ones hold only it.
    let old = stored_tiles(&base);
    let new = stored_tiles(&output);
    assert!(old.keys().all(|key| new.contains_key(key)));
    let (mut same, mut changed, mut created) = (0, 0, 0);
    for (key, bytes) in &new {
        match old.get(key) {
            Some(before) if before == bytes => same += 1,
            Some(before) => {
                changed += 1;
                let mut layers = decode_tile(bytes, TileFormat::Mvt);
                let field = layers
                    .remove("field")
                    .expect("a changed tile has the new layer");
                assert!(!field.is_empty());
                assert_eq!(layers, decode_tile(before, TileFormat::Mvt), "{key:?}");
                let mut order = layer_order(before);
                order.push("field".into());
                assert_eq!(layer_order(bytes), order, "{key:?}");
            }
            None => {
                created += 1;
                assert_eq!(layer_order(bytes), ["field"], "{key:?}");
            }
        }
    }
    assert_eq!(same, report.tiles_copied);
    assert_eq!(changed, report.tiles_changed);
    assert_eq!(created, report.tiles_created);

    // The new layer is tiled as data-tiles tiles it.
    let overlay = dir.path().join("overlay.pmtiles");
    let mut tiles_request = CompileDataLayersRequest::new(vec![field], &overlay);
    tiles_request.min_zoom = Some(0);
    tiles_request.max_zoom = Some(14);
    run_compile_data_layers(&tiles_request, &mut |_, _, _| {}, &|| false).unwrap();
    let overlay_tiles = stored_tiles(&overlay);
    assert_eq!(
        overlay_tiles.len() as u64,
        report.tiles_changed + report.tiles_created
    );
    for (key, bytes) in &overlay_tiles {
        let expected = decode_tile(bytes, TileFormat::Mvt);
        let appended = decode_tile(&new[key], TileFormat::Mvt);
        assert_eq!(appended["field"], expected["field"], "{key:?}");
    }
    let z14 = new
        .iter()
        .filter(|((z, _, _), _)| *z == 14)
        .flat_map(|(_, bytes)| {
            decode_tile(bytes, TileFormat::Mvt)
                .remove("field")
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    for text in [
        "blocked",
        "searched",
        "base camp",
        "hours=2.5",
        "checked=true",
    ] {
        assert!(z14.iter().any(|f| f.contains(text)), "{text}: {z14:#?}");
    }

    // Appending again to the result: the name is taken now.
    let again = AppendLayersRequest::new(
        &output,
        vec![AppendDataLayer::new(field_layer(dir.path()))],
        dir.path().join("again.pmtiles"),
    );
    let error = append(&again).unwrap_err().to_string();
    assert!(error.contains("already has a layer field"), "{error}");
    assert!(!dir.path().join("again.pmtiles").exists());

    // A merge into the basemap's `poi`: its zoom-14 tile gains the kiosk.
    let kiosk = dir.path().join("kiosk.geojson");
    std::fs::write(&kiosk, KIOSK).unwrap();
    let poi = DataLayer::new("poi", DataInput::new(&kiosk)).zooms(14, 14);
    let refused = AppendLayersRequest::new(
        &base,
        vec![AppendDataLayer::new(poi.clone())],
        dir.path().join("poi.pmtiles"),
    );
    assert!(append(&refused).unwrap_err().to_string().contains("merge"));
    let merged_path = dir.path().join("poi.pmtiles");
    let merged = AppendLayersRequest::new(&base, vec![AppendDataLayer::merging(poi)], &merged_path);
    let report = append(&merged).unwrap();
    assert_eq!(report.merged_layers, ["poi"]);
    assert_eq!(report.tiles_created, 0);
    let after = stored_tiles(&merged_path);
    let mut kiosks = 0;
    for (key, bytes) in &after {
        let layers = decode_tile(bytes, TileFormat::Mvt);
        let before = decode_tile(&old[key], TileFormat::Mvt);
        assert_eq!(layer_order(bytes), layer_order(&old[key]), "{key:?}");
        let poi = layers.get("poi").cloned().unwrap_or_default();
        let old_poi = before.get("poi").cloned().unwrap_or_default();
        if poi.len() != old_poi.len() {
            assert_eq!(key.0, 14);
            assert_eq!(poi.len(), old_poi.len() + 1);
            assert_eq!(
                poi[..old_poi.len()],
                old_poi[..],
                "the old features stay first"
            );
            assert!(poi.last().unwrap().contains("Field kiosk"));
            kiosks += 1;
        } else {
            assert_eq!(layers, before, "{key:?}");
        }
    }
    assert!(kiosks >= 1);
    let merged_metadata = metadata(&merged_path);
    let poi_fields = &merged_metadata["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == "poi")
        .unwrap()["fields"];
    assert!(poi_fields.get("class").is_some() && poi_fields.get("subclass").is_some());
}

#[test]
fn mlt_and_mbtiles_archives_take_layers_too() {
    let dir = tempfile::tempdir().unwrap();
    let field = field_layer(dir.path());
    let districts_path = dir.path().join("districts.geojson");
    std::fs::write(
        &districts_path,
        r#"{"type": "Feature", "properties": {"name": "Monaco"}, "geometry": {"type": "Polygon",
          "coordinates": [[[7.40, 43.72], [7.44, 43.72], [7.44, 43.76], [7.40, 43.76], [7.40, 43.72]]]}}"#,
    )
    .unwrap();
    let districts = DataLayer::new("districts", DataInput::new(&districts_path));
    for (base_name, format, out_name) in [
        ("base-mlt.pmtiles", TileFormat::Mlt, "out-mlt.pmtiles"),
        ("base.mbtiles", TileFormat::Mvt, "out.mbtiles"),
        ("base2.mbtiles", TileFormat::Mvt, "out-from-mbtiles.pmtiles"),
    ] {
        let base = dir.path().join(base_name);
        let mut request = CompileDataLayersRequest::new(vec![districts.clone()], &base);
        request.tile_format = format;
        request.min_zoom = Some(8);
        request.max_zoom = Some(13);
        run_compile_data_layers(&request, &mut |_, _, _| {}, &|| false).unwrap();
        let output = dir.path().join(out_name);
        let mut request =
            AppendLayersRequest::new(&base, vec![AppendDataLayer::new(field.clone())], &output);
        request.min_zoom = Some(10);
        let report = append(&request).unwrap();
        assert_eq!(report.tile_format, format);
        assert_eq!((report.min_zoom, report.max_zoom), (10, 13));
        assert!(report.tiles_changed > 0, "{out_name}");
        // Zooms 8 and 9 are left as they were.
        if out_name.ends_with(".pmtiles") {
            let inspected = archive::inspect(&output).unwrap();
            assert_eq!(inspected.problem_count, 0, "{:?}", inspected.problems);
            assert_eq!(inspected.zooms, [8, 13]);
            let tiles = stored_tiles(&output);
            let mut with_field = 0;
            for ((z, _, _), bytes) in &tiles {
                let layers = decode_tile(bytes, format);
                if *z < 10 {
                    assert!(!layers.contains_key("field"));
                    assert!(layers.contains_key("districts"));
                }
                with_field += usize::from(layers.contains_key("field"));
            }
            assert!(with_field > 0);
        } else {
            let db = rusqlite::Connection::open(&output).unwrap();
            let format: String = db
                .query_row(
                    "SELECT value FROM metadata WHERE name = 'format'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(format, "pbf");
            let json: String = db
                .query_row("SELECT value FROM metadata WHERE name = 'json'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            let json: serde_json::Value = serde_json::from_str(&json).unwrap();
            let ids = json["vector_layers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            assert_eq!(ids, ["districts", "field"]);
            let count: i64 = db
                .query_row("SELECT count(*) FROM tiles", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count as u64, report.tiles);
        }
    }
}

#[test]
fn bad_requests_leave_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let field = field_layer(dir.path());
    let base = dir.path().join("base.pmtiles");
    let mut request = CompileDataLayersRequest::new(vec![field.clone()], &base);
    request.min_zoom = Some(10);
    request.max_zoom = Some(12);
    run_compile_data_layers(&request, &mut |_, _, _| {}, &|| false).unwrap();
    let other = DataLayer::new("other", field.source.clone());
    let output = dir.path().join("out.pmtiles");
    let invalid = |request: AppendLayersRequest| {
        let error = run_append_layers(&request, &mut |_, _, _| {}, &|| false).unwrap_err();
        assert_eq!(error.kind(), "invalid_request", "{error}");
        assert!(!output.exists());
        error.to_string()
    };
    // The output may not be the archive, under any spelling.
    let same = AppendLayersRequest::new(
        &base,
        vec![AppendDataLayer::new(other.clone())],
        dir.path().join(".").join("base.pmtiles"),
    );
    assert!(invalid(same).contains("not the archive"));
    // Zooms beyond the archive's.
    let mut zooms =
        AppendLayersRequest::new(&base, vec![AppendDataLayer::new(other.clone())], &output);
    zooms.max_zoom = Some(14);
    assert!(invalid(zooms).contains("within the archive's zooms"));
    // A raster archive.
    let raster = dir.path().join("raster.mbtiles");
    {
        let db = rusqlite::Connection::open(&raster).unwrap();
        db.execute_batch(
            "CREATE TABLE metadata (name TEXT, value TEXT);
             INSERT INTO metadata VALUES ('format', 'png');
             CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);",
        )
        .unwrap();
    }
    let png = AppendLayersRequest::new(&raster, vec![AppendDataLayer::new(other.clone())], &output);
    assert!(invalid(png).contains("only vector tiles"));
    // Cancelled: no output.
    let request = AppendLayersRequest::new(&base, vec![AppendDataLayer::new(other)], &output);
    let error = run_append_layers(&request, &mut |_, _, _| {}, &|| true).unwrap_err();
    assert!(matches!(error, CompileError::Cancelled), "{error}");
    assert!(!output.exists());
    let leftovers = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("partial"))
        .count();
    assert_eq!(leftovers, 0);
}
