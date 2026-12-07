//! Heights as RGB pixels (Terrarium, Mapbox Terrain-RGB) and those pixels as
//! PNG or lossless WebP images.

use crate::{RasterError, Result};

/// How heights become colours, as MapLibre's raster-dem `encoding` names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DemEncoding {
    /// Mapzen Terrarium: height = (R × 256 + G + B / 256) − 32768, in steps
    /// of 1/256 m from −32768 m.
    #[default]
    Terrarium,
    /// Mapbox Terrain-RGB: height = −10000 + (R × 65536 + G × 256 + B) × 0.1.
    Mapbox,
}

impl DemEncoding {
    pub const ALL: [Self; 2] = [Self::Terrarium, Self::Mapbox];

    /// The identifier MapLibre's `encoding` takes, and the command line.
    pub fn id(self) -> &'static str {
        match self {
            Self::Terrarium => "terrarium",
            Self::Mapbox => "mapbox",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "terrain-rgb" | "terrainrgb" => Some(Self::Mapbox),
            _ => Self::ALL.into_iter().find(|e| e.id() == id),
        }
    }

    /// The colour of a height in metres; NaN (no data) is encoded as 0 m.
    #[inline]
    pub fn encode(self, height: f32) -> [u8; 3] {
        let height = if height.is_finite() {
            f64::from(height)
        } else {
            0.0
        };
        match self {
            Self::Terrarium => {
                let v = ((height + 32768.0) * 256.0)
                    .round()
                    .clamp(0.0, 16_777_215.0) as u32;
                [(v >> 16) as u8, (v >> 8) as u8, v as u8]
            }
            Self::Mapbox => {
                let v = ((height + 10000.0) * 10.0).round().clamp(0.0, 16_777_215.0) as u32;
                [(v >> 16) as u8, (v >> 8) as u8, v as u8]
            }
        }
    }

    /// The height a colour stands for.
    #[inline]
    pub fn decode(self, rgb: [u8; 3]) -> f64 {
        let [r, g, b] = rgb.map(f64::from);
        match self {
            Self::Terrarium => r * 256.0 + g + b / 256.0 - 32768.0,
            Self::Mapbox => -10000.0 + (r * 65536.0 + g * 256.0 + b) * 0.1,
        }
    }
}

/// How finely heights are kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Precision {
    /// Every step the encoding has: 1/256 m for Terrarium, 0.1 m for
    /// Mapbox.
    Full,
    /// A step that grows with the pixel size: about 1/64 of a pixel's
    /// ground width, rounded down to a power of two of the encoding's step.
    /// Heights change by at most half the step, which keeps hillshade and
    /// contours unchanged at the zoom's scale and halves the size of
    /// lossless tiles.
    #[default]
    Auto,
    /// A fixed step in metres.
    Metres(f32),
}

impl Precision {
    /// `auto`, `full` or a number of metres.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            _ => text
                .parse::<f32>()
                .ok()
                .filter(|m| m.is_finite() && *m > 0.0)
                .map(Self::Metres),
        }
    }

    /// The step in metres for pixels `pixel_m` metres wide on the ground;
    /// 0 keeps heights as they are.
    pub fn step(self, encoding: DemEncoding, pixel_m: f64) -> f32 {
        let unit = match encoding {
            DemEncoding::Terrarium => 1.0 / 256.0,
            DemEncoding::Mapbox => 0.1,
        };
        match self {
            Self::Full => 0.0,
            Self::Metres(m) => m,
            Self::Auto => {
                let ideal = pixel_m / 64.0 / unit;
                if ideal.is_nan() || ideal < 2.0 {
                    return 0.0;
                }
                // At most 16 m, so that low zooms keep their mountains.
                let k = ideal.log2().floor().min((16.0 / unit).log2().floor());
                (unit * 2f64.powf(k)) as f32
            }
        }
    }
}

/// Rounds heights to multiples of `step`; NaN stays NaN.
pub fn quantize(heights: &mut [f32], step: f32) {
    if step > 0.0 {
        for h in heights {
            *h = (*h / step).round() * step;
        }
    }
}

/// The image format of the tiles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// PNG, the default: with the pure-Rust encoders it is smaller than
    /// lossless WebP for elevation tiles.
    #[default]
    Png,
    /// Lossless WebP, which MapLibre GL JS and Native read.
    Webp,
}

impl ImageFormat {
    pub const ALL: [Self; 2] = [Self::Png, Self::Webp];

