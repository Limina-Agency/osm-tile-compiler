//! End-to-end tests of configured tile schemas: the built-in Shortbread
//! schema and a small YAML schema of the caller's, compiled from the Monaco
//! fixture, and the requests they refuse.

use osm_tile_compiler::{
    BasemapRequest, CompileError, DataInput, DataLayer, LayerSelection, Schema, StyleFormat,
    StyleRequest, SupplementalDataset, TileSchema, archive, compile_basemap, run_style, shortbread,
};
#[allow(dead_code)]
mod common;
#[path = "common/mvt.rs"]
mod mvt;
#[path = "common/pbf.rs"]
mod pbf;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every feature of every tile, as `layer` and decoded text, keyed by zoom.
fn features(path: &Path) -> BTreeMap<u8, Vec<(String, String)>> {
    let mut reader = archive::ArchiveReader::open(path).unwrap();
    let mut out = BTreeMap::<u8, Vec<(String, String)>>::new();
    reader
        .visit_entries(|reader, entry| {
            let stored = reader.tile(&entry)?;
            let mut tile = Vec::new();
            flate2::read::GzDecoder::new(&stored[..])
                .read_to_end(&mut tile)
                .unwrap();
            let coord = pmtiles::TileCoord::from(pmtiles::TileId::new(entry.tile_id).unwrap());
            for (layer, features) in mvt::decode_tile(&tile) {
                for feature in features {
                    out.entry(coord.z()).or_default().push((
                        layer.clone(),
                        format!("{} {}", feature.attributes, feature.geometry),
                    ));
                }
            }
            Ok(())
        })
        .unwrap();
    out
}

