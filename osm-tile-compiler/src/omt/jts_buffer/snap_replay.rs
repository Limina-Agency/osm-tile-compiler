//! Offline replay of the tile slices dumped with `OTC_SNAP_DUMP`:
//! `OTC_BENCH_SNAPS=<file> cargo test --release --features
//! benchmark-profiling --lib snap_replay -- --ignored --nocapture`.

use super::*;
use std::time::Instant;

#[derive(serde::Deserialize)]
struct Slice {
    site: String,
    polygons: Vec<Vec<Vec<[u64; 2]>>>,
}

fn slices() -> Option<Vec<(String, MultiPolygon<f64>)>> {
    let path = std::env::var("OTC_BENCH_SNAPS").ok()?;
    let text = std::fs::read_to_string(path).unwrap();
    let line = |r: &Vec<[u64; 2]>| {
        LineString(
            r.iter()
                .map(|p| Coord {
                    x: f64::from_bits(p[0]),
                    y: f64::from_bits(p[1]),
                })
                .collect(),
        )
    };
    Some(
        text.lines()
            .map(|l| {
                let slice: Slice = serde_json::from_str(l).unwrap();
                let polygons = slice
                    .polygons
                    .iter()
                    .map(|rings| {
                        Polygon::new(line(&rings[0]), rings[1..].iter().map(line).collect())
                    })
                    .collect();
                (slice.site, MultiPolygon(polygons))
            })
            .collect(),
    )
}

fn digest(hash: &mut u64, result: &Option<MultiPolygon<f64>>) {
    let mut mix = |v: u64| {
        *hash ^= v;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    match result {
        None => mix(1),
        Some(polygons) => {
            mix(2 + polygons.0.len() as u64);
            for polygon in &polygons.0 {
                for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
                    mix(ring.0.len() as u64);
                    for c in &ring.0 {
                        mix(c.x.to_bits());
                        mix(c.y.to_bits());
                    }
                }
            }
        }
    }
}

/// Total time and a digest of every result.
#[test]
#[ignore]
fn snap_replay_total() {
    let Some(slices) = slices() else {
        return;
    };
    let mode = std::env::var("OTC_TRACE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    TRACE_MODE.with(|m| m.set(mode));
    let started = Instant::now();
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for (_, input) in &slices {
        digest(&mut hash, &snap_and_fix(input));
    }
    println!(
        "slices {}, total {:.2}s, digest {hash:016x}, mismatches {}",
        slices.len(),
        started.elapsed().as_secs_f64(),
        TRACE_MISMATCHES.with(std::cell::Cell::get)
    );
    println!(
        "trace stats {:?}, sites {:?}",
        trace_stats(),
        TRACE_SITES.with(std::cell::Cell::get)
    );
}

/// Where the time goes, by site and outcome.
#[test]
#[ignore]
fn snap_replay_stages() {
    let Some(slices) = slices() else {
        return;
    };
    // (site, outcome) -> (slices, vertices, seconds in [pointwise check,
    // input check, zero buffer, snap rounding, build]).
    type Row = (usize, usize, [f64; 5]);
    let mut rows = std::collections::BTreeMap::<(String, &str, usize), Row>::new();
    for (site, input) in &slices {
        let vertices: usize = input
            .0
            .iter()
            .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()))
            .map(|r| r.0.len())
            .sum();
        let mut times = [0.0; 5];
        let mut lap = Instant::now();
        let mut mark = |slot: usize, times: &mut [f64; 5]| {
            times[slot] += lap.elapsed().as_secs_f64();
            lap = Instant::now();
        };
        let round_ring = |ring: &LineString<f64>| {
            if ring.0.len() < 4 {
                return None;
            }
            let mut points = Vec::<Point>::with_capacity(ring.0.len());
            for c in &ring.0 {
                let p = [java_round(c.x), java_round(c.y)];
                if points.last() != Some(&p) {
                    points.push(p);
                }
            }
            (points.len() >= 4).then_some(points)
        };
        let line = |ring: Vec<Point>| {
            LineString::new(
                ring.into_iter()
                    .map(|p| Coord { x: p[0], y: p[1] })
                    .collect(),
            )
        };
        let pointwise = MultiPolygon(
            input
                .0
                .iter()
                .filter_map(|p| {
                    let shell = round_ring(p.exterior())?;
                    let holes = p
                        .interiors()
                        .iter()
                        .filter_map(round_ring)
                        .map(line)
                        .collect();
                    Some(Polygon::new(line(shell), holes))
                })
                .collect(),
        );
        let pointwise_valid = jts_valid(&pointwise);
        mark(0, &mut times);
        let outcome = if pointwise_valid {
            "pointwise"
        } else {
            let input_valid = jts_valid(input);
            mark(1, &mut times);
            let repaired;
            let source = if input_valid {
                Some(input)
            } else {
                repaired = buffer(input, 0.0);
                repaired.as_ref()
            };
            mark(2, &mut times);
            let result = source.and_then(|source| {
                let mut curves = Vec::new();
                for polygon in &source.0 {
                    let rings = std::iter::once((polygon.exterior(), true))
                        .chain(polygon.interiors().iter().map(|ring| (ring, false)));
                    for (ring, shell) in rings {
                        let points = clean(ring);
                        if points.len() >= 4 {
                            curves.push(area_curve(points, shell));
                        }
                    }
                }
                let noded = node_snap_round(&curves, PIXEL, false);
                mark(3, &mut times);
                let built = build(noded?, Mode::Overlay);
                mark(4, &mut times);
                built
            });
            match (input_valid, result.is_some()) {
                (true, true) => "reduced",
                (false, true) => "repaired+reduced",
                (_, false) => "undecided",
            }
        };
        let bucket = match vertices {
            0..=50 => 50,
            51..=200 => 200,
            201..=1000 => 1000,
            _ => usize::MAX,
        };
        let row = rows.entry((site.clone(), outcome, bucket)).or_default();
        row.0 += 1;
        row.1 += vertices;
        for (sum, time) in row.2.iter_mut().zip(times) {
            *sum += time;
        }
    }
    println!("site outcome slices vertices | pointwise input_check zero_buffer snap_round build");
    for ((site, outcome, bucket), (n, v, t)) in &rows {
        println!(
            "{site} {outcome} <={bucket} {n} {v} | {:.2} {:.2} {:.2} {:.2} {:.2}",
            t[0], t[1], t[2], t[3], t[4]
        );
    }
}
