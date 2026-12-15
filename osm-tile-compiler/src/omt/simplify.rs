//! Closed-ring simplification for the pinned OMT renderer.
//!
//! Adapted from Planetiler's JTS-derived DouglasPeuckerSimplifier, embedded
//! in Planetiler 0.10.2 (core 0e5588c4). Copyright (c) 2016 Vivid Solutions.
//! SPDX-License-Identifier: EDL-1.0
//! See LICENSE.jts-edl-1.0.txt. The iterative traversal preserves the original
//! sequence, first-farthest ties and forced-point allocation of that algorithm.
use crate::coordinate_groups::{WorldPoint, WorldRingGroup};
use std::cell::RefCell;

/// Per-thread buffers reused across rings: the scaled ring, its keep mask and
/// the pending-range stack.
#[derive(Default)]
struct Scratch {
    points: Vec<WorldPoint>,
    keep: Vec<bool>,
    pending: Vec<(usize, usize, i32)>,
}

/// Rings at most this many points long keep their buffers between calls; a
/// longer one (a coastline, a country border) gives them back afterwards.
const SCRATCH_KEEP_POINTS: usize = 1 << 16;

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

/// Scales unit-world `groups` by `scale` (2^zoom) and simplifies their rings.
/// The same as scaling every ring into a new vector and simplifying that, but
/// each ring is scaled into a reused buffer, and only the points kept are
/// copied into a vector of their exact length.
pub(super) fn scaled_polygons(
    groups: &[WorldRingGroup],
    scale: f64,
    tolerance: f64,
) -> Vec<WorldRingGroup> {
    SCRATCH.with_borrow_mut(|scratch| {
        let result = groups
            .iter()
            .filter_map(|group| {
                Some(WorldRingGroup {
                    exterior: scaled_ring(scratch, &group.exterior, scale, tolerance)?,
                    holes: group
                        .holes
                        .iter()
                        .filter_map(|hole| scaled_ring(scratch, hole, scale, tolerance))
                        .collect(),
                })
            })
            .collect();
        if scratch.points.capacity() > SCRATCH_KEEP_POINTS {
            *scratch = Scratch::default();
        }
        result
    })
}

fn scale_point(p: &WorldPoint, scale: f64) -> WorldPoint {
    WorldPoint::new(p.x * scale, p.y * scale)
}

fn scaled_ring(
    scratch: &mut Scratch,
    unit: &[WorldPoint],
    scale: f64,
    tolerance: f64,
) -> Option<Vec<WorldPoint>> {
    if unit.len() < 4 {
        return None;
    }
    if unit.len() == 4 || tolerance < 0. {
        return Some(unit.iter().map(|p| scale_point(p, scale)).collect());
    }
    let Scratch {
        points,
        keep,
        pending,
    } = scratch;
    points.clear();
    points.extend(unit.iter().map(|p| scale_point(p, scale)));
    let kept = mark_kept(points, tolerance, keep, pending);
    // The reference GeometryTransformer discards a ring that is no longer
    // a LinearRing. Do not restore the original unsimplified polygon here.
    (kept >= 4).then(|| {
        let mut ring = Vec::with_capacity(kept);
        ring.extend(
            points
                .iter()
                .zip(keep.iter())
                .filter(|&(_, &k)| k)
                .map(|(p, _)| *p),
        );
        ring
    })
}

/// Marks in `keep` the points of a closed ring (at least 5 points) that the
/// simplification keeps, and returns how many there are.
fn mark_kept(
    points: &[WorldPoint],
    tolerance: f64,
    keep: &mut Vec<bool>,
    pending: &mut Vec<(usize, usize, i32)>,
) -> usize {
    keep.clear();
    keep.resize(points.len(), false);
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut kept = 2;
    pending.clear();
    pending.push((0, points.len() - 1, 2_i32));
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
            kept += 1;
            if index - first > 1 {
                pending.push((first, index, forced - 1));
            }
            if last - index > 1 {
                pending.push((index, last, forced - 2));
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(points: Vec<WorldPoint>, tolerance: f64) -> Option<Vec<WorldPoint>> {
        SCRATCH.with_borrow_mut(|scratch| scaled_ring(scratch, &points, 1., tolerance))
    }

    // The implementation before the scaled rings were reused: scale every
    // point into a new vector, then simplify it in place.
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
    fn scaled_rings_match_scaling_then_simplifying() {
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
        for z in [0u8, 5, 9, 12, 14] {
            let scale = f64::from(1u32 << z);
            for tolerance in [-1., 0., 0.1 / 256., 1. / 256., 10.] {
                for ring in &rings {
                    assert_eq!(
                        SCRATCH.with_borrow_mut(|s| scaled_ring(s, ring, scale, tolerance)),
                        reference(ring, scale, tolerance),
                        "len {} z {z} tolerance {tolerance}",
                        ring.len()
                    );
                }
                let groups = vec![WorldRingGroup {
                    exterior: rings[7].clone(),
                    holes: rings[..7].to_vec(),
                }];
                let expected: Vec<WorldRingGroup> = groups
                    .iter()
                    .filter_map(|g| {
                        Some(WorldRingGroup {
                            exterior: reference(&g.exterior, scale, tolerance)?,
                            holes: g
                                .holes
                                .iter()
                                .filter_map(|h| reference(h, scale, tolerance))
                                .collect(),
                        })
                    })
                    .collect();
                assert_eq!(scaled_polygons(&groups, scale, tolerance), expected);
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
