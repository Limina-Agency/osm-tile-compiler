//! An offline benchmark for the read stage's geometry (`render::emit_records`).
//!
//! With the `benchmark-profiling` feature and `OTC_RENDER_DUMP=<path>`, the
//! features the workers render are appended to that file in a compact binary
//! form, every `OTC_RENDER_DUMP_EVERY`th one (default 1), with the region and
//! zooms they are rendered for. `render_replay` renders them again:
//! `OTC_BENCH_FEATURES=<file> cargo test --release --features
//! benchmark-profiling --lib render_replay -- --ignored --nocapture`, all of
//! them or one layer's with `OTC_BENCH_LAYER=<layer>`. It prints
//! the time spent rendering and a hash of every record, which must not change
//! when only the speed of rendering does.
#![cfg(any(test, feature = "benchmark-profiling"))]

use super::types::Feature;
#[cfg(test)]
use super::types::ZoomBand;
use crate::CompileBounds;
use geo_types::{Coord, Geometry, Polygon};
#[cfg(test)]
use geo_types::{LineString, MultiLineString, MultiPoint, MultiPolygon, Point};
use serde_json::Value;

#[cfg(feature = "benchmark-profiling")]
pub(super) mod dump {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    struct Dump {
        file: Mutex<std::io::BufWriter<std::fs::File>>,
        every: u64,
        seen: AtomicU64,
    }
    static FILE: OnceLock<Option<Dump>> = OnceLock::new();

