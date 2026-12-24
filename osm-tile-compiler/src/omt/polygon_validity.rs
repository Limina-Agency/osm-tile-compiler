//! geo's polygon validation, with fast paths that skip its quadratic ring scan
//! and graph-based `relate`. Rings that touch at points are followed through
//! each touch by exact orientations; only a few degenerate inputs are left to
//! geo.
use geo::{
    BoundingRect, Intersects, Line, Rect, Relate, Validation,
    algorithm::coordinate_position::coord_pos_relative_to_ring,
    algorithm::kernels::{Kernel, Orientation, RobustKernel},
    algorithm::line_intersection::{LineIntersection, line_intersection},
    algorithm::winding_order::{Winding, WindingOrder},
    algorithm::{coordinate_position::CoordPos, dimensions::Dimensions},
};
use geo_types::{Coord, LineString, MultiPolygon, Polygon};

use crate::tile_geometry::TilePoint;

/// Same result as geo's `MultiPolygon::is_valid`.
pub(super) fn is_valid(polygons: &MultiPolygon<f64>) -> bool {
    multi_polygon_valid(polygons)
}

/// Same result as geo's `MultiPolygon::is_valid`: every polygon is valid and no
/// two polygons overlap or share a boundary line. geo relates every pair; only
/// pairs whose bounding rects intersect (touching included) can fail.
fn multi_polygon_valid(polygons: &MultiPolygon<f64>) -> bool {
    if !polygons.0.iter().all(polygon_valid) {
        return false;
    }
    let rects = polygons
        .0
        .iter()
        .map(|polygon| polygon.bounding_rect())
        .collect::<Vec<_>>();
    for (i, a) in rects.iter().enumerate() {
        let Some(a) = a else { continue };
        for (j, b) in rects.iter().enumerate().skip(i + 1) {
            let Some(b) = b else { continue };
            if a.max().x < b.min().x
                || b.max().x < a.min().x
                || a.max().y < b.min().y
                || b.max().y < a.min().y
            {
                continue;
            }
            if polygons_conflict(&polygons.0[i], &polygons.0[j], *a, *b) {
                return false;
            }
        }
    }
    true
}

/// Whether two valid polygons, whose bounding rects meet, overlap or share a
/// boundary line: the `relate` test of geo's `MultiPolygon::is_valid`.
fn polygons_conflict(
    p: &Polygon<f64>,
    q: &Polygon<f64>,
    p_rect: Rect<f64>,
    q_rect: Rect<f64>,
) -> bool {
    polygons_conflict_fast(p, q, p_rect, q_rect).unwrap_or_else(|| {
        let matrix = p.relate(q);
        matrix.get(CoordPos::Inside, CoordPos::Inside) == Dimensions::TwoDimensional
            || matrix.get(CoordPos::OnBoundary, CoordPos::OnBoundary) == Dimensions::OneDimensional
    })
}

/// `polygons_conflict` without geo's graph: rings of different polygons that
/// cross or share a stretch of boundary make the polygons overlap or touch on
/// a line, and when no ring meets another the polygons overlap exactly when
/// one lies in the other (see `holed_polygon_valid`). Where rings only touch at
/// points, the polygons overlap when they do right beside a touch, or when a
/// ring that touches nothing lies in the other polygon: otherwise no boundary
/// enters the other's area. `None` leaves the pair to geo: more than two rings
/// at one point, and zero-area rings.
fn polygons_conflict_fast(
    p: &Polygon<f64>,
    q: &Polygon<f64>,
    p_rect: Rect<f64>,
    q_rect: Rect<f64>,
) -> Option<bool> {
    let mut rings = non_empty_rings(p);
    let split = rings.len();
    rings.extend(non_empty_rings(q));
    if rings.iter().any(|ring| all_collinear(ring)) {
        return None;
    }
    // Only segments within both bounding rects can meet the other polygon.
    let window = (
        p_rect.min().x.max(q_rect.min().x),
        p_rect.min().y.max(q_rect.min().y),
        p_rect.max().x.min(q_rect.max().x),
        p_rect.max().y.min(q_rect.max().y),
    );
    let touches = match sweep_rings(&rings, Some(split), Some(window)) {
        Sweep::Invalid => return Some(true),
        Sweep::Unclear => return None,
        Sweep::Clear(touches) => touches,
    };
    if !touches.is_empty() {
        if touches.windows(2).any(|pair| pair[0].at == pair[1].at) {
            return None;
        }
        let mut touching = vec![false; rings.len()];
        for touch in &touches {
            let Some((q_in_p, p_in_q)) = touch.sides(&rings)? else {
                return Some(true);
            };
            // A hole's area is outside its ring.
            let (p_ring, q_ring) = (touch.first as usize, touch.second as usize);
            if q_in_p == (p_ring == 0) || p_in_q == (q_ring == split) {
                return Some(true);
            }
            touching[p_ring] = true;
            touching[q_ring] = true;
        }
        let area_holds = |polygon: &[&LineString<f64>], point: Coord<f64>| {
            coord_pos_relative_to_ring(point, polygon[0]) == CoordPos::Inside
                && polygon[1..]
                    .iter()
                    .all(|hole| coord_pos_relative_to_ring(point, hole) == CoordPos::Outside)
        };
        let (p_rings, q_rings) = rings.split_at(split);
        let enters = |rings: &[&LineString<f64>], touching: &[bool], other| {
            rings
                .iter()
                .zip(touching)
                .any(|(ring, touching)| !touching && area_holds(other, ring.0[0]))
        };
        return Some(
            enters(p_rings, &touching[..split], q_rings)
                || enters(q_rings, &touching[split..], p_rings),
        );
    }
    // `inner` has a point (its first) in the area of `outer`.
    let nested = |outer: &Polygon<f64>,
                  outer_rect: Rect<f64>,
                  inner: &Polygon<f64>,
                  inner_rect: Rect<f64>| {
        let point = inner.exterior().0[0];
        outer_rect.min().x <= inner_rect.min().x
            && outer_rect.min().y <= inner_rect.min().y
            && inner_rect.max().x <= outer_rect.max().x
            && inner_rect.max().y <= outer_rect.max().y
            && coord_pos_relative_to_ring(point, outer.exterior()) == CoordPos::Inside
            && !outer
                .interiors()
                .iter()
                .any(|hole| coord_pos_relative_to_ring(point, hole) != CoordPos::Outside)
    };
    Some(nested(p, p_rect, q, q_rect) || nested(q, q_rect, p, p_rect))
}

/// Same result as geo's `Polygon::is_valid`. Hole-free polygons skip geo's
/// quadratic ring self-intersection scan; polygons with holes skip geo's graph
/// based `relate` (see `holed_polygon_valid`).
pub(super) fn polygon_valid(polygon: &Polygon<f64>) -> bool {
    if !polygon.interiors().is_empty() {
        return holed_polygon_valid(polygon).unwrap_or_else(|| polygon.is_valid());
    }
    shell_valid(&polygon.exterior().0)
}

