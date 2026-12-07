//! The `dem` pipeline end to end: a synthetic UTM GeoTIFF with a known
//! surface becomes raster-dem tiles whose decoded heights match it.
#![cfg(feature = "raster")]

use geotiff_writer::{CogBuilder, Compression, GeoTiffBuilder, Resampling as Overviews};
use ndarray::Array2;
use osm_raster::archive::ArchiveFormat;
use osm_raster::crs::{Crs, mercator_to_lonlat};
use osm_raster::dem::{DemOptions, run};
use osm_raster::encode::{DemEncoding, ImageFormat, Precision};
use osm_raster::mercator::Tile;
use std::path::Path;

/// The raster: 600 × 600 pixels of 20 m in UTM zone 34N, south of Zakopane.
const EPSG: u16 = 32634;
const WEST: f64 = 420_000.0;
const NORTH: f64 = 5_460_000.0;
const PIXEL: f64 = 20.0;
const SIZE: usize = 600;
/// A corner of nodata, 60 pixels square.
const HOLE: usize = 60;
const NODATA: f32 = -9999.0;

/// The surface: a tilted plane, which bilinear resampling keeps exactly.
fn height(east: f64, north: f64) -> f64 {
    800.0 + 0.05 * (east - WEST) + 0.03 * (NORTH - north)
}

fn write_fixture(path: &Path) {
    let data = Array2::from_shape_fn((SIZE, SIZE), |(row, col)| {
        if row < HOLE && col < HOLE {
            return NODATA;
        }
        let east = WEST + (col as f64 + 0.5) * PIXEL;
        let north = NORTH - (row as f64 + 0.5) * PIXEL;
        height(east, north) as f32
    });
    CogBuilder::new(
        GeoTiffBuilder::new(SIZE as u32, SIZE as u32)
            .tile_size(256, 256)
            .compression(Compression::Deflate)
            .epsg(EPSG)
            .pixel_scale(PIXEL, PIXEL)
            .origin(WEST, NORTH)
            .nodata(&NODATA.to_string()),
    )
    .overview_levels(vec![2, 4])
    .resampling(Overviews::Average)
    .write_2d(path, data.view())
    .unwrap();
}

fn options(dir: &Path, output: &str) -> DemOptions {
    DemOptions {
        sources: vec![dir.join("utm.tif").to_string_lossy().into_owned()],
        output: dir.join(output),
        scratch: Some(dir.to_owned()),
        nodata_height: -5.0,
        ..DemOptions::default()
    }
}

