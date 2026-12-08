//! Warping sources onto a target grid: a Web Mercator tile, or any grid of
//! any coordinate system.
//!
//! The target-to-source mapping is GDAL's approximate transformer: the exact
//! transform runs on a coarse lattice of target pixels (every 32 by
//! default), and source positions in between are interpolated bilinearly.
//! Where the interpolation strays more than `error_threshold` source pixels
//! from the exact answer at a lattice cell's centre, the lattice is refined.
//! A 512 × 512 tile then takes about 300 exact transforms instead of
//! 262,144, which makes the projection library's speed a minor cost.

use crate::crs::Crs;
use crate::mercator::Tile;
use crate::source::RasterSource;
use crate::{RasterError, Result};

/// How source pixels are combined into a target pixel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resampling {
    Nearest,
    /// The default for elevation.
    #[default]
    Bilinear,
    /// Catmull-Rom cubic convolution, as GDAL's `cubic`.
    Cubic,
}

impl Resampling {
    pub const ALL: [Self; 3] = [Self::Nearest, Self::Bilinear, Self::Cubic];

    pub fn id(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Bilinear => "bilinear",
            Self::Cubic => "cubic",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.id() == id)
    }

    /// Source pixels needed on each side of the sampled position.
    fn radius(self) -> u32 {
        match self {
            Self::Nearest => 1,
            Self::Bilinear => 1,
            Self::Cubic => 2,
        }
    }
}

/// A target grid: `width` × `height` pixels whose top left corner is at
/// `origin` and whose pixels are `pixel` units wide and high (the height
/// negative when rows run southwards), in `crs`.
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    pub origin: (f64, f64),
    pub pixel: (f64, f64),
    pub width: usize,
    pub height: usize,
}

impl Grid {
    /// The grid of a Web Mercator tile `size` pixels wide.
    pub fn tile(tile: Tile, size: usize) -> Self {
        let [west, _, east, north] = tile.bounds();
        let pixel = (east - west) / size as f64;
        Self {
            origin: (west, north),
            pixel: (pixel, -pixel),
            width: size,
            height: size,
        }
    }

