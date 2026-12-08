//! Mosaicking overlapping sources: first wins, feathered seams, priorities
//! and vertical datums, on synthetic rasters at different heights.
#![cfg(feature = "raster")]

use geotiff_writer::{Compression, GeoTiffBuilder};
use ndarray::Array2;
use osm_raster::crs::Crs;
use osm_raster::dem::{DemOptions, expand_sources, open_sources};
use osm_raster::source::{RasterSource, SourceOptions};
use osm_raster::vertical::{Geoid, VerticalDatum};
use osm_raster::warp::{Grid, Resampling, WarpOptions, WarpStats, warp};
use std::path::Path;

/// UTM zone 34N, south of Kraków.
const EPSG: u16 = 32634;
const WEST: f64 = 420_000.0;
const NORTH: f64 = 5_540_000.0;
const PIXEL: f64 = 10.0;
const NODATA: f32 = -9999.0;
/// The higher source: 100 m, 300 × 300 pixels from (WEST, NORTH), with a
/// 40 pixel hole of nodata in its middle.
const HIGH: f32 = 100.0;
const HIGH_SIZE: usize = 300;
const HOLE: std::ops::Range<usize> = 130..170;
/// The lower source: 120 m, 600 × 300 pixels from the same corner, so it
/// reaches 3 km past the higher one's east edge.
const LOW: f32 = 120.0;

fn write(path: &Path, width: usize, height: usize, value: impl Fn(usize, usize) -> f32) {
    let data = Array2::from_shape_fn((height, width), |(row, col)| value(col, row));
    GeoTiffBuilder::new(width as u32, height as u32)
        .tile_size(256, 256)
        .compression(Compression::Deflate)
        .epsg(EPSG)
        .pixel_scale(PIXEL, PIXEL)
        .origin(WEST, NORTH)
        .nodata(&NODATA.to_string())
        .write_2d(path, data.view())
        .unwrap();
}

/// Writes both sources; returns their paths, higher first.
fn fixtures(dir: &Path) -> (String, String) {
    let high = dir.join("high.tif");
    let low = dir.join("low.tif");
    write(&high, HIGH_SIZE, HIGH_SIZE, |col, row| {
        if HOLE.contains(&col) && HOLE.contains(&row) {
            NODATA
        } else {
            HIGH
        }
    });
    write(&low, 2 * HIGH_SIZE, HIGH_SIZE, |_, _| LOW);
    (
        high.to_string_lossy().into_owned(),
        low.to_string_lossy().into_owned(),
    )
}

fn open(specs: &[String], blend: f64) -> Vec<RasterSource> {
    let options = SourceOptions {
        blend,
        ..SourceOptions::default()
    };
    let specs = expand_sources(specs).unwrap();
    open_sources(&specs, &options, 256, &|_| {}).unwrap()
}

/// The UTM grid of the sources' pixels, rows 100 to 199 (through the hole)
/// and columns 0 to 499 (across the higher source's east edge at 300).
fn grid() -> Grid {
    Grid {
        origin: (WEST, NORTH - 100.0 * PIXEL),
        pixel: (PIXEL, -PIXEL),
        width: 500,
        height: 100,
    }
}

fn mosaic(sources: &[RasterSource], blend: f64) -> Vec<f32> {
    let refs: Vec<&RasterSource> = sources.iter().collect();
    let options = WarpOptions {
        resampling: Resampling::Bilinear,
        blend,
        ..WarpOptions::default()
    };
    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    warp(&refs, &utm, &grid(), &options, &mut WarpStats::default())
        .unwrap()
        .unwrap()
}

#[test]
fn without_blending_the_first_source_wins() {
    let dir = tempfile::tempdir().unwrap();
    let (high, low) = fixtures(dir.path());
    let sources = open(&[high, low], 0.0);
    let values = mosaic(&sources, 0.0);
    let g = grid();
    for row in 0..g.height {
        for col in 0..g.width {
            let (c, r) = (col, row + 100);
            let in_high = c < HIGH_SIZE && !(HOLE.contains(&c) && HOLE.contains(&r));
            let expected = if in_high { HIGH } else { LOW };
            assert_eq!(values[row * g.width + col], expected, "{col} {row}");
        }
    }
}

/// Heights along row `row` of the grid.
fn profile(values: &[f32], row: usize) -> &[f32] {
    &values[row * grid().width..(row + 1) * grid().width]
}

