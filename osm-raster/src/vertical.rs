//! Vertical datums: heights above the WGS84 ellipsoid moved onto the geoid.
//!
//! Copernicus GLO-30 and most national DEMs give orthometric heights,
//! roughly above mean sea level (the geoid). Drone photogrammetry and LiDAR
//! processed against GNSS often give ellipsoidal heights instead, which
//! differ by the geoid undulation N (from -107 m to +86 m worldwide, about
//! +30 to +45 m over Central Europe). A source marked
//! [`VerticalDatum::Ellipsoid`] has N subtracted from its heights, so that
//! it lines up with the others: `H = h - N`.
//!
//! N comes from EGM96, bundled as NGA's 15-minute grid (public domain; see
//! `data/NOTICE`), or from a grid the caller gives: EGM2008 (PROJ's
//! `us_nga_egm08_25.tif`) or a national geoid model as a GeoTIFF of
//! undulations in metres. Either is interpolated bilinearly.

use crate::crs::Crs;
use crate::source::{RasterSource, SourceOptions};
use crate::{RasterError, Result};
use std::io::Read;
use std::sync::{Arc, OnceLock};

/// What a source's heights are measured from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerticalDatum {
    /// The geoid or a national height system: kept as they are.
    #[default]
    Geoid,
    /// The WGS84 (or GRS80) ellipsoid: moved onto the geoid.
    Ellipsoid,
}

impl VerticalDatum {
    pub fn id(self) -> &'static str {
        match self {
            Self::Geoid => "geoid",
            Self::Ellipsoid => "ellipsoid",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "geoid" | "orthometric" => Some(Self::Geoid),
            "ellipsoid" | "ellipsoidal" => Some(Self::Ellipsoid),
            _ => None,
        }
    }
}

/// The bundled EGM96 grid: see `scripts/egm96-grid.py` for its encoding.
const EGM96: &[u8] = include_bytes!("../data/egm96-15.bin");
const EGM96_COLS: usize = 1440;
const EGM96_ROWS: usize = 721;
/// The name the bundled grid goes by in reports.
pub const EGM96_NAME: &str = "EGM96 (15' grid)";

/// A grid of geoid undulations: metres from the ellipsoid up to the geoid.
pub struct Geoid {
    name: String,
    values: Vec<f32>,
    width: usize,
    height: usize,
    /// The top left corner of pixel (0, 0), in `crs`.
    origin: (f64, f64),
    /// Pixel width and height (negative when rows run southwards).
    pixel: (f64, f64),
    crs: Crs,
    /// Whether columns wrap around the globe.
    wrap: bool,
}

impl std::fmt::Debug for Geoid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Geoid")
            .field("name", &self.name)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl Geoid {
    /// The bundled EGM96 15-minute grid, decoded once.
    pub fn egm96() -> Arc<Self> {
        static GRID: OnceLock<Arc<Geoid>> = OnceLock::new();
        GRID.get_or_init(|| Arc::new(decode_egm96())).clone()
    }

    /// A grid read from a GeoTIFF of undulations in metres (band 1), in any
    /// coordinate system its GeoKeys name; usually geographic.
    pub fn open(location: &str) -> Result<Self> {
        let options = SourceOptions {
            block_cache_mib: 64,
            ..SourceOptions::default()
        };
        let source = RasterSource::open(location, &options)?;
        let level = &source.levels()[0];
        let (width, height) = (level.width as usize, level.height as usize);
        if width * height > 400_000_000 {
            return Err(RasterError(format!(
                "{location}: a geoid grid of {width} × {height} points is too large to hold"
            )));
        }
        let values = source.read_window(0, 0, 0, level.width, level.height)?;
        let t = &level.transform;
        let crs = Crs::parse(&source.crs().name()).unwrap_or(Crs::Wgs84);
        let wrap = crs.is_geographic()
            && ((width as f64 * t.pixel_width).abs() - 360.0).abs() < t.pixel_width.abs() * 0.5;
        Ok(Self {
            name: location.to_string(),
            values,
            width,
            height,
            origin: (t.origin_x, t.origin_y),
            pixel: (t.pixel_width, t.pixel_height),
            crs,
            wrap,
        })
    }

    /// `EGM96 (15' grid)` or the path the grid was read from.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The undulation N at a WGS84 point, in metres, bilinear between the
    /// four grid points around it; `None` outside the grid or where it has
    /// no data.
    pub fn undulation(&self, lon: f64, lat: f64) -> Option<f64> {
        let (mut x, y) = if self.crs.is_wgs84() {
            (lon, lat)
        } else {
            self.crs.from_lonlat(lon, lat)?
        };
        if self.wrap {
            // Into the 360° the grid's columns start from.
            x = self.origin.0 + (x - self.origin.0).rem_euclid(360.0);
        }
        // Fractional pixel coordinates, then relative to pixel centres.
        let col = (x - self.origin.0) / self.pixel.0 - 0.5;
        let row = (y - self.origin.1) / self.pixel.1 - 0.5;
        let (w, h) = (self.width as f64, self.height as f64);
        if !(col.is_finite() && row.is_finite()) || row < -0.5 || row > h - 0.5 {
            return None;
        }
        if !self.wrap && (col < -0.5 || col > w - 0.5) {
            return None;
        }
        let (c0, r0) = (col.floor(), row.floor());
        let (tx, ty) = (col - c0, row - r0);
        let (c0, r0) = (c0 as i64, r0 as i64);
        let at = |c: i64, r: i64| -> f32 {
            let r = r.clamp(0, self.height as i64 - 1) as usize;
            let c = if self.wrap {
                c.rem_euclid(self.width as i64) as usize
            } else {
                c.clamp(0, self.width as i64 - 1) as usize
            };
            self.values[r * self.width + c]
        };
        let mut sum = 0.0;
        let mut weight = 0.0;
        for (c, r, w) in [
            (c0, r0, (1.0 - tx) * (1.0 - ty)),
            (c0 + 1, r0, tx * (1.0 - ty)),
            (c0, r0 + 1, (1.0 - tx) * ty),
            (c0 + 1, r0 + 1, tx * ty),
        ] {
            let v = at(c, r);
            if !v.is_nan() && w > 0.0 {
                sum += f64::from(v) * w;
                weight += w;
            }
        }
        (weight > 1e-9).then(|| sum / weight)
    }
}