    /// The target coordinates of the centre of pixel `(col, row)`.
    fn centre(&self, col: f64, row: f64) -> (f64, f64) {
        (
            self.origin.0 + (col + 0.5) * self.pixel.0,
            self.origin.1 + (row + 0.5) * self.pixel.1,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WarpOptions {
    pub resampling: Resampling,
    /// The largest error, in source pixels, the approximate transformer
    /// accepts. GDAL's default is 0.125; 0 transforms every pixel exactly.
    pub error_threshold: f64,
    /// Read the overview whose pixels are closest to the target's without
    /// being coarser, as GDAL does; `false` always reads full resolution.
    pub use_overviews: bool,
}

impl Default for WarpOptions {
    fn default() -> Self {
        Self {
            resampling: Resampling::Bilinear,
            error_threshold: 0.125,
            use_overviews: true,
        }
    }
}

/// Counters a warp adds to, for reports and benchmarks.
#[derive(Debug, Default, Clone, Copy)]
pub struct WarpStats {
    pub exact_transforms: u64,
    pub pixels_read: u64,
}

/// Warps `sources` onto `grid` of `target`: each target pixel takes the first
/// source, in order, that has a value for it. Pixels no source covers are
/// NaN; `None` when no source covers any.
pub fn warp(
    sources: &[&RasterSource],
    target: &Crs,
    grid: &Grid,
    options: &WarpOptions,
    stats: &mut WarpStats,
) -> Result<Option<Vec<f32>>> {
    let mut out: Option<Vec<f32>> = None;
    let mut empty = grid.width * grid.height;
    for source in sources {
        if empty == 0 {
            break;
        }
        let Some(map) = SourceMap::build(source, target, grid, options.error_threshold, stats)?
        else {
            continue;
        };
        let level = if options.use_overviews {
            pick_level(source, map.scale)
        } else {
            0
        };
        let filled = sample(source, level, &map, grid, options, &mut out, stats)?;
        empty -= filled;
    }
    Ok(out)
}

/// Where each target pixel centre falls in a source's full-resolution
/// pixels, NaN where it does not reproject.
struct SourceMap {
    cols: Vec<f64>,
    rows: Vec<f64>,
    /// Full-resolution source pixels per target pixel.
    scale: f64,
}

impl SourceMap {
    fn build(
        source: &RasterSource,
        target: &Crs,
        grid: &Grid,
        threshold: f64,
        stats: &mut WarpStats,
    ) -> Result<Option<Self>> {
        let level = &source.levels()[0];
        let same = std::mem::discriminant(target) == std::mem::discriminant(source.crs())
            && !matches!(target, Crs::Proj { .. });
        let exact = |col: f64, row: f64, stats: &mut WarpStats| -> (f64, f64) {
            stats.exact_transforms += 1;
            let (x, y) = grid.centre(col, row);
            let point = if same {
                Some((x, y))
            } else {
                target.transform_to(source.crs(), x, y)
            };
            point
                .and_then(|(x, y)| level.to_pixel(x, y))
                .unwrap_or((f64::NAN, f64::NAN))
        };
        let (w, h) = (grid.width, grid.height);
        let mut cols = vec![f64::NAN; w * h];
        let mut rows = vec![f64::NAN; w * h];
        let mut step = 32usize.min(w.max(h).saturating_sub(1).max(1));
        loop {
            if threshold <= 0.0 || step <= 1 {
                for r in 0..h {
                    for c in 0..w {
                        let (sc, sr) = exact(c as f64, r as f64, stats);
                        cols[r * w + c] = sc;
                        rows[r * w + c] = sr;
                    }
                }
                break;
            }
            let lattice = |n: usize| {
                let mut nodes: Vec<usize> = (0..n).step_by(step).collect();
                if *nodes.last().unwrap() != n - 1 {
                    nodes.push(n - 1);
                }
                nodes
            };
            let xs = lattice(w);
            let ys = lattice(h);
            let mut nodes = Vec::with_capacity(xs.len() * ys.len());
            for &y in &ys {
                for &x in &xs {
                    nodes.push(exact(x as f64, y as f64, stats));
                }
            }
            if nodes.iter().any(|(c, r)| !c.is_finite() || !r.is_finite()) {
                // Some of the tile does not reproject (beyond a projection's
                // domain): every pixel exactly.
                step = 1;
                continue;
            }
            // Check each cell's centre against the interpolation.
            let nx = xs.len();
            let mut ok = true;
            'cells: for j in 0..ys.len() - 1 {
                for i in 0..nx - 1 {
                    let (x0, x1, y0, y1) = (xs[i], xs[i + 1], ys[j], ys[j + 1]);
                    if x1 - x0 < 2 && y1 - y0 < 2 {
                        continue;
                    }
                    let (mx, my) = ((x0 + x1) as f64 / 2.0, (y0 + y1) as f64 / 2.0);
                    let truth = exact(mx, my, stats);
                    let a = nodes[j * nx + i];
                    let b = nodes[j * nx + i + 1];
                    let c = nodes[(j + 1) * nx + i];
                    let d = nodes[(j + 1) * nx + i + 1];
                    let guess = ((a.0 + b.0 + c.0 + d.0) / 4.0, (a.1 + b.1 + c.1 + d.1) / 4.0);
                    let error = (guess.0 - truth.0).abs().max((guess.1 - truth.1).abs());
                    if error.is_nan() || error > threshold {
                        ok = false;
                        break 'cells;
                    }
                }
            }
            if !ok {
                step /= 2;
                continue;
            }
            // Interpolate every pixel.
            for j in 0..ys.len() - 1 {
                let (y0, y1) = (ys[j], ys[j + 1]);
                let last_row = j == ys.len() - 2;
                for i in 0..nx - 1 {
                    let (x0, x1) = (xs[i], xs[i + 1]);
                    let last_col = i == nx - 2;
                    let a = nodes[j * nx + i];
                    let b = nodes[j * nx + i + 1];
                    let c = nodes[(j + 1) * nx + i];
                    let d = nodes[(j + 1) * nx + i + 1];
                    let (dx, dy) = ((x1 - x0) as f64, (y1 - y0) as f64);
                    let row_end = if last_row { y1 + 1 } else { y1 };
                    let col_end = if last_col { x1 + 1 } else { x1 };
                    for y in y0..row_end {
                        let ty = (y - y0) as f64 / dy;
                        let left = (a.0 + (c.0 - a.0) * ty, a.1 + (c.1 - a.1) * ty);
                        let right = (b.0 + (d.0 - b.0) * ty, b.1 + (d.1 - b.1) * ty);
                        let row = y * w;
                        for x in x0..col_end {
                            let tx = (x - x0) as f64 / dx;
                            cols[row + x] = left.0 + (right.0 - left.0) * tx;
                            rows[row + x] = left.1 + (right.1 - left.1) * tx;
                        }
                    }
                }
            }
            break;
        }
        // Full-resolution source pixels per target pixel, from the spread of
        // the mapping across the grid.
        let mut finite = 0usize;
        let mut spread = 0.0;
        let probe = |i: usize, j: usize| -> Option<f64> {
            let a = (cols[j * w + i], rows[j * w + i]);
            let b = (cols[j * w + i + 1], rows[j * w + i + 1]);
            let c = (cols[(j + 1) * w + i], rows[(j + 1) * w + i]);
            let dx = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
            let dy = ((c.0 - a.0).powi(2) + (c.1 - a.1).powi(2)).sqrt();
            let s = dx.min(dy);
            s.is_finite().then_some(s)
        };
        if w > 1 && h > 1 {
            for j in [0, (h - 1) / 2, h - 2] {
                for i in [0, (w - 1) / 2, w - 2] {
                    if let Some(s) = probe(i, j) {
                        spread += s;
                        finite += 1;
                    }
                }
            }
        }
        let scale = if finite > 0 {
            spread / finite as f64
        } else {
            1.0
        };
        // Nothing to read when the whole grid falls outside the source.
        let (lw, lh) = (f64::from(level.width), f64::from(level.height));
        let mut inside = false;
        for (&c, &r) in cols.iter().zip(&rows) {
            if c >= -1.0 && r >= -1.0 && c <= lw + 1.0 && r <= lh + 1.0 {
                inside = true;
                break;
            }
        }
        if !inside {
            return Ok(None);
        }
        Ok(Some(Self { cols, rows, scale }))
    }
}

/// The coarsest level whose pixels are no coarser than the target's.
fn pick_level(source: &RasterSource, scale: f64) -> usize {
    let base = f64::from(source.levels()[0].width);
    let mut chosen = 0;
    for (index, level) in source.levels().iter().enumerate().skip(1) {
        let factor = base / f64::from(level.width);
        // A little slack, as GDAL allows, so that a target exactly on an
        // overview's resolution reads that overview.
        if factor <= scale * 1.01 {
            chosen = index;
        }
    }
    chosen
}

/// Samples a source level into the target pixels still empty; returns how
/// many it filled.
fn sample(
    source: &RasterSource,
    level_index: usize,
    map: &SourceMap,
    grid: &Grid,
    options: &WarpOptions,
    out: &mut Option<Vec<f32>>,
    stats: &mut WarpStats,
) -> Result<usize> {
    let level = &source.levels()[level_index];
    let base = &source.levels()[0];
    let fx = f64::from(level.width) / f64::from(base.width);
    let fy = f64::from(level.height) / f64::from(base.height);
    let (lw, lh) = (f64::from(level.width), f64::from(level.height));
    // The window of the level the target needs.
    let radius = f64::from(options.resampling.radius());
    let (mut c0, mut r0, mut c1, mut r1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    let filled_already = out.as_ref();
    for (index, (&c, &r)) in map.cols.iter().zip(&map.rows).enumerate() {
        if !c.is_finite() || filled_already.is_some_and(|o| !o[index].is_nan()) {
            continue;
        }
        let (c, r) = (c * fx, r * fy);
        if c < 0.0 || r < 0.0 || c > lw || r > lh {
            continue;
        }
        c0 = c0.min(c);
        r0 = r0.min(r);
        c1 = c1.max(c);
        r1 = r1.max(r);
    }
    if !(c0 <= c1 && r0 <= r1) {
        return Ok(0);
    }
    let wc0 = (c0 - 0.5 - radius).floor().max(0.0) as u32;
    let wr0 = (r0 - 0.5 - radius).floor().max(0.0) as u32;
    let wc1 = ((c1 - 0.5 + radius).ceil() + 1.0).min(lw) as u32;
    let wr1 = ((r1 - 0.5 + radius).ceil() + 1.0).min(lh) as u32;
    if wc1 <= wc0 || wr1 <= wr0 {
        return Ok(0);
    }
    let (ww, wh) = (wc1 - wc0, wr1 - wr0);
    if u64::from(ww) * u64::from(wh) > 400_000_000 {
        return Err(RasterError(format!(
            "{}: one target grid needs a source window of {ww} × {wh} pixels; the source \
             needs overviews for a target this coarse",
            source.location()
        )));
    }
    let window = source.read_window(level_index, wc0, wr0, ww, wh)?;
    stats.pixels_read += u64::from(ww) * u64::from(wh);
    let window = Window {
        values: &window,
        col0: i64::from(wc0),
        row0: i64::from(wr0),
        width: i64::from(ww),
        height: i64::from(wh),
        level_width: i64::from(level.width),
        level_height: i64::from(level.height),
    };
    let out = out.get_or_insert_with(|| vec![f32::NAN; grid.width * grid.height]);
    let mut filled = 0;
    for (index, value) in out.iter_mut().enumerate() {
        if !value.is_nan() {
            continue;
        }
        let (c, r) = (map.cols[index], map.rows[index]);
        if !c.is_finite() {
            continue;
        }
        let (c, r) = (c * fx, r * fy);
        if c < 0.0 || r < 0.0 || c > lw || r > lh {
            continue;
        }
        let v = match options.resampling {
            Resampling::Nearest => window.nearest(c, r),
            Resampling::Bilinear => window.bilinear(c, r),
            Resampling::Cubic => window.cubic(c, r),
        };
        if !v.is_nan() {
            *value = v;
            filled += 1;
        }
    }
    Ok(filled)
}

/// A window of a level, addressed in the level's pixel coordinates.
struct Window<'a> {
    values: &'a [f32],
    col0: i64,
    row0: i64,
    width: i64,
    height: i64,
    level_width: i64,
    level_height: i64,
}

impl Window<'_> {
    /// The pixel at level coordinates, clamped to the image's edge (pixels
    /// beyond the image repeat its edge, as GDAL samples near borders).
    #[inline]
    fn at(&self, col: i64, row: i64) -> f32 {
        let col = col.clamp(0, self.level_width - 1) - self.col0;
        let row = row.clamp(0, self.level_height - 1) - self.row0;
        if col < 0 || row < 0 || col >= self.width || row >= self.height {
            return f32::NAN;
        }
        self.values[(row * self.width + col) as usize]
    }

    fn nearest(&self, c: f64, r: f64) -> f32 {
        self.at(c.floor() as i64, r.floor() as i64)
    }

    fn bilinear(&self, c: f64, r: f64) -> f32 {
        let (x, y) = (c - 0.5, r - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (tx, ty) = ((x - x0) as f32, (y - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let samples = [
            (self.at(x0, y0), (1.0 - tx) * (1.0 - ty)),
            (self.at(x0 + 1, y0), tx * (1.0 - ty)),
            (self.at(x0, y0 + 1), (1.0 - tx) * ty),
            (self.at(x0 + 1, y0 + 1), tx * ty),
        ];
        let mut sum = 0.0f32;
        let mut weight = 0.0f32;
        for (v, w) in samples {
            if !v.is_nan() && w > 0.0 {
                sum += v * w;
                weight += w;
            }
        }
        if weight > 1e-6 {
            sum / weight
        } else {
            f32::NAN
        }
    }

    fn cubic(&self, c: f64, r: f64) -> f32 {
        let (x, y) = (c - 0.5, r - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (tx, ty) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let wx = catmull_rom(tx);
        let wy = catmull_rom(ty);
        let mut sum = 0.0f64;
        for (j, wyj) in wy.iter().enumerate() {
            let mut row = 0.0f64;
            for (i, wxi) in wx.iter().enumerate() {
                let v = self.at(x0 - 1 + i as i64, y0 - 1 + j as i64);
                if v.is_nan() {
                    // Nodata nearby: fall back to bilinear, which skips it.
                    return self.bilinear(c, r);
                }
                row += f64::from(v) * wxi;
            }
            sum += row * wyj;
        }
        sum as f32
    }
}

/// Weights of the four taps of Catmull-Rom (Keys, a = -0.5) at `t` in [0, 1).
fn catmull_rom(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t3 + t2 - 0.5 * t,
        1.5 * t3 - 2.5 * t2 + 1.0,
        -1.5 * t3 + 2.0 * t2 + 0.5 * t,
        0.5 * t3 - 0.5 * t2,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catmull_rom_weights_sum_to_one() {
        for t in [0.0, 0.25, 0.5, 0.9] {
            let w = catmull_rom(t);
            assert!((w.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        }
        assert_eq!(catmull_rom(0.0), [0.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn bilinear_skips_nodata() {
        let values = [1.0, 3.0, f32::NAN, 5.0];
        let window = Window {
            values: &values,
            col0: 0,
            row0: 0,
            width: 2,
            height: 2,
            level_width: 2,
            level_height: 2,
        };
        // Exactly between the four centres: the three valid ones averaged.
        assert!((window.bilinear(1.0, 1.0) - 3.0).abs() < 1e-6);
        // On a pixel centre: that pixel.
        assert_eq!(window.bilinear(0.5, 0.5), 1.0);
        assert!(window.bilinear(0.5, 1.5).is_nan());
    }
}