#[test]
fn blending_removes_the_step_at_the_edge_and_around_holes() {
    let dir = tempfile::tempdir().unwrap();
    let (high, low) = fixtures(dir.path());
    let blend = 200.0;
    let sources = open(&[high.clone(), low.clone()], blend);
    let values = mosaic(&sources, blend);
    let steps = (blend / PIXEL) as usize;

    // A row away from the hole (source row 100), from the middle of the
    // higher source east: 100 m, then rising without a step to 120 m at
    // its east edge. (Both sources start at the same west edge, so the
    // higher one fades into the lower near there too.)
    let row = &profile(&values, 0)[HIGH_SIZE / 2..];
    for (col, pair) in row.windows(2).enumerate() {
        assert!(pair[1] >= pair[0], "not monotone at {col}: {pair:?}");
        // A smoothstep over 20 pixels rises at most 1.5 / 20 of the
        // 20 m difference per pixel.
        assert!(pair[1] - pair[0] < 1.6, "a step at {col}: {pair:?}");
    }
    let row = profile(&values, 0);
    assert!(
        row[steps + 2..HIGH_SIZE - steps - 1]
            .iter()
            .all(|&v| v == HIGH)
    );
    assert!(row[HIGH_SIZE..].iter().all(|&v| v == LOW));
    assert!(row[HIGH_SIZE - steps / 2] > HIGH && row[HIGH_SIZE - steps / 2] < LOW);
    assert!(row[0] > HIGH + 18.0, "{}", row[0]);

    // A row through the hole (source row 150): down from 120 m in the hole
    // to 100 m a blend width away, and back up towards the edge.
    let row = profile(&values, 50);
    for col in HOLE {
        assert_eq!(row[col], LOW, "in the hole at {col}");
    }
    let before = &row[HOLE.start - steps - 2..=HOLE.start];
    assert!(before.windows(2).all(|p| p[1] >= p[0]), "{before:?}");
    assert!(before.windows(2).all(|p| p[1] - p[0] < 1.6), "{before:?}");
    let after = &row[HOLE.end - 1..HOLE.end + steps + 2];
    assert!(after.windows(2).all(|p| p[1] <= p[0]), "{after:?}");
    assert!(after.windows(2).all(|p| p[0] - p[1] < 1.6), "{after:?}");
    assert_eq!(row[HOLE.start - steps - 2], HIGH);
    assert_eq!(row[HOLE.end + steps + 1], HIGH);

    // Blending only touches the band: elsewhere the mosaic is first wins.
    let first_wins = mosaic(&open(&[high, low], 0.0), 0.0);
    let changed = values
        .iter()
        .zip(&first_wins)
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 0 && changed < values.len() / 4, "{changed}");
}

#[test]
fn blending_continues_across_grid_edges() {
    // The same row warped as one grid and as two halves split inside the
    // blend band gives the same heights: the band is measured on a grid
    // widened by the blend width.
    let dir = tempfile::tempdir().unwrap();
    let (high, low) = fixtures(dir.path());
    let sources = open(&[high, low], 150.0);
    let refs: Vec<&RasterSource> = sources.iter().collect();
    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let options = WarpOptions {
        blend: 150.0,
        ..WarpOptions::default()
    };
    let whole = warp(&refs, &utm, &grid(), &options, &mut WarpStats::default())
        .unwrap()
        .unwrap();
    let split = 295;
    let left = Grid {
        width: split,
        ..grid()
    };
    let right = Grid {
        origin: (WEST + split as f64 * PIXEL, NORTH - 100.0 * PIXEL),
        width: grid().width - split,
        ..grid()
    };
    let left = warp(&refs, &utm, &left, &options, &mut WarpStats::default())
        .unwrap()
        .unwrap();
    let right = warp(&refs, &utm, &right, &options, &mut WarpStats::default())
        .unwrap()
        .unwrap();
    for row in 0..grid().height {
        for col in 0..grid().width {
            let joined = if col < split {
                left[row * split + col]
            } else {
                right[row * (grid().width - split) + col - split]
            };
            let value = whole[row * grid().width + col];
            assert!(
                (joined - value).abs() < 1e-4,
                "{col} {row}: {joined} {value}"
            );
        }
    }
}

#[test]
fn priority_puts_a_later_source_first() {
    let dir = tempfile::tempdir().unwrap();
    let (high, low) = fixtures(dir.path());
    // Listed last, but with a higher priority, the 100 m source still wins.
    let sources = open(&[low.clone(), format!("{high},priority=5")], 0.0);
    assert_eq!(sources[0].location(), high);
    assert_eq!(sources[0].spec().priority, 5);
    assert_eq!(mosaic(&sources, 0.0)[10 * 500 + 10], HIGH);
    // Without it, the order given decides.
    let sources = open(&[low, high], 0.0);
    assert_eq!(mosaic(&sources, 0.0)[10 * 500 + 10], LOW);
}

