//! The synthetic raster the integration tests share: a tilted plane in UTM
//! zone 34N with a corner of nodata.
#![allow(dead_code)]

use geotiff_writer::{CogBuilder, Compression, GeoTiffBuilder, Resampling as Overviews};
use ndarray::Array2;
use std::path::Path;

/// The raster: 600 × 600 pixels of 20 m in UTM zone 34N, south of Zakopane.
pub const EPSG: u16 = 32634;
pub const WEST: f64 = 420_000.0;
pub const NORTH: f64 = 5_460_000.0;
pub const PIXEL: f64 = 20.0;
pub const SIZE: usize = 600;
/// A corner of nodata, 60 pixels square.
pub const HOLE: usize = 60;
pub const NODATA: f32 = -9999.0;

/// The surface: a tilted plane, which bilinear resampling keeps exactly.
pub fn height(east: f64, north: f64) -> f64 {
    800.0 + 0.05 * (east - WEST) + 0.03 * (NORTH - north)
}

pub fn write_fixture(path: &Path) {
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
