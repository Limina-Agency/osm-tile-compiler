//! Which polygons of a merge group lie within a distance of each other:
//! `FeatureMerge.extractPolygonsNearby`'s clusters, by geo's distance.
//!
//! A building tile holds thousands of members, most of them alone, so the
//! members' rings are kept in flat arrays and only a pair whose boxes overlap
//! without a vertex near the other's edges becomes geo polygons.

use crate::tile_geometry::TileRingGroup;
use geo::Intersects;
use geo::coordinate_position::{CoordPos, coord_pos_relative_to_ring};
#[cfg(test)]
use geo_types::MultiPolygon;
use geo_types::{Coord, LineString, Polygon};
use std::ops::Range;

#[derive(Clone, Copy)]
struct Bounds {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
}

impl Bounds {
    const EMPTY: Bounds = Bounds {
        min_x: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        min_y: f64::INFINITY,
        max_y: f64::NEG_INFINITY,
    };
    fn of(points: &[Coord<f64>]) -> Self {
        points.iter().fold(Self::EMPTY, |b, p| Bounds {
            min_x: b.min_x.min(p.x),
            max_x: b.max_x.max(p.x),
            min_y: b.min_y.min(p.y),
            max_y: b.max_y.max(p.y),
        })
    }
    fn with(self, other: Self) -> Self {
        Bounds {
            min_x: self.min_x.min(other.min_x),
            max_x: self.max_x.max(other.max_x),
            min_y: self.min_y.min(other.min_y),
            max_y: self.max_y.max(other.max_y),
        }
    }
    /// Whether the boxes are more than `distance` apart along an axis.
    fn apart(&self, other: &Self, distance: f64) -> bool {
        other.min_x > self.max_x + distance
            || self.min_x > other.max_x + distance
            || other.min_y > self.max_y + distance
            || self.min_y > other.max_y + distance
    }
}

struct Part {
    /// Its rings, the exterior first.
    rings: Range<usize>,
    /// The exterior's box.
    bounds: Bounds,
}

/// The members of a merge group: each a multipolygon, all their points in
/// one array.
#[derive(Default)]
pub(super) struct Members {
    points: Vec<Coord<f64>>,
    rings: Vec<Range<usize>>,
    parts: Vec<Part>,
    members: Vec<(Range<usize>, Bounds)>,
}

impl Members {
    pub(super) fn from_groups(members: &[Vec<TileRingGroup>]) -> Self {
        let mut flat = Members {
            members: Vec::with_capacity(members.len()),
            parts: Vec::with_capacity(members.len()),
            rings: Vec::with_capacity(members.len()),
            points: Vec::with_capacity(members.len() * 8),
        };
        for groups in members {
            flat.push(groups.iter().map(|group| {
                std::iter::once(&group.exterior)
                    .chain(&group.holes)
                    .map(|ring| {
                        ring.iter().map(|p| Coord {
                            x: f64::from(p.x),
                            y: f64::from(p.y),
                        })
                    })
            }));
        }
        flat
    }

    #[cfg(test)]
    pub(super) fn from_polygons(members: &[MultiPolygon<f64>]) -> Self {
        let mut flat = Members::default();
        for member in members {
            flat.push(member.0.iter().map(|polygon| {
                std::iter::once(polygon.exterior())
                    .chain(polygon.interiors())
                    .map(|ring| ring.0.iter().copied())
            }));
        }
        flat
    }

    fn push(
        &mut self,
        polygons: impl Iterator<Item = impl Iterator<Item = impl Iterator<Item = Coord<f64>>>>,
    ) {
        let first_part = self.parts.len();
        let mut bounds = Bounds::EMPTY;
        for polygon in polygons {
            let first_ring = self.rings.len();
            for ring in polygon {
                let start = self.points.len();
                self.points.extend(ring);
                // Closed, as geo's polygons are.
                if self.points.len() > start && self.points[start] != *self.points.last().unwrap() {
                    self.points.push(self.points[start]);
                }
                self.rings.push(start..self.points.len());
            }
            let exterior = Bounds::of(&self.points[self.rings[first_ring].clone()]);
            bounds = bounds.with(exterior);
            self.parts.push(Part {
                rings: first_ring..self.rings.len(),
                bounds: exterior,
            });
        }
        self.members.push((first_part..self.parts.len(), bounds));
    }

