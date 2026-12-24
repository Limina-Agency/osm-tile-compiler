//! Closed-ring simplification for the pinned OMT renderer.
//!
//! Adapted from Planetiler's JTS-derived DouglasPeuckerSimplifier, embedded
//! in Planetiler 0.10.2 (core 0e5588c4). Copyright (c) 2016 Vivid Solutions.
//! SPDX-License-Identifier: EDL-1.0
//! See LICENSE.jts-edl-1.0.txt. The iterative traversal preserves the original
//! sequence, first-farthest ties and forced-point allocation of that algorithm.
use super::render::ring_area;
use crate::coordinate_groups::{WorldPoint, WorldRingGroup};
use std::cell::RefCell;

/// Per-thread buffers reused across rings: the scaled ring and the
/// pending-range stack.
#[derive(Default)]
struct Scratch {
    points: Vec<WorldPoint>,
    pending: Vec<Range>,
}

/// Points `first..=last` still to be split; `forced` splits are made whatever
/// their distance, and `significance` is that of the point that made the range.
struct Range {
    first: usize,
    last: usize,
    forced: i32,
    significance: f64,
}

/// Rings at most this many points long keep their buffers between calls; a
/// longer one (a coastline, a country border) gives them back afterwards.
const SCRATCH_KEEP_POINTS: usize = 1 << 16;

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

/// The rings of unit-world polygons, ready to be simplified at any of several
/// zooms: what one Douglas-Peucker pass at the finest of them found.
///
/// Simplifying a ring scaled by 2^zoom makes the same comparisons at every
/// zoom. A power of two only changes exponents, so the distances of one zoom
/// are those of zoom 0 times 4^zoom, bit for bit, and a range is split at the
/// same point, the first farthest one, whatever the tolerance. The tolerance
/// only decides where splitting stops. So each point has a significance, the
/// least squared distance (at zoom 0) among the unforced splits that lead to
/// it, its own included, and a zoom keeps the points whose significance is
/// above its squared tolerance.
pub(super) struct SimplifiedPolygons<'a> {
    groups: &'a [WorldRingGroup],
    /// Of every point, the rings one after another as `groups` holds them;
    /// points no zoom keeps have a negative one.
    significance: Vec<f64>,
}

/// A tolerance at the zoom of `scale` as a squared distance at zoom 0.
fn unit_tolerance_squared(scale: f64, tolerance: f64) -> f64 {
    tolerance * tolerance / (scale * scale)
}

/// A ring's points are all kept, whatever the tolerance.
fn always_kept(ring: &[WorldPoint]) -> bool {
    ring.len() <= 4
}

impl<'a> SimplifiedPolygons<'a> {
    /// For the zooms given as (2^zoom, tolerance). A negative tolerance keeps
    /// every point.
    pub(super) fn new(
        groups: &'a [WorldRingGroup],
        zooms: impl Iterator<Item = (f64, f64)>,
    ) -> Self {
        let finest = zooms
            .filter(|&(_, tolerance)| tolerance >= 0.)
            .map(|(scale, tolerance)| unit_tolerance_squared(scale, tolerance))
            .fold(f64::INFINITY, f64::min);
        let rings = || {
            groups
                .iter()
                .flat_map(|g| std::iter::once(&g.exterior).chain(&g.holes))
        };
        let mut significance = vec![-1.; rings().map(Vec::len).sum()];
        if finest == f64::INFINITY {
            // Every zoom keeps every point.
            return Self {
                groups,
                significance,
            };
        }
        SCRATCH.with_borrow_mut(|scratch| {
            let mut rest = &mut significance[..];
            for ring in rings() {
                let (own, others) = rest.split_at_mut(ring.len());
                rest = others;
                if !always_kept(ring) {
                    mark_significance(ring, finest, own, &mut scratch.pending);
                }
            }
        });
        Self {
            groups,
            significance,
        }
    }

