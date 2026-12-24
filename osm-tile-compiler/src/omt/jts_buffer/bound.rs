//! The area bound behind `buffer_union_unbuffer`'s early out.

use geo_types::{MultiPolygon, Polygon};

use super::Point;
use super::noding::Curve;
use super::offset::add_polygon;

/// How much less than the buffer distance the result is sure to stay inside
/// the buffered union: rounding to the grid moves a vertex by up to 0.71, and
/// the input simplification a curve by 0.01 of the distance.
const SLACK: f64 = 0.8;

/// Rows per buffer distance.
const STEPS: f64 = 5.0;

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
fn eroded_hull_area(mut points: Vec<Point>, amount: f64) -> f64 {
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
    let mut a = hull[hull.len() - 1];
    for &b in &hull {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = (dx * dx + dy * dy).sqrt();
        let (nx, ny) = (-dy / length, dx / length);
        let side = |c: Point| (c[0] - a[0]) * nx + (c[1] - a[1]) * ny - amount;
        next.clear();
        let mut p = polygon[polygon.len() - 1];
        let mut sp = side(p);
        for &q in &polygon {
            let sq = side(q);
            if (sp >= 0.0) != (sq >= 0.0) {
                let t = sp / (sp - sq);
                next.push([p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])]);
            }
            if sq >= 0.0 {
                next.push(q);
            }
            (p, sp) = (q, sq);
        }
        std::mem::swap(&mut polygon, &mut next);
        if polygon.len() < 3 {
            return 0.0;
        }
        a = b;
    }
    let mut twice = 0.0;
    for j in 0..polygon.len() {
        let (p, q) = (polygon[j], polygon[(j + 1) % polygon.len()]);
        twice += p[0] * q[1] - q[0] * p[1];
    }
    twice.abs() / 2.0
}

/// Curve crossings one member may have on a row, separate intervals a row's
/// members may leave, and rows; beyond any of them there is no bound.
const CROSSINGS: usize = 16;
const SPANS: usize = 8;
const MAX_ROWS: usize = 256;
/// Rows within the eroding disc's radius, at most.
const REACH: usize = 8;

/// Up to [`SPANS`] separate intervals of a row, ascending.
#[derive(Clone, Copy)]
struct Spans {
    count: usize,
    spans: [(f64, f64); SPANS],
}

impl Spans {
    const NONE: Spans = Spans {
        count: 0,
        spans: [(0.0, 0.0); SPANS],
    };

    fn as_slice(&self) -> &[(f64, f64)] {
        &self.spans[..self.count]
    }

    /// Adds an interval, joining it with those it meets.
    fn add(&mut self, mut low: f64, mut high: f64) -> Option<()> {
        if self.count == 0 {
            self.count = 1;
            self.spans[0] = (low, high);
            return Some(());
        }
        let (mut kept, mut at) = (0, 0);
        for i in 0..self.count {
            let span = self.spans[i];
            if span.1 >= low && span.0 <= high {
                low = low.min(span.0);
                high = high.max(span.1);
                continue;
            }
            self.spans[kept] = span;
            kept += 1;
            if span.1 < low {
                at = kept;
            }
        }
        if kept == SPANS {
            return None;
        }
        self.spans.copy_within(at..kept, at + 1);
        self.spans[at] = (low, high);
        self.count = kept + 1;
        Some(())
    }

    /// Sets this to what of `strip` lies in one of `row`'s intervals, each
    /// shortened by `by` at both ends.
    fn set_fitting(&mut self, strip: &Spans, row: &Spans, by: f64) -> Option<()> {
        self.count = 0;
        for &(from, to) in row.as_slice() {
            let (from, to) = (from + by, to - by);
            for &(low, high) in strip.as_slice() {
                let (low, high) = (low.max(from), high.min(to));
                if low <= high {
                    *self.spans.get_mut(self.count)? = (low, high);
                    self.count += 1;
                }
            }
        }
        Some(())
    }
}

