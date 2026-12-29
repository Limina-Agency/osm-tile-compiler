//! Lines of equal value over a grid, traced with marching squares.
//!
//! The tracing follows the `contour` crate (contour-rs 0.13, by Matthieu
//! Viry, after d3-contour) and gives the same lines, starting at the same
//! points and in the same order. It differs in what a level costs: most of a
//! height grid lies wholly above or below any one level, so the smallest and
//! largest value of every [`BLOCK`] cells are worked out once, and a level
//! passes over the blocks it doesn't cross without looking at their cells.

use std::collections::VecDeque;

/// Cells along a row that share one smallest and largest value.
const BLOCK: usize = 16;
/// No fragment starts or ends at this point.
const NONE: u32 = u32::MAX;

/// For each case of a cell's corners (1: bottom left, 2: bottom right, 4: top
/// right, 8: top left, set where the corner reaches the level), the segments
/// through it, each from and to a point in half cells.
const CASES: [&[[(u32, u32); 2]]; 16] = [
    &[],
    &[[(2, 3), (1, 2)]],
    &[[(3, 2), (2, 3)]],
    &[[(3, 2), (1, 2)]],
    &[[(2, 1), (3, 2)]],
    &[[(2, 3), (1, 2)], [(2, 1), (3, 2)]],
    &[[(2, 1), (2, 3)]],
    &[[(2, 1), (1, 2)]],
    &[[(1, 2), (2, 1)]],
    &[[(2, 3), (2, 1)]],
    &[[(1, 2), (2, 1)], [(3, 2), (2, 3)]],
    &[[(3, 2), (2, 1)]],
    &[[(1, 2), (3, 2)]],
    &[[(2, 3), (3, 2)]],
    &[[(1, 2), (2, 3)]],
    &[],
];

/// A point in half cells from the grid's corner.
type Half = (u32, u32);

/// Traces the levels of one grid.
pub(crate) struct Isolines<'a> {
    values: &'a [f64],
    columns: usize,
    rows: usize,
    /// The smallest and largest value of each block of cells, for every pair
    /// of rows.
    blocks: Vec<(f64, f64)>,
    blocks_per_row: usize,
    /// The fragment starting, and the one ending, at each half-cell point.
    /// Every line closes, so all of it is `NONE` again after a level.
    starts: Vec<u32>,
    ends: Vec<u32>,
    /// The lines still open at both ends, and the numbers free for new ones.
    fragments: Vec<VecDeque<Half>>,
    free: Vec<u32>,
}