/// `polygon_valid` of a polygon without holes whose exterior is `ring`, which
/// must already be closed as `Polygon::new` closes it.
pub(super) fn shell_valid(ring: &[Coord<f64>]) -> bool {
    ring.is_empty() || ring_points_valid(ring) && !ring_points_self_intersect(ring)
}

/// The longest ring `grid_ring_valid` decides, in segments. Comparing every
/// pair of so few is faster than sorting them for a sweep.
const GRID_RING_SEGMENTS: usize = 256;

/// [`shell_valid`] of a ring on the tile grid, whose tests are exact in
/// integers; most rings of a tile are a building of a few corners. `None` for
/// one that is not closed, repeats a point in a row, has more than
/// `GRID_RING_SEGMENTS` or reaches past the coordinates an `i16` holds.
pub(super) fn grid_ring_valid(ring: &[TilePoint]) -> Option<bool> {
    const REACH: std::ops::RangeInclusive<i32> = i16::MIN as i32..=i16::MAX as i32;
    let n = ring.len().checked_sub(1)?;
    if !(3..=GRID_RING_SEGMENTS).contains(&n)
        || ring[0] != ring[n]
        || !ring
            .iter()
            .all(|p| REACH.contains(&p.x) && REACH.contains(&p.y))
    {
        return None;
    }
    let (mut left, mut right, mut rises) = (false, false, 0);
    let mut before = grid_step(ring[n - 1], ring[n]);
    for pair in ring.windows(2) {
        let after = grid_step(pair[0], pair[1]);
        if after == (0, 0) {
            return None;
        }
        let turn = before.0 * after.1 - before.1 * after.0;
        if turn == 0 && before.0 * after.0 + before.1 * after.1 < 0 {
            // The ring turns back on itself.
            return Some(false);
        }
        left |= turn > 0;
        right |= turn < 0;
        rises += usize::from(before.1 <= 0 && after.1 > 0);
        before = after;
    }
    // A ring that never turns the other way and goes around once is convex.
    if left != right && rises == 1 {
        return Some(true);
    }
    // Neighbours meet only at the point they share, so what is left are the
    // other pairs, which must not meet at all.
    if n > SMALL_RING_SEGMENTS {
        return Some(others_apart(ring));
    }
    let mut boxes = [[0; 4]; SMALL_RING_SEGMENTS];
    for (b, pair) in boxes.iter_mut().zip(ring.windows(2)) {
        let (p, q) = (pair[0], pair[1]);
        *b = [p.x.min(q.x), p.x.max(q.x), p.y.min(q.y), p.y.max(q.y)];
    }
    for i in 0..n {
        let [a_min_x, a_max_x, a_min_y, a_max_y] = boxes[i];
        // The last segment is a neighbour of the first.
        let others = boxes.get(i + 2..n - usize::from(i == 0));
        for (j, other) in (i + 2..).zip(others.unwrap_or_default()) {
            let [b_min_x, b_max_x, b_min_y, b_max_y] = *other;
            // Segments whose boxes meet do too, unless one is beside the
            // other's line.
            if (b_min_x <= a_max_x)
                & (a_min_x <= b_max_x)
                & (b_min_y <= a_max_y)
                & (a_min_y <= b_max_y)
                && !beside(ring, i, j)
                && !beside(ring, j, i)
            {
                return Some(false);
            }
        }
    }
    Some(true)
}

/// Whether both ends of segment `j` of a ring `grid_ring_valid` takes are on
/// one side of the line through segment `i`.
fn beside(ring: &[TilePoint], i: usize, j: usize) -> bool {
    let along = grid_step(ring[i], ring[i + 1]);
    let side = |p: TilePoint| {
        let to = grid_step(ring[i], p);
        (along.0 * to.1 - along.1 * to.0).signum()
    };
    side(ring[j]) * side(ring[j + 1]) > 0
}

fn grid_step(a: TilePoint, b: TilePoint) -> (i64, i64) {
    (i64::from(b.x - a.x), i64::from(b.y - a.y))
}

/// How many boxes `others_apart` compares at once.
const BOX_LANES: usize = 16;

/// Whether no two segments of a closed ring meet, neighbours aside; for more
/// segments than are quickly compared one by one.
fn others_apart(ring: &[TilePoint]) -> bool {
    const ROOM: usize = GRID_RING_SEGMENTS + BOX_LANES;
    let n = ring.len() - 1;
    // The segments' boxes, and past them boxes that meet none. A coordinate
    // fits, as `grid_ring_valid` checked.
    let (mut min_x, mut max_x) = ([i16::MAX; ROOM], [i16::MIN; ROOM]);
    let (mut min_y, mut max_y) = ([i16::MAX; ROOM], [i16::MIN; ROOM]);
    for (i, pair) in ring.windows(2).enumerate() {
        let (p, q) = (pair[0], pair[1]);
        (min_x[i], max_x[i]) = (p.x.min(q.x) as i16, p.x.max(q.x) as i16);
        (min_y[i], max_y[i]) = (p.y.min(q.y) as i16, p.y.max(q.y) as i16);
    }
    for i in 0..n {
        let (a_min_x, a_max_x, a_min_y, a_max_y) = (min_x[i], max_x[i], min_y[i], max_y[i]);
        // The last segment is a neighbour of the first.
        let end = n - usize::from(i == 0);
        for first in (i + 2..end).step_by(BOX_LANES) {
            // Without branches, so that it compiles to vector instructions.
            let lanes = |bounds: &[i16; ROOM]| -> [i16; BOX_LANES] {
                std::array::from_fn(|lane| bounds[first + lane])
            };
            let (b_min_x, b_max_x) = (lanes(&min_x), lanes(&max_x));
            let (b_min_y, b_max_y) = (lanes(&min_y), lanes(&max_y));
            let mut meets = [false; BOX_LANES];
            for lane in 0..BOX_LANES {
                meets[lane] = (b_min_x[lane] <= a_max_x)
                    & (a_min_x <= b_max_x[lane])
                    & (b_min_y[lane] <= a_max_y)
                    & (a_min_y <= b_max_y[lane]);
            }
            if meets == [false; BOX_LANES] {
                continue;
            }
            // Segments whose boxes meet do too, unless one is beside the
            // other's line.
            for (j, _) in (first..end).zip(meets).filter(|(_, meets)| *meets) {
                if !beside(ring, i, j) && !beside(ring, j, i) {
                    return false;
                }
            }
        }
    }
    true
}

/// geo's per-ring checks other than self-intersection: at least four distinct
/// points (consecutive repeats removed) and finite coordinates.
fn ring_valid(ring: &LineString<f64>) -> bool {
    ring_points_valid(&ring.0)
}

fn ring_points_valid(ring: &[Coord<f64>]) -> bool {
    let distinct = 1 + ring.windows(2).filter(|w| w[0] != w[1]).count();
    distinct >= 4 && ring.iter().all(|c| c.x.is_finite() && c.y.is_finite())
}

