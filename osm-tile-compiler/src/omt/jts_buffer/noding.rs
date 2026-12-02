//! Noding: `MCIndexNoder` with `RobustLineIntersector`, `SnapRoundingNoder`
//! and `FastNodingValidator`.

use geo::Orientation;

use super::java_math::java_round;
use super::{MAX_SEGMENTS, PIXEL, Point, distance, orientation, point_to_segment};

/// Segment boxes in the order `MCIndexNoder` meets them here: by least x,
/// equal ones in input order. The sweeps below visit every pair of segments
/// whose boxes meet, the earlier one first, as the loops they replace did,
/// but over one array of boxes rather than through the segments.
struct Sweep {
    /// `[min x, max x, min y, max y]`, in sweep order.
    boxes: Vec<[f64; 4]>,
    order: Vec<u32>,
}

impl Sweep {
    fn new(ends: impl Iterator<Item = (Point, Point)>) -> Self {
        let unsorted = ends
            .map(|(a, b)| {
                [
                    a[0].min(b[0]),
                    a[0].max(b[0]),
                    a[1].min(b[1]),
                    a[1].max(b[1]),
                ]
            })
            .collect::<Vec<_>>();
        let mut order = (0..unsorted.len() as u32).collect::<Vec<_>>();
        order.sort_by(|&i, &j| unsorted[i as usize][0].total_cmp(&unsorted[j as usize][0]));
        let boxes = order.iter().map(|&i| unsorted[i as usize]).collect();
        Self { boxes, order }
    }

    /// `visit(i, j)` for every pair of segments whose boxes are within
    /// `tolerance` of each other, until it returns false.
    fn pairs(&self, tolerance: f64, mut visit: impl FnMut(usize, usize) -> bool) {
        for (position, first) in self.boxes.iter().enumerate() {
            let max_x = first[1] + tolerance;
            let (lo_y, hi_y) = (first[2] - tolerance, first[3] + tolerance);
            for (offset, second) in self.boxes[position + 1..].iter().enumerate() {
                if second[0] > max_x {
                    break;
                }
                if second[3] < lo_y || second[2] > hi_y {
                    continue;
                }
                let (i, j) = (self.order[position], self.order[position + 1 + offset]);
                if !visit(i as usize, j as usize) {
                    return;
                }
            }
        }
    }
}

/// `FastNodingValidator.checkValid` on noded substrings: through
/// `NodingIntersectionFinder`, no two segments may meet inside either one,
/// and two segments that are not adjacent in one string may share a vertex
/// only where it ends both strings. `None` beyond the size bound.
pub(super) fn noding_valid(noded: &[Noded]) -> Option<bool> {
    struct Segment {
        a: Point,
        b: Point,
        string: usize,
        index: usize,
        a_end: bool,
        b_end: bool,
    }
    let mut segments = Vec::new();
    for (string, edge) in noded.iter().enumerate() {
        let n = edge.points.len();
        for (index, pair) in edge.points.windows(2).enumerate() {
            segments.push(Segment {
                a: pair[0],
                b: pair[1],
                string,
                index,
                a_end: index == 0,
                b_end: index + 2 == n,
            });
        }
    }
    if segments.len() > MAX_SEGMENTS {
        return None;
    }
    // Segments whose boxes are apart neither intersect nor share a vertex.
    let mut valid = true;
    Sweep::new(segments.iter().map(|s| (s.a, s.b))).pairs(0.0, |i, j| {
        let (s, t) = (&segments[i], &segments[j]);
        // LineIntersector.isInteriorIntersection
        let interior = intersections(s.a, s.b, t.a, t.b)
            .iter()
            .any(|p| (*p != s.a && *p != s.b) || (*p != t.a && *p != t.b));
        if interior {
            valid = false;
            return false;
        }
        if s.string == t.string && s.index.abs_diff(t.index) <= 1 {
            return true;
        }
        for (p, p_end) in [(s.a, s.a_end), (s.b, s.b_end)] {
            for (q, q_end) in [(t.a, t.a_end), (t.b, t.b_end)] {
                if !(p_end && q_end) && p == q {
                    valid = false;
                    return false;
                }
            }
        }
        true
    });
    if !valid {
        return Some(false);
    }
    Some(true)
}

