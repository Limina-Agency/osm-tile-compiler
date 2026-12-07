fn main() {
    let path = std::env::args().nth(1).unwrap();
    let s = osm_raster::source::RasterSource::open(&path, &Default::default()).unwrap();
    println!(
        "{:?} {:?} {:?}",
        s.crs(),
        s.levels()[0].transform,
        s.bounds()
    );
}