/// Working memory of [`eroded_rows_area`], kept between calls.
struct Scratch {
    crossings: Vec<[(f64, i64); CROSSINGS]>,
    crossing_count: Vec<usize>,
    rows: Vec<Spans>,
    /// The outermost ends of each row, and of what fits each strip.
    lows: Vec<f64>,
    highs: Vec<f64>,
    strip_lows: Vec<f64>,
    strip_highs: Vec<f64>,
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch {
        crossings: vec![[(0.0, 0); CROSSINGS]; MAX_ROWS],
        crossing_count: vec![0; MAX_ROWS],
        rows: vec![Spans::NONE; MAX_ROWS],
        lows: Vec::new(),
        highs: Vec::new(),
        strip_lows: Vec::new(),
        strip_highs: Vec::new(),
    });
}

/// The bound of [`eroded_hull_area`] from lines across the buffered members,
/// closer than the hull for clusters that aren't convex: a street of houses,
/// an L. `members` are the members' offset curves and `amount` is as there.
///
/// Every point of the result has its disc of radius `amount` inside the
/// union of the buffered members, so on any line the disc's chord fits in one
/// of the intervals the union leaves on that line. The lines run along `axis`
/// (0 for x), `step` apart. Between two neighbouring lines, a point must fit
/// the chords of every line within `amount` of the whole strip, taken at the
/// strip's farther edge. The strip counts from the first interval left to the
/// last: a point in a hole has its polygon on both sides of it, so the bound
/// covers the area inside each exterior.
///
/// Stops once the bound is `enough` or less. Infinite where the curves are
/// too many or too large to tell.
fn eroded_rows_area(
    members: &[Vec<Curve>],
    amount: f64,
    step: f64,
    axis: usize,
    enough: f64,
) -> f64 {
    SCRATCH
        .with(|scratch| {
            rows_area(
                &mut scratch.borrow_mut(),
                members,
                amount,
                step,
                axis,
                enough,
            )
        })
        .unwrap_or(f64::INFINITY)
}