    pub(in crate::omt) fn record(
        feature: &Feature,
        bounds: CompileBounds,
        minzoom: u8,
        maxzoom: u8,
    ) {
        let Some(dump) = FILE.get_or_init(|| {
            std::env::var_os("OTC_RENDER_DUMP").map(|path| Dump {
                file: Mutex::new(std::io::BufWriter::new(
                    std::fs::File::create(path).expect("render dump file"),
                )),
                every: std::env::var("OTC_RENDER_DUMP_EVERY")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1)
                    .max(1),
                seen: AtomicU64::new(0),
            })
        }) else {
            return;
        };
        if dump.seen.fetch_add(1, Ordering::Relaxed) % dump.every != 0 {
            return;
        }
        let mut out = Vec::new();
        for v in [bounds.north, bounds.south, bounds.east, bounds.west] {
            put_f64(&mut out, v);
        }
        out.extend([minzoom, maxzoom]);
        put_feature(&mut out, feature);
        let mut file = dump.file.lock().unwrap();
        file.write_all(&(out.len() as u64).to_le_bytes()).unwrap();
        file.write_all(&out).unwrap();
    }

    fn put_u64(out: &mut Vec<u8>, v: u64) {
        out.extend(v.to_le_bytes());
    }
    fn put_f64(out: &mut Vec<u8>, v: f64) {
        put_u64(out, v.to_bits());
    }
    fn put_str(out: &mut Vec<u8>, v: &str) {
        put_u64(out, v.len() as u64);
        out.extend(v.as_bytes());
    }
    fn put_coords(out: &mut Vec<u8>, coords: &[Coord<f64>]) {
        put_u64(out, coords.len() as u64);
        for c in coords {
            put_f64(out, c.x);
            put_f64(out, c.y);
        }
    }
    fn put_polygon(out: &mut Vec<u8>, p: &Polygon<f64>) {
        put_coords(out, &p.exterior().0);
        put_u64(out, p.interiors().len() as u64);
        for ring in p.interiors() {
            put_coords(out, &ring.0);
        }
    }
    fn put_geometry(out: &mut Vec<u8>, g: &Geometry<f64>) {
        match g {
            Geometry::Point(p) => {
                out.push(0);
                put_coords(out, &[p.0]);
            }
            Geometry::MultiPoint(p) => {
                out.push(1);
                put_coords(out, &p.0.iter().map(|p| p.0).collect::<Vec<_>>());
            }
            Geometry::LineString(l) => {
                out.push(2);
                put_coords(out, &l.0);
            }
            Geometry::MultiLineString(l) => {
                out.push(3);
                put_u64(out, l.0.len() as u64);
                for line in &l.0 {
                    put_coords(out, &line.0);
                }
            }
            Geometry::Polygon(p) => {
                out.push(4);
                put_polygon(out, p);
            }
            Geometry::MultiPolygon(p) => {
                out.push(5);
                put_u64(out, p.0.len() as u64);
                for polygon in &p.0 {
                    put_polygon(out, polygon);
                }
            }
            // Rendered as nothing; kept so that the replay sees it too.
            _ => out.push(6),
        }
    }
    fn put_value(out: &mut Vec<u8>, v: &Value) {
        match v {
            Value::String(s) => {
                out.push(0);
                put_str(out, s);
            }
            Value::Bool(b) => out.extend([1, u8::from(*b)]),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    out.push(2);
                    put_u64(out, i as u64);
                } else if let Some(u) = n.as_u64() {
                    out.push(3);
                    put_u64(out, u);
                } else {
                    out.push(4);
                    put_f64(out, n.as_f64().unwrap_or(f64::NAN));
                }
            }
            other => {
                out.push(5);
                put_str(out, &other.to_string());
            }
        }
    }
    fn put_feature(out: &mut Vec<u8>, f: &Feature) {
        put_u64(out, f.id);
        put_str(out, &f.layer);
        put_geometry(out, &f.geometry);
        out.push(u8::from(f.osm_outline_projection));
        match f.world_point {
            Some(c) => {
                out.push(1);
                put_coords(out, &[c]);
            }
            None => out.push(0),
        }
        put_u64(out, f.attrs.len() as u64);
        for (k, v) in &f.attrs {
            put_str(out, k);
            put_value(out, v);
        }
        put_u64(out, f.attr_minzoom.len() as u64);
        for (k, z) in &f.attr_minzoom {
            put_str(out, k);
            out.push(*z);
        }
        out.extend([f.min_zoom, f.max_zoom]);
        for v in [f.buffer_pixels, f.min_size, f.min_size_at_max_zoom] {
            put_f64(out, v);
        }
        match &f.min_size_source_geometry {
            Some(g) => {
                out.push(1);
                put_geometry(out, g);
            }
            None => out.push(0),
        }
        put_f64(out, f.tolerance);
        put_f64(out, f.tolerance_at_max_zoom);
        put_u64(out, f.sort_key as u64);
        put_f64(out, f.grid_size);
        put_u64(out, f.grid_limit as u64);
        out.push(f.grid_max_zoom);
        put_u64(out, f.grid_limits_by_zoom.len() as u64);
        for (z, limit) in &f.grid_limits_by_zoom {
            out.push(*z);
            put_u64(out, *limit as u64);
        }
        out.push(u8::from(f.rank));
        put_u64(out, f.zoom_bands.len() as u64);
        for b in f.zoom_bands.iter() {
            out.push(b.max_zoom);
            for v in [
                b.min_size,
                b.min_size_at_max_zoom,
                b.tolerance,
                b.tolerance_at_max_zoom,
            ] {
                put_f64(out, v);
            }
        }
    }
}

/// One dumped feature with what it was rendered for.
#[cfg(test)]
pub(super) struct Dumped {
    pub bounds: CompileBounds,
    pub minzoom: u8,
    pub maxzoom: u8,
    pub feature: Feature,
}

#[cfg(test)]
struct Reader<'a>(&'a [u8]);

