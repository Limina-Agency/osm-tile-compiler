//! End-to-end test of the GeoParquet feature export: Monaco compiled with
//! `features`, whose files hold every rendered feature and do not depend on
//! the threads, and the features read back out of the compiled archive.
#![cfg(feature = "geoparquet")]

use osm_tile_compiler::features::{
    FeatureExport, FeatureQuery, read_archive_features, write_archive_features,
};
use osm_tile_compiler::{BasemapRequest, CompileBounds, CompileError, compile_basemap};
#[allow(dead_code)]
mod common;

use common::{monaco_pbf, synthetic_sources};
use parquet::file::reader::{FileReader, SerializedFileReader};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// Compiles Monaco on `threads` threads with its features in `name`.
fn compile(dir: &Path, threads: usize, name: &str) -> (PathBuf, PathBuf) {
    let sources = dir.join("sources");
    if !sources.exists() {
        synthetic_sources(&sources);
    }
    let archive = dir.join(format!("{name}.pmtiles"));
    let features = dir.join(name);
    let mut request = BasemapRequest::new(
        monaco_pbf(),
        &archive,
        &sources,
        dir.join(format!("{name}-temp")),
    );
    request.threads = threads;
    request.features = Some(FeatureExport::new(&features));
    let result = compile_basemap(&request, |_| {}, || false).unwrap();
    let report = result.result.features.expect("the features were asked for");
    assert_eq!(report.directory, features);
    assert!(report.features > 0);
    assert_eq!(
        report.features,
        report.layers.iter().map(|l| l.features).sum::<u64>()
    );
    for layer in &report.layers {
        assert_eq!(
            layer.file,
            features.join(format!("{}.parquet", layer.layer))
        );
        assert_eq!(layer.bytes, fs::metadata(&layer.file).unwrap().len());
        let reader = SerializedFileReader::new(File::open(&layer.file).unwrap()).unwrap();
        assert_eq!(
            reader.metadata().file_metadata().num_rows() as u64,
            layer.features
        );
    }
    assert!(!dir.join(format!("{name}.part")).exists());
    (archive, features)
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                fs::read(&path).unwrap(),
            )
        })
        .collect()
}

#[test]
fn compiled_features_are_geoparquet_independent_of_threads() {
    let dir = tempfile::tempdir().unwrap();
    let (archive, one) = compile(dir.path(), 1, "one");
    let (_, three) = compile(dir.path(), 3, "three");
    let (one, three) = (files(&one), files(&three));
    assert!(one.contains_key("building.parquet"), "{:?}", one.keys());
    assert!(one.contains_key("transportation.parquet"));
    assert_eq!(
        one.keys().collect::<Vec<_>>(),
        three.keys().collect::<Vec<_>>()
    );
    for (name, bytes) in &one {
        assert!(
            bytes == &three[name],
            "{name} differs between 1 and 3 threads"
        );
    }

    // The GeoParquet metadata.
    let reader =
        SerializedFileReader::new(File::open(dir.path().join("one/poi.parquet")).unwrap()).unwrap();
    let metadata = reader.metadata().file_metadata();
    let geo = metadata
        .key_value_metadata()
        .unwrap()
        .iter()
        .find(|kv| kv.key == "geo")
        .and_then(|kv| kv.value.clone())
        .unwrap();
    let geo: serde_json::Value = serde_json::from_str(&geo).unwrap();
    assert_eq!(geo["version"], "1.1.0");
    assert_eq!(geo["primary_column"], "geometry");
    assert_eq!(geo["columns"]["geometry"]["encoding"], "WKB");
    assert_eq!(geo["columns"]["geometry"]["geometry_types"][0], "Point");
    let bbox = geo["columns"]["geometry"]["bbox"].as_array().unwrap();
    let west = bbox[0].as_f64().unwrap();
    assert!((7.3..7.5).contains(&west), "{bbox:?}");
    let columns: Vec<String> = metadata
        .schema_descr()
        .root_schema()
        .get_fields()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    for column in [
        "id", "min_zoom", "max_zoom", "geometry", "bbox", "class", "name",
    ] {
        assert!(
            columns.iter().any(|c| c == column),
            "{column} in {columns:?}"
        );
    }

    // A directory that exists is not replaced.
    let mut request = BasemapRequest::new(
        monaco_pbf(),
        dir.path().join("again.pmtiles"),
        dir.path().join("sources"),
        dir.path().join("again-temp"),
    );
    request.features = Some(FeatureExport::new(dir.path().join("one")));
    assert!(matches!(
        compile_basemap(&request, |_| {}, || false),
        Err(CompileError::InvalidRequest(_))
    ));

    // The archive's own features, read back.
    let read = read_archive_features(&archive, &FeatureQuery::default(), 2, || false).unwrap();
    assert_eq!(read.zoom, 14);
    assert!(read.tiles > 0);
    assert!(read.features.iter().any(|f| f.layer == "building"));
    assert!(read.features.iter().all(|f| f.zoom == 14));
    let mut query = FeatureQuery::default();
    query.zoom = Some(12);
    query.layers = vec!["water".into(), "poi".into()];
    query.bounds = Some(CompileBounds::new(43.75, 43.72, 7.44, 7.40));
    let some = read_archive_features(&archive, &query, 2, || false).unwrap();
    assert_eq!(some.zoom, 12);
    assert!(!some.features.is_empty());
    assert!(
        some.features
            .iter()
            .all(|f| f.layer == "water" || f.layer == "poi")
    );
    // Cut to their tiles, points are never repeated; uncut, buffers repeat.
    let mut uncut = query.clone();
    uncut.clip = false;
    let uncut = read_archive_features(&archive, &uncut, 2, || false).unwrap();
    assert!(uncut.features.len() >= some.features.len());

    // Written as GeoParquet, the same on any number of threads.
    let a = dir.path().join("archive-a");
    let b = dir.path().join("archive-b");
    let report = write_archive_features(
        &archive,
        &FeatureExport::new(&a),
        &FeatureQuery::default(),
        1,
        || false,
    )
    .unwrap();
    assert_eq!(report.features as usize, read.features.len());
    write_archive_features(
        &archive,
        &FeatureExport::new(&b),
        &FeatureQuery::default(),
        3,
        || false,
    )
    .unwrap();
    assert_eq!(files(&a), files(&b));
    assert!(matches!(
        write_archive_features(
            &archive,
            &FeatureExport::new(&a),
            &FeatureQuery::default(),
            1,
            || false
        ),
        Err(CompileError::InvalidRequest(_))
    ));
}