fn metadata(path: &Path) -> serde_json::Value {
    let text = archive::ArchiveReader::open(path)
        .unwrap()
        .metadata()
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn request(dir: &Path, name: &str, schema: TileSchema) -> BasemapRequest {
    let sources = dir.join("sources");
    if !sources.exists() {
        common::synthetic_sources(&sources);
    }
    let mut request = BasemapRequest::new(
        common::monaco_pbf(),
        dir.join(name),
        &sources,
        dir.join("temp"),
    );
    request.threads = 2;
    request.schema = schema;
    request
}

fn compile(request: &BasemapRequest) -> PathBuf {
    let output = compile_basemap(request, |_| {}, || false).unwrap();
    let report = archive::inspect(&output.archive).unwrap();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    output.archive
}

#[test]
fn shortbread_compiles_monaco_with_its_own_layers_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let request = request(dir.path(), "shortbread.pmtiles", TileSchema::Shortbread);
    // Shortbread reads the ocean polygons only.
    assert_eq!(
        request.used_sources(),
        vec![SupplementalDataset::WaterPolygons]
    );
    let output = compile_basemap(&request, |_| {}, || false).unwrap();
    assert!(output.result.schema.starts_with("Shortbread"));
    assert!(!output.result.parity_verified);
    let manifest = output.manifest();
    assert_eq!(manifest["schema"], "Shortbread");

    let metadata = metadata(&output.archive);
    assert_eq!(metadata["name"], "Shortbread");
    assert_eq!(metadata["schema"], "Shortbread");
    assert!(
        metadata["attribution"]
            .as_str()
            .unwrap()
            .contains("OpenStreetMap")
    );
    assert!(
        !metadata["attribution"]
            .as_str()
            .unwrap()
            .contains("OpenMapTiles")
    );
    assert_eq!(metadata["version"], "1.1");
    for key in ["planetiler_openmaptiles_profile_commit", "sar_schema"] {
        assert!(metadata.get(key).is_none(), "{key}");
    }
    let ids = metadata["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|layer| layer["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(ids, shortbread().layers());

    let features = features(&output.archive);
    let z14 = &features[&14];
    let has = |layer: &str, text: &str| {
        z14.iter()
            .any(|(l, feature)| l == layer && feature.contains(text))
    };
    assert!(has("streets", "kind=\"primary\""), "streets");
    assert!(has("buildings", ""), "buildings");
    assert!(has("place_labels", "name=\"Monaco\""), "place labels");
    // The synthetic sea polygon.
    assert!(has("ocean", ""), "ocean");
    // No OpenMapTiles layer is written.
    assert!(!z14.iter().any(|(l, _)| l == "transportation" || l == "poi"));
    // The border is the ways of France's and Monaco's relations.
    assert!(has("boundaries", "admin_level=2"), "boundaries");
    // Names in any language the data has, and the population order.
    let places = z14.iter().filter(|(l, _)| l == "place_labels");
    assert!(places.clone().any(|(_, f)| f.contains("name_ru=")));
    assert!(places.clone().all(|(_, f)| !f.contains("name_etymology")));
}

/// A border's ways often carry no tags; only their relations say what they are.
#[test]
fn shortbread_draws_borders_on_untagged_ways() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = dir.path().join("border.osm.pbf");
    let nodes: Vec<(i64, f64, f64, pbf::Tags)> = vec![
        (1, 20.0, 50.0, &[]),
        (2, 20.1, 50.0, &[]),
        (3, 20.1, 50.1, &[]),
        (4, 20.0, 50.1, &[]),
    ];
    pbf::write_pbf(
        &pbf,
        [19.9, 49.9, 20.2, 50.2],
        &nodes,
        &[
            (1, &[1, 2, 3], &[]),
            (2, &[3, 4], &[("natural", "coastline")]),
            (3, &[4, 1], &[]),
        ],
        &[
            (
                1,
                &[(1, "outer"), (2, "outer"), (3, "outer")],
                &[
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "4"),
                ],
            ),
            (
                2,
                &[(1, "outer"), (2, "")],
                &[
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "2"),
                ],
            ),
            (
                3,
                &[(3, "")],
                &[("type", "boundary"), ("boundary", "disputed")],
            ),
        ],
    );
    let mut request = request(dir.path(), "border.pmtiles", TileSchema::Shortbread);
    request.input_pbf = pbf;
    let archive = compile(&request);
    let text = |level: u8, maritime: bool, disputed: bool| {
        format!("admin_level={level}s disputed={disputed} maritime={maritime}")
    };
    let all = tile_layers(&archive, 8, "boundaries").concat();
    assert_eq!(all.len(), 3, "{all:?}");
    for wanted in [
        text(2, false, false),
        text(2, true, false),
        text(4, false, true),
    ] {
        assert!(all.iter().any(|f| f.contains(&wanted)), "{wanted}: {all:?}");
    }
    // States from zoom 7.
    assert_eq!(tile_layers(&archive, 6, "boundaries").concat().len(), 2);
}

/// A layer's features in the order of each tile of `zoom`, as their
/// attributes without the ID.
fn tile_layers(path: &Path, zoom: u8, layer: &str) -> Vec<Vec<String>> {
    let mut reader = archive::ArchiveReader::open(path).unwrap();
    let mut out = Vec::new();
    reader
        .visit_entries(|reader, entry| {
            let coord = pmtiles::TileCoord::from(pmtiles::TileId::new(entry.tile_id).unwrap());
            if coord.z() != zoom {
                return Ok(());
            }
            let mut tile = Vec::new();
            flate2::read::GzDecoder::new(&reader.tile(&entry)?[..])
                .read_to_end(&mut tile)
                .unwrap();
            out.extend(
                mvt::decode_tile(&tile)
                    .into_iter()
                    .filter(|(name, _)| name == layer)
                    .map(|(_, features)| {
                        let text = |f: mvt::Feature| {
                            f.attributes.split_once(" type=").unwrap().1.to_string()
                        };
                        features.into_iter().map(text).collect()
                    }),
            );
            Ok(())
        })
        .unwrap();
    out
}