    fn ring(&self, ring: usize) -> &[Coord<f64>] {
        &self.points[self.rings[ring].clone()]
    }

    fn polygon(&self, part: &Part) -> Polygon<f64> {
        let line = |ring: usize| LineString::new(self.ring(ring).to_vec());
        Polygon::new(
            line(part.rings.start),
            (part.rings.start + 1..part.rings.end).map(line).collect(),
        )
    }

    /// Whether geo's `Euclidean.distance` between two members is at most
    /// `distance`, with an early exit at the first vertex and segment within
    /// it. geo's distance is the minimum of the same `line_segment_distance`
    /// values over the same rings (through R-trees of segments that it builds
    /// for every pair, or a sorted projection), so the answers could differ
    /// only where two segments tie for a vertex's nearest within rounding of
    /// `distance`.
    pub(super) fn within(&self, a: usize, b: usize, distance: f64) -> bool {
        // geo folds the minimum over every pair of member polygons.
        self.parts[self.members[a].0.clone()].iter().any(|p| {
            self.parts[self.members[b].0.clone()]
                .iter()
                .any(|q| self.parts_within(p, q, distance))
        })
    }

    fn parts_within(&self, p: &Part, q: &Part, distance: f64) -> bool {
        let (pe, qe) = (self.ring(p.rings.start), self.ring(q.rings.start));
        if pe.is_empty() || qe.is_empty() {
            // geo answers 0 for an empty polygon.
            return true;
        }
        if p.bounds.apart(&q.bounds, reach(distance)) {
            return false;
        }
        if p.bounds.apart(&q.bounds, 0.) && pe.len() >= 4 && qe.len() >= 4 {
            // Disjoint boxes cannot intersect; geo measures between the
            // exteriors.
            return rings_within(pe, qe, distance);
        }
        if p.rings.len() == 1 && q.rings.len() == 1 {
            // geo: 0 if they intersect, else the distance between the
            // exteriors.
            return rings_within(pe, qe, distance)
                || exteriors_intersect(&self.polygon(p), &self.polygon(q));
        }
        // geo: 0 if they intersect; else, where one exterior starts strictly
        // inside the other polygon's, between it and that polygon's holes;
        // else between the exteriors.
        let (p, q) = (self.polygon(p), self.polygon(q));
        let starts_inside = |ring: &LineString<f64>, other: &[Coord<f64>]| {
            coord_pos_relative_to_ring(other[0], ring) == CoordPos::Inside
        };
        let near = if !p.interiors().is_empty() && starts_inside(p.exterior(), qe) {
            p.interiors()
                .iter()
                .any(|hole| rings_within(qe, &hole.0, distance))
        } else if !q.interiors().is_empty() && starts_inside(q.exterior(), pe) {
            q.interiors()
                .iter()
                .any(|hole| rings_within(pe, &hole.0, distance))
        } else {
            rings_within(pe, qe, distance)
        };
        near || p.intersects(&q)
    }

    /// The members split into clusters connected by pairs within `distance`.
    pub(super) fn clusters(&self, distance: f64) -> Clusters {
        self.clusters_by(distance, |a, b| self.within(a, b, distance))
    }

