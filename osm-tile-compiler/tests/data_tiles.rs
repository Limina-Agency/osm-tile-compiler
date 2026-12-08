//! `data-tiles`: archives of data layers alone, from a GeoJSON file and a
//! GeoPackage, as PMTiles and MBTiles of MVT and MLT tiles. Each holds the
//! layers' features at their zooms with the attributes kept, `verify` finds
//! nothing wrong with it, and its metadata lists the layers and credits
//! only them.

use osm_tile_compiler::{
    CompileBounds, CompileDataLayersRequest, CompileError, DataInput, DataLayer, TileFormat,
    archive, run_compile_data_layers,
};
#[path = "../src/mlt/decode.rs"]
#[allow(dead_code)]
mod decode;
#[path = "common/mvt.rs"]
mod mvt;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Monaco's districts: a polygon with a hole, and a line.
const DISTRICTS: &str = r#"{"type": "FeatureCollection", "features": [
  {"type": "Feature", "id": 1, "properties": {"name": "Monte-Carlo", "population": 3500, "secret": "x"},
   "geometry": {"type": "Polygon", "coordinates": [[[7.415, 43.735], [7.43, 43.735], [7.43, 43.745], [7.415, 43.745], [7.415, 43.735]],
     [[7.42, 43.738], [7.42, 43.742], [7.425, 43.742], [7.425, 43.738], [7.42, 43.738]]]}},
  {"type": "Feature", "id": 3, "properties": {"name": "Boulevard"},
   "geometry": {"type": "LineString", "coordinates": [[7.41, 43.73], [7.43, 43.74]]}}
]}"#;

/// A GeoPackage of three points in WGS84, in the table `stops`.
fn write_geopackage(path: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE gpkg_spatial_ref_sys (srs_name TEXT, srs_id INTEGER PRIMARY KEY, \
         organization TEXT, organization_coordsys_id INTEGER, definition TEXT, description TEXT);
         INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, 'GEOGCS[\"WGS 84\"]', NULL);
         CREATE TABLE gpkg_contents (table_name TEXT PRIMARY KEY, data_type TEXT, identifier TEXT);
         CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT, \
         geometry_type_name TEXT, srs_id INTEGER, z INTEGER, m INTEGER);
         INSERT INTO gpkg_contents VALUES ('stops', 'features', 'stops');
         INSERT INTO gpkg_geometry_columns VALUES ('stops', 'geom', 'POINT', 4326, 0, 0);
         CREATE TABLE stops (fid INTEGER PRIMARY KEY, geom BLOB, name TEXT, lines INTEGER);",
    )
    .unwrap();
    for (fid, (lon, lat), name, lines) in [
        (1, (7.4199, 43.7311), "Place d'Armes", 4),
        (2, (7.4246, 43.7384), "Casino", 2),
        (3, (7.4300, 43.7400), "Larvotto", 1),
    ] {
        // GP, version 0, little-endian without an envelope, the srs id, then
        // a little-endian WKB point.
        let mut blob = vec![b'G', b'P', 0, 0b0000_0001];
        blob.extend(4326i32.to_le_bytes());
        blob.push(1);
        blob.extend(1u32.to_le_bytes());
        blob.extend(f64::to_le_bytes(lon));
        blob.extend(f64::to_le_bytes(lat));
        db.execute(
            "INSERT INTO stops (fid, geom, name, lines) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![fid, blob, name, lines],
        )
        .unwrap();
    }
}

fn layers(dir: &Path) -> Vec<DataLayer> {
    let districts = dir.join("districts.geojson");
    std::fs::write(&districts, DISTRICTS).unwrap();
    let stops = dir.join("stops.gpkg");
    if !stops.exists() {
        write_geopackage(&stops);
    }
    let mut districts = DataLayer::new("districts", DataInput::new(&districts));
    districts.exclude_attributes = vec!["secret".into()];
    districts.attribution = Some("© Monaco districts".into());
    let mut stops = DataLayer::new("stops", DataInput::new(&stops)).zooms(12, 14);
    stops
        .rename_attributes
        .insert("lines".into(), "routes".into());
    stops.attribution = Some("© Bus company".into());
    vec![districts, stops]
}

/// Every tile, decoded: (z, x, y) to layer to features as text.
type Tiles = BTreeMap<(u8, u32, u32), BTreeMap<String, Vec<String>>>;

fn decode_tile(tile: &[u8], format: TileFormat) -> BTreeMap<String, Vec<String>> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(tile)
        .read_to_end(&mut raw)
        .unwrap();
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

