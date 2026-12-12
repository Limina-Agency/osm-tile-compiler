//! Rasters reprojected to Cloud Optimized GeoTIFFs, read back with the
//! crate's own reader: the grid, the values and the overviews.
#![cfg(feature = "raster")]

mod common;

use common::{EPSG, HOLE, NORTH, PIXEL, SIZE, WEST, height, write_fixture};
use osm_raster::crs::Crs;
use osm_raster::mercator::{EXTENT, Tile};
use osm_raster::reproject::{Align, ReprojectOptions, reproject_raster};
use osm_raster::source::{RasterSource, SourceOptions};
use std::path::Path;

fn options(dir: &Path, output: &str) -> ReprojectOptions {
    ReprojectOptions {
        sources: vec![dir.join("utm.tif").to_string_lossy().into_owned()],
        output: dir.join(output),
        ..ReprojectOptions::default()
    }
}

/// Every value of the output against the surface, where the source has
/// data well away from its edges and its hole.
fn check_values(source: &RasterSource, level: usize, tolerance: f64) -> usize {
    let utm = Crs::from_epsg(u32::from(EPSG)).unwrap();
    let info = &source.levels()[level];
    let pixels = source
        .read_window(level, 0, 0, info.width, info.height)
        .unwrap();
    let mut checked = 0;
    for row in (0..info.height).step_by(3) {
        for col in (0..info.width).step_by(3) {
            let (x, y) = info
                .transform
                .pixel_to_geo(f64::from(col) + 0.5, f64::from(row) + 0.5);
            let (east, north) = source.crs().transform_to(&utm, x, y).unwrap();
            let (c, r) = ((east - WEST) / PIXEL, (NORTH - north) / PIXEL);
            // The margin grows with the level's pixel size.
            let margin = 3.0 * f64::from(1u32 << level);
            let inside = |v: f64| v > margin && v < SIZE as f64 - margin;
            let value = pixels[(row * info.width + col) as usize];
            if inside(c) && inside(r) && (c > HOLE as f64 + margin || r > HOLE as f64 + margin) {
                let error = (f64::from(value) - height(east, north)).abs();
                assert!(
                    error < tolerance,
                    "level {level} {col} {row}: {value} {error}"
                );
                checked += 1;
            } else if c < -margin || r < -margin || c > SIZE as f64 + margin {
                assert!(value.is_nan(), "level {level} {col} {row}: {value} outside");
            }
        }
    }
    checked
}

#[test]
fn web_mercator_cog_lies_on_the_tile_grid() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut options = options(dir.path(), "out/mercator.tif");
    options.align = Align::WebMercator;
    let report = reproject_raster(&options, &|_| {}, &|| false).unwrap();
    // 20 m pixels at 49.3°N are 30.7 m of Web Mercator: z13's 256 px tiles
    // (19.1 m) are the first as fine.
    assert_eq!(report.zoom, Some(13));
    assert_eq!(report.crs, "EPSG:3857");
    assert!((report.resolution - Tile::size_m(13) / 256.0).abs() < 1e-9);
    // The corner is a tile corner, and the size whole tiles.
    let tiles = |v: f64| (v + EXTENT) / Tile::size_m(13);
    assert!((tiles(report.bounds[0]) - tiles(report.bounds[0]).round()).abs() < 1e-6);
    assert!((tiles(report.bounds[3]) - tiles(report.bounds[3]).round()).abs() < 1e-6);
    assert_eq!(report.width % 256, 0);
    assert_eq!(report.height % 256, 0);
    assert!(report.overviews.len() >= 2, "{:?}", report.overviews);

    let source =
        RasterSource::open(report.output.to_str().unwrap(), &SourceOptions::default()).unwrap();
    assert!(source.crs().is_web_mercator());
    assert_eq!(source.width() as usize, report.width);
    assert_eq!(source.levels().len(), report.overviews.len() + 1);
    assert!(source.nodata().unwrap().is_nan());
    assert_eq!(source.sample_type(), "Float32");
    assert!(check_values(&source, 0, 0.2) > 20_000);
    // Overviews average the level below, which keeps a plane a plane.
    assert!(check_values(&source, 1, 0.3) > 5_000);
    assert!(check_values(&source, 2, 0.5) > 1_000);
    // Nothing is left beside the output.
    let left: Vec<_> = std::fs::read_dir(dir.path().join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["mercator.tif"]);
}

#[test]
fn any_target_with_an_epsg_code() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let mut options = options(dir.path(), "pl1992.tif");
    options.to = "EPSG:2180".into();
    options.resolution = Some(25.0);
    options.block_size = 512;
    let report = reproject_raster(&options, &|_| {}, &|| false).unwrap();
    assert_eq!(report.resolution, 25.0);
    // Pixel edges on multiples of the resolution.
    for edge in report.bounds {
        assert!((edge / 25.0 - (edge / 25.0).round()).abs() < 1e-9, "{edge}");
    }
    let source =
        RasterSource::open(report.output.to_str().unwrap(), &SourceOptions::default()).unwrap();
    assert_eq!(source.crs().name(), "EPSG:2180");
    assert!(check_values(&source, 0, 0.2) > 10_000);

    // A PROJ string has no EPSG code to write.
    options.to = "+proj=utm +zone=33 +datum=WGS84".into();
    let error = reproject_raster(&options, &|_| {}, &|| false).unwrap_err();
    assert!(error.0.contains("EPSG"), "{error}");
}

#[test]
fn cancelling_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(&dir.path().join("utm.tif"));
    let options = options(dir.path(), "mercator.tif");
    assert!(reproject_raster(&options, &|_| {}, &|| true).is_err());
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["utm.tif"]);
}
