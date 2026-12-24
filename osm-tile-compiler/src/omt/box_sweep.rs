//! Which segments of a set come near each other, by their boxes.

/// Boxes, `[min x, max x, min y, max y]`, and what finds the pairs of them
/// that meet: the boxes in single precision, four to a block. Rounding keeps
/// the order of two numbers or makes them equal, so boxes that meet do so in
/// single precision too, and the few that only seem to are told apart by the
/// boxes as they were given.
#[derive(Default)]
pub(super) struct BoxSweep {
    boxes: Vec<[f64; 4]>,
    /// The boxes in sweep order: the least x in single precision, then the
    /// index in the low half.
    order: Vec<u64>,
    blocks: Vec<Block>,
}

const LANES: usize = 4;

/// The least and greatest x and the least and greatest y of four boxes, NaN
/// where there is none.
#[derive(Clone, Copy)]
struct Block([[f32; LANES]; 4]);

impl Block {
    /// Writes each side as a whole: read back right after four separate
    /// writes, it would have to wait for them.
    #[inline(always)]
    fn new(boxes: [&[f64; 4]; LANES]) -> Self {
        Self(std::array::from_fn(|side| boxes.map(|b| b[side] as f32)))
    }
}

/// A box to test blocks against.
#[cfg(target_arch = "x86_64")]
struct Target([std::arch::x86_64::__m128; 4]);

#[cfg(target_arch = "x86_64")]
impl Target {
    fn new(b: [f64; 4]) -> Self {
        use std::arch::x86_64::_mm_set1_ps;
        // SAFETY: SSE is part of the x86-64 baseline.
        Self(b.map(|v| unsafe { _mm_set1_ps(v as f32) }))
    }

