//! Kits: one area as one signed directory, written by the command line and
//! the library from the Monaco fixture and a synthetic elevation raster,
//! checked, and served.
#![cfg(feature = "raster")]

#[allow(dead_code)]
mod common;

use common::monaco_pbf;
use geotiff_writer::GeoTiffBuilder;
use ndarray::Array2;
use osm_tile_compiler::{
    CompileError, KIT_MANIFEST, KitManifest, KitRequest, KitTerrain, MergeCacheOptions,
    RasterSource, ServeRequest, SupplementalDataset, TileSchema, TileServer, run_kit, verify_kit,
};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_osm-tile-compiler");

/// Elevation around Monaco: a slope of `rise` metres to the east.
fn write_dem(path: &Path, rise: f64) {
    let size = 128;
    let data = Array2::from_shape_fn((size, size), |(_, col)| {
        (23.0 + rise * col as f64 / size as f64) as f32
    });
    GeoTiffBuilder::new(size as u32, size as u32)
        .epsg(4326)
        .pixel_scale(0.1 / size as f64, 0.1 / size as f64)
        .origin(7.38, 43.79)
        .write_2d(path, data.view())
        .unwrap();
}

/// A glyph and sprite mirror holding only the first Latin range.
fn write_mirror(mirror: &Path) -> (String, String) {
    for font in ["Noto Sans Regular", "Noto Sans Bold", "Noto Sans Italic"] {
        fs::create_dir_all(mirror.join(font)).unwrap();
        fs::write(mirror.join(font).join("0-255.pbf"), b"glyphs").unwrap();
    }
    fs::write(mirror.join("sprite.json"), b"{}").unwrap();
    fs::write(mirror.join("sprite.png"), b"png").unwrap();
    let place = |name: &str| mirror.join(name).to_string_lossy().into_owned();
    (place("{fontstack}/{range}.pbf"), place("sprite"))
}

/// A kit of the harbour in `<dir>/kit`, quick to make.
fn small_request(dir: &Path) -> KitRequest {
    let (glyphs, sprite) = write_mirror(&dir.join("mirror"));
    let mut request = KitRequest::new(
        monaco_pbf(),
        dir.join("kit"),
        dir.join("sources"),
        dir.join("temp"),
    );
    request.glyphs = glyphs;
    request.sprite = sprite;
    request.basemap.omit_sources = SupplementalDataset::ALL.to_vec();
    request.basemap.zoom = osm_tile_compiler::ZoomRange::new(12, 14).unwrap();
    request.basemap.threads = 2;
    request
}

fn command(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Serves `request` while `client` runs with the server's address.
fn while_serving(request: &ServeRequest, client: impl FnOnce(&str)) {
    let server = TileServer::bind(request).unwrap();
    let address = server.local_addr().to_string();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let running = scope.spawn(|| server.run(|| stop.load(Ordering::Relaxed)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| client(&address)));
        stop.store(true, Ordering::Relaxed);
        running.join().unwrap().unwrap();
        result.unwrap();
    });
}

fn get(address: &str, path: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&response[..split]);
    assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
    response[split + 4..].to_vec()
}

