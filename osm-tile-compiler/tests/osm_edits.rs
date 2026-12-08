//! `osm_edits` on `fixtures/monaco.osm.pbf`: layers extracted with
//! `osm_layers`, edited as QGIS would (tags, a field tag, a moved point, a
//! reshaped way, new features, deletes, a relation's tags) in one file and
//! a conflicting second file, then applied. The edited PBF holds the
//! changes, the change files are as documented, and a compile of the edited
//! PBF draws the new and changed features and not the deleted one.
use geo_types::{Coord, Geometry, LineString, MultiPolygon, Point, Polygon};
use osm_tile_compiler::{
    Area, BasemapRequest, CompileBounds, CompileError, LOCAL_ID_BASE, LayerSelection,
    OsmEditsReport, OsmEditsRequest, OsmLayersRequest, ZoomRange, archive, compile_basemap,
    run_osm_edits, run_osm_layers,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "common/mvt.rs"]
mod mvt;

/// A GeoPackage geometry blob: the header without an envelope, then WKB.
fn blob(geometry: &Geometry<f64>) -> Vec<u8> {
    let mut out = vec![b'G', b'P', 0, 1];
    out.extend_from_slice(&4326i32.to_le_bytes());
    osm_tile_compiler::vector_out::to_wkb(geometry, &mut out);
    out
}

/// The coordinates of a little-endian WKB point or line string.
fn wkb_coords(wkb: &[u8]) -> Vec<Coord<f64>> {
    let u32_at = |at: usize| u32::from_le_bytes(wkb[at..at + 4].try_into().unwrap());
    let f64_at = |at: usize| f64::from_le_bytes(wkb[at..at + 8].try_into().unwrap());
    assert_eq!(wkb[0], 1);
    match u32_at(1) {
        1 => vec![Coord {
            x: f64_at(5),
            y: f64_at(13),
        }],
        2 => (0..u32_at(5) as usize)
            .map(|i| Coord {
                x: f64_at(9 + 16 * i),
                y: f64_at(17 + 16 * i),
            })
            .collect(),
        other => panic!("WKB type {other}"),
    }
}

/// The original geometry of a feature, from `otc_original`.
fn original_coords(db: &Connection, kind: &str, id: i64) -> Vec<Coord<f64>> {
    let wkb: Vec<u8> = db
        .query_row(
            "SELECT geom FROM otc_original WHERE osm_type = ?1 AND osm_id = ?2",
            params![kind, id],
            |r| r.get(0),
        )
        .unwrap();
    wkb_coords(&wkb)
}

/// Removes the R-tree triggers, which call the `ST_*` functions only GDAL
/// provides.
fn drop_triggers(db: &Connection) {
    let names: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for name in names {
        db.execute_batch(&format!("DROP TRIGGER \"{name}\""))
            .unwrap();
    }
}