fn read_pmtiles(path: &Path, format: TileFormat) -> Tiles {
    let mut reader = archive::ArchiveReader::open(path).unwrap();
    let mut tiles = Tiles::new();
    reader
        .visit_entries(|reader, entry| {
            let layers = decode_tile(&reader.tile(&entry)?, format);
            for id in entry.tile_id..entry.tile_id + u64::from(entry.run_length) {
                let coord = pmtiles::TileCoord::from(pmtiles::TileId::new(id).unwrap());
                tiles.insert((coord.z(), coord.x(), coord.y()), layers.clone());
            }
            Ok(())
        })
        .unwrap();
    tiles
}

fn read_mbtiles(path: &Path, format: TileFormat) -> (Tiles, BTreeMap<String, String>) {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut tiles = Tiles::new();
    let mut statement = db
        .prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")
        .unwrap();
    let mut rows = statement.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let (z, x, row_number): (u8, u32, u32) = (
            row.get(0).unwrap(),
            row.get(1).unwrap(),
            row.get(2).unwrap(),
        );
        let data: Vec<u8> = row.get(3).unwrap();
        let y = (1u32 << z) - 1 - row_number;
        tiles.insert((z, x, y), decode_tile(&data, format));
    }
    let mut metadata = BTreeMap::new();
    let mut statement = db.prepare("SELECT name, value FROM metadata").unwrap();
    let mut rows = statement.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        metadata.insert(row.get(0).unwrap(), row.get(1).unwrap());
    }
    (tiles, metadata)
}

fn layer_at<'a>(tiles: &'a Tiles, layer: &str, z: u8) -> Vec<&'a String> {
    tiles
        .iter()
        .filter(|((zoom, _, _), _)| *zoom == z)
        .flat_map(|(_, layers)| layers.get(layer).into_iter().flatten())
        .collect()
}

fn compile(request: &CompileDataLayersRequest) -> osm_tile_compiler::CompileDataLayersReport {
    let mut stages = Vec::new();
    let report = run_compile_data_layers(
        request,
        &mut |stage, _, _| stages.push(stage.to_owned()),
        &|| false,
    )
    .unwrap();
    assert!(stages.contains(&"read_data_layers".to_owned()));
    assert!(stages.contains(&"write_tiles".to_owned()));
    report
}

#[test]
fn data_layers_tile_into_a_pmtiles_archive_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("data.pmtiles");
    let mut request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    request.min_zoom = Some(10);
    request.max_zoom = Some(14);
    let report = compile(&request);
    assert_eq!(report.layers, ["districts", "stops"]);
    assert_eq!(report.data_layers[0].read.features, 2);
    assert_eq!(report.data_layers[1].read.features, 3);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let inspected = archive::inspect(&output).unwrap();
    assert_eq!(inspected.problem_count, 0, "{:?}", inspected.problems);
    assert_eq!(inspected.tile_type, "mvt");
    assert_eq!(inspected.zooms, [10, 14]);
    let metadata = &inspected.metadata;
    assert_eq!(
        metadata["attribution"], "© Monaco districts © Bus company",
        "only the layers' credits"
    );
    assert_eq!(metadata["type"], "overlay");
    assert_eq!(metadata["format"], "pbf");
    let vector_layers = metadata["vector_layers"].as_array().unwrap();
    assert_eq!(vector_layers.len(), 2);
    assert_eq!(vector_layers[0]["id"], "districts");
    assert_eq!(vector_layers[0]["minzoom"], 10);
    assert_eq!(
        vector_layers[0]["fields"],
        serde_json::json!({"name": "String", "population": "Number"})
    );
    assert_eq!(vector_layers[1]["id"], "stops");
    assert_eq!(vector_layers[1]["minzoom"], 12);
    assert_eq!(
        vector_layers[1]["fields"],
        serde_json::json!({"name": "String", "routes": "Number"})
    );
    assert_eq!(metadata["data_layers"][1]["file"], "stops.gpkg");
    assert_eq!(metadata["data_layers"][1]["format"], "geopackage");

    let tiles = read_pmtiles(&output, TileFormat::Mvt);
    for z in 10..=14 {
        let districts = layer_at(&tiles, "districts", z);
        assert!(districts.iter().any(|f| f.contains("Monte-Carlo")), "z{z}");
        assert!(districts.iter().any(|f| f.contains("Boulevard")), "z{z}");
        assert!(districts.iter().all(|f| !f.contains("secret")), "z{z}");
        let stops = layer_at(&tiles, "stops", z);
        if z < 12 {
            assert!(stops.is_empty(), "stops start at zoom 12");
        } else {
            assert_eq!(
                stops
                    .iter()
                    .filter(|f| f.contains("routes") && !f.contains("lines"))
                    .count(),
                3,
                "z{z}: {stops:?}"
            );
        }
    }
    // The tiles stay within the data's extent, Monaco.
    assert!(
        tiles
            .keys()
            .filter(|(z, _, _)| *z == 14)
            .all(|&(_, x, y)| (8529..=8530).contains(&x) && (5973..=5974).contains(&y)),
        "{:?}",
        tiles.keys().collect::<Vec<_>>()
    );
}