/// Up to two intersection points, held inline.
#[derive(Clone, Copy)]
pub(super) struct Hits {
    len: usize,
    points: [Point; 2],
}

impl Hits {
    const NONE: Hits = Hits {
        len: 0,
        points: [[0.0; 2]; 2],
    };
    fn one(p: Point) -> Self {
        Hits {
            len: 1,
            points: [p, [0.0; 2]],
        }
    }
    fn two(a: Point, b: Point) -> Self {
        Hits {
            len: 2,
            points: [a, b],
        }
    }
}

impl std::ops::Deref for Hits {
    type Target = [Point];
    fn deref(&self) -> &[Point] {
        &self.points[..self.len]
    }
}

/// `RobustLineIntersector.computeIntersect`: no point, one point, or the two
/// ends of a collinear overlap, in JTS's order.
pub(super) fn intersections(p1: Point, p2: Point, q1: Point, q2: Point) -> Hits {
    let within = |a: Point, b: Point, p: Point| {
        p[0] >= a[0].min(b[0])
            && p[0] <= a[0].max(b[0])
            && p[1] >= a[1].min(b[1])
            && p[1] <= a[1].max(b[1])
    };
    if p1[0].max(p2[0]) < q1[0].min(q2[0])
        || q1[0].max(q2[0]) < p1[0].min(p2[0])
        || p1[1].max(p2[1]) < q1[1].min(q2[1])
        || q1[1].max(q2[1]) < p1[1].min(p2[1])
    {
        return Hits::NONE;
    }
    let same = |a: Orientation, b: Orientation| a != Orientation::Collinear && a == b;
    let pq1 = orientation(p1, p2, q1);
    let pq2 = orientation(p1, p2, q2);
    if same(pq1, pq2) {
        return Hits::NONE;
    }
    let qp1 = orientation(q1, q2, p1);
    let qp2 = orientation(q1, q2, p2);
    if same(qp1, qp2) {
        return Hits::NONE;
    }
    let collinear = Orientation::Collinear;
    if pq1 == collinear && pq2 == collinear && qp1 == collinear && qp2 == collinear {
        // computeCollinearIntersection
        let (q1p, q2p) = (within(p1, p2, q1), within(p1, p2, q2));
        let (p1q, p2q) = (within(q1, q2, p1), within(q1, q2, p2));
        let pair = |a: Point, b: Point, single: bool| {
            if single {
                Hits::one(a)
            } else {
                Hits::two(a, b)
            }
        };
        return if q1p && q2p {
            Hits::two(q1, q2)
        } else if p1q && p2q {
            Hits::two(p1, p2)
        } else if q1p && p1q {
            pair(q1, p1, q1 == p1 && !q2p && !p2q)
        } else if q1p && p2q {
            pair(q1, p2, q1 == p2 && !q2p && !p1q)
        } else if q2p && p1q {
            pair(q2, p1, q2 == p1 && !q1p && !p2q)
        } else if q2p && p2q {
            pair(q2, p2, q2 == p2 && !q1p && !p1q)
        } else {
            Hits::NONE
        };
    }
    if [pq1, pq2, qp1, qp2].contains(&collinear) {
        let p = if p1 == q1 || p1 == q2 {
            p1
        } else if p2 == q1 || p2 == q2 {
            p2
        } else if pq1 == collinear {
            q1
        } else if pq2 == collinear {
            q2
        } else if qp1 == collinear {
            p1
        } else {
            p2
        };
        return Hits::one(p);
    }
    // RobustLineIntersector.intersection
    let point = match super::jts_intersection::intersection(p1, p2, q1, q2) {
        Some(p) if within(p1, p2, p) && within(q1, q2, p) => p,
        _ => {
            let mut nearest = p1;
            let mut best = point_to_segment(p1, q1, q2);
            for (p, a, b) in [(p2, q1, q2), (q1, p1, p2), (q2, p1, p2)] {
                let d = point_to_segment(p, a, b);
                if d < best {
                    best = d;
                    nearest = p;
                }
            }
            nearest
        }
    };
    Hits::one(point)
}

