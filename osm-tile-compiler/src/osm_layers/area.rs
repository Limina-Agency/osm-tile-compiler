//! The area a run keeps objects from: a box or a polygon, and the boxes of
//! it that osm-pbf-ingest's area filters take.
//!
//! An object is kept whole when it intersects the area: a node inside it
//! (edges included), a way or relation whose geometry crosses, touches or
//! lies within it.
use crate::{CompileArea, CompileBounds};
use geo::{BoundingRect, Intersects, Translate};
use geo_types::{Coord, Geometry, MultiPolygon, Rect};
use osm_pbf_ingest::node_store::DecimicroBox;

pub(crate) struct AreaTest {
    /// One box per longitude range (two across the antimeridian).
    rects: Vec<Rect<f64>>,
    polygon: Option<MultiPolygon<f64>>,
    /// Whole turns the polygon's longitudes run past ±180 by: geometries
    /// are also tested this many turns east or west.
    turns: Vec<f64>,
    boxes: Vec<DecimicroBox>,
}

impl AreaTest {
    pub(crate) fn bounds(bounds: CompileBounds) -> Self {
        let rects = bounds
            .longitude_ranges()
            .map(|(west, east)| {
                Rect::new(
                    Coord {
                        x: west,
                        y: bounds.south,
                    },
                    Coord {
                        x: east,
                        y: bounds.north,
                    },
                )
            })
            .collect::<Vec<_>>();
        let boxes = rects.iter().map(decimicro_box).collect();
        Self {
            rects,
            polygon: None,
            turns: vec![0.0],
            boxes,
        }
    }

    pub(crate) fn polygon(area: &CompileArea) -> Self {
        let mut test = Self::bounds(area.bounds());
        let polygons = area.polygons().clone();
        let rect = polygons.bounding_rect().expect("validated as non-empty");
        test.turns = [0.0, 360.0, -360.0]
            .into_iter()
            .filter(|turn| match *turn {
                t if t > 0.0 => rect.max().x > 180.0,
                t if t < 0.0 => rect.min().x < -180.0,
                _ => true,
            })
            .collect();
        test.polygon = Some(polygons);
        test
    }

    /// The boxes holding the area, for `keep_nodes_within` and `may_touch`.
    pub(crate) fn boxes(&self) -> &[DecimicroBox] {
        &self.boxes
    }

    pub(crate) fn contains(&self, longitude: f64, latitude: f64) -> bool {
        let point = Coord {
            x: longitude,
            y: latitude,
        };
        if !self.rects.iter().any(|rect| rect.intersects(&point)) {
            return false;
        }
        match &self.polygon {
            None => true,
            Some(polygon) => self.turns.iter().any(|turn| {
                polygon.intersects(&Coord {
                    x: longitude + turn,
                    y: latitude,
                })
            }),
        }
    }

    pub(crate) fn intersects(&self, geometry: &Geometry<f64>) -> bool {
        let Some(bounds) = geometry.bounding_rect() else {
            return false;
        };
        let near = |rect: &Rect<f64>| rect.intersects(&bounds);
        if !self.rects.iter().any(near) {
            return false;
        }
        match &self.polygon {
            None => self.rects.iter().any(|rect| {
                // A box holding the geometry's box holds the geometry.
                near(rect)
                    && ((rect.min().x <= bounds.min().x
                        && rect.min().y <= bounds.min().y
                        && rect.max().x >= bounds.max().x
                        && rect.max().y >= bounds.max().y)
                        || rect.intersects(geometry))
            }),
            Some(polygon) => self.turns.iter().any(|&turn| {
                if turn == 0.0 {
                    polygon.intersects(geometry)
                } else {
                    polygon.intersects(&geometry.translate(turn, 0.0))
                }
            }),
        }
    }
}

fn decimicro_box(rect: &Rect<f64>) -> DecimicroBox {
    DecimicroBox::around_degrees(rect.min().y, rect.min().x, rect.max().y, rect.max().x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{Point, line_string, polygon};

    #[test]
    fn a_box_keeps_what_reaches_into_it() {
        let area = AreaTest::bounds(CompileBounds::new(1.0, 0.0, 1.0, 0.0));
        assert!(area.contains(0.5, 0.5));
        assert!(area.contains(1.0, 1.0));
        assert!(!area.contains(1.5, 0.5));
        // Crossing the box with no node inside it.
        let across: Geometry<f64> = line_string![(x: -1.0, y: 0.5), (x: 2.0, y: 0.5)].into();
        assert!(area.intersects(&across));
        let beside: Geometry<f64> = line_string![(x: 2.0, y: 0.0), (x: 2.0, y: 1.0)].into();
        assert!(!area.intersects(&beside));
        // A polygon around the whole box.
        let around: Geometry<f64> =
            polygon![(x: -5.0, y: -5.0), (x: 5.0, y: -5.0), (x: 5.0, y: 5.0), (x: -5.0, y: 5.0)]
                .into();
        assert!(area.intersects(&around));
    }

    #[test]
    fn a_box_across_the_antimeridian_has_two_sides() {
        let area = AreaTest::bounds(CompileBounds::new(1.0, 0.0, -179.0, 179.0));
        assert!(area.contains(179.5, 0.5));
        assert!(area.contains(-179.5, 0.5));
        assert!(!area.contains(0.0, 0.5));
        assert!(area.intersects(&Point::new(-179.2, 0.2).into()));
        assert_eq!(area.boxes().len(), 2);
    }

    #[test]
    fn a_polygon_keeps_what_reaches_into_it() {
        let triangle = CompileArea::from_polygons(MultiPolygon(vec![
            polygon![(x: 0.0, y: 0.0), (x: 2.0, y: 0.0), (x: 0.0, y: 2.0)],
        ]))
        .unwrap();
        let area = AreaTest::polygon(&triangle);
        assert!(area.contains(0.5, 0.5));
        // Inside the box, outside the triangle.
        assert!(!area.contains(1.8, 1.8));
        let corner: Geometry<f64> = line_string![(x: 1.5, y: 1.9), (x: 1.9, y: 1.5)].into();
        assert!(!area.intersects(&corner));
        let across: Geometry<f64> = line_string![(x: 0.5, y: -1.0), (x: 0.5, y: 3.0)].into();
        assert!(area.intersects(&across));
    }
}
