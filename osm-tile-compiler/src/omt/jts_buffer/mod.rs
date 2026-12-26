//! Polygon buffer, union and grid snapping in f64 that follow the code paths
//! of the pinned JTS 1.20 and Planetiler 0.10.2 that
//! `FeatureMerge.mergeNearbyPolygons` takes, closely enough to reproduce its
//! output vertex for vertex in almost every cluster.
//!
//! - Buffer (`BufferOp`, mitre joins): offset curves port
//!   `BufferCurveSetBuilder`, `OffsetCurveBuilder`, `OffsetSegmentGenerator`
//!   and `BufferInputLineSimplifier`, each ring keeping its own start and
//!   direction. Noding follows `MCIndexNoder` with `RobustLineIntersector`,
//!   whose proper intersections are the double-double
//!   `CGAlgorithmsDD.intersection`. `BufferBuilder` is followed on JTS's own
//!   graph, with nodes only where the noder put them: `EdgeEndStar` order
//!   (and its replacement of an end by a collinear one), `BufferSubgraph`
//!   depth propagation from `RightmostEdgeFinder`, result edges, and
//!   `PolygonBuilder`'s maximal and minimal rings. Where JTS throws a
//!   `TopologyException`, the buffer is retried as `BufferOp` does: snap
//!   rounded on a grid of 12 and fewer significant digits.
//! - Union (`Geometry.union()`, the classic overlay by default): the
//!   `CascadedPolygonUnion` STR-tree and binary unions, each through
//!   `SnapIfNeededOverlayOp`, so a pair whose noding fails is snapped with
//!   `CommonBitsRemover` and `GeometrySnapper` and overlaid again.
//! - Snapping (`GeoUtils.snapAndFixPolygon`): pointwise rounding, or JTS's
//!   `GeometryPrecisionReducer` (a snap-rounding union) where that is invalid,
//!   of the input or of its zero buffer where the input is invalid too.
//! - Zero-distance buffers (`mergeOverlappingPolygons`, for landcover, park and
//!   water) with `BufferBuilder`'s noding validation.
//! - Java's `Math.hypot` and `Math.atan2` (fdlibm) bit for bit, and correctly
//!   rounded `Math.sin` and `Math.cos`, where the platform functions round
//!   differently.
//!
//! Rings come out in JTS orientation, clockwise shells and counter-clockwise
//! holes, and with JTS's start vertex, which later simplification depends on.
//! Coordinates are MVT units, 16 per tile pixel; scaling by a power of two
//! leaves every operation bit for bit equal to JTS's in pixels.
//!
//! Adapted from JTS (Copyright (c) 2016 Martin Davis and Vivid Solutions,
//! SPDX: EDL-1.0) and Planetiler (Apache-2.0). See
//! `src/omt/LICENSE.jts-edl-1.0.txt` and `src/omt/LICENSE.planetiler`.

mod bound;
mod graph;
mod java_math;
mod noding;
mod offset;
mod overlay;
#[cfg(test)]
mod snap_replay;
mod trace;

use geo::Orientation;
use geo::kernels::{Kernel, RobustKernel};
use geo_types::{Coord, LineString, MultiPolygon, Polygon};

// For the `super::jts_intersection` paths in the submodules.
use super::jts_intersection;

#[cfg(test)]
pub(super) use bound::area_bounds;
pub(super) use bound::certainly_below;
use graph::{Mode, build};
pub(super) use java_math::java_hypot;
use java_math::java_round;
#[cfg(test)]
use noding::node_float;
use noding::{Curve, Noded, Nodes, node_float_split, node_snap_round, noding_valid};
use offset::add_polygon;
use overlay::{area_curve, envelope_of, str_tree, union_tree};

type Point = [f64; 2];

type Envelope = ([f64; 2], [f64; 2]);

#[cfg(test)]
thread_local! {
    /// How `polygonize` and `build_curves` use the tracing builder in tests:
    /// 0 not at all, 1 as the build does, 2 also comparing each traced
    /// result with the graph build's.
    pub(super) static TRACE_MODE: std::cell::Cell<u8> = const { std::cell::Cell::new(1) };
    /// (calls, traced, seconds in the tracer) for member and negative
    /// buffers and for unions.
    pub(super) static TRACE_SITES: std::cell::Cell<[(usize, usize, f64); 3]> =
        const { std::cell::Cell::new([(0, 0, 0.0); 3]) };
    /// Traced results that differed from the graph build's, in mode 2.
    pub(super) static TRACE_MISMATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn trace_stats() -> ((usize, usize), [usize; 8]) {
    (
        trace::STATS.with(std::cell::Cell::get),
        trace::REASONS.with(std::cell::Cell::get),
    )
}

fn trace_enabled() -> bool {
    #[cfg(test)]
    {
        TRACE_MODE.with(std::cell::Cell::get) != 0
    }
    #[cfg(not(test))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("OTC_NO_TRACE").is_none())
    }
}

