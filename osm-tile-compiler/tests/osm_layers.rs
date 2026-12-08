//! `osm_layers` and `osm_tag_census` on `fixtures/monaco.osm.pbf`: the
//! GeoPackage is one GDAL reads (checked with `ogrinfo` when it is
//! installed), the counts are GDAL's OSM driver's for the same filters, an
//! area keeps what intersects it, and a cancel leaves nothing behind.
use osm_tile_compiler::{
    CompileBounds, CompileError, OsmGeometry, OsmLayersRequest, OsmTagCensusRequest,
    run_osm_layers, run_osm_tag_census,
};
use rusqlite::Connection;
use std::cell::Cell;
use std::path::{Path, PathBuf};

const MONACO: &str = "../fixtures/monaco.osm.pbf";

fn layer_counts(path: &Path) -> Vec<(String, i64)> {
    let db = Connection::open(path).unwrap();
    let mut tables = db
        .prepare("SELECT table_name FROM gpkg_contents WHERE data_type = 'features' ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    tables.retain(|t| !t.is_empty());
    tables
        .into_iter()
        .map(|table| {
            let count = db
                .query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| {
                    r.get(0)
                })
                .unwrap();
            (table, count)
        })
        .collect()
}

fn run(request: &OsmLayersRequest) -> osm_tile_compiler::OsmLayersReport {
    run_osm_layers(request, &mut |_, _, _| {}, &|| false).unwrap()
}

fn ogrinfo() -> Option<PathBuf> {
    let output = std::process::Command::new("which")
        .arg("ogrinfo")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[test]
fn writes_filtered_layers_as_a_geopackage_gdal_reads() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("monaco.gpkg");
    let mut request = OsmLayersRequest::new(MONACO, &output);
    request.filters = vec!["building".into(), "highway".into()];
    request.routes = vec!["bus".into(), "hiking".into()];
    request.tags = vec!["name".into(), "highway".into(), "building".into()];
    request.all_tags = Some(true);
    let report = run(&request);
    let counts = layer_counts(&output);
    let names: Vec<&str> = counts.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["points", "lines", "polygons", "routes"]);
    for (layer, count) in &counts {
        let reported = report.layers.iter().find(|l| &l.name == layer).unwrap();
        assert_eq!(reported.features as i64, *count, "{layer}");
    }
    let db = Connection::open(&output).unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("PRAGMA application_id"), 0x4750_4B47);
    assert_eq!(count("PRAGMA user_version"), 10300);
    // What GDAL's OSM driver writes for the same filters (GDAL 3.8.4):
    // `ogr2ogr ... lines -where "highway is not null"` and
    // `... multipolygons -where "building is not null"`.
    assert_eq!(
        count("SELECT count(*) FROM lines WHERE highway IS NOT NULL"),
        2361
    );
    assert_eq!(
        count("SELECT count(*) FROM polygons WHERE building IS NOT NULL"),
        1207
    );
    // Every feature matches a filter, and its JSON holds its column tags.
    assert_eq!(
        count("SELECT count(*) FROM polygons WHERE building IS NULL AND highway IS NULL"),
        0
    );
    assert_eq!(
        count("SELECT count(*) FROM lines WHERE json_extract(tags, '$.highway') IS NOT highway"),
        0
    );
    assert!(count("SELECT count(*) FROM polygons WHERE osm_type = 'relation'") > 0);
    assert!(count("SELECT count(*) FROM points WHERE osm_type = 'node'") > 0);
    let routes = count("SELECT count(*) FROM routes");
    assert!(routes > 10, "{routes} routes");
    assert_eq!(
        count(
            "SELECT count(*) FROM routes WHERE json_extract(tags, '$.route') NOT IN ('bus', 'hiking')"
        ),
        0
    );
    // The spatial index covers every feature.
    for (layer, rows) in &counts {
        assert_eq!(
            count(&format!("SELECT count(*) FROM rtree_{layer}_geom")),
            *rows
        );
        let check: String = db
            .query_row(
                &format!("SELECT rtreecheck('rtree_{layer}_geom')"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(check, "ok", "{layer}");
    }
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    drop(db);
    let Some(ogrinfo) = ogrinfo() else {
        eprintln!("ogrinfo is not installed; skipped the GDAL check");
        return;
    };
    let out = std::process::Command::new(ogrinfo)
        .args(["-so", "-al"])
        .arg(&output)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("ERROR") && !stderr.contains("Warning"),
        "{stderr}"
    );
    for (layer, rows) in &counts {
        assert!(stdout.contains(&format!("Layer name: {layer}")), "{stdout}");
        assert!(
            stdout.contains(&format!("Feature Count: {rows}")),
            "{stdout}"
        );
    }
    assert!(stdout.contains("Geometry: Multi Polygon"), "{stdout}");
}