/// geo validates a polygon with holes by checking every non-empty ring, then
/// relating the shell to each hole (the hole must be contained, and the rings
/// may share no line) and each pair of holes (no shared area, no shared line).
/// Two rings that cross, or share a stretch of boundary, are invalid whatever
/// else holds. Otherwise a hole is contained exactly when one of its vertices
/// is inside the shell, and two holes share area exactly when one contains the
/// other; where two rings touch, that is told from how they pass the touch. A
/// ring whose vertices are all collinear (zero area) doubles back on itself,
/// which the sweep finds as a self-intersection. Last, the interior must be
/// connected: touches may not link rings into a cycle, where several rings at
/// one point count once. `None` leaves the polygon to geo: a ring with a
/// segment of no length at a touch.
fn holed_polygon_valid(polygon: &Polygon<f64>) -> Option<bool> {
    let shell = polygon.exterior();
    if shell.0.is_empty() {
        return Some(true);
    }
    let rings = non_empty_rings(polygon);
    if !rings.iter().all(|ring| ring_valid(ring)) {
        return Some(false);
    }
    let touches = match sweep_rings(&rings, None, None) {
        Sweep::Invalid => return Some(false),
        Sweep::Unclear => return None,
        Sweep::Clear(touches) => touches,
    };
    // The pairs of rings a touch has decided.
    let mut decided = Vec::with_capacity(touches.len());
    for touch in &touches {
        let Some((second_in_first, first_in_second)) = touch.sides(&rings)? else {
            return Some(false);
        };
        let valid = if touch.first == 0 {
            second_in_first
        } else {
            !second_in_first && !first_in_second
        };
        if !valid {
            return Some(false);
        }
        decided.push((touch.first as usize, touch.second as usize));
    }
    if touches_close_a_cycle(&touches, rings.len()) {
        return Some(false);
    }
    decided.sort_unstable();
    let apart = |a: usize, b: usize| decided.binary_search(&(a, b)).is_err();
    let bounds = rings
        .iter()
        .map(|ring| {
            ring.0.iter().fold(
                (
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ),
                |b, c| (b.0.min(c.x), b.1.min(c.y), b.2.max(c.x), b.3.max(c.y)),
            )
        })
        .collect::<Vec<_>>();
    let within = |inner: usize, outer: usize| {
        let (a, b) = (bounds[inner], bounds[outer]);
        b.0 <= a.0
            && b.1 <= a.1
            && a.2 <= b.2
            && a.3 <= b.3
            && coord_pos_relative_to_ring(rings[inner].0[0], rings[outer]) == CoordPos::Inside
    };
    for hole in 1..rings.len() {
        if apart(0, hole) && !within(hole, 0) {
            return Some(false);
        }
        for other in hole + 1..rings.len() {
            if apart(hole, other) && (within(other, hole) || within(hole, other)) {
                return Some(false);
            }
        }
    }
    Some(true)
}

/// Whether touches, sorted by point, link rings that others already link.
fn touches_close_a_cycle(touches: &[Touch], rings: usize) -> bool {
    let mut linked = (0..rings).collect::<Vec<_>>();
    let root = |linked: &[usize], mut ring: usize| {
        while linked[ring] != ring {
            ring = linked[ring];
        }
        ring
    };
    let mut here = Vec::new();
    for at in touches.chunk_by(|a, b| a.at == b.at) {
        here.clear();
        here.extend(
            at.iter()
                .flat_map(|t| [t.first as usize, t.second as usize]),
        );
        here.sort_unstable();
        here.dedup();
        for pair in here.windows(2) {
            let (a, b) = (root(&linked, pair[0]), root(&linked, pair[1]));
            if a == b {
                return true;
            }
            linked[b] = a;
        }
    }
    false
}

/// The shell followed by the holes that have points.
fn non_empty_rings(polygon: &Polygon<f64>) -> Vec<&LineString<f64>> {
    std::iter::once(polygon.exterior())
        .chain(polygon.interiors().iter().filter(|r| !r.0.is_empty()))
        .collect()
}

fn all_collinear(ring: &LineString<f64>) -> bool {
    let first = ring.0[0];
    let Some(&second) = ring.0.iter().find(|c| **c != first) else {
        return true;
    };
    ring.0
        .iter()
        .all(|&c| RobustKernel::orient2d(first, second, c) == Orientation::Collinear)
}

/// geo's `linestring_has_self_intersection`: two segments of the ring meet
/// other than as neighbours touching only at their shared point (see
/// `ring_segments_meet`). A pair of segments whose bounding boxes are disjoint
/// cannot intersect (the kernel is exact, so an intersection implies a shared
/// point), so only pairs whose boxes overlap are tested, found by sweeping
/// segments sorted by minimum x.
#[cfg(test)]
fn ring_self_intersects(ring: &LineString<f64>) -> bool {
    ring_points_self_intersect(&ring.0)
}

/// Rings of at most this many segments are checked pair by pair: the same
/// pairs pass the box test, without sorting or allocating.
const SMALL_RING_SEGMENTS: usize = 32;

/// Whether two segments of one ring meet in a way geo counts as a
/// self-intersection: anywhere but at a point they share as neighbours, so
/// neighbours that overlap (a spike, or a ring that doubles back) count.
/// Symmetric in `a` and `b`.
#[inline]
fn ring_segments_meet(a: &Line<f64>, b: &Line<f64>) -> bool {
    let other = if a.end == b.start {
        b.end
    } else if a.start == b.end {
        b.start
    } else {
        return a.intersects(b);
    };
    // Segments that share an end and turn there meet only at that end (and
    // geo's intersection copies it exactly). Only collinear ones can overlap,
    // and they do when both leave that end on the same side.
    if RobustKernel::orient2d(a.start, a.end, other) != Orientation::Collinear {
        return false;
    }
    let (shared, far) = if a.end == b.start {
        (a.end, a.start)
    } else {
        (a.start, a.end)
    };
    if far == shared || other == shared {
        // A segment of no length.
        return match line_intersection(*a, *b) {
            None => false,
            Some(LineIntersection::SinglePoint { intersection, .. }) => intersection != shared,
            Some(LineIntersection::Collinear { intersection }) => {
                intersection.start != intersection.end || intersection.start != shared
            }
        };
    }
    if far.x != shared.x {
        (far.x > shared.x) == (other.x > shared.x)
    } else {
        (far.y > shared.y) == (other.y > shared.y)
    }
}

/// An integer that orders as `f64::total_cmp` orders `v`.
pub(super) fn total_order(v: f64) -> u64 {
    let bits = v.to_bits() as i64;
    (bits ^ ((((bits >> 63) as u64) >> 1) as i64)) as u64 ^ (1 << 63)
}

/// The sweep order of box `index` with the least x of `v`, equal ones by index,
/// which its low half gives back. One integer sorts without branches.
pub(super) fn sweep_order(v: f64, index: u32) -> u128 {
    u128::from(total_order(v)) << 32 | u128::from(index)
}

/// The bounding box of a segment: minimum and maximum x, minimum and maximum y.
fn segment_box(line: &Line<f64>) -> [f64; 4] {
    [
        line.start.x.min(line.end.x),
        line.start.x.max(line.end.x),
        line.start.y.min(line.end.y),
        line.start.y.max(line.end.y),
    ]
}

