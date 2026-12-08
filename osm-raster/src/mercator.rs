//! The Web Mercator tile grid (WebMercatorQuad, XYZ numbering: y grows
//! southwards).

use crate::crs::{MERCATOR_RADIUS, lonlat_to_mercator, mercator_to_lonlat};

/// Half the width of the Web Mercator square, in metres.
pub const EXTENT: f64 = std::f64::consts::PI * MERCATOR_RADIUS;
/// The highest zoom the pipeline writes.
pub const MAX_ZOOM: u8 = 24;

/// One tile of the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tile {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl Tile {
    pub const fn new(z: u8, x: u32, y: u32) -> Self {
        Self { z, x, y }
    }

    /// The width of a tile of this zoom, in metres.
    pub fn size_m(z: u8) -> f64 {
        2.0 * EXTENT / f64::from(1u32 << z)
    }

    /// The tile's extent in Web Mercator metres: `[west, south, east, north]`.
    pub fn bounds(self) -> [f64; 4] {
        let size = Self::size_m(self.z);
        let west = -EXTENT + f64::from(self.x) * size;
        let north = EXTENT - f64::from(self.y) * size;
        [west, north - size, west + size, north]
    }

    /// The four tiles one zoom deeper, in the order top left, top right,
    /// bottom left, bottom right.
    pub fn children(self) -> [Tile; 4] {
        let (z, x, y) = (self.z + 1, self.x * 2, self.y * 2);
        [
            Tile::new(z, x, y),
            Tile::new(z, x + 1, y),
            Tile::new(z, x, y + 1),
            Tile::new(z, x + 1, y + 1),
        ]
    }

    /// The tile one zoom up that holds this one.
    pub fn parent(self) -> Option<Tile> {
        (self.z > 0).then(|| Tile::new(self.z - 1, self.x / 2, self.y / 2))
    }

    /// The PMTiles tile id: zooms in order, the Hilbert curve within one.
    pub fn pmtiles_id(self) -> u64 {
        let mut acc = 0u64;
        for z in 0..self.z {
            acc += 1u64 << (2 * z);
        }
        let n = 1u64 << self.z;
        let (mut x, mut y) = (u64::from(self.x), u64::from(self.y));
        let mut d = 0u64;
        let mut s = n / 2;
        while s > 0 {
            let rx = u64::from(x & s > 0);
            let ry = u64::from(y & s > 0);
            d += s * s * ((3 * rx) ^ ry);
            // Rotate the quadrant.
            if ry == 0 {
                if rx == 1 {
                    x = n - 1 - x;
                    y = n - 1 - y;
                }
                std::mem::swap(&mut x, &mut y);
            }
            s /= 2;
        }
        acc + d
    }
}

impl std::fmt::Display for Tile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.z, self.x, self.y)
    }
}

/// The tiles of zoom `z` that a Web Mercator box touches, as inclusive
/// ranges `(x0, y0, x1, y1)`; `None` when the box is empty or outside the
/// grid.
pub fn tile_range(bounds: [f64; 4], z: u8) -> Option<(u32, u32, u32, u32)> {
    let [west, south, east, north] = bounds;
    if !(west < east && south < north) {
        return None;
    }
    let size = Tile::size_m(z);
    let n = 1i64 << z;
    let col = |x: f64| (((x + EXTENT) / size).floor() as i64).clamp(0, n - 1) as u32;
    let row = |y: f64| (((EXTENT - y) / size).floor() as i64).clamp(0, n - 1) as u32;
    if east <= -EXTENT || west >= EXTENT || north <= -EXTENT || south >= EXTENT {
        return None;
    }
    // A box that ends exactly on a tile edge does not touch the next tile.
    let east_edge = east - size * 1e-9;
    let south_edge = south + size * 1e-9;
    Some((col(west), row(north), col(east_edge), row(south_edge)))
}

/// The zoom whose pixels, at `tile_size` pixels a tile, are as fine as
/// `resolution_m` Web Mercator metres or finer.
pub fn zoom_for_resolution(resolution_m: f64, tile_size: u32) -> u8 {
    if resolution_m.is_nan() || resolution_m <= 0.0 {
        return 0;
    }
    let zoom = (2.0 * EXTENT / (f64::from(tile_size) * resolution_m)).log2();
    // A hair of tolerance so that a source already on the grid of a zoom
    // does not round up to the next one.
    (zoom - 1e-6).ceil().clamp(0.0, f64::from(MAX_ZOOM)) as u8
}

/// A Web Mercator box as WGS84 `[west, south, east, north]`.
pub fn bounds_to_lonlat(bounds: [f64; 4]) -> [f64; 4] {
    let (west, south) = mercator_to_lonlat(bounds[0], bounds[1]);
    let (east, north) = mercator_to_lonlat(bounds[2], bounds[3]);
    [west, south, east, north]
}

/// A WGS84 box as Web Mercator, clamped to the grid.
pub fn bounds_from_lonlat(bounds: [f64; 4]) -> [f64; 4] {
    let (west, south) = lonlat_to_mercator(bounds[0], bounds[1]);
    let (east, north) = lonlat_to_mercator(bounds[2], bounds[3]);
    [
        west.max(-EXTENT),
        south.max(-EXTENT),
        east.min(EXTENT),
        north.min(EXTENT),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_ranges_agree() {
        let tile = Tile::new(12, 2263, 1395);
        let b = tile.bounds();
        assert_eq!(tile_range(b, 12), Some((2263, 1395, 2263, 1395)));
        assert_eq!(tile_range(b, 13), Some((4526, 2790, 4527, 2791)));
        assert_eq!(
            Tile::new(0, 0, 0).bounds(),
            [-EXTENT, -EXTENT, EXTENT, EXTENT]
        );
    }

    #[test]
    fn pmtiles_ids_match_the_spec() {
        // From the PMTiles specification's examples.
        assert_eq!(Tile::new(0, 0, 0).pmtiles_id(), 0);
        assert_eq!(Tile::new(1, 0, 0).pmtiles_id(), 1);
        assert_eq!(Tile::new(1, 0, 1).pmtiles_id(), 2);
        assert_eq!(Tile::new(1, 1, 1).pmtiles_id(), 3);
        assert_eq!(Tile::new(1, 1, 0).pmtiles_id(), 4);
        assert_eq!(Tile::new(2, 0, 0).pmtiles_id(), 5);
        for (z, x, y) in [(12, 2263, 1395), (5, 17, 10), (14, 9000, 5600)] {
            let ours = Tile::new(z, x, y).pmtiles_id();
            let theirs = pmtiles::TileId::from(pmtiles::TileCoord::new(z, x, y).unwrap()).value();
            assert_eq!(ours, theirs, "{z}/{x}/{y}");
        }
    }

    #[test]
    fn zooms_follow_resolution() {
        // A 30 m DEM wants z12 at 512 px, a 1 m one z17.
        assert_eq!(zoom_for_resolution(30.0, 512), 12);
        assert_eq!(zoom_for_resolution(1.0, 512), 17);
        assert_eq!(zoom_for_resolution(Tile::size_m(10) / 512.0, 512), 10);
    }
}