fn rows_area(
    scratch: &mut Scratch,
    members: &[Vec<Curve>],
    amount: f64,
    step: f64,
    axis: usize,
    enough: f64,
) -> Option<f64> {
    let Scratch {
        crossings,
        crossing_count,
        rows,
        lows,
        highs,
        strip_lows,
        strip_highs,
    } = scratch;
    let across = 1 - axis;
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in members.iter().flatten().flat_map(|c| &c.points) {
        low = low.min(p[across]);
        high = high.max(p[across]);
    }
    let first = low + step / 2.0;
    let count = (high - first) / step + 1.0;
    if count.is_nan() || count >= MAX_ROWS as f64 {
        return None;
    }
    let count = count as usize;
    for row in &mut rows[..count] {
        row.count = 0;
    }
    crossing_count[..count].fill(0);
    // The first row at or after an ordinate that is at least `low`.
    let row_from = |v: f64| {
        let row = (v - first) / step;
        let whole = row as usize;
        whole + usize::from(whole as f64 * step + first < v)
    };
    for member in members {
        let (mut start, mut end) = (count, 0);
        for curve in member {
            // Crossing the curve from its right to its left adds its delta.
            let delta = if axis == 0 { curve.delta } else { -curve.delta };
            for pair in curve.points.windows(2) {
                let upwards = pair[0][across] < pair[1][across];
                let (a, b, delta) = if upwards {
                    (pair[0], pair[1], -delta)
                } else {
                    (pair[1], pair[0], delta)
                };
                let (from, to) = (row_from(a[across]), row_from(b[across]).min(count));
                if from >= to {
                    continue;
                }
                start = start.min(from);
                end = end.max(to);
                let slope = (b[axis] - a[axis]) / (b[across] - a[across]);
                let base = a[axis] + (first - a[across]) * slope;
                for row in from..to {
                    let x = base + row as f64 * step * slope;
                    let list = &mut crossings[row];
                    let mut at = crossing_count[row];
                    if at == CROSSINGS {
                        return None;
                    }
                    while at > 0 && list[at - 1].0 > x {
                        list[at] = list[at - 1];
                        at -= 1;
                    }
                    list[at] = (x, delta);
                    crossing_count[row] += 1;
                }
            }
        }
        for row in start..end {
            let n = std::mem::take(&mut crossing_count[row]);
            let list = &crossings[row][..n];
            // In at one end and out at the other, as on most rows.
            if let [(from, 1), (to, -1)] = *list {
                rows[row].add(from, to)?;
                continue;
            }
            let (mut depth, mut entered) = (0, 0.0);
            for &(x, delta) in list {
                let inside = depth >= 1;
                depth += delta;
                if inside && depth < 1 {
                    rows[row].add(entered, x)?;
                } else if !inside && depth >= 1 {
                    entered = x;
                }
            }
        }
    }
    let reach = (amount / step) as usize;
    if reach == 0 || reach > REACH {
        return None;
    }
    let mut half_chord = [0.0; REACH + 1];
    for (j, half) in half_chord.iter_mut().enumerate().take(reach + 1) {
        let distance = j as f64 * step;
        *half = (amount * amount - distance * distance).max(0.0).sqrt();
    }
    // The strips between rows k and k + 1, for every k with rows as far as
    // the disc reaches; past the first and last row there is nothing. First
    // from each row's outermost ends, as if it had one interval.
    let strip_count = (count + 1).saturating_sub(2 * reach);
    let ends =
        |span: Option<&(f64, f64)>| span.copied().unwrap_or((f64::INFINITY, f64::NEG_INFINITY));
    lows.clear();
    highs.clear();
    for row in &rows[..count] {
        lows.push(ends(row.as_slice().first()).0);
        highs.push(ends(row.as_slice().last()).1);
    }
    strip_lows.clear();
    strip_lows.resize(strip_count, f64::NEG_INFINITY);
    strip_highs.clear();
    strip_highs.resize(strip_count, f64::INFINITY);
    for (j, half) in half_chord.iter().enumerate().take(reach + 1).skip(1) {
        // Strip k is `strip_lows[k + 1 - reach]`.
        for offset in [reach - j, reach - 1 + j] {
            for (strip, row) in strip_lows.iter_mut().zip(&lows[offset..]) {
                let low = row + half;
                *strip = if low > *strip { low } else { *strip };
            }
            for (strip, row) in strip_highs.iter_mut().zip(&highs[offset..]) {
                let high = row - half;
                *strip = if high < *strip { high } else { *strip };
            }
        }
    }
    let mut width = 0.0;
    for (low, high) in strip_lows.iter().zip(strip_highs.iter()) {
        width += if high > low { high - low } else { 0.0 };
    }
    if width * step <= enough {
        return Some(width * step);
    }
    // Then the strips with gaps on their rows as they are.
    let (mut strip, mut fitting) = (Spans::NONE, Spans::NONE);
    for (first, (low, high)) in strip_lows.iter().zip(strip_highs.iter()).enumerate() {
        let near = &rows[first..first + 2 * reach];
        if high <= low || near.iter().all(|row| row.count == 1) {
            continue;
        }
        strip.count = 1;
        strip.spans[0] = (*low, *high);
        // The nearest lines first: they leave the least.
        for j in 1..=reach {
            fitting.set_fitting(&strip, &near[reach - j], half_chord[j])?;
            strip.set_fitting(&fitting, &near[reach - 1 + j], half_chord[j])?;
        }
        let left = match strip.as_slice() {
            [] => 0.0,
            [(from, _), ..] => strip.spans[strip.count - 1].1 - from,
        };
        width -= (high - low) - left;
        if width * step <= enough {
            break;
        }
    }
    Some(width * step)
}

