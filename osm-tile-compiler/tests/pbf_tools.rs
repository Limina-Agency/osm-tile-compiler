//! The PBF tools on `fixtures/monaco.osm.pbf`: `pbf_info`, `pbf_clip` (read
//! back with `osmpbfreader`, and compiled), `pbf_merge` of two clips, and
//! `changed_area` of a small change file; and their command lines.

mod common;

use common::{monaco_pbf, synthetic_sources};
use osm_tile_compiler::{
    Area, BasemapRequest, ChangedAreaRequest, CompileBounds, CompileError, PbfClipRequest,
    PbfInfoRequest, PbfMergeRequest, PbfReferences, compile_basemap, run_changed_area,
    run_pbf_clip, run_pbf_info, run_pbf_merge,
};
use osmpbfreader::{OsmId, OsmObj, OsmPbfReader};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The west and east halves of Monaco, overlapping by a kilometre, and the
/// box that holds both.
const WEST: [f64; 4] = [7.40, 43.72, 7.425, 43.76];
const EAST: [f64; 4] = [7.415, 43.72, 7.44, 43.76];
const BOTH: [f64; 4] = [7.40, 43.72, 7.44, 43.76];

fn quiet(_: &str, _: &str, _: Option<f64>) {}

fn never() -> bool {
    false
}

fn clip(dir: &Path, name: &str, bounds: [f64; 4], filters: &[&str]) -> PathBuf {
    let output = dir.join(name);
    let mut request = PbfClipRequest::new(monaco_pbf(), &output);
    request.bounds = Some(wsen(bounds));
    request.filters = filters.iter().map(|f| f.to_string()).collect();
    request.threads = Some(2);
    run_pbf_clip(&request, &mut quiet, &never).unwrap();
    output
}

/// Every object of a file in file order, as text with its tags,
/// coordinates, nodes and members.
fn objects(path: &Path) -> Vec<String> {
    let mut reader = OsmPbfReader::new(File::open(path).unwrap());
    reader
        .iter()
        .map(|object| {
            let object = object.unwrap();
            let tags: BTreeMap<String, String> = object
                .tags()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            match object {
                OsmObj::Node(node) => format!(
                    "n{} {} {} {tags:?}",
                    node.id.0, node.decimicro_lat, node.decimicro_lon
                ),
                OsmObj::Way(way) => format!(
                    "w{} {:?} {tags:?}",
                    way.id.0,
                    way.nodes.iter().map(|n| n.0).collect::<Vec<_>>()
                ),
                OsmObj::Relation(relation) => {
                    let members: Vec<String> = relation
                        .refs
                        .iter()
                        .map(|member| match member.member {
                            OsmId::Node(id) => format!("n{}:{}", id.0, member.role),
                            OsmId::Way(id) => format!("w{}:{}", id.0, member.role),
                            OsmId::Relation(id) => format!("r{}:{}", id.0, member.role),
                        })
                        .collect();
                    format!("r{} {members:?} {tags:?}", relation.id.0)
                }
            }
        })
        .collect()
}

/// Checks that every way's nodes are in the file and that the objects come
/// in type then id order; returns the ways' tags.
fn check_integrity(path: &Path) -> Vec<BTreeMap<String, String>> {
    let mut reader = OsmPbfReader::new(File::open(path).unwrap());
    let mut nodes = HashSet::new();
    let mut ways = Vec::new();
    let mut previous = (0u8, i64::MIN);
    for object in reader.iter() {
        let key = match object.as_ref().unwrap() {
            OsmObj::Node(node) => (0, node.id.0),
            OsmObj::Way(way) => (1, way.id.0),
            OsmObj::Relation(relation) => (2, relation.id.0),
        };
        assert!(key > previous, "{key:?} after {previous:?}");
        previous = key;
        match object.unwrap() {
            OsmObj::Node(node) => {
                nodes.insert(node.id.0);
            }
            OsmObj::Way(way) => {
                for node in &way.nodes {
                    assert!(
                        nodes.contains(&node.0),
                        "way {} lacks node {}",
                        way.id.0,
                        node.0
                    );
                }
                ways.push(
                    way.tags
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                );
            }
            OsmObj::Relation(_) => {}
        }
    }
    assert!(!nodes.is_empty());
    ways
}