/// `SegmentPointComparator` order of two nodes along a segment.
pub(super) fn along(a: Point, b: Point, p: Point, q: Point) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if p == q {
        return Ordering::Equal;
    }
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let sign = |u: f64, v: f64| u.partial_cmp(&v).unwrap_or(Ordering::Equal);
    let (xs, ys) = (sign(p[0], q[0]), sign(p[1], q[1]));
    let flip = |o: Ordering, negative: bool| if negative { o.reverse() } else { o };
    let (major, minor) = if dx.abs() >= dy.abs() {
        (flip(xs, dx < 0.0), flip(ys, dy < 0.0))
    } else {
        (flip(ys, dy < 0.0), flip(xs, dx < 0.0))
    };
    major.then(minor)
}

pub(super) fn key(p: Point) -> (u64, u64) {
    let canonical = |v: f64| if v == 0.0 { 0 } else { v.to_bits() };
    (canonical(p[0]), canonical(p[1]))
}

/// A closed curve to node, in the order and direction JTS adds it. Crossing
/// it from right to left adds `delta` to the depth (`Label` depth delta).
pub(super) struct Curve {
    pub(super) points: Vec<Point>,
    pub(super) delta: i64,
}

/// A noded edge: the coordinates from one node to the next.
pub(super) struct Noded {
    pub(super) points: Vec<Point>,
    pub(super) delta: i64,
}

/// MCIndexNoder with IntersectionAdder: the noded substrings of each curve.
pub(super) fn node_float(curves: &[Curve]) -> Option<Vec<Noded>> {
    struct Segment {
        a: Point,
        b: Point,
        curve: usize,
        index: usize,
    }
    let mut segments = Vec::with_capacity(
        curves
            .iter()
            .map(|c| c.points.len().saturating_sub(1))
            .sum(),
    );
    let mut curve_len = Vec::with_capacity(curves.len());
    let mut first_segment = Vec::with_capacity(curves.len());
    for (c, curve) in curves.iter().enumerate() {
        first_segment.push(segments.len());
        if curve.points.first() != curve.points.last() || curve.points.len() < 4 {
            curve_len.push(0);
            continue;
        }
        curve_len.push(curve.points.len() - 1);
        for (index, pair) in curve.points.windows(2).enumerate() {
            segments.push(Segment {
                a: pair[0],
                b: pair[1],
                curve: c,
                index,
            });
        }
    }
    if segments.len() > MAX_SEGMENTS {
        return None;
    }
    let mut nodes = vec![Vec::<Point>::new(); segments.len()];
    Sweep::new(segments.iter().map(|s| (s.a, s.b))).pairs(0.0, |i, j| {
        let (s, t) = (&segments[i], &segments[j]);
        let found = intersections(s.a, s.b, t.a, t.b);
        if found.is_empty() {
            return true;
        }
        // IntersectionAdder.isTrivialIntersection
        if found.len() == 1 && s.curve == t.curve {
            let (lo, hi) = (s.index.min(t.index), s.index.max(t.index));
            let last = curve_len[s.curve] - 1;
            if hi - lo == 1 || (lo == 0 && hi == last) {
                return true;
            }
        }
        nodes[i].extend_from_slice(&found);
        nodes[j].extend_from_slice(&found);
        true
    });
    let mut output = Vec::with_capacity(curves.len());
    for (c, curve) in curves.iter().enumerate() {
        let n = curve_len[c];
        if n == 0 {
            continue;
        }
        let points = &curve.points;
        // A vertex is a node where an intersection falls on it, besides the
        // two ends of the string.
        let mut node_vertex = vec![false; n + 1];
        node_vertex[0] = true;
        node_vertex[n] = true;
        for i in 0..n {
            for &p in &nodes[first_segment[c] + i] {
                if p == points[i] {
                    node_vertex[i] = true;
                } else if p == points[i + 1] {
                    node_vertex[i + 1] = true;
                }
            }
        }
        let inserted: usize = (0..n).map(|i| nodes[first_segment[c] + i].len()).sum();
        let mut sequence = Vec::with_capacity(n + 1 + inserted);
        sequence.push((points[0], true, true));
        for i in 0..n {
            let (a, b) = (points[i], points[i + 1]);
            let mut inner = nodes[first_segment[c] + i]
                .iter()
                .copied()
                .filter(|&p| p != a && p != b)
                .collect::<Vec<_>>();
            inner.sort_by(|p, q| along(a, b, *p, *q));
            inner.dedup_by(|p, q| key(*p) == key(*q));
            sequence.extend(inner.into_iter().map(|p| (p, true, false)));
            sequence.push((b, node_vertex[i + 1], true));
        }
        split_at_nodes(&sequence, curve.delta, &mut output);
    }
    Some(output)
}