/// Whether nothing the dissolve of `cluster` gives can cover more than
/// `area`, so that a filter keeping only larger exteriors drops all of it.
/// Found from the members' offset curves in plain floating point, for a
/// fraction of the cost of buffering and uniting them; `false` where the
/// bounds can't tell.
pub(in crate::omt) fn certainly_below(
    cluster: &[MultiPolygon<f64>],
    distance: f64,
    area: f64,
) -> bool {
    // The result covers the members, near enough: where those are larger
    // together (they rarely overlap), no bound can be below.
    let members_area: f64 = cluster
        .iter()
        .flat_map(|member| &member.0)
        .map(exterior_area)
        .sum();
    if members_area > area {
        return false;
    }
    let curves = plain_curves(cluster, distance);
    let amount = distance - SLACK;
    let points = curves
        .iter()
        .flatten()
        .flat_map(|curve| curve.points.iter().copied())
        .collect::<Vec<_>>();
    if points.iter().flatten().any(|v| !v.is_finite()) {
        return false;
    }
    // A box around the hull settles most clusters of two or three houses:
    // upright, or along a member's longest side, which its neighbours tend to
    // share.
    let box_area = |[ux, uy]: Point| {
        let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for p in &points {
            let q = [p[0] * ux + p[1] * uy, p[1] * ux - p[0] * uy];
            for axis in 0..2 {
                min[axis] = if q[axis] < min[axis] {
                    q[axis]
                } else {
                    min[axis]
                };
                max[axis] = if q[axis] > max[axis] {
                    q[axis]
                } else {
                    max[axis]
                };
            }
        }
        let side = |axis: usize| (max[axis] - min[axis] - 2.0 * amount).max(0.0);
        side(0) * side(1)
    };
    if box_area([1.0, 0.0]) <= area || box_area(longest_side(cluster)) <= area {
        return true;
    }
    let hull = eroded_hull_area(points, amount);
    if hull <= area {
        return true;
    }
    // The rows are worth their time only where they stand a chance.
    if hull + members_area > 2.1 * area {
        return false;
    }
    let step = distance / STEPS;
    let along_x = eroded_rows_area(&curves, amount, step, 0, area);
    along_x <= area
        || (along_x <= 1.25 * area && eroded_rows_area(&curves, amount, step, 1, area) <= area)
}

/// The offset curves of each member, within rounding of the ones it is
/// buffered from, or around them.
fn plain_curves(cluster: &[MultiPolygon<f64>], distance: f64) -> Vec<Vec<Curve>> {
    let member_curves = |member: &MultiPolygon<f64>| {
        let mut curves = Vec::with_capacity(member.0.len());
        for polygon in &member.0 {
            if let Some(outline) = convex_outline(polygon, distance) {
                curves.push(outline);
            } else {
                add_polygon::<false>(polygon, distance, None, &mut curves);
            }
        }
        curves
    };
    cluster.iter().map(member_curves).collect()
}

/// The bounds [`certainly_below`] may compare with the area, as close as they
/// get: from the hull, and from rows along x and along y.
#[cfg(test)]
pub(in crate::omt) fn area_bounds(cluster: &[MultiPolygon<f64>], distance: f64) -> [f64; 3] {
    let curves = plain_curves(cluster, distance);
    let points = curves.iter().flatten();
    let points = points.flat_map(|curve| curve.points.iter().copied());
    let amount = distance - SLACK;
    let rows = |axis| eroded_rows_area(&curves, amount, distance / STEPS, axis, 0.0);
    [eroded_hull_area(points.collect(), amount), rows(0), rows(1)]
}

fn exterior_area(polygon: &Polygon<f64>) -> f64 {
    let points = &polygon.exterior().0;
    let Some(origin) = points.first() else {
        return 0.0;
    };
    let twice: f64 = points
        .windows(2)
        .map(|e| {
            (e[0].x - origin.x) * (e[1].y - origin.y) - (e[1].x - origin.x) * (e[0].y - origin.y)
        })
        .sum();
    twice.abs() / 2.0
}

