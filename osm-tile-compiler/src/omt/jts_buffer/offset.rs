//! Offset curves: `BufferCurveSetBuilder`, `OffsetCurveBuilder`,
//! `OffsetSegmentGenerator` and `BufferInputLineSimplifier`.

use std::borrow::Cow;

use geo::Orientation;
use geo_types::{LineString, Polygon};

use super::java_math::{java_atan2, java_hypot, java_round, java_sin_cos};
use super::noding::{Curve, intersections};
use super::{
    CURVE_VERTEX_SNAP_DISTANCE_FACTOR, INSIDE_TURN_VERTEX_SNAP_DISTANCE_FACTOR, MITRE_LIMIT,
    OFFSET_SEGMENT_SEPARATION_FACTOR, PIXEL, Point, SIMPLIFY_FACTOR, clean, closer, distance,
    farther, farther_from_segment, orientation, point, point_to_segment, signed_area,
};

/// `PrecisionModel(scale).makePrecise` on tile-pixel ordinates.
fn precise(p: Point, scale: Option<f64>) -> Point {
    match scale {
        None => p,
        Some(scale) => p.map(|v| java_round(v / PIXEL * scale) / scale * PIXEL),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

impl Side {
    fn opposite(self) -> Self {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// `BufferCurveSetBuilder.addPolygon`. `EXACT` curves have JTS's coordinates
/// bit for bit; the others take the same path in plain floating point, within
/// rounding of the exact ones, for the area bound. Those keep the curves of
/// holes that close up, which turn the other way round and so only add to the
/// area inside.
pub(super) fn add_polygon<const EXACT: bool>(
    polygon: &Polygon<f64>,
    distance: f64,
    scale: Option<f64>,
    curves: &mut Vec<Curve>,
) {
    let (offset, side) = if distance < 0.0 {
        (-distance, Side::Right)
    } else {
        (distance, Side::Left)
    };
    let shell = clean(polygon.exterior());
    if distance < 0.0 && eroded_completely(polygon.exterior(), distance) {
        return;
    }
    if distance <= 0.0 && shell.len() < 3 {
        return;
    }
    // Shell: exterior on the left of a clockwise ring.
    add_ring_side::<EXACT>(&shell, offset, side, false, scale, curves);
    for hole in polygon.interiors() {
        let points = clean(hole);
        if distance > 0.0 && eroded_completely(hole, -distance) {
            continue;
        }
        add_ring_side::<EXACT>(&points, offset, side.opposite(), true, scale, curves);
    }
}

/// `BufferCurveSetBuilder.addRingSide`. `cw_left_interior` is whether the
/// polygon interior lies on the left of the ring when it is clockwise.
fn add_ring_side<const EXACT: bool>(
    coords: &[Point],
    offset: f64,
    mut side: Side,
    cw_left_interior: bool,
    scale: Option<f64>,
    curves: &mut Vec<Curve>,
) {
    if offset == 0.0 && coords.len() < 3 {
        return;
    }
    let mut left_interior = cw_left_interior;
    // Orientation.isCCWArea.
    if coords.len() >= 3 && signed_area(coords) > 0.0 {
        left_interior = !left_interior;
        side = side.opposite();
    }
    let Some(curve) = ring_curve::<EXACT>(coords, side, offset, scale) else {
        return;
    };
    if curve.len() < 2 || (EXACT && ring_curve_inverted(coords, offset, &curve)) {
        return;
    }
    // Depth increases by one across the curve towards its interior side.
    curves.push(Curve {
        points: curve,
        delta: if left_interior { 1 } else { -1 },
    });
}

/// `BufferCurveSetBuilder.isErodedCompletely`, on the uncleaned ring.
fn eroded_completely(ring: &LineString<f64>, buffer_distance: f64) -> bool {
    let coords = ring.0.iter().map(point).collect::<Vec<_>>();
    if coords.len() < 4 {
        return buffer_distance < 0.0;
    }
    if coords.len() == 4 {
        // isTriangleErodedCompletely, through Triangle.inCentre.
        let (a, b, c) = (coords[0], coords[1], coords[2]);
        let (len0, len1, len2) = (distance(b, c), distance(a, c), distance(a, b));
        let circum = len0 + len1 + len2;
        let centre = [
            (len0 * a[0] + len1 * b[0] + len2 * c[0]) / circum,
            (len0 * a[1] + len1 * b[1] + len2 * c[1]) / circum,
        ];
        return point_to_segment(centre, a, b) < buffer_distance.abs();
    }
    let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in &coords {
        for axis in 0..2 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    let smallest = (max[1] - min[1]).min(max[0] - min[0]);
    buffer_distance < 0.0 && 2.0 * buffer_distance.abs() > smallest
}

/// `BufferCurveSetBuilder.isRingCurveInverted`.
fn ring_curve_inverted(input: &[Point], offset: f64, curve: &[Point]) -> bool {
    if offset == 0.0 || input.len() <= 3 || input.len() >= 9 || curve.len() > 4 * input.len() {
        return false;
    }
    // hasPointOnBuffer
    let tolerance = 0.99 * offset.abs();
    let on_buffer = |p: Point| {
        input
            .windows(2)
            .all(|s| farther_from_segment(p, s[0], s[1], tolerance))
    };
    for i in 0..curve.len() - 1 {
        let v = curve[i];
        if on_buffer(v) {
            return false;
        }
        let next = curve[if i < curve.len() - 1 { i + 1 } else { 0 }];
        let mid = [(v[0] + next[0]) / 2.0, (v[1] + next[1]) / 2.0];
        if on_buffer(mid) {
            return false;
        }
    }
    true
}

/// `OffsetCurveBuilder.getRingCurve` for a closed ring and positive offset.
fn ring_curve<const EXACT: bool>(
    input: &[Point],
    side: Side,
    offset: f64,
    scale: Option<f64>,
) -> Option<Vec<Point>> {
    if input.len() <= 2 || input.first() != input.last() {
        return None;
    }
    if offset == 0.0 {
        return Some(input.iter().map(|&p| precise(p, scale)).collect());
    }
    // computeRingBufferCurve
    let mut tolerance = offset * SIMPLIFY_FACTOR;
    if side == Side::Right {
        tolerance = -tolerance;
    }
    let simplified = simplify(input, tolerance);
    let n = simplified.len() - 1;
    if n < 2 {
        return None;
    }
    let mut generator =
        SegmentGenerator::<EXACT>::new(offset, side, scale, simplified[n - 1], simplified[0]);
    // A mitre join adds at most two points per vertex.
    generator.points.reserve(2 * n + 2);
    for (i, &p) in simplified.iter().enumerate().skip(1) {
        generator.add_next_segment(p, i != 1);
    }
    generator.close_ring();
    Some(generator.points)
}

/// `BufferInputLineSimplifier.simplify`. A negative tolerance deletes shallow
/// clockwise concavities, a positive one counter-clockwise ones.
fn simplify(points: &[Point], signed_tolerance: f64) -> Cow<'_, [Point]> {
    let n = points.len();
    let is_ring = n >= 4 && points[0] == points[n - 1];
    let tolerance = signed_tolerance.abs();
    let concave = if signed_tolerance < 0.0 {
        Orientation::Clockwise
    } else {
        Orientation::CounterClockwise
    };
    // Which vertices are deleted; empty until one is, as in most rings.
    let mut deleted = Vec::<bool>::new();
    let next = |deleted: &[bool], index: usize| {
        let mut next = index + 1;
        while deleted.get(next) == Some(&true) {
            next += 1;
        }
        next
    };
    loop {
        let mut index = if is_ring { 0 } else { 1 };
        let mut mid = next(&deleted, index);
        let mut last = next(&deleted, mid);
        let mut changed = false;
        while last < n {
            let (p0, p1, p2) = (points[index], points[mid], points[last]);
            // isDeletable, including the pinned isShallowSampled call, which
            // measures the sampled vertices against the segment p0-p1.
            let deletable =
                orientation(p0, p1, p2) == concave && point_to_segment(p1, p0, p2) < tolerance && {
                    let step = ((last - index) / 10).max(1);
                    (index..last)
                        .step_by(step)
                        .all(|i| point_to_segment(points[i], p0, p1) < tolerance)
                };
            if deletable {
                deleted.resize(n, false);
                deleted[mid] = true;
                changed = true;
                index = last;
            } else {
                index = mid;
            }
            mid = next(&deleted, index);
            last = next(&deleted, mid);
        }
        if !changed {
            break;
        }
    }
    if deleted.is_empty() {
        return Cow::Borrowed(points);
    }
    let kept = points.iter().zip(&deleted);
    Cow::Owned(kept.filter_map(|(p, d)| (!d).then_some(*p)).collect())
}

/// `OffsetSegmentGenerator` with `JOIN_MITRE` and the default mitre limit.
struct SegmentGenerator<const EXACT: bool> {
    distance: f64,
    side: Side,
    scale: Option<f64>,
    s0: Point,
    s1: Point,
    s2: Point,
    offset0: (Point, Point),
    offset1: (Point, Point),
    points: Vec<Point>,
}

impl<const EXACT: bool> SegmentGenerator<EXACT> {
    fn new(distance: f64, side: Side, scale: Option<f64>, s1: Point, s2: Point) -> Self {
        Self {
            distance,
            side,
            scale,
            s0: s1,
            s1,
            s2,
            offset0: (s1, s2),
            offset1: offset_segment::<EXACT>(s1, s2, side, distance),
            points: Vec::new(),
        }
    }

    /// `OffsetSegmentString.addPt`, dropping near-duplicate vertices.
    fn add(&mut self, p: Point) {
        let p = precise(p, self.scale);
        if let Some(&last) = self.points.last()
            && closer(p, last, self.distance * CURVE_VERTEX_SNAP_DISTANCE_FACTOR)
        {
            return;
        }
        self.points.push(p);
    }

    fn close_ring(&mut self) {
        if let (Some(&first), Some(&last)) = (self.points.first(), self.points.last())
            && first != last
        {
            self.points.push(first);
        }
    }

    fn add_next_segment(&mut self, p: Point, add_start_point: bool) {
        self.s0 = self.s1;
        self.s1 = self.s2;
        self.s2 = p;
        // The segment's own offset, from when it was the next one.
        self.offset0 = self.offset1;
        self.offset1 = offset_segment::<EXACT>(self.s1, self.s2, self.side, self.distance);
        if self.s1 == self.s2 {
            return;
        }
        let turn = orientation(self.s0, self.s1, self.s2);
        let outside = (turn == Orientation::Clockwise && self.side == Side::Left)
            || (turn == Orientation::CounterClockwise && self.side == Side::Right);
        if turn == Orientation::Collinear {
            // addCollinear: only a reversal (two intersection points) adds a
            // bevelled end cap.
            if intersections(self.s0, self.s1, self.s1, self.s2).len() >= 2 {
                if add_start_point {
                    self.add(self.offset0.1);
                }
                self.add(self.offset1.0);
            }
        } else if outside {
            self.add_outside_turn();
        } else {
            self.add_inside_turn();
        }
    }

    fn add_outside_turn(&mut self) {
        if closer(
            self.offset0.1,
            self.offset1.0,
            self.distance * OFFSET_SEGMENT_SEPARATION_FACTOR,
        ) {
            // Use the endpoint of the longer segment.
            let point = if distance(self.s0, self.s1) > distance(self.s1, self.s2) {
                self.offset0.1
            } else {
                self.offset1.0
            };
            self.add(point);
            return;
        }
        // addMitreJoin
        let limit = MITRE_LIMIT * self.distance;
        let corner = self.s1;
        let (o0, o1) = (self.offset0, self.offset1);
        let tip = if EXACT {
            super::jts_intersection::intersection(o0.0, o0.1, o1.0, o1.1)
        } else {
            plain_intersection(o0.0, o0.1, o1.0, o1.1)
        };
        if let Some(p) = tip
            && !farther(p, corner, limit)
        {
            self.add(p);
            return;
        }
        if point_to_segment(corner, o0.1, o1.0) >= limit {
            self.add(o0.1);
            self.add(o1.0);
            return;
        }
        // addLimitedMitreJoin
        let angle = |a: Point, b: Point| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            if EXACT {
                java_atan2(dy, dx)
            } else {
                dy.atan2(dx)
            }
        };
        let interior = {
            let delta = angle(corner, self.s2) - angle(corner, self.s0);
            if delta <= -std::f64::consts::PI {
                delta + 2.0 * std::f64::consts::PI
            } else if delta > std::f64::consts::PI {
                delta - 2.0 * std::f64::consts::PI
            } else {
                delta
            }
        };
        let bisector = normalize_angle(angle(corner, self.s0) + interior / 2.0);
        // The bevel midpoint, back along the bisector of the interior angle.
        let mid = project::<EXACT>(corner, -limit, bisector);
        let bevel = normalize_angle(bisector + std::f64::consts::FRAC_PI_2);
        let bevel0 = project::<EXACT>(mid, self.distance, bevel);
        let bevel1 = project::<EXACT>(mid, self.distance, bevel + std::f64::consts::PI);
        match (
            line_segment(o0.0, o0.1, bevel0, bevel1),
            line_segment(o1.0, o1.1, bevel0, bevel1),
        ) {
            (Some(a), Some(b)) => {
                self.add(a);
                self.add(b);
            }
            _ => {
                self.add(o0.1);
                self.add(o1.0);
            }
        }
    }

    fn add_inside_turn(&mut self) {
        let (o0, o1) = (self.offset0, self.offset1);
        if let Some(&p) = intersections(o0.0, o0.1, o1.0, o1.1).first() {
            self.add(p);
            return;
        }
        if closer(
            o0.1,
            o1.0,
            self.distance * INSIDE_TURN_VERTEX_SNAP_DISTANCE_FACTOR,
        ) {
            self.add(o0.1);
            return;
        }
        // closingSegLengthFactor is 1 for mitre joins.
        let s1 = self.s1;
        self.add(o0.1);
        self.add([(o0.1[0] + s1[0]) / 2.0, (o0.1[1] + s1[1]) / 2.0]);
        self.add([(o1.0[0] + s1[0]) / 2.0, (o1.0[1] + s1[1]) / 2.0]);
        self.add(o1.0);
    }
}

/// `OffsetSegmentGenerator.computeOffsetSegment`.
fn offset_segment<const EXACT: bool>(
    p0: Point,
    p1: Point,
    side: Side,
    distance: f64,
) -> (Point, Point) {
    let sign = if side == Side::Left { 1.0 } else { -1.0 };
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let len = if EXACT {
        java_hypot(dx, dy)
    } else {
        (dx * dx + dy * dy).sqrt()
    };
    let ux = sign * distance * dx / len;
    let uy = sign * distance * dy / len;
    ([p0[0] - uy, p0[1] + ux], [p1[0] - uy, p1[1] + ux])
}

/// Where the lines through `p0`, `p1` and `q0`, `q1` cross, in plain floating
/// point.
fn plain_intersection(p0: Point, p1: Point, q0: Point, q1: Point) -> Option<Point> {
    let (u, v) = (
        [p1[0] - p0[0], p1[1] - p0[1]],
        [q1[0] - q0[0], q1[1] - q0[1]],
    );
    let w = [q0[0] - p1[0], q0[1] - p1[1]];
    let t = (w[0] * v[1] - w[1] * v[0]) / (u[0] * v[1] - u[1] * v[0]);
    let p = [p1[0] + t * u[0], p1[1] + t * u[1]];
    p.iter().all(|x| x.is_finite()).then_some(p)
}

fn normalize_angle(mut angle: f64) -> f64 {
    while angle > std::f64::consts::PI {
        angle -= 2.0 * std::f64::consts::PI;
    }
    while angle <= -std::f64::consts::PI {
        angle += 2.0 * std::f64::consts::PI;
    }
    angle
}

/// `OffsetSegmentGenerator.project`, through `Angle.cosSnap` and `sinSnap`,
/// which take a sine or cosine below 5e-16 as zero.
fn project<const EXACT: bool>(p: Point, distance: f64, angle: f64) -> Point {
    let snap = |v: f64| if v.abs() < 5.0e-16 { 0.0 } else { v };
    let (sin, cos) = if EXACT {
        java_sin_cos(angle)
    } else {
        angle.sin_cos()
    };
    [p[0] + distance * snap(cos), p[1] + distance * snap(sin)]
}

/// `Intersection.lineSegment`.
fn line_segment(line0: Point, line1: Point, seg0: Point, seg1: Point) -> Option<Point> {
    let first = orientation(line0, line1, seg0);
    if first == Orientation::Collinear {
        return Some(seg0);
    }
    let second = orientation(line0, line1, seg1);
    if second == Orientation::Collinear {
        return Some(seg1);
    }
    if first == second {
        return None;
    }
    super::jts_intersection::intersection(line0, line1, seg0, seg1)
}