#[test]
fn an_area_keeps_whole_objects_that_intersect_it() {
    let dir = tempfile::tempdir().unwrap();
    let whole = dir.path().join("whole.gpkg");
    let part = dir.path().join("part.gpkg");
    let mut request = OsmLayersRequest::new(MONACO, &whole);
    request.filters = vec!["highway".into()];
    request.geometry = Some(vec![OsmGeometry::Line, OsmGeometry::Point]);
    let all = run(&request);
    request.output = part.clone();
    let (west, south, east, north) = (7.415, 43.730, 7.425, 43.740);
    request.bounds = Some(CompileBounds::new(north, south, east, west));
    let some = run(&request);
    let lines = |report: &osm_tile_compiler::OsmLayersReport| {
        report
            .layers
            .iter()
            .find(|l| l.name == "lines")
            .unwrap()
            .features
    };
    assert!(
        lines(&some) > 100 && lines(&some) < lines(&all) / 2,
        "{} of {}",
        lines(&some),
        lines(&all)
    );
    let db = Connection::open(&part).unwrap();
    // Kept whole: some lines reach out of the box, but every one reaches in.
    let (min_x, max_x): (f64, f64) = db
        .query_row(
            "SELECT min(minx), max(maxx) FROM rtree_lines_geom",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(min_x < west && max_x > east, "{min_x} {max_x}");
    let outside: i64 = db
        .query_row(
            "SELECT count(*) FROM rtree_lines_geom WHERE maxx < ?1 OR minx > ?2 OR maxy < ?3 OR miny > ?4",
            [west - 1e-6, east + 1e-6, south - 1e-6, north + 1e-6],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(outside, 0);
    let points_outside: i64 = db
        .query_row(
            "SELECT count(*) FROM rtree_points_geom WHERE minx < ?1 OR maxx > ?2 OR miny < ?3 OR maxy > ?4",
            [west - 1e-6, east + 1e-6, south - 1e-6, north + 1e-6],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(points_outside, 0);
    // The same box as a polygon keeps the same.
    let polygon = dir.path().join("box.geojson");
    std::fs::write(
        &polygon,
        format!(
            r#"{{"type":"Polygon","coordinates":[[[{west},{south}],[{east},{south}],[{east},{north}],[{west},{north}],[{west},{south}]]]}}"#
        ),
    )
    .unwrap();
    request.bounds = None;
    request.polygon = Some(polygon);
    request.output = dir.path().join("polygon.gpkg");
    assert_eq!(run(&request).layers, some.layers);
}

#[test]
fn writes_geojson() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("shelters.geojson");
    let mut request = OsmLayersRequest::new(MONACO, &output);
    request.filters = vec!["amenity=bench|drinking_water,!name".into()];
    request.tags = vec!["amenity".into()];
    let report = run(&request);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
    let features = json["features"].as_array().unwrap();
    let total: u64 = report.layers.iter().map(|l| l.features).sum();
    assert_eq!(features.len() as u64, total);
    assert!(total > 10);
    for feature in features {
        let amenity = feature["properties"]["amenity"].as_str().unwrap();
        assert!(amenity == "bench" || amenity == "drinking_water");
        assert!(feature["properties"].get("tags").is_none());
    }
}

#[test]
fn a_cancel_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("cancelled.gpkg");
    let mut request = OsmLayersRequest::new(MONACO, &output);
    request.temp_dir = Some(dir.path().to_path_buf());
    for stage in ["index", "ways", "relations"] {
        let stop = Cell::new(false);
        let result = run_osm_layers(
            &request,
            &mut |at, _, _| {
                if at == stage {
                    stop.set(true);
                }
            },
            &|| stop.get(),
        );
        assert!(
            matches!(result, Err(CompileError::Cancelled)),
            "{stage}: {result:?}"
        );
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(left.is_empty(), "{stage}: {left:?}");
    }
    // An existing output is refused before anything is read, and kept.
    std::fs::write(&output, b"keep").unwrap();
    let result = run_osm_layers(&request, &mut |_, _, _| {}, &|| false);
    assert!(matches!(result, Err(CompileError::InvalidRequest(_))));
    assert_eq!(std::fs::read(&output).unwrap(), b"keep");
}

#[test]
fn requests_read_as_the_worker_sends_them() {
    let request: OsmLayersRequest = serde_json::from_value(serde_json::json!({
        "input": "a.osm.pbf",
        "output": "b.gpkg",
        "filters": ["highway", "amenity=shelter|hut,access!=private"],
        "bounds": {"west": 7.4, "south": 43.7, "east": 7.5, "north": 43.8},
        "geometry": ["line", "polygon"],
        "routes": ["hiking"],
        "tags": ["name"],
        "allTags": true,
        "threads": 2,
        "overwrite": true
    }))
    .unwrap();
    assert_eq!(request.filters.len(), 2);
    assert_eq!(
        request.geometry,
        Some(vec![OsmGeometry::Line, OsmGeometry::Polygon])
    );
    assert!(
        serde_json::from_value::<OsmLayersRequest>(serde_json::json!({
            "input": "a", "output": "b", "bogus": 1
        }))
        .is_err()
    );
    let census: OsmTagCensusRequest = serde_json::from_value(serde_json::json!({
        "input": "a.osm.pbf", "key": "highway", "top": 5
    }))
    .unwrap();
    assert_eq!(census.top, Some(5));
    // A bad filter is the request's fault.
    let mut bad = OsmLayersRequest::new(MONACO, "x.gpkg");
    bad.filters = vec!["highway=".into()];
    assert!(matches!(
        run_osm_layers(&bad, &mut |_, _, _| {}, &|| false),
        Err(CompileError::InvalidRequest(_))
    ));
}

#[test]
fn counts_tags_in_the_extract_and_an_area() {
    let census = run_osm_tag_census(
        &OsmTagCensusRequest::new(MONACO),
        &mut |_, _, _| {},
        &|| false,
    )
    .unwrap();
    assert!(census.nodes > 1000 && census.ways > 4000 && census.relations > 100);
    let building = census.keys.iter().find(|k| k.key == "building").unwrap();
    // The 1207 building polygons, and building ways that are not closed.
    assert!(building.ways + building.relations >= 1207);
    assert_eq!(
        building.count,
        building.nodes + building.ways + building.relations
    );
    assert!(building.values.len() <= 20);
    assert_eq!(building.values[0].value, "yes");
    let mut sorted = census.keys.iter().map(|k| k.count).collect::<Vec<_>>();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        sorted,
        census.keys.iter().map(|k| k.count).collect::<Vec<_>>()
    );

    let mut request = OsmTagCensusRequest::new(MONACO);
    request.key = Some("highway".into());
    let highway = run_osm_tag_census(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert_eq!(highway.keys.len(), 1);
    let key = &highway.keys[0];
    assert_eq!(key.values.len() as u64, key.distinct_values);
    assert_eq!(key.values.iter().map(|v| v.count).sum::<u64>(), key.count);

    request.key = None;
    request.top = Some(3);
    request.bounds = Some(CompileBounds::new(43.740, 43.730, 7.425, 7.415));
    let area = run_osm_tag_census(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(
        area.ways > 100 && area.ways < census.ways / 2,
        "{} of {}",
        area.ways,
        census.ways
    );
    assert!(area.nodes < census.nodes && area.relations < census.relations);
    assert!(area.relations > 0);
    assert!(area.keys.iter().all(|k| k.values.len() <= 3));
}

#[test]
fn the_commands_print_their_reports() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("roads.gpkg");
    let run = |args: &[&std::ffi::OsStr]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_osm-tile-compiler"))
            .args(args)
            .output()
            .unwrap()
    };
    let result = run(&[
        "osm-layers".as_ref(),
        MONACO.as_ref(),
        "--output".as_ref(),
        output.as_os_str(),
        "--filter".as_ref(),
        "highway=primary|secondary".as_ref(),
        "--geometry".as_ref(),
        "line".as_ref(),
        "--tags".as_ref(),
        "highway,name".as_ref(),
        "--json".as_ref(),
    ]);
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["format"], "gpkg");
    assert_eq!(report["layers"][0]["name"], "lines");
    assert!(report["layers"][0]["features"].as_u64().unwrap() > 100);
    // Columns only: no tags column unless asked for.
    let db = Connection::open(&output).unwrap();
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('lines')")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        columns,
        ["fid", "geom", "osm_id", "osm_type", "highway", "name"]
    );
    // An existing output is a failure, a bad filter a usage error.
    let again = run(&[
        "osm-layers".as_ref(),
        MONACO.as_ref(),
        "-o".as_ref(),
        output.as_os_str(),
    ]);
    assert_eq!(again.status.code(), Some(1));
    let bad = run(&[
        "osm-layers".as_ref(),
        MONACO.as_ref(),
        "-o".as_ref(),
        "x.gpkg".as_ref(),
        "--filter".as_ref(),
        "a=".as_ref(),
    ]);
    assert_eq!(bad.status.code(), Some(2));
    let tags = run(&[
        "osm-tags".as_ref(),
        MONACO.as_ref(),
        "--key".as_ref(),
        "highway".as_ref(),
        "--json".as_ref(),
    ]);
    assert!(tags.status.success(), "{tags:?}");
    let census: serde_json::Value = serde_json::from_slice(&tags.stdout).unwrap();
    assert_eq!(census["keys"][0]["key"], "highway");
}