/// The direction of the longest exterior edge of the first member.
fn longest_side(cluster: &[MultiPolygon<f64>]) -> Point {
    let (mut longest, mut direction) = (0.0, [1.0, 0.0]);
    let edges = cluster[0].0.iter().flat_map(|p| p.exterior().0.windows(2));
    for edge in edges {
        let (dx, dy) = (edge[1].x - edge[0].x, edge[1].y - edge[0].y);
        let square = dx * dx + dy * dy;
        if square > longest {
            (longest, direction) = (square, [dx, dy]);
        }
    }
    if longest > 0.0 {
        direction.map(|v| v / longest.sqrt())
    } else {
        [1.0, 0.0]
    }
}

/// The outline of a convex polygon buffered by `distance`, as `add_polygon`
/// gives it but for rounding, and for corners so flat that JTS puts one point
/// within the mitre's tip. `None` for polygons that aren't convex or have a
/// hole or a corner sharper than the mitre limit.
fn convex_outline(polygon: &Polygon<f64>, distance: f64) -> Option<Curve> {
    let ring = &polygon.exterior().0;
    let n = ring.len().checked_sub(1)?;
    if n < 3 || !polygon.interiors().is_empty() {
        return None;
    }
    // Each edge's unit vector.
    let unit = |i: usize| {
        let (dx, dy) = (ring[i + 1].x - ring[i].x, ring[i + 1].y - ring[i].y);
        let length = (dx * dx + dy * dy).sqrt();
        [dx / length, dy / length]
    };
    let mut points = Vec::with_capacity(n + 1);
    let mut before = unit(n - 1);
    let mut turns = 0;
    let first = {
        let next = unit(0);
        before[0] * next[1] - before[1] * next[0]
    };
    // Outwards is on the right of a counter-clockwise ring.
    let outwards = if first > 0.0 { distance } else { -distance };
    for (i, corner) in ring[..n].iter().enumerate() {
        let next = unit(i);
        let cross = before[0] * next[1] - before[1] * next[0];
        let dot = before[0] * next[0] + before[1] * next[1];
        // The tip is within the limit where 2 / (1 + dot) <= MITRE_LIMIT^2.
        // Not `<`: a NaN from an empty edge is refused too.
        if !(cross * outwards > 1e-9 && dot > -0.9) {
            return None;
        }
        // Edges turning one way pass the direction of +x once per turn.
        turns += usize::from(before[1] * outwards < 0.0 && next[1] * outwards >= 0.0);
        let reach = outwards / (1.0 + dot);
        points.push([
            corner.x + (before[1] + next[1]) * reach,
            corner.y - (before[0] + next[0]) * reach,
        ]);
        before = next;
    }
    // Once around, or it crosses itself.
    if turns != 1 {
        return None;
    }
    points.push(points[0]);
    Some(Curve {
        points,
        delta: if outwards > 0.0 { 1 } else { -1 },
    })
}

#[cfg(test)]
mod tests {
    use super::super::{buffer_union_unbuffer, offset_curves};
    use super::*;
    use geo_types::{Coord, LineString};

    /// A rectangle of `w` by `h` about its middle, turned by `angle`.
    fn house(x: f64, y: f64, w: f64, h: f64, angle: f64) -> Polygon<f64> {
        let (sin, cos) = angle.sin_cos();
        let corners = [(-w, -h), (w, -h), (w, h), (-w, h), (-w, -h)];
        let ring = corners.map(|(u, v)| Coord {
            x: (x + (u * cos - v * sin) / 2.0).round(),
            y: (y + (u * sin + v * cos) / 2.0).round(),
        });
        Polygon::new(LineString::new(ring.to_vec()), vec![])
    }