#[cfg(test)]
impl Reader<'_> {
    fn u8(&mut self) -> u8 {
        let (v, rest) = self.0.split_first().expect("dump truncated");
        self.0 = rest;
        *v
    }
    fn u64(&mut self) -> u64 {
        let (v, rest) = self.0.split_at(8);
        self.0 = rest;
        u64::from_le_bytes(v.try_into().unwrap())
    }
    fn f64(&mut self) -> f64 {
        f64::from_bits(self.u64())
    }
    fn str(&mut self) -> String {
        let n = self.u64() as usize;
        let (v, rest) = self.0.split_at(n);
        self.0 = rest;
        String::from_utf8(v.to_vec()).unwrap()
    }
    fn coords(&mut self) -> Vec<Coord<f64>> {
        (0..self.u64())
            .map(|_| Coord {
                x: self.f64(),
                y: self.f64(),
            })
            .collect()
    }
    // Built field by field, as `Polygon::new` would close rings that were
    // stored unclosed (they never are: the dump stores what a polygon holds).
    fn polygon(&mut self) -> Polygon<f64> {
        let exterior = LineString(self.coords());
        let interiors = (0..self.u64()).map(|_| LineString(self.coords())).collect();
        Polygon::new(exterior, interiors)
    }
    fn geometry(&mut self) -> Geometry<f64> {
        match self.u8() {
            0 => Geometry::Point(Point(self.coords()[0])),
            1 => Geometry::MultiPoint(MultiPoint(self.coords().into_iter().map(Point).collect())),
            2 => Geometry::LineString(LineString(self.coords())),
            3 => Geometry::MultiLineString(MultiLineString(
                (0..self.u64()).map(|_| LineString(self.coords())).collect(),
            )),
            4 => Geometry::Polygon(self.polygon()),
            5 => Geometry::MultiPolygon(MultiPolygon(
                (0..self.u64()).map(|_| self.polygon()).collect(),
            )),
            _ => Geometry::GeometryCollection(Default::default()),
        }
    }
    fn value(&mut self) -> Value {
        match self.u8() {
            0 => Value::String(self.str()),
            1 => Value::Bool(self.u8() != 0),
            2 => Value::from(self.u64() as i64),
            3 => Value::from(self.u64()),
            4 => serde_json::Number::from_f64(self.f64()).map_or(Value::Null, Value::Number),
            _ => serde_json::from_str(&self.str()).unwrap(),
        }
    }
    fn feature(&mut self) -> Feature {
        let id = self.u64();
        let layer = self.str().into();
        let geometry = self.geometry();
        let osm_outline_projection = self.u8() != 0;
        let world_point = (self.u8() != 0).then(|| self.coords()[0]);
        let attrs = (0..self.u64())
            .map(|_| (self.str().into(), self.value()))
            .collect();
        let attr_minzoom = (0..self.u64())
            .map(|_| (self.str().into(), self.u8()))
            .collect();
        let (min_zoom, max_zoom) = (self.u8(), self.u8());
        let (buffer_pixels, min_size, min_size_at_max_zoom) = (self.f64(), self.f64(), self.f64());
        let min_size_source_geometry = (self.u8() != 0).then(|| self.geometry());
        Feature {
            id,
            layer,
            geometry,
            osm_outline_projection,
            world_point,
            attrs,
            attr_minzoom,
            min_zoom,
            max_zoom,
            buffer_pixels,
            min_size,
            min_size_at_max_zoom,
            min_size_source_geometry,
            tolerance: self.f64(),
            tolerance_at_max_zoom: self.f64(),
            sort_key: self.u64() as i64,
            grid_size: self.f64(),
            grid_limit: self.u64() as usize,
            grid_max_zoom: self.u8(),
            grid_limits_by_zoom: (0..self.u64())
                .map(|_| (self.u8(), self.u64() as usize))
                .collect(),
            rank: self.u8() != 0,
            zoom_bands: (0..self.u64())
                .map(|_| ZoomBand {
                    max_zoom: self.u8(),
                    min_size: self.f64(),
                    min_size_at_max_zoom: self.f64(),
                    tolerance: self.f64(),
                    tolerance_at_max_zoom: self.f64(),
                })
                .collect(),
        }
    }
}