    /// [`Self::clusters`], with the test for pairs whose boxes are within the
    /// distance. Pairs already connected aren't tested: they can't change
    /// the clusters.
    pub(super) fn clusters_by(
        &self,
        distance: f64,
        mut near: impl FnMut(usize, usize) -> bool,
    ) -> Clusters {
        fn find(parent: &mut [u32], mut n: u32) -> u32 {
            while parent[n as usize] != n {
                let above = parent[parent[n as usize] as usize];
                parent[n as usize] = above;
                n = above;
            }
            n
        }
        let mut parent = (0..self.members.len() as u32).collect::<Vec<_>>();
        // The members that have a box, by its left edge.
        let mut order = self
            .members
            .iter()
            .enumerate()
            .filter(|(_, (_, bounds))| bounds.min_x <= bounds.max_x)
            .map(|(index, (_, bounds))| (*bounds, index as u32))
            .collect::<Vec<_>>();
        order.sort_unstable_by(|a, b| a.0.min_x.total_cmp(&b.0.min_x));
        for (position, (a, i)) in order.iter().enumerate() {
            let (max_x, min_y, max_y) =
                (a.max_x + distance, a.min_y - distance, a.max_y + distance);
            for (b, j) in &order[position + 1..] {
                if b.min_x > max_x {
                    break;
                }
                if b.min_y > max_y || b.max_y < min_y {
                    continue;
                }
                let (left, right) = (find(&mut parent, *i), find(&mut parent, *j));
                if left != right && near(*i as usize, *j as usize) {
                    parent[right as usize] = left;
                }
            }
        }
        // Clusters in the order of their first members, each member list
        // ascending.
        let mut cluster_of_root = vec![u32::MAX; parent.len()];
        let mut starts = vec![0u32];
        let mut cluster_of = Vec::with_capacity(parent.len());
        for member in 0..parent.len() as u32 {
            let root = find(&mut parent, member) as usize;
            if cluster_of_root[root] == u32::MAX {
                cluster_of_root[root] = starts.len() as u32 - 1;
                starts.push(0);
            }
            let cluster = cluster_of_root[root];
            starts[cluster as usize + 1] += 1;
            cluster_of.push(cluster);
        }
        for cluster in 1..starts.len() {
            starts[cluster] += starts[cluster - 1];
        }
        let mut fill = starts.clone();
        let mut members = vec![0u32; parent.len()];
        for (member, &cluster) in cluster_of.iter().enumerate() {
            let at = &mut fill[cluster as usize];
            members[*at as usize] = member as u32;
            *at += 1;
        }
        Clusters { members, starts }
    }
}

/// The clusters of a merge group's members, in the order of their first
/// members.
#[derive(Debug, PartialEq)]
pub(super) struct Clusters {
    members: Vec<u32>,
    /// Cluster `i` is `members[starts[i]..starts[i + 1]]`, ascending.
    starts: Vec<u32>,
}

impl Clusters {
    pub(super) fn iter(&self) -> impl Iterator<Item = &[u32]> {
        self.starts
            .windows(2)
            .map(|range| &self.members[range[0] as usize..range[1] as usize])
    }
}

/// Products of vertex counts up to which the proximity test compares every
/// vertex with every segment; above it, it sweeps over vertices sorted by x.
pub(super) const DIRECT_SCAN_PAIRS: usize = 64 * 64;

/// A vertex farther than this from a segment's box along one axis cannot be
/// within `distance` of it; the margin covers `line_segment_distance`'s
/// rounding.
fn reach(distance: f64) -> f64 {
    distance + 1e-6 * (1. + distance)
}

/// Whether some vertex of either ring lies within `distance` of a segment of
/// the other, by geo's `line_segment_distance`.
fn rings_within(a: &[Coord<f64>], b: &[Coord<f64>], distance: f64) -> bool {
    vertices_within(a, b, distance) || vertices_within(b, a, distance)
}

fn vertices_within(points: &[Coord<f64>], ring: &[Coord<f64>], distance: f64) -> bool {
    let reach = reach(distance);
    let reach_box = |start: Coord<f64>, end: Coord<f64>| {
        (
            start.x.min(end.x) - reach,
            start.x.max(end.x) + reach,
            start.y.min(end.y) - reach,
            start.y.max(end.y) + reach,
        )
    };
    if points.len() * ring.len() <= DIRECT_SCAN_PAIRS {
        for segment in ring.windows(2) {
            let (start, end) = (segment[0], segment[1]);
            let (min_x, max_x, min_y, max_y) = reach_box(start, end);
            for &point in points {
                if point.x < min_x || point.x > max_x || point.y < min_y || point.y > max_y {
                    continue;
                }
                if segment_within(point, start, end, distance) {
                    return true;
                }
            }
        }
        return false;
    }
    let mut sorted = points.to_vec();
    sorted.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
    for segment in ring.windows(2) {
        let (start, end) = (segment[0], segment[1]);
        let (min_x, max_x, min_y, max_y) = reach_box(start, end);
        let first = sorted.partition_point(|p| p.x < min_x);
        for &point in &sorted[first..] {
            if point.x > max_x {
                break;
            }
            if point.y < min_y || point.y > max_y {
                continue;
            }
            if segment_within(point, start, end, distance) {
                return true;
            }
        }
    }
    false
}

