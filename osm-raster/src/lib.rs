//! A pure-Rust raster pipeline for osm-tile-compiler.
//!
//! - [`crs`]: coordinate systems (EPSG codes, PROJ strings, WKT, PROJJSON)
//!   and point reprojection, shared with the vector data layers.
//! - With the `raster` feature: Cloud Optimized GeoTIFFs read from files or
//!   over HTTP ([`source`]), warped to Web Mercator tiles ([`warp`]), and
//!   written as Terrarium or Mapbox Terrain-RGB raster-dem tiles in PMTiles
//!   or MBTiles ([`dem`]), with contour lines ([`contour`]), hillshade
//!   ([`hillshade`]) and reprojection to a Web Mercator COG ([`reproject`]).
//!   Sources overlap first wins or blended ([`warp`]), and ellipsoidal
//!   heights move onto the geoid ([`vertical`]).
//!
//! Nothing here links GDAL or PROJ.

pub mod crs;

#[cfg(feature = "raster")]
pub mod contour;

#[cfg(feature = "raster")]
pub mod cog;

#[cfg(feature = "raster")]
pub mod archive;
#[cfg(feature = "raster")]
pub mod dem;
#[cfg(feature = "raster")]
pub mod encode;
#[cfg(feature = "raster")]
mod http;
#[cfg(feature = "raster")]
mod isolines;
#[cfg(feature = "raster")]
pub mod mercator;
#[cfg(feature = "raster")]
pub mod reproject;
#[cfg(feature = "raster")]
pub mod source;
#[cfg(feature = "raster")]
pub mod vertical;
#[cfg(feature = "raster")]
pub mod warp;

/// The error every raster operation returns: what failed, in words.
#[cfg(feature = "raster")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterError(pub String);

#[cfg(feature = "raster")]
impl std::fmt::Display for RasterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(feature = "raster")]
impl std::error::Error for RasterError {}

#[cfg(feature = "raster")]
impl From<String> for RasterError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

#[cfg(feature = "raster")]
impl From<&str> for RasterError {
    fn from(message: &str) -> Self {
        Self(message.to_string())
    }
}

#[cfg(feature = "raster")]
pub type Result<T> = std::result::Result<T, RasterError>;