/// `SegmentNodeList.addCollapsedNodes`: the vertices that become nodes
/// because the string collapses onto itself there. That is a vertex between
/// two equal vertices (`findCollapsesFromExistingVertices`), or the single
/// vertex between two consecutive equal nodes (`findCollapsesFromInsertedNodes`).
/// Indices are into `sequence`, in which both kinds are computed from the
/// nodes as given; each collapsed vertex's flag in `is_node` is set.
fn mark_collapsed_vertices(sequence: &[(Point, bool, bool)], is_node: &mut [bool]) {
    // Consecutive nodes with equal points and exactly one vertex between.
    let mut previous_node = None::<usize>;
    let mut between = 0usize;
    let mut between_vertex = 0usize;
    for (i, &(p, node, vertex)) in sequence.iter().enumerate() {
        if node {
            if let Some(a) = previous_node
                && sequence[a].0 == p
                && between == 1
            {
                is_node[between_vertex] = true;
            }
            previous_node = Some(i);
            between = 0;
        } else if vertex && previous_node.is_some() {
            between += 1;
            between_vertex = i;
        }
    }
    // Three consecutive vertices whose first and last are equal.
    let (mut first, mut second) = (None::<usize>, None::<usize>);
    for (i, &(p, _, vertex)) in sequence.iter().enumerate() {
        if !vertex {
            continue;
        }
        if let (Some(t0), Some(t1)) = (first, second)
            && sequence[t0].0 == p
        {
            is_node[t1] = true;
        }
        first = second;
        second = Some(i);
    }
}

/// `SegmentNodeList.addSplitEdges`: substrings between consecutive nodes.
/// Each entry is a point, whether it is a node, and whether it is a vertex
/// of the string (rather than a node inserted inside a segment).
fn split_at_nodes(sequence: &[(Point, bool, bool)], delta: i64, output: &mut Vec<Noded>) {
    let Some(&(first, ..)) = sequence.first() else {
        return;
    };
    let mut is_node = sequence
        .iter()
        .map(|&(_, node, _)| node)
        .collect::<Vec<_>>();
    mark_collapsed_vertices(sequence, &mut is_node);
    // Room for the points from `from` up to the next node.
    let span = |from: usize| {
        is_node[from + 1..]
            .iter()
            .position(|&n| n)
            .map_or(sequence.len() - from, |k| k + 2)
    };
    let mut current = Vec::with_capacity(span(0));
    current.push(first);
    for (i, &(p, ..)) in sequence.iter().enumerate().skip(1) {
        if current.last() != Some(&p) {
            current.push(p);
        }
        if is_node[i] {
            if current.len() >= 2 {
                output.push(Noded {
                    points: std::mem::take(&mut current),
                    delta,
                });
            } else {
                current.clear();
            }
            if current.capacity() == 0 && i + 1 < sequence.len() {
                current.reserve_exact(span(i));
            }
            current.push(p);
        }
    }
}