/// `line_segment_distance(point, start, end) <= distance`, from squares
/// unless the two are within rounding of each other.
fn segment_within(point: Coord<f64>, start: Coord<f64>, end: Coord<f64>, distance: f64) -> bool {
    const MARGIN: f64 = 1e-9;
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let (px, py) = (point.x - start.x, point.y - start.y);
    let length2 = dx * dx + dy * dy;
    let along = px * dx + py * dy;
    let bound = distance * distance;
    // The squared distance, times `length2` where the point projects inside.
    let (square, bound) = if along <= 0. {
        (px * px + py * py, bound)
    } else if along >= length2 {
        let (qx, qy) = (point.x - end.x, point.y - end.y);
        (qx * qx + qy * qy, bound)
    } else {
        let cross = py * dx - px * dy;
        (cross * cross, bound * length2)
    };
    if square > bound * (1. + MARGIN) {
        false
    } else if square < bound * (1. - MARGIN) {
        true
    } else {
        line_segment_distance(point, start, end) <= distance
    }
}

/// geo's `Polygon::intersects` for polygons without holes whose boxes
/// overlap: a vertex of either inside or on the other, or crossing exterior
/// segments, by the same robust predicates; large rings are swept by x
/// instead of compared pair by pair.
fn exteriors_intersect(p: &Polygon<f64>, q: &Polygon<f64>) -> bool {
    let (pe, qe) = (&p.exterior().0, &q.exterior().0);
    if q.intersects(&pe[0]) || p.intersects(&qe[0]) {
        return true;
    }
    let boxes_meet = |a: &[Coord<f64>], b: &[Coord<f64>]| {
        a[0].x.min(a[1].x) <= b[0].x.max(b[1].x)
            && b[0].x.min(b[1].x) <= a[0].x.max(a[1].x)
            && a[0].y.min(a[1].y) <= b[0].y.max(b[1].y)
            && b[0].y.min(b[1].y) <= a[0].y.max(a[1].y)
    };
    let cross = |a: &[Coord<f64>], b: &[Coord<f64>]| {
        boxes_meet(a, b) && geo::Line::new(a[0], a[1]).intersects(&geo::Line::new(b[0], b[1]))
    };
    if pe.len() * qe.len() <= DIRECT_SCAN_PAIRS {
        return pe.windows(2).any(|a| qe.windows(2).any(|b| cross(a, b)));
    }
    let mut segments: Vec<&[Coord<f64>]> = qe.windows(2).collect();
    segments.sort_unstable_by(|a, b| a[0].x.min(a[1].x).total_cmp(&b[0].x.min(b[1].x)));
    let widest = segments
        .iter()
        .map(|s| (s[0].x - s[1].x).abs())
        .fold(0_f64, f64::max);
    pe.windows(2).any(|a| {
        let (low, high) = (a[0].x.min(a[1].x), a[0].x.max(a[1].x));
        // Segments starting further left than this end before `low`; the
        // margin covers rounding of the subtraction.
        let from = low - widest - (1. + 1e-9 * low.abs());
        let first = segments.partition_point(|s| s[0].x.min(s[1].x) < from);
        segments[first..]
            .iter()
            .take_while(|s| s[0].x.min(s[1].x) <= high)
            .any(|b| cross(a, b))
    })
}