#[test]
fn info_reads_the_header_without_the_data() {
    let report = run_pbf_info(
        &PbfInfoRequest {
            input: monaco_pbf(),
        },
        &mut quiet,
        &never,
    )
    .unwrap();
    assert_eq!(report.bytes, std::fs::metadata(monaco_pbf()).unwrap().len());
    assert!(report.blobs > 0);
    // Its objects are sorted, but its header doesn't say so.
    assert!(!report.sorted_by_type_then_id);
    assert_eq!(report.replication_sequence_number, Some(2947));
    assert_eq!(
        report.osm_data_time.as_deref(),
        Some("2021-04-21T20:21:46Z")
    );
    assert_eq!(
        report.replication_base_url.as_deref(),
        Some("http://download.geofabrik.de/europe/monaco-updates")
    );
    assert!(report.required_features.contains(&"DenseNodes".to_string()));
    assert!(report.unsupported_features.is_empty());
}

#[test]
fn a_clip_keeps_whole_ways_and_compiles() {
    let dir = tempfile::tempdir().unwrap();
    let output = clip(dir.path(), "west.osm.pbf", WEST, &[]);
    check_integrity(&output);
    let info = run_pbf_info(
        &PbfInfoRequest {
            input: output.clone(),
        },
        &mut quiet,
        &never,
    )
    .unwrap();
    assert_eq!(info.bounds, Some(WEST));
    // The replication fields are the input's.
    assert_eq!(info.replication_sequence_number, Some(2947));
    // The clip declares the order it found.
    assert!(info.sorted_by_type_then_id);
    assert!(
        info.writing_program
            .is_some_and(|program| program.starts_with("osm-tile-compiler"))
    );

    let sources = dir.path().join("sources");
    synthetic_sources(&sources);
    let archive = dir.path().join("west.pmtiles");
    let mut request = BasemapRequest::new(&output, &archive, &sources, dir.path().join("temp"));
    let [west, south, east, north] = WEST;
    request.area = Area::bounds(CompileBounds::new(north, south, east, west));
    request.threads = 2;
    let result = compile_basemap(&request, |_| {}, || false).unwrap().result;
    assert!(result.tiles > 0);
}

#[test]
fn merged_halves_are_the_clip_of_both() {
    let dir = tempfile::tempdir().unwrap();
    let west = clip(dir.path(), "west.osm.pbf", WEST, &[]);
    let east = clip(dir.path(), "east.osm.pbf", EAST, &[]);
    let both = clip(dir.path(), "both.osm.pbf", BOTH, &[]);
    let merged = dir.path().join("merged.osm.pbf");
    let report = run_pbf_merge(
        &PbfMergeRequest {
            inputs: vec![west.clone(), east.clone()],
            output: merged.clone(),
            overwrite: false,
            threads: Some(2),
        },
        &mut quiet,
        &never,
    )
    .unwrap();
    // The overlap is written once.
    assert!(report.duplicates > 0);
    let objects_merged = objects(&merged);
    assert_eq!(objects_merged.len(), report.objects);
    assert_eq!(objects_merged, objects(&both));
    let in_west = objects(&west).len();
    let in_east = objects(&east).len();
    assert_eq!(in_west + in_east - report.duplicates, report.objects);
}