#[test]
fn a_geopackage_records_its_source_and_originals_for_edits() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("monaco.gpkg");
    let mut request = OsmLayersRequest::new(MONACO, &output);
    request.filters = vec!["highway".into(), "building".into()];
    request.tags = vec!["name".into()];
    let report = run(&request);
    let db = Connection::open(&output).unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    let features: u64 = report.layers.iter().map(|l| l.features).sum();
    assert_eq!(count("SELECT count(*) FROM otc_original") as u64, features);
    for layer in ["points", "lines", "polygons"] {
        assert_eq!(
            count(&format!(
                "SELECT count(*) FROM \"{layer}\" f JOIN otc_original o ON o.layer = '{layer}' \
                 AND o.osm_type = f.osm_type AND o.osm_id = f.osm_id"
            )),
            count(&format!("SELECT count(*) FROM \"{layer}\"")),
            "{layer}"
        );
    }
    // Ways carry their node ids, one list per line, as many as vertices.
    assert_eq!(
        count("SELECT count(*) FROM otc_original WHERE osm_type = 'way' AND node_refs IS NULL"),
        0
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM otc_original WHERE osm_type != 'way' AND node_refs IS NOT NULL"
        ),
        0
    );
    let (refs, geom): (String, Vec<u8>) = db
        .query_row(
            "SELECT node_refs, geom FROM otc_original WHERE layer = 'lines' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let refs: Vec<Vec<i64>> = serde_json::from_str(&refs).unwrap();
    assert_eq!(refs.len(), 1);
    // A little-endian WKB line string, with one point per node.
    assert_eq!(&geom[..5], &[1, 2, 0, 0, 0]);
    assert_eq!(
        u32::from_le_bytes(geom[5..9].try_into().unwrap()) as usize,
        refs[0].len()
    );
    // All tags, though the layer has only a name column.
    assert_eq!(
        count(
            "SELECT count(*) FROM otc_original WHERE layer = 'lines' \
             AND json_extract(tags, '$.highway') IS NULL"
        ),
        0
    );
    let source = |key: &str| -> Option<String> {
        db.query_row("SELECT value FROM otc_source WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(
        source("extract").unwrap(),
        std::fs::canonicalize(MONACO).unwrap().display().to_string()
    );
    assert_eq!(
        source("extract_size").unwrap(),
        std::fs::metadata(MONACO).unwrap().len().to_string()
    );
    assert_eq!(source("filters").unwrap(), r#"["highway","building"]"#);
    assert_eq!(source("bounds"), None);
    assert_eq!(source("otc_version").unwrap(), "1");
    assert!(source("written_at").unwrap().ends_with('Z'));
    // otc_source is registered as an attribute table, otc_original not at
    // all, so GDAL lists the layers and otc_source only.
    assert_eq!(
        count("SELECT count(*) FROM gpkg_contents WHERE table_name = 'otc_original'"),
        0
    );
    assert_eq!(
        count("SELECT count(*) FROM gpkg_contents WHERE data_type = 'attributes'"),
        1
    );
    if let Some(ogrinfo) = ogrinfo() {
        let listing = std::process::Command::new(ogrinfo)
            .arg("-q")
            .arg(&output)
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(
            listing.contains("lines") && listing.contains("otc_source"),
            "{listing}"
        );
        assert!(!listing.contains("otc_original"), "{listing}");
    }
    // GeoJSON has neither.
    let geojson = dir.path().join("monaco.geojson");
    let mut request = OsmLayersRequest::new(MONACO, &geojson);
    request.filters = vec!["amenity=bench".into()];
    run(&request);
    let text = std::fs::read_to_string(&geojson).unwrap();
    assert!(!text.contains("otc_"));
}
