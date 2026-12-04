//! `CascadedPolygonUnion`'s STR-tree and binary unions, and
//! `SnapIfNeededOverlayOp`'s overlay and snap overlay.

use geo_types::{Coord, LineString, MultiPolygon, Polygon};

use super::graph::Mode;
use super::noding::Curve;
use super::{Envelope, Point, clean, distance, point, point_to_segment, polygonize, signed_area};

pub(super) fn envelope_of(polygon: &Polygon<f64>) -> Envelope {
    let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for c in &polygon.exterior().0 {
        for (axis, v) in [c.x, c.y].into_iter().enumerate() {
            min[axis] = min[axis].min(v);
            max[axis] = max[axis].max(v);
        }
    }
    (min, max)
}

pub(super) enum Tree {
    Item(usize),
    Node(Vec<Tree>, Envelope),
}

impl Tree {
    fn envelope(&self, items: &[Envelope]) -> Envelope {
        match self {
            Tree::Item(i) => items[*i],
            Tree::Node(_, e) => *e,
        }
    }
}

/// `STRtree(4)` packing, as `itemsTree()` returns it.
pub(super) fn str_tree(items: Vec<Envelope>) -> Tree {
    const CAPACITY: usize = 4;
    let mut level = (0..items.len()).map(Tree::Item).collect::<Vec<_>>();
    loop {
        let centre = |t: &Tree, axis: usize| {
            let (min, max) = t.envelope(&items);
            (min[axis] + max[axis]) / 2.0
        };
        let min_leaf_count = level.len().div_ceil(CAPACITY);
        let slice_count = (min_leaf_count as f64).sqrt().ceil() as usize;
        level.sort_by(|a, b| centre(a, 0).total_cmp(&centre(b, 0)));
        let slice_capacity = level.len().div_ceil(slice_count);
        let mut parents = Vec::new();
        let mut rest = level.into_iter();
        for _ in 0..slice_count {
            let mut slice = rest.by_ref().take(slice_capacity).collect::<Vec<_>>();
            slice.sort_by(|a, b| centre(a, 1).total_cmp(&centre(b, 1)));
            let mut slice = slice.into_iter().peekable();
            while slice.peek().is_some() {
                let children = slice.by_ref().take(CAPACITY).collect::<Vec<_>>();
                let mut env = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
                for child in &children {
                    let (min, max) = child.envelope(&items);
                    for axis in 0..2 {
                        env.0[axis] = env.0[axis].min(min[axis]);
                        env.1[axis] = env.1[axis].max(max[axis]);
                    }
                }
                parents.push(Tree::Node(children, env));
            }
        }
        if parents.len() == 1 {
            return parents.pop().expect("one root");
        }
        level = parents;
    }
}

/// `CascadedPolygonUnion.unionTree`.
pub(super) fn union_tree(
    tree: &Tree,
    polygons: &[Polygon<f64>],
) -> Option<Option<MultiPolygon<f64>>> {
    let Tree::Node(children, _) = tree else {
        let Tree::Item(i) = tree else { unreachable!() };
        return Some(Some(MultiPolygon(vec![polygons[*i].clone()])));
    };
    let geometries = children
        .iter()
        .map(|child| match child {
            Tree::Item(i) => Some(Some(MultiPolygon(vec![polygons[*i].clone()]))),
            node => union_tree(node, polygons),
        })
        .collect::<Option<Vec<_>>>()?;
    binary_union(&geometries)
}

/// `CascadedPolygonUnion.binaryUnion`.
fn binary_union(geometries: &[Option<MultiPolygon<f64>>]) -> Option<Option<MultiPolygon<f64>>> {
    match geometries.len() {
        0 => Some(None),
        1 => Some(geometries[0].clone()),
        2 => union_pair(geometries[0].as_ref(), geometries[1].as_ref()),
        n => {
            let mid = n / 2;
            let a = binary_union(&geometries[..mid])?;
            let b = binary_union(&geometries[mid..])?;
            union_pair(a.as_ref(), b.as_ref())
        }
    }
}

fn union_pair(
    a: Option<&MultiPolygon<f64>>,
    b: Option<&MultiPolygon<f64>>,
) -> Option<Option<MultiPolygon<f64>>> {
    let (a, b) = match (a, b) {
        (None, None) => return Some(None),
        (Some(g), None) | (None, Some(g)) => return Some(Some(g.clone())),
        (Some(a), Some(b)) => (a, b),
    };
    // SnapIfNeededOverlayOp: the plain overlay, then SnapOverlayOp.
    if let Some(result) = overlay_union(a, b) {
        return Some(Some(result));
    }
    Some(Some(snap_overlay_union(a, b)?))
}

