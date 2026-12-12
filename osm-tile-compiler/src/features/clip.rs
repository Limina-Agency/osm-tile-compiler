//! Clipping a tile's geometry, in tile units, to the tile's own square, so
//! that the pieces read from neighbouring tiles meet without overlapping
//! where each tile's buffer repeats its neighbours' edges.

/// A point in tile units.
pub(super) type P = [f64; 2];

/// The square `[0, size]²`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Square {
    pub size: f64,
}

impl Square {
    /// Whether a point belongs to this tile. The square is half open, so a
    /// point on the edge between two tiles belongs to one of them.
    pub fn owns(self, [x, y]: P) -> bool {
        (0.0..self.size).contains(&x) && (0.0..self.size).contains(&y)
    }

    /// The parts of the line inside the square.
    pub fn line(self, line: &[P]) -> Vec<Vec<P>> {
        let mut parts: Vec<Vec<P>> = Vec::new();
        let mut current: Vec<P> = Vec::new();
        for pair in line.windows(2) {
            match self.segment(pair[0], pair[1]) {
                Some((a, b)) => {
                    if current.last() != Some(&a) {
                        if current.len() >= 2 {
                            parts.push(std::mem::take(&mut current));
                        }
                        current.clear();
                        current.push(a);
                    }
                    if current.last() != Some(&b) {
                        current.push(b);
                    }
                }
                None => {
                    if current.len() >= 2 {
                        parts.push(std::mem::take(&mut current));
                    }
                    current.clear();
                }
            }
        }
        if current.len() >= 2 {
            parts.push(current);
        }
        parts
    }

    /// Liang-Barsky: the part of the segment `a`-`b` inside the square.
    fn segment(self, a: P, b: P) -> Option<(P, P)> {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
        for (p, q) in [
            (-dx, a[0]),
            (dx, self.size - a[0]),
            (-dy, a[1]),
            (dy, self.size - a[1]),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
                if t0 > t1 {
                    return None;
                }
            }
        }
        let at = |t: f64| [a[0] + t * dx, a[1] + t * dy];
        Some((at(t0), at(t1)))
    }

    /// Sutherland-Hodgman: the ring cut to the square, closed, or None when
    /// nothing with area is left. The square is convex, so the result is
    /// one ring, which may run along the square's edge where a concave ring
    /// left it and came back.
    pub fn ring(self, ring: &[P]) -> Option<Vec<P>> {
        let mut points: Vec<P> = ring.to_vec();
        if points.first() == points.last() {
            points.pop();
        }
        let size = self.size;
        let edges: [(Inside, Cross); 4] = [
            (|p, _| p[0] >= 0.0, |a, b, _| cross_x(a, b, 0.0)),
            (|p, s| p[0] <= s, |a, b, s| cross_x(a, b, s)),
            (|p, _| p[1] >= 0.0, |a, b, _| cross_y(a, b, 0.0)),
            (|p, s| p[1] <= s, |a, b, s| cross_y(a, b, s)),
        ];
        for (inside, cross) in edges {
            if points.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(points.len() + 4);
            let mut previous = *points.last().expect("not empty");
            for &point in &points {
                match (inside(previous, size), inside(point, size)) {
                    (true, true) => out.push(point),
                    (true, false) => out.push(cross(previous, point, size)),
                    (false, true) => {
                        out.push(cross(previous, point, size));
                        out.push(point);
                    }
                    (false, false) => {}
                }
                previous = point;
            }
            points = out;
        }
        points.dedup();
        while points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        if points.len() < 3 || signed_area(&points) == 0.0 {
            return None;
        }
        points.push(points[0]);
        Some(points)
    }
}

/// Whether a point is on the inner side of one of the square's edges.
type Inside = fn(P, f64) -> bool;
/// Where a segment crosses that edge.
type Cross = fn(P, P, f64) -> P;

fn cross_x(a: P, b: P, x: f64) -> P {
    let t = (x - a[0]) / (b[0] - a[0]);
    [x, a[1] + t * (b[1] - a[1])]
}

fn cross_y(a: P, b: P, y: f64) -> P {
    let t = (y - a[1]) / (b[1] - a[1]);
    [a[0] + t * (b[0] - a[0]), y]
}

/// Twice the signed area of a ring, closed or not, by the shoelace formula
/// in tile units (y down): positive for an exterior ring in a vector tile.
pub(super) fn signed_area(ring: &[P]) -> f64 {
    let n = ring.len();
    (0..n)
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILE: Square = Square { size: 4096.0 };

    #[test]
    fn points_on_the_far_edges_belong_to_the_next_tile() {
        assert!(TILE.owns([0.0, 0.0]));
        assert!(TILE.owns([4095.5, 10.0]));
        assert!(!TILE.owns([4096.0, 10.0]));
        assert!(!TILE.owns([-1.0, 10.0]));
    }

    #[test]
    fn lines_are_cut_at_the_edges() {
        let parts = TILE.line(&[[-100.0, 100.0], [100.0, 100.0], [100.0, 5000.0]]);
        assert_eq!(
            parts,
            vec![vec![[0.0, 100.0], [100.0, 100.0], [100.0, 4096.0]]]
        );
        // Leaving and coming back makes two parts.
        let parts = TILE.line(&[[10.0, 10.0], [10.0, -10.0], [20.0, -10.0], [20.0, 10.0]]);
        assert_eq!(parts.len(), 2);
        assert!(TILE.line(&[[-10.0, -10.0], [-20.0, -5.0]]).is_empty());
    }

    #[test]
    fn rings_are_cut_to_the_square() {
        let ring = [
            [-100.0, -100.0],
            [5000.0, -100.0],
            [5000.0, 5000.0],
            [-100.0, 5000.0],
            [-100.0, -100.0],
        ];
        let cut = TILE.ring(&ring).unwrap();
        assert_eq!(signed_area(&cut).abs(), 2.0 * 4096.0 * 4096.0);
        assert_eq!(cut.first(), cut.last());
        assert!(
            TILE.ring(&[[-10.0, -10.0], [-5.0, -10.0], [-5.0, -5.0]])
                .is_none()
        );
        let inside = [[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 1.0]];
        assert_eq!(TILE.ring(&inside).unwrap(), inside.to_vec());
    }
}