/// The number after `key=` in an attribute text.
fn number(attributes: &str, key: &str) -> f64 {
    let (_, rest) = attributes.split_once(&format!("{key}=")).unwrap();
    rest.chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<String>()
        .parse()
        .unwrap()
}

#[test]
fn shortbread_merges_sorts_and_chooses_languages() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request(dir.path(), "all.pmtiles", TileSchema::Shortbread);
    request.languages = Some(vec!["en".into(), "ru".into()]);
    let archive = compile(&request);

    // Below zoom 14 a tile has one feature for each set of attributes; at 14
    // the ways are apart.
    let distinct = |tile: &Vec<String>| tile.iter().collect::<BTreeSet<_>>().len();
    let roads = tile_layers(&archive, 13, "streets");
    assert!(!roads.is_empty());
    assert!(roads.iter().all(|tile| distinct(tile) == tile.len()));
    let roads = tile_layers(&archive, 14, "streets");
    assert!(roads.iter().any(|tile| distinct(tile) < tile.len()));
    // Important roads first.
    for tile in &roads {
        let last = |kind: &str| tile.iter().rposition(|f| f.contains(kind));
        let first = |kind: &str| tile.iter().position(|f| f.contains(kind));
        if let (Some(primary), Some(steps)) = (last("kind=\"primary\""), first("kind=\"steps\"")) {
            assert!(primary < steps || tile[primary].contains("link=true"));
        }
    }

    let places = tile_layers(&archive, 14, "place_labels");
    for tile in &places {
        let people = tile.iter().map(|f| number(f, "population"));
        assert!(people.is_sorted_by(|a, b| a >= b), "{tile:?}");
    }
    let names = places.concat().join(" ");
    assert!(names.contains("name_ru=") && names.contains("name_en="));
    assert!(!names.contains("name_de=") && !names.contains("name_it="));

    request.output = dir.path().join("none.pmtiles");
    request.languages = Some(vec!["Klingon".into()]);
    let error = request.validate().unwrap_err().to_string();
    assert!(error.contains("Klingon"), "{error}");
}

#[test]
fn a_schema_reuses_the_merge_cache_of_the_same_schema_only() {
    let dir = tempfile::tempdir().unwrap();
    let schema = |tolerance: &str| {
        let merged = ROADS.replace(
            "- id: road\n",
            &format!("- id: road\n  tile_post_process: {{merge_line_strings: {{tolerance: {tolerance}}}}}\n"),
        );
        TileSchema::Custom(Arc::new(Schema::from_yaml(&merged).unwrap()))
    };
    let build = |name: &str, schema: TileSchema, old: Option<&Path>| {
        let mut request = request(dir.path(), name, schema);
        request.merge_cache.write = true;
        request.merge_cache.reuse_from = old.map(Path::to_path_buf);
        compile(&request)
    };
    let first = build("first.pmtiles", schema("0.1"), None);
    let again = build("again.pmtiles", schema("0.1"), Some(&first));
    assert!(std::fs::read(&first).unwrap() == std::fs::read(&again).unwrap());
    // Another way to merge: nothing of the first archive may be taken.
    let fresh = build("fresh.pmtiles", schema("4"), None);
    let other = build("other.pmtiles", schema("4"), Some(&first));
    assert!(features(&fresh) != features(&first));
    assert!(std::fs::read(&fresh).unwrap() == std::fs::read(&other).unwrap());
}

const BUSES: &str = r#"
schema_name: Buses
languages: [fr]
tag_mappings:
  highway: string
  speed: {type: integer, input: maxspeed}
sources:
  osm:
    type: osm
    relations: {__all__: {type: route, route: bus}}
layers:
- id: bus
  tile_post_process:
    merge_line_strings:
    - {max_zoom: 12, min_length: 1, tolerance: 0.5, buffer: 4}
    - {min_zoom: 13, buffer: 4, exclude_when: {highway: residential}}
  features:
  - source: osm
    geometry: line
    min_zoom: 10
    include_when: '${ size(feature.relations) > 0 }'
    sort_key_descending: '${ size(feature.relations) }'
    attributes:
    - key: lines
      value: '${ size(feature.relations) }'
    - key: highway
      min_zoom: 13
    - key: fast
      value: '${ feature.tags.speed >= 50 }'