#[test]
fn ellipsoidal_heights_move_onto_the_geoid() {
    let dir = tempfile::tempdir().unwrap();
    let (high, _) = fixtures(dir.path());
    let sources = open(&[format!("{high},vertical=ellipsoid,offset=-1.5")], 0.0);
    let info = sources[0].info();
    assert_eq!(info.vertical_datum, VerticalDatum::Ellipsoid);
    assert_eq!(info.geoid.as_deref(), Some("EGM2008 (15' grid)"));
    let values = mosaic(&sources, 0.0);
    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let geoid = Geoid::egm2008();
    let g = grid();
    let mut checked = 0;
    for row in (0..g.height).step_by(7) {
        for col in (0..HIGH_SIZE).step_by(7) {
            let value = values[row * g.width + col];
            if value.is_nan() || value == LOW {
                continue;
            }
            let x = WEST + (col as f64 + 0.5) * PIXEL;
            let y = NORTH - (row as f64 + 100.5) * PIXEL;
            let (lon, lat) = utm.to_lonlat(x, y).unwrap();
            let n = geoid.undulation(lon, lat).unwrap();
            // About 40 m of undulation here.
            assert!((38.0..43.0).contains(&n), "{n}");
            let expected = f64::from(HIGH) - 1.5 - n;
            assert!(
                (f64::from(value) - expected).abs() < 0.01,
                "{col} {row}: {value} for {expected}"
            );
            checked += 1;
        }
    }
    assert!(checked > 100, "{checked}");
}

#[test]
fn dem_reports_and_records_the_blend() {
    let dir = tempfile::tempdir().unwrap();
    let (high, low) = fixtures(dir.path());
    let run = |name: &str, blend: f64| {
        let options = DemOptions {
            sources: vec![high.clone(), low.clone()],
            output: dir.path().join(name),
            min_zoom: 12,
            max_zoom: Some(12),
            precision: osm_raster::encode::Precision::Full,
            source: SourceOptions {
                blend,
                ..SourceOptions::default()
            },
            ..DemOptions::default()
        };
        osm_raster::dem::run(&options, &|_| {}, &|| false).unwrap()
    };
    let plain = run("plain.pmtiles", 0.0);
    let blended = run("blended.pmtiles", 300.0);
    assert_eq!(plain.tiles, blended.tiles);
    assert_eq!((plain.blend, blended.blend), (0.0, 300.0));
    assert_eq!(plain.source_info.len(), 2);
    assert_eq!(plain.source_info[0].location, high);
    assert!(plain.bytes != blended.bytes, "blending changed nothing");
}

#[test]
fn geoid_grids_can_come_from_a_geotiff() {
    // A 1° grid over 18–22°E, 48–52°N whose undulation is lon + lat, pixel
    // centres on whole degrees: bilinear reproduces it exactly inside.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("geoid.tif");
    let data = Array2::from_shape_fn((5, 5), |(row, col)| (18 + col + 52 - row) as f32);
    GeoTiffBuilder::new(5, 5)
        .epsg(4326)
        .pixel_scale(1.0, 1.0)
        .origin(17.5, 52.5)
        .write_2d(&path, data.view())
        .unwrap();
    let geoid = Geoid::named(path.to_str().unwrap()).unwrap();
    let n = geoid.undulation(19.25, 50.5).unwrap();
    assert!((n - 69.75).abs() < 1e-4, "{n}");
    assert!(geoid.undulation(10.0, 50.0).is_none());

    // Sources moved with it: height 100 - (lon + lat).
    let (high, _) = fixtures(dir.path());
    let options = SourceOptions {
        geoid: Some(path.to_string_lossy().into_owned()),
        ..SourceOptions::default()
    };
    let specs = expand_sources(&[format!("{high},vertical=ellipsoid")]).unwrap();
    let sources = open_sources(&specs, &options, 64, &|_| {}).unwrap();
    let values = mosaic(&sources, 0.0);
    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let (lon, lat) = utm
        .to_lonlat(WEST + 10.5 * PIXEL, NORTH - 110.5 * PIXEL)
        .unwrap();
    let expected = f64::from(HIGH) - (lon + lat);
    let value = f64::from(values[10 * grid().width + 10]);
    assert!((value - expected).abs() < 0.01, "{value} for {expected}");
}
