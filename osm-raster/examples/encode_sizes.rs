//! Encoded sizes of one tile at several vertical precisions.
use osm_raster::crs::Crs;
use osm_raster::encode::{DemEncoding, ImageFormat, encode_dem};
use osm_raster::mercator::Tile;
use osm_raster::source::RasterSource;
use osm_raster::warp::{Grid, WarpOptions, WarpStats, warp};

fn main() {
    let mut args = std::env::args().skip(1);
    let (z, x, y): (u8, u32, u32) = (
        args.next().unwrap().parse().unwrap(),
        args.next().unwrap().parse().unwrap(),
        args.next().unwrap().parse().unwrap(),
    );
    let sources: Vec<RasterSource> = args
        .map(|s| RasterSource::open(&s, &Default::default()).unwrap())
        .collect();
    let refs: Vec<&RasterSource> = sources.iter().collect();
    let heights = warp(
        &refs,
        &Crs::WebMercator,
        &Grid::tile(Tile::new(z, x, y), 512),
        &WarpOptions::default(),
        &mut WarpStats::default(),
    )
    .unwrap()
    .unwrap();
    for step in [0.0f32, 1.0 / 64.0, 0.125, 0.25, 0.5, 1.0] {
        let q: Vec<f32> = heights
            .iter()
            .map(|&h| {
                if step > 0.0 {
                    (h / step).round() * step
                } else {
                    h
                }
            })
            .collect();
        for format in ImageFormat::ALL {
            let bytes = encode_dem(&q, 512, DemEncoding::Terrarium, format).unwrap();
            if step == 0.0 {
                std::fs::write(format!("/tmp/tile.{}", format.id()), &bytes).unwrap();
            }
            println!("step {step:<8} {:<5} {:>8} bytes", format.id(), bytes.len());
        }
    }
}
