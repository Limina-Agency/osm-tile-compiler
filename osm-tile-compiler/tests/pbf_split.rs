//! `pbf_split`, and compiles of areas from what it writes: every tile must be
//! the one an area-only compile of the whole extract writes, whichever parts
//! an area takes, for Monaco and for a synthetic extract whose objects reach
//! over parts that hold none of their nodes.

#[path = "common/mod.rs"]
#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "common/mvt.rs"]
mod mvt;
#[path = "common/pbf.rs"]
mod pbf;

use common::monaco_pbf;
use osm_tile_compiler::{
    Area, BasemapRequest, CompileArea, CompileBounds, CompileError, PbfSplitReport,
    PbfSplitRequest, ReadScope, Schema, SupplementalDataset, TileSchema, archive, compile_basemap,
    run_pbf_split,
};
use pbf::{Tags, write_pbf};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

fn split(input: &Path, output: &Path, parts: usize) -> Result<PbfSplitReport, CompileError> {
    run_pbf_split(
        &PbfSplitRequest {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            parts: Some(parts),
            threads: Some(2),
        },
        &mut |_, _, _| {},
        &|| false,
    )
}

fn request(input: &Path, output: &Path, area: Area) -> BasemapRequest {
    let temp = output.with_extension("temp");
    let mut request = BasemapRequest::new(input, output, PathBuf::new(), temp);
    request.area = area;
    request.threads = 2;
    request.omit_sources = SupplementalDataset::ALL.to_vec();
    request
}

/// Every tile's stored bytes by tile ID.
fn tiles(input: &Path, output: &Path, area: Area, schema: &TileSchema) -> BTreeMap<u64, Vec<u8>> {
    let mut request = request(input, output, area);
    request.schema = schema.clone();
    compile_basemap(&request, |_| {}, || false).unwrap();
    let mut tiles = BTreeMap::new();
    archive::ArchiveReader::open(output)
        .unwrap()
        .visit_entries(|reader, entry| {
            let tile = reader.tile(&entry)?;
            for id in entry.tile_id..entry.tile_id + u64::from(entry.run_length) {
                tiles.insert(id, tile.clone());
            }
            Ok(())
        })
        .unwrap();
    std::fs::remove_file(output).unwrap();
    tiles
}

/// A stored tile's features, to say how two differ.
fn decode(tile: &[u8]) -> Vec<(String, Vec<mvt::Feature>)> {
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(tile)
        .read_to_end(&mut bytes)
        .unwrap();
    mvt::decode_tile(&bytes)
}

/// Compiles `area` from the split extract and from the whole one, and checks
/// that the tiles are the same.
fn assert_same_tiles(whole: &Path, split: &Path, dir: &Path, area: Area) -> usize {
    assert_same_tiles_of(&TileSchema::OpenMapTiles, whole, split, dir, area)
}

fn assert_same_tiles_of(
    schema: &TileSchema,
    whole: &Path,
    split: &Path,
    dir: &Path,
    area: Area,
) -> usize {
    let parts = tiles(split, &dir.join("parts.pmtiles"), area.clone(), schema);
    let mut near = area;
    near.read = ReadScope::NearArea;
    let whole = tiles(whole, &dir.join("whole.pmtiles"), near.clone(), schema);
    assert!(!whole.is_empty(), "{near:?}");
    assert!(
        parts.keys().eq(whole.keys()),
        "{near:?}: {} and {} tiles",
        parts.len(),
        whole.len()
    );
    for (id, tile) in &whole {
        assert!(
            parts[id] == *tile,
            "{near:?}, tile {:?}:\n{:#?}\n{:#?}",
            pmtiles::TileCoord::from(pmtiles::TileId::new(*id).unwrap()),
            decode(&parts[id]),
            decode(tile)
        );
    }
    whole.len()
}

fn wsen([west, south, east, north]: [f64; 4]) -> CompileBounds {
    CompileBounds::new(north, south, east, west)
}