    /// The polygons scaled by `scale` (2^zoom) and simplified with
    /// `tolerance`, one of the pairs given to `new`, and how many points they
    /// have. Rings with an area below `min_area` are left out, and with an
    /// outer ring its holes, but their points count.
    pub(super) fn at(
        &self,
        scale: f64,
        tolerance: f64,
        min_area: f64,
    ) -> (Vec<WorldRingGroup>, usize) {
        let threshold = if tolerance < 0. {
            f64::NEG_INFINITY
        } else {
            unit_tolerance_squared(scale, tolerance)
        };
        let mut num_points = 0;
        let mut groups = Vec::new();
        SCRATCH.with_borrow_mut(|scratch| {
            let points = &mut scratch.points;
            // The ring simplified, `None` where nothing of it is left; its
            // points are only copied out of the buffer if it is large enough.
            let mut simplify = |unit: &[WorldPoint], significance: &[f64]| {
                points.clear();
                if always_kept(unit) {
                    points.extend(unit.iter().map(|p| scale_point(p, scale)));
                } else {
                    points.extend(
                        unit.iter()
                            .zip(significance)
                            .filter(|&(_, &significance)| significance > threshold)
                            .map(|(p, _)| scale_point(p, scale)),
                    );
                }
                // The reference GeometryTransformer discards a ring that is no
                // longer a LinearRing. Do not restore the original unsimplified
                // polygon here.
                if points.len() < 4 {
                    return None;
                }
                num_points += points.len();
                Some((ring_area(points) >= min_area).then(|| points.clone()))
            };
            let mut start = 0;
            for group in self.groups {
                let mut significance = |ring: &[WorldPoint]| {
                    let first = start;
                    start += ring.len();
                    &self.significance[first..start]
                };
                let own = significance(&group.exterior);
                let exterior = simplify(&group.exterior, own);
                let mut holes = Vec::new();
                for hole in &group.holes {
                    let own = significance(hole);
                    if exterior.is_some() {
                        holes.extend(simplify(hole, own).flatten());
                    }
                }
                if let Some(Some(exterior)) = exterior {
                    groups.push(WorldRingGroup { exterior, holes });
                }
            }
            if scratch.points.capacity() > SCRATCH_KEEP_POINTS {
                *scratch = Scratch::default();
            }
        });
        (groups, num_points)
    }
}

fn scale_point(p: &WorldPoint, scale: f64) -> WorldPoint {
    WorldPoint::new(p.x * scale, p.y * scale)
}

/// Sets the significance of the points of a closed ring (at least 5 points)
/// that simplifying with a squared tolerance of `finest` keeps.
fn mark_significance(
    points: &[WorldPoint],
    finest: f64,
    significance: &mut [f64],
    pending: &mut Vec<Range>,
) {
    let last = points.len() - 1;
    significance[0] = f64::INFINITY;
    significance[last] = f64::INFINITY;
    pending.clear();
    pending.push(Range {
        first: 0,
        last,
        forced: 2,
        significance: f64::INFINITY,
    });
    while let Some(range) = pending.pop() {
        let Range {
            first,
            last,
            forced,
            ..
        } = range;
        let least = if forced > 0 { -1. } else { finest };
        let Some((offset, distance)) =
            farthest(&points[first + 1..last], points[first], points[last], least)
        else {
            continue;
        };
        let index = first + 1 + offset;
        let own = if forced > 0 {
            range.significance
        } else {
            range.significance.min(distance)
        };
        significance[index] = own;
        if index - first > 1 {
            pending.push(Range {
                first,
                last: index,
                forced: forced - 1,
                significance: own,
            });
        }
        if last - index > 1 {
            pending.push(Range {
                first: index,
                last,
                forced: forced - 2,
                significance: own,
            });
        }
    }
}