fn overlay_union(a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) -> Option<MultiPolygon<f64>> {
    let mut curves = Vec::new();
    for polygon in a.0.iter().chain(&b.0) {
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
    polygonize(curves, Mode::Overlay)
}

fn map_rings(g: &MultiPolygon<f64>, f: impl Fn(&[Point]) -> Vec<Point>) -> MultiPolygon<f64> {
    let line = |r: &LineString<f64>| {
        let points = r.0.iter().map(point).collect::<Vec<_>>();
        LineString::new(
            f(&points)
                .into_iter()
                .map(|p| Coord { x: p[0], y: p[1] })
                .collect(),
        )
    };
    MultiPolygon(
        g.0.iter()
            .map(|p| Polygon::new(line(p.exterior()), p.interiors().iter().map(line).collect()))
            .collect(),
    )
}

/// `SnapOverlayOp.overlayOp(a, b, UNION)`: common bits removed, each operand
/// snapped to the other's vertices (`GeometrySnapper.snap`), overlay, and the
/// common bits added back.
fn snap_overlay_union(a: &MultiPolygon<f64>, b: &MultiPolygon<f64>) -> Option<MultiPolygon<f64>> {
    let coords = || {
        a.0.iter().chain(&b.0).flat_map(|p| {
            p.exterior()
                .0
                .iter()
                .chain(p.interiors().iter().flat_map(|r| &r.0))
                .map(point)
        })
    };
    let common = [0, 1].map(|axis| common_bits(coords().map(|p| p[axis])));
    let shift = |sign: f64| {
        move |ring: &[Point]| {
            ring.iter()
                .map(|p| [p[0] + sign * common[0], p[1] + sign * common[1]])
                .collect::<Vec<_>>()
        }
    };
    let (a, b) = if common == [0.0, 0.0] {
        (a.clone(), b.clone())
    } else {
        (map_rings(a, shift(-1.0)), map_rings(b, shift(-1.0)))
    };
    // GeometrySnapper.computeOverlaySnapTolerance
    let tolerance = |g: &MultiPolygon<f64>| {
        let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for p in &g.0 {
            let (lo, hi) = envelope_of(p);
            for axis in 0..2 {
                min[axis] = min[axis].min(lo[axis]);
                max[axis] = max[axis].max(hi[axis]);
            }
        }
        (max[1] - min[1]).min(max[0] - min[0]) * 1e-9
    };
    let tolerance = tolerance(&a).min(tolerance(&b));
    let a = snap_to(&a, &b, tolerance);
    let b = snap_to(&b, &a, tolerance);
    let result = overlay_union(&a, &b)?;
    Some(if common == [0.0, 0.0] {
        result
    } else {
        map_rings(&result, shift(1.0))
    })
}

/// `CommonBits`: the common sign, exponent and leading mantissa bits.
fn common_bits(values: impl Iterator<Item = f64>) -> f64 {
    let mut common = None::<(u64, u64)>;
    for v in values {
        let bits = v.to_bits();
        let Some((value, sign_exp)) = common else {
            common = Some((bits, bits >> 52));
            continue;
        };
        if bits >> 52 != sign_exp {
            common = Some((0, sign_exp));
            continue;
        }
        let mut count = 0;
        for i in (0..=52).rev() {
            if (value >> i) & 1 != (bits >> i) & 1 {
                break;
            }
            count += 1;
        }
        let count = count.min(52);
        let low = 64 - (12 + count);
        let mask = if low >= 64 { 0 } else { !((1u64 << low) - 1) };
        common = Some((value & mask, sign_exp));
    }
    f64::from_bits(common.map_or(0, |(value, _)| value))
}

/// `GeometrySnapper(source).snapTo(target, tolerance)`.
fn snap_to(
    source: &MultiPolygon<f64>,
    target: &MultiPolygon<f64>,
    tolerance: f64,
) -> MultiPolygon<f64> {
    // extractTargetCoordinates: a sorted set.
    let mut targets = target
        .0
        .iter()
        .flat_map(|p| {
            p.exterior()
                .0
                .iter()
                .chain(p.interiors().iter().flat_map(|r| &r.0))
                .map(point)
        })
        .collect::<Vec<_>>();
    targets.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    targets.dedup();
    map_rings(source, |ring| snap_line(ring, &targets, tolerance))
}

/// `LineStringSnapper.snapTo` without snapping to source vertices.
fn snap_line(source: &[Point], targets: &[Point], tolerance: f64) -> Vec<Point> {
    let mut coords = source.to_vec();
    let closed = coords.len() > 1 && coords.first() == coords.last();
    // snapVertices
    let end = if closed {
        coords.len() - 1
    } else {
        coords.len()
    };
    for i in 0..end {
        let p = coords[i];
        let mut snap = None;
        for &t in targets {
            if p == t {
                break;
            }
            if distance(p, t) < tolerance {
                snap = Some(t);
                break;
            }
        }
        if let Some(t) = snap {
            coords[i] = t;
            if i == 0 && closed {
                let last = coords.len() - 1;
                coords[last] = t;
            }
        }
    }
    // snapSegments
    let distinct = if targets.first() == targets.last() && targets.len() > 1 {
        targets.len() - 1
    } else {
        targets.len()
    };
    for &t in &targets[..distinct] {
        let mut best = f64::MAX;
        let mut index = None;
        for i in 0..coords.len().saturating_sub(1) {
            let (p0, p1) = (coords[i], coords[i + 1]);
            if p0 == t || p1 == t {
                index = None;
                best = -1.0;
                break;
            }
            let d = point_to_segment(t, p0, p1);
            if d < tolerance && d < best {
                best = d;
                index = Some(i);
            }
        }
        if best < 0.0 {
            continue;
        }
        if let Some(i) = index {
            // CoordinateList.add(i + 1, t, false)
            if coords[i] != t && coords.get(i + 1) != Some(&t) {
                coords.insert(i + 1, t);
            }
        }
    }
    coords
}

/// A polygon ring as an overlay input edge: the interior side of a
/// counter-clockwise shell or a clockwise hole is its left.
pub(super) fn area_curve(points: Vec<Point>, shell: bool) -> Curve {
    let ccw = signed_area(&points) > 0.0;
    Curve {
        points,
        delta: if ccw == shell { 1 } else { -1 },
    }
}