/// The traced polygons of `curves`, where they are in general position, or
/// else the nodes for [`node_float_split`], if they are known.
fn traced(curves: &[Curve], mode: Mode, site: usize) -> Result<MultiPolygon<f64>, Option<Nodes>> {
    if !trace_enabled() {
        return Err(None);
    }
    #[cfg(test)]
    let started = std::time::Instant::now();
    let result = trace::trace(curves, mode);
    #[cfg(test)]
    TRACE_SITES.with(|s| {
        let mut sites = s.get();
        sites[site].0 += 1;
        sites[site].1 += usize::from(result.is_ok());
        sites[site].2 += started.elapsed().as_secs_f64();
        s.set(sites);
    });
    #[cfg(not(test))]
    let _ = site;
    #[cfg(test)]
    if TRACE_MODE.with(std::cell::Cell::get) == 2
        && let Err(Some(nodes)) = &result
    {
        let given = node_float_split(curves, Some(nodes.clone()));
        if given != node_float_split(curves, None) {
            TRACE_MISMATCHES.with(|m| m.set(m.get() + 1));
            println!("NODES MISMATCH");
        }
    }
    let result = result?;
    #[cfg(test)]
    if TRACE_MODE.with(std::cell::Cell::get) == 2 {
        let reference = node_float(curves).and_then(|noded| build(noded, mode));
        if reference.as_ref() != Some(&result) {
            let count = TRACE_MISMATCHES.with(|m| {
                m.set(m.get() + 1);
                m.get()
            });
            if count <= 3 {
                println!(
                    "TRACE MISMATCH ({}): curves {:?}\n traced {:?}\n built {:?}",
                    if mode == Mode::Buffer {
                        "buffer"
                    } else {
                        "overlay"
                    },
                    curves
                        .iter()
                        .map(|c| (c.delta, c.points.clone()))
                        .collect::<Vec<_>>(),
                    result,
                    reference
                );
            }
        }
    }
    Ok(result)
}

const MITRE_LIMIT: f64 = 5.0;
const SIMPLIFY_FACTOR: f64 = 0.01;
const OFFSET_SEGMENT_SEPARATION_FACTOR: f64 = 0.05;
const INSIDE_TURN_VERTEX_SNAP_DISTANCE_FACTOR: f64 = 1.0e-3;
const CURVE_VERTEX_SNAP_DISTANCE_FACTOR: f64 = 1.0e-6;
/// Bounds the quadratic parts (hole assignment, nested components).
const MAX_SEGMENTS: usize = 1 << 18;

/// `BufferOp(geometry, JOIN_MITRE).getResultGeometry(distance)` for polygons,
/// in MVT units (16 per tile pixel, the unit Planetiler's JTS works in).
/// `None` when the input is outside the bounds this implementation supports.
pub(super) fn buffer(input: &MultiPolygon<f64>, distance: f64) -> Option<MultiPolygon<f64>> {
    if !distance.is_finite() {
        return None;
    }
    buffer_curves(input, distance, offset_curves(input, distance))
}

/// The raw offset curves `BufferCurveSetBuilder` makes for `input` at full
/// precision, before noding.
fn offset_curves(input: &MultiPolygon<f64>, distance: f64) -> Vec<Curve> {
    let mut curves = Vec::new();
    for polygon in &input.0 {
        add_polygon::<true>(polygon, distance, None, &mut curves);
    }
    curves
}