/// The first of `points` farthest from the segment `a`-`b`, with its squared
/// distance, if that is more than `least`.
fn farthest(
    points: &[WorldPoint],
    a: WorldPoint,
    b: WorldPoint,
    least: f64,
) -> Option<(usize, f64)> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length_squared = dx * dx + dy * dy;
    let flat = dx == 0. && dy == 0.;
    // Without branches, so that it compiles to vector instructions.
    let squared_distance = |p: &WorldPoint| {
        let t = ((p.x - a.x) * dx + (p.y - a.y) * dy) / length_squared;
        let (inside, beyond) = (t > 0., t > 1.);
        let x = if inside { a.x + dx * t } else { a.x };
        let y = if inside { a.y + dy * t } else { a.y };
        let x = if beyond { b.x } else { x };
        let y = if beyond { b.y } else { y };
        let (px, py) = (p.x - x, p.y - y);
        px * px + py * py
    };
    let mut maximum = least;
    let mut selected = None;
    let mut take = |index: usize, distance: f64| {
        if distance > maximum {
            maximum = distance;
            selected = Some(index);
        }
    };
    if flat {
        for (index, p) in points.iter().enumerate() {
            let (px, py) = (p.x - a.x, p.y - a.y);
            take(index, px * px + py * py);
        }
        return selected.map(|index| (index, maximum));
    }
    const LANES: usize = 8;
    let mut distances = [0.; LANES];
    let (chunks, tail) = points.as_chunks::<LANES>();
    for (chunk, points) in chunks.iter().enumerate() {
        for (distance, p) in distances.iter_mut().zip(points) {
            *distance = squared_distance(p);
        }
        for (lane, &distance) in distances.iter().enumerate() {
            take(chunk * LANES + lane, distance);
        }
    }
    let done = points.len() - tail.len();
    for (index, p) in tail.iter().enumerate() {
        take(done + index, squared_distance(p));
    }
    selected.map(|index| (index, maximum))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(points: Vec<WorldPoint>, tolerance: f64) -> Option<Vec<WorldPoint>> {
        let groups = [WorldRingGroup {
            exterior: points,
            holes: vec![],
        }];
        let zooms = [(1., tolerance)];
        let (mut simplified, _) =
            SimplifiedPolygons::new(&groups, zooms.into_iter()).at(1., tolerance, 0.);
        simplified.pop().map(|g| g.exterior)
    }

    // Each zoom on its own: scale every point into a new vector, then simplify
    // it in place.
    fn reference(unit: &[WorldPoint], scale: f64, tolerance: f64) -> Option<Vec<WorldPoint>> {
        let mut points: Vec<WorldPoint> = unit.iter().map(|p| scale_point(p, scale)).collect();
        if points.len() < 4 {
            return None;
        }
        if points.len() == 4 || tolerance < 0. {
            return Some(points);
        }
        let mut keep = vec![false; points.len()];
        keep[0] = true;
        keep[points.len() - 1] = true;
        let mut pending = vec![(0, points.len() - 1, 2_i32)];
        let tolerance_squared = tolerance * tolerance;
        while let Some((first, last, forced)) = pending.pop() {
            let a = points[first];
            let b = points[last];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let mut maximum = if forced > 0 { -1. } else { tolerance_squared };
            let mut selected = None;
            for (index, p) in points.iter().enumerate().take(last).skip(first + 1) {
                let (mut x, mut y) = (a.x, a.y);
                if dx != 0. || dy != 0. {
                    let t = ((p.x - x) * dx + (p.y - y) * dy) / (dx * dx + dy * dy);
                    if t > 1. {
                        x = b.x;
                        y = b.y;
                    } else if t > 0. {
                        x += dx * t;
                        y += dy * t;
                    }
                }
                let (px, py) = (p.x - x, p.y - y);
                let distance = px * px + py * py;
                if distance > maximum {
                    maximum = distance;
                    selected = Some(index);
                }
            }
            if let Some(index) = selected {
                keep[index] = true;
                if index - first > 1 {
                    pending.push((first, index, forced - 1));
                }
                if last - index > 1 {
                    pending.push((index, last, forced - 2));
                }
            }
        }
        let mut index = 0;
        points.retain(|_| {
            let retained = keep[index];
            index += 1;
            retained
        });
        (points.len() >= 4).then_some(points)
    }

    #[test]
    fn one_pass_for_all_zooms_matches_simplifying_each() {
        // A deterministic jittered circle per size, closed.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut rings = Vec::new();
        for len in [3usize, 4, 5, 6, 9, 40, 300, 5000, 70_000] {
            let (cx, cy, r) = (next(), next(), next() * 1e-3);
            let mut ring: Vec<WorldPoint> = (0..len - 1)
                .map(|i| {
                    let a = i as f64 / (len - 1) as f64 * std::f64::consts::TAU;
                    let j = 1. + 0.3 * (next() - 0.5);
                    WorldPoint::new(cx + r * j * a.cos(), cy + r * j * a.sin())
                })
                .collect();
            ring.push(ring[0]);
            rings.push(ring);
        }
        // Points on a coarse grid, so that distances tie and runs are straight.
        for len in [6usize, 30, 400] {
            let mut ring: Vec<WorldPoint> = (0..len - 1)
                .map(|_| {
                    let cell = |v: f64| (v * 12.).floor() / 4096.;
                    WorldPoint::new(0.25 + cell(next()), 0.25 + cell(next()))
                })
                .collect();
            ring.push(ring[0]);
            rings.push(ring);
        }
        // One pass for all of a feature's zooms, each with a tolerance of its
        // own, gives what simplifying at that zoom alone does.
        let groups: Vec<WorldRingGroup> = (0..rings.len())
            .map(|i| WorldRingGroup {
                exterior: rings[i].clone(),
                holes: rings[..i].to_vec(),
            })
            .collect();
        let scale = |z: u8| f64::from(1u32 << z);
        for tolerances in [
            [0.25, 0.25, 0.1, 0.1, 0.0625],
            [0.1, 0.5, 0.0625, -1., 0.],
            [-1.; 5],
            [2560.; 5],
        ] {
            let zooms: Vec<(u8, f64)> = [0u8, 5, 9, 12, 14]
                .into_iter()
                .zip(tolerances.map(|t| t / 256.))
                .collect();
            let simplified =
                SimplifiedPolygons::new(&groups, zooms.iter().map(|&(z, t)| (scale(z), t)));
            for &(z, tolerance) in &zooms {
                for min_area in [0., (1f64 / 256.).powi(2), 1.] {
                    let reference = |r: &Vec<WorldPoint>| reference(r, scale(z), tolerance);
                    let mut expected = Vec::new();
                    let mut num_points = 0;
                    for g in &groups {
                        let Some(exterior) = reference(&g.exterior) else {
                            continue;
                        };
                        let mut holes: Vec<_> = g.holes.iter().filter_map(reference).collect();
                        num_points += exterior.len() + holes.iter().map(Vec::len).sum::<usize>();
                        holes.retain(|h| ring_area(h) >= min_area);
                        if ring_area(&exterior) >= min_area {
                            expected.push(WorldRingGroup { exterior, holes });
                        }
                    }
                    assert_eq!(
                        simplified.at(scale(z), tolerance, min_area),
                        (expected, num_points),
                        "z {z} tolerance {tolerance} min area {min_area}"
                    );
                }
            }
        }
    }

    #[test]
    fn coarse_tolerance_keeps_forced_vertices_without_restoring_original() {
        let p = WorldPoint::new;
        let square = vec![p(0., 0.), p(1., 0.), p(1., 1.), p(0., 1.), p(0., 0.)];
        assert_eq!(
            ring(square, 100.).unwrap(),
            vec![p(0., 0.), p(1., 0.), p(1., 1.), p(0., 0.)]
        );
    }

    #[test]
    fn zero_tolerance_removes_unforced_collinear_vertices() {
        let p = WorldPoint::new;
        let input = vec![
            p(0., 0.),
            p(1., 0.),
            p(2., 0.),
            p(2., 2.),
            p(0., 2.),
            p(0., 0.),
        ];
        assert_eq!(
            ring(input, 0.).unwrap(),
            vec![p(0., 0.), p(2., 0.), p(2., 2.), p(0., 2.), p(0., 0.)]
        );
    }
}