#[test]
fn one_command_writes_a_signed_kit_that_verifies_searches_and_serves() {
    let temp = tempfile::tempdir().unwrap();
    let path = |name: &str| temp.path().join(name);
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let (glyphs, sprite) = write_mirror(&path("mirror"));
    write_dem(&path("dem.tif"), 600.0);
    for key in ["team.key", "other.key"] {
        assert!(command(&["keygen", &text(path(key))]).status.success());
    }
    let kit = path("monaco-kit");
    let args = [
        "kit",
        &text(monaco_pbf()),
        "--output",
        &text(kit.clone()),
        "--omit-sources",
        "all",
        "--threads",
        "2",
        "--dem",
        &text(path("dem.tif")),
        "--sign",
        &text(path("team.key")),
        "--name",
        "Monaco sector",
        "--glyphs",
        &glyphs,
        "--sprite",
        &sprite,
        "--json",
    ];
    let output = command(&args);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("with the sar layer"), "{log}");
    assert!(log.contains("Signed by "), "{log}");
    assert_eq!(
        names(&kit),
        [
            "basemap-search.idx",
            "basemap.pmtiles",
            "contours.pmtiles",
            "manifest.json",
            "manifest.json.sig",
            "style",
            "terrain.pmtiles",
        ]
    );
    assert_eq!(
        names(temp.path()),
        [
            "dem.tif",
            "mirror",
            "monaco-kit",
            "other.key",
            "other.key.pub",
            "team.key",
            "team.key.pub",
        ],
        "nothing else is left behind"
    );

    let manifest = read_json(&kit.join(KIT_MANIFEST));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["manifest"], manifest);
    assert_eq!(manifest["name"], "Monaco sector");
    assert_eq!(manifest["basemap"]["sar"], true);
    assert_eq!(manifest["basemap"]["maxZoom"], 14);
    assert_eq!(manifest["searchIndex"], "basemap-search.idx");
    assert_eq!(manifest["terrain"]["encoding"], "terrarium");
    assert_eq!(manifest["contours"]["layer"], "contour");
    assert_eq!(manifest["style"]["path"], "style/style.json");
    let files = manifest["files"].as_array().unwrap();
    let total: u64 = files.iter().map(|f| f["bytes"].as_u64().unwrap()).sum();
    assert!(report["bytes"].as_u64().unwrap() > total);
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "style/fonts/Noto Sans Regular/0-255.pbf")
    );

    // The style draws everything from the kit, by relative URLs.
    let style = read_json(&kit.join("style/style.json"));
    let urls: Vec<&str> = style["sources"]
        .as_object()
        .unwrap()
        .values()
        .map(|source| source["url"].as_str().unwrap())
        .collect();
    for archive in ["basemap", "terrain", "contours"] {
        let url = format!("pmtiles://{archive}.pmtiles");
        assert!(urls.contains(&url.as_str()), "{urls:?}");
    }
    let layers = style["layers"].as_array().unwrap();
    for (key, value) in [
        ("type", "hillshade"),
        ("source-layer", "contour"),
        ("source-layer", "sar"),
    ] {
        assert!(layers.iter().any(|layer| layer[key] == value), "{value}");
    }

    let output = command(&["search", &text(kit.join("basemap-search.idx")), "monaco"]);
    assert!(output.status.success() && !output.stdout.is_empty());

    // Its check, with and without a key to trust.
    let verify = |more: &[&str]| {
        let directory = text(kit.clone());
        command(&[&["verify-kit", &directory], more].concat())
    };
    let team = text(path("team.key.pub"));
    let output = verify(&["--trusted-key", &team]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("a trusted key"), "{log}");
    let output = verify(&["--trusted-key", &text(path("other.key.pub"))]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));

    // An existing kit is never replaced.
    let output = command(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("already exists"));

    let mut request = ServeRequest::new(Vec::new(), "127.0.0.1:0");
    request.add_kit(&kit).unwrap();
    while_serving(&request, |address| {
        let style: Value = serde_json::from_slice(&get(address, "/styles/basemap.json")).unwrap();
        let mut urls: Vec<String> = style["sources"]
            .as_object()
            .unwrap()
            .values()
            .map(|source| source["url"].as_str().unwrap().to_owned())
            .collect();
        urls.sort();
        urls.dedup();
        assert_eq!(
            urls,
            ["basemap", "contours", "terrain"]
                .map(|name| format!("http://{address}/tiles/{name}.json"))
        );
        for url in urls {
            let tilejson: Value =
                serde_json::from_slice(&get(address, url.split(address).nth(1).unwrap())).unwrap();
            assert!(tilejson["tiles"][0].is_string(), "{tilejson}");
        }
    });

    // A file nobody vouches for is named; a changed one fails the check.
    fs::write(kit.join("notes.txt"), "bring rope").unwrap();
    let output = verify(&[]);
    assert!(output.status.success());
    assert!(stderr(&output).contains("notes.txt is not part of the kit"));
    let mut index = fs::read(kit.join("basemap-search.idx")).unwrap();
    *index.last_mut().unwrap() ^= 1;
    fs::write(kit.join("basemap-search.idx"), index).unwrap();
    fs::remove_file(kit.join("style/sprite.png")).unwrap();
    let output = verify(&[]);
    let log = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{log}");
    assert!(log.contains("basemap-search.idx was changed"), "{log}");
    assert!(log.contains("style/sprite.png is missing"), "{log}");
}

#[test]
fn a_changed_manifest_fails_the_signature() {
    let temp = tempfile::tempdir().unwrap();
    let mut request = small_request(temp.path());
    let key = osm_tile_compiler::archive::SecretKey::generate().unwrap();
    request.sign_with = Some(key.clone());
    let report = run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert_eq!(report.signed_by, Some(key.public_key().to_hex()));
    assert!(report.manifest.terrain.is_none());

    let check =
        |trusted: &[_]| verify_kit(&request.directory, trusted, &mut |_, _, _| {}, &|| false);
    let verified = check(&[key.public_key()]).unwrap();
    assert!(verified.trusted && verified.unlisted.is_empty());
    assert_eq!(verified.manifest, report.manifest);

    let manifest = request.directory.join(KIT_MANIFEST);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        text.replace("\"name\": \"kit\"", "\"name\": \"kat\""),
    )
    .unwrap();
    assert!(check(&[]).is_err());

    // Unsigned kits pass only when no signature is asked for.
    fs::write(&manifest, text).unwrap();
    fs::remove_file(request.directory.join("manifest.json.sig")).unwrap();
    assert!(check(&[]).unwrap().signed_by.is_empty());
    let error = check(&[key.public_key()]).unwrap_err();
    assert!(error.message().contains("not signed"), "{error}");
}

#[test]
fn the_same_inputs_give_the_same_kit() {
    let temp = tempfile::tempdir().unwrap();
    let mut request = small_request(temp.path());
    request.name = Some("Harbour".into());
    let first = run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap();
    request.directory = temp.path().join("again");
    let again = run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert_eq!(first.manifest, again.manifest);
}

