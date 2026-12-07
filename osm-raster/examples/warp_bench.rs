//! Warps every tile of one zoom that the sources cover and writes them as one
//! raw float32 image, with the extent `gdalwarp -te/-ts` needs to produce the
//! same grid. Used to compare speed and values with GDAL.
//!
//! cargo run --release -p osm-raster --example warp_bench -- \
//!     --zoom 12 [--size 512] [--resampling bilinear] [--threshold 0.125] \
//!     --out mosaic.f32 source.tif [source.tif ...]

use osm_raster::crs::Crs;
use osm_raster::mercator::{Tile, tile_range};
use osm_raster::source::{RasterSource, SourceOptions};
use osm_raster::warp::{Grid, Resampling, WarpOptions, WarpStats, warp};
use rayon::prelude::*;
use std::io::Write;
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut zoom, mut size, mut out, mut sources) = (12u8, 512usize, String::new(), Vec::new());
    let mut options = WarpOptions::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--zoom" => zoom = args.next().unwrap().parse().unwrap(),
            "--size" => size = args.next().unwrap().parse().unwrap(),
            "--out" => out = args.next().unwrap(),
            "--resampling" => {
                options.resampling = Resampling::from_id(&args.next().unwrap()).unwrap()
            }
            "--threshold" => options.error_threshold = args.next().unwrap().parse().unwrap(),
            _ => sources.push(arg),
        }
    }
    let started = Instant::now();
    let sources: Vec<RasterSource> = sources
        .iter()
        .map(|s| RasterSource::open(s, &SourceOptions::default()).unwrap())
        .collect();
    let refs: Vec<&RasterSource> = sources.iter().collect();
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for s in &sources {
        let b = s.mercator_bounds();
        bounds = [
            bounds[0].min(b[0]),
            bounds[1].min(b[1]),
            bounds[2].max(b[2]),
            bounds[3].max(b[3]),
        ];
    }
    let (x0, y0, x1, y1) = tile_range(bounds, zoom).unwrap();
    let (nx, ny) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    let tiles: Vec<Tile> = (y0..=y1)
        .flat_map(|y| (x0..=x1).map(move |x| Tile::new(zoom, x, y)))
        .collect();
    let opened = started.elapsed();
    let warp_start = Instant::now();
    let results: Vec<(Tile, Option<Vec<f32>>, WarpStats)> = tiles
        .par_iter()
        .map(|&tile| {
            let mut stats = WarpStats::default();
            let grid = Grid::tile(tile, size);
            let values = warp(&refs, &Crs::WebMercator, &grid, &options, &mut stats).unwrap();
            (tile, values, stats)
        })
        .collect();
    let warped = warp_start.elapsed();
    let (w, h) = (nx * size, ny * size);
    let mut image = vec![f32::NAN; w * h];
    let mut exact = 0u64;
    let mut read = 0u64;
    let mut filled = 0usize;
    for (tile, values, stats) in &results {
        exact += stats.exact_transforms;
        read += stats.pixels_read;
        let Some(values) = values else { continue };
        filled += 1;
        let (ox, oy) = ((tile.x - x0) as usize * size, (tile.y - y0) as usize * size);
        for r in 0..size {
            image[(oy + r) * w + ox..(oy + r) * w + ox + size]
                .copy_from_slice(&values[r * size..(r + 1) * size]);
        }
    }
    let west = Tile::new(zoom, x0, y0).bounds()[0];
    let north = Tile::new(zoom, x0, y0).bounds()[3];
    let east = Tile::new(zoom, x1, y1).bounds()[2];
    let south = Tile::new(zoom, x1, y1).bounds()[1];
    if !out.is_empty() {
        let mut file = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
        for v in &image {
            file.write_all(&v.to_le_bytes()).unwrap();
        }
    }
    println!(
        "{{\"tiles\": {}, \"filled\": {}, \"open_s\": {:.3}, \"warp_s\": {:.3}, \"threads\": {}, \
         \"exact_transforms\": {}, \"pixels_read\": {}, \"te\": [{west}, {south}, {east}, {north}], \
         \"ts\": [{w}, {h}]}}",
        tiles.len(),
        filled,
        opened.as_secs_f64(),
        warped.as_secs_f64(),
        rayon::current_num_threads(),
        exact,
        read
    );
}