/// [`buffer`] from the full-precision offset curves of `input`.
fn buffer_curves(
    input: &MultiPolygon<f64>,
    distance: f64,
    curves: Vec<Curve>,
) -> Option<MultiPolygon<f64>> {
    if let Some(result) = build_curves(curves, distance, None) {
        return Some(result);
    }
    // BufferOp.bufferReducedPrecision: snap-rounded noding on a grid scaled
    // to the envelope, from 12 significant digits down.
    let env_max = input
        .0
        .iter()
        .flat_map(|p| {
            p.exterior()
                .0
                .iter()
                .chain(p.interiors().iter().flat_map(|r| &r.0))
        })
        .map(|c| (c.x / PIXEL).abs().max((c.y / PIXEL).abs()))
        .fold(0.0, f64::max);
    let expand = if distance > 0.0 {
        distance / PIXEL
    } else {
        0.0
    };
    let env_digits = ((env_max + 2.0 * expand).ln() / 10f64.ln() + 1.0) as i32;
    for digits in (0..=12).rev() {
        let scale = format!("1e{}", digits - env_digits).parse::<f64>().ok()?;
        if let Some(result) = buffer_with(input, distance, Some(scale)) {
            return Some(result);
        }
    }
    None
}

/// MVT units per tile pixel.
const PIXEL: f64 = 16.0;

fn buffer_with(
    input: &MultiPolygon<f64>,
    distance: f64,
    scale: Option<f64>,
) -> Option<MultiPolygon<f64>> {
    let mut curves = Vec::new();
    for polygon in &input.0 {
        add_polygon::<true>(polygon, distance, scale, &mut curves);
    }
    build_curves(curves, distance, scale)
}

fn build_curves(
    curves: Vec<Curve>,
    distance: f64,
    scale: Option<f64>,
) -> Option<MultiPolygon<f64>> {
    let mut nodes = None;
    if scale.is_none() && distance != 0.0 {
        match traced(&curves, Mode::Buffer, usize::from(distance < 0.0)) {
            Ok(result) => return Some(result),
            Err(known) => nodes = known,
        }
    }
    let (noded, split) = match scale {
        None => {
            let (noded, split) = node_float_split(&curves, nodes)?;
            (noded, Some(split))
        }
        Some(scale) => (node_snap_round(&curves, scale, true)?, None),
    };
    // BufferBuilder checks the noding of a zero-distance buffer with a
    // FastNodingValidator and throws where it is incomplete.
    if distance == 0.0 && !noding_valid(&noded, split.as_deref())? {
        return None;
    }
    if let Some(result) = single_ring(&noded) {
        return Some(result);
    }
    build(noded, Mode::Buffer)
}

/// What `build` makes of a buffer whose noding left one closed edge that
/// touches nothing: the ring itself as the shell, in JTS shell order
/// (clockwise, interior on the right), starting at the edge's start. `None`
/// for anything else, which `build` handles.
fn single_ring(noded: &[Noded]) -> Option<MultiPolygon<f64>> {
    let [Noded { points, delta }] = noded else {
        return None;
    };
    if points.len() < 4 || points.first() != points.last() || delta.abs() != 1 {
        return None;
    }
    let area = signed_area(points);
    // Crossing from right to left adds `delta`: the interior, at depth 1
    // against the outside's 0, is on the left when `delta` is 1.
    let ring: Vec<Point> = match (area > 0.0, *delta == 1) {
        // Counter-clockwise with the interior on the left: reversed.
        (true, true) => points.iter().rev().copied().collect(),
        // Clockwise with the interior on the right: as it is.
        (false, false) if area < 0.0 => points.clone(),
        _ => return None,
    };
    let line = LineString::new(
        ring.into_iter()
            .map(|p| Coord { x: p[0], y: p[1] })
            .collect(),
    );
    Some(MultiPolygon(vec![Polygon::new(line, vec![])]))
}

/// Counts of `single_ring` against `build` over buffered members, for the
/// replay check: (applied, matched).
#[cfg(test)]
pub(super) fn single_ring_check(member: &MultiPolygon<f64>, distance: f64) -> (bool, bool) {
    let curves = offset_curves(member, distance);
    let Some(noded) = node_float(&curves) else {
        return (false, true);
    };
    let Some(fast) = single_ring(&noded) else {
        return (false, true);
    };
    let slow = build(noded, Mode::Buffer);
    (true, slow.as_ref() == Some(&fast))
}