/// Calls `visit` with every pair of boxes that meet, touching included, until
/// it returns false. The boxes are swept by minimum x; which of two with the
/// same one comes first makes no difference to the pairs.
fn box_pairs(boxes: &[[f64; 4]], mut visit: impl FnMut(usize, usize) -> bool) {
    let mut order = (0u32..)
        .zip(boxes)
        .map(|(i, b)| sweep_order(b[0], i))
        .collect::<Vec<_>>();
    order.sort_unstable();
    let sorted = order
        .iter()
        .map(|&k| boxes[k as u32 as usize])
        .collect::<Vec<_>>();
    for (i, a) in sorted.iter().enumerate() {
        for (b, &other) in sorted[i + 1..].iter().zip(&order[i + 1..]) {
            if b[0] > a[1] {
                break;
            }
            if b[2] <= a[3]
                && a[2] <= b[3]
                && !visit(order[i] as u32 as usize, other as u32 as usize)
            {
                return;
            }
        }
    }
}

fn ring_points_self_intersect(ring: &[Coord<f64>]) -> bool {
    if ring.len() <= SMALL_RING_SEGMENTS + 1 {
        // The sweep below tests exactly the pairs whose closed boxes overlap.
        let mut boxes = [[0.0; 4]; SMALL_RING_SEGMENTS];
        let mut lines = [Line::new(Coord::zero(), Coord::zero()); SMALL_RING_SEGMENTS];
        let segments = ring.len().saturating_sub(1);
        for (i, w) in ring.windows(2).enumerate() {
            let line = Line::new(w[0], w[1]);
            lines[i] = line;
            boxes[i] = segment_box(&line);
        }
        for i in 0..segments {
            let [a_min_x, a_max_x, a_min_y, a_max_y] = boxes[i];
            for j in i + 1..segments {
                let [b_min_x, b_max_x, b_min_y, b_max_y] = boxes[j];
                if (b_min_x <= a_max_x)
                    & (a_min_x <= b_max_x)
                    & (b_min_y <= a_max_y)
                    & (a_min_y <= b_max_y)
                    && ring_segments_meet(&lines[i], &lines[j])
                {
                    return true;
                }
            }
        }
        return false;
    }
    let line = |i: usize| Line::new(ring[i], ring[i + 1]);
    let boxes = (0..ring.len() - 1)
        .map(|i| segment_box(&line(i)))
        .collect::<Vec<_>>();
    let mut meet = false;
    box_pairs(&boxes, |i, j| {
        meet = ring_segments_meet(&line(i), &line(j));
        !meet
    });
    meet
}

enum Sweep {
    /// No rejection found; the points where two rings touch, in order.
    Clear(Vec<Touch>),
    /// geo rejects: a ring has a self-intersection by geo's definition, or two
    /// rings cross or share a stretch of boundary (which makes two polygons
    /// overlap or touch on a line).
    Invalid,
    /// No rejection found, but a segment of no length touches another ring.
    Unclear,
}

/// A point that two rings share where neither of the segments there crosses or
/// overlaps the other: a vertex of at least one of them.
struct Touch {
    at: Coord<f64>,
    /// The rings, the lower one first, and a segment of each at the point.
    first: u32,
    second: u32,
    first_segment: u32,
    second_segment: u32,
}

impl Touch {
    /// Whether the second ring lies inside the first right beside the touch,
    /// and the first inside the second. `Some(None)` where they cross there,
    /// `None` where a segment of no length hides how a ring goes on.
    fn sides(&self, rings: &[&LineString<f64>]) -> Option<Option<(bool, bool)>> {
        let (first, second) = (rings[self.first as usize], rings[self.second as usize]);
        let a = self.neighbours(first, self.first_segment as usize)?;
        let b = self.neighbours(second, self.second_segment as usize)?;
        let on_left = |ring: [Coord<f64>; 2], point| on_left(ring[0], self.at, ring[1], point);
        let (b_left, a_left) = (on_left(a, b[0]), on_left(b, a[0]));
        if b_left != on_left(a, b[1]) || a_left != on_left(b, a[1]) {
            return Some(None);
        }
        let left_is_inside =
            |ring: &LineString<f64>| ring.winding_order() == Some(WindingOrder::CounterClockwise);
        Some(Some((
            b_left == left_is_inside(first),
            a_left == left_is_inside(second),
        )))
    }

    /// The points before and after the touch on a ring whose `segment` holds
    /// it.
    fn neighbours(&self, ring: &LineString<f64>, segment: usize) -> Option<[Coord<f64>; 2]> {
        let points = &ring.0;
        let last = points.len() - 1;
        let (mut before, mut after) = (points[segment], points[segment + 1]);
        if before == self.at {
            before = points[if segment == 0 { last - 1 } else { segment - 1 }];
        } else if after == self.at {
            after = points[if segment + 1 == last { 1 } else { segment + 2 }];
        }
        (before != self.at && after != self.at).then_some([before, after])
    }
}

/// Whether `point`, seen from `at`, lies on the left of a path that comes from
/// `before` to `at` and goes on to `after`. It is on neither of the two.
fn on_left(before: Coord<f64>, at: Coord<f64>, after: Coord<f64>, point: Coord<f64>) -> bool {
    let left = |a, b, c| RobustKernel::orient2d(a, b, c) == Orientation::CounterClockwise;
    let (of_first, of_second) = (left(before, at, point), left(at, after, point));
    match RobustKernel::orient2d(before, at, after) {
        Orientation::CounterClockwise => of_first && of_second,
        Orientation::Clockwise => of_first || of_second,
        // Straight on: before, at and after are on one line, or `at` is
        // inside the segment between them.
        Orientation::Collinear => left(before, after, point),
    }
}