/// `SnapRoundingNoder` on a grid of `scale` per tile pixel, for curves in MVT
/// units; returns the noded substrings in MVT units. With `prescaled`, it is
/// BufferOp's `ScaledNoder(SnapRoundingNoder(PrecisionModel(1)), scale)`,
/// which rounds the input coordinates onto the grid before noding.
pub(super) fn node_snap_round(curves: &[Curve], scale: f64, prescaled: bool) -> Option<Vec<Noded>> {
    let to_grid = |p: Point| {
        p.map(|v| {
            let v = v / PIXEL * scale;
            if prescaled { java_round(v) } else { v }
        })
    };
    let strings = curves
        .iter()
        .map(|c| {
            let mut points = c.points.iter().map(|&p| to_grid(p)).collect::<Vec<_>>();
            points.dedup();
            (points, c.delta)
        })
        .filter(|(c, _)| c.len() >= 2)
        .collect::<Vec<_>>();
    struct Segment {
        string: usize,
        index: usize,
    }
    let segments = strings
        .iter()
        .enumerate()
        .flat_map(|(string, (points, _))| {
            (0..points.len() - 1).map(move |index| Segment { string, index })
        })
        .collect::<Vec<_>>();
    if segments.len() > MAX_SEGMENTS {
        return None;
    }
    let ends = |s: &Segment| {
        let points = &strings[s.string].0;
        (points[s.index], points[s.index + 1])
    };
    // SnapRoundingIntersectionAdder through an MCIndexNoder whose overlap
    // tolerance is the nearness tolerance.
    const NEARNESS: f64 = 1.0 / 100.0;
    let mut nodes = vec![Vec::<Point>::new(); segments.len()];
    let mut pixels = Vec::<Point>::new();
    Sweep::new(segments.iter().map(ends)).pairs(NEARNESS, |i, j| {
        let (p0, p1) = ends(&segments[i]);
        let (q0, q1) = ends(&segments[j]);
        let found = intersections(p0, p1, q0, q1);
        let interior = found
            .iter()
            .any(|p| (*p != p0 && *p != p1) || (*p != q0 && *p != q1));
        if !found.is_empty() && interior {
            pixels.extend_from_slice(&found);
            nodes[i].extend_from_slice(&found);
            nodes[j].extend_from_slice(&found);
            return true;
        }
        // processNearVertex: a vertex near the other segment but not near
        // its ends. `point_to_segment` is the distance to an end unless the
        // vertex projects inside the segment, and an end is either near,
        // which rules the vertex out, or not, which does too: only the
        // perpendicular distance can add a node, and the ends are measured
        // only then.
        let mut near = |p: Point, target: usize, a: Point, b: Point| {
            if a == b {
                return;
            }
            let len2 = (b[0] - a[0]) * (b[0] - a[0]) + (b[1] - a[1]) * (b[1] - a[1]);
            let r = ((p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1])) / len2;
            if r <= 0.0 || r >= 1.0 {
                return;
            }
            let s = ((a[1] - p[1]) * (b[0] - a[0]) - (a[0] - p[0]) * (b[1] - a[1])) / len2;
            if s.abs() * len2.sqrt() < NEARNESS
                && !(distance(p, a) < NEARNESS || distance(p, b) < NEARNESS)
            {
                pixels.push(p);
                nodes[target].push(p);
            }
        };
        near(p0, j, q0, q1);
        near(p1, j, q0, q1);
        near(q0, i, p0, p1);
        near(q1, i, p0, p1);
        true
    });
    let round = |p: Point| p.map(java_round);
    // HotPixelIndex: every rounded vertex and intersection is a pixel, and
    // one added more than once, or for an intersection, is a node. `hot` is
    // the pixels by x, then y; `hot_node` says which are nodes.
    let mut added = Vec::with_capacity(pixels.len() + segments.len() + strings.len());
    added.extend(pixels.iter().map(|&p| (round(p), true)));
    added.extend(
        strings
            .iter()
            .flat_map(|(points, _)| points)
            .map(|&p| (round(p), false)),
    );
    let by_x_then_y = |a: &Point, b: &Point| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]));
    added.sort_unstable_by(|a, b| by_x_then_y(&a.0, &b.0));
    let mut hot = Vec::<Point>::with_capacity(added.len());
    let mut hot_node = Vec::<bool>::with_capacity(added.len());
    for (pixel, intersection) in added {
        if hot.last() == Some(&pixel) {
            *hot_node.last_mut()? = true;
        } else {
            hot.push(pixel);
            hot_node.push(intersection);
        }
    }
    // computeSegmentSnaps
    let mut by_string = vec![Vec::new(); strings.len()];
    for (segment, mut extra) in segments.iter().zip(nodes) {
        let (a, b) = ends(segment);
        extra.push(a);
        extra.push(b);
        extra.sort_by(|p, q| along(a, b, *p, *q));
        extra.dedup();
        by_string[segment.string].push(extra);
    }
    let mut snapped_strings = Vec::new();
    let mut through = Vec::<Point>::new();
    for pieces in by_string {
        // getNodedCoordinates
        let mut noded = Vec::<Point>::new();
        for piece in pieces {
            for p in piece {
                if noded.last() != Some(&p) {
                    noded.push(p);
                }
            }
        }
        // (point, node, vertex): the rounded noded coordinates are the
        // vertices of the snapped string, hot pixels its inserted nodes.
        let mut snapped = Vec::<(Point, bool, bool)>::new();
        let mut current = None;
        for pair in noded.windows(2) {
            let (p0, p1) = (pair[0], pair[1]);
            let (r0, r1) = (round(p0), round(p1));
            if snapped.is_empty() {
                snapped.push((r0, true, true));
                current = Some(r0);
            }
            // The segment collapsed onto the current vertex.
            if Some(r1) == current {
                continue;
            }
            // snapSegment: hot pixels the unrounded segment passes through
            // become nodes.
            through.clear();
            let lo = p0[0].min(p1[0]) - 1.0;
            let hi = p0[0].max(p1[0]) + 1.0;
            let start = hot.partition_point(|h| h[0] < lo);
            for (offset, &pixel) in hot[start..].iter().enumerate() {
                if pixel[0] > hi {
                    break;
                }
                if pixel != r0 && pixel != r1 && hot_pixel_intersects(pixel, p0, p1) {
                    through.push(pixel);
                    hot_node[start + offset] = true;
                }
            }
            let from = current?;
            through.sort_by(|p, q| along(from, r1, *p, *q));
            through.dedup();
            for &pixel in &through {
                if snapped.last().map(|e| e.0) != Some(pixel) {
                    snapped.push((pixel, true, false));
                }
            }
            match snapped.last_mut() {
                // A node at the next vertex lies on that vertex.
                Some(last) if last.0 == r1 => last.2 = true,
                _ => snapped.push((r1, false, true)),
            }
            current = Some(r1);
        }
        snapped_strings.push(snapped);
    }
    let mut output = Vec::new();
    for (mut snapped, (_, delta)) in snapped_strings.into_iter().zip(&strings) {
        if snapped.len() < 2 {
            continue;
        }
        // addVertexNodeSnaps, and the string's own end.
        let last = snapped.len() - 1;
        for (i, entry) in snapped.iter_mut().enumerate() {
            let node = || {
                hot.binary_search_by(|pixel| by_x_then_y(pixel, &entry.0))
                    .is_ok_and(|at| hot_node[at])
            };
            if i == last || node() {
                entry.1 = true;
            }
        }
        let sequence = snapped
            .into_iter()
            .map(|(p, node, vertex)| (p.map(|v| v / scale * PIXEL), node, vertex))
            .collect::<Vec<_>>();
        split_at_nodes(&sequence, *delta, &mut output);
    }
    Some(output)
}