/// `FeatureMerge.bufferUnionUnbuffer` for one proximity cluster: each polygon
/// buffered by `distance`, the union, and the union buffered back. A large
/// cluster that lost too much area falls back to unbuffering the buffered
/// collection, or to the plain union.
pub(super) fn buffer_union_unbuffer(
    cluster: &[MultiPolygon<f64>],
    distance: f64,
    drop_below: f64,
) -> Option<MultiPolygon<f64>> {
    use geo::Area;
    if drop_below > 0.0 && distance > 1.0 && certainly_below(cluster, distance, drop_below) {
        return Some(MultiPolygon(vec![]));
    }
    let expanded = cluster
        .iter()
        .map(|g| buffer(g, distance))
        .collect::<Option<Vec<_>>>()?;
    let mut merged = buffer(&union(&expanded)?, -distance)?;
    let largest = cluster
        .iter()
        .map(Area::unsigned_area)
        .fold(0_f64, f64::max);
    // 100 tile pixels squared.
    if largest > 100.0 * PIXEL * PIXEL && merged.unsigned_area() < largest * 0.95 {
        let collection = MultiPolygon(expanded.into_iter().flat_map(|g| g.0).collect());
        let alternate = buffer(&collection, -distance)?;
        if alternate.unsigned_area() < largest * 0.95 {
            return union(cluster);
        }
        if alternate.unsigned_area() > merged.unsigned_area() {
            merged = alternate;
        }
    }
    Some(merged)
}

/// [`buffer_union_unbuffer`] with the seconds each stage took: area bound,
/// member buffers, union, unbuffer. `None` stages were skipped.
#[cfg(test)]
pub(super) fn buffer_union_unbuffer_timed(
    cluster: &[MultiPolygon<f64>],
    distance: f64,
    drop_below: f64,
    times: &mut [f64; 4],
) -> Option<MultiPolygon<f64>> {
    use std::time::Instant;
    let t0 = Instant::now();
    if drop_below > 0.0 && distance > 1.0 && certainly_below(cluster, distance, drop_below) {
        times[0] += t0.elapsed().as_secs_f64();
        return Some(MultiPolygon(vec![]));
    }
    let t1 = Instant::now();
    let expanded = cluster
        .iter()
        .map(|g| buffer(g, distance))
        .collect::<Option<Vec<_>>>()?;
    let t2 = Instant::now();
    let u = union(&expanded)?;
    let t3 = Instant::now();
    let merged = buffer(&u, -distance)?;
    let t4 = Instant::now();
    times[0] += (t1 - t0).as_secs_f64();
    times[1] += (t2 - t1).as_secs_f64();
    times[2] += (t3 - t2).as_secs_f64();
    times[3] += (t4 - t3).as_secs_f64();
    Some(merged)
}

/// `Geometry.union()` of a collection of valid polygons: JTS's classic
/// `UnaryUnionOp`, which unions them through `CascadedPolygonUnion`'s
/// STR-tree in binary steps. Each step nodes only its two operands.
pub(super) fn union(inputs: &[MultiPolygon<f64>]) -> Option<MultiPolygon<f64>> {
    let polygons = inputs.iter().flat_map(|m| &m.0).collect::<Vec<_>>();
    if polygons.is_empty() {
        return Some(MultiPolygon(vec![]));
    }
    let tree = str_tree(polygons.iter().map(|p| envelope_of(p)).collect());
    Some(union_tree(&tree, &polygons)?.into_polygons())
}

/// Planetiler's `GeoUtils.snapAndFixPolygon` onto the MVT grid (one unit):
/// pointwise rounding when that stays valid, otherwise JTS's
/// `GeometryPrecisionReducer`, an OverlayNG union of the snap-rounded rings,
/// of the input or, where the input is invalid, of its zero buffer.
/// Rings come out with integer coordinates.
pub(super) fn snap_and_fix(input: &MultiPolygon<f64>) -> Option<MultiPolygon<f64>> {
    // GeoUtils.PointwiseRounder: a ring of fewer than four points after
    // dropping repeated rounded points disappears, and with its shell the
    // whole polygon.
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
    if jts_valid(&pointwise) {
        return Some(pointwise);
    }
    fix_and_reduce(input)
}

/// [`snap_and_fix`] of an input whose pointwise rounding is known not to be
/// valid.
pub(super) fn fix_and_reduce(input: &MultiPolygon<f64>) -> Option<MultiPolygon<f64>> {
    // An invalid input is first repaired with GeoUtils.fixPolygon, a zero
    // buffer, so that, for example, a hole the erosion left outside its
    // shell does not reach the precision reducer.
    let repaired;
    let input = if jts_valid(input) {
        input
    } else {
        repaired = buffer(input, 0.0)?;
        &repaired
    };
    // PrecisionReducer.reducePrecision: OverlayNG with a SnapRoundingNoder
    // at the target precision.
    let mut curves = Vec::new();
    for polygon in &input.0 {
        let rings = std::iter::once((polygon.exterior(), true))
            .chain(polygon.interiors().iter().map(|ring| (ring, false)));
        for (ring, shell) in rings {
            let points = clean(ring);
            if points.len() < 4 {
                continue;
            }
            curves.push(area_curve(points, shell));
        }
    }
    build_noded(node_snap_round(&curves, PIXEL, false)?, Mode::Overlay)
}