#[test]
fn a_filter_keeps_matching_ways_and_their_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let output = clip(
        dir.path(),
        "roads.osm.pbf",
        BOTH,
        &["highway=primary|secondary|tertiary", "railway,!tunnel"],
    );
    let ways = check_integrity(&output);
    assert!(!ways.is_empty());
    for tags in &ways {
        let road = tags
            .get("highway")
            .is_some_and(|h| ["primary", "secondary", "tertiary"].contains(&h.as_str()));
        let railway = tags.contains_key("railway") && !tags.contains_key("tunnel");
        assert!(road || railway, "{tags:?}");
    }
    // A filter alone works on the whole file.
    let whole = dir.path().join("whole.osm.pbf");
    let mut request = PbfClipRequest::new(monaco_pbf(), &whole);
    request.filters = vec!["building".into()];
    request.references = PbfReferences::None;
    let report = run_pbf_clip(&request, &mut quiet, &never).unwrap();
    assert!(report.ways > 100 && report.nodes < report.ways);
}

#[test]
fn a_cancelled_clip_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("cancelled.osm.pbf");
    let mut request = PbfClipRequest::new(monaco_pbf(), &output);
    request.bounds = Some(wsen(BOTH));
    let error = run_pbf_clip(&request, &mut quiet, &|| true).unwrap_err();
    assert_eq!(error, CompileError::Cancelled);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn outputs_are_replaced_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out.osm.pbf");
    std::fs::write(&output, b"old").unwrap();
    let mut request = PbfClipRequest::new(monaco_pbf(), &output);
    request.bounds = Some(wsen(WEST));
    let error = run_pbf_clip(&request, &mut quiet, &never).unwrap_err();
    assert_eq!(error.kind(), "invalid_request");
    assert_eq!(std::fs::read(&output).unwrap(), b"old");
    request.overwrite = true;
    run_pbf_clip(&request, &mut quiet, &never).unwrap();
    check_integrity(&output);
    assert!(!dir.path().join("out.osm.pbf.partial").exists());
}

#[test]
fn a_moved_node_is_a_changed_area_with_its_tiles() {
    let dir = tempfile::tempdir().unwrap();
    // Node 21911883 is at 7.4229093 E, 43.7371175 N.
    let change = dir.path().join("move.osc");
    std::fs::write(
        &change,
        r#"<osmChange version="0.6"><modify>
<node id="21911883" version="7" lat="43.7380000" lon="7.4240000"/>
</modify></osmChange>"#,
    )
    .unwrap();
    let output = dir.path().join("boxes.geojson");
    let tiles = dir.path().join("tiles.txt");
    let mut request = ChangedAreaRequest::new(monaco_pbf(), &output);
    request.changes = vec![change];
    // Monaco's header has no box to clip the changes to.
    request.no_clip = true;
    request.tiles = Some(tiles.clone());
    request.zoom = Some(16);
    request.min_zoom = Some(14);
    let mut stages = Vec::new();
    let report = run_changed_area(
        &request,
        &mut |stage, _, _| stages.push(stage.to_string()),
        &never,
    )
    .unwrap();
    assert_eq!(report.changes_kept, 1);
    assert_eq!(report.nodes_changed, 1);
    assert!(report.boxes >= 2, "{report:?}");
    for stage in ["scan", "read_changes", "changed_area", "write"] {
        assert!(stages.iter().any(|s| s == stage), "{stage}: {stages:?}");
    }
    let geojson: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
    let features = geojson["features"].as_array().unwrap();
    assert_eq!(features.len(), report.features);
    // The node before and after, as points.
    let points: Vec<&serde_json::Value> = features
        .iter()
        .filter(|f| f["properties"]["point"] == true)
        .map(|f| &f["geometry"]["coordinates"][0][0])
        .collect();
    let near = |lon: f64, lat: f64| {
        points.iter().any(|p| {
            (p[0].as_f64().unwrap() - lon).abs() < 1e-6
                && (p[1].as_f64().unwrap() - lat).abs() < 1e-6
        })
    };
    assert!(near(7.4229093, 43.7371175), "{points:?}");
    assert!(near(7.424, 43.738), "{points:?}");
    let [west, south, east, north] = report.bounds.unwrap();
    assert!(west <= 7.4229093 && east >= 7.424 && south <= 43.7371175 && north >= 43.738);

    let listed = osm_tile_compiler::read_tile_list(&tiles).unwrap();
    let summary = report.tiles.unwrap();
    assert_eq!(listed.len() as u64, summary.tiles);
    assert!(listed.iter().all(|(z, _, _)| (14..=16).contains(z)));
    // The node's tile at zoom 14.
    assert!(listed.contains(&(14, 8529, 5974)), "{listed:?}");
    assert_eq!(summary.tiles_per_zoom.iter().sum::<u64>(), summary.tiles);
}

