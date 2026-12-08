//! The geometry facts GeoPackage blobs and GeoJSON need beside the WKB:
//! type names, envelopes and emptiness.
use geo_types::Geometry;

pub(super) fn type_name(geometry: &Geometry<f64>) -> &'static str {
    match geometry {
        Geometry::Point(_) => "POINT",
        Geometry::LineString(_) | Geometry::Line(_) => "LINESTRING",
        Geometry::Polygon(_) | Geometry::Rect(_) | Geometry::Triangle(_) => "POLYGON",
        Geometry::MultiPoint(_) => "MULTIPOINT",
        Geometry::MultiLineString(_) => "MULTILINESTRING",
        Geometry::MultiPolygon(_) => "MULTIPOLYGON",
        Geometry::GeometryCollection(_) => "GEOMETRYCOLLECTION",
    }
}

/// `[min_x, max_x, min_y, max_y]` of every coordinate, or `None` for an
/// empty geometry.
pub(super) fn envelope(geometry: &Geometry<f64>) -> Option<[f64; 4]> {
    use geo::BoundingRect;
    geometry
        .bounding_rect()
        .map(|rect| [rect.min().x, rect.max().x, rect.min().y, rect.max().y])
}

pub(super) fn is_empty(geometry: &Geometry<f64>) -> bool {
    match geometry {
        Geometry::Point(_) | Geometry::Line(_) | Geometry::Rect(_) | Geometry::Triangle(_) => false,
        Geometry::LineString(line) => line.0.is_empty(),
        Geometry::Polygon(polygon) => polygon.exterior().0.is_empty(),
        Geometry::MultiPoint(multi) => multi.0.is_empty(),
        Geometry::MultiLineString(multi) => multi.0.iter().all(|l| l.0.is_empty()),
        Geometry::MultiPolygon(multi) => multi.0.iter().all(|p| p.exterior().0.is_empty()),
        Geometry::GeometryCollection(collection) => collection.0.iter().all(is_empty),
    }
}

/// The WKB itself is the feature export's, so GeoPackage, GeoParquet and
/// GeoArrow hold the same bytes.
pub(super) use crate::features::wkb::write_wkb as write;