/// `HotPixel.intersects` for a unit pixel centred on an integer point; its
/// top and right sides are open.
fn hot_pixel_intersects(centre: Point, p0: Point, p1: Point) -> bool {
    let (p, q) = if p0[0] > p1[0] { (p1, p0) } else { (p0, p1) };
    let (minx, maxx) = (centre[0] - 0.5, centre[0] + 0.5);
    let (miny, maxy) = (centre[1] - 0.5, centre[1] + 0.5);
    if p[0].min(q[0]) >= maxx
        || p[0].max(q[0]) < minx
        || p[1].min(q[1]) >= maxy
        || p[1].max(q[1]) < miny
    {
        return false;
    }
    if p[0] == q[0] || p[1] == q[1] {
        return true;
    }
    let orient = |x: f64, y: f64| orientation(p, q, [x, y]);
    let ul = orient(minx, maxy);
    if ul == Orientation::Collinear {
        return p[1] >= q[1];
    }
    let ur = orient(maxx, maxy);
    if ur == Orientation::Collinear {
        return p[1] <= q[1];
    }
    if ul != ur {
        return true;
    }
    let ll = orient(minx, miny);
    if ll == Orientation::Collinear || ll != ul {
        return true;
    }
    let lr = orient(maxx, miny);
    if lr == Orientation::Collinear {
        return p[1] >= q[1];
    }
    ll != lr || lr != ur
}