    fn ell(x: f64, y: f64, size: f64) -> Polygon<f64> {
        let corners = [
            (0.0, 0.0),
            (3.0, 0.0),
            (3.0, 1.0),
            (1.0, 1.0),
            (1.0, 3.0),
            (0.0, 3.0),
            (0.0, 0.0),
        ];
        let ring = corners.map(|(u, v)| Coord {
            x: x + u * size,
            y: y + v * size,
        });
        Polygon::new(LineString::new(ring.to_vec()), vec![])
    }

    #[test]
    fn no_dissolved_exterior_is_above_the_bounds() {
        let mut state = 3u64;
        let mut next = |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below) as f64
        };
        let (mut skipped, mut kept) = (0, 0);
        for _ in 0..1500 {
            // Houses along a turned street, one of them an L.
            let count = 2 + next(5) as usize;
            let angle = next(63) / 10.0;
            let mut at = [100.0, 100.0];
            let mut cluster = vec![MultiPolygon(vec![ell(100.0, 100.0, 3.0 + next(5))])];
            for _ in 1..count {
                let (w, h) = (6.0 + next(22), 6.0 + next(22));
                at[0] += (w + next(8)) * angle.cos();
                at[1] += (w + next(8)) * angle.sin();
                cluster.push(MultiPolygon(vec![house(at[0], at[1], w, h, angle)]));
            }
            let merged = buffer_union_unbuffer(&cluster, 8.0, 0.0).unwrap();
            let largest = merged.0.iter().map(exterior_area).fold(0.0, f64::max);
            for bound in area_bounds(&cluster, 8.0) {
                assert!(largest <= bound, "{largest} above {bound}: {cluster:?}");
            }
            if certainly_below(&cluster, 8.0, 1024.0) {
                assert!(largest <= 1024.0, "{largest}: {cluster:?}");
                skipped += 1;
            } else {
                kept += usize::from(largest > 1024.0);
            }
        }
        assert!(skipped > 100 && kept > 100, "{skipped} {kept}");
    }

    #[test]
    fn convex_outline_matches_the_offset_curve() {
        for step in 0..63 {
            let polygon = house(50.0, 60.0, 30.0, 17.0, f64::from(step) / 10.0);
            for reversed in [false, true] {
                let mut ring = polygon.exterior().0.clone();
                if reversed {
                    ring.reverse();
                }
                let polygon = Polygon::new(LineString::new(ring), vec![]);
                let outline = convex_outline(&polygon, 8.0).unwrap();
                let curves = offset_curves(&MultiPolygon(vec![polygon]), 8.0);
                let [curve] = curves.as_slice() else {
                    panic!("one curve expected: {}", curves.len());
                };
                // The same corners, whichever comes first; the exact curve
                // runs the way JTS does.
                for p in &outline.points {
                    let near = |q: &Point| (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-6;
                    assert!(curve.points.iter().any(near), "{p:?} {:?}", curve.points);
                }
                assert_eq!(outline.points.len(), curve.points.len());
                assert_eq!(
                    super::super::signed_area(&outline.points) > 0.0,
                    outline.delta > 0
                );
                assert_eq!(
                    super::super::signed_area(&curve.points) > 0.0,
                    curve.delta > 0
                );
            }
        }
        // A corner turned inwards, a needle and a ring that winds twice.
        assert!(convex_outline(&ell(0.0, 0.0, 5.0), 8.0).is_none());
        let ring = |points: Vec<(f64, f64)>| Polygon::new(LineString::from(points), vec![]);
        let needle = ring(vec![(0.0, 0.0), (90.0, 0.0), (0.0, 5.0)]);
        assert!(convex_outline(&needle, 8.0).is_none());
        let twice = |i: i32| {
            let angle = f64::from(i) * 0.8 * std::f64::consts::PI;
            (100.0 * angle.cos(), 100.0 * angle.sin())
        };
        let star = ring((0..5).map(twice).collect());
        assert!(convex_outline(&star, 8.0).is_none());
    }
}