#[test]
fn data_layers_tile_into_mbtiles_and_mlt() {
    let dir = tempfile::tempdir().unwrap();
    // MBTiles of MLT, within bounds that leave out the line's west end.
    let output = dir.path().join("data.mbtiles");
    let mut request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    request.tile_format = TileFormat::Mlt;
    request.max_zoom = Some(13);
    request.bounds = Some(CompileBounds::new(43.76, 43.735, 7.45, 7.42));
    request.name = Some("Monaco data".into());
    let report = compile(&request);
    assert_eq!(report.format, "mbtiles");
    assert_eq!(report.data_layers[1].read.features, 3, "read with a margin");
    let (tiles, metadata) = read_mbtiles(&output, TileFormat::Mlt);
    assert_eq!(metadata["format"], "mlt");
    assert_eq!(metadata["name"], "Monaco data");
    assert_eq!(metadata["minzoom"], "0");
    assert_eq!(metadata["maxzoom"], "13");
    let json: serde_json::Value = serde_json::from_str(&metadata["json"]).unwrap();
    assert_eq!(json["vector_layers"][1]["id"], "stops");
    // Under a pixel at zoom 0, the districts start at zoom 9 or so.
    assert!(layer_at(&tiles, "districts", 0).is_empty());
    assert_eq!(layer_at(&tiles, "districts", 10).len(), 2);
    assert!(
        layer_at(&tiles, "stops", 13)
            .iter()
            .any(|f| f.contains("Casino"))
    );
    assert_eq!(report.tiles, tiles.len() as u64);

    // PMTiles of MLT pass verify, which decodes every tile.
    let output = dir.path().join("data-mlt.pmtiles");
    let mut request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    request.tile_format = TileFormat::Mlt;
    compile(&request);
    let inspected = archive::inspect(&output).unwrap();
    assert_eq!(inspected.problem_count, 0, "{:?}", inspected.problems);
    assert_eq!(inspected.tile_type, "mlt");
    let mlt = read_pmtiles(&output, TileFormat::Mlt);
    assert_eq!(layer_at(&mlt, "stops", 14).len(), 3);
}

#[test]
fn data_tiles_refuse_bad_requests_and_leave_nothing_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("data.pmtiles");
    let run = |request: &CompileDataLayersRequest, cancel: bool| {
        run_compile_data_layers(request, &mut |_, _, _| {}, &|| cancel)
    };
    let refused = |request: &CompileDataLayersRequest| match run(request, false) {
        Err(CompileError::InvalidRequest(message)) => message,
        other => panic!("{other:?}"),
    };
    assert!(refused(&CompileDataLayersRequest::new(vec![], &output)).contains("at least one"));
    let mut request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    request.max_zoom = Some(20);
    assert!(refused(&request).contains("zoom"));
    let missing = DataLayer::new("x", DataInput::new(dir.path().join("missing.geojson")));
    assert!(refused(&CompileDataLayersRequest::new(vec![missing], &output)).contains("exist"));
    // Bounds without any of the features.
    let mut request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    request.bounds = Some(CompileBounds::new(10.0, 0.0, 10.0, 0.0));
    assert!(refused(&request).contains("no features"));

    let request = CompileDataLayersRequest::new(layers(dir.path()), &output);
    assert!(matches!(run(&request, true), Err(CompileError::Cancelled)));
    let left: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains("data.pmtiles"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // The request reads as the job dispatcher hands it over.
    let request: CompileDataLayersRequest = serde_json::from_value(serde_json::json!({
        "dataLayers": [{"layer": "districts", "source": {"path": "d.geojson"}, "minZoom": 3}],
        "output": "out.pmtiles",
        "tileFormat": "mlt",
        "maxZoom": 12,
        "bounds": {"north": 1.0, "south": 0.0, "east": 1.0, "west": 0.0},
    }))
    .unwrap();
    assert_eq!(request.tile_format, TileFormat::Mlt);
    assert_eq!(request.data_layers[0].min_zoom, Some(3));
    assert!(
        serde_json::from_value::<CompileDataLayersRequest>(serde_json::json!({
            "dataLayers": [], "output": "x.pmtiles", "unknown": 1
        }))
        .is_err()
    );
}
