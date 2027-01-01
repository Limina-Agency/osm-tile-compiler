//! Shard mode (`BasemapRequest::shards`, `compile --shards`): the archive must
//! be the one an ordinary compile writes, byte for byte, for Monaco and for a
//! synthetic extract whose objects reach over shards that hold none of their
//! nodes, and the shards must leave nothing behind.

#[path = "common/mod.rs"]
#[allow(dead_code)]
mod common;
#[path = "common/pbf.rs"]
mod pbf;

use common::{monaco_pbf, synthetic_sources};
use osm_tile_compiler::{
    Area, BasemapOutput, BasemapRequest, CompileBounds, CompileError, CompileStage,
    PbfSplitRequest, ReadScope, ResourcePlan, Shards, SupplementalDataset, checkpoint_directory,
    compile_basemap, run_pbf_split,
};
use pbf::{Tags, write_pbf, write_wide_extract};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn request(input: &Path, output: &Path, shards: Option<Shards>) -> BasemapRequest {
    let temp = output.with_extension("temp");
    let mut request = BasemapRequest::new(input, output, PathBuf::new(), temp);
    request.threads = 2;
    request.omit_sources = SupplementalDataset::ALL.to_vec();
    request.shards = shards;
    request
}

fn compile(request: &BasemapRequest) -> BasemapOutput {
    let output = compile_basemap(request, |_| {}, || false).unwrap();
    assert!(!request.temp_dir.exists(), "scratch left");
    output
}

/// Compiles `input` whole and in each of `counts` shards and checks that the
/// archives, the counts and the warnings are the same.
fn assert_same_archives(input: &Path, dir: &Path, counts: &[usize]) -> BasemapOutput {
    let whole = compile(&request(input, &dir.join("whole.pmtiles"), None));
    assert_eq!(whole.result.shards, None);
    for &count in counts {
        let path = dir.join(format!("shards-{count}.pmtiles"));
        let sharded = compile(&request(input, &path, Some(Shards::Count(count))));
        let read = sharded.result.shards.expect("a sharded compile says so");
        assert!((2..=count).contains(&read.count), "{read:?} of {count}");
        assert!(
            fs::read(&path).unwrap() == fs::read(&whole.archive).unwrap(),
            "{count} shards: the archive differs"
        );
        let (a, b) = (&sharded.result, &whole.result);
        assert_eq!(a.sources_processed, b.sources_processed, "{count} shards");
        assert_eq!(a.profile_features, b.profile_features, "{count} shards");
        assert_eq!(a.warnings, b.warnings, "{count} shards");
        assert_eq!(a.osm_data, b.osm_data, "{count} shards");
    }
    whole
}

#[test]
fn monaco_in_shards_is_the_same_archive() {
    let dir = tempfile::tempdir().unwrap();
    assert_same_archives(&monaco_pbf(), dir.path(), &[2, 5, 64]);
}

#[test]
fn objects_reaching_over_shards_are_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = dir.path().join("wide.osm.pbf");
    write_wide_extract(&pbf);
    let whole = assert_same_archives(&pbf, dir.path(), &[2, 9, 16]);
    assert!(whole.result.tiles > 100, "{}", whole.result.tiles);
}

/// Objects that lack parts are skipped, and counted once however many shards
/// hold them.
#[test]
fn incomplete_objects_are_counted_once() {
    const CAFE: Tags = &[("amenity", "cafe"), ("name", "Cafe")];
    let dir = tempfile::tempdir().unwrap();
    let pbf = dir.path().join("incomplete.osm.pbf");
    let nodes: Vec<(i64, f64, f64, Tags)> = (0..16)
        .map(|n| {
            let (column, row) = ((n / 4) as f64, (n % 4) as f64);
            (1 + n, 20.0 + column / 10.0, 50.0 + row / 10.0, CAFE)
        })
        .collect();
    write_pbf(
        &pbf,
        [19.9, 49.9, 20.5, 50.5],
        &nodes,
        &[
            // Across the grid by way of a node the extract lacks.
            (1, &[1, 6, 99, 11, 16], &[("highway", "primary")]),
            // Two sides of a square, which make no ring.
            (2, &[1, 4], &[]),
            (3, &[4, 16], &[]),
            // None of its nodes is there.
            (4, &[95, 96, 1095], &[("highway", "primary")]),
            // Two areas in opposite corners.
            (5, &[1, 2, 5, 1], &[]),
            (6, &[16, 15, 12, 16], &[]),
        ],
        &[
            (
                1,
                &[(2, "outer"), (3, "outer"), (77, "outer")],
                &[("type", "multipolygon"), ("natural", "water")],
            ),
            // Its member is a way without nodes.
            (
                2,
                &[(4, "outer")],
                &[("type", "multipolygon"), ("natural", "water")],
            ),
            // Complete, but the shard of its subarea holds it without its way.
            (
                3,
                &[(5, "outer"), (4, "subarea")],
                &[
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "4"),
                ],
            ),
            (
                4,
                &[(6, "outer")],
                &[
                    ("type", "boundary"),
                    ("boundary", "administrative"),
                    ("admin_level", "6"),
                ],
            ),
        ],
    );
    let whole = assert_same_archives(&pbf, dir.path(), &[2, 4, 16]);
    let warnings = whole.result.warnings.join("\n");
    assert!(
        warnings.contains("2 ways with nodes missing") && warnings.contains("2 relations whose"),
        "{warnings}"
    );
}

