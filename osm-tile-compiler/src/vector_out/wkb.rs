//! Little-endian ISO WKB (2D), and the envelope GeoPackage blobs carry.
use geo_types::{Coord, Geometry, LineString, Polygon};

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

pub(super) fn write(geometry: &Geometry<f64>, out: &mut Vec<u8>) {
    match geometry {
        Geometry::Point(point) => {
            header(out, 1);
            coord(out, point.0);
        }
        Geometry::Line(line) => {
            header(out, 2);
            count(out, 2);
            coord(out, line.start);
            coord(out, line.end);
        }
        Geometry::LineString(line) => {
            header(out, 2);
            line_string(out, line);
        }
        Geometry::Polygon(polygon) => {
            header(out, 3);
            rings(out, polygon);
        }
        Geometry::Rect(rect) => write(&Geometry::Polygon(rect.to_polygon()), out),
        Geometry::Triangle(triangle) => write(&Geometry::Polygon(triangle.to_polygon()), out),
        Geometry::MultiPoint(multi) => {
            header(out, 4);
            count(out, multi.0.len());
            for point in &multi.0 {
                header(out, 1);
                coord(out, point.0);
            }
        }
        Geometry::MultiLineString(multi) => {
            header(out, 5);
            count(out, multi.0.len());
            for line in &multi.0 {
                header(out, 2);
                line_string(out, line);
            }
        }
        Geometry::MultiPolygon(multi) => {
            header(out, 6);
            count(out, multi.0.len());
            for polygon in &multi.0 {
                header(out, 3);
                rings(out, polygon);
            }
        }
        Geometry::GeometryCollection(collection) => {
            header(out, 7);
            count(out, collection.0.len());
            for geometry in &collection.0 {
                write(geometry, out);
            }
        }
    }
}

fn header(out: &mut Vec<u8>, kind: u32) {
    out.push(1);
    out.extend_from_slice(&kind.to_le_bytes());
}

fn count(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u32).to_le_bytes());
}

fn coord(out: &mut Vec<u8>, c: Coord<f64>) {
    out.extend_from_slice(&c.x.to_le_bytes());
    out.extend_from_slice(&c.y.to_le_bytes());
}

fn line_string(out: &mut Vec<u8>, line: &LineString<f64>) {
    count(out, line.0.len());
    for c in &line.0 {
        coord(out, *c);
    }
}

fn rings(out: &mut Vec<u8>, polygon: &Polygon<f64>) {
    if polygon.exterior().0.is_empty() {
        count(out, 0);
        return;
    }
    count(out, 1 + polygon.interiors().len());
    line_string(out, polygon.exterior());
    for ring in polygon.interiors() {
        line_string(out, ring);
    }
}