- id: green
  tile_post_process:
    merge_polygons: {min_area: 4, distance: 2}
  features:
  - source: osm
    geometry: polygon
    min_zoom: 12
    include_when: {leisure: [park, garden]}
- id: place
  features:
  - source: osm
    geometry: point
    include_when: {place: __any__}
    attributes:
    - key: name:{lang}
      tag_value: name:{lang}
"#;

#[test]
fn a_schema_merges_sorts_and_reads_relations() {
    let dir = tempfile::tempdir().unwrap();
    let schema = Arc::new(Schema::from_yaml(BUSES).unwrap());
    let request = request(dir.path(), "buses.pmtiles", TileSchema::Custom(schema));
    let archive = compile(&request);

    for zoom in [12, 14] {
        let tiles = tile_layers(&archive, zoom, "bus");
        assert!(!tiles.is_empty(), "bus routes at {zoom}");
        for tile in &tiles {
            let lines = tile.iter().map(|f| number(f, "lines"));
            assert!(lines.is_sorted_by(|a, b| a >= b), "{tile:?}");
            let merged = tile
                .iter()
                .filter(|f| !f.contains("highway=\"residential\""))
                .collect::<Vec<_>>();
            assert_eq!(
                merged.iter().collect::<BTreeSet<_>>().len(),
                merged.len(),
                "{tile:?}"
            );
        }
    }
    let buses = tile_layers(&archive, 14, "bus").concat();
    assert!(buses.iter().any(|f| f.contains("fast=true")), "{buses:?}");
    // Every park and garden of a tile is one feature.
    assert!(
        tile_layers(&archive, 14, "green")
            .iter()
            .all(|t| t.len() == 1)
    );
    let places = tile_layers(&archive, 14, "place").concat().join(" ");
    assert!(
        places.contains("name:fr=") && !places.contains("name:en="),
        "{places}"
    );
}

const ROADS: &str = r#"
schema_name: Roads
schema_description: Monaco's roads and buildings
attribution: OpenStreetMap contributors
sources:
  osm:
    type: osm
    url: geofabrik:monaco
layers:
- id: road
  features:
  - source: osm
    geometry: line
    min_zoom: 10
    include_when:
      highway: [primary, secondary, tertiary, residential]
    attributes:
    - key: class
      tag_value: highway
    - key: name
      min_zoom: 13
    - key: major
      value: true
      include_when:
        highway: primary
- id: building
  features:
  - source: osm
    geometry: polygon
    min_zoom: 14
    include_when:
      building: __any__
"#;