/// Everything beside the OSM data goes with shards as without: the
/// supplemental datasets, another extract merged in, the sar layer, bounds,
/// building levels and the search index.
#[test]
fn shards_go_with_the_other_options() {
    let dir = tempfile::tempdir().unwrap();
    let sources = dir.path().join("sources");
    synthetic_sources(&sources);
    let copy = dir.path().join("monaco-copy.osm.pbf");
    fs::copy(monaco_pbf(), &copy).unwrap();
    let outputs = [None, Some(Shards::Count(4))].map(|shards| {
        let name = if shards.is_some() { "shards" } else { "whole" };
        let path = dir.path().join(name).join("out.pmtiles");
        let mut request = request(&monaco_pbf(), &path, shards);
        request.extra_inputs = vec![copy.clone()];
        request.sources.clone_from(&sources);
        request.omit_sources = Vec::new();
        request.area = Area::bounds(CompileBounds::new(43.75, 43.725, 7.44, 7.41));
        request.sar = true;
        request.building_levels = true;
        request.search_index = true;
        let output = compile(&request);
        let (levels, _) = output.building_levels.expect("building levels");
        let (index, _) = output.search_index.expect("a search index");
        [output.archive, levels, index].map(|file| fs::read(file).unwrap())
    });
    assert!(outputs[0] == outputs[1]);
    // The extracts given are left alone.
    assert!(copy.is_file());
}

#[test]
fn progress_covers_the_split_and_every_shard() {
    let dir = tempfile::tempdir().unwrap();
    let request = request(
        &monaco_pbf(),
        &dir.path().join("out.pmtiles"),
        Some(Shards::Count(3)),
    );
    let seen = RefCell::new(Vec::new());
    compile_basemap(&request, |p| seen.borrow_mut().push(p.clone()), || false).unwrap();
    let seen = seen.into_inner();
    let mut stages: Vec<_> = seen.iter().map(|p| p.stage).collect();
    stages.dedup();
    assert_eq!(
        stages,
        [
            CompileStage::SplitExtract,
            CompileStage::ReadSources,
            CompileStage::IndexOsm,
            CompileStage::ReadOsm,
            CompileStage::WriteTiles,
        ]
    );
    for shard in 1..=3 {
        let message = format!("Reading shard {shard} of 3");
        assert!(seen.iter().any(|p| p.message == message), "{message}");
    }
    assert!(
        seen.is_sorted_by(|a, b| a.overall <= b.overall),
        "{seen:#?}"
    );
}

/// A compile stopped while it reads continues from its shards, whatever
/// shards it asks for then, and writes the same archive.
#[test]
fn a_cancelled_compile_resumes_from_its_shards() {
    let dir = tempfile::tempdir().unwrap();
    let whole = compile(&request(
        &monaco_pbf(),
        &dir.path().join("whole.pmtiles"),
        None,
    ));
    let whole = fs::read(whole.archive).unwrap();
    for (name, cancel_at, again, shards_read) in [
        // Nothing is recorded yet.
        ("split", "Splitting the extract into 3 shards", None, None),
        ("first", "Reading shard 1 of 3", Some(3), Some(3)),
        ("second", "Reading shard 2 of 3", Some(5), Some(3)),
        ("third", "Reading shard 3 of 3", None, Some(3)),
    ] {
        let path = dir.path().join(format!("{name}.pmtiles"));
        let mut request = request(&monaco_pbf(), &path, Some(Shards::Count(3)));
        request.resume = true;
        let cancel = Cell::new(false);
        let error = compile_basemap(
            &request,
            |progress| cancel.set(cancel.get() || progress.message.starts_with(cancel_at)),
            || cancel.get(),
        )
        .unwrap_err();
        assert!(matches!(error, CompileError::Cancelled), "{name}: {error}");
        let checkpoint = checkpoint_directory(&request);
        request.shards = again.map(Shards::Count);
        let output = compile_basemap(&request, |_| {}, || false).unwrap();
        assert_eq!(
            output.resumed_from,
            shards_read.map(|_| CompileStage::ReadSources),
            "{name}"
        );
        let read = output.result.shards.map(|shards| shards.count);
        assert_eq!(read, shards_read, "{name}");
        assert!(fs::read(&path).unwrap() == whole, "{name}");
        assert!(!checkpoint.exists(), "{name}: checkpoint left");
    }
}

