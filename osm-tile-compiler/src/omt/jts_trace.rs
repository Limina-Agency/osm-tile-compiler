//! Polygon building by boundary tracing, for curves in general position.
//!
//! `build` in `jts_buffer` follows JTS's planar graph: every noded edge is
//! hashed, every node gets a sorted star, depths are propagated around the
//! stars and result edges are linked ring by ring. When the curves only ever
//! meet in proper crossings (one point, inside both segments, at a
//! coordinate nothing else has), all of that is decided locally:
//!
//! - every node is a curve's start (two edge ends) or a crossing (four);
//! - the depth on each side of a curve changes by the other curve's delta
//!   at each crossing, from a depth known outside the curve's rightmost
//!   vertex (the winding of the other curves there);
//! - at a crossing exactly one result edge arrives and one leaves, so ring
//!   linking has no choice to make.
//!
//! [`trace`] nodes with the same segment pairs and the same intersection
//! function as `node_float`, so the nodes have the same coordinates, and
//! gives the rings in the order and with the start `build` gives them:
//! `OverlayOp`'s edge order, or `BufferBuilder`'s subgraphs from the lowest
//! node. Anything else (segments that touch, overlap, share a vertex, a
//! crossing that falls on a vertex, a star that does not alternate) returns
//! `None`, and the caller runs `node_float` and `build`.

use super::*;

struct Segment {
    a: Point,
    b: Point,
    min: Point,
    max: Point,
    curve: u32,
    index: u32,
}

struct Crossing {
    point: Point,
    /// The two segments, in the order `node_float` passes them.
    segments: [u32; 2],
    /// Whether the second segment runs from the right of the first to its
    /// left.
    leftwards: bool,
    /// The sub-edges arriving at and leaving the crossing along each segment.
    edges: [[u32; 2]; 2],
}

/// A noded edge: from one node to the next along a curve.
struct SubEdge {
    curve: u32,
    start: u32,
    end: u32,
    /// The curve's vertices strictly between the nodes: `from..to`.
    from: u32,
    to: u32,
    /// The crossing the sub-edge ends at (`u32::MAX` for the curve's last)
    /// and which of the crossing's segments it runs along.
    crossing: u32,
    strand: u8,
    /// Depths on the left and right, in the curve's direction.
    left: i64,
    right: i64,
}

enum Meeting {
    Apart,
    /// An end of one on the other, or a collinear overlap.
    Touching,
    Proper(Point, bool),
    Degenerate,
}

/// `intersections` for two segments that are not neighbours on one curve,
/// telling a proper crossing from every other way of meeting.
fn meet(p1: Point, p2: Point, q1: Point, q2: Point) -> Meeting {
    let collinear = Orientation::Collinear;
    let pq1 = orientation(p1, p2, q1);
    let pq2 = orientation(p1, p2, q2);
    if pq1 != collinear && pq1 == pq2 {
        return Meeting::Apart;
    }
    let qp1 = orientation(q1, q2, p1);
    let qp2 = orientation(q1, q2, p2);
    if qp1 != collinear && qp1 == qp2 {
        return Meeting::Apart;
    }
    if pq1 == collinear || pq2 == collinear || qp1 == collinear || qp2 == collinear {
        return Meeting::Touching;
    }
    let within = |a: Point, b: Point, p: Point| {
        p[0] >= a[0].min(b[0])
            && p[0] <= a[0].max(b[0])
            && p[1] >= a[1].min(b[1])
            && p[1] <= a[1].max(b[1])
    };
    match super::super::jts_intersection::intersection(p1, p2, q1, q2) {
        Some(p) if within(p1, p2, p) && within(q1, q2, p) => {
            if p == p1 || p == p2 || p == q1 || p == q2 {
                Meeting::Degenerate
            } else {
                Meeting::Proper(p, pq2 == Orientation::CounterClockwise)
            }
        }
        // RobustLineIntersector falls back to the nearest endpoint.
        _ => Meeting::Degenerate,
    }
}

/// The winding number of a closed curve around a point that is not on it.
fn winding(p: Point, ring: &[Point]) -> i64 {
    let mut winding = 0;
    for pair in ring.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a[1] <= p[1] {
            if b[1] > p[1] && orientation(a, b, p) == Orientation::CounterClockwise {
                winding += 1;
            }
        } else if b[1] <= p[1] && orientation(a, b, p) == Orientation::Clockwise {
            winding -= 1;
        }
    }
    winding
}

#[cfg(test)]
thread_local! {
    /// Why curves were not traced, by reason.
    pub(in crate::omt) static REASONS: std::cell::Cell<[usize; 16]> =
        const { std::cell::Cell::new([0; 16]) };
}

/// Counts a reason for not tracing; always `None`.
fn refuse<T>(reason: usize) -> Option<T> {
    #[cfg(test)]
    REASONS.with(|r| {
        let mut reasons = r.get();
        reasons[reason] += 1;
        r.set(reasons);
    });
    #[cfg(not(test))]
    let _ = reason;
    None
}