/// `build` of noded strings, traced where every string is a closed ring that
/// meets no other: noding leaves such rings as they are, so they are the
/// curves and the noding at once.
fn build_noded(noded: Vec<Noded>, mode: Mode) -> Option<MultiPolygon<f64>> {
    let closed =
        |string: &Noded| string.points.len() >= 4 && string.points.first() == string.points.last();
    if !trace_enabled() || !noded.iter().all(closed) {
        return build(noded, mode);
    }
    let curves = noded
        .into_iter()
        .map(|Noded { points, delta }| Curve { points, delta })
        .collect::<Vec<_>>();
    #[cfg(test)]
    let started = std::time::Instant::now();
    let traced = trace::trace_apart_only(&curves, mode);
    #[cfg(test)]
    TRACE_SITES.with(|s| {
        let mut sites = s.get();
        sites[2].0 += 1;
        sites[2].1 += usize::from(traced.is_some());
        sites[2].2 += started.elapsed().as_secs_f64();
        s.set(sites);
    });
    #[cfg(test)]
    let verify = traced.is_some() && TRACE_MODE.with(std::cell::Cell::get) == 2;
    #[cfg(not(test))]
    let verify = false;
    if traced.is_some() && !verify {
        return traced;
    }
    let noded = curves
        .into_iter()
        .map(|Curve { points, delta }| Noded { points, delta })
        .collect();
    let built = build(noded, mode);
    #[cfg(test)]
    if verify && built != traced {
        TRACE_MISMATCHES.with(|m| m.set(m.get() + 1));
    }
    built
}

/// JTS `Geometry.isValid` for the polygons `snap_and_fix` checks. The geo
/// rules of `polygon_validity` skip segment pairs that share an end, so they
/// accept a ring that turns back on itself at a vertex (a collinear ring among
/// them), which JTS reports as a self-intersection.
fn jts_valid(polygons: &MultiPolygon<f64>) -> bool {
    let doubles_back = |ring: &LineString<f64>| {
        let points = &ring.0;
        let n = points.len().saturating_sub(1);
        (0..n).any(|i| {
            let (a, b, c) = (
                point(&points[(i + n - 1) % n]),
                point(&points[i]),
                point(&points[i + 1]),
            );
            let (u, v) = ([a[0] - b[0], a[1] - b[1]], [c[0] - b[0], c[1] - b[1]]);
            orientation(a, b, c) == Orientation::Collinear && u[0] * v[0] + u[1] * v[1] > 0.0
        })
    };
    // Cheaper than the sweeps, and true of most slices that need a repair.
    !polygons
        .0
        .iter()
        .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()))
        .any(doubles_back)
        && super::polygon_validity::is_valid(polygons)
}

fn point(c: &Coord<f64>) -> Point {
    [c.x, c.y]
}

/// `CoordinateArrays.removeRepeatedOrInvalidPoints`.
fn clean(ring: &LineString<f64>) -> Vec<Point> {
    let mut points = Vec::with_capacity(ring.0.len());
    for p in &ring.0 {
        let p = point(p);
        if p.iter().all(|v| v.is_finite()) && points.last() != Some(&p) {
            points.push(p);
        }
    }
    points
}

/// Twice the signed area; positive for counter-clockwise rings.
fn signed_area(ring: &[Point]) -> f64 {
    ring.windows(2)
        .map(|e| e[0][0] * e[1][1] - e[1][0] * e[0][1])
        .sum()
}

fn orientation(a: Point, b: Point, c: Point) -> Orientation {
    let coord = |p: Point| Coord { x: p[0], y: p[1] };
    RobustKernel::orient2d(coord(a), coord(b), coord(c))
}

/// `Coordinate.distance`.
fn distance(a: Point, b: Point) -> f64 {
    java_hypot(a[0] - b[0], a[1] - b[1])
}