#[test]
fn the_command_lines() {
    let binary = env!("CARGO_BIN_EXE_osm-tile-compiler");
    let output = Command::new(binary)
        .args(["pbf-info", "--json"])
        .arg(monaco_pbf())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["replicationSequenceNumber"], 2947);
    assert_eq!(report["sortedByTypeThenId"], false);

    let dir = tempfile::tempdir().unwrap();
    let clipped = dir.path().join("clip.osm.pbf");
    let output = Command::new(binary)
        .arg("pbf-clip")
        .arg(monaco_pbf())
        .arg("--output")
        .arg(&clipped)
        .args(["--bounds", "7.40", "43.72", "7.44", "43.76"])
        .args(["--filter", "amenity", "--references", "none", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["nodes"].as_u64().unwrap() > 0);
    assert_eq!(report["bounds"], serde_json::json!(BOTH));

    for (args, error) in [
        (
            &["pbf-clip", "in.pbf", "--output", "o.pbf"][..],
            "--bounds, --polygon or --filter",
        ),
        (&["pbf-merge", "a.pbf", "--output", "o.pbf"], "two or more"),
        (
            &["changed-area", "in.pbf", "--output", "o.geojson"],
            "--changes or --replication",
        ),
        (
            &[
                "pbf-clip",
                "in.pbf",
                "-o",
                "o.pbf",
                "--filter",
                "a",
                "--references",
                "all",
            ],
            "unknown references",
        ),
    ] {
        let output = Command::new(binary).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(error), "{args:?}: {stderr}");
    }
}

#[test]
fn requests_read_from_json() {
    let clip: PbfClipRequest = serde_json::from_value(serde_json::json!({
        "input": "in.osm.pbf",
        "output": "out.osm.pbf",
        "bounds": [19.8, 49.97, 20.08, 50.15],
        "filters": ["highway", "amenity=shelter|hut,access!=private"],
        "references": "multipolygons",
    }))
    .unwrap();
    assert_eq!(clip.references, PbfReferences::Multipolygons);
    assert_eq!(clip.filters.len(), 2);
    assert!(!clip.overwrite && clip.threads.is_none() && clip.polygon.is_none());
    let area: ChangedAreaRequest = serde_json::from_value(serde_json::json!({
        "input": "in.osm.pbf",
        "changes": ["a.osc.gz"],
        "output": "boxes.geojson",
        "tiles": "tiles.txt",
        "zoom": 14,
        "maxDiffs": 10,
        "noClip": true,
    }))
    .unwrap();
    assert_eq!(
        (area.zoom, area.max_diffs, area.no_clip),
        (Some(14), Some(10), true)
    );
    let merge: PbfMergeRequest = serde_json::from_value(serde_json::json!({
        "inputs": ["a.osm.pbf", "b.osm.pbf"],
        "output": "ab.osm.pbf",
    }))
    .unwrap();
    assert_eq!(merge.inputs.len(), 2);
    assert!(
        serde_json::from_value::<PbfInfoRequest>(serde_json::json!({"input": "a", "bogus": 1}))
            .is_err()
    );
}

/// A west, south, east, north box as the requests take it.
fn wsen([west, south, east, north]: [f64; 4]) -> osm_tile_compiler::CompileBounds {
    osm_tile_compiler::CompileBounds::new(north, south, east, west)
}
