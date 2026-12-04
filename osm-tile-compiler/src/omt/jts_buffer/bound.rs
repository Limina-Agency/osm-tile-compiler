//! The area bound behind `buffer_union_unbuffer`'s early out.

use super::Point;

/// An upper bound on the area of anything the unbuffered union of the
/// buffered members can cover, from `points`, which must include every
/// vertex of their offset curves (or of the buffered members): the area of
/// the convex hull of the points, eroded by `amount`. The buffered members
/// lie within that hull, since their edges are pieces of the offset curves
/// split where the curves cross. The negative mitre buffer of a region lies
/// within its erosion by a disc (a mitre or bevel join removes more than a
/// round one), and the erosion of a region lies within the erosion of its
/// convex hull. `amount` is the buffer distance less the slack for rounding
/// to the grid (0.71) and for the input simplification (0.01 of the
/// distance).
pub(super) fn eroded_hull_area(mut points: Vec<Point>, amount: f64) -> f64 {
    if points.len() < 3
        || points
            .iter()
            .any(|p| !p[0].is_finite() || !p[1].is_finite())
    {
        return f64::INFINITY;
    }
    points.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    points.dedup();
    let cross = |o: Point, a: Point, b: Point| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    // Andrew's monotone chain: counter-clockwise, without collinear points.
    let mut hull = Vec::<Point>::with_capacity(points.len() + 1);
    for reverse in [false, true] {
        let start = hull.len();
        for i in 0..points.len() {
            let p = points[if reverse { points.len() - 1 - i } else { i }];
            while hull.len() >= start + 2
                && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    if hull.len() < 3 {
        return 0.0;
    }
    let mut polygon = hull.clone();
    let mut next = Vec::with_capacity(polygon.len() + 2);
    for i in 0..hull.len() {
        let (a, b) = (hull[i], hull[(i + 1) % hull.len()]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx.hypot(dy);
        let side = |c: Point| ((c[0] - a[0]) * -dy + (c[1] - a[1]) * dx) / length - amount;
        next.clear();
        for j in 0..polygon.len() {
            let (p, q) = (polygon[j], polygon[(j + 1) % polygon.len()]);
            let (sp, sq) = (side(p), side(q));
            if sp >= 0.0 {
                next.push(p);
            }
            if (sp >= 0.0) != (sq >= 0.0) {
                let t = sp / (sp - sq);
                next.push([p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])]);
            }
        }
        std::mem::swap(&mut polygon, &mut next);
        if polygon.len() < 3 {
            return 0.0;
        }
    }
    let mut twice = 0.0;
    for j in 0..polygon.len() {
        let (p, q) = (polygon[j], polygon[(j + 1) % polygon.len()]);
        twice += p[0] * q[1] - q[0] * p[1];
    }
    twice.abs() / 2.0
}
