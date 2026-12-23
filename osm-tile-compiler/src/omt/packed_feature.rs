//! Features that wait for the end of the read stage (river members, transit
//! stops), packed into their bytes. The profile holds every one of an
//! extract's until all OSM sources are read, and a `Feature` spreads over
//! dozens of allocations: on a continent they came to more than a gibibyte.
use super::record_codec::{Reader, put_varint, put_zigzag};
use super::types::Feature;
use geo_types::{Coord, Geometry, LineString, MultiLineString, Point};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// A feature in as few bytes as its parts allow; [`Self::unpack`] gives back
/// the same feature, bit for bit.
#[derive(Debug)]
pub(super) struct PackedFeature(Form);

#[derive(Debug)]
enum Form {
    Packed(Box<[u8]>),
    /// A feature with a geometry or an attribute the packed form has no
    /// place for.
    Whole(Box<Feature>),
}

impl PackedFeature {
    pub(super) fn new(feature: Feature) -> Self {
        let mut out = Vec::new();
        Self(match pack(&feature, &mut out) {
            Some(()) => Form::Packed(out.into_boxed_slice()),
            None => Form::Whole(Box::new(feature)),
        })
    }

    pub(super) fn unpack(self) -> Feature {
        match self.0 {
            Form::Packed(bytes) => {
                unpack(&mut Reader::new(&bytes)).expect("written by PackedFeature::new")
            }
            Form::Whole(feature) => *feature,
        }
    }
}

const POINT: u8 = 0;
const LINE: u8 = 1;
const LINES: u8 = 2;

const TEXT: u8 = 0;
const UNSIGNED: u8 = 1;
const NEGATIVE: u8 = 2;
const FLOAT: u8 = 3;
const FALSE: u8 = 4;
const TRUE: u8 = 5;
const NULL: u8 = 6;

/// Writes `feature`, or returns `None` when it needs the whole form.
fn pack(feature: &Feature, out: &mut Vec<u8>) -> Option<()> {
    // Every field is named, so that a new one can't be left out.
    let Feature {
        id,
        layer,
        geometry,
        osm_outline_projection,
        world_point,
        attrs,
        attr_minzoom,
        min_zoom,
        max_zoom,
        buffer_pixels,
        min_size,
        min_size_at_max_zoom,
        min_size_source_geometry: None,
        tolerance,
        tolerance_at_max_zoom,
        zoom_bands,
        sort_key,
        grid_size,
        grid_limit,
        grid_max_zoom,
        grid_limits_by_zoom,
        rank,
    } = feature
    else {
        return None;
    };
    // Only landcover and landuse have bands, and they never wait.
    if !zoom_bands.is_empty() {
        return None;
    }
    put_varint(out, *id);
    put_str(out, layer);
    out.push(
        u8::from(*osm_outline_projection)
            | u8::from(*rank) << 1
            | u8::from(world_point.is_some()) << 2,
    );
    if let Some(point) = world_point {
        put_f64(out, point.x);
        put_f64(out, point.y);
    }
    out.extend([*min_zoom, *max_zoom, *grid_max_zoom]);
    for value in [
        buffer_pixels,
        min_size,
        min_size_at_max_zoom,
        tolerance,
        tolerance_at_max_zoom,
        grid_size,
    ] {
        put_f64(out, *value);
    }
    put_zigzag(out, *sort_key);
    put_varint(out, *grid_limit as u64);
    put_varint(out, grid_limits_by_zoom.len() as u64);
    for (zoom, limit) in grid_limits_by_zoom {
        out.push(*zoom);
        put_varint(out, *limit as u64);
    }
    put_varint(out, attrs.len() as u64);
    for (key, value) in attrs {
        put_str(out, key);
        put_value(out, value)?;
    }
    put_varint(out, attr_minzoom.len() as u64);
    for (key, zoom) in attr_minzoom {
        put_str(out, key);
        out.push(*zoom);
    }
    match geometry {
        Geometry::Point(point) => {
            out.push(POINT);
            put_coords(out, std::slice::from_ref(&point.0));
        }
        Geometry::LineString(line) => {
            out.push(LINE);
            put_coords(out, &line.0);
        }
        Geometry::MultiLineString(lines) => {
            out.push(LINES);
            put_varint(out, lines.0.len() as u64);
            for line in &lines.0 {
                put_coords(out, &line.0);
            }
        }
        _ => return None,
    }
    Some(())
}

