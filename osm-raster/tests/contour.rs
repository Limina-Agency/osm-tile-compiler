//! Contour lines end to end: the synthetic UTM plane becomes vector tiles
//! whose every vertex lies where the surface has the line's height.
#![cfg(feature = "raster")]

mod common;

use common::{EPSG, HOLE, NORTH, PIXEL, SIZE, WEST, height, write_fixture};
use fast_mvt::{MvtGeometry, MvtReaderRef, MvtValueRef};
use osm_raster::archive::ArchiveFormat;
use osm_raster::contour::{ContourOptions, Intervals, run};
use osm_raster::crs::{Crs, mercator_to_lonlat};
use osm_raster::mercator::Tile;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

/// The plane's steepest slope, metres a metre.
const SLOPE: f64 = 0.058_309_5;

fn options(dir: &Path, output: &str) -> ContourOptions {
    ContourOptions {
        sources: vec![dir.join("utm.tif").to_string_lossy().into_owned()],
        output: dir.join(output),
        scratch: Some(dir.to_owned()),
        min_zoom: 11,
        max_zoom: 13,
        intervals: Intervals::Fixed {
            minor: 20.0,
            major: 100.0,
        },
        name: Some("contours".into()),
        ..ContourOptions::default()
    }
}

/// Every tile of an MBTiles archive, by XYZ coordinates, ungzipped.
fn read_mbtiles(path: &Path) -> Vec<(Tile, Vec<u8>)> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")
        .unwrap();
    statement
        .query_map([], |row| {
            let z: u8 = row.get(0)?;
            let x: u32 = row.get(1)?;
            let tms: u32 = row.get(2)?;
            let gzipped: Vec<u8> = row.get(3)?;
            let mut mvt = Vec::new();
            flate2::read::GzDecoder::new(&gzipped[..])
                .read_to_end(&mut mvt)
                .unwrap();
            Ok((Tile::new(z, x, (1 << z) - 1 - tms), mvt))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn metadata(path: &Path, name: &str) -> String {
    let db = rusqlite::Connection::open(path).unwrap();
    db.query_row("SELECT value FROM metadata WHERE name = ?1", [name], |r| {
        r.get(0)
    })
    .unwrap()
}

/// A line's vertices in MVT units, and its `ele` and `level`.
struct Line {
    vertices: Vec<(i32, i32)>,
    ele: i64,
    level: i64,
}

fn lines(mvt: &[u8]) -> Vec<Line> {
    let reader = MvtReaderRef::new(mvt).unwrap();
    let mut out = Vec::new();
    for layer in reader.layers() {
        assert_eq!(layer.name(), "contour");
        assert_eq!(layer.extent(), 4096);
        for feature in layer.features() {
            let (mut ele, mut level) = (None, None);
            for property in feature.properties() {
                let (key, value) = property.unwrap();
                let MvtValueRef::SInt(value) = value else {
                    panic!("{key} is {value:?}");
                };
                match key {
                    "ele" => ele = Some(value),
                    "level" => level = Some(value),
                    other => panic!("unexpected property {other}"),
                }
            }
            let strings = match feature.geometry().unwrap() {
                MvtGeometry::LineString(l) => vec![l],
                MvtGeometry::MultiLineString(m) => m.0,
                other => panic!("not a line: {other:?}"),
            };
            for string in strings {
                assert!(string.0.len() >= 2);
                out.push(Line {
                    vertices: string.0.iter().map(|c| (c.x, c.y)).collect(),
                    ele: ele.unwrap(),
                    level: level.unwrap(),
                });
            }
        }
    }
    out
}

#[test]
fn a_plane_gives_lines_at_their_heights() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let options = options(dir.path(), "contours.mbtiles");
    let report = run(&options, &|_| {}, &|| false).unwrap();
    assert_eq!(report.archive, ArchiveFormat::Mbtiles);
    assert_eq!((report.min_zoom, report.max_zoom), (11, 13));
    let tiles = read_mbtiles(&options.output);
    assert_eq!(tiles.len() as u64, report.tiles);

    // The metadata names the layer and its fields, as styles need.
    assert_eq!(metadata(&options.output, "format"), "pbf");
    let json: serde_json::Value = serde_json::from_str(&metadata(&options.output, "json")).unwrap();
    let layer = &json["vector_layers"][0];
    assert_eq!(layer["id"], "contour");
    assert!(layer["fields"]["ele"].is_string(), "{layer}");
    assert!(layer["fields"]["level"].is_string(), "{layer}");

    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let mut heights = BTreeSet::new();
    let (mut vertices, mut worst, mut count) = (0, 0f64, 0u64);
    for (tile, mvt) in &tiles {
        let [west, _, _, north] = tile.bounds();
        let unit = Tile::size_m(tile.z) / 4096.0;
        for line in lines(mvt) {
            count += 1;
            assert_eq!(line.ele % 20, 0, "{tile}: {}", line.ele);
            assert_eq!(line.level, i64::from(line.ele % 100 == 0), "{tile}");
            heights.insert(line.ele);
            for (x, y) in line.vertices {
                // Lines reach 64 units (4 px) past the tile edge, no more.
                assert!((-64..=4160).contains(&x) && (-64..=4160).contains(&y));
                let (lon, lat) =
                    mercator_to_lonlat(west + f64::from(x) * unit, north - f64::from(y) * unit);
                let (east, northing) = utm.from_lonlat(lon, lat).unwrap();
                let (c, r) = ((east - WEST) / PIXEL, (NORTH - northing) / PIXEL);
                // Nothing is traced where there is no data.
                assert!(
                    c > -1.0 && r > -1.0 && c < SIZE as f64 + 1.0 && r < SIZE as f64 + 1.0,
                    "{tile}: a vertex outside the raster, at {c} {r}"
                );
                assert!(
                    c > HOLE as f64 - 1.0 || r > HOLE as f64 - 1.0,
                    "{tile}: a vertex in the hole, at {c} {r}"
                );
                // The distance to the true line, in the tile's pixels.
                let error = (height(east, northing) - line.ele as f64).abs();
                let pixel = Tile::size_m(tile.z) / 256.0 * lat.to_radians().cos();
                worst = worst.max(error / SLOPE / pixel);
                vertices += 1;
            }
        }
    }
    assert_eq!(count, report.lines);
    // A plane's lines are nearly straight, so few vertices survive.
    assert!(vertices > 500, "{vertices}");
    // Simplifying moves a vertex up to half a pixel off the line; marching
    // squares, the warp and the MVT grid add a little.
    assert!(worst < 0.8, "{worst} px");
    // Every multiple of 20 between the plane's lowest point beside the hole
    // (836 m) and its highest, in the far corner (1760 m, which no line
    // reaches).
    let expected: BTreeSet<i64> = (42..=87).map(|k| k * 20).collect();
    assert_eq!(heights, expected);
}

#[test]
fn output_is_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut archives = Vec::new();
    for (threads, name) in [(1, "a.pmtiles"), (4, "b.pmtiles")] {
        let mut options = options(dir.path(), name);
        options.threads = Some(threads);
        options.intervals = Intervals::Auto;
        run(&options, &|_| {}, &|| false).unwrap();
        archives.push(std::fs::read(&options.output).unwrap());
    }
    assert!(archives[0] == archives[1], "the archives differ");
}

#[test]
fn cancelling_leaves_no_archive() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let options = options(dir.path(), "contours.pmtiles");
    assert!(run(&options, &|_| {}, &|| true).is_err());
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["utm.tif"]);
}