    /// The lanes of `block` that start no further along x than the target
    /// ends, and those of them that meet it, as bits.
    #[inline(always)]
    fn meets(&self, block: &Block) -> (u32, u32) {
        use std::arch::x86_64::{_mm_and_ps, _mm_cmple_ps, _mm_loadu_ps, _mm_movemask_ps};
        let [from_x, to_x, from_y, to_y] = self.0;
        // SAFETY: SSE is part of the x86-64 baseline, and each side of a
        // block is four `f32`, which `_mm_loadu_ps` reads unaligned.
        unsafe {
            let [min_x, max_x, min_y, max_y] = block.0.each_ref().map(|v| _mm_loadu_ps(v.as_ptr()));
            let begun = _mm_cmple_ps(min_x, to_x);
            let along_x = _mm_and_ps(begun, _mm_cmple_ps(from_x, max_x));
            let along_y = _mm_and_ps(_mm_cmple_ps(min_y, to_y), _mm_cmple_ps(from_y, max_y));
            let meets = _mm_and_ps(along_x, along_y);
            (_mm_movemask_ps(begun) as u32, _mm_movemask_ps(meets) as u32)
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
struct Target([f32; 4]);

#[cfg(not(target_arch = "x86_64"))]
impl Target {
    fn new(b: [f64; 4]) -> Self {
        Self(b.map(|v| v as f32))
    }

    #[inline(always)]
    fn meets(&self, block: &Block) -> (u32, u32) {
        let [min_x, max_x, min_y, max_y] = &block.0;
        let (mut begun, mut meets) = (0, 0);
        for lane in 0..LANES {
            let starts = min_x[lane] <= self.0[1];
            begun |= u32::from(starts) << lane;
            meets |= u32::from(
                starts
                    & (self.0[0] <= max_x[lane])
                    & (min_y[lane] <= self.0[3])
                    & (self.0[2] <= max_y[lane]),
            ) << lane;
        }
        (begun, meets)
    }
}

/// The box of a segment.
pub(super) fn segment_box(a: [f64; 2], b: [f64; 2]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[0].max(b[0]),
        a[1].min(b[1]),
        a[1].max(b[1]),
    ]
}

impl BoxSweep {
    pub(super) fn new(boxes: impl Iterator<Item = [f64; 4]>) -> Self {
        Self {
            boxes: boxes.collect(),
            ..Self::default()
        }
    }

    pub(super) fn clear(&mut self) {
        self.boxes.clear();
    }

    pub(super) fn push(&mut self, b: [f64; 4]) {
        self.boxes.push(b);
    }

    /// Whether two boxes come within `tolerance` of each other.
    fn meet(&self, a: usize, b: usize, tolerance: f64) -> bool {
        let (a, b) = (&self.boxes[a], &self.boxes[b]);
        a[1] + tolerance >= b[0]
            && b[1] >= a[0] - tolerance
            && a[3] + tolerance >= b[2]
            && b[3] >= a[2] - tolerance
    }

    /// `visit(i, j)` for every pair of boxes within `tolerance` of each
    /// other, until it gives `None`: in the order JTS's `MCIndexNoder` meets
    /// them here, by least x and equal ones by index, and `i` before `j`.
    pub(super) fn sweep(
        &mut self,
        tolerance: f64,
        mut visit: impl FnMut(usize, usize) -> Option<()>,
    ) -> Option<()> {
        self.sort();
        self.fill_blocks();
        for (position, &i) in self.order.iter().enumerate() {
            let i = i as u32 as usize;
            let [min_x, max_x, min_y, max_y] = self.boxes[i];
            let target = Target::new([
                min_x - tolerance,
                max_x + tolerance,
                min_y - tolerance,
                max_y + tolerance,
            ]);
            let next = position + 1;
            let mut later = u32::MAX << (next % LANES);
            for (k, block) in self.blocks.iter().enumerate().skip(next / LANES) {
                let (begun, meets) = target.meets(block);
                let mut meets = meets & later;
                while meets != 0 {
                    let lane = meets.trailing_zeros() as usize;
                    meets &= meets - 1;
                    let j = self.order[k * LANES + lane] as u32 as usize;
                    if self.meet(i, j, tolerance) {
                        visit(i, j)?;
                    }
                }
                // The boxes after one that starts past the target do too.
                if begun >> (LANES - 1) == 0 {
                    break;
                }
                later = u32::MAX;
            }
        }
        Some(())
    }

    /// `visit(i, j)` for every pair of boxes that meet, until it gives
    /// `None`, in whichever order is found faster; `i` is the one that
    /// `sweep` meets first.
    pub(super) fn pairs(&mut self, visit: impl FnMut(usize, usize) -> Option<()>) -> Option<()> {
        self.pairs_but(|_| false, visit)
    }

    /// [`pairs`](Self::pairs), where `visit` has nothing to do for the box
    /// `i` and the one after it if `skip(i)`: it may not be told of them.
    pub(super) fn pairs_but(
        &mut self,
        skip: impl Fn(usize) -> bool,
        mut visit: impl FnMut(usize, usize) -> Option<()>,
    ) -> Option<()> {
        // Testing each with each costs less than sorting up to about here.
        const UNSORTED: usize = 32;
        let count = self.boxes.len();
        if count > UNSORTED {
            return self.sweep(0.0, visit);
        }
        self.fill_blocks_unsorted();
        (1..count).try_for_each(|next| {
            let from = next + usize::from(skip(next - 1));
            self.meeting(next - 1, from, &mut visit)
        })
    }

    /// [`pairs`](Self::pairs) of a box before `split` and one that is not.
    pub(super) fn pairs_across(
        &mut self,
        split: usize,
        mut visit: impl FnMut(usize, usize) -> Option<()>,
    ) -> Option<()> {
        const UNSORTED: usize = 512;
        let count = self.boxes.len();
        if count > UNSORTED {
            return self.sweep(0.0, |i, j| {
                if (i < split) == (j < split) {
                    return Some(());
                }
                visit(i, j)
            });
        }
        self.fill_blocks_unsorted();
        (0..split).try_for_each(|i| self.meeting(i, split, &mut visit))
    }

    /// `visit(i, j)`, or `visit(j, i)` if `sweep` meets `j` first, for every
    /// `j` from `others` on whose box meets that of `i`, which is before them.
    /// The blocks have to be in the order of the boxes.
    #[inline(always)]
    fn meeting(
        &self,
        i: usize,
        others: usize,
        visit: &mut impl FnMut(usize, usize) -> Option<()>,
    ) -> Option<()> {
        let b = &self.boxes[i];
        let target = Target::new(*b);
        let mut within = u32::MAX << (others % LANES);
        for (k, block) in self.blocks.iter().enumerate().skip(others / LANES) {
            let mut meets = target.meets(block).1 & within;
            while meets != 0 {
                let j = k * LANES + meets.trailing_zeros() as usize;
                meets &= meets - 1;
                if self.meet(i, j, 0.0) {
                    if self.boxes[j][0].total_cmp(&b[0]).is_lt() {
                        visit(j, i)?;
                    } else {
                        visit(i, j)?;
                    }
                }
            }
            within = u32::MAX;
        }
        Some(())
    }

    fn fill_blocks_unsorted(&mut self) {
        self.order.clear();
        self.order.extend(0..self.boxes.len() as u64);
        self.fill_blocks();
    }

    fn sort(&mut self) {
        // `f32::total_cmp` as the order of an integer.
        let key = |v: f32| {
            let bits = v.to_bits() as i32;
            (bits ^ (((bits >> 31) as u32) >> 1) as i32) as u32 ^ (1 << 31)
        };
        self.order.clear();
        self.order.extend(
            self.boxes
                .iter()
                .zip(0_u64..)
                .map(|(b, i)| u64::from(key(b[0] as f32)) << 32 | i),
        );
        self.order.sort_unstable();
        // Those that are equal only in single precision, few and next to
        // each other.
        let least = |k: u64| self.boxes[k as u32 as usize][0];
        for end in 1..self.order.len() {
            let mut at = end;
            while at > 0 && self.order[at - 1] >> 32 == self.order[at] >> 32 {
                let (before, after) = (self.order[at - 1], self.order[at]);
                let order = least(before).total_cmp(&least(after));
                if order.then((before as u32).cmp(&(after as u32))).is_lt() {
                    break;
                }
                self.order.swap(at - 1, at);
                at -= 1;
            }
        }
    }

    fn fill_blocks(&mut self) {
        const NONE: &[f64; 4] = &[f64::NAN; 4];
        let of = |&k: &u64| &self.boxes[k as u32 as usize];
        let (whole, rest) = self.order.as_chunks::<LANES>();
        self.blocks.clear();
        self.blocks
            .extend(whole.iter().map(|four| Block::new(four.each_ref().map(of))));
        if !rest.is_empty() {
            let last = std::array::from_fn(|lane| rest.get(lane).map_or(NONE, of));
            self.blocks.push(Block::new(last));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Pairs = Vec<(usize, usize)>;

    #[test]
    fn every_search_finds_the_pairs_of_a_plain_loop() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |range: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % range
        };
        let mut found = 0;
        for round in 0..3000 {
            // Coordinates that are often equal, or only so in single
            // precision, on both sides of zero.
            let mut coordinate = || {
                let whole = random(40) as f64 - 15.0;
                whole + [0.0, 0.25, 1e-9, -1e-9][random(4) as usize]
            };
            // Now and then more than `pairs_across` takes without sorting.
            let count = if round % 300 == 0 { 600 } else { round % 70 };
            let boxes = (0..count)
                .map(|_| {
                    let (a, b) = ([coordinate(), coordinate()], [coordinate(), coordinate()]);
                    let near = [a[0] + b[0] / 8.0, a[1] + b[1] / 8.0];
                    segment_box(a, if round % 3 == 0 { b } else { near })
                })
                .collect::<Vec<_>>();
            let mut order = (0..count).collect::<Vec<_>>();
            order.sort_by(|&i, &j| boxes[i][0].total_cmp(&boxes[j][0]));
            for tolerance in [0.0, 0.01] {
                let mut expected = Vec::new();
                for (position, &i) in order.iter().enumerate() {
                    for &j in &order[position + 1..] {
                        let (a, b) = (boxes[i], boxes[j]);
                        if b[0] <= a[1] + tolerance
                            && b[2] <= a[3] + tolerance
                            && b[3] >= a[2] - tolerance
                        {
                            expected.push((i, j));
                        }
                    }
                }
                found += expected.len();
                let mut sweep = BoxSweep::new(boxes.iter().copied());
                let mut swept = Vec::new();
                sweep.sweep(tolerance, |i, j| {
                    swept.push((i, j));
                    Some(())
                });
                assert_eq!(swept, expected, "round {round}");
                if tolerance > 0.0 {
                    continue;
                }
                expected.sort_unstable();
                let sorted = |search: &mut dyn FnMut(&mut Pairs)| {
                    let mut pairs = Pairs::new();
                    search(&mut pairs);
                    pairs.sort_unstable();
                    pairs
                };
                let all = sorted(&mut |to| {
                    sweep.pairs(|i, j| {
                        to.push((i, j));
                        Some(())
                    });
                });
                assert_eq!(all, expected, "round {round}");
                // Every third box and the next one are not looked for.
                let skip = |i: usize| i.is_multiple_of(3);
                let skipped = |&(i, j): &(usize, usize)| i.abs_diff(j) == 1 && skip(i.min(j));
                let mut most = sorted(&mut |to| {
                    sweep.pairs_but(skip, |i, j| {
                        to.push((i, j));
                        Some(())
                    });
                });
                most.retain(|pair| !skipped(pair));
                expected.retain(|pair| !skipped(pair));
                assert_eq!(most, expected, "round {round}");
                let split = count * (round % 5) / 4;
                let split = split.min(count);
                let across = sorted(&mut |to| {
                    sweep.pairs_across(split, |i, j| {
                        to.push((i, j));
                        Some(())
                    });
                });
                let mut expected = all;
                expected.retain(|&(i, j)| (i < split) != (j < split));
                assert_eq!(across, expected, "round {round}");
            }
        }
        assert!(found > 100_000, "{found}");
    }

    #[test]
    fn a_search_stops_where_it_is_told_to() {
        let boxes = |count| BoxSweep::new((0..count).map(|_| [0.0, 1.0, 0.0, 1.0]));
        for (count, across) in [(20, false), (40, false), (40, true), (600, true)] {
            let mut visits = 0;
            let visit = |_, _| {
                visits += 1;
                (visits < 7).then_some(())
            };
            let end = if across {
                boxes(count).pairs_across(5, visit)
            } else {
                boxes(count).pairs(visit)
            };
            assert_eq!((end, visits), (None, 7));
        }
    }
}
