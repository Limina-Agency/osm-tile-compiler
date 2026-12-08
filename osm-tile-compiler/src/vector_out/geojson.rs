//! One RFC 7946 feature collection, written as features arrive.
use super::{LayerSpec, Value};
use geo_types::{Coord, Geometry, LineString, Polygon};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub(super) struct GeoJsonWriter {
    out: BufWriter<File>,
    first: bool,
    line: String,
}

impl GeoJsonWriter {
    pub(super) fn create(path: &Path) -> Result<Self, String> {
        let file = File::create(path).map_err(|e| e.to_string())?;
        let mut out = BufWriter::with_capacity(1 << 20, file);
        out.write_all(b"{\"type\":\"FeatureCollection\",\"features\":[\n")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            out,
            first: true,
            line: String::new(),
        })
    }

    pub(super) fn write(
        &mut self,
        layer: &LayerSpec,
        geometry: &Geometry<f64>,
        values: &[Value],
    ) -> Result<(), String> {
        let line = &mut self.line;
        line.clear();
        if !self.first {
            line.push_str(",\n");
        }
        self.first = false;
        line.push_str("{\"type\":\"Feature\",\"properties\":{");
        let mut first = true;
        for (column, value) in layer.columns.iter().zip(values) {
            if matches!(value, Value::Null | Value::Blob(_)) {
                continue;
            }
            if !first {
                line.push(',');
            }
            first = false;
            json_string(line, &column.name);
            line.push(':');
            match value {
                Value::Null | Value::Blob(_) => unreachable!(),
                Value::Integer(v) => {
                    let _ = write!(line, "{v}");
                }
                Value::Real(v) if v.is_finite() => {
                    let _ = write!(line, "{v}");
                }
                Value::Real(_) => line.push_str("null"),
                Value::Text(v) => json_string(line, v),
                Value::Boolean(v) => line.push_str(if *v { "true" } else { "false" }),
            }
        }
        line.push_str("},\"geometry\":");
        if super::wkb::is_empty(geometry) {
            line.push_str("null");
        } else {
            write_geometry(line, geometry);
        }
        line.push('}');
        self.out
            .write_all(line.as_bytes())
            .map_err(|e| e.to_string())
    }

    pub(super) fn finish(mut self) -> Result<(), String> {
        self.out.write_all(b"\n]}\n").map_err(|e| e.to_string())?;
        let file = self.out.into_inner().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())
    }
}

fn json_string(out: &mut String, text: &str) {
    // serde_json escapes exactly as JSON requires.
    out.push_str(&serde_json::to_string(text).expect("a string serializes"));
}

fn coord(out: &mut String, c: Coord<f64>) {
    let _ = write!(out, "[{},{}]", c.x, c.y);
}

fn line_string(out: &mut String, line: &LineString<f64>) {
    out.push('[');
    for (i, c) in line.0.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        coord(out, *c);
    }
    out.push(']');
}

/// RFC 7946 wants exterior rings counterclockwise and holes clockwise.
fn polygon(out: &mut String, polygon: &Polygon<f64>) {
    use geo::orient::{Direction, Orient};
    let oriented = polygon.orient(Direction::Default);
    out.push('[');
    line_string(out, oriented.exterior());
    for ring in oriented.interiors() {
        out.push(',');
        line_string(out, ring);
    }
    out.push(']');
}

fn list<T>(out: &mut String, items: &[T], mut each: impl FnMut(&mut String, &T)) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        each(out, item);
    }
    out.push(']');
}

fn write_geometry(out: &mut String, geometry: &Geometry<f64>) {
    match geometry {
        Geometry::Point(p) => {
            out.push_str("{\"type\":\"Point\",\"coordinates\":");
            coord(out, p.0);
        }
        Geometry::Line(l) => {
            return write_geometry(
                out,
                &Geometry::LineString(LineString::from(vec![l.start, l.end])),
            );
        }
        Geometry::LineString(l) => {
            out.push_str("{\"type\":\"LineString\",\"coordinates\":");
            line_string(out, l);
        }
        Geometry::Polygon(p) => {
            out.push_str("{\"type\":\"Polygon\",\"coordinates\":");
            polygon(out, p);
        }
        Geometry::Rect(r) => return write_geometry(out, &Geometry::Polygon(r.to_polygon())),
        Geometry::Triangle(t) => return write_geometry(out, &Geometry::Polygon(t.to_polygon())),
        Geometry::MultiPoint(m) => {
            out.push_str("{\"type\":\"MultiPoint\",\"coordinates\":");
            list(out, &m.0, |out, p| coord(out, p.0));
        }
        Geometry::MultiLineString(m) => {
            out.push_str("{\"type\":\"MultiLineString\",\"coordinates\":");
            list(out, &m.0, line_string);
        }
        Geometry::MultiPolygon(m) => {
            out.push_str("{\"type\":\"MultiPolygon\",\"coordinates\":");
            list(out, &m.0, polygon);
        }
        Geometry::GeometryCollection(c) => {
            out.push_str("{\"type\":\"GeometryCollection\",\"geometries\":");
            list(out, &c.0, write_geometry);
        }
    }
    out.push('}');
}
