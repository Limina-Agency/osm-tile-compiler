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
//! crossing that falls on a vertex, a star that does not alternate) is refused,
//! and the caller runs `node_at` with the nodes found here, then `build`.

use super::super::polygon_validity::sweep_order;
use super::graph::{edge_end_order, place_free_holes};
use super::noding::{Nodes, along, intersections, key};
use super::*;

struct Segment {
    a: Point,
    b: Point,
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
    pub(in crate::omt) static REASONS: std::cell::Cell<[usize; 8]> =
        const { std::cell::Cell::new([0; 8]) };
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
    /// The segments' boxes, `[min x, max x, min y, max y]`, in their order
    /// and in the sweep's.
    segment_boxes: Vec<[f64; 4]>,
    sweep_boxes: Vec<[f64; 4]>,
    near: Vec<u32>,
    first_segment: Vec<u32>,
    /// `sweep_order` of the segments.
    sweep: Vec<u128>,
    /// The nodes of the pairs that meet in any other way than a crossing.
    touches: Vec<(u32, Point)>,
    /// Whether every pair of segments has been looked at.
    swept: bool,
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
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::default();
}

/// The traced polygons, or else the nodes of the curves' segments, as
/// `node_float` would find them, if the search for them came to its end.
pub(super) fn trace(curves: &[Curve], mode: Mode) -> Result<MultiPolygon<f64>, Option<Nodes>> {
    trace_counted(curves, mode, false).ok_or_else(|| {
        SCRATCH.with_borrow(|scratch| {
            if !scratch.swept {
                return None;
            }
            let crossings = scratch.crossings.iter();
            let crossed = crossings.flat_map(|c| c.segments.map(|segment| (segment, c.point)));
            let nodes = scratch.touches.iter().copied().chain(crossed);
            let nodes = nodes.collect::<Vec<_>>();
            // They are not in the order `node_float` finds them, which only
            // tells between equal points with zeros of either sign.
            let negative_zero = |v: f64| v == 0.0 && v.is_sign_negative();
            if nodes
                .iter()
                .any(|(_, p)| p.iter().any(|&v| negative_zero(v)))
            {
                return None;
            }
            Some(Nodes::new(nodes))
        })
    })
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
    scratch.swept = false;
    if curves.is_empty() {
        return None;
    }
    let Scratch {
        segments,
        segment_boxes,
        sweep_boxes,
        near,
        first_segment,
        sweep,
        touches,
        swept,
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
    } = scratch;
    let total: usize = curves.iter().map(|c| c.points.len()).sum();
    if total > MAX_SEGMENTS {
        return None;
    }
    segments.clear();
    segment_boxes.clear();
    first_segment.clear();
    boxes.clear();
    touches.clear();
    for (c, curve) in curves.iter().enumerate() {
        let points = &curve.points;
        if points.len() < 4 || points.first() != points.last() || curve.delta.abs() != 1 {
            return refuse(0);
        }
        first_segment.push(segments.len() as u32);
        let (mut least, mut most) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        let n = points.len() - 1;
        let mut previous = points[n - 1];
        let (mut left_turns, mut right_turns, mut rises) = (0, 0, 0);
        let mut rising = points[0][1] > previous[1];
        for index in 0..n {
            let (a, b) = (points[index], points[index + 1]);
            // Neighbours share a vertex; only a fold back onto the previous
            // segment is more than that trivial intersection.
            match orientation(previous, a, b) {
                Orientation::CounterClockwise => left_turns += 1,
                Orientation::Clockwise => right_turns += 1,
                Orientation::Collinear => {
                    let found = intersections(previous, a, a, b);
                    if found.len() > 1 {
                        if apart_only {
                            return refuse(1);
                        }
                        let of = segments.len();
                        let before = if index == 0 { of + n - 1 } else { of - 1 };
                        for segment in [before, of] {
                            touches.extend(found.iter().map(|&p| (segment as u32, p)));
                        }
                    }
                }
            }
            rises += usize::from(!rising && b[1] > a[1]);
            rising = b[1] > a[1];
            previous = a;
            let min = [a[0].min(b[0]), a[1].min(b[1])];
            let max = [a[0].max(b[0]), a[1].max(b[1])];
            least = [least[0].min(min[0]), least[1].min(min[1])];
            most = [most[0].max(max[0]), most[1].max(max[1])];
            segment_boxes.push([min[0], max[0], min[1], max[1]]);
            segments.push(Segment {
                a,
                b,
                curve: c as u32,
                index: index as u32,
            });
        }
        boxes.push((least, most));
        // A curve that turns one way at every vertex and rises once is
        // convex, so nothing of it meets: most buffered members.
        if curves.len() == 1 && (left_turns == n || right_turns == n) && rises == 1 {
            return trace_apart(curves, mode, boxes);
        }
    }
    first_segment.push(segments.len() as u32);
    let (segments, first_segment, boxes) = (&*segments, &*first_segment, &*boxes);
    let segment_boxes = &*segment_boxes;
    crossings.clear();
    let mut touching = !touches.is_empty();
    // Every pair of segments whose boxes meet, the one `node_float` sorts
    // first as the first.
    let mut pair = |i: usize, j: usize, crossings: &mut Vec<Crossing>| -> Option<()> {
        let (s, t) = (&segments[i], &segments[j]);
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
            Meeting::Touching | Meeting::Degenerate if apart_only => refuse(2),
            // The rest of the pairs only for the nodes.
            Meeting::Touching | Meeting::Degenerate => {
                touching = true;
                let found = intersections(s.a, s.b, t.a, t.b);
                for segment in [i, j] {
                    touches.extend(found.iter().map(|&p| (segment as u32, p)));
                }
                Some(())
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
    // The segments of `boxes` that meet the box of the one before them, in
    // order: few do, so they are gathered without branching on each.
    let gather = |of: &[f64; 4], boxes: &[[f64; 4]], near: &mut Vec<u32>| {
        near.resize(near.len().max(boxes.len()), 0);
        let mut count = 0;
        for (j, other) in boxes.iter().enumerate() {
            near[count] = j as u32;
            count += usize::from(
                (of[1] >= other[0])
                    & (other[1] >= of[0])
                    & (of[3] >= other[2])
                    & (other[3] >= of[2]),
            );
        }
        count
    };
    const DIRECT_SEGMENTS: usize = 24;
    if segments.len() <= DIRECT_SEGMENTS {
        for (i, of) in segment_boxes.iter().enumerate() {
            let count = gather(of, &segment_boxes[i + 1..], near);
            for &offset in &near[..count] {
                let j = i + 1 + offset as usize;
                // A stable sort by the least x: ties stay in index order.
                if segment_boxes[j][0].total_cmp(&of[0]).is_lt() {
                    pair(j, i, crossings)?;
                } else {
                    pair(i, j, crossings)?;
                }
            }
        }
    } else {
        sweep.clear();
        sweep.extend(
            segment_boxes
                .iter()
                .zip(0..)
                .map(|(b, i)| sweep_order(b[0], i)),
        );
        sweep.sort_unstable();
        sweep_boxes.clear();
        sweep_boxes.extend(sweep.iter().map(|&k| segment_boxes[k as u32 as usize]));
        for (position, of) in sweep_boxes.iter().enumerate() {
            let rest = &sweep_boxes[position + 1..];
            let reach = rest.iter().position(|b| b[0] > of[1]).unwrap_or(rest.len());
            let count = gather(of, &rest[..reach], near);
            for &offset in &near[..count] {
                let j = sweep[position + 1 + offset as usize] as u32;
                pair(sweep[position] as u32 as usize, j as usize, crossings)?;
            }
        }
    }
    *swept = true;
    if touching {
        return refuse(3);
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
        let mut points = Vec::<Point>::with_capacity(32);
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
