//! Noding: `MCIndexNoder` with `RobustLineIntersector`, `SnapRoundingNoder`
//! and `FastNodingValidator`.

use geo::Orientation;

use super::super::polygon_validity::{sweep_order, total_order};
use super::java_math::java_round;
use super::{MAX_SEGMENTS, PIXEL, Point, distance, orientation, point_to_segment};

/// A point as an integer that orders by x, then y.
pub(super) fn point_order(p: Point) -> u128 {
    u128::from(total_order(p[0])) << 64 | u128::from(total_order(p[1]))
}

/// The point `point_order` gives `order` for.
fn point_of_order(order: u128) -> Point {
    let value = |order: u64| {
        let bits = (order ^ (1 << 63)) as i64;
        f64::from_bits((bits ^ ((((bits >> 63) as u64) >> 1) as i64)) as u64)
    };
    [value((order >> 64) as u64), value(order as u64)]
}

/// Points to insert into segments: `(segment, point)`, by segment, those of
/// one segment in the order they were found.
#[cfg_attr(test, derive(Clone))]
pub(super) struct Nodes(Vec<(u32, Point)>);

impl Nodes {
    pub(super) fn new(mut found: Vec<(u32, Point)>) -> Self {
        found.sort_by_key(|&(segment, _)| segment);
        Self(found)
    }

    /// The points of `segment`, for segments asked for in ascending order.
    fn take(&self, segment: usize, from: &mut usize) -> &[(u32, Point)] {
        let rest = &self.0[*from..];
        let count = rest
            .iter()
            .take_while(|&&(s, _)| s as usize == segment)
            .count();
        *from += count;
        &rest[..count]
    }
}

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
        // The index breaks ties, so that this is a stable sort by least x.
        let mut keyed = unsorted
            .iter()
            .zip(0..)
            .map(|(b, i)| sweep_order(b[0], i))
            .collect::<Vec<_>>();
        keyed.sort_unstable();
        let order = keyed.into_iter().map(|k| k as u32).collect::<Vec<_>>();
        let boxes = order.iter().map(|&i| unsorted[i as usize]).collect();
        Self { boxes, order }
    }

    /// `visit(i, j)` for every pair of segments whose boxes are within
    /// `tolerance` of each other, until it returns false.
    fn pairs(&self, tolerance: f64, mut visit: impl FnMut(usize, usize) -> bool) {
        // The segments near the one at `position`: few of those the sweep
        // passes are, so they are gathered without branching on each.
        let mut near = vec![0u32; self.boxes.len()];
        for (position, first) in self.boxes.iter().enumerate() {
            let max_x = first[1] + tolerance;
            let (lo_y, hi_y) = (first[2] - tolerance, first[3] + tolerance);
            let rest = position + 1..;
            let mut count = 0;
            for (second, &j) in self.boxes[rest.clone()].iter().zip(&self.order[rest]) {
                if second[0] > max_x {
                    break;
                }
                near[count] = j;
                count += usize::from(!((second[3] < lo_y) | (second[2] > hi_y)));
            }
            let i = self.order[position] as usize;
            if !near[..count].iter().all(|&j| visit(i, j as usize)) {
                return;
            }
        }
    }
}