fn decode_egm96() -> Geoid {
    let n = EGM96_COLS * EGM96_ROWS;
    let mut bytes = Vec::with_capacity(2 * n);
    flate2::read::ZlibDecoder::new(EGM96)
        .read_to_end(&mut bytes)
        .expect("the bundled EGM96 grid decompresses");
    assert_eq!(bytes.len(), 2 * n, "the bundled EGM96 grid's size");
    let (low, high) = bytes.split_at(n);
    // Undo the zigzag, then the differences down each column, then along
    // each row.
    let mut down = vec![0i32; EGM96_COLS];
    let mut values = Vec::with_capacity(n);
    for row in 0..EGM96_ROWS {
        let mut across = 0i32;
        for (col, previous) in down.iter_mut().enumerate() {
            let i = row * EGM96_COLS + col;
            let zigzag = i32::from(u16::from_le_bytes([low[i], high[i]]));
            let delta = (zigzag >> 1) ^ -(zigzag & 1);
            *previous += delta;
            across += *previous;
            values.push(across as f32 / 100.0);
        }
    }
    Geoid {
        name: EGM96_NAME.to_string(),
        values,
        width: EGM96_COLS,
        height: EGM96_ROWS,
        origin: (-180.125, 90.125),
        pixel: (0.25, -0.25),
        crs: Crs::Wgs84,
        wrap: true,
    }
}

/// What is added to a source's heights: a fixed offset, minus the geoid
/// undulation for an ellipsoidal source.
#[derive(Debug, Clone, Default)]
pub struct HeightAdjust {
    pub offset: f64,
    /// Subtracted where given.
    pub geoid: Option<Arc<Geoid>>,
}

impl HeightAdjust {
    /// Whether the adjustment changes nothing.
    pub fn is_identity(&self) -> bool {
        self.offset == 0.0 && self.geoid.is_none()
    }

    /// The amount to add at a WGS84 point; `None` where the geoid grid has
    /// no value.
    pub fn at(&self, lon: f64, lat: f64) -> Option<f64> {
        match &self.geoid {
            None => Some(self.offset),
            Some(geoid) => Some(self.offset - geoid.undulation(lon, lat)?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NGA's test values for EGM96 (the F477 program's README: the model
    /// summed to degree 360 at these points). The 15' grid, interpolated
    /// bilinearly, gives each within 6 cm.
    #[test]
    fn egm96_matches_nga_test_points() {
        let geoid = Geoid::egm96();
        for (lat, lon, n) in [
            (38.628_155, 269.779_155, -31.628),
            (-14.621_217, 305.021_114, -2.969),
            (46.874_319, 102.448_729, -43.575),
            (-23.617_446, 133.874_712, 15.871),
            (38.625_473, 359.999_500, 50.066),
            (-0.466_744, 0.002_300, 17.329),
        ] {
            let lon = if lon > 180.0 { lon - 360.0 } else { lon };
            let got = geoid.undulation(lon, lat).unwrap();
            assert!((got - n).abs() < 0.06, "{lat} {lon}: {got} for {n}");
        }
    }

    #[test]
    fn egm96_covers_the_globe() {
        let geoid = Geoid::egm96();
        // The poles, the antimeridian from both sides, and the grid's range.
        for (lon, lat) in [(0.0, 90.0), (0.0, -90.0), (179.99, 0.0), (-179.99, 0.0)] {
            assert!(geoid.undulation(lon, lat).is_some(), "{lon} {lat}");
        }
        let east = geoid.undulation(179.999, 10.0).unwrap();
        let west = geoid.undulation(-179.999, 10.0).unwrap();
        assert!((east - west).abs() < 0.01, "{east} {west}");
        // The lowest point of the geoid is south of India, about -107 m.
        let low = geoid.undulation(78.75, 4.75).unwrap();
        assert!((-108.0..-100.0).contains(&low), "{low}");
    }

    #[test]
    fn ellipsoidal_heights_go_down_by_the_undulation() {
        let adjust = HeightAdjust {
            offset: -1.5,
            geoid: Some(Geoid::egm96()),
        };
        let n = Geoid::egm96().undulation(19.94, 50.06).unwrap();
        // About 40 m over Kraków.
        assert!((38.0..43.0).contains(&n), "{n}");
        assert!((adjust.at(19.94, 50.06).unwrap() - (-1.5 - n)).abs() < 1e-9);
        assert!(HeightAdjust::default().is_identity());
        assert_eq!(
            VerticalDatum::from_id("ellipsoid"),
            Some(VerticalDatum::Ellipsoid)
        );
    }
}