    pub fn id(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Png => "png",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    pub fn pmtiles(self) -> pmtiles::TileType {
        match self {
            Self::Webp => pmtiles::TileType::Webp,
            Self::Png => pmtiles::TileType::Png,
        }
    }

    /// Encodes `size` × `size` pixels of `channels` bytes each (1 grey,
    /// 3 RGB, 4 RGBA).
    pub fn encode(self, pixels: &[u8], size: usize, channels: usize) -> Result<Vec<u8>> {
        debug_assert_eq!(pixels.len(), size * size * channels);
        match self {
            Self::Png => {
                let mut out = Vec::with_capacity(pixels.len() / 2);
                let mut encoder = png::Encoder::new(&mut out, size as u32, size as u32);
                encoder.set_color(match channels {
                    1 => png::ColorType::Grayscale,
                    2 => png::ColorType::GrayscaleAlpha,
                    3 => png::ColorType::Rgb,
                    _ => png::ColorType::Rgba,
                });
                encoder.set_depth(png::BitDepth::Eight);
                encoder.set_compression(png::Compression::Balanced);
                encoder.set_filter(png::Filter::Adaptive);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| RasterError(format!("PNG: {e}")))?;
                writer
                    .write_image_data(pixels)
                    .map_err(|e| RasterError(format!("PNG: {e}")))?;
                writer
                    .finish()
                    .map_err(|e| RasterError(format!("PNG: {e}")))?;
                Ok(out)
            }
            Self::Webp => {
                let mut out = Vec::with_capacity(pixels.len() / 2);
                let (color, data): (image_webp::ColorType, std::borrow::Cow<[u8]>) = match channels
                {
                    1 => (image_webp::ColorType::L8, pixels.into()),
                    2 => (image_webp::ColorType::La8, pixels.into()),
                    3 => (image_webp::ColorType::Rgb8, pixels.into()),
                    _ => (image_webp::ColorType::Rgba8, pixels.into()),
                };
                image_webp::WebPEncoder::new(&mut out)
                    .encode(&data, size as u32, size as u32, color)
                    .map_err(|e| RasterError(format!("WebP: {e}")))?;
                Ok(out)
            }
        }
    }
}

/// Encodes a tile of heights as an RGB image.
pub fn encode_dem(
    heights: &[f32],
    size: usize,
    encoding: DemEncoding,
    format: ImageFormat,
) -> Result<Vec<u8>> {
    let mut pixels = Vec::with_capacity(size * size * 3);
    for &h in heights {
        pixels.extend_from_slice(&encoding.encode(h));
    }
    format.encode(&pixels, size, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_round_trip() {
        for h in [-10.0f32, 0.0, 0.25, 123.4, 2499.0, 8848.86] {
            let t = DemEncoding::Terrarium.decode(DemEncoding::Terrarium.encode(h));
            assert!((t - f64::from(h)).abs() <= 1.0 / 512.0 + 1e-4, "{h} {t}");
            let m = DemEncoding::Mapbox.decode(DemEncoding::Mapbox.encode(h));
            assert!((m - f64::from(h)).abs() <= 0.05 + 1e-4, "{h} {m}");
        }
        // Sea level, as both encodings document it.
        assert_eq!(DemEncoding::Terrarium.encode(0.0), [128, 0, 0]);
        assert_eq!(DemEncoding::Mapbox.encode(0.0), [1, 134, 160]);
        assert_eq!(DemEncoding::Terrarium.encode(f32::NAN), [128, 0, 0]);
    }

    #[test]
    fn precision_follows_pixel_size() {
        // z12 at 50°N: pixels of about 24.6 m, a step of a quarter metre.
        assert_eq!(Precision::Auto.step(DemEncoding::Terrarium, 24.6), 0.25);
        assert_eq!(
            Precision::Auto.step(DemEncoding::Terrarium, 1.0),
            1.0 / 64.0
        );
        assert_eq!(Precision::Auto.step(DemEncoding::Terrarium, 0.1), 0.0);
        assert_eq!(Precision::Auto.step(DemEncoding::Terrarium, 1e6), 16.0);
        assert!((Precision::Auto.step(DemEncoding::Mapbox, 24.6) - 0.2).abs() < 1e-6);
        assert_eq!(Precision::Full.step(DemEncoding::Terrarium, 100.0), 0.0);
        let mut h = [1.3f32, f32::NAN, -0.2];
        quantize(&mut h, 0.25);
        assert_eq!(h[0], 1.25);
        assert!(h[1].is_nan());
        assert_eq!(h[2], -0.25);
    }

    #[test]
    fn images_encode() {
        let heights: Vec<f32> = (0..64 * 64).map(|i| i as f32 * 0.5).collect();
        for format in ImageFormat::ALL {
            let bytes = encode_dem(&heights, 64, DemEncoding::Terrarium, format).unwrap();
            assert!(bytes.len() > 16);
        }
        let webp = encode_dem(&heights, 64, DemEncoding::Terrarium, ImageFormat::Webp).unwrap();
        assert_eq!(&webp[..4], b"RIFF");
        // Lossless: decoding gives the same heights back.
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(&webp)).unwrap();
        let mut rgb = vec![0; decoder.output_buffer_size().unwrap()];
        decoder.read_image(&mut rgb).unwrap();
        for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
            let h = DemEncoding::Terrarium.decode([px[0], px[1], px[2]]);
            assert!((h - f64::from(heights[i])).abs() < 1e-6);
        }
    }
}