/// geo-types' `private_utils::line_segment_distance` for f64, with the same
/// floating-point operations.
fn line_segment_distance(point: Coord<f64>, start: Coord<f64>, end: Coord<f64>) -> f64 {
    if start == end {
        return (start.x - point.x).hypot(start.y - point.y);
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let d_squared = dx * dx + dy * dy;
    let r = ((point.x - start.x) * dx + (point.y - start.y) * dy) / d_squared;
    if r <= 0. {
        return (start.x - point.x).hypot(start.y - point.y);
    }
    if r >= 1. {
        return (end.x - point.x).hypot(end.y - point.y);
    }
    let s = ((start.y - point.y) * dx - (start.x - point.x) * dy) / d_squared;
    s.abs() * dx.hypot(dy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo::{Distance, Euclidean};

    /// A small deterministic generator of ordinates.
    fn numbers(mut state: u64) -> impl FnMut(f64) -> f64 {
        move |below| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % (below as u64)) as f64
        }
    }

    fn rectangle(x: f64, y: f64, w: f64, h: f64, tilt: f64) -> LineString<f64> {
        LineString::from(vec![
            (x, y),
            (x + w, y + tilt),
            (x + w - tilt, y + h + tilt),
            (x - tilt, y + h),
            (x, y),
        ])
    }

    /// Members scattered so that many are near each other: rectangles, some
    /// with a hole a small one can stand in, and some of two parts.
    fn scattered(seed: u64, count: usize) -> Vec<MultiPolygon<f64>> {
        let mut next = numbers(seed);
        let mut polygon = || {
            let (x, y) = (next(300.), next(300.));
            let (w, h) = (4. + next(40.), 4. + next(40.));
            let tilt = next(4.);
            let hole = rectangle(x + 8., y + 8., w - 16., h - 16., 0.);
            let hollow = w > 24. && h > 24.;
            Polygon::new(
                rectangle(x, y, w, h, tilt),
                if hollow { vec![hole] } else { vec![] },
            )
        };
        (0..count)
            .map(|i| {
                MultiPolygon(
                    (0..1 + usize::from(i % 7 == 0))
                        .map(|_| polygon())
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn clusters_connect_the_members_geo_finds_within_the_distance() {
        for seed in 1..40 {
            let mut geometries = scattered(seed, 60);
            // One without a polygon is never near anything.
            geometries.push(MultiPolygon(vec![]));
            let members = Members::from_polygons(&geometries);
            for distance in [0., 1.6, 8.] {
                // The least member each one is connected to.
                let mut least = (0..geometries.len()).collect::<Vec<_>>();
                for (i, a) in geometries.iter().enumerate() {
                    for (j, b) in geometries.iter().enumerate().take(i) {
                        if a.0.is_empty() || b.0.is_empty() {
                            continue;
                        }
                        let near = Euclidean.distance(a, b) <= distance;
                        assert_eq!(members.within(i, j, distance), near, "{seed} {i} {j}");
                        assert_eq!(members.within(j, i, distance), near, "{seed} {j} {i}");
                        if near {
                            let (low, high) = (least[i].min(least[j]), least[i].max(least[j]));
                            for l in &mut least {
                                *l = if *l == high { low } else { *l };
                            }
                        }
                    }
                }
                let mut expected = std::collections::BTreeMap::<usize, Vec<u32>>::new();
                for (member, &first) in least.iter().enumerate() {
                    expected.entry(first).or_default().push(member as u32);
                }
                assert!(expected.len() > 1 && expected.len() < geometries.len());
                let clusters = members.clusters(distance);
                assert!(clusters.iter().eq(expected.values().map(Vec::as_slice)));
            }
        }
    }

    #[test]
    fn connected_members_are_not_compared_again() {
        let square =
            |x: f64| MultiPolygon(vec![Polygon::new(rectangle(x, x, 10., 10., 0.), vec![])]);
        let members = Members::from_polygons(&[square(0.), square(1.), square(2.), square(3.)]);
        let mut compared = 0;
        let clusters = members.clusters_by(1., |a, b| {
            compared += 1;
            members.within(a, b, 1.)
        });
        assert_eq!(compared, 3);
        assert!(clusters.iter().eq([[0, 1, 2, 3].as_slice()]));
    }

    #[test]
    fn segment_distance_from_squares_matches_the_distance() {
        let mut next = numbers(7);
        let mut point = || Coord {
            x: next(40.) / 4.,
            y: next(40.) / 4.,
        };
        for _ in 0..200_000 {
            let (p, a, b) = (point(), point(), point());
            let exact = line_segment_distance(p, a, b);
            // At the distance itself, and beside it.
            for distance in [0., 1.6, exact, exact.next_up(), exact.next_down().max(0.)] {
                assert_eq!(segment_within(p, a, b, distance), exact <= distance);
            }
        }
    }
}