#[test]
fn a_flat_area_has_terrain_without_contours() {
    let temp = tempfile::tempdir().unwrap();
    let dem = temp.path().join("flat.tif");
    write_dem(&dem, 0.0);
    let mut request = small_request(temp.path());
    let mut terrain = KitTerrain::new(vec![RasterSource::new(dem.to_string_lossy())]);
    terrain.attribution = Some("© Survey".into());
    request.terrain = Some(terrain);
    let report = run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap();
    assert!(report.contours.is_none() && report.manifest.contours.is_none());
    assert!(report.manifest.terrain.is_some());
    assert!(!request.directory.join("contours.pmtiles").exists());
    let style = fs::read_to_string(request.directory.join("style/style.json")).unwrap();
    assert!(style.contains("terrain.pmtiles") && !style.contains("contours.pmtiles"));
    let license = fs::read_to_string(request.directory.join("style/LICENSE.md")).unwrap();
    assert!(style.contains("© Survey") && license.contains("© Survey"));
}

#[test]
fn a_stopped_or_failed_kit_leaves_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let mut request = small_request(temp.path());
    let error = run_kit(&request, &mut |_, _, _| {}, &|| true).unwrap_err();
    assert!(matches!(error, CompileError::Cancelled), "{error}");
    assert_eq!(names(temp.path()), ["mirror"]);

    // After the compile, at the style.
    request.sprite = temp.path().join("nowhere").to_string_lossy().into_owned();
    request.glyphs = "/nowhere/{fontstack}/{range}.pbf".into();
    let _ = run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap_err();
    assert!(!request.directory.exists());
    assert!(!temp.path().join("kit.part").exists());
}

#[test]
fn requests_a_kit_cannot_meet_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let refused = |change: &dyn Fn(&mut KitRequest), expected: &str| {
        let mut request = small_request(temp.path());
        change(&mut request);
        let error = request.validate().unwrap_err();
        assert!(matches!(error, CompileError::InvalidRequest(_)), "{error}");
        assert!(error.message().contains(expected), "{error}");
    };
    refused(
        &|r| r.basemap.schema = TileSchema::from_name_or_path("shortbread").unwrap(),
        "OpenMapTiles",
    );
    refused(&|r| r.basemap.resume = true, "resumable");
    refused(
        &|r| {
            r.basemap.merge_cache = MergeCacheOptions::default();
            r.basemap.merge_cache.write = true;
        },
        "merge cache",
    );
    refused(&|r| r.directory = temp.path().into(), "already exists");
    refused(
        &|r| {
            r.basemap.area.bounds = Some(osm_tile_compiler::CompileBounds::new(
                10.0, 0.0, -179.0, 179.0,
            ));
            r.terrain = Some(KitTerrain::new(vec![RasterSource::new("dem.tif")]));
        },
        "antimeridian",
    );
}

#[test]
fn manifests_that_leave_the_kit_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let request = small_request(temp.path());
    run_kit(&request, &mut |_, _, _| {}, &|| false).unwrap();
    let path = request.directory.join(KIT_MANIFEST);
    let good = read_json(&path);
    let refused = |change: &dyn Fn(&mut Value), expected: &str| {
        let mut manifest = good.clone();
        change(&mut manifest);
        fs::write(&path, manifest.to_string()).unwrap();
        let error = KitManifest::read(&request.directory).unwrap_err();
        assert!(error.message().contains(expected), "{error}");
    };
    refused(&|m| m["files"][0]["path"] = "../secret".into(), "leaves");
    refused(
        &|m| m["basemap"]["path"] = "/etc/passwd".into(),
        "not among",
    );
    refused(&|m| m["version"] = 2.into(), "version is 2");
    refused(&|m| m["format"] = "something".into(), "not a kit");
}

#[test]
fn usage_errors_exit_with_2() {
    for (args, expected) in [
        (&["kit"][..], "kit needs an input PBF or --area"),
        (&["kit", "a.pbf"], "kit needs --output <DIR>"),
        (
            &["kit", "--output", "k"],
            "kit needs an input PBF or --area",
        ),
        (&["kit", "a.pbf", "--output", "k"], "kit needs --sources"),
        (
            &["kit", "a.pbf", "--output", "k", "--format", "mbtiles"],
            "unknown kit option '--format'",
        ),
        (
            &["kit", "a.pbf", "--output", "k", "--no-contours"],
            "need --dem",
        ),
        (
            &["kit", "a.pbf", "--output", "k", "--dem", "a.tif,offset=x"],
            "--dem: ",
        ),
        (
            &["kit", "a.pbf", "--output", "k", "--frob"],
            "unknown kit option '--frob'",
        ),
        (&["verify-kit"], "verify-kit needs a kit's directory"),
        (&["verify-kit", "a", "b"], "takes one kit"),
        (&["verify-kit", "a", "--frob"], "unknown verify-kit option"),
    ] {
        let output = command(args);
        let log = stderr(&output);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {log}");
        assert!(log.contains(expected), "{args:?}: {log}");
    }
}