#[test]
fn areas_of_monaco_compile_the_same_from_its_parts() {
    let dir = tempfile::tempdir().unwrap();
    let parts = dir.path().join("monaco");
    let report = split(&monaco_pbf(), &parts, 12).unwrap();
    assert!(report.parts > 1, "{report:?}");
    assert!(parts.join("split.json").is_file());
    // Nothing of the work is left beside the files a compile reads.
    let mut left: Vec<String> = std::fs::read_dir(&parts)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("shard-"))
        .collect();
    left.sort();
    assert_eq!(left, ["route-order.bin", "split.json", "wide.osm.pbf"]);
    for bounds in [
        [7.40, 43.72, 7.45, 43.76],
        [7.418, 43.730, 7.424, 43.734],
        [7.430, 43.745, 7.436, 43.750],
        [7.410, 43.726, 7.411, 43.727],
    ] {
        assert_same_tiles(
            &monaco_pbf(),
            &parts,
            dir.path(),
            Area::bounds(wsen(bounds)),
        );
    }
    let polygon = CompileArea::from_geojson(
        r#"{"type":"Polygon","coordinates":[[[7.41,43.73],[7.43,43.735],[7.42,43.745],[7.41,43.73]]]}"#,
    )
    .unwrap();
    let area = Area::polygon(polygon).within(wsen([7.40, 43.72, 7.45, 43.76]));
    assert_same_tiles(&monaco_pbf(), &parts, dir.path(), area);
}

/// A 5 by 5 grid of cafes a tenth of a degree apart, which the parts are
/// balanced by, and over it: a road from edge to edge with a node at either
/// end only, a forest (a closed way) and a lake (two ways) around the middle,
/// and roads in several routes, among relations that move the binary search
/// deciding the routes' order.
fn write_extract(path: &Path) {
    const CAFE: Tags = &[("amenity", "cafe"), ("name", "Cafe")];
    let mut nodes: Vec<(i64, f64, f64, Tags)> = Vec::new();
    for column in 0..5 {
        for row in 0..5 {
            let id = 1 + column * 5 + row;
            let at = |step: i64| step as f64 / 10.0;
            nodes.push((id, 20.0 + at(column), 50.0 + at(row), CAFE));
        }
    }
    nodes.extend([
        (100, 19.99, 50.201, &[] as Tags),
        (101, 20.41, 50.203, &[]),
        (110, 20.01, 50.01, &[]),
        (111, 20.39, 50.01, &[]),
        (112, 20.39, 50.39, &[]),
        (113, 20.01, 50.39, &[]),
        (120, 20.02, 50.02, &[]),
        (121, 20.38, 50.02, &[]),
        (122, 20.38, 50.38, &[]),
        (123, 20.02, 50.38, &[]),
    ]);
    // Short roads near every cafe, each in two or three hiking routes.
    let roads: Vec<[i64; 2]> = (0..25).map(|n| [200 + 2 * n, 201 + 2 * n]).collect();
    for (at, road) in roads.iter().enumerate() {
        let (_, longitude, latitude, _) = nodes[at];
        nodes.push((road[0], longitude + 0.001, latitude + 0.001, &[]));
        nodes.push((road[1], longitude + 0.004, latitude + 0.002, &[]));
    }
    let mut ways: Vec<(i64, &[i64], Tags)> = vec![
        (
            1,
            &[100, 101],
            &[("highway", "primary"), ("name", "Long Road")],
        ),
        (2, &[110, 111, 112, 113, 110], &[("landuse", "forest")]),
        (3, &[120, 121, 122], &[]),
        (4, &[122, 123, 120], &[]),
    ];
    for (at, road) in roads.iter().enumerate() {
        ways.push((
            10 + at as i64,
            road,
            &[("highway", "path"), ("name", "Path")],
        ));
    }
    let members = |keep: &dyn Fn(i64) -> bool| -> Vec<(i64, &str)> {
        (0..25)
            .filter(|n| keep(*n))
            .map(|n| (10 + n, ""))
            .chain([(1, "")])
            .collect()
    };
    let (all, even, third) = (
        members(&|_| true),
        members(&|n| n % 2 == 0),
        members(&|n| n % 3 != 0),
    );
    // Without a ref, only the membership search orders them.
    let route = |name: &'static str| {
        [
            ("type", "route"),
            ("route", "hiking"),
            ("network", "lwn"),
            ("name", name),
        ]
    };
    let (a, b, c) = (route("A"), route("B"), route("C"));
    write_pbf(
        path,
        [19.9, 49.9, 20.5, 50.5],
        &nodes,
        &ways,
        &[
            (
                1,
                &[(3, "outer"), (4, "outer")],
                &[
                    ("type", "multipolygon"),
                    ("natural", "water"),
                    ("name", "Big Lake"),
                ],
            ),
            (2, &all, &a),
            (3, &even, &b),
            (4, &third, &c),
        ],
    );
}