impl<'a> Isolines<'a> {
    /// `values` holds `rows` rows of `columns` values, at least two of each
    /// and none of them NaN.
    pub(crate) fn new(values: &'a [f64], columns: usize, rows: usize) -> Self {
        assert!(columns > 1 && rows > 1 && values.len() == columns * rows);
        let blocks_per_row = (columns - 1).div_ceil(BLOCK);
        let mut blocks = Vec::with_capacity(blocks_per_row * (rows - 1));
        for pair in values.windows(2 * columns).step_by(columns) {
            let (upper, lower) = pair.split_at(columns);
            for first in (0..columns - 1).step_by(BLOCK) {
                // A cell reaches one column past its own.
                let last = (first + BLOCK).min(columns - 1);
                let range = upper[first..=last]
                    .iter()
                    .chain(&lower[first..=last])
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), &value| {
                        (low.min(value), high.max(value))
                    });
                blocks.push(range);
            }
        }
        let points = 2 * (columns + 1) * (2 * rows + 1);
        Self {
            values,
            columns,
            rows,
            blocks,
            blocks_per_row,
            starts: vec![NONE; points],
            ends: vec![NONE; points],
            fragments: Vec::new(),
            free: Vec::new(),
        }
    }

    /// The closed lines around everything at `level` or above, the value in
    /// column `c` and row `r` lying at `(c + 0.5, r + 0.5)`. A point between
    /// two values is placed by linear interpolation.
    pub(crate) fn trace(&mut self, level: f64) -> Vec<Vec<(f64, f64)>> {
        let mut closed = Vec::new();
        let (columns, rows) = (self.columns, self.rows);
        let values = self.values;
        // Row `y` of cells lies between rows `y - 1` and `y` of values; past
        // the grid everything is below the level, so every line closes.
        for y in 0..=rows {
            let upper = y
                .checked_sub(1)
                .map(|row| &values[row * columns..][..columns]);
            let lower = (y < rows).then(|| &values[y * columns..][..columns]);
            let reaches = |row: Option<&[f64]>, column: usize| {
                usize::from(row.is_some_and(|row| row[column] >= level))
            };
            let mut top = reaches(upper, 0);
            let mut bottom = reaches(lower, 0);
            self.cell(bottom << 1 | top << 2, 0, y, &mut closed);
            let mut x = 1;
            while x < columns {
                if upper.is_some() && lower.is_some() && (x - 1) % BLOCK == 0 {
                    let block = (y - 1) * self.blocks_per_row + (x - 1) / BLOCK;
                    let (low, high) = self.blocks[block];
                    if low >= level || high < level {
                        top = usize::from(low >= level);
                        bottom = top;
                        x += BLOCK;
                        continue;
                    }
                }
                let (left_top, left_bottom) = (top, bottom);
                top = reaches(upper, x);
                bottom = reaches(lower, x);
                let case = left_bottom | bottom << 1 | top << 2 | left_top << 3;
                self.cell(case, x, y, &mut closed);
                x += 1;
            }
            self.cell(bottom | top << 3, columns, y, &mut closed);
        }
        self.fragments.clear();
        self.free.clear();
        closed
            .into_iter()
            .map(|line| line.into_iter().map(|p| self.place(p, level)).collect())
            .collect()
    }

    /// Adds the segments of one cell to the lines.
    fn cell(&mut self, case: usize, x: usize, y: usize, closed: &mut Vec<VecDeque<Half>>) {
        for segment in CASES[case] {
            // The cases count from the cell left of and above this one.
            let [from, to] = segment.map(|(dx, dy)| (2 * x as u32 + dx - 2, 2 * y as u32 + dy - 2));
            self.join(from, to, closed);
        }
    }

    fn index(&self, point: Half) -> usize {
        point.1 as usize * 2 * (self.columns + 1) + point.0 as usize
    }

    /// Joins a segment to the fragments it touches.
    fn join(&mut self, from: Half, to: Half, closed: &mut Vec<VecDeque<Half>>) {
        let (start, end) = (self.index(from), self.index(to));
        let before = std::mem::replace(&mut self.ends[start], NONE);
        let after = std::mem::replace(&mut self.starts[end], NONE);
        match (before, after) {
            (NONE, NONE) => {
                let fragment = VecDeque::from([from, to]);
                let number = match self.free.pop() {
                    Some(number) => {
                        self.fragments[number as usize] = fragment;
                        number
                    }
                    None => {
                        self.fragments.push(fragment);
                        self.fragments.len() as u32 - 1
                    }
                };
                self.starts[start] = number;
                self.ends[end] = number;
            }
            (before, NONE) => {
                self.fragments[before as usize].push_back(to);
                self.ends[end] = before;
            }
            (NONE, after) => {
                self.fragments[after as usize].push_front(from);
                self.starts[start] = after;
            }
            (before, after) if before == after => {
                let mut points = self.take(before);
                points.push_back(to);
                closed.push(points);
            }
            (before, after) => {
                let tail = self.take(after);
                let last = *tail.back().expect("a fragment has points");
                let last = self.index(last);
                self.ends[last] = before;
                self.fragments[before as usize].extend(tail);
            }
        }
    }

    fn take(&mut self, number: u32) -> VecDeque<Half> {
        self.free.push(number);
        std::mem::take(&mut self.fragments[number as usize])
    }

    /// Where a line at `level` passes a point: between the two values on
    /// either side of it, or at the grid's edge.
    fn place(&self, (half_x, half_y): Half, level: f64) -> (f64, f64) {
        let (mut x, mut y) = (f64::from(half_x) / 2.0, f64::from(half_y) / 2.0);
        let (column, row) = (half_x as usize / 2, half_y as usize / 2);
        let past = |a: f64, b: f64| (level - a) / (b - a);
        if half_x % 2 == 0 && column > 0 && column < self.columns {
            let at = row * self.columns + column;
            x = x + past(self.values[at - 1], self.values[at]) - 0.5;
        }
        if half_y % 2 == 0 && row > 0 && row < self.rows {
            let at = row * self.columns + column;
            y = y + past(self.values[at - self.columns], self.values[at]) - 0.5;
        }
        (x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines contour-rs traces, whose points and order these must match.
    fn reference(values: &[f64], columns: usize, rows: usize, level: f64) -> Vec<Vec<(f64, f64)>> {
        contour::ContourBuilder::new(columns, rows, true)
            .lines(values, &[level])
            .unwrap()[0]
            .geometry()
            .0
            .iter()
            .map(|line| line.0.iter().map(|c| (c.x, c.y)).collect())
            .collect()
    }

    /// Pseudo-random numbers in 0..1.
    fn random(seed: &mut u64) -> f64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 11) as f64 / (1u64 << 53) as f64
    }

    fn assert_same(values: &[f64], columns: usize, rows: usize, levels: &[f64]) -> usize {
        // One tracer for all levels, as a tile uses it.
        let mut isolines = Isolines::new(values, columns, rows);
        let mut lines = 0;
        for &level in levels {
            let traced = isolines.trace(level);
            assert_eq!(
                traced,
                reference(values, columns, rows, level),
                "level {level} of {columns} by {rows}"
            );
            lines += traced.len();
        }
        lines
    }

    #[test]
    fn hills_trace_as_contour_rs_does() {
        let mut seed = 7;
        for (columns, rows) in [(272, 272), (33, 17), (18, 40)] {
            let hills: Vec<[f64; 4]> = (0..12)
                .map(|_| {
                    [
                        random(&mut seed) * columns as f64,
                        random(&mut seed) * rows as f64,
                        random(&mut seed) * 300.0,
                        4.0 + random(&mut seed) * 30.0,
                    ]
                })
                .collect();
            let values: Vec<f64> = (0..columns * rows)
                .map(|at| {
                    let (x, y) = ((at % columns) as f64, (at / columns) as f64);
                    hills.iter().fold(100.0, |height, [cx, cy, tall, wide]| {
                        height
                            + tall * (-((x - cx).powi(2) + (y - cy).powi(2)) / wide.powi(2)).exp()
                    })
                })
                .collect();
            let levels: Vec<f64> = (0..40).map(|k| f64::from(k) * 10.0 + 50.0).collect();
            assert!(assert_same(&values, columns, rows, &levels) > 10);
        }
    }

    #[test]
    fn noise_and_flat_ground_trace_as_contour_rs_does() {
        let mut seed = 99;
        // Around the block size, and heights equal to a level.
        for columns in [2, 3, 15, 16, 17, 18, 32, 33, 34, 50] {
            for rows in [2, 3, 19] {
                for steps in [2.0, 5.0, 1000.0] {
                    let values: Vec<f64> = (0..columns * rows)
                        .map(|_| (random(&mut seed) * steps).floor())
                        .collect();
                    let levels = [-1.0, 0.0, 1.0, 1.5, steps / 2.0, steps];
                    assert_same(&values, columns, rows, &levels);
                }
                assert_same(&vec![5.0; columns * rows], columns, rows, &[4.0, 5.0, 6.0]);
            }
        }
    }
}