#[cfg(test)]
thread_local! {
    /// (calls, traced) of [`trace`] on this thread.
    pub(in crate::omt) static STATS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

/// Working memory of [`trace`], kept between calls: most traces are of a
/// few dozen segments, and allocating for each costs as much as the work.
#[derive(Default)]
struct Scratch {
    segments: Vec<Segment>,
    first_segment: Vec<u32>,
    sweep: Vec<u32>,
    crossings: Vec<Crossing>,
    keys: Vec<(u64, u64)>,
    on_segment: Vec<(u32, u32)>,
    edges: Vec<SubEdge>,
    first_edge: Vec<u32>,
    boxes: Vec<Envelope>,
    next: Vec<u32>,
    assigned: Vec<bool>,
    stars: Vec<[u32; 4]>,
    sorted: Vec<u32>,
    visited: Vec<bool>,
    stack: Vec<u32>,
    subgraphs: Vec<(f64, u32, u32)>,
    found: Vec<u32>,
    ring_order: Vec<u32>,
    touches: Vec<(Point, [u32; 2])>,
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::default();
}

pub(super) fn trace(curves: &[Curve], mode: Mode) -> Option<MultiPolygon<f64>> {
    trace_counted(curves, mode, false)
}

/// [`trace`] for curves that never meet, and `None` for any that cross:
/// for strings that are already noded, where a crossing would mean that
/// they are not.
pub(super) fn trace_apart_only(curves: &[Curve], mode: Mode) -> Option<MultiPolygon<f64>> {
    trace_counted(curves, mode, true)
}

fn trace_counted(curves: &[Curve], mode: Mode, apart_only: bool) -> Option<MultiPolygon<f64>> {
    let result =
        SCRATCH.with(|scratch| trace_inner(curves, mode, apart_only, &mut scratch.borrow_mut()));
    #[cfg(test)]
    STATS.with(|s| {
        let (calls, traced) = s.get();
        s.set((calls + 1, traced + usize::from(result.is_some())));
    });
    result
}

/// The rightmost vertex of curve `c` and the depths on its left and right
/// there: outside that vertex is the winding of the other curves.
fn sides_at_rightmost(curves: &[Curve], boxes: &[Envelope], c: usize) -> Option<(usize, i64, i64)> {
    let curve = &curves[c];
    let points = &curve.points;
    let n = points.len() - 1;
    let mut rightmost = 0;
    for i in 1..n {
        if points[i][0] > points[rightmost][0]
            || (points[i][0] == points[rightmost][0] && points[i][1] > points[rightmost][1])
        {
            rightmost = i;
        }
    }
    let p = points[rightmost];
    let mut outside = 0;
    if curves.len() > 1 {
        for (other, other_curve) in curves.iter().enumerate() {
            let (min, max) = boxes[other];
            if other == c || p[0] < min[0] || p[0] > max[0] || p[1] < min[1] || p[1] > max[1] {
                continue;
            }
            outside += other_curve.delta * winding(p, &other_curve.points);
        }
    }
    let previous = points[(rightmost + n - 1) % n];
    match orientation(previous, p, points[rightmost + 1]) {
        Orientation::CounterClockwise => Some((rightmost, outside + curve.delta, outside)),
        Orientation::Clockwise => Some((rightmost, outside, outside - curve.delta)),
        Orientation::Collinear => None,
    }
}

fn to_polygons(
    mut shells: Vec<(Vec<Point>, Vec<Vec<Point>>)>,
    free_holes: Vec<Vec<Point>>,
) -> Option<MultiPolygon<f64>> {
    place_free_holes(&mut shells, free_holes)?;
    let line = |ring: Vec<Point>| {
        LineString::new(
            ring.into_iter()
                .map(|p| Coord { x: p[0], y: p[1] })
                .collect(),
        )
    };
    Some(MultiPolygon(
        shells
            .into_iter()
            .map(|(shell, holes)| Polygon::new(line(shell), holes.into_iter().map(line).collect()))
            .collect(),
    ))
}

/// Curves that never meet: each is a ring of the result or nothing.
fn trace_apart(curves: &[Curve], mode: Mode, boxes: &[Envelope]) -> Option<MultiPolygon<f64>> {
    let mut shells = Vec::<(Vec<Point>, Vec<Vec<Point>>)>::new();
    let mut free_holes = Vec::<Vec<Point>>::new();
    let mut ring = |c: usize| -> Option<()> {
        let (_, left, right) = sides_at_rightmost(curves, boxes, c)?;
        let points = if right >= 1 && left <= 0 {
            curves[c].points.clone()
        } else if left >= 1 && right <= 0 {
            curves[c].points.iter().rev().copied().collect()
        } else {
            return Some(());
        };
        if signed_area(&points) > 0.0 {
            free_holes.push(points);
        } else {
            shells.push((points, vec![]));
        }
        Some(())
    };
    if mode == Mode::Overlay || curves.len() == 1 {
        if mode == Mode::Buffer {
            let points = &curves[0].points;
            if edge_end_order(points[0], points[1], points[points.len() - 2]).is_eq() {
                return None;
            }
        }
        for c in 0..curves.len() {
            ring(c)?;
        }
    } else {
        // Each curve is a subgraph: by decreasing rightmost x, and among
        // equals in the order of their start nodes.
        for curve in curves {
            let points = &curve.points;
            if edge_end_order(points[0], points[1], points[points.len() - 2]).is_eq() {
                return None;
            }
        }
        let mut order = (0..curves.len()).collect::<Vec<_>>();
        order.sort_by(|&a, &b| {
            let (p, q) = (curves[a].points[0], curves[b].points[0]);
            p[0].total_cmp(&q[0]).then(p[1].total_cmp(&q[1]))
        });
        order.sort_by(|&a, &b| boxes[b].1[0].total_cmp(&boxes[a].1[0]));
        let mut sides = vec![(0, 0); curves.len()];
        for &c in &order {
            let (_, left, right) = sides_at_rightmost(curves, boxes, c)?;
            sides[c] = (left, right);
        }
        // Each curve is one edge from its start back to it.
        let subgraphs = order
            .iter()
            .enumerate()
            .map(|(i, &c)| (boxes[c].1[0], i as u32, i as u32 + 1))
            .collect::<Vec<_>>();
        let found = order.iter().map(|&c| 2 * c as u32).collect::<Vec<_>>();
        if !stabbed_depths_agree(
            curves,
            boxes,
            &subgraphs,
            &found,
            &|k| curves[k].points.iter().copied(),
            &|k| k,
            &|k| sides[k],
        ) {
            return refuse(14);
        }
        for c in order {
            ring(c)?;
        }
    }
    to_polygons(shells, free_holes)
}

fn trace_inner(
    curves: &[Curve],
    mode: Mode,
    apart_only: bool,
    scratch: &mut Scratch,
) -> Option<MultiPolygon<f64>> {
    if curves.is_empty() {
        return None;
    }
    let Scratch {
        segments,
        first_segment,
        sweep,
        crossings,
        keys,
        on_segment,
        edges,
        first_edge,
        boxes,
        next,
        assigned,
        stars,
        sorted,
        visited,
        stack,
        subgraphs,
        found,
        ring_order,
        touches,
    } = scratch;
    let total: usize = curves.iter().map(|c| c.points.len()).sum();
    if total > MAX_SEGMENTS {
        return None;
    }
    segments.clear();
    first_segment.clear();
    boxes.clear();
    for (c, curve) in curves.iter().enumerate() {
        let points = &curve.points;
        if points.len() < 4 || points.first() != points.last() || curve.delta.abs() != 1 {
            return refuse(0);
        }
        first_segment.push(segments.len() as u32);
        let (mut least, mut most) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        let n = points.len() - 1;
        let mut previous = points[n - 1];
        for index in 0..n {
            let (a, b) = (points[index], points[index + 1]);
            // Neighbours share a vertex; only a fold back onto the previous
            // segment is more than that trivial intersection.
            if orientation(previous, a, b) == Orientation::Collinear
                && intersections(previous, a, a, b).len() > 1
            {
                return refuse(1);
            }
            previous = a;
            let min = [a[0].min(b[0]), a[1].min(b[1])];
            let max = [a[0].max(b[0]), a[1].max(b[1])];
            least = [least[0].min(min[0]), least[1].min(min[1])];
            most = [most[0].max(max[0]), most[1].max(max[1])];
            segments.push(Segment {
                a,
                b,
                min,
                max,
                curve: c as u32,
                index: index as u32,
            });
        }
        boxes.push((least, most));
    }
    first_segment.push(segments.len() as u32);
    let (segments, first_segment, boxes) = (&*segments, &*first_segment, &*boxes);
    crossings.clear();
    touches.clear();
    // Every pair of segments whose boxes meet, the one `node_float` sorts
    // first as the first.
    let pair = |i: usize,
                j: usize,
                crossings: &mut Vec<Crossing>,
                touches: &mut Vec<(Point, [u32; 2])>|
     -> Option<()> {
        let (s, t) = (&segments[i], &segments[j]);
        if s.max[1] < t.min[1] || t.max[1] < s.min[1] || s.max[0] < t.min[0] || t.max[0] < s.min[0]
        {
            return Some(());
        }
        if s.curve == t.curve {
            let (lo, hi) = (s.index.min(t.index), s.index.max(t.index));
            let last = first_segment[s.curve as usize + 1] - first_segment[s.curve as usize] - 1;
            // A triangle's segments are neighbours at both ends.
            if hi - lo == 1 || (lo == 0 && hi == last) {
                return Some(());
            }
        }
        match meet(s.a, s.b, t.a, t.b) {
            Meeting::Apart => Some(()),
            // Segments that meet at a vertex of one of them: the point
            // `node_float` nodes them at, unless they overlap.
            Meeting::Touching | Meeting::Degenerate => {
                let found = intersections(s.a, s.b, t.a, t.b);
                match found.len() {
                    0 => Some(()),
                    1 => {
                        touches.push((found[0], [i as u32, j as u32]));
                        Some(())
                    }
                    _ => refuse(2),
                }
            }
            Meeting::Proper(point, leftwards) => {
                crossings.push(Crossing {
                    point,
                    segments: [i as u32, j as u32],
                    leftwards,
                    edges: [[u32::MAX; 2]; 2],
                });
                Some(())
            }
        }
    };
    const DIRECT_SEGMENTS: usize = 24;
    if segments.len() <= DIRECT_SEGMENTS {
        for i in 0..segments.len() {
            for j in i + 1..segments.len() {
                // A stable sort by the least x: ties stay in index order.
                if segments[j].min[0].total_cmp(&segments[i].min[0]).is_lt() {
                    pair(j, i, crossings, touches)?;
                } else {
                    pair(i, j, crossings, touches)?;
                }
            }
        }
    } else {
        sweep.clear();
        sweep.extend(0..segments.len() as u32);
        sweep.sort_by(|&i, &j| segments[i as usize].min[0].total_cmp(&segments[j as usize].min[0]));
        for (position, &i) in sweep.iter().enumerate() {
            let max_x = segments[i as usize].max[0];
            for &j in &sweep[position + 1..] {
                if segments[j as usize].min[0] > max_x {
                    break;
                }
                pair(i as usize, j as usize, crossings, touches)?;
            }
        }
    }
    if !touches.is_empty() {
        if apart_only {
            return refuse(7);
        }
        return trace_vertex_nodes(
            curves,
            mode,
            segments,
            first_segment,
            boxes,
            crossings,
            touches,
        );
    }
    if crossings.is_empty() {
        return trace_apart(curves, mode, boxes);
    }
    if apart_only {
        return refuse(7);
    }
    // A crossing at a coordinate that a vertex or another crossing has
    // would share its node.
    if crossings.len() * (total + crossings.len()) <= 4096 {
        for (k, crossing) in crossings.iter().enumerate() {
            let p = key(crossing.point);
            if curves.iter().any(|c| c.points.iter().any(|&v| key(v) == p))
                || crossings[..k].iter().any(|other| key(other.point) == p)
            {
                return refuse(4);
            }
        }
    } else {
        keys.clear();
        keys.extend(
            curves
                .iter()
                .flat_map(|c| c.points[1..].iter().map(|&p| key(p)))
                .chain(crossings.iter().map(|c| key(c.point))),
        );
        keys.sort_unstable();
        if keys.windows(2).any(|w| w[0] == w[1]) {
            // Two vertices at one coordinate without the segments
            // meeting there cannot happen; either way, not traced.
            return refuse(4);
        }
    }
    // The crossings on each segment, in SegmentNode order.
    on_segment.clear();
    for (k, crossing) in crossings.iter().enumerate() {
        on_segment.push((crossing.segments[0], k as u32));
        on_segment.push((crossing.segments[1], k as u32));
    }
    on_segment.sort_by(|x, y| {
        x.0.cmp(&y.0).then_with(|| {
            let s = &segments[x.0 as usize];
            along(
                s.a,
                s.b,
                crossings[x.1 as usize].point,
                crossings[y.1 as usize].point,
            )
        })
    });
    edges.clear();
    // The first sub-edge of each curve.
    first_edge.clear();
    let mut cursor = 0usize;
    for (c, curve) in curves.iter().enumerate() {
        first_edge.push(edges.len() as u32);
        let n = curve.points.len() - 1;
        let base = first_segment[c];
        let mut start = c as u32;
        let mut from = 1u32;
        for index in 0..n as u32 {
            while cursor < on_segment.len() && on_segment[cursor].0 == base + index {
                let k = on_segment[cursor].1;
                cursor += 1;
                let strand = usize::from(crossings[k as usize].segments[1] == base + index);
                let node = curves.len() as u32 + k;
                crossings[k as usize].edges[strand][0] = edges.len() as u32;
                crossings[k as usize].edges[strand][1] = edges.len() as u32 + 1;
                edges.push(SubEdge {
                    curve: c as u32,
                    start,
                    end: node,
                    from,
                    to: index + 1,
                    crossing: k,
                    strand: strand as u8,
                    left: 0,
                    right: 0,
                });
                start = node;
                from = index + 1;
            }
        }
        edges.push(SubEdge {
            curve: c as u32,
            start,
            end: c as u32,
            from,
            to: n as u32,
            crossing: u32::MAX,
            strand: 0,
            left: 0,
            right: 0,
        });
    }
    first_edge.push(edges.len() as u32);
    let (crossings, first_edge) = (&*crossings, &*first_edge);
    // Nodes: each curve's start, then the crossings.
    let node_point = |n: u32| {
        if (n as usize) < curves.len() {
            curves[n as usize].points[0]
        } else {
            crossings[n as usize - curves.len()].point
        }
    };
    // Depths: along a curve, each crossing changes both sides.
    for c in 0..curves.len() {
        let (rightmost, mut left, mut right) = sides_at_rightmost(curves, boxes, c)?;
        let (first, end) = (first_edge[c] as usize, first_edge[c + 1] as usize);
        let count = end - first;
        // The sub-edge holding the rightmost vertex: as many crossings lie
        // on the segments before it.
        let before = first_segment[c] + rightmost as u32;
        let holder = edges[first..end]
            .iter()
            .position(|e| {
                e.crossing == u32::MAX
                    || crossings[e.crossing as usize].segments[e.strand as usize] >= before
            })
            .unwrap_or(count - 1);
        for step in 0..count {
            let edge = &mut edges[first + (holder + step) % count];
            edge.left = left;
            edge.right = right;
            if edge.crossing == u32::MAX {
                continue;
            }
            let crossing = &crossings[edge.crossing as usize];
            let other = segments[crossing.segments[1 - edge.strand as usize] as usize].curve;
            let delta = curves[other as usize].delta;
            // Passing from the left of the other curve to its right lowers
            // the depth by its delta.
            let change = if (edge.strand == 0) == crossing.leftwards {
                -delta
            } else {
                delta
            };
            left += change;
            right += change;
        }
    }
    let edges = &*edges;
    // Directed edges as in `build`: 2e along the sub-edge, 2e + 1 against.
    let in_result = |d: u32| {
        let edge = &edges[d as usize / 2];
        if d.is_multiple_of(2) {
            edge.right >= 1 && edge.left <= 0
        } else {
            edge.left >= 1 && edge.right <= 0
        }
    };
    let curve_points = |e: &SubEdge| &curves[e.curve as usize].points;
    // The point after the start of a directed edge.
    let second_of = |d: u32| {
        let edge = &edges[d as usize / 2];
        let inner = &curve_points(edge)[edge.from as usize..edge.to as usize];
        if d.is_multiple_of(2) {
            inner.first().copied().unwrap_or(node_point(edge.end))
        } else {
            inner.last().copied().unwrap_or(node_point(edge.start))
        }
    };
    let end_node = |d: u32| {
        let edge = &edges[d as usize / 2];
        if d.is_multiple_of(2) {
            edge.end
        } else {
            edge.start
        }
    };
    next.clear();
    next.resize(edges.len() * 2, u32::MAX);
    // Each curve's start: its last sub-edge runs on into its first.
    for c in 0..curves.len() {
        let (first, last) = (first_edge[c], first_edge[c + 1] - 1);
        if in_result(2 * last) {
            next[2 * last as usize] = 2 * first;
        }
        if in_result(2 * first + 1) {
            next[2 * first as usize + 1] = 2 * last + 1;
        }
    }
    // The four ends of each crossing in JTS star order, which must be the
    // order of two lines crossing the way the orientations said.
    stars.clear();
    for crossing in crossings {
        let [[p_in, p_out], [q_in, q_out]] = crossing.edges;
        let ends = [2 * p_out, 2 * q_out, 2 * p_in + 1, 2 * q_in + 1];
        let seconds = ends.map(second_of);
        let mut star = [0usize, 1, 2, 3];
        let mut equal = false;
        star.sort_by(|&a, &b| {
            let order = edge_end_order(crossing.point, seconds[a], seconds[b]);
            equal |= order.is_eq();
            order
        });
        if equal {
            return refuse(5);
        }
        let at = star.iter().position(|&end| end == 0)?;
        let cyclic = [star[(at + 1) % 4], star[(at + 2) % 4], star[(at + 3) % 4]];
        let expected = if crossing.leftwards {
            [1, 2, 3]
        } else {
            [3, 2, 1]
        };
        if cyclic != expected {
            return refuse(5);
        }
        // One result edge arrives and one leaves, or none.
        let arriving = [2 * p_in, 2 * q_in, 2 * p_out + 1, 2 * q_out + 1];
        let mut incoming = arriving.into_iter().filter(|&d| in_result(d));
        let mut outgoing = ends.into_iter().filter(|&d| in_result(d));
        match (incoming.next(), outgoing.next()) {
            (None, None) => {}
            (Some(i), Some(o)) if incoming.next().is_none() && outgoing.next().is_none() => {
                next[i as usize] = o;
            }
            _ => return refuse(6),
        }
        stars.push(star.map(|end| ends[end]));
    }
    // The order PolygonBuilder meets the directed edges in.
    ring_order.clear();
    if mode == Mode::Buffer {
        let nodes = curves.len() + crossings.len();
        let stars = &*stars;
        let star_of = |n: usize| -> Option<([u32; 4], usize)> {
            if n < curves.len() {
                let (a, b) = (2 * first_edge[n], 2 * (first_edge[n + 1] - 1) + 1);
                let origin = curves[n].points[0];
                match edge_end_order(origin, second_of(a), second_of(b)) {
                    std::cmp::Ordering::Less => Some(([a, b, 0, 0], 2)),
                    std::cmp::Ordering::Greater => Some(([b, a, 0, 0], 2)),
                    std::cmp::Ordering::Equal => None,
                }
            } else {
                Some((stars[n - curves.len()], 4))
            }
        };
        sorted.clear();
        sorted.extend(0..nodes as u32);
        sorted.sort_by(|&a, &b| {
            let (p, q) = (node_point(a), node_point(b));
            p[0].total_cmp(&q[0]).then(p[1].total_cmp(&q[1]))
        });
        let edge_max_x = |d: u32| {
            let edge = &edges[d as usize / 2];
            curve_points(edge)[edge.from as usize..edge.to as usize]
                .iter()
                .map(|p| p[0])
                .fold(
                    node_point(edge.start)[0].max(node_point(edge.end)[0]),
                    f64::max,
                )
        };
        visited.clear();
        visited.resize(nodes, false);
        subgraphs.clear();
        found.clear();
        for &n in sorted.iter() {
            if visited[n as usize] {
                continue;
            }
            let from = found.len() as u32;
            let mut rightmost = f64::NEG_INFINITY;
            stack.clear();
            stack.push(n);
            while let Some(node) = stack.pop() {
                visited[node as usize] = true;
                let (star, count) = star_of(node as usize)?;
                for &d in &star[..count] {
                    found.push(d);
                    // Both directions of an edge have the same extent.
                    if d.is_multiple_of(2) {
                        rightmost = rightmost.max(edge_max_x(d));
                    }
                    let other = end_node(d);
                    if !visited[other as usize] {
                        stack.push(other);
                    }
                }
            }
            subgraphs.push((rightmost, from, found.len() as u32));
        }
        subgraphs.sort_by(|a, b| b.0.total_cmp(&a.0));
        if subgraphs.len() > 1 {
            let edge_points = |k: usize| {
                let edge = &edges[k];
                std::iter::once(node_point(edge.start))
                    .chain(
                        curve_points(edge)[edge.from as usize..edge.to as usize]
                            .iter()
                            .copied(),
                    )
                    .chain(std::iter::once(node_point(edge.end)))
            };
            if !stabbed_depths_agree(
                curves,
                boxes,
                subgraphs,
                found,
                &edge_points,
                &|k| edges[k].curve as usize,
                &|k| (edges[k].left, edges[k].right),
            ) {
                return refuse(14);
            }
        }
        for &(_, from, to) in subgraphs.iter() {
            ring_order.extend_from_slice(&found[from as usize..to as usize]);
        }
    } else {
        ring_order.extend(0..edges.len() as u32 * 2);
    }
    // Rings: no node is on a ring twice, so each maximal ring is minimal.
    assigned.clear();
    assigned.resize(edges.len() * 2, false);
    let mut shells = Vec::<(Vec<Point>, Vec<Vec<Point>>)>::new();
    let mut free_holes = Vec::<Vec<Point>>::new();
    for &d in ring_order.iter() {
        if !in_result(d) || assigned[d as usize] {
            continue;
        }
        let mut points = Vec::<Point>::new();
        let mut e = d;
        loop {
            if e == u32::MAX || assigned[e as usize] {
                return None;
            }
            assigned[e as usize] = true;
            let edge = &edges[e as usize / 2];
            let inner = &curve_points(edge)[edge.from as usize..edge.to as usize];
            if e.is_multiple_of(2) {
                if points.is_empty() {
                    points.push(node_point(edge.start));
                }
                points.extend_from_slice(inner);
                points.push(node_point(edge.end));
            } else {
                if points.is_empty() {
                    points.push(node_point(edge.end));
                }
                points.extend(inner.iter().rev().copied());
                points.push(node_point(edge.start));
            }
            e = next[e as usize];
            if e == d {
                break;
            }
        }
        if signed_area(&points) > 0.0 {
            free_holes.push(points);
        } else {
            shells.push((points, vec![]));
        }
    }
    to_polygons(shells, free_holes)
}

/// One place where a curve passes a node of [`trace_vertex_nodes`]: at one
/// of its vertices, or inside one of its segments.
struct Pass {
    curve: u32,
    node: u32,
    /// The segment the node lies inside (`u32::MAX` at a vertex).
    segment: u32,
    /// The curve's vertices before the node end before `before`; those after
    /// it start at `after`.
    before: u32,
    after: u32,
    point: Point,
}

/// Most passes a node of [`trace_vertex_nodes`] may have.
const MAX_NODE_PASSES: usize = 16;

/// [`trace_inner`] for curves of which some meet at a vertex: one ends on
/// another (`node_float` nodes both at that vertex), or a crossing is
/// computed onto a vertex. Every node must be a curve's start where nothing
/// else passes, or where passes meet with distinct edge directions. Each
/// pass that crosses another changes its depths as a proper crossing does;
/// one that touches it changes nothing. Result edges are linked as
/// `DirectedEdgeStar.linkResultDirectedEdges` does, and a ring that would
/// pass one node twice (which `build` would split into minimal rings) is
/// refused.
fn trace_vertex_nodes(
    curves: &[Curve],
    mode: Mode,
    segments: &[Segment],
    first_segment: &[u32],
    boxes: &[Envelope],
    crossings: &[Crossing],
    touches: &[(Point, [u32; 2])],
) -> Option<MultiPolygon<f64>> {
    let negative_zero = |p: Point| p.iter().any(|v| *v == 0.0 && v.is_sign_negative());
    // The node points on each segment, as `node_float` collects them.
    let mut hits = Vec::with_capacity(2 * (crossings.len() + touches.len()));
    for crossing in crossings {
        hits.push((crossing.segments[0], crossing.point));
        hits.push((crossing.segments[1], crossing.point));
    }
    for &(point, [i, j]) in touches {
        hits.push((i, point));
        hits.push((j, point));
    }
    if hits.iter().any(|&(_, p)| negative_zero(p)) {
        return refuse(4);
    }
    hits.sort_by_key(|&(segment, _)| segment);
    // The passes of each curve, in order along it from its start.
    let mut passes = Vec::<Pass>::with_capacity(hits.len() + curves.len());
    let mut first_pass = Vec::with_capacity(curves.len() + 1);
    let mut vertex_node = Vec::<bool>::new();
    let mut inner = Vec::<Point>::new();
    let mut cursor = 0;
    for (c, curve) in curves.iter().enumerate() {
        first_pass.push(passes.len() as u32);
        let points = &curve.points;
        let n = points.len() - 1;
        let base = first_segment[c];
        let start = cursor;
        while cursor < hits.len() && hits[cursor].0 < base + n as u32 {
            cursor += 1;
        }
        vertex_node.clear();
        vertex_node.resize(n + 1, false);
        vertex_node[0] = true;
        for &(segment, p) in &hits[start..cursor] {
            let i = (segment - base) as usize;
            if p == points[i] {
                vertex_node[i] = true;
            } else if p == points[i + 1] {
                vertex_node[i + 1] = true;
            }
        }
        let pass = |segment: u32, before: usize, after: usize, point: Point| Pass {
            curve: c as u32,
            node: u32::MAX,
            segment,
            before: before as u32,
            after: after as u32,
            point,
        };
        passes.push(pass(u32::MAX, 0, 1, points[0]));
        let mut h = start;
        for i in 0..n {
            let (a, b) = (points[i], points[i + 1]);
            inner.clear();
            while h < cursor && hits[h].0 == base + i as u32 {
                let p = hits[h].1;
                h += 1;
                if p != a && p != b {
                    inner.push(p);
                }
            }
            inner.sort_by(|p, q| along(a, b, *p, *q));
            inner.dedup_by(|p, q| key(*p) == key(*q));
            for &p in &inner {
                passes.push(pass(base + i as u32, i + 1, i + 1, p));
            }
            if i + 1 < n && vertex_node[i + 1] {
                if negative_zero(b) {
                    return refuse(4);
                }
                passes.push(pass(u32::MAX, i + 1, i + 2, b));
            }
        }
    }
    first_pass.push(passes.len() as u32);
    // Nodes by coordinate; the passes of node `n` are
    // `node_pass[node_first[n]..node_first[n + 1]]`.
    let mut by_key = (0..passes.len() as u32)
        .map(|k| (key(passes[k as usize].point), k))
        .collect::<Vec<_>>();
    by_key.sort_unstable();
    let mut node_first = Vec::<u32>::new();
    let mut node_pass = Vec::<u32>::with_capacity(passes.len());
    let mut node_points = Vec::<Point>::new();
    let mut run = 0;
    while run < by_key.len() {
        let mut end = run + 1;
        while end < by_key.len() && by_key[end].0 == by_key[run].0 {
            end += 1;
        }
        let node = node_first.len() as u32;
        let first = by_key[run].1 as usize;
        // Only a curve's start may be a node of one pass.
        if end - run == 1 && (passes[first].before != 0 || passes[first].segment != u32::MAX) {
            return refuse(15);
        }
        if end - run > MAX_NODE_PASSES {
            return refuse(9);
        }
        node_first.push(node_pass.len() as u32);
        node_points.push(passes[first].point);
        for &(_, k) in &by_key[run..end] {
            node_pass.push(k);
            passes[k as usize].node = node;
        }
        run = end;
    }
    node_first.push(node_pass.len() as u32);
    let node_count = node_points.len();
    // A vertex at a node's coordinate that is not noded there would leave
    // the node with an edge passing through it.
    for (c, curve) in curves.iter().enumerate() {
        let (from, to) = (first_pass[c] as usize, first_pass[c + 1] as usize);
        let mut next_vertex_pass = from + 1;
        for (v, &p) in curve.points[..curve.points.len() - 1]
            .iter()
            .enumerate()
            .skip(1)
        {
            while next_vertex_pass < to
                && (passes[next_vertex_pass].segment != u32::MAX
                    || (passes[next_vertex_pass].before as usize) < v)
            {
                next_vertex_pass += 1;
            }
            let noded = next_vertex_pass < to && passes[next_vertex_pass].before as usize == v;
            if !noded
                && by_key
                    .binary_search_by(|probe| probe.0.cmp(&key(p)))
                    .is_ok()
            {
                return refuse(10);
            }
        }
    }
    let passes_len = passes.len();
    let passes_at = |n: usize| &node_pass[node_first[n] as usize..node_first[n + 1] as usize];
    // Edge `k` runs from pass `k` to the next pass of its curve.
    let curve_of = |k: usize| passes[k].curve as usize;
    let next_pass = |k: usize| {
        let c = passes[k].curve as usize;
        if k + 1 == first_pass[c + 1] as usize {
            first_pass[c] as usize
        } else {
            k + 1
        }
    };
    let previous_pass = |k: usize| {
        let c = passes[k].curve as usize;
        if k == first_pass[c] as usize {
            first_pass[c + 1] as usize - 1
        } else {
            k - 1
        }
    };
    // The curve vertices strictly inside edge `k`.
    let inner_of = |k: usize| -> &[Point] {
        let c = curve_of(k);
        let next = next_pass(k);
        let to = if next == first_pass[c] as usize {
            curves[c].points.len() - 1
        } else {
            passes[next].before as usize
        };
        let from = passes[k].after as usize;
        &curves[c].points[from.min(to)..to]
    };
    let start_node = |k: usize| passes[k].node;
    let end_node_of_edge = |k: usize| passes[next_pass(k)].node;
    // An edge from a node back to it needs two vertices between to have
    // two distinct directions there.
    for k in 0..passes_len {
        if start_node(k) == end_node_of_edge(k) && inner_of(k).len() < 2 {
            return refuse(11);
        }
    }
    // Directed edges: 2k along edge k, 2k + 1 against it.
    let second_of = |d: u32| {
        let k = d as usize / 2;
        let inner = inner_of(k);
        if d.is_multiple_of(2) {
            inner
                .first()
                .copied()
                .unwrap_or(node_points[end_node_of_edge(k) as usize])
        } else {
            inner
                .last()
                .copied()
                .unwrap_or(node_points[start_node(k) as usize])
        }
    };
    // The points of edge `k`, from node to node.
    let edge_points = |k: usize| {
        std::iter::once(node_points[start_node(k) as usize])
            .chain(inner_of(k).iter().copied())
            .chain(std::iter::once(node_points[end_node_of_edge(k) as usize]))
    };
    // Splitting segments at nodes computed onto vertices can leave the noded
    // edges crossing where nothing noded them, and JTS's graph then fails or
    // follows the unnoded crossing. Only a planar noding is traced.
    let noded = (0..passes_len)
        .map(|k| {
            let inner = inner_of(k);
            let mut points = Vec::with_capacity(inner.len() + 2);
            points.push(node_points[start_node(k) as usize]);
            points.extend_from_slice(inner);
            points.push(node_points[end_node_of_edge(k) as usize]);
            Noded {
                points,
                delta: curves[curve_of(k)].delta,
            }
        })
        .collect::<Vec<_>>();
    if noding_valid(&noded) != Some(true) {
        return refuse(12);
    }
    drop(noded);
    // The star of each node in JTS order (the edges leaving it, two per
    // pass), and the depth change on both sides of a curve where it passes
    // a node: each other pass that crosses it, with one end on its left and
    // one on its right, changes them by its delta.
    let mut star_ends = Vec::<u32>::with_capacity(2 * passes_len);
    let mut changes = vec![0i64; passes_len];
    let mut crossing_node = vec![false; node_count];
    let mut ends = Vec::<u32>::new();
    let mut seconds = Vec::<Point>::new();
    let mut order = Vec::<usize>::new();
    let mut position = Vec::<usize>::new();
    for n in 0..node_count {
        let at = passes_at(n);
        let m = 2 * at.len();
        let point = node_points[n];
        // `ends[2i]` leaves along pass `i`'s edge, `ends[2i + 1]` back along
        // the edge that arrives at it.
        ends.clear();
        for &p in at {
            ends.push(2 * p);
            ends.push(2 * previous_pass(p as usize) as u32 + 1);
        }
        seconds.clear();
        seconds.extend(ends.iter().map(|&d| second_of(d)));
        order.clear();
        order.extend(0..m);
        order.sort_by(|&x, &y| edge_end_order(point, seconds[x], seconds[y]));
        if order
            .windows(2)
            .any(|w| edge_end_order(point, seconds[w[0]], seconds[w[1]]).is_eq())
        {
            return refuse(5);
        }
        position.clear();
        position.resize(m, 0);
        for (r, &e) in order.iter().enumerate() {
            position[e] = r;
        }
        star_ends.extend(order.iter().map(|&e| ends[e]));
        for (i, &p) in at.iter().enumerate() {
            // The ends counter-clockwise strictly between where `p` leaves
            // and where it came from are on its left.
            let out = position[2 * i];
            let span = (position[2 * i + 1] + m - out) % m;
            let left = |e: usize| {
                let r = (position[e] + m - out) % m;
                r > 0 && r < span
            };
            let mut change = 0;
            for (j, &q) in at.iter().enumerate() {
                if j == i {
                    continue;
                }
                let (leaves_left, arrives_left) = (left(2 * j), left(2 * j + 1));
                if leaves_left != arrives_left {
                    crossing_node[n] = true;
                    let delta = curves[curve_of(q as usize)].delta;
                    change += if leaves_left { -delta } else { delta };
                }
            }
            changes[p as usize] = change;
        }
    }
    let star_of = |n: usize| &star_ends[2 * node_first[n] as usize..2 * node_first[n + 1] as usize];
    // A proper crossing must cross the way its orientations said.
    for crossing in crossings {
        let Ok(found) = by_key.binary_search_by(|probe| probe.0.cmp(&key(crossing.point))) else {
            return None;
        };
        let n = passes[by_key[found].1 as usize].node as usize;
        let at = passes_at(n);
        if at.len() != 2 || !crossing_node[n] {
            return refuse(5);
        }
        let p = if passes[at[0] as usize].segment == crossing.segments[0] {
            at[0]
        } else {
            at[1]
        };
        // `leftwards`: the second segment runs from the right of the first
        // to its left, so the first pass changes by minus its delta.
        let delta_q = curves[segments[crossing.segments[1] as usize].curve as usize].delta;
        let expected = if crossing.leftwards {
            -delta_q
        } else {
            delta_q
        };
        if passes[p as usize].segment != crossing.segments[0] || changes[p as usize] != expected {
            return refuse(5);
        }
    }
    // Depths: along each curve from its rightmost vertex.
    let mut depths = vec![(0i64, 0i64); passes_len];
    for c in 0..curves.len() {
        let (rightmost, mut left, mut right) = sides_at_rightmost(curves, boxes, c)?;
        let (from, to) = (first_pass[c] as usize, first_pass[c + 1] as usize);
        let count = to - from;
        let holder = if rightmost == 0 {
            if passes_at(passes[from].node as usize).len() != 1 {
                return refuse(13);
            }
            0
        } else {
            let mut holder = None;
            for k in from..to {
                let next = next_pass(k);
                let end = if next == from {
                    curves[c].points.len() - 1
                } else {
                    passes[next].before as usize
                };
                if (passes[k].after as usize) <= rightmost && rightmost < end {
                    holder = Some(k - from);
                    break;
                }
            }
            // The rightmost vertex is a node.
            holder.or_else(|| refuse(13))?
        };
        for step in 0..count {
            let k = from + (holder + step) % count;
            depths[k] = (left, right);
            let change = changes[next_pass(k)];
            left += change;
            right += change;
        }
    }
    let in_result = |d: u32| {
        let (left, right) = depths[d as usize / 2];
        if d.is_multiple_of(2) {
            right >= 1 && left <= 0
        } else {
            left >= 1 && right <= 0
        }
    };
    // DirectedEdgeStar.linkResultDirectedEdges
    let mut next = vec![u32::MAX; passes_len * 2];
    let mut pinch = vec![false; node_count];
    for n in 0..node_count {
        let star = star_of(n);
        let incoming = star.iter().filter(|&&d| in_result(d ^ 1)).count();
        let outgoing = star.iter().filter(|&&d| in_result(d)).count();
        if incoming != outgoing {
            return refuse(6);
        }
        if outgoing == 0 {
            continue;
        }
        let mut first_out = None;
        let mut arriving = None;
        for &out in star {
            let sym = out ^ 1;
            if first_out.is_none() && in_result(out) {
                first_out = Some(out);
            }
            match arriving {
                None => {
                    if in_result(sym) {
                        arriving = Some(sym);
                    }
                }
                Some(i) => {
                    if in_result(out) {
                        next[i as usize] = out;
                        arriving = None;
                    }
                }
            }
        }
        if let Some(i) = arriving {
            next[i as usize] = first_out?;
        }
        pinch[n] = outgoing > 1;
    }
    // The order PolygonBuilder meets the directed edges in.
    let mut ring_order = Vec::with_capacity(passes_len * 2);
    if mode == Mode::Buffer {
        let nodes = node_count;
        let mut sorted = (0..nodes as u32).collect::<Vec<_>>();
        sorted.sort_by(|&a, &b| {
            let (p, q) = (node_points[a as usize], node_points[b as usize]);
            p[0].total_cmp(&q[0]).then(p[1].total_cmp(&q[1]))
        });
        let edge_max_x = |d: u32| {
            let k = d as usize / 2;
            inner_of(k).iter().map(|p| p[0]).fold(
                node_points[start_node(k) as usize][0]
                    .max(node_points[end_node_of_edge(k) as usize][0]),
                f64::max,
            )
        };
        let end_node = |d: u32| {
            let k = d as usize / 2;
            if d.is_multiple_of(2) {
                end_node_of_edge(k)
            } else {
                start_node(k)
            }
        };
        let mut visited = vec![false; nodes];
        let mut subgraphs = Vec::<(f64, u32, u32)>::new();
        let mut found = Vec::<u32>::with_capacity(passes_len * 2);
        let mut stack = Vec::new();
        for &n in &sorted {
            if visited[n as usize] {
                continue;
            }
            let from = found.len() as u32;
            let mut rightmost = f64::NEG_INFINITY;
            stack.clear();
            stack.push(n);
            while let Some(node) = stack.pop() {
                visited[node as usize] = true;
                for &d in star_of(node as usize) {
                    found.push(d);
                    if d.is_multiple_of(2) {
                        rightmost = rightmost.max(edge_max_x(d));
                    }
                    let other = end_node(d);
                    if !visited[other as usize] {
                        stack.push(other);
                    }
                }
            }
            subgraphs.push((rightmost, from, found.len() as u32));
        }
        subgraphs.sort_by(|a, b| b.0.total_cmp(&a.0));
        if subgraphs.len() > 1
            && !stabbed_depths_agree(
                curves,
                boxes,
                &subgraphs,
                &found,
                &edge_points,
                &curve_of,
                &|k| depths[k],
            )
        {
            return refuse(14);
        }
        for &(_, from, to) in &subgraphs {
            ring_order.extend_from_slice(&found[from as usize..to as usize]);
        }
    } else {
        ring_order.extend(0..passes_len as u32 * 2);
    }
    let mut assigned = vec![false; passes_len * 2];
    let mut ring_mark = vec![u32::MAX; node_count];
    let mut shells = Vec::<(Vec<Point>, Vec<Vec<Point>>)>::new();
    let mut free_holes = Vec::<Vec<Point>>::new();
    for (ring, &d) in ring_order.iter().enumerate() {
        if !in_result(d) || assigned[d as usize] {
            continue;
        }
        let mut points = Vec::<Point>::new();
        let mut e = d;
        loop {
            if e == u32::MAX || assigned[e as usize] {
                return None;
            }
            assigned[e as usize] = true;
            let k = e as usize / 2;
            let inner = inner_of(k);
            let (from_node, to_node) = if e.is_multiple_of(2) {
                (start_node(k), end_node_of_edge(k))
            } else {
                (end_node_of_edge(k), start_node(k))
            };
            if pinch[from_node as usize] {
                // `build` would split this ring into minimal rings.
                if ring_mark[from_node as usize] == ring as u32 {
                    return refuse(6);
                }
                ring_mark[from_node as usize] = ring as u32;
            }
            if points.is_empty() {
                points.push(node_points[from_node as usize]);
            }
            if e.is_multiple_of(2) {
                points.extend_from_slice(inner);
            } else {
                points.extend(inner.iter().rev().copied());
            }
            points.push(node_points[to_node as usize]);
            e = next[e as usize];
            if e == d {
                break;
            }
        }
        if signed_area(&points) > 0.0 {
            free_holes.push(points);
        } else {
            shells.push((points, vec![]));
        }
    }
    to_polygons(shells, free_holes)
}

/// Whether JTS's `SubgraphDepthLocater` gives each subgraph after the
/// first, at its rightmost coordinate, the winding there of the curves
/// outside it, as the depths traced from each curve's own rightmost vertex
/// assume. It takes the depth of the stabbed segment it orders least, which
/// near segments that touch need not be the nearest one. `subgraphs` are
/// (rightmost x, range of `found`) in processing order; `found` holds
/// directed edges, `2k` along edge `k`, whose depths (left, right) are
/// `depth_of(k)`.
fn stabbed_depths_agree<I: Iterator<Item = Point>>(
    curves: &[Curve],
    boxes: &[Envelope],
    subgraphs: &[(f64, u32, u32)],
    found: &[u32],
    edge_points: &impl Fn(usize) -> I,
    curve_of: &impl Fn(usize) -> usize,
    depth_of: &impl Fn(usize) -> (i64, i64),
) -> bool {
    let forward = |from: u32, to: u32| {
        found[from as usize..to as usize]
            .iter()
            .filter(|d| d.is_multiple_of(2))
            .map(|&d| d as usize / 2)
    };
    // The y range of each subgraph's points.
    let ranges = subgraphs
        .iter()
        .map(|&(_, from, to)| {
            forward(from, to)
                .flat_map(edge_points)
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
                    (lo.min(q[1]), hi.max(q[1]))
                })
        })
        .collect::<Vec<_>>();
    let mut subgraph_of_curve = vec![usize::MAX; curves.len()];
    for (index, &(_, from, to)) in subgraphs.iter().enumerate() {
        for k in forward(from, to) {
            subgraph_of_curve[curve_of(k)] = index;
        }
    }
    let mut ties = Vec::<Point>::new();
    for (index, &(rightmost, from, to)) in subgraphs.iter().enumerate().skip(1) {
        // JTS stabs from a point of this subgraph at its greatest x.
        ties.clear();
        for k in forward(from, to) {
            ties.extend(edge_points(k).filter(|p| p[0] == rightmost));
        }
        for &p in &ties {
            if !subgraphs[..index]
                .iter()
                .zip(&ranges)
                .any(|(_, &(low, high))| low <= p[1] && p[1] <= high)
            {
                // Nothing processed is stabbed, and nothing to the right
                // winds around `p`.
                continue;
            }
            // SubgraphDepthLocater.getDepth
            let mut least: Option<([Point; 2], i64)> = None;
            for (&(_, from, to), &(low, high)) in subgraphs[..index].iter().zip(&ranges) {
                if p[1] < low || p[1] > high {
                    continue;
                }
                for k in forward(from, to) {
                    let mut points = edge_points(k);
                    let Some(mut a) = points.next() else {
                        continue;
                    };
                    for b in points {
                        let pair = [a, b];
                        a = b;
                        let flipped = pair[0][1] > pair[1][1];
                        let seg = if flipped { [pair[1], pair[0]] } else { pair };
                        if seg[0][0].max(seg[1][0]) < p[0]
                            || seg[0][1] == seg[1][1]
                            || p[1] < seg[0][1]
                            || p[1] > seg[1][1]
                            || orientation(seg[0], seg[1], p) == Orientation::Clockwise
                        {
                            continue;
                        }
                        let (left, right) = depth_of(k);
                        let depth = if flipped { right } else { left };
                        match &least {
                            Some((best, _)) if depth_segment_cmp(seg, *best).is_ge() => {}
                            _ => least = Some((seg, depth)),
                        }
                    }
                }
            }
            let stabbed = least.map_or(0, |(_, depth)| depth);
            // The winding of the curves outside this subgraph: those of the
            // subgraphs processed before it, as the others lie left of `p`.
            let mut winding_outside = 0;
            for (c, curve) in curves.iter().enumerate() {
                let (min, max) = boxes[c];
                if subgraph_of_curve[c] >= index
                    || p[0] < min[0]
                    || p[0] > max[0]
                    || p[1] < min[1]
                    || p[1] > max[1]
                {
                    continue;
                }
                winding_outside += curve.delta * winding(p, &curve.points);
            }
            if stabbed != winding_outside {
                return false;
            }
        }
    }
    true
}