#[test]
fn a_yaml_schema_writes_what_it_says() {
    let dir = tempfile::tempdir().unwrap();
    let schema = Arc::new(Schema::from_yaml(ROADS).unwrap());
    let mut request = request(dir.path(), "roads.pmtiles", TileSchema::Custom(schema));
    // Nothing supplemental is read, so none is needed.
    assert!(request.used_sources().is_empty());
    request.sources = dir.path().join("no-sources");
    let archive = compile(&request);

    let roads_metadata = metadata(&archive);
    assert_eq!(roads_metadata["name"], "Roads");
    assert_eq!(
        roads_metadata["description"],
        "Monaco's roads and buildings"
    );
    assert_eq!(roads_metadata["attribution"], "OpenStreetMap contributors");
    let layers = roads_metadata["vector_layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0]["minzoom"], 10);

    let features = features(&archive);
    assert!(
        !features.contains_key(&9),
        "nothing below the lowest min_zoom"
    );
    let roads = |z: u8| {
        features[&z]
            .iter()
            .filter(|(layer, _)| layer == "road")
            .map(|(_, f)| f.as_str())
            .collect::<Vec<_>>()
    };
    assert!(
        roads(10).iter().all(|f| !f.contains("name=")),
        "names start at 13"
    );
    assert!(roads(14).iter().any(|f| f.contains("name=")));
    assert!(roads(14).iter().any(|f| f.contains("major=true")));
    assert!(
        roads(14)
            .iter()
            .all(|f| f.contains("major=true") == f.contains("class=\"primary\""))
    );
    // Buildings keep every outline: OpenMapTiles' merging of its own
    // `building` layer does not apply to another schema's.
    let buildings = features[&14]
        .iter()
        .filter(|(layer, _)| layer == "building")
        .count();
    assert!(buildings > 1000, "{buildings} buildings");
    assert!(features[&13].iter().all(|(layer, _)| layer != "building"));

    // A selection of the schema's own layers.
    let mut only = request.clone();
    only.output = dir.path().join("only.pmtiles");
    only.layers = LayerSelection::only(["building"]);
    let only = compile(&only);
    let only = metadata(&only);
    assert_eq!(only["vector_layers"].as_array().unwrap().len(), 1);
}

#[test]
fn options_of_the_openmaptiles_schema_are_refused_with_another() {
    let dir = tempfile::tempdir().unwrap();
    let base = request(dir.path(), "x.pmtiles", TileSchema::Shortbread);
    let refused = |change: &dyn Fn(&mut BasemapRequest)| {
        let mut request = base.clone();
        change(&mut request);
        match request.validate() {
            Err(CompileError::InvalidRequest(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    };
    assert!(refused(&|r| r.sar = true).contains("Shortbread"));
    assert!(refused(&|r| r.building_levels = true).contains("building levels"));
    assert!(refused(&|r| r.search_index = true).contains("search"));
    // Languages need attributes by language.
    let roads = Arc::new(Schema::from_yaml(ROADS).unwrap());
    let languages = refused(&|r| {
        r.schema = TileSchema::Custom(roads.clone());
        r.languages = Some(vec!["en".into()]);
    });
    assert!(languages.contains("{lang}"), "{languages}");
    let unknown = refused(&|r| r.layers = LayerSelection::only(["transportation"]));
    assert!(
        unknown.contains("unknown layer 'transportation'"),
        "{unknown}"
    );
    assert!(unknown.contains("streets"), "{unknown}");
    assert!(
        refused(&|r| {
            r.layers = LayerSelection::except(shortbread().layers());
        })
        .contains("no layer")
    );
}

#[test]
fn schema_files_report_their_mistakes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.yml");
    std::fs::write(&path, "schema_name: x\nsources:\n  osm: {type: osm}\nlayers:\n- id: a\n  features:\n  - source: osm\n    geometry: blob\n")
        .unwrap();
    let error = TileSchema::from_name_or_path(path.to_str().unwrap()).unwrap_err();
    assert!(error.contains("broken.yml"), "{error}");
    assert!(error.contains("blob"), "{error}");
    let missing = TileSchema::from_name_or_path("/no/such/schema.yml").unwrap_err();
    assert!(missing.contains("could not read"), "{missing}");
}

/// A field team's GeoPackage: search segments (polygons) in `segments` and
/// posts (points) in `posts`, in WGS84.
fn write_field_geopackage(path: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE gpkg_spatial_ref_sys (srs_name TEXT, srs_id INTEGER PRIMARY KEY, \
         organization TEXT, organization_coordsys_id INTEGER, definition TEXT, description TEXT);
         INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, 'GEOGCS[\"WGS 84\"]', NULL);
         CREATE TABLE gpkg_contents (table_name TEXT PRIMARY KEY, data_type TEXT, identifier TEXT);
         CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT, \
         geometry_type_name TEXT, srs_id INTEGER, z INTEGER, m INTEGER);
         INSERT INTO gpkg_contents VALUES ('segments', 'features', 'segments');
         INSERT INTO gpkg_contents VALUES ('posts', 'features', 'posts');
         INSERT INTO gpkg_geometry_columns VALUES ('segments', 'geom', 'POLYGON', 4326, 0, 0);
         INSERT INTO gpkg_geometry_columns VALUES ('posts', 'geom', 'POINT', 4326, 0, 0);
         CREATE TABLE segments (fid INTEGER PRIMARY KEY, geom BLOB, name TEXT, status TEXT, team TEXT);
         CREATE TABLE posts (fid INTEGER PRIMARY KEY, geom BLOB, name TEXT);
         CREATE TABLE otc_source (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    let header = || {
        let mut blob = vec![b'G', b'P', 0, 0b0000_0001];
        blob.extend(4326i32.to_le_bytes());
        blob
    };
    for (fid, (west, south, east, north), name, status, team) in [
        (1, (7.415, 43.730, 7.420, 43.735), "S1", "assigned", "Alpha"),
        (2, (7.420, 43.735, 7.425, 43.740), "S2", "active", "Bravo"),
        (3, (7.425, 43.740, 7.430, 43.745), "S3", "closed", "Bravo"),
    ] {
        let mut blob = header();
        blob.push(1);
        blob.extend(3u32.to_le_bytes());
        blob.extend(1u32.to_le_bytes());
        blob.extend(5u32.to_le_bytes());
        for (x, y) in [
            (west, south),
            (east, south),
            (east, north),
            (west, north),
            (west, south),
        ] {
            blob.extend(f64::to_le_bytes(x));
            blob.extend(f64::to_le_bytes(y));
        }
        db.execute(
            "INSERT INTO segments VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![fid, blob, name, status, team],
        )
        .unwrap();
    }
    let mut blob = header();
    blob.push(1);
    blob.extend(1u32.to_le_bytes());
    blob.extend(f64::to_le_bytes(7.4246));
    blob.extend(f64::to_le_bytes(43.7384));
    db.execute(
        "INSERT INTO posts VALUES (1, ?1, 'Command post')",
        rusqlite::params![blob],
    )
    .unwrap();
}

/// A schema that reads a team's GeoPackage and a GeoJSON file beside the
/// OSM extract, with style blocks.
const FIELD: &str = r##"
schema_name: Field
sources:
  osm: {type: osm}
  team: {type: geopackage, local_path: data/field.gpkg}
  notes: {type: geojson, local_path: data/notes.geojson}
layers:
  - id: segments
    features:
      - source: team
        geometry: polygon
        include_when: {status: [assigned, active]}
        min_zoom: 11
        attributes:
          - key: status
          - key: team
          - key: table
            value: "${ feature.source_layer }"
    style:
      - when: {status: active}
        fill: {color: "#ff000040", outline: "#ff0000"}
      - fill: {color: {match: status, values: {assigned: "#ffaa0040"}, else: "#88888840"}}
        label: {text: "{team}", size: 12}
  - id: posts
    features:
      - source: team
        geometry: point
        attributes:
          - key: name
    style:
      circle: {color: "#0000ff", radius: 5, stroke: "#ffffff"}
      label: {text: "{name}", minzoom: 12}
  - id: notes
    features:
      - source: notes
        geometry: line
        min_size: 0
        attributes:
          - key: note
          - key: width
            type: integer
    style:
      line: {color: {steps: width, stops: [[0, "#00aa00"], [3, "#aa0000"]]}, width: 2, dash: [2, 1]}
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: {highway: primary}
        attributes: [{key: highway}]
examples:
  - name: an active segment
    input:
      source: team
      source_layer: segments
      geometry: polygon
      tags: {status: active, team: Bravo}
    output:
      layer: segments
      tags: {status: active, team: Bravo, table: segments}
  - name: a closed segment is left out
    input:
      source: team
      geometry: polygon
      tags: {status: closed}
    output: []
"##;

const NOTES: &str = r#"{"type": "FeatureCollection", "features": [
  {"type": "Feature", "properties": {"note": "Steep path", "width": 2},
   "geometry": {"type": "LineString", "coordinates": [[7.418, 43.731], [7.428, 43.741]]}},
  {"type": "Feature", "properties": {"note": "Far away"},
   "geometry": {"type": "LineString", "coordinates": [[2.3, 48.8], [2.4, 48.9]]}}
]}"#;