/// A cancelled compile that is not to be resumed leaves no shards.
#[test]
fn a_cancelled_compile_removes_its_shards() {
    let dir = tempfile::tempdir().unwrap();
    for cancel_at in [CompileStage::SplitExtract, CompileStage::ReadOsm] {
        let request = request(
            &monaco_pbf(),
            &dir.path().join("out.pmtiles"),
            Some(Shards::Count(4)),
        );
        let cancel = Cell::new(false);
        let error = compile_basemap(
            &request,
            |progress| cancel.set(cancel.get() || progress.stage == cancel_at),
            || cancel.get(),
        )
        .unwrap_err();
        assert!(matches!(error, CompileError::Cancelled), "{error}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn what_shards_cannot_do_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out.pmtiles");
    let refused = |request: &BasemapRequest| match request.validate() {
        Err(CompileError::InvalidRequest(message)) => message,
        other => panic!("{other:?}"),
    };
    for count in [0, 1, 65] {
        let request = request(&monaco_pbf(), &output, Some(Shards::Count(count)));
        assert!(refused(&request).contains("2 to 64"));
    }
    let bounds = Area::bounds(CompileBounds::new(43.74, 43.73, 7.42, 7.41));
    let mut near = request(&monaco_pbf(), &output, Some(Shards::Auto));
    near.area = bounds.clone();
    near.area.read = ReadScope::NearArea;
    assert!(refused(&near).contains("leave the shards out"));
    let parts = dir.path().join("parts");
    let split = PbfSplitRequest {
        input: monaco_pbf(),
        output: parts.clone(),
        parts: Some(2),
        threads: Some(1),
    };
    run_pbf_split(&split, &mut |_, _, _| {}, &|| false).unwrap();
    let mut from_parts = request(&parts, &output, Some(Shards::Auto));
    from_parts.area = bounds;
    assert!(refused(&from_parts).contains("leave the shards out"));
}

#[test]
fn auto_reads_a_small_extract_whole() {
    let dir = tempfile::tempdir().unwrap();
    let request = request(
        &monaco_pbf(),
        &dir.path().join("out.pmtiles"),
        Some(Shards::Auto),
    );
    assert_eq!(
        ResourcePlan::for_request(&request, None).shard_count(),
        None
    );
    assert_eq!(compile(&request).result.shards, None);
}

#[test]
fn the_command_line_compiles_in_shards() {
    let dir = tempfile::tempdir().unwrap();
    let monaco = monaco_pbf().canonicalize().unwrap();
    let run = |output: &str, options: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_osm-tile-compiler"))
            .args(["compile", monaco.to_str().unwrap(), "--output", output])
            .args(["--omit-sources", "all", "--threads", "2"])
            .args(options)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        (
            result.status.code(),
            stderr,
            String::from_utf8(result.stdout).unwrap(),
        )
    };
    let (status, stderr, _) = run("planned.pmtiles", &["--shards", "3", "--plan"]);
    assert_eq!(status, Some(0), "{stderr}");
    assert!(stderr.contains("Shards: split into 3"), "{stderr}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    let (status, stderr, json) = run("shards.pmtiles", &["--shards", "3", "--json"]);
    assert_eq!(status, Some(0), "{stderr}");
    for line in [
        "Splitting the extract into 3 shards",
        "Reading shard 1 of 3",
        "Reading shard 3 of 3",
        "Read in 3 shards, split in",
    ] {
        assert!(stderr.contains(line), "{line}: {stderr}");
    }
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["shards"]["count"], 3);

    let (status, stderr, json) = run("whole.pmtiles", &["--shards", "auto", "--json"]);
    assert_eq!(status, Some(0), "{stderr}");
    assert!(!stderr.contains("Splitting"), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(json.get("shards").is_none());
    let read = |name: &str| fs::read(dir.path().join(name)).unwrap();
    assert!(read("shards.pmtiles") == read("whole.pmtiles"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

    for (options, message) in [
        (&["--shards", "1"][..], "auto or 2 to 64"),
        (&["--shards", "lots"], "auto or 2 to 64"),
        (
            &[
                "--shards",
                "2",
                "--area-only",
                "--bounds",
                "7.41",
                "43.73",
                "7.42",
                "43.74",
            ],
            "--area-only reads only what",
        ),
    ] {
        let (status, stderr, _) = run("refused.pmtiles", options);
        assert_eq!(status, Some(2), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
    }
}