/// `FastNodingValidator.checkValid` on noded substrings: through
/// `NodingIntersectionFinder`, no two segments may meet inside either one,
/// and two segments that are not adjacent in one string may share a vertex
/// only where it ends both strings. `None` beyond the size bound.
///
/// `split` is given for the output of [`node_float_split`]: the segments, as
/// `(string, index)`, that are not whole segments of the curves. Two whole
/// segments cannot make the noding invalid, so only pairs with one of `split`
/// are tested. The noder saw the two in the same order, with the same result:
/// a point inside either of them would have split it, and a vertex they share
/// without being neighbours became a node, which ends the strings there.
pub(super) fn noding_valid(noded: &[Noded], split: Option<&[(u32, u32)]>) -> Option<bool> {
    struct Segment {
        a: Point,
        b: Point,
        string: usize,
        index: usize,
        a_end: bool,
        b_end: bool,
    }
    let count: usize = noded.iter().map(|e| e.points.len().saturating_sub(1)).sum();
    if count > MAX_SEGMENTS {
        return None;
    }
    if split.is_some_and(<[_]>::is_empty) {
        return Some(true);
    }
    let mut segments = Vec::with_capacity(count);
    let mut first_segment = Vec::with_capacity(noded.len());
    for (string, edge) in noded.iter().enumerate() {
        first_segment.push(segments.len());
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
    let pair_valid = |i: usize, j: usize| {
        let (s, t) = (&segments[i], &segments[j]);
        // LineIntersector.isInteriorIntersection
        let interior = intersections(s.a, s.b, t.a, t.b)
            .iter()
            .any(|p| (*p != s.a && *p != s.b) || (*p != t.a && *p != t.b));
        if interior {
            return false;
        }
        if s.string == t.string && s.index.abs_diff(t.index) <= 1 {
            return true;
        }
        for (p, p_end) in [(s.a, s.a_end), (s.b, s.b_end)] {
            for (q, q_end) in [(t.a, t.a_end), (t.b, t.b_end)] {
                if !(p_end && q_end) && p == q {
                    return false;
                }
            }
        }
        true
    };
    // Segments whose boxes are apart neither intersect nor share a vertex.
    const DIRECT_SPLIT: usize = 32;
    match split {
        Some(split) if split.len() <= DIRECT_SPLIT => {
            // Few enough to compare with every segment. The one the sweep
            // would meet first comes first.
            let order = |i: usize| {
                let s = &segments[i];
                (total_order(s.a[0].min(s.b[0])), i)
            };
            Some(split.iter().all(|&(string, index)| {
                let i = first_segment[string as usize] + index as usize;
                let (a, b) = (segments[i].a, segments[i].b);
                let (min_x, max_x) = (a[0].min(b[0]), a[0].max(b[0]));
                let (min_y, max_y) = (a[1].min(b[1]), a[1].max(b[1]));
                segments.iter().enumerate().all(|(j, t)| {
                    if t.a[0].max(t.b[0]) < min_x
                        || t.a[0].min(t.b[0]) > max_x
                        || t.a[1].max(t.b[1]) < min_y
                        || t.a[1].min(t.b[1]) > max_y
                        || i == j
                    {
                        return true;
                    }
                    if order(i) < order(j) {
                        pair_valid(i, j)
                    } else {
                        pair_valid(j, i)
                    }
                })
            }))
        }
        _ => {
            let mut test = vec![split.is_none(); segments.len()];
            for &(string, index) in split.unwrap_or_default() {
                test[first_segment[string as usize] + index as usize] = true;
            }
            let mut valid = true;
            Sweep::new(segments.iter().map(|s| (s.a, s.b))).pairs(0.0, |i, j| {
                valid = !(test[i] || test[j]) || pair_valid(i, j);
                valid
            });
            Some(valid)
        }
    }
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
    // Neighbours on a curve, most of the pairs a sweep finds: where they turn
    // at the end they share, that is their one point.
    let shared = if p2 == q1 {
        Some((p2, q2))
    } else if p1 == q2 {
        Some((p1, q1))
    } else {
        None
    };
    if let Some((point, other)) = shared
        && orientation(p1, p2, other) != Orientation::Collinear
    {
        return Hits::one(point);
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
#[cfg_attr(test, derive(Clone, PartialEq))]
pub(super) struct Noded {
    pub(super) points: Vec<Point>,
    pub(super) delta: i64,
}

/// MCIndexNoder with IntersectionAdder: the noded substrings of each curve.
#[cfg(test)]
pub(super) fn node_float(curves: &[Curve]) -> Option<Vec<Noded>> {
    node_float_split(curves, None).map(|(noded, _)| noded)
}

/// Segments of noded strings, as `(string, index)`.
pub(super) type SegmentIds = Vec<(u32, u32)>;

/// `node_float`, and which segments of the substrings, as `(string, index)`,
/// are only part of a segment of the curves.
///
/// `known` are the nodes, where the tracer has found them.
pub(super) fn node_float_split(
    curves: &[Curve],
    known: Option<Nodes>,
) -> Option<(Vec<Noded>, SegmentIds)> {
    let nodes = match known {
        Some(nodes) => nodes,
        None => find_nodes(curves)?,
    };
    Some(split_curves(curves, nodes))
}

/// Whether a curve has segments to node.
fn is_ring(curve: &Curve) -> bool {
    curve.points.len() >= 4 && curve.points.first() == curve.points.last()
}

/// Where the segments of the curves meet. They are numbered through all
/// curves that are rings.
fn find_nodes(curves: &[Curve]) -> Option<Nodes> {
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
    for (c, curve) in curves.iter().enumerate().filter(|(_, c)| is_ring(c)) {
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
    let mut nodes = Vec::new();
    Sweep::new(segments.iter().map(|s| (s.a, s.b))).pairs(0.0, |i, j| {
        let (s, t) = (&segments[i], &segments[j]);
        let found = intersections(s.a, s.b, t.a, t.b);
        if found.is_empty() {
            return true;
        }
        // IntersectionAdder.isTrivialIntersection
        if found.len() == 1 && s.curve == t.curve {
            let (lo, hi) = (s.index.min(t.index), s.index.max(t.index));
            let last = curves[s.curve].points.len() - 2;
            if hi - lo == 1 || (lo == 0 && hi == last) {
                return true;
            }
        }
        for segment in [i, j] {
            nodes.extend(found.iter().map(|&p| (segment as u32, p)));
        }
        true
    });
    Some(Nodes::new(nodes))
}

/// The curves split at the nodes, and which segments of the substrings are
/// only part of a segment of the curves.
fn split_curves(curves: &[Curve], nodes: Nodes) -> (Vec<Noded>, SegmentIds) {
    let mut taken = 0;
    let mut first_segment = 0;
    let mut split = Vec::new();
    let mut inner = Vec::<Point>::new();
    let mut output = Vec::with_capacity(curves.len());
    for curve in curves.iter().filter(|curve| is_ring(curve)) {
        let points = &curve.points;
        let n = points.len() - 1;
        // A vertex is a node where an intersection falls on it, besides the
        // two ends of the string.
        let mut node_vertex = vec![false; n + 1];
        node_vertex[0] = true;
        node_vertex[n] = true;
        let from = taken;
        for i in 0..n {
            for &(_, p) in nodes.take(first_segment + i, &mut taken) {
                if p == points[i] {
                    node_vertex[i] = true;
                } else if p == points[i + 1] {
                    node_vertex[i + 1] = true;
                }
            }
        }
        let mut sequence = Vec::with_capacity(n + 1 + taken - from);
        sequence.push((points[0], true, true));
        let mut again = from;
        for i in 0..n {
            let (a, b) = (points[i], points[i + 1]);
            let found = nodes.take(first_segment + i, &mut again);
            if !found.is_empty() {
                inner.clear();
                inner.extend(found.iter().map(|&(_, p)| p).filter(|&p| p != a && p != b));
                inner.sort_by(|p, q| along(a, b, *p, *q));
                inner.dedup_by(|p, q| key(*p) == key(*q));
                sequence.extend(inner.iter().map(|&p| (p, true, false)));
            }
            sequence.push((b, node_vertex[i + 1], true));
        }
        split_at_nodes(&sequence, curve.delta, &mut output, Some(&mut split));
        first_segment += n;
    }
    (output, split)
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
/// of the string (rather than a node inserted inside a segment). `split`
/// gets the segments of the output, as `(string, index)`, with an end that is
/// no vertex.
fn split_at_nodes(
    sequence: &[(Point, bool, bool)],
    delta: i64,
    output: &mut Vec<Noded>,
    mut split: Option<&mut SegmentIds>,
) {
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
    // Whether the last point of `current` is a vertex.
    let mut from_vertex = sequence[0].2;
    for (i, &(p, _, vertex)) in sequence.iter().enumerate().skip(1) {
        if current.last() != Some(&p) {
            if let Some(split) = &mut split
                && !(from_vertex && vertex)
            {
                split.push((output.len() as u32, current.len() as u32 - 1));
            }
            current.push(p);
            from_vertex = vertex;
        } else {
            from_vertex &= vertex;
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
    // The segments of all strings, one string after another.
    let segments = strings
        .iter()
        .flat_map(|(points, _)| points.windows(2).map(|pair| (pair[0], pair[1])))
        .collect::<Vec<_>>();
    if segments.len() > MAX_SEGMENTS {
        return None;
    }
    // SnapRoundingIntersectionAdder through an MCIndexNoder whose overlap
    // tolerance is the nearness tolerance.
    const NEARNESS: f64 = 1.0 / 100.0;
    let mut nodes = Vec::new();
    Sweep::new(segments.iter().copied()).pairs(NEARNESS, |i, j| {
        let ((p0, p1), (q0, q1)) = (segments[i], segments[j]);
        let found = intersections(p0, p1, q0, q1);
        let interior = found
            .iter()
            .any(|p| (*p != p0 && *p != p1) || (*p != q0 && *p != q1));
        if interior {
            for segment in [i, j] {
                nodes.extend(found.iter().map(|&p| (segment as u32, p)));
            }
            return true;
        }
        // processNearVertex: a vertex near the other segment but not near
        // its ends. `point_to_segment` is the distance to an end unless the
        // vertex projects inside the segment, and an end is either near,
        // which rules the vertex out, or not, which does too: only the
        // perpendicular distance can add a node, and the ends are measured
        // only then.
        let mut near = |p: Point, target: usize, a: Point, b: Point| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = dx * dx + dy * dy;
            let along = (p[0] - a[0]) * dx + (p[1] - a[1]) * dy;
            // The quotient below would be 0 or less, or 1 or more.
            if along <= 0.0 || along >= len2 {
                return;
            }
            // Twice the tolerance away or more, far past any rounding.
            let across = (a[1] - p[1]) * dx - (a[0] - p[0]) * dy;
            if across * across > 4.0 * NEARNESS * NEARNESS * len2 {
                return;
            }
            let r = along / len2;
            if r <= 0.0 || r >= 1.0 {
                return;
            }
            let s = across / len2;
            if s.abs() * len2.sqrt() < NEARNESS
                && !(distance(p, a) < NEARNESS || distance(p, b) < NEARNESS)
            {
                nodes.push((target as u32, p));
            }
        };
        near(p0, j, q0, q1);
        near(p1, j, q0, q1);
        near(q0, i, p0, p1);
        near(q1, i, p0, p1);
        true
    });
    // HotPixelIndex: every rounded vertex and intersection is a pixel, and
    // one added more than once, or for an intersection, is a node.
    let vertex_count = strings.iter().map(|(points, _)| points.len()).sum();
    let mut added = Vec::with_capacity(vertex_count + nodes.len());
    added.extend(strings.iter().flat_map(|(points, _)| points));
    let nodes = Nodes::new(nodes);
    added.extend(nodes.0.iter().map(|(_, p)| p));
    let mut hot = HotPixels::new(&added, vertex_count);
    // computeSegmentSnaps
    let (mut taken, mut segment, mut vertex) = (0, 0, 0);
    // (point, node, vertex): the rounded noded coordinates are the vertices
    // of the snapped strings, hot pixels their inserted nodes. The strings
    // one after another, each up to its entry in `string_ends`.
    let mut snapped = Vec::<(Point, bool, bool)>::with_capacity(segments.len() + strings.len());
    // The pixel of each entry of `snapped`.
    let mut pixels = Vec::<u32>::with_capacity(snapped.capacity());
    let mut string_ends = Vec::with_capacity(strings.len());
    // Points with their pixels.
    let mut noded = Vec::<(Point, u32)>::new();
    let mut extra = Vec::<(Point, u32)>::new();
    let mut through = Vec::<u32>::new();
    for (points, _) in &strings {
        // getNodedCoordinates
        noded.clear();
        for pair in points.windows(2) {
            let first_node = vertex_count + taken;
            let found = nodes.take(segment, &mut taken);
            segment += 1;
            extra.clear();
            extra.extend(
                found
                    .iter()
                    .zip(&hot.pixel_of[first_node..])
                    .map(|(&(_, p), &pixel)| (p, pixel)),
            );
            extra.push((pair[0], hot.pixel_of[vertex]));
            extra.push((pair[1], hot.pixel_of[vertex + 1]));
            vertex += 1;
            if !found.is_empty() {
                extra.sort_by(|p, q| along(pair[0], pair[1], p.0, q.0));
            }
            for &(p, pixel) in &extra {
                if noded.last().is_none_or(|last| last.0 != p) {
                    noded.push((p, pixel));
                }
            }
        }
        // The last vertex starts no segment.
        vertex += 1;
        let mut current = noded[0].1;
        snapped.push((hot.points[current as usize], true, true));
        pixels.push(current);
        for pair in noded.windows(2) {
            let ((p0, from), (p1, to)) = (pair[0], pair[1]);
            // The segment collapsed onto the current vertex.
            if to == current {
                continue;
            }
            // snapSegment: hot pixels the unrounded segment passes through
            // become nodes.
            through.clear();
            hot.for_each_near((p0, from), (p1, to), |pixel, centre| {
                if hot_pixel_intersects(centre, p0, p1) {
                    through.push(pixel);
                }
            });
            let r1 = hot.points[to as usize];
            if !through.is_empty() {
                let start = hot.points[current as usize];
                through.sort_by(|&p, &q| {
                    along(start, r1, hot.points[p as usize], hot.points[q as usize])
                });
                for &pixel in &through {
                    hot.node[pixel as usize] = true;
                    if pixels.last() != Some(&pixel) {
                        snapped.push((hot.points[pixel as usize], true, false));
                        pixels.push(pixel);
                    }
                }
            }
            if pixels.last() == Some(&to) {
                // A node at the next vertex lies on that vertex.
                if let Some(last) = snapped.last_mut() {
                    last.2 = true;
                }
            } else {
                snapped.push((r1, false, true));
                pixels.push(to);
            }
            current = to;
        }
        string_ends.push(snapped.len());
    }
    let mut output = Vec::new();
    let mut start = 0;
    for (end, (_, delta)) in string_ends.into_iter().zip(&strings) {
        let (sequence, pixels) = (&mut snapped[start..end], &pixels[start..end]);
        start = end;
        if sequence.len() < 2 {
            continue;
        }
        // addVertexNodeSnaps, and the string's own end.
        let last = sequence.len() - 1;
        for (i, (entry, &pixel)) in sequence.iter_mut().zip(pixels).enumerate() {
            entry.1 = entry.1 || i == last || hot.node[pixel as usize];
            entry.0 = entry.0.map(|v| v / scale * PIXEL);
        }
        split_at_nodes(sequence, *delta, &mut output, None);
    }
    Some(output)
}

/// `HotPixelIndex`: the unit pixels centred on rounded points, by x, then y.
/// An index into `points` stands for a pixel elsewhere.
struct HotPixels {
    points: Vec<Point>,
    /// Which pixels are nodes.
    node: Vec<bool>,
    /// The first pixel with the same x as each.
    column: Vec<u32>,
    /// The pixel of each point added.
    pixel_of: Vec<u32>,
}

impl HotPixels {
    /// The pixels of `added`. One added more than once is a node, and so is
    /// that of every point from `first_node` on.
    fn new(added: &[Point], first_node: usize) -> Self {
        let mut pixels = Self {
            points: Vec::with_capacity(added.len()),
            node: Vec::with_capacity(added.len()),
            column: Vec::with_capacity(added.len()),
            pixel_of: vec![0; added.len()],
        };
        let rounded = |p: &Point| p.map(java_round);
        // Tile coordinates are small: such a pixel and an index sort as one
        // integer. Rounding never gives a negative zero, so equal pixels have
        // equal keys either way.
        const BIAS: f64 = 32768.0;
        let small = |p: &Point| rounded(p).iter().all(|v| (-BIAS..BIAS).contains(v));
        if added.iter().all(small) {
            let mut keys = (0u64..)
                .zip(added)
                .map(|(i, p)| {
                    let [x, y] = rounded(p).map(|v| (v + BIAS) as u64);
                    x << 48 | y << 32 | i
                })
                .collect::<Vec<_>>();
            keys.sort_unstable();
            for key in keys {
                let coordinate = |bits: u64| (bits & 0xffff) as f64 - BIAS;
                let point = [coordinate(key >> 48), coordinate(key >> 32)];
                pixels.push(point, key as u32 as usize, first_node);
            }
        } else {
            let mut keys = (0usize..)
                .zip(added)
                .map(|(i, p)| (point_order(rounded(p)), i))
                .collect::<Vec<_>>();
            keys.sort_unstable();
            for (order, i) in keys {
                pixels.push(point_of_order(order), i, first_node);
            }
        }
        pixels
    }

    /// Adds the point `added`, whose pixel is none before the last one.
    fn push(&mut self, point: Point, added: usize, first_node: usize) {
        let next = self.points.len() as u32;
        match self.points.last() {
            Some(last) if *last == point => {
                self.node[next as usize - 1] = true;
                self.pixel_of[added] = next - 1;
                return;
            }
            Some(last) if last[0] == point[0] => {
                self.column.push(self.column[next as usize - 1]);
            }
            _ => self.column.push(next),
        }
        self.points.push(point);
        self.node.push(added >= first_node);
        self.pixel_of[added] = next;
    }

    /// `visit` for the pixels, other than its ends' own, that the segment
    /// between two points, given with their pixels, may pass through: all
    /// whose x range meets the segment's.
    fn for_each_near(
        &self,
        (a, a_pixel): (Point, u32),
        (b, b_pixel): (Point, u32),
        mut visit: impl FnMut(u32, Point),
    ) {
        let (left, left_pixel, right) = if a[0] <= b[0] {
            (a[0], a_pixel, b[0])
        } else {
            (b[0], b_pixel, a[0])
        };
        let (bottom, top) = (a[1].min(b[1]), a[1].max(b[1]));
        // The leftmost column that reaches past `left` is that of its own
        // pixel, or the one before where rounding `left + 0.5` went up to it.
        let mut first = self.column[left_pixel as usize];
        while first > 0 && self.points[first as usize - 1][0] + 0.5 > left {
            first = self.column[first as usize - 1];
        }
        for (pixel, &centre) in (first..).zip(&self.points[first as usize..]) {
            if centre[0] - 0.5 > right {
                break;
            }
            if (centre[1] + 0.5 > bottom)
                & (centre[1] - 0.5 <= top)
                & (pixel != a_pixel)
                & (pixel != b_pixel)
            {
                visit(pixel, centre);
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Only testing pairs with a split segment decides as testing all does,
    /// on closed curves that cross, touch, overlap and fold back.
    #[test]
    fn noding_validity_from_split_segments_matches_all_pairs() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % below
        };
        let (mut valid, mut invalid) = (0, 0);
        for round in 0..20_000 {
            // Few positions make shared vertices and collinear overlaps;
            // odd fractions make the crossings inexact, so that the pieces
            // of a split segment can cross again.
            let cells = 4 + random(12);
            let unit = [1.0, 0.1, 1.0 / 3.0, 1e-13][round % 4];
            let curves = (0..1 + random(3))
                .map(|_| {
                    let mut points = Vec::<Point>::new();
                    let count = 3 + random(if round % 50 == 0 { 60 } else { 9 });
                    while (points.len() as u64) < count {
                        let p = [random(cells) as f64 * unit, random(cells) as f64 * unit];
                        if points.last() != Some(&p) {
                            points.push(p);
                        }
                    }
                    if points[0] == *points.last().unwrap() {
                        points.pop();
                    }
                    points.push(points[0]);
                    Curve { points, delta: 1 }
                })
                .collect::<Vec<_>>();
            let (noded, split) = node_float_split(&curves, None).unwrap();
            let all = noding_valid(&noded, None);
            assert_eq!(noding_valid(&noded, Some(&split)), all, "round {round}");
            if all == Some(true) {
                valid += 1;
            } else {
                invalid += 1;
            }
        }
        assert!(
            valid > 1000 && invalid > 100,
            "{valid} valid, {invalid} invalid"
        );
    }
}