#[test]
fn objects_reaching_over_a_part_are_in_its_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = dir.path().join("wide.osm.pbf");
    write_extract(&pbf);
    let parts = dir.path().join("wide");
    let report = split(&pbf, &parts, 16).unwrap();
    // The road, the forest, and the lake with each of its shores.
    assert_eq!(report.wide_objects, 5, "{report:?}");
    assert!(report.parts >= 9, "{report:?}");
    // Around every cafe, and across the grid's middle.
    for column in 0..5 {
        for row in 0..5 {
            let (west, south) = (
                19.999 + f64::from(column) / 10.0,
                49.999 + f64::from(row) / 10.0,
            );
            let area = Area::bounds(wsen([west, south, west + 0.006, south + 0.006]));
            assert_same_tiles(&pbf, &parts, dir.path(), area);
        }
    }
    let middle = Area::bounds(wsen([20.15, 50.15, 20.25, 50.25]));
    assert!(assert_same_tiles(&pbf, &parts, dir.path(), middle) > 20);
}

/// Shortbread's boundaries come from relations, which parts must have whole.
#[test]
fn shortbread_compiles_the_same_from_parts() {
    let dir = tempfile::tempdir().unwrap();
    let parts = dir.path().join("monaco");
    split(&monaco_pbf(), &parts, 12).unwrap();
    for bounds in [
        [7.40, 43.72, 7.45, 43.76],
        [7.410, 43.726, 7.415, 43.732],
        [7.430, 43.745, 7.436, 43.750],
    ] {
        assert_same_tiles_of(
            &TileSchema::Shortbread,
            &monaco_pbf(),
            &parts,
            dir.path(),
            Area::bounds(wsen(bounds)),
        );
    }
}

#[test]
fn what_a_split_extract_cannot_do_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let parts = dir.path().join("monaco");
    split(&monaco_pbf(), &parts, 4).unwrap();
    let refused = |request: &BasemapRequest| match compile_basemap(request, |_| {}, || false) {
        Err(CompileError::InvalidRequest(message)) => message,
        other => panic!("{other:?}"),
    };
    let output = dir.path().join("out.pmtiles");
    let bounds = Area::bounds(wsen([7.41, 43.73, 7.42, 43.74]));

    let whole = request(&parts, &output, Area::default());
    assert!(refused(&whole).contains("give bounds or a polygon"));
    let mut merged = request(&parts, &output, bounds.clone());
    merged.extra_inputs = vec![monaco_pbf()];
    assert!(refused(&merged).contains("together with other extracts"));
    let mut routes = request(&parts, &output, bounds.clone());
    let schema = "schema_name: Routes\nsources:\n  osm: {type: osm, relations: {type: route}}\n\
                  layers:\n- id: route\n  features:\n  - {source: osm, geometry: line}\n";
    routes.schema = TileSchema::Custom(Arc::new(Schema::from_yaml(schema).unwrap()));
    let error = compile_basemap(&routes, |_| {}, || false).unwrap_err();
    assert!(error.to_string().contains("split extract"), "{error}");
    let other = request(dir.path(), &output, bounds);
    assert!(refused(&other).contains("not a split extract"));

    let again = split(&monaco_pbf(), &parts, 4).unwrap_err();
    assert!(again.to_string().contains("refusing to replace"), "{again}");
    let many = split(&monaco_pbf(), &dir.path().join("many"), 65).unwrap_err();
    assert!(many.to_string().contains("1 to 64"), "{many}");
    let cancelled = run_pbf_split(
        &PbfSplitRequest {
            input: monaco_pbf(),
            output: dir.path().join("cancelled"),
            parts: None,
            threads: Some(1),
        },
        &mut |_, _, _| {},
        &|| true,
    );
    assert!(matches!(cancelled, Err(CompileError::Cancelled)));
    let left = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(left, ["monaco"]);
}

#[test]
fn the_command_line_splits_and_compiles() {
    let dir = tempfile::tempdir().unwrap();
    let run = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_osm-tile-compiler"))
            .args(arguments)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        String::from_utf8(output.stdout).unwrap()
    };
    let monaco = monaco_pbf().canonicalize().unwrap();
    let report = run(&[
        "pbf-split",
        monaco.to_str().unwrap(),
        "--output",
        "parts",
        "--parts",
        "3",
        "--json",
    ]);
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["parts"], 3);
    run(&[
        "compile",
        "parts",
        "--output",
        "out.pmtiles",
        "--sources",
        "none",
        "--omit-sources",
        "all",
        "--bounds",
        "7.41",
        "43.73",
        "7.42",
        "43.74",
    ]);
    assert!(dir.path().join("out.pmtiles").is_file());
}