fn write_field_schema(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir.join("data")).unwrap();
    write_field_geopackage(&dir.join("data/field.gpkg"));
    std::fs::write(dir.join("data/notes.geojson"), NOTES).unwrap();
    let path = dir.join("field.yml");
    std::fs::write(&path, FIELD).unwrap();
    path
}

#[test]
fn file_sources_go_through_the_feature_rules() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_field_schema(dir.path());
    let schema = Arc::new(Schema::from_file(&path).unwrap());
    assert_eq!(
        schema.data_files(),
        [
            dir.path().join("data/field.gpkg"),
            dir.path().join("data/notes.geojson")
        ]
    );
    // The examples run against the file sources too.
    let results = schema.verify();
    assert!(results.iter().all(|r| r.issues.is_empty()), "{results:?}");
    let mut request = request(dir.path(), "field.pmtiles", TileSchema::Custom(schema));
    assert!(request.used_sources().is_empty());
    request.sources = dir.path().join("no-sources");
    request.zoom = osm_tile_compiler::ZoomRange::new(10, 13).unwrap();
    let output = compile_basemap(&request, |_| {}, || false).unwrap();
    assert!(
        output
            .result
            .warnings
            .iter()
            .all(|w| !w.contains("schema source")),
        "{:?}",
        output.result.warnings
    );
    let archive = output.archive;
    let meta = metadata(&archive);
    let ids = meta["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["segments", "posts", "notes", "roads"]);

    let features = features(&archive);
    let of = |z: u8, layer: &str| {
        features
            .get(&z)
            .map(|all| {
                all.iter()
                    .filter(|(l, _)| l == layer)
                    .map(|(_, f)| f.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert!(of(10, "segments").is_empty(), "segments start at 11");
    let segments = of(13, "segments");
    assert!(
        segments.iter().any(|f| f.contains("status=\"assigned\"")
            && f.contains("team=\"Alpha\"")
            && f.contains("table=\"segments\"")),
        "{segments:?}"
    );
    assert!(segments.iter().any(|f| f.contains("status=\"active\"")));
    assert!(
        segments.iter().all(|f| !f.contains("closed")),
        "exclude_when: {segments:?}"
    );
    // Only the posts table has points.
    let posts = of(13, "posts");
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(posts[0].contains("name=\"Command post\""));
    let notes = of(13, "notes");
    assert!(!notes.is_empty());
    assert!(
        notes
            .iter()
            .all(|f| f.contains("note=\"Steep path\"") && f.contains("width=2")),
        "Paris is outside: {notes:?}"
    );
    assert!(!of(13, "roads").is_empty());
}

#[test]
fn file_sources_that_cannot_be_read_fail_early() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_field_schema(dir.path());
    std::fs::remove_file(dir.path().join("data/notes.geojson")).unwrap();
    // The schema still loads, so that a style can be made from it.
    let schema = Arc::new(Schema::from_file(&path).unwrap());
    let request = request(dir.path(), "field.pmtiles", TileSchema::Custom(schema));
    match request.validate() {
        Err(CompileError::InvalidRequest(message)) => {
            assert!(message.contains("sources.notes"), "{message}");
            assert!(message.contains("notes.geojson"), "{message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(!dir.path().join("field.pmtiles").exists());
}

const TEAMS: &str = r#"{"type": "FeatureCollection", "features": [
  {"type": "Feature", "properties": {"name": "Alpha", "size": 3, "kind": "base"},
   "geometry": {"type": "Point", "coordinates": [7.414, 43.731]}},
  {"type": "Feature", "properties": {"name": "Bravo", "size": 12, "kind": "mobile"},
   "geometry": {"type": "Point", "coordinates": [7.426, 43.738]}}
]}"#;

const LAYER_STYLES: &str = r##"
layers:
  - id: teams
    style:
      - when: {kind: base}
        circle: {color: {steps: size, stops: [[0, "#90be6d"], [10, "#f94144"]]}, radius: 8, stroke: "#000000"}
      - when: {kind: mobile}
        circle: {color: "#577590", radius: 6, stroke: "#ffffff"}
      - label: {text: "Team {name}", size: 12, halo: "#ffffffcc"}
"##;

/// Whether a headless QGIS can be run, with its Python.
fn qgis_python() -> Option<&'static str> {
    let python = "/usr/bin/python3.12";
    std::process::Command::new(python)
        .args(["-c", "import qgis.core"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|_| python)
}

#[test]
fn style_blocks_draw_the_archive_in_maplibre_and_qgis() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_field_schema(dir.path());
    let teams = dir.path().join("data/teams.geojson");
    std::fs::write(&teams, TEAMS).unwrap();
    let styles = dir.path().join("styles.yml");
    std::fs::write(&styles, LAYER_STYLES).unwrap();
    let schema = Arc::new(Schema::from_file(&path).unwrap());
    let mut request = request(dir.path(), "field.mbtiles", TileSchema::Custom(schema));
    request.sources = dir.path().join("no-sources");
    request.zoom = osm_tile_compiler::ZoomRange::new(12, 14).unwrap();
    request.data_layers = vec![DataLayer::new("teams", DataInput::new(&teams))];
    let archive = compile_basemap(&request, |_| {}, || false).unwrap().archive;
    let json: String = rusqlite::Connection::open(&archive)
        .unwrap()
        .query_row(
            "SELECT value FROM metadata WHERE name = 'json'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let meta: serde_json::Value = serde_json::from_str(&json).unwrap();
    let in_archive = meta["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();

    // MapLibre: the blocks alone, as the schema has no OpenMapTiles roads,
    // each layer drawing one of the archive's.
    let mut style = StyleRequest::new(archive.to_string_lossy());
    style.custom_schema = Some(path.clone());
    style.layer_styles = Some(styles.clone());
    let report = run_style(&style, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(!report.basemap);
    let json: serde_json::Value = serde_json::from_str(report.style.as_ref().unwrap()).unwrap();
    assert_eq!(json["version"], 8);
    let layers = json["layers"].as_array().unwrap();
    assert_eq!(layers.len(), report.styles);
    for layer in layers {
        assert_eq!(layer["source"], "openmaptiles");
        let source_layer = layer["source-layer"].as_str().unwrap();
        assert!(in_archive.iter().any(|l| l == source_layer), "{layer}");
        assert!(
            ["fill", "line", "circle", "symbol"].contains(&layer["type"].as_str().unwrap()),
            "{layer}"
        );
    }
    assert_eq!(layers[layers.len() - 1]["id"], "styles-teams-2-label");

    // QML, loaded and drawn by a headless QGIS when there is one.
    style.format = StyleFormat::Qml;
    let qml = dir.path().join("field.qml");
    style.output = Some(qml.clone());
    let report = run_style(&style, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(!report.basemap);
    assert_eq!(report.styles, report.block_styles);
    let Some(python) = qgis_python() else {
        eprintln!("no QGIS: the QML is not loaded");
        return;
    };
    let png = std::env::var_os("OTC_QGIS_STYLE_PNG")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.path().join("field.png"));
    let output = std::process::Command::new(python)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qgis_style_check.py"))
        .arg(&archive)
        .arg(&qml)
        .arg(&png)
        .args(["7.405", "43.725", "7.442", "43.750"])
        .env("QT_QPA_PLATFORM", "offscreen")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(std::fs::metadata(&png).unwrap().len() > 10_000);
}