/// Every feature in a dump file.
#[cfg(test)]
pub(super) fn read(bytes: &[u8]) -> Vec<Dumped> {
    let mut reader = Reader(bytes);
    let mut out = Vec::new();
    // The writer is never flushed at exit, so the file can end mid-record.
    while reader.0.len() >= 8 {
        let len = reader.u64() as usize;
        if reader.0.len() < len {
            break;
        }
        let (record, rest) = reader.0.split_at(len);
        reader.0 = rest;
        let mut r = Reader(record);
        let bounds = CompileBounds::new(r.f64(), r.f64(), r.f64(), r.f64());
        let (minzoom, maxzoom) = (r.u8(), r.u8());
        let feature = r.feature();
        assert!(r.0.is_empty(), "dumped feature not fully read");
        out.push(Dumped {
            bounds,
            minzoom,
            maxzoom,
            feature,
        });
    }
    out
}

#[cfg(test)]
mod render_replay {
    use super::super::render;
    use crate::CompileBounds;
    use crate::compile_area::Region;
    use std::hash::{Hash, Hasher};

    /// FNV-1a, so that hashes compare across builds and runs.
    struct Fnv(u64);
    impl Hasher for Fnv {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for b in bytes {
                self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }

    fn hash_record(h: &mut Fnv, r: &render::Record) {
        // Everything a record carries; floats by their bits.
        (
            r.tile_id,
            r.zoom,
            r.id,
            &*r.layer,
            r.sort_key,
            r.grid_limit,
            r.rank,
        )
            .hash(h);
        r.grid_size.to_bits().hash(h);
        r.grid_cell.hash(h);
        format!("{:?}", r.geometry).hash(h);
        format!("{:?}", r.attrs).hash(h);
    }

    #[test]
    #[ignore = "benchmark: needs OTC_BENCH_FEATURES=<render dump>"]
    fn render_replay() {
        let path = std::env::var("OTC_BENCH_FEATURES").expect("OTC_BENCH_FEATURES");
        let mut dumped = super::read(&std::fs::read(path).expect("render dump"));
        if let Ok(layer) = std::env::var("OTC_BENCH_LAYER") {
            dumped.retain(|d| d.feature.layer == layer);
        }
        let rounds: usize = std::env::var("OTC_BENCH_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        // One region per distinct bounds, as a compile has one.
        let mut distinct: Vec<(CompileBounds, std::sync::Arc<Region>)> = Vec::new();
        let regions = dumped
            .iter()
            .map(|d| {
                if let Some((_, region)) = distinct.iter().find(|(b, _)| *b == d.bounds) {
                    return region.clone();
                }
                let region = std::sync::Arc::new(Region::from(d.bounds));
                distinct.push((d.bounds, region.clone()));
                region
            })
            .collect::<Vec<_>>();
        // The hash, once, outside the timed rounds.
        let mut h = Fnv(0xcbf2_9ce4_8422_2325);
        let mut records = 0u64;
        for (d, region) in dumped.iter().zip(&regions) {
            render::emit_records(
                d.feature.clone(),
                region,
                d.minzoom,
                d.maxzoom,
                &mut |r, _| {
                    records += 1;
                    hash_record(&mut h, r);
                    Ok(())
                },
            )
            .unwrap();
        }
        println!(
            "features {} records {records} hash {:016x}",
            dumped.len(),
            h.finish()
        );
        let mut best = f64::INFINITY;
        for _ in 0..rounds {
            let features = dumped.iter().map(|d| d.feature.clone()).collect::<Vec<_>>();
            let mut sum = 0u64;
            let start = std::time::Instant::now();
            for ((d, region), feature) in dumped.iter().zip(&regions).zip(features) {
                render::emit_records(feature, region, d.minzoom, d.maxzoom, &mut |r, _| {
                    sum = sum.wrapping_add(r.tile_id);
                    Ok(())
                })
                .unwrap();
            }
            let seconds = start.elapsed().as_secs_f64();
            best = best.min(seconds);
            println!("round {seconds:.3} s (checksum {sum:x})");
        }
        println!("best {best:.3} s");
    }
}