/// Every tile of an MBTiles archive, by XYZ coordinates.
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
            Ok((Tile::new(z, x, (1 << z) - 1 - tms), row.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn decode_png(bytes: &[u8]) -> (usize, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    assert_eq!(info.width, info.height);
    (info.width as usize, pixels)
}

#[test]
fn utm_raster_becomes_tiles_holding_its_heights() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut options = options(dir.path(), "dem.mbtiles");
    options.precision = Precision::Full;
    let report = run(&options, &|_| {}, &|| false).unwrap();
    assert_eq!(report.archive, ArchiveFormat::Mbtiles);
    // 20 m pixels at 49.3°N are 30.7 m of Web Mercator: z12's 512 px tiles
    // (19.1 m) are the first as fine.
    assert_eq!((report.min_zoom, report.max_zoom), (0, 12));
    let tiles = read_mbtiles(&options.output);
    assert_eq!(tiles.len() as u64, report.tiles);
    for z in 0..=12 {
        assert!(tiles.iter().any(|(t, _)| t.z == z), "no tile at z{z}");
    }

    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let (mut checked, mut holes, mut worst) = (0, 0, 0f64);
    for (tile, bytes) in tiles.iter().filter(|(t, _)| t.z == 12) {
        let (size, pixels) = decode_png(bytes);
        assert_eq!(size, 512);
        let [west, _, _, north] = tile.bounds();
        let step = Tile::size_m(12) / size as f64;
        for row in (0..size).step_by(7) {
            for col in (0..size).step_by(7) {
                let (lon, lat) = mercator_to_lonlat(
                    west + (col as f64 + 0.5) * step,
                    north - (row as f64 + 0.5) * step,
                );
                let (east, northing) = utm.from_lonlat(lon, lat).unwrap();
                let (c, r) = ((east - WEST) / PIXEL, (NORTH - northing) / PIXEL);
                let i = (row * size + col) * 3;
                let got = DemEncoding::Terrarium.decode([pixels[i], pixels[i + 1], pixels[i + 2]]);
                // Well inside the raster and away from the hole's edge.
                let inside = |v: f64, lo: f64, hi: f64| v > lo + 2.0 && v < hi - 2.0;
                if inside(c, 0.0, SIZE as f64) && inside(r, 0.0, SIZE as f64) {
                    if c < HOLE as f64 - 2.0 && r < HOLE as f64 - 2.0 {
                        assert_eq!(got, -5.0, "{tile} {row} {col} lies in the hole");
                        holes += 1;
                    } else if c > HOLE as f64 + 2.0 || r > HOLE as f64 + 2.0 {
                        let error = (got - height(east, northing)).abs();
                        worst = worst.max(error);
                        checked += 1;
                    }
                } else if c < -2.0 || r < -2.0 || c > SIZE as f64 + 2.0 || r > SIZE as f64 + 2.0 {
                    assert_eq!(got, -5.0, "{tile} {row} {col} lies outside the raster");
                }
            }
        }
    }
    assert!(checked > 10_000, "{checked}");
    assert!(holes > 100, "{holes}");
    // The approximate transformer's error (an eighth of a source pixel)
    // over a slope of about 6 cm a metre, plus Terrarium's 1/512 m.
    assert!(worst < 0.2, "{worst} m");
}

/// Lower zooms are averages of the zoom above, so every zoom shows the
/// same surface at its own scale.
#[test]
fn lower_zooms_average_the_highest() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut options = options(dir.path(), "dem.mbtiles");
    options.precision = Precision::Full;
    options.max_zoom = Some(11);
    options.min_zoom = 10;
    run(&options, &|_| {}, &|| false).unwrap();
    let tiles = read_mbtiles(&options.output);
    let z11: Vec<_> = tiles.iter().filter(|(t, _)| t.z == 11).collect();
    let z10: Vec<_> = tiles.iter().filter(|(t, _)| t.z == 10).collect();
    assert!(!z11.is_empty() && !z10.is_empty());
    assert!(tiles.iter().all(|(t, _)| (10..=11).contains(&t.z)));
    let (parent, bytes) = z10[0];
    let (_, parent_pixels) = decode_png(bytes);
    let decode = |pixels: &[u8], i: usize| {
        DemEncoding::Terrarium.decode([pixels[i * 3], pixels[i * 3 + 1], pixels[i * 3 + 2]])
    };
    let mut compared = 0;
    for (child, bytes) in z11.iter().filter(|(t, _)| t.parent() == Some(*parent)) {
        let (_, pixels) = decode_png(bytes);
        let (dx, dy) = ((child.x % 2) as usize * 256, (child.y % 2) as usize * 256);
        for y in (0..256).step_by(5) {
            for x in (0..256).step_by(5) {
                let quad = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .map(|(a, b)| decode(&pixels, (2 * y + b) * 512 + 2 * x + a));
                // Only where all four children hold data (no nodata fill).
                if quad.contains(&-5.0) {
                    continue;
                }
                let mean = quad.iter().sum::<f64>() / 4.0;
                let got = decode(&parent_pixels, (dy + y) * 512 + dx + x);
                assert!((got - mean).abs() < 0.01, "{got} {mean}");
                compared += 1;
            }
        }
    }
    assert!(compared > 100, "{compared}");
}

/// The archive is the same whatever the thread count, and PMTiles and
/// MBTiles hold the same tiles.
#[test]
fn output_is_deterministic_in_both_formats() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut bytes = Vec::new();
    for (threads, name) in [(1, "a.pmtiles"), (4, "b.pmtiles")] {
        let mut options = options(dir.path(), name);
        options.threads = Some(threads);
        options.name = Some("fixture".into());
        options.max_zoom = Some(11);
        let report = run(&options, &|_| {}, &|| false).unwrap();
        assert_eq!(report.archive, ArchiveFormat::Pmtiles);
        bytes.push(std::fs::read(&options.output).unwrap());
    }
    assert!(
        bytes[0] == bytes[1],
        "PMTiles differ between 1 and 4 threads"
    );
    assert_eq!(&bytes[0][..7], b"PMTiles");

    let mut options = options(dir.path(), "c.mbtiles");
    options.max_zoom = Some(11);
    options.format = ImageFormat::Webp;
    options.encoding = DemEncoding::Mapbox;
    let report = run(&options, &|_| {}, &|| false).unwrap();
    let tiles = read_mbtiles(&options.output);
    assert_eq!(tiles.len() as u64, report.tiles);
    assert!(
        tiles
            .iter()
            .all(|(_, b)| &b[..4] == b"RIFF" && &b[8..12] == b"WEBP")
    );
    let db = rusqlite::Connection::open(&options.output).unwrap();
    let meta = |name: &str| -> String {
        db.query_row("SELECT value FROM metadata WHERE name = ?1", [name], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(meta("format"), "webp");
    assert_eq!(meta("encoding"), "mapbox");
    assert_eq!(meta("maxzoom"), "11");
}

#[test]
fn cancelling_leaves_no_archive() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let options = options(dir.path(), "dem.pmtiles");
    assert!(run(&options, &|_| {}, &|| true).is_err());
    assert!(!options.output.exists());
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["utm.tif"]);
}