/// How far apart a squared distance and its bound must be, relatively, for
/// plain floating point to order the distances as `distance` would.
const SQUARE_MARGIN: f64 = 1.0e-9;

/// How `distance(a, b)` compares with a positive limit.
fn distance_order(a: Point, b: Point, limit: f64) -> std::cmp::Ordering {
    let (dx, dy) = (a[0] - b[0], a[1] - b[1]);
    let (square, bound) = (dx * dx + dy * dy, limit * limit);
    if square > bound * (1.0 + SQUARE_MARGIN) {
        std::cmp::Ordering::Greater
    } else if square < bound * (1.0 - SQUARE_MARGIN) {
        std::cmp::Ordering::Less
    } else {
        distance(a, b).total_cmp(&limit)
    }
}

/// `distance(a, b) < limit`, for a positive limit.
fn closer(a: Point, b: Point, limit: f64) -> bool {
    distance_order(a, b, limit).is_lt()
}

/// `distance(a, b) > limit`, for a positive limit.
fn farther(a: Point, b: Point, limit: f64) -> bool {
    distance_order(a, b, limit).is_gt()
}

/// `point_to_segment(p, a, b) > limit`, for a positive limit.
fn farther_from_segment(p: Point, a: Point, b: Point, limit: f64) -> bool {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (px, py) = (p[0] - a[0], p[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let along = px * dx + py * dy;
    // The squared distance, times `len2` where `p` projects inside.
    let (square, bound) = if along <= 0.0 {
        (px * px + py * py, limit * limit)
    } else if along >= len2 {
        let (qx, qy) = (p[0] - b[0], p[1] - b[1]);
        (qx * qx + qy * qy, limit * limit)
    } else {
        let cross = py * dx - px * dy;
        (cross * cross, limit * limit * len2)
    };
    if square > bound * (1.0 + SQUARE_MARGIN) {
        true
    } else if square < bound * (1.0 - SQUARE_MARGIN) {
        false
    } else {
        point_to_segment(p, a, b) > limit
    }
}

/// `Distance.pointToSegment`.
fn point_to_segment(p: Point, a: Point, b: Point) -> f64 {
    if a == b {
        return distance(p, a);
    }
    let len2 = (b[0] - a[0]) * (b[0] - a[0]) + (b[1] - a[1]) * (b[1] - a[1]);
    let r = ((p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1])) / len2;
    if r <= 0.0 {
        return distance(p, a);
    }
    if r >= 1.0 {
        return distance(p, b);
    }
    let s = ((a[1] - p[1]) * (b[0] - a[0]) - (a[0] - p[0]) * (b[1] - a[1])) / len2;
    s.abs() * len2.sqrt()
}

fn polygonize(curves: Vec<Curve>, mode: Mode) -> Option<MultiPolygon<f64>> {
    match traced(&curves, mode, 2) {
        Ok(result) => Some(result),
        Err(nodes) => build(node_float_split(&curves, nodes)?.0, mode),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::Area;

    #[test]
    fn zero_buffer_takes_depth_from_jts_least_stabbed_segment() {
        // Pomorskie 14/8986/5261, relation 13340268 (grassland around
        // ponds), in MVT units. The ray from the westmost pond's rightmost
        // point crosses the two ponds east of it; JTS's DepthSegment order
        // picks the lower pond's edge, so even this valid polygon loses that
        // pond in buffer(0), as Planetiler's tile does after its repair.
        let ring = |points: &[(f64, f64)]| LineString::from(points.to_vec());
        let shell = ring(&[
            (2857.625, 1438.1875),
            (3774.625, 1376.375),
            (3896.5, 1363.5625),
            (4083.9375, 1543.0),
            (4160.0, 1614.2778705284),
            (4160.0, 2758.317262135446),
            (3896.8125, 2491.3125),
            (3633.9375, 3125.375),
            (3347.9375, 3792.0625),
            (3168.9375, 3768.375),
            (2706.0625, 3696.0),
            (2678.25, 4028.4375),
            (2373.625, 4000.625),
            (1775.125, 3869.1875),
            (1855.5625, 3266.125),
            (1897.3125, 2922.8125),
            (2732.375, 3037.25),
            (2775.625, 2536.1875),
            (2809.6875, 2036.6875),
            (2857.625, 1438.1875),
        ]);
        let west = ring(&[
            (1897.3125, 3301.6875),
            (1823.0625, 3864.5625),
            (2627.1875, 3985.1875),
            (2689.0625, 3437.75),
            (1897.3125, 3301.6875),
        ]);
        let upper = ring(&[
            (3536.5, 3215.0625),
            (2760.1875, 3106.8125),
            (2732.375, 3382.0625),
            (3418.9375, 3493.375),
            (3536.5, 3215.0625),
        ]);
        let lower = ring(&[
            (2732.375, 3428.4375),
            (2720.0, 3660.4375),
            (3326.1875, 3747.0),
            (3403.5, 3530.5),
            (2732.375, 3428.4375),
        ]);
        let input = MultiPolygon(vec![Polygon::new(shell, vec![west, upper, lower])]);
        let out = buffer(&input, 0.0).unwrap();
        assert_eq!(out.0.len(), 1);
        let mut starts = out.0[0]
            .interiors()
            .iter()
            .map(|h| (h.0[0].x, h.0[0].y))
            .collect::<Vec<_>>();
        starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(starts, vec![(2732.375, 3428.4375), (3536.5, 3215.0625)]);
    }

    fn square(x: f64, y: f64, size: f64) -> MultiPolygon<f64> {
        MultiPolygon(vec![Polygon::new(
            LineString::from(vec![
                (x, y),
                (x + size, y),
                (x + size, y + size),
                (x, y + size),
                (x, y),
            ]),
            vec![],
        )])
    }

    #[test]
    fn comparisons_from_squares_match_the_distances() {
        let mut state = 5u64;
        let mut point = || {
            [0, 1].map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                (state >> 40) as f64 / 7.0 % 50.0
            })
        };
        for _ in 0..100_000 {
            let (p, a, b) = (point(), point(), point());
            let (to_a, to_segment) = (distance(p, a), point_to_segment(p, a, b));
            for limit in [8.0, to_a, to_a.next_up(), to_a.next_down()] {
                assert_eq!(closer(p, a, limit), to_a < limit);
                assert_eq!(farther(p, a, limit), to_a > limit);
            }
            for limit in [
                8.0,
                to_segment,
                to_segment.next_up(),
                to_segment.next_down(),
            ] {
                assert_eq!(farther_from_segment(p, a, b, limit), to_segment > limit);
            }
        }
    }

    #[test]
    fn mitred_square_buffer_and_erosion() {
        let grown = buffer(&square(0., 0., 10.), 1.).unwrap();
        assert_eq!(grown.0.len(), 1);
        assert!((grown.unsigned_area() - 144.).abs() < 1e-9);
        let shrunk = buffer(&square(0., 0., 10.), -1.).unwrap();
        assert!((shrunk.unsigned_area() - 64.).abs() < 1e-9);
        assert!(buffer(&square(0., 0., 10.), -6.).unwrap().0.is_empty());
    }

    #[test]
    fn union_of_overlapping_and_disjoint_squares() {
        let merged = union(&[square(0., 0., 2.), square(1., 1., 2.), square(5., 5., 1.)]).unwrap();
        assert_eq!(merged.0.len(), 2);
        assert!((merged.unsigned_area() - 8.).abs() < 1e-12);
    }

    #[test]
    fn union_keeps_hole_and_jts_orientation() {
        let frame = MultiPolygon(vec![Polygon::new(
            LineString::from(vec![(0., 0.), (6., 0.), (6., 6.), (0., 6.), (0., 0.)]),
            vec![LineString::from(vec![
                (2., 2.),
                (2., 4.),
                (4., 4.),
                (4., 2.),
                (2., 2.),
            ])],
        )]);
        let merged = union(&[frame, square(10., 10., 1.)]).unwrap();
        let polygon = merged.0.iter().find(|p| p.interiors().len() == 1).unwrap();
        assert!(signed_area(&clean(polygon.exterior())) < 0.);
        assert!(signed_area(&clean(&polygon.interiors()[0])) > 0.);
        assert!((merged.unsigned_area() - 33.).abs() < 1e-12);
    }

    #[test]
    fn single_ring_matches_the_graph_build() {
        let shapes = [
            square(0.0, 0.0, 64.0),
            MultiPolygon(vec![Polygon::new(
                LineString::from(vec![(0.0, 0.0), (80.0, 0.0), (40.0, 50.0), (0.0, 0.0)]),
                vec![],
            )]),
            // Clockwise input, and an L shape whose inward offset folds.
            MultiPolygon(vec![Polygon::new(
                LineString::from(vec![
                    (0.0, 0.0),
                    (0.0, 30.0),
                    (30.0, 30.0),
                    (30.0, 0.0),
                    (0.0, 0.0),
                ]),
                vec![],
            )]),
            MultiPolygon(vec![Polygon::new(
                LineString::from(vec![
                    (0.0, 0.0),
                    (60.0, 0.0),
                    (60.0, 20.0),
                    (20.0, 20.0),
                    (20.0, 60.0),
                    (0.0, 60.0),
                    (0.0, 0.0),
                ]),
                vec![],
            )]),
        ];
        let mut applied = 0;
        for shape in &shapes {
            for distance in [4.0, 12.0, -2.0, -6.0] {
                let noded = node_float(&offset_curves(shape, distance)).unwrap();
                if let Some(fast) = single_ring(&noded) {
                    applied += 1;
                    assert_eq!(build(noded, Mode::Buffer), Some(fast), "{distance}");
                }
            }
        }
        assert!(applied >= 8, "the fast path ran {applied} times");
    }

    #[test]
    fn traced_builds_equal_graph_builds() {
        // Pseudo-random quadrilaterals a few units apart, at odd
        // coordinates so that nothing is collinear: the buffers, the unions
        // and most unbuffers only ever cross properly.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |range: f64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64 * range
        };
        let mut clusters = Vec::new();
        for _ in 0..200 {
            let mut cluster = Vec::new();
            for member in 0..2 + (random(4.0) as usize) {
                let (x, y) = (member as f64 * 19.0 + random(9.0), random(30.0));
                let (w, h) = (9.0 + random(12.0), 9.0 + random(12.0));
                let mut corner = |x: f64, y: f64| (x + random(3.0), y + random(3.0));
                let ring = vec![
                    corner(x, y),
                    corner(x, y + h),
                    corner(x + w, y + h),
                    corner(x + w, y),
                ];
                cluster.push(MultiPolygon(vec![Polygon::new(
                    LineString::from(ring),
                    vec![],
                )]));
            }
            clusters.push(cluster);
        }
        let run = |mode: u8| {
            TRACE_MODE.with(|m| m.set(mode));
            let merged = clusters
                .iter()
                .map(|cluster| buffer_union_unbuffer(cluster, 8.0, 0.0))
                .collect::<Vec<_>>();
            TRACE_MODE.with(|m| m.set(1));
            merged
        };
        let (_, traced_before) = trace::STATS.with(std::cell::Cell::get);
        let traced = run(2);
        let (_, traced_after) = trace::STATS.with(std::cell::Cell::get);
        assert!(
            traced_after - traced_before >= 400,
            "traced {} builds",
            traced_after - traced_before
        );
        assert_eq!(TRACE_MISMATCHES.with(std::cell::Cell::get), 0);
        assert_eq!(traced, run(0));
        assert!(traced.iter().flatten().any(|merged| merged.0.len() == 1));
    }

    #[test]
    fn a_refused_trace_gives_the_nodes_of_the_noder() {
        // Pseudo-random rings on a small grid, which touch, overlap in
        // lines and fold back all the time.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move |range: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % range
        };
        let (mut given, mut large) = (0, 0);
        for round in 0..4000 {
            let grid = 4 + random(12);
            let curves = (0..1 + random(4))
                .map(|_| {
                    let mut points = (0..3 + random(if round % 4 == 0 { 20 } else { 6 }))
                        .map(|_| [random(grid), random(grid)].map(|v| v as f64 - 3.0))
                        .collect::<Vec<Point>>();
                    points.dedup();
                    if points.len() < 3 || points.first() == points.last() {
                        points = vec![[0.0, 0.0], [2.0, 0.0], [0.0, 2.0]];
                    }
                    points.push(points[0]);
                    let delta = if random(2) == 0 { 1 } else { -1 };
                    Curve { points, delta }
                })
                .collect::<Vec<_>>();
            for mode in [Mode::Buffer, Mode::Overlay] {
                let Err(Some(nodes)) = trace::trace(&curves, mode) else {
                    continue;
                };
                given += 1;
                large += usize::from(curves.iter().map(|c| c.points.len()).sum::<usize>() > 40);
                assert!(
                    node_float_split(&curves, Some(nodes)) == node_float_split(&curves, None),
                    "round {round}"
                );
            }
        }
        assert!(given > 4000 && large > 500, "{given} given, {large} large");
    }
}