/// `ring_self_intersects` for each of several rings, which also tests segments
/// of different rings for crossing, overlap and touching, by the same sweep.
/// (Kept apart from the single-ring function, which is hot and about 10%
/// slower with the extra bookkeeping.)
///
/// With `split`, `rings` are the rings of two polygons (the first `split` belong
/// to the first), and only pairs from different polygons are tested; segments
/// outside `window` (min x, min y, max x, max y) are ignored.
fn sweep_rings(
    rings: &[&LineString<f64>],
    split: Option<usize>,
    window: Option<(f64, f64, f64, f64)>,
) -> Sweep {
    let count = rings.iter().map(|r| r.0.len()).sum();
    let mut segments = Vec::with_capacity(count);
    let mut boxes = Vec::with_capacity(count);
    for (ring, points) in rings.iter().enumerate() {
        for (index, line) in points.lines().enumerate() {
            let b = segment_box(&line);
            if window.is_none_or(|w| b[1] >= w.0 && b[3] >= w.1 && b[0] <= w.2 && b[2] <= w.3) {
                segments.push((line, ring as u32, index as u32));
                boxes.push(b);
            }
        }
    }
    let mut touches = Vec::<Touch>::new();
    let mut unclear = false;
    let mut invalid = false;
    box_pairs(&boxes, |i, j| {
        let ((a, a_ring, a_index), (b, b_ring, b_index)) = (&segments[i], &segments[j]);
        if split.is_some_and(|k| (*a_ring < k as u32) == (*b_ring < k as u32)) {
            return true;
        }
        if a_ring == b_ring {
            invalid = ring_segments_meet(a, b);
        } else if a.intersects(b) {
            // Distinct endpoints on opposite sides of each other's line:
            // the rings cross. Collinear segments sharing more than one
            // point: the boundaries overlap in a line. Either way geo's
            // relation of the rings fails (a hole leaves its shell or
            // another hole, or the boundaries meet on a line).
            let side = |l: &Line<f64>, p| RobustKernel::orient2d(l.start, l.end, p);
            let (a1, a2) = (side(b, a.start), side(b, a.end));
            let (b1, b2) = (side(a, b.start), side(a, b.end));
            let crossing = a1 != Orientation::Collinear
                && a2 != Orientation::Collinear
                && b1 != Orientation::Collinear
                && b2 != Orientation::Collinear
                && a1 != a2
                && b1 != b2;
            let (p, q) = (boxes[i], boxes[j]);
            let overlap = a.start != a.end
                && b.start != b.end
                && b1 == Orientation::Collinear
                && b2 == Orientation::Collinear
                && if p[0] < p[1] {
                    p[0].max(q[0]) < p[1].min(q[1])
                } else {
                    p[2].max(q[2]) < p[3].min(q[3])
                };
            invalid = crossing || overlap;
            if a.start == a.end || b.start == b.end {
                unclear = true;
            } else if !invalid {
                let straight = |side| side == Orientation::Collinear;
                let at = if straight(a1) && straight(a2) {
                    // On one line, end to end.
                    if a.start == b.start || a.start == b.end {
                        a.start
                    } else {
                        a.end
                    }
                } else if straight(a1) {
                    a.start
                } else if straight(a2) {
                    a.end
                } else if straight(b1) {
                    b.start
                } else {
                    b.end
                };
                let ((first, first_segment), (second, second_segment)) = if a_ring < b_ring {
                    ((*a_ring, *a_index), (*b_ring, *b_index))
                } else {
                    ((*b_ring, *b_index), (*a_ring, *a_index))
                };
                touches.push(Touch {
                    // Without negative zeros, so that equal points sort together.
                    at: at + Coord::zero(),
                    first,
                    second,
                    first_segment,
                    second_segment,
                });
            }
        }
        !invalid
    });
    if invalid {
        return Sweep::Invalid;
    }
    if unclear {
        return Sweep::Unclear;
    }
    // Up to four pairs of segments meet at a vertex of both rings.
    touches.sort_unstable_by(|a, b| {
        (a.at.x.total_cmp(&b.at.x))
            .then(a.at.y.total_cmp(&b.at.y))
            .then((a.first, a.second).cmp(&(b.first, b.second)))
    });
    touches.dedup_by(|a, b| a.at == b.at && (a.first, a.second) == (b.first, b.second));
    Sweep::Clear(touches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::LineString;
    use std::collections::BTreeMap;
    fn ring(p: &[(f64, f64)]) -> LineString<f64> {
        LineString::from(p.to_vec())
    }
    fn square(x: f64, y: f64, size: f64) -> Polygon<f64> {
        Polygon::new(
            ring(&[
                (x, y),
                (x + size, y),
                (x + size, y + size),
                (x, y + size),
                (x, y),
            ]),
            vec![],
        )
    }
    fn assert_matches_geo(polygons: Vec<Polygon<f64>>) {
        for polygon in &polygons {
            assert_eq!(polygon_valid(polygon), polygon.is_valid(), "{polygon:?}");
        }
        let multi = MultiPolygon(polygons);
        assert_eq!(multi_polygon_valid(&multi), multi.is_valid(), "{multi:?}");
    }
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }
    #[test]
    fn polygon_valid_matches_geo_on_fixtures() {
        let fixtures = [
            vec![(0., 0.), (1., 1.)],
            vec![(0., 0.), (1., 1.), (0., 1.)],
            // Bow tie, spike, repeated points, duplicated vertex, collinear.
            vec![(0., 0.), (4., 0.), (0., 2.), (4., 2.), (0., 0.)],
            vec![
                (0., 0.),
                (4., 0.),
                (4., 4.),
                (2., 4.),
                (2., 6.),
                (2., 4.),
                (0., 4.),
                (0., 0.),
            ],
            vec![
                (0., 0.),
                (0., 0.),
                (4., 0.),
                (4., 0.),
                (4., 4.),
                (0., 4.),
                (0., 0.),
            ],
            vec![(0., 0.), (4., 0.), (4., 4.), (4., 0.), (0., 0.)],
            vec![(0., 0.), (4., 0.), (4., 4.), (0., 4.), (4., 0.), (0., 0.)],
            vec![(0., 0.), (2., 0.), (4., 0.), (4., 4.), (0., 4.), (0., 0.)],
            vec![(0., 0.), (4., 0.), (2., 0.), (2., 3.), (0., 0.)],
            vec![(0., 0.), (f64::NAN, 0.), (4., 4.), (0., 4.), (0., 0.)],
            vec![(0., 0.), (f64::INFINITY, 0.), (4., 4.), (0., 4.), (0., 0.)],
        ];
        for points in fixtures {
            assert_matches_geo(vec![Polygon::new(ring(&points), vec![])]);
        }
    }
    #[test]
    fn polygon_valid_matches_geo_on_random_grid_rings() {
        let mut rng = Lcg(99);
        // (grid size, coordinate scale, maximum extra points); the 0.1 scale
        // gives inexact floats and near-collinear triples.
        for (grid, scale, extra) in [(5, 1., 8), (12, 1., 14), (30, 0.1, 20), (4, 0.3, 6)] {
            let (mut valid, mut invalid) = (0, 0);
            for _ in 0..20000 {
                let count = 3 + rng.next(extra) as usize;
                let mut points = (0..count)
                    .map(|_| (rng.next(grid) as f64 * scale, rng.next(grid) as f64 * scale))
                    .collect::<Vec<_>>();
                if rng.next(4) != 0 {
                    points.push(points[0]);
                }
                let polygon = Polygon::new(ring(&points), vec![]);
                let expected = polygon.is_valid();
                assert_eq!(polygon_valid(&polygon), expected, "{polygon:?}");
                if expected {
                    valid += 1;
                } else {
                    invalid += 1;
                }
            }
            assert!(
                valid > 100 && invalid > 100,
                "{valid} valid, {invalid} invalid"
            );
        }
    }
    #[test]
    fn grid_ring_valid_matches_shell_valid() {
        let mut rng = Lcg(23);
        let (mut valid, mut invalid, mut convex, mut long) = (0, 0, 0, 0);
        for round in 0..100_000 {
            // Small grids make touching, collinear and folded rings; on the
            // large ones short rings are mostly simple.
            let grid = [3, 5, 9, 40, 5000][round % 5];
            let count = 3 + rng.next([3, 6, 12, 32, 280][round % 7 % 5]) as usize;
            let mut ring = Vec::<TilePoint>::new();
            for _ in 0..count {
                let coordinate = |rng: &mut Lcg| rng.next(grid) as i32 - 64;
                ring.push(TilePoint::new(coordinate(&mut rng), coordinate(&mut rng)));
            }
            if round % 3 == 0 {
                // Around a centre: simple, and often convex.
                let centre = f64::from(grid as i32) / 2.0 - 64.1;
                ring.sort_by(|a, b| {
                    let angle =
                        |p: &TilePoint| (f64::from(p.y) - centre).atan2(f64::from(p.x) - centre);
                    angle(a).total_cmp(&angle(b))
                });
            }
            ring.dedup();
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            let Some(actual) = grid_ring_valid(&ring) else {
                assert!(ring.len() < 4 || ring.len() > GRID_RING_SEGMENTS + 1);
                continue;
            };
            let floats = ring
                .iter()
                .map(|p| Coord {
                    x: f64::from(p.x),
                    y: f64::from(p.y),
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, shell_valid(&floats), "{ring:?}");
            convex += usize::from(actual && ring.len() <= 5);
            long += usize::from(actual && ring.len() > SMALL_RING_SEGMENTS + 1);
            valid += usize::from(actual);
            invalid += usize::from(!actual);
        }
        assert!(
            valid > 10_000 && invalid > 10_000 && convex > 1_000 && long > 500,
            "{valid} valid, {invalid} invalid, {convex} convex, {long} long"
        );
    }
    /// A random ring of 3..=`extra` + 2 points on a `grid` x `grid` lattice of
    /// spacing `scale`, inside the box `lo..hi`. Shapes: axis-aligned rectangle,
    /// star-shaped (simple), or free (may self-cross); sometimes with a repeated
    /// vertex, a collinear midpoint or no closing point.
    fn random_ring(
        rng: &mut Lcg,
        scale: f64,
        (lo, hi, extra, free): (u64, u64, u64, bool),
    ) -> LineString<f64> {
        let pick = |rng: &mut Lcg| (lo + rng.next(hi - lo + 1)) as f64 * scale;
        let mut points = match if free { rng.next(4) } else { rng.next(2) } {
            0 => {
                let (x0, y0, x1, y1) = (pick(rng), pick(rng), pick(rng), pick(rng));
                vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            }
            1 => {
                // Star-shaped around a centre, vertices sorted by angle.
                let (cx, cy) = (pick(rng), pick(rng));
                let mut pts = (0..3 + rng.next(extra) as usize)
                    .map(|_| (pick(rng), pick(rng)))
                    .collect::<Vec<_>>();
                pts.sort_by(|a, b| {
                    (a.1 - cy)
                        .atan2(a.0 - cx)
                        .total_cmp(&(b.1 - cy).atan2(b.0 - cx))
                });
                pts
            }
            _ => (0..3 + rng.next(extra) as usize)
                .map(|_| (pick(rng), pick(rng)))
                .collect(),
        };
        if rng.next(10) == 0 {
            let i = rng.next(points.len() as u64) as usize;
            points.insert(i, points[i]);
        }
        if rng.next(10) == 0 {
            let i = rng.next(points.len() as u64) as usize;
            let (a, b) = (points[i], points[(i + 1) % points.len()]);
            points.insert(i + 1, ((a.0 + b.0) / 2., (a.1 + b.1) / 2.));
        }
        if rng.next(4) != 0 {
            points.push(points[0]);
        }
        ring(&points)
    }
    /// A `random_ring` that, unless `free`, is usually a valid ring on its own.
    fn tidy_ring(rng: &mut Lcg, scale: f64, args: (u64, u64, u64, bool)) -> LineString<f64> {
        loop {
            let ring = random_ring(rng, scale, args);
            if args.3 || rng.next(12) == 0 || (ring_valid(&ring) && !ring_self_intersects(&ring)) {
                return ring;
            }
        }
    }
    fn random_holed_polygon(rng: &mut Lcg, grid: u64, scale: f64) -> Polygon<f64> {
        let polygon = random_holed_polygon_base(rng, grid, scale);
        if rng.next(5) != 0 || polygon.interiors().is_empty() {
            return polygon;
        }
        // Add a rectangle nested in or around one of the holes (or just beside
        // it), so holes share area, touch or stay apart.
        let (shell, mut holes) = polygon.into_inner();
        let hole = &holes[rng.next(holes.len() as u64) as usize];
        let (mut lo, mut hi) = (
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NEG_INFINITY),
        );
        for c in hole.0.iter().filter(|c| c.x.is_finite() && c.y.is_finite()) {
            lo = (lo.0.min(c.x), lo.1.min(c.y));
            hi = (hi.0.max(c.x), hi.1.max(c.y));
        }
        let d = scale * (rng.next(3) as f64 - 1.);
        let (a, b) = (lo.0 + d, lo.1 + d);
        let (c, e) = (hi.0 - d, hi.1 - d);
        holes.push(ring(&[(a, b), (c, b), (c, e), (a, e), (a, b)]));
        Polygon::new(shell, holes)
    }
    fn random_holed_polygon_base(rng: &mut Lcg, grid: u64, scale: f64) -> Polygon<f64> {
        // Two thirds of the polygons use only rectangles and star-shaped rings,
        // which are mostly valid; the rest also use free (self-crossing) rings.
        let free = rng.next(3) == 0;
        if rng.next(3) == 0 {
            // Holes in separate cells of the shell (adjacent cells share lattice
            // lines, so holes still touch each other and the shell sometimes).
            let cells = 1 + rng.next(3);
            let size = grid / cells;
            let holes = (0..cells)
                .map(|i| {
                    let hole = tidy_ring(rng, scale, (0, size, 4, free));
                    let (dx, dy) = (i * size, rng.next(grid - size + 1));
                    let shift = |c: &geo_types::Coord<f64>| geo_types::Coord {
                        x: c.x + dx as f64 * scale,
                        y: c.y + dy as f64 * scale,
                    };
                    LineString::new(hole.0.iter().map(shift).collect())
                })
                .collect();
            return Polygon::new(
                ring(&[
                    (0., 0.),
                    (grid as f64 * scale, 0.),
                    (grid as f64 * scale, grid as f64 * scale),
                    (0., grid as f64 * scale),
                    (0., 0.),
                ]),
                holes,
            );
        }
        let shell = if rng.next(2) == 0 {
            ring(&[
                (0., 0.),
                (grid as f64 * scale, 0.),
                (grid as f64 * scale, grid as f64 * scale),
                (0., grid as f64 * scale),
                (0., 0.),
            ])
        } else {
            tidy_ring(rng, scale, (0, grid, 6, free))
        };
        let holes = (0..1 + rng.next(4))
            .map(|_| {
                // Mostly holes in a sub-box so they sit inside the shell.
                let (lo, hi) = match rng.next(6) {
                    0 => (0, grid),
                    1 => (grid / 3, grid),
                    _ => (grid / 4, grid - grid / 4),
                };
                if rng.next(40) == 0 {
                    ring(&[])
                } else {
                    tidy_ring(rng, scale, (lo, hi, 4, free))
                }
            })
            .collect();
        Polygon::new(shell, holes)
    }
    #[test]
    fn holed_polygon_valid_matches_geo_on_random_polygons() {
        let mut rng = Lcg(2024);
        let mut reasons = BTreeMap::<String, usize>::new();
        // (grid, scale): the 0.1 and 0.3 scales give inexact floats.
        // The offset moves the lattice away from the origin, where scaled and
        // offset coordinates are not exactly representable.
        for (grid, scale, offset) in [
            (6, 1., 0.),
            (10, 1., 0.),
            (24, 0.1, 0.),
            (8, 0.3, 0.),
            (40, 1., 0.),
            (12, 0.1, 123456.7),
            (9, 1. / 3., -77.7),
        ] {
            let (mut valid, mut invalid, mut decided_valid, mut decided_invalid) = (0, 0, 0, 0);
            for _ in 0..30000 {
                let polygon = random_holed_polygon(&mut rng, grid, scale);
                let shift = |ring: &LineString<f64>| {
                    LineString::new(
                        ring.0
                            .iter()
                            .map(|c| geo_types::Coord {
                                x: c.x + offset,
                                y: c.y - offset,
                            })
                            .collect(),
                    )
                };
                let polygon = Polygon::new(
                    shift(polygon.exterior()),
                    polygon.interiors().iter().map(shift).collect(),
                );
                let expected = polygon.is_valid();
                assert_eq!(polygon_valid(&polygon), expected, "{polygon:?}");
                let decided = holed_polygon_valid(&polygon);
                assert!(decided.is_none_or(|d| d == expected), "{polygon:?}");
                match (expected, decided.is_some()) {
                    (true, false) => valid += 1,
                    (false, false) => invalid += 1,
                    (true, true) => {
                        valid += 1;
                        decided_valid += 1;
                    }
                    (false, true) => {
                        invalid += 1;
                        decided_invalid += 1;
                        let reason = format!("{:?}", polygon.validation_errors()[0]);
                        *reasons
                            .entry(reason.split('(').next().unwrap().to_string())
                            .or_default() += 1;
                    }
                }
            }
            eprintln!(
                "grid {grid} scale {scale} offset {offset}: {valid} valid ({decided_valid} decided), \
                 {invalid} invalid ({decided_invalid} decided)"
            );
            assert!(
                decided_valid > 300 && decided_invalid > 300 && valid > 1000 && invalid > 1000,
                "grid {grid} offset {offset}"
            );
        }
        eprintln!("decided invalid by first geo error: {reasons:?}");
        for reason in [
            "InteriorRingNotContainedInExteriorRing",
            "IntersectingRingsOnAnArea",
            "SelfIntersection",
            "TooFewPointsInRing",
        ] {
            assert!(reasons.get(reason).is_some_and(|&n| n > 100), "{reason}");
        }
    }
    #[test]
    fn holed_polygon_valid_matches_geo_on_large_float_stars() {
        let mut rng = Lcg(77);
        let star = |rng: &mut Lcg, cx: f64, cy: f64, radius: f64, n: usize| {
            let mut points = (0..n)
                .map(|i| {
                    let angle = (i as f64 + 0.5 * rng.next(100) as f64 / 100.) / n as f64
                        * std::f64::consts::TAU;
                    let r = radius * (0.7 + 0.3 * rng.next(1000) as f64 / 1000.);
                    (cx + r * angle.cos(), cy + r * angle.sin())
                })
                .collect::<Vec<_>>();
            points.push(points[0]);
            ring(&points)
        };
        let (mut valid, mut invalid, mut decided) = (0, 0, 0);
        for _ in 0..4000 {
            let n = 20 + rng.next(180) as usize;
            let shell = star(&mut rng, 0., 0., 10., n);
            let holes = (0..1 + rng.next(5))
                .map(|_| {
                    let (cx, cy) = (
                        rng.next(1000) as f64 / 100. - 5.,
                        rng.next(1000) as f64 / 100. - 5.,
                    );
                    let radius = 0.2 + rng.next(300) as f64 / 100.;
                    let n = 4 + rng.next(60) as usize;
                    star(&mut rng, cx, cy, radius, n)
                })
                .collect();
            let polygon = Polygon::new(shell, holes);
            let expected = polygon.is_valid();
            assert_eq!(polygon_valid(&polygon), expected, "{polygon:?}");
            decided += usize::from(holed_polygon_valid(&polygon).is_some());
            if expected {
                valid += 1;
            } else {
                invalid += 1;
            }
        }
        assert!(
            valid > 300 && invalid > 300 && decided > 1000,
            "{valid} {invalid} {decided}"
        );
    }
    #[test]
    fn holed_polygon_valid_matches_geo_on_constructed_cases() {
        let square_ring = |x: f64, y: f64, size: f64| {
            ring(&[
                (x, y),
                (x + size, y),
                (x + size, y + size),
                (x, y + size),
                (x, y),
            ])
        };
        let big = || square_ring(0., 0., 10.);
        let cases = vec![
            // Hole inside, outside, around, nested, touching, overlapping.
            vec![square_ring(2., 2., 3.)],
            vec![square_ring(20., 20., 3.)],
            vec![square_ring(-5., -5., 20.)],
            vec![square_ring(2., 2., 6.), square_ring(4., 4., 2.)],
            vec![square_ring(2., 2., 6.), square_ring(1., 1., 8.)],
            vec![square_ring(2., 2., 3.), square_ring(5., 2., 3.)],
            vec![square_ring(2., 2., 3.), square_ring(5., 5., 3.)],
            vec![square_ring(2., 2., 3.), square_ring(4., 4., 3.)],
            vec![square_ring(0., 2., 3.)],
            vec![square_ring(0., 0., 3.)],
            vec![square_ring(7., 7., 3.), square_ring(1., 1., 2.)],
            vec![square_ring(2., 2., 3.), square_ring(2., 2., 3.)],
            vec![ring(&[(2., 2.), (4., 2.), (6., 2.), (2., 2.)])],
            vec![ring(&[(2., 2.), (4., 4.), (6., 6.), (2., 2.)])],
            vec![ring(&[]), square_ring(2., 2., 3.)],
            vec![ring(&[(2., 2.), (3., 3.)])],
            vec![ring(&[
                (2., 2.),
                (f64::NAN, 3.),
                (5., 5.),
                (2., 5.),
                (2., 2.),
            ])],
        ];
        for holes in cases {
            let polygon = Polygon::new(big(), holes);
            assert_eq!(polygon_valid(&polygon), polygon.is_valid(), "{polygon:?}");
        }
        let polygon = Polygon::new(ring(&[]), vec![square_ring(2., 2., 3.)]);
        assert_eq!(polygon_valid(&polygon), polygon.is_valid());
        assert_eq!(holed_polygon_valid(&polygon), Some(true));
    }
    #[test]
    fn multi_polygon_matches_geo_on_constructed_cases() {
        let hole = ring(&[(2., 2.), (2., 8.), (8., 8.), (8., 2.), (2., 2.)]);
        let holed = Polygon::new(shell(), vec![hole]);
        let cases = vec![
            vec![],
            vec![square(0., 0., 10.)],
            // Disjoint, rects disjoint.
            vec![square(0., 0., 10.), square(20., 20., 5.)],
            // Rects disjoint on one axis only.
            vec![square(0., 0., 10.), square(20., 0., 10.)],
            // Corner touch (valid) and edge touch (touch on a line, invalid).
            vec![square(0., 0., 10.), square(10., 10., 5.)],
            vec![square(0., 0., 10.), square(10., 0., 10.)],
            vec![square(0., 0., 10.), square(10., 2., 5.)],
            // Overlapping and identical.
            vec![square(0., 0., 10.), square(5., 5., 10.)],
            vec![square(0., 0., 10.), square(0., 0., 10.)],
            // Nested without touching, and nested inside a hole.
            vec![square(0., 0., 10.), square(2., 2., 3.)],
            vec![holed.clone(), square(4., 4., 2.)],
            vec![holed.clone(), square(2., 2., 6.)],
            vec![holed.clone(), square(8., 8., 1.), square(20., 20., 1.)],
            // One invalid member.
            vec![
                square(0., 0., 1.),
                Polygon::new(
                    ring(&[(0., 0.), (4., 0.), (0., 2.), (4., 2.), (0., 0.)]),
                    vec![],
                ),
            ],
            vec![square(0., 0., 1.), Polygon::new(ring(&[]), vec![])],
        ];
        for case in cases {
            assert_matches_geo(case);
        }
    }
    /// A polygon (half of them with holes) that is geo-valid, apart from a few
    /// invalid ones, shifted by a whole number of lattice steps plus `offset`.
    fn random_member(rng: &mut Lcg, grid: u64, scale: f64, offset: f64) -> Polygon<f64> {
        let (dx, dy) = (
            rng.next(grid + 1) as f64 * scale,
            rng.next(grid + 1) as f64 * scale,
        );
        let shift = |ring: &LineString<f64>| {
            LineString::new(
                ring.0
                    .iter()
                    .map(|c| geo_types::Coord {
                        x: c.x + dx + offset,
                        y: c.y + dy - offset,
                    })
                    .collect(),
            )
        };
        loop {
            let base = if rng.next(2) == 0 {
                random_holed_polygon_base(rng, grid, scale)
            } else {
                Polygon::new(tidy_ring(rng, scale, (0, grid, 6, false)), vec![])
            };
            if rng.next(20) == 0 || base.is_valid() {
                return Polygon::new(
                    shift(base.exterior()),
                    base.interiors().iter().map(shift).collect(),
                );
            }
        }
    }
    #[test]
    fn polygons_conflict_matches_geo_relate() {
        let mut rng = Lcg(31337);
        let mut reasons = BTreeMap::<&str, usize>::new();
        for (grid, scale, offset) in [
            (6, 1., 0.),
            (10, 1., 0.),
            (20, 0.1, 0.),
            (8, 0.3, 0.),
            (12, 0.1, 123456.7),
            (9, 1. / 3., -77.7),
        ] {
            for _ in 0..25000 {
                let p = random_member(&mut rng, grid, scale, offset);
                let q = random_member(&mut rng, grid, scale, offset);
                if !polygon_valid(&p) || !polygon_valid(&q) {
                    continue;
                }
                let (Some(p_rect), Some(q_rect)) = (p.bounding_rect(), q.bounding_rect()) else {
                    continue;
                };
                if p_rect.max().x < q_rect.min().x
                    || q_rect.max().x < p_rect.min().x
                    || p_rect.max().y < q_rect.min().y
                    || q_rect.max().y < p_rect.min().y
                {
                    continue;
                }
                let matrix = p.relate(&q);
                let expected = matrix.get(CoordPos::Inside, CoordPos::Inside)
                    == Dimensions::TwoDimensional
                    || matrix.get(CoordPos::OnBoundary, CoordPos::OnBoundary)
                        == Dimensions::OneDimensional;
                assert_eq!(
                    polygons_conflict(&p, &q, p_rect, q_rect),
                    expected,
                    "{p:?} {q:?}"
                );
                let decided = polygons_conflict_fast(&p, &q, p_rect, q_rect);
                assert!(decided.is_none_or(|d| d == expected), "{p:?} {q:?}");
                *reasons
                    .entry(match (expected, decided.is_some()) {
                        (true, true) => "conflict decided",
                        (false, true) => "separate decided",
                        (true, false) => "conflict by geo",
                        (false, false) => "separate by geo",
                    })
                    .or_default() += 1;
            }
        }
        eprintln!("pairs: {reasons:?}");
        // Most touching pairs are decided too; the rest have three rings at a
        // point, or no area.
        assert!(
            reasons["conflict decided"] > 500 && reasons["separate decided"] > 500,
            "{reasons:?}"
        );
        assert!(
            (1..1000).contains(&reasons["separate by geo"]),
            "{reasons:?}"
        );
    }
    #[test]
    fn multi_polygon_matches_geo_on_random_valid_members() {
        let mut rng = Lcg(4242);
        let (mut valid, mut invalid) = (0, 0);
        for (grid, scale, offset) in [
            (6, 1., 0.),
            (10, 1., 0.),
            (20, 0.1, 0.),
            (9, 1. / 3., -77.7),
        ] {
            for _ in 0..8000 {
                let count = 2 + rng.next(3) as usize;
                let multi = MultiPolygon(
                    (0..count)
                        .map(|_| random_member(&mut rng, grid, scale, offset))
                        .collect(),
                );
                let expected = multi.is_valid();
                assert_eq!(multi_polygon_valid(&multi), expected, "{multi:?}");
                if expected {
                    valid += 1;
                } else {
                    invalid += 1;
                }
            }
        }
        assert!(valid > 500 && invalid > 500, "{valid} {invalid}");
    }
    #[test]
    fn multi_polygon_matches_geo_on_random_grid_squares() {
        let mut rng = Lcg(12345);
        for _ in 0..3000 {
            let count = 2 + rng.next(4) as usize;
            let polygons = (0..count)
                .map(|_| {
                    square(
                        rng.next(8) as f64,
                        rng.next(8) as f64,
                        1. + rng.next(4) as f64,
                    )
                })
                .collect();
            assert_matches_geo(polygons);
        }
    }
    fn shell() -> LineString<f64> {
        ring(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 0.)])
    }
    #[test]
    fn separate_shell_contacts_disconnect_interior() {
        let polygon = Polygon::new(
            shell(),
            vec![ring(&[(0., 5.), (5., 3.), (10., 5.), (5., 7.), (0., 5.)])],
        );
        assert!(!is_valid(&MultiPolygon(vec![polygon.clone()])));
        assert_matches_geo(vec![polygon]);
        let polygon = Polygon::new(
            shell(),
            vec![ring(&[(0., 2.), (2., 3.), (1., 4.), (0., 2.)])],
        );
        assert!(is_valid(&MultiPolygon(vec![polygon.clone()])));
        assert_matches_geo(vec![polygon]);
    }
    #[test]
    fn shared_contact_is_one_graph_node() {
        let polygon = Polygon::new(
            shell(),
            vec![
                ring(&[(5., 5.), (2., 4.), (2., 6.), (5., 5.)]),
                ring(&[(5., 5.), (6., 2.), (4., 2.), (5., 5.)]),
                ring(&[(5., 5.), (8., 6.), (8., 4.), (5., 5.)]),
            ],
        );
        assert!(is_valid(&MultiPolygon(vec![polygon.clone()])));
        assert_matches_geo(vec![polygon]);
    }
}
