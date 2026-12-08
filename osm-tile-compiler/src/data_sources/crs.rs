//! Coordinate systems of data inputs, and reprojection to WGS84.
//!
//! The parsing and the point transforms live in `osm_raster::crs`, which the
//! raster pipeline shares; this adds reprojection of whole geometries.

use geo_types::{Coord, Geometry};
pub(crate) use osm_raster::crs::Crs;

/// Reprojects whole geometries to WGS84.
pub(crate) trait ToWgs84 {
    /// The geometry in WGS84 degrees; `None` when a point cannot be
    /// reprojected.
    fn to_wgs84(&self, geometry: Geometry<f64>) -> Option<Geometry<f64>>;
}

impl ToWgs84 for Crs {
    fn to_wgs84(&self, geometry: Geometry<f64>) -> Option<Geometry<f64>> {
        use geo::MapCoords;
        match self {
            Crs::Wgs84 => Some(geometry),
            Crs::WebMercator => Some(geometry.map_coords(|c| {
                let (x, y) = osm_raster::crs::mercator_to_lonlat(c.x, c.y);
                Coord { x, y }
            })),
            #[allow(unreachable_patterns)]
            _ => geometry
                .try_map_coords(|c| {
                    self.to_lonlat(c.x, c.y)
                        .map(|(x, y)| Coord { x, y })
                        .ok_or(())
                })
                .ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_mercator_inverts_exactly() {
        let geometry = Geometry::Point(geo_types::Point::new(2_226_389.8158654715, 0.0));
        let Some(Geometry::Point(p)) = Crs::WebMercator.to_wgs84(geometry) else {
            panic!()
        };
        assert!((p.x() - 20.0).abs() < 1e-9 && p.y().abs() < 1e-9);
    }

    #[cfg(feature = "reproject")]
    #[test]
    fn epsg_codes_reproject() {
        // Poland's CS92 (EPSG:2180) on its central meridian, 19°E, at 50°N.
        let crs = Crs::parse("EPSG:2180").unwrap();
        let point = Geometry::Point(geo_types::Point::new(500_000.0, 236_968.449));
        let Some(Geometry::Point(p)) = crs.to_wgs84(point) else {
            panic!()
        };
        assert!((p.x() - 19.0).abs() < 1e-7, "{p:?}");
        assert!((p.y() - 50.0).abs() < 1e-7, "{p:?}");
    }
}