fn unpack(from: &mut Reader) -> Result<Feature, String> {
    let id = from.varint()?;
    let layer = from.str()?.to_string().into();
    let flags = from.u8()?;
    let world_point = match flags & 4 {
        0 => None,
        _ => Some(Coord {
            x: f64_from(from)?,
            y: f64_from(from)?,
        }),
    };
    let (min_zoom, max_zoom, grid_max_zoom) = (from.u8()?, from.u8()?, from.u8()?);
    let buffer_pixels = f64_from(from)?;
    let min_size = f64_from(from)?;
    let min_size_at_max_zoom = f64_from(from)?;
    let tolerance = f64_from(from)?;
    let tolerance_at_max_zoom = f64_from(from)?;
    let grid_size = f64_from(from)?;
    let sort_key = from.zigzag()?;
    let grid_limit = from.varint()? as usize;
    let grid_limits_by_zoom = (0..from.varint()?)
        .map(|_| Ok((from.u8()?, from.varint()? as usize)))
        .collect::<Result<_, String>>()?;
    let attrs = (0..from.varint()?)
        .map(|_| Ok((from.str()?.to_string().into(), value_from(from)?)))
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    let attr_minzoom = (0..from.varint()?)
        .map(|_| Ok((from.str()?.to_string().into(), from.u8()?)))
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    let geometry = match from.u8()? {
        POINT => Geometry::Point(Point(
            *coords_from(from)?.first().ok_or("a point without one")?,
        )),
        LINE => Geometry::LineString(LineString(coords_from(from)?)),
        _ => Geometry::MultiLineString(MultiLineString(
            (0..from.varint()?)
                .map(|_| coords_from(from).map(LineString))
                .collect::<Result<_, String>>()?,
        )),
    };
    Ok(Feature {
        id,
        layer,
        geometry,
        osm_outline_projection: flags & 1 != 0,
        world_point,
        attrs,
        attr_minzoom,
        min_zoom,
        max_zoom,
        buffer_pixels,
        min_size,
        min_size_at_max_zoom,
        min_size_source_geometry: None,
        tolerance,
        tolerance_at_max_zoom,
        zoom_bands: Cow::Borrowed(&[]),
        sort_key,
        grid_size,
        grid_limit,
        grid_max_zoom,
        grid_limits_by_zoom,
        rank: flags & 2 != 0,
    })
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    put_varint(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

fn put_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn f64_from(from: &mut Reader) -> Result<f64, String> {
    let bytes = from.take(8)?.try_into().map_err(|_| "a short number")?;
    Ok(f64::from_le_bytes(bytes))
}

fn put_value(out: &mut Vec<u8>, value: &Value) -> Option<()> {
    match value {
        Value::String(text) => {
            out.push(TEXT);
            put_str(out, text);
        }
        Value::Number(number) => {
            if let Some(value) = number.as_u64() {
                out.push(UNSIGNED);
                put_varint(out, value);
            } else if let Some(value) = number.as_i64() {
                out.push(NEGATIVE);
                put_zigzag(out, value);
            } else {
                out.push(FLOAT);
                put_f64(out, number.as_f64()?);
            }
        }
        Value::Bool(value) => out.push(if *value { TRUE } else { FALSE }),
        Value::Null => out.push(NULL),
        Value::Array(_) | Value::Object(_) => return None,
    }
    Some(())
}

fn value_from(from: &mut Reader) -> Result<Value, String> {
    Ok(match from.u8()? {
        TEXT => Value::from(from.str()?),
        UNSIGNED => Value::from(from.varint()?),
        NEGATIVE => Value::from(from.zigzag()?),
        FLOAT => Value::from(f64_from(from)?),
        FALSE => Value::Bool(false),
        TRUE => Value::Bool(true),
        _ => Value::Null,
    })
}

/// The 1e-7 degrees OSM stores that `value` was read from, when it is
/// exactly what osm-pbf-ingest turns them into.
fn decimicro(value: f64) -> Option<i64> {
    let units = (value * 1e7).round();
    if units.abs() > f64::from(i32::MAX) {
        return None;
    }
    let units = units as i64;
    (from_decimicro(units).to_bits() == value.to_bits()).then_some(units)
}

fn from_decimicro(units: i64) -> f64 {
    units as f64 * 1e-7
}

/// Writes how many `coords` there are, doubled, plus one when they follow as
/// steps of 1e-7 degrees rather than as they are.
fn put_coords(out: &mut Vec<u8>, coords: &[Coord<f64>]) {
    let (start, count) = (out.len(), coords.len() as u64 * 2);
    put_varint(out, count | 1);
    let mut last = (0, 0);
    for coord in coords {
        let (Some(x), Some(y)) = (decimicro(coord.x), decimicro(coord.y)) else {
            out.truncate(start);
            put_varint(out, count);
            for coord in coords {
                put_f64(out, coord.x);
                put_f64(out, coord.y);
            }
            return;
        };
        put_zigzag(out, x - last.0);
        put_zigzag(out, y - last.1);
        last = (x, y);
    }
}

fn coords_from(from: &mut Reader) -> Result<Vec<Coord<f64>>, String> {
    let count = from.varint()?;
    let (count, steps) = (count / 2, count & 1 == 1);
    let mut last = (0, 0);
    (0..count)
        .map(|_| {
            if !steps {
                return Ok(Coord {
                    x: f64_from(from)?,
                    y: f64_from(from)?,
                });
            }
            last = (last.0 + from.zigzag()?, last.1 + from.zigzag()?);
            Ok(Coord {
                x: from_decimicro(last.0),
                y: from_decimicro(last.1),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::types::ZoomBand;
    use super::*;
    use geo_types::polygon;
    use serde_json::json;

    fn feature(geometry: Geometry<f64>) -> Feature {
        Feature {
            id: 0xffff_ffff_ffff_fff0,
            layer: "waterway".into(),
            geometry,
            osm_outline_projection: true,
            world_point: Some(Coord {
                x: 0.1 + 0.2,
                y: -0.0,
            }),
            attrs: [
                ("name", json!("Wisła")),
                ("empty", json!("")),
                ("zero", json!(0)),
                ("most", json!(u64::MAX)),
                ("least", json!(i64::MIN)),
                ("half", json!(0.5)),
                ("whole", json!(3.0)),
                ("yes", json!(true)),
                ("no", json!(false)),
                ("null", json!(null)),
            ]
            .map(|(key, value)| (key.into(), value))
            .into(),
            attr_minzoom: [("name".into(), 12)].into(),
            min_zoom: 6,
            max_zoom: 16,
            buffer_pixels: 256.0,
            min_size: 0.0,
            min_size_at_max_zoom: 0.0625,
            min_size_source_geometry: None,
            tolerance: 0.1,
            tolerance_at_max_zoom: f64::INFINITY,
            zoom_bands: Cow::Borrowed(&[]),
            sort_key: -7,
            grid_size: 64.0,
            grid_limit: 5,
            grid_max_zoom: 11,
            grid_limits_by_zoom: vec![(8, 4), (9, usize::MAX)],
            rank: true,
        }
    }

    /// `f64`'s debug form is its shortest exact one, and tells -0.0 from 0.0.
    fn assert_round_trips(feature: Feature, packed: bool) {
        let before = format!("{feature:?}");
        let form = PackedFeature::new(feature);
        assert_eq!(matches!(form.0, Form::Packed(_)), packed);
        assert_eq!(format!("{:?}", form.unpack()), before);
    }

    fn osm(x: i32, y: i32) -> Coord<f64> {
        Coord {
            x: x as f64 * 1e-7,
            y: y as f64 * 1e-7,
        }
    }

    #[test]
    fn features_come_back_as_they_were() {
        let line = LineString(vec![
            osm(190_000_001, -500_000_003),
            osm(190_000_101, 499_999_999),
            osm(-1_800_000_000, 0),
        ]);
        let odd = LineString(vec![
            osm(1, 2),
            Coord {
                x: 0.1 + 0.2,
                y: -0.0,
            },
        ]);
        for geometry in [
            Geometry::Point(Point(osm(190_000_001, 500_000_003))),
            Geometry::Point(Point::new(1.0 / 3.0, f64::MAX)),
            Geometry::LineString(line.clone()),
            Geometry::LineString(odd.clone()),
            Geometry::LineString(LineString(vec![])),
            Geometry::MultiLineString(MultiLineString(vec![line, odd])),
            Geometry::MultiLineString(MultiLineString(vec![])),
        ] {
            assert_round_trips(feature(geometry), true);
        }
    }

    #[test]
    fn features_the_packed_form_has_no_place_for_stay_whole() {
        let square = polygon![(x: 0., y: 0.), (x: 1., y: 0.), (x: 1., y: 1.), (x: 0., y: 0.)];
        assert_round_trips(feature(square.clone().into()), false);
        let mut list = feature(Point::new(1.0, 2.0).into());
        list.attrs.insert("list".into(), json!([1]));
        assert_round_trips(list, false);
        let mut sized = feature(Point::new(1.0, 2.0).into());
        sized.min_size_source_geometry = Some(square.into());
        assert_round_trips(sized, false);
        let mut banded = feature(Point::new(1.0, 2.0).into());
        banded.zoom_bands = vec![ZoomBand {
            max_zoom: 9,
            min_size: 1.0,
            min_size_at_max_zoom: 0.5,
            tolerance: 0.1,
            tolerance_at_max_zoom: 0.0625,
        }]
        .into();
        assert_round_trips(banded, false);
    }

    #[test]
    fn osm_coordinates_pack_as_steps() {
        for units in [0, 1, -1, 7, 123_456_789, -900_000_000, 1_800_000_000] {
            assert_eq!(decimicro(from_decimicro(units)), Some(units));
        }
        let line = (0..1000).map(|i| osm(190_000_000 + i * 40, 500_000_000 - i * 60));
        let mut out = vec![];
        put_coords(&mut out, &line.collect::<Vec<_>>());
        assert!(out.len() < 3100, "{} bytes", out.len());
    }
}
