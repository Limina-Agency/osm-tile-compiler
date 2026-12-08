use super::*;
use geo_types::{LineString, Point, Polygon, line_string, polygon};
use rusqlite::Connection;

fn layers() -> Vec<LayerSpec> {
    vec![
        LayerSpec::new(
            "points",
            GeometryType::Point,
            vec![
                Column::new("osm_id", ColumnType::Integer),
                Column::new("name", ColumnType::Text),
            ],
        ),
        LayerSpec::new(
            "areas",
            GeometryType::MultiPolygon,
            vec![
                Column::new("height", ColumnType::Real),
                Column::new("addr:street", ColumnType::Text),
                Column::new("ok", ColumnType::Boolean),
            ],
        ),
    ]
}

fn square() -> Polygon<f64> {
    polygon![(x: 7.0, y: 43.0), (x: 7.1, y: 43.0), (x: 7.1, y: 43.1), (x: 7.0, y: 43.1), (x: 7.0, y: 43.0)]
}

#[test]
fn writes_a_geopackage_readers_recognize() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.gpkg");
    let mut writer = VectorWriter::create(&path, None, &layers(), false).unwrap();
    writer
        .write(
            0,
            &Point::new(7.42, 43.73).into(),
            &[Value::Integer(42), Value::text("Café \"x\"")],
        )
        .unwrap();
    writer
        .write(
            1,
            &square().into(),
            &[Value::Real(12.5), Value::Null, Value::Boolean(true)],
        )
        .unwrap();
    // A polygon in a line layer is refused.
    assert!(
        writer
            .write(0, &square().into(), &[Value::Null, Value::Null])
            .is_err()
    );
    assert!(!path.exists(), "nothing at the output before finish");
    let report = writer.finish().unwrap();
    assert_eq!(
        report.features,
        vec![("points".to_string(), 1), ("areas".to_string(), 1)]
    );
    let db = Connection::open(&path).unwrap();
    let application_id: i64 = db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .unwrap();
    assert_eq!(application_id, 0x4750_4B47);
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 10300);
    let srs: i64 = db
        .query_row(
            "SELECT count(*) FROM gpkg_spatial_ref_sys WHERE srs_id IN (-1, 0, 4326)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(srs, 3);
    let (kind, min_x, max_y): (String, f64, f64) = db
        .query_row(
            "SELECT data_type, min_x, max_y FROM gpkg_contents WHERE table_name = 'areas'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((kind.as_str(), min_x, max_y), ("features", 7.0, 43.1));
    let geometry_type: String = db
        .query_row(
            "SELECT geometry_type_name FROM gpkg_geometry_columns WHERE table_name = 'areas'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(geometry_type, "MULTIPOLYGON");
    let (blob, street): (Vec<u8>, Option<String>) = db
        .query_row("SELECT geom, \"addr:street\" FROM areas", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(street, None);
    // GP, version 0, little endian with an XY envelope, srs 4326.
    assert_eq!(&blob[..4], &[b'G', b'P', 0, 0b011]);
    assert_eq!(i32::from_le_bytes(blob[4..8].try_into().unwrap()), 4326);
    let min_x = f64::from_le_bytes(blob[8..16].try_into().unwrap());
    assert_eq!(min_x, 7.0);
    // The promoted multipolygon's WKB: little endian, type 6, one part.
    assert_eq!(blob[40], 1);
    assert_eq!(u32::from_le_bytes(blob[41..45].try_into().unwrap()), 6);
    assert_eq!(u32::from_le_bytes(blob[45..49].try_into().unwrap()), 1);
    let name: String = db
        .query_row("SELECT name FROM points", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "Café \"x\"");
    let indexed: i64 = db
        .query_row(
            "SELECT count(*) FROM rtree_areas_geom WHERE minx <= 7.05 AND maxx >= 7.05",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 1);
    let triggers: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'rtree_points_geom_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(triggers, 6);
    let check: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
}

#[test]
fn writes_geojson_with_each_layers_properties() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.geojson");
    let mut writer = VectorWriter::create(&path, None, &layers(), false).unwrap();
    writer
        .write(
            0,
            &Point::new(7.5, 43.5).into(),
            &[Value::Integer(1), Value::Null],
        )
        .unwrap();
    // Clockwise in, counterclockwise out.
    let clockwise = Polygon::new(
        LineString::from(vec![
            (0.0, 0.0),
            (0.0, 1.0),
            (1.0, 1.0),
            (1.0, 0.0),
            (0.0, 0.0),
        ]),
        vec![],
    );
    writer
        .write(
            1,
            &clockwise.into(),
            &[
                Value::Real(f64::NAN),
                Value::text("a\nb"),
                Value::Boolean(false),
            ],
        )
        .unwrap();
    let line: Geometry<f64> = line_string![(x: 1.0, y: 2.0), (x: 3.0, y: 4.0)].into();
    assert!(
        writer
            .write(1, &line, &[Value::Null, Value::Null, Value::Null])
            .is_err()
    );
    writer.finish().unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let features = json["features"].as_array().unwrap();
    assert_eq!(features.len(), 2);
    assert_eq!(features[0]["properties"], serde_json::json!({"osm_id": 1}));
    assert_eq!(
        features[0]["geometry"]["coordinates"],
        serde_json::json!([7.5, 43.5])
    );
    assert_eq!(
        features[1]["properties"],
        serde_json::json!({"height": null, "addr:street": "a\nb", "ok": false})
    );
    assert_eq!(features[1]["geometry"]["type"], "MultiPolygon");
    assert_eq!(
        features[1]["geometry"]["coordinates"][0][0],
        serde_json::json!([[0, 0], [1, 0], [1, 1], [0, 1], [0, 0]])
    );
}

#[test]
fn an_unfinished_writer_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["out.gpkg", "out.geojson"] {
        let path = dir.path().join(name);
        let mut writer = VectorWriter::create(&path, None, &layers(), false).unwrap();
        writer
            .write(
                0,
                &Point::new(1.0, 2.0).into(),
                &[Value::Integer(1), Value::Null],
            )
            .unwrap();
        drop(writer);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{name}");
    }
}

#[test]
fn refuses_existing_outputs_and_bad_layers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.gpkg");
    std::fs::write(&path, b"x").unwrap();
    assert!(matches!(
        VectorWriter::create(&path, None, &layers(), false),
        Err(CompileError::InvalidRequest(_))
    ));
    let writer = VectorWriter::create(&path, None, &layers(), true).unwrap();
    writer.finish().unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 1);
    let bad = [LayerSpec::new(
        "x",
        GeometryType::Point,
        vec![Column::new("geom", ColumnType::Text)],
    )];
    assert!(VectorWriter::create(&dir.path().join("b.gpkg"), None, &bad, false).is_err());
    assert_eq!(
        VectorFormat::from_path(Path::new("a.GeoJSON")),
        VectorFormat::GeoJson
    );
    assert_eq!(
        VectorFormat::from_path(Path::new("a.gpkg")),
        VectorFormat::GeoPackage
    );
}

/// Leaves a sample GeoPackage for a manual `ogrinfo` check:
/// `OSM_LAYERS_SAMPLE=/tmp/x.gpkg cargo test sample_for_ogrinfo`.
#[test]
fn sample_for_ogrinfo() {
    let Some(path) = std::env::var_os("OSM_LAYERS_SAMPLE") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let mut writer = VectorWriter::create(&path, None, &layers(), true).unwrap();
    writer
        .write(
            0,
            &Point::new(7.42, 43.73).into(),
            &[Value::Integer(42), Value::text("x")],
        )
        .unwrap();
    writer
        .write(
            1,
            &square().into(),
            &[Value::Real(1.0), Value::Null, Value::Boolean(true)],
        )
        .unwrap();
    writer.finish().unwrap();
}
