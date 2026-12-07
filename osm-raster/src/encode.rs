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
        let height = if height.is_finite() { f64::from(height) } else { 0.0 };
        match self {
            Self::Terrarium => {
                let v = ((height + 32768.0) * 256.0).round().clamp(0.0, 16_777_215.0) as u32;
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

/// The image format of the tiles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// Lossless WebP, smaller than PNG; MapLibre GL JS and Native read it.
    #[default]
    Webp,
    Png,
}

impl ImageFormat {
    pub const ALL: [Self; 2] = [Self::Webp, Self::Png];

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
                let (color, data): (image_webp::ColorType, std::borrow::Cow<[u8]>) = match channels {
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
        for (i, px) in rgb.chunks_exact(3).enumerate() {
            let h = DemEncoding::Terrarium.decode([px[0], px[1], px[2]]);
            assert!((h - f64::from(heights[i])).abs() < 1e-6);
        }
    }
}