fn id(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn insert(db: &Connection, layer: &str, tags: &str, geometry: Geometry<f64>) {
    db.execute(
        &format!("INSERT INTO {layer} (geom, osm_id, osm_type, tags) VALUES (?1, NULL, NULL, ?2)"),
        params![blob(&geometry), tags],
    )
    .unwrap();
}

/// The objects an edit file changes, picked from the extract.
struct Picked {
    renamed: i64,
    conflict: i64,
    field_way: i64,
    noted_way: i64,
    reshaped: i64,
    reshaped_before: Vec<Coord<f64>>,
    moved: i64,
    moved_to: Coord<f64>,
    deleted_point: i64,
    deleted_point_name: String,
    deleted_building: i64,
    relation: i64,
}

const ROADS: &str = "json_extract(tags, '$.highway') IN ('residential', 'tertiary', 'secondary', \
                     'primary', 'unclassified', 'living_street')";

fn pick(db: &Connection) -> Picked {
    let named_road = |nth: i64| {
        id(
            db,
            &format!(
                "SELECT osm_id FROM lines WHERE name IS NOT NULL AND {ROADS} \
                 ORDER BY osm_id LIMIT 1 OFFSET {nth}"
            ),
        )
    };
    let reshaped = id(
        db,
        &format!(
            "SELECT o.osm_id FROM otc_original o JOIN lines l ON l.osm_id = o.osm_id \
             WHERE o.layer = 'lines' AND json_array_length(o.node_refs, '$[0]') >= 3 \
             AND {} ORDER BY o.osm_id DESC LIMIT 1",
            ROADS.replace("tags", "l.tags")
        ),
    );
    let moved = id(
        db,
        "SELECT osm_id FROM points WHERE json_extract(tags, '$.amenity') = 'bench' \
         ORDER BY osm_id LIMIT 1",
    );
    let at = original_coords(db, "node", moved)[0];
    let (deleted_point, deleted_point_name): (i64, String) = db
        .query_row(
            "SELECT osm_id, name FROM points WHERE json_extract(tags, '$.amenity') IN \
             ('restaurant', 'cafe', 'pharmacy', 'bank') AND name IS NOT NULL \
             AND (SELECT count(*) FROM points o WHERE o.name = points.name) = 1 \
             AND name NOT IN (SELECT name FROM polygons WHERE name IS NOT NULL) \
             AND name NOT IN (SELECT name FROM lines WHERE name IS NOT NULL) \
             ORDER BY osm_id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    Picked {
        renamed: named_road(0),
        conflict: named_road(1),
        field_way: named_road(2),
        noted_way: named_road(3),
        reshaped,
        reshaped_before: original_coords(db, "way", reshaped),
        moved,
        moved_to: Coord {
            x: at.x + 0.0003,
            y: at.y + 0.0002,
        },
        deleted_point,
        deleted_point_name,
        deleted_building: id(
            db,
            "SELECT osm_id FROM polygons WHERE osm_type = 'way' AND \
             json_extract(tags, '$.building') IS NOT NULL ORDER BY osm_id LIMIT 1 OFFSET 5",
        ),
        relation: id(
            db,
            "SELECT osm_id FROM polygons WHERE osm_type = 'relation' ORDER BY osm_id LIMIT 1",
        ),
    }
}

/// The first team's edits.
fn edit_a(path: &Path, p: &Picked) {
    let db = Connection::open(path).unwrap();
    drop_triggers(&db);
    // A tag edit in its column only: the column wins over the JSON.
    db.execute(
        "UPDATE lines SET name = 'Edited Street' WHERE osm_type = 'way' AND osm_id = ?1",
        [p.renamed],
    )
    .unwrap();
    // A tag edit in the JSON only, which the second team makes differently.
    db.execute(
        "UPDATE lines SET tags = json_set(tags, '$.name', 'Name A') WHERE osm_id = ?1",
        [p.conflict],
    )
    .unwrap();
    // The field status, in a column of its own as the plugin adds it.
    db.execute_batch("ALTER TABLE lines ADD COLUMN \"field:status\" TEXT")
        .unwrap();
    db.execute(
        "UPDATE lines SET \"field:status\" = 'closed' WHERE osm_id = ?1",
        [p.field_way],
    )
    .unwrap();
    // A moved point.
    db.execute(
        "UPDATE points SET geom = ?1 WHERE osm_type = 'node' AND osm_id = ?2",
        params![blob(&Point(p.moved_to).into()), p.moved],
    )
    .unwrap();
    // A vertex inserted between the reshaped way's first two.
    let mut line = p.reshaped_before.clone();
    let middle = Coord {
        x: (line[0].x + line[1].x) / 2.0,
        y: (line[0].y + line[1].y) / 2.0,
    };
    line.insert(1, middle);
    db.execute(
        "UPDATE lines SET geom = ?1 WHERE osm_id = ?2",
        params![blob(&LineString::new(line).into()), p.reshaped],
    )
    .unwrap();
    // Deletes.
    db.execute(
        "DELETE FROM points WHERE osm_type = 'node' AND osm_id = ?1",
        [p.deleted_point],
    )
    .unwrap();
    db.execute(
        "DELETE FROM polygons WHERE osm_type = 'way' AND osm_id = ?1",
        [p.deleted_building],
    )
    .unwrap();
    // A relation's tags.
    db.execute(
        "UPDATE polygons SET tags = json_set(tags, '$.name', 'Edited Relation') \
         WHERE osm_type = 'relation' AND osm_id = ?1",
        [p.relation],
    )
    .unwrap();
    // New features.
    insert(
        &db,
        "points",
        r#"{"amenity":"shelter","name":"Field Shelter"}"#,
        Point::new(7.4205, 43.7390).into(),
    );
    insert(
        &db,
        "lines",
        r#"{"highway":"footway","name":"Field Path"}"#,
        LineString::from(vec![
            (7.4195, 43.7380),
            (7.4200, 43.7385),
            (7.4210, 43.7387),
        ])
        .into(),
    );
    let square = Polygon::new(
        LineString::from(vec![
            (7.4220, 43.7395),
            (7.4224, 43.7395),
            (7.4224, 43.7398),
            (7.4220, 43.7398),
            (7.4220, 43.7395),
        ]),
        vec![],
    );
    insert(
        &db,
        "polygons",
        r#"{"building":"yes","name":"Field Hut"}"#,
        MultiPolygon(vec![square]).into(),
    );
}

/// The second team's: the same tag set differently, and a note elsewhere.
fn edit_b(path: &Path, p: &Picked) {
    let db = Connection::open(path).unwrap();
    drop_triggers(&db);
    db.execute(
        "UPDATE lines SET tags = json_set(tags, '$.name', 'Name B') WHERE osm_id = ?1",
        [p.conflict],
    )
    .unwrap();
    db.execute(
        "UPDATE lines SET tags = json_set(tags, '$.field:note', 'checked by B') WHERE osm_id = ?1",
        [p.noted_way],
    )
    .unwrap();
}

type TagMap = BTreeMap<String, String>;

#[derive(Debug, Default)]
struct Pbf {
    /// Position (lon, lat) and tags.
    nodes: HashMap<i64, ((f64, f64), TagMap)>,
    ways: HashMap<i64, (Vec<i64>, TagMap)>,
    relations: HashMap<i64, TagMap>,
}

fn read_pbf(path: &Path) -> Pbf {
    let tags = |t: &osmpbfreader::Tags| {
        t.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    let mut pbf = Pbf::default();
    let mut reader = osmpbfreader::OsmPbfReader::new(std::fs::File::open(path).unwrap());
    for object in reader.iter() {
        match object.unwrap() {
            osmpbfreader::OsmObj::Node(n) => {
                pbf.nodes
                    .insert(n.id.0, ((n.lon(), n.lat()), tags(&n.tags)));
            }
            osmpbfreader::OsmObj::Way(w) => {
                pbf.ways.insert(
                    w.id.0,
                    (w.nodes.iter().map(|n| n.0).collect(), tags(&w.tags)),
                );
            }
            osmpbfreader::OsmObj::Relation(r) => {
                pbf.relations.insert(r.id.0, tags(&r.tags));
            }
        }
    }
    pbf
}

/// Every feature of every tile as text: its attributes and geometry.
fn tile_features(path: &Path) -> Vec<String> {
    let mut reader = archive::ArchiveReader::open(path).unwrap();
    let mut features = Vec::new();
    reader
        .visit_entries(|reader, entry| {
            let stored = reader.tile(&entry)?;
            let mut tile = Vec::new();
            flate2::read::GzDecoder::new(&stored[..])
                .read_to_end(&mut tile)
                .unwrap();
            for (layer, layer_features) in mvt::decode_tile(&tile) {
                for feature in layer_features {
                    features.push(format!("{layer} {}", feature.attributes));
                }
            }
            Ok(())
        })
        .unwrap();
    features
}

struct Setup {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    extract: PathBuf,
    a: PathBuf,
    b: PathBuf,
    picked: Picked,
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let extract = dir.join("monaco.osm.pbf");
    std::fs::copy(common::monaco_pbf(), &extract).unwrap();
    let layers = dir.join("monaco.gpkg");
    let mut request = OsmLayersRequest::new(&extract, &layers);
    request.filters = vec![
        "highway".into(),
        "building".into(),
        "amenity".into(),
        "type=multipolygon".into(),
    ];
    request.tags = vec!["name".into()];
    request.all_tags = Some(true);
    request.threads = Some(2);
    run_osm_layers(&request, &mut |_, _, _| {}, &|| false).unwrap();
    let picked = pick(&Connection::open(&layers).unwrap());
    let (a, b) = (dir.join("team-a.gpkg"), dir.join("team-b.gpkg"));
    std::fs::copy(&layers, &a).unwrap();
    std::fs::copy(&layers, &b).unwrap();
    edit_a(&a, &picked);
    edit_b(&b, &picked);
    Setup {
        _dir: tmp,
        dir,
        extract,
        a,
        b,
        picked,
    }
}

fn run(request: &OsmEditsRequest) -> OsmEditsReport {
    run_osm_edits(request, &mut |_, _, _| {}, &|| false).unwrap()
}

#[test]
fn edits_apply_to_the_extract_and_its_compile() {
    let s = setup();
    let p = &s.picked;
    let output = s.dir.join("edited.osm.pbf");
    let mut request = OsmEditsRequest::new(&s.extract, vec![s.a.clone(), s.b.clone()], &output);
    request.change_output = Some(s.dir.join("change.osc"));
    request.upload_change_output = Some(s.dir.join("upload.osc"));
    request.threads = Some(2);
    let report = run(&request);
    let json = serde_json::to_value(&report).unwrap();
    for key in [
        "created",
        "modified",
        "deleted",
        "skipped",
        "conflicts",
        "output",
        "changeOutput",
        "uploadChangeOutput",
    ] {
        assert!(json.get(key).is_some(), "{key}: {json:#}");
    }
    assert!(report.warnings.is_empty(), "{:#?}", report.warnings);
    assert!(report.skipped.is_empty(), "{:#?}", report.skipped);
    // The conflict: listed with both files, and neither name applied.
    assert_eq!(report.conflicts.len(), 1, "{:#?}", report.conflicts);
    let conflict = &report.conflicts[0];
    assert_eq!(
        (conflict.osm_type.as_str(), conflict.osm_id),
        ("way", p.conflict)
    );
    assert_eq!(conflict.files, [s.a.clone(), s.b.clone()]);
    // The path and the hut.
    assert_eq!(report.created.ways, 2, "{json:#}");
    assert_eq!(report.created.relations, 0);
    // A point, the path's three vertices, the hut's four and the inserted one.
    assert!(report.created.nodes >= 9, "{json:#}");
    assert_eq!(report.deleted.ways, 1, "{json:#}");
    assert!(report.deleted.nodes >= 1, "{json:#}");
    assert_eq!(report.modified.relations, 1, "{json:#}");

    let original = read_pbf(&s.extract);
    let edited = read_pbf(&output);
    let way_tags = |id: i64| &edited.ways[&id].1;
    assert_eq!(way_tags(p.renamed)["name"], "Edited Street");
    assert_eq!(
        way_tags(p.conflict).get("name"),
        original.ways[&p.conflict].1.get("name")
    );
    assert_eq!(way_tags(p.field_way)["field:status"], "closed");
    assert_eq!(way_tags(p.noted_way)["field:note"], "checked by B");
    assert_eq!(edited.relations[&p.relation]["name"], "Edited Relation");
    // The moved point, at its new position.
    let (position, tags) = &edited.nodes[&p.moved];
    assert!((position.0 - p.moved_to.x).abs() < 2e-7 && (position.1 - p.moved_to.y).abs() < 2e-7);
    assert_eq!(tags, &original.nodes[&p.moved].1);
    // The reshaped way: its nodes kept, one new node between the first two.
    let (before, _) = &original.ways[&p.reshaped];
    let (after, _) = &edited.ways[&p.reshaped];
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after[0], before[0]);
    assert_eq!(&after[2..], &before[1..]);
    assert!(after[1] >= LOCAL_ID_BASE);
    let ((x, y), _) = edited.nodes[&after[1]];
    let first = p.reshaped_before[0];
    let second = p.reshaped_before[1];
    assert!((x - (first.x + second.x) / 2.0).abs() < 2e-7);
    assert!((y - (first.y + second.y) / 2.0).abs() < 2e-7);
    // The deletes: the point (or, as a way's vertex, its tags), the
    // building and its unused nodes.
    assert!(
        edited
            .nodes
            .get(&p.deleted_point)
            .is_none_or(|(_, tags)| tags.is_empty())
    );
    assert!(!edited.ways.contains_key(&p.deleted_building));
    let building_nodes = &original.ways[&p.deleted_building].0;
    assert!(building_nodes.iter().any(|n| !edited.nodes.contains_key(n)));
    // The new features, with local ids.
    let path = edited
        .ways
        .iter()
        .find(|(_, (_, tags))| tags.get("name").map(String::as_str) == Some("Field Path"))
        .unwrap();
    assert!(*path.0 >= LOCAL_ID_BASE && path.1.0.len() == 3);
    let hut = edited
        .ways
        .iter()
        .find(|(_, (_, tags))| tags.get("name").map(String::as_str) == Some("Field Hut"))
        .unwrap();
    assert_eq!(hut.1.0.first(), hut.1.0.last());
    assert_eq!(hut.1.0.len(), 5);
    let shelter = edited
        .nodes
        .iter()
        .find(|(_, (_, tags))| tags.get("name").map(String::as_str) == Some("Field Shelter"))
        .unwrap();
    assert!(*shelter.0 >= LOCAL_ID_BASE);
    assert_eq!(edited.ways.len(), original.ways.len() + 2 - 1);

    // The change files: negative ids for new objects; the upload one
    // without field tags or the way whose only change was one.
    let change = std::fs::read_to_string(s.dir.join("change.osc")).unwrap();
    let upload = std::fs::read_to_string(s.dir.join("upload.osc")).unwrap();
    assert!(change.starts_with("<?xml") && change.contains("<osmChange version=\"0.6\""));
    assert!(change.contains("<node id=\"-1\""));
    assert!(change.contains("k=\"field:status\" v=\"closed\""));
    assert!(change.contains(&format!("<way id=\"{}\" version=\"", p.renamed)));
    assert!(!upload.contains("field:"));
    assert!(!upload.contains(&format!("<way id=\"{}\"", p.field_way)));
    assert!(!upload.contains(&format!("<way id=\"{}\"", p.noted_way)));
    assert!(upload.contains("Edited Street") && upload.contains("Field Hut"));
    assert_eq!(report.field_only, 2);
    // Both read back as change files.
    for file in ["change.osc", "upload.osc"] {
        let mut set = osm_pbf_ingest::changes::ChangeSet::new();
        set.read_osc(&s.dir.join(file), None).unwrap();
        assert!(!set.is_empty());
    }

    // A compile of the edited extract draws the changes.
    let sources = s.dir.join("sources");
    common::synthetic_sources(&sources);
    let archive = s.dir.join("edited.pmtiles");
    let mut compile = BasemapRequest::new(&output, &archive, &sources, s.dir.join("temp"));
    compile.area = Area::bounds(CompileBounds::new(43.7525, 43.7240, 7.4400, 7.4090));
    compile.zoom = ZoomRange::new(14, 14).unwrap();
    compile.threads = 2;
    compile.layers = LayerSelection::only(["poi", "transportation_name", "building"]);
    compile_basemap(&compile, |_| {}, || false).unwrap();
    let features = tile_features(&archive);
    let has = |text: &str| features.iter().any(|f| f.contains(text));
    assert!(has("Edited Street"));
    assert!(has("Field Shelter"));
    assert!(has("Field Path"));
    assert!(!has(&p.deleted_point_name), "{}", p.deleted_point_name);
}

#[test]
fn a_dry_run_reports_and_writes_nothing() {
    let s = setup();
    let output = s.dir.join("edited.osm.pbf");
    let mut request = OsmEditsRequest::new(&s.extract, vec![s.a.clone()], &output);
    request.change_output = Some(s.dir.join("change.osc"));
    request.dry_run = true;
    let report = run(&request);
    assert!(report.dry_run && report.output.is_none() && report.change_output.is_none());
    assert_eq!(report.created.ways, 2);
    assert!(report.conflicts.is_empty());
    assert!(!output.exists() && !s.dir.join("change.osc").exists());

    // A cancel leaves nothing either.
    request.dry_run = false;
    let error = run_osm_edits(&request, &mut |_, _, _| {}, &|| true).unwrap_err();
    assert!(matches!(error, CompileError::Cancelled), "{error}");
    assert!(!output.exists() && !s.dir.join("change.osc").exists());
}

#[test]
fn a_changed_extract_is_warned_about_and_a_bad_request_refused() {
    let s = setup();
    // The same data, but not the file the layers were written from.
    let other = s.dir.join("other.osm.pbf");
    std::fs::write(&other, std::fs::read(&s.extract).unwrap()).unwrap();
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(day_ago)
        .unwrap();
    let mut request = OsmEditsRequest::new(&other, vec![s.b.clone()], s.dir.join("out.osm.pbf"));
    request.dry_run = true;
    let report = run(&request);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("was extracted from"));
    assert_eq!(report.modified.ways, 2);

    let request = OsmEditsRequest::new(&s.extract, vec![s.b.clone()], &s.extract);
    let error = run_osm_edits(&request, &mut |_, _, _| {}, &|| false).unwrap_err();
    assert!(matches!(error, CompileError::InvalidRequest(_)), "{error}");
    let json = serde_json::json!({
        "extract": s.extract, "edits": [s.b], "output": s.dir.join("x.osm.pbf"),
        "changeOutput": s.dir.join("x.osc"), "uploadChangeOutput": s.dir.join("u.osc"),
        "dryRun": true
    });
    let request: OsmEditsRequest = serde_json::from_value(json).unwrap();
    assert!(request.dry_run);
    assert!(
        serde_json::from_value::<OsmEditsRequest>(serde_json::json!({
            "extract": "a", "edits": [], "bogus": 1
        }))
        .is_err()
    );
}
