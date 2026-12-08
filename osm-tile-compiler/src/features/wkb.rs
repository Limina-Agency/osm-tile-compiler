//! Well-known binary (ISO, little-endian, 2D) for the geometries features
//! carry: what GeoParquet and GeoArrow's `geoarrow.wkb` hold.

use geo_types::{Coord, Geometry, LineString, Polygon};

const POINT: u32 = 1;
const LINE_STRING: u32 = 2;
const POLYGON: u32 = 3;
const MULTI_POINT: u32 = 4;
const MULTI_LINE_STRING: u32 = 5;
const MULTI_POLYGON: u32 = 6;
const GEOMETRY_COLLECTION: u32 = 7;

/// The WKB of `geometry`, appended to `out`. Lines, rectangles and
/// triangles are written as the line strings and polygons they are.
pub fn write_wkb(geometry: &Geometry<f64>, out: &mut Vec<u8>) {
    match geometry {
        Geometry::Point(point) => {
            header(out, POINT);
            coord(out, point.0);
        }
        Geometry::Line(line) => {
            header(out, LINE_STRING);
            count(out, 2);
            coord(out, line.start);
            coord(out, line.end);
        }
        Geometry::LineString(line) => {
            header(out, LINE_STRING);
            coords(out, line);
        }
        Geometry::Polygon(polygon) => {
            header(out, POLYGON);
            rings(out, polygon);
        }
        Geometry::MultiPoint(points) => {
            header(out, MULTI_POINT);
            count(out, points.0.len());
            for point in &points.0 {
                header(out, POINT);
                coord(out, point.0);
            }
        }
        Geometry::MultiLineString(lines) => {
            header(out, MULTI_LINE_STRING);
            count(out, lines.0.len());
            for line in &lines.0 {
                header(out, LINE_STRING);
                coords(out, line);
            }
        }
        Geometry::MultiPolygon(polygons) => {
            header(out, MULTI_POLYGON);
            count(out, polygons.0.len());
            for polygon in &polygons.0 {
                header(out, POLYGON);
                rings(out, polygon);
            }
        }
        Geometry::GeometryCollection(collection) => {
            header(out, GEOMETRY_COLLECTION);
            count(out, collection.0.len());
            for geometry in &collection.0 {
                write_wkb(geometry, out);
            }
        }
        Geometry::Rect(rect) => write_wkb(&Geometry::Polygon(rect.to_polygon()), out),
        Geometry::Triangle(triangle) => write_wkb(&Geometry::Polygon(triangle.to_polygon()), out),
    }
}

/// The WKB of `geometry`.
pub fn to_wkb(geometry: &Geometry<f64>) -> Vec<u8> {
    let mut out = Vec::new();
    write_wkb(geometry, &mut out);
    out
}

/// The GeoParquet / GeoJSON name of the geometry's type, as GeoParquet's
/// `geometry_types` lists them.
pub fn geometry_type_name(geometry: &Geometry<f64>) -> &'static str {
    match geometry {
        Geometry::Point(_) => "Point",
        Geometry::Line(_) | Geometry::LineString(_) => "LineString",
        Geometry::Polygon(_) | Geometry::Rect(_) | Geometry::Triangle(_) => "Polygon",
        Geometry::MultiPoint(_) => "MultiPoint",
        Geometry::MultiLineString(_) => "MultiLineString",
        Geometry::MultiPolygon(_) => "MultiPolygon",
        Geometry::GeometryCollection(_) => "GeometryCollection",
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

fn coords(out: &mut Vec<u8>, line: &LineString<f64>) {
    count(out, line.0.len());
    for &c in &line.0 {
        coord(out, c);
    }
}

fn rings(out: &mut Vec<u8>, polygon: &Polygon<f64>) {
    // An empty polygon has no rings, not one empty ring.
    if polygon.exterior().0.is_empty() {
        count(out, 0);
        return;
    }
    count(out, 1 + polygon.interiors().len());
    coords(out, polygon.exterior());
    for ring in polygon.interiors() {
        coords(out, ring);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{line_string, point, polygon};

    #[test]
    fn writes_iso_wkb_that_the_reader_takes_back() {
        let geometries: Vec<Geometry<f64>> = vec![
            point!(x: 7.42, y: 43.73).into(),
            line_string![(x: 0., y: 0.), (x: 1., y: 1.)].into(),
            polygon![(x: 0., y: 0.), (x: 1., y: 0.), (x: 1., y: 1.), (x: 0., y: 0.)].into(),
            geo_types::MultiPoint::from(vec![(1., 2.), (3., 4.)]).into(),
        ];
        for geometry in geometries {
            let wkb = to_wkb(&geometry);
            let (read, _srid) = crate::data_sources::wkb::parse(&wkb).expect("readable");
            assert_eq!(read, Some(geometry));
        }
        // A point: byte order, type, x, y.
        let wkb = to_wkb(&point!(x: 1.0, y: 2.0).into());
        assert_eq!(wkb.len(), 21);
        assert_eq!(&wkb[..5], &[1, 1, 0, 0, 0]);
        // An empty polygon: byte order, type and no rings.
        let empty = Polygon::new(LineString::new(vec![]), vec![]);
        assert_eq!(to_wkb(&empty.into()), [1, 3, 0, 0, 0, 0, 0, 0, 0]);
    }
}
