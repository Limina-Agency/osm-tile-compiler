//! OMT 3.16 source policy port from planetiler-openmaptiles 91516fdf.
//! Per-tile polygon merging remains the renderer's responsibility (including
//! landcover vertex-count-dependent grouping and z13 nearby building union).
use super::types::{
    Feature, Source, TOP, ZoomBand, java_meters, parse_number, parse_profile_double,
};
use serde_json::json;

/// Landcover's minimum size and tolerance by zoom. Above z13 the profile's
/// thresholds end and Planetiler's defaults apply: 1 pixel and 0.1 tolerance
/// below the archive's top, 1/16 at it.
const LANDCOVER_BANDS: &[ZoomBand] = &[
    landcover_band(9, 2.0, 0.25),
    landcover_band(10, 4.0, 0.25),
    landcover_band(13, 8.0, 0.1),
    ZoomBand {
        max_zoom: TOP,
        min_size: 1.0,
        min_size_at_max_zoom: 0.0625,
        tolerance: 0.1,
        tolerance_at_max_zoom: 0.0625,
    },
];

/// A band whose thresholds hold at the archive's top zoom too.
const fn landcover_band(max_zoom: u8, size: f64, tolerance: f64) -> ZoomBand {
    ZoomBand {
        max_zoom,
        min_size: size,
        min_size_at_max_zoom: size,
        tolerance,
        tolerance_at_max_zoom: tolerance,
    }
}

/// Landuse's thresholds. The class picks the first zoom.
const LANDUSE_BANDS: [ZoomBand; 4] = [
    landuse_band(6, 1.0, 0.1),
    landuse_band(7, 2.0, 0.1),
    landuse_band(13, 4.0, 0.1),
    landuse_band(TOP, 1.0, 0.1),
];

const RESIDENTIAL_BANDS: [ZoomBand; 4] = [
    landuse_band(6, 0.1, 0.25),
    landuse_band(7, 0.1, 0.25),
    landuse_band(13, 0.1, 0.25),
    landuse_band(TOP, 0.1, 0.25),
];

const fn landuse_band(max_zoom: u8, min_size: f64, tolerance: f64) -> ZoomBand {
    ZoomBand {
        max_zoom,
        min_size,
        min_size_at_max_zoom: 0.0625,
        tolerance,
        tolerance_at_max_zoom: 0.0625,
    }
}

/// Whether `value` is one of the listed words. Upstream lists them in one
/// space-separated string; a `match` on the words answers the same (an empty
/// value is never a word) without splitting the list on every call.
macro_rules! listed {
    ($value:expr, $($word:literal)|+) => {
        matches!($value, $($word)|+)
    };
}
fn first<'a>(source: &'a Source, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|key| source.tag(key))
        .find(|v| !v.is_empty())
        .unwrap_or("")
}
fn material_color(value: &str) -> Option<&'static str> {
    Some(match value {
        "cement_block" => "#6a7880",
        "brick" | "traditional" | "masonry" | "Brick" => "#bd8161",
        "plaster" => "#dadbdb",
        "wood" => "#d48741",
        "concrete" => "#d3c2b0",
        "metal" | "steel" | "tin" => "#b7b1a6",
        "stone" | "sandstone" => "#b4a995",
        "mud" | "clay" => "#9d8b75",
        "glass" => "#5a81a0",
        "timber_framing" => "#b3b0a9",
        _ => return None,
    })
}
fn cover_class(value: &str) -> Option<&'static str> {
    Some(
        if listed!(
            value,
            "farmland" | "farm" | "orchard" | "vineyard" | "plant_nursery"
        ) {
            "farmland"
        } else if listed!(value, "glacier" | "ice_shelf") {
            "ice"
        } else if listed!(value, "wood" | "forest") {
            "wood"
        } else if listed!(value, "bare_rock" | "scree") {
            "rock"
        } else if listed!(
            value,
            "fell"
                | "flowerbed"
                | "grassland"
                | "heath"
                | "scrub"
                | "shrubbery"
                | "tundra"
                | "grass"
                | "meadow"
                | "allotments"
                | "park"
                | "village_green"
                | "recreation_ground"
                | "garden"
                | "golf_course"
        ) {
            "grass"
        } else if listed!(
            value,
            "wetland"
                | "bog"
                | "swamp"
                | "wet_meadow"
                | "marsh"
                | "reedbed"
                | "saltern"
                | "tidalflat"
                | "saltmarsh"
                | "mangrove"
        ) {
            "wetland"
        } else if listed!(value, "beach" | "sand" | "dune") {
            "sand"
        } else {
            return None;
        },
    )
}

pub fn process(source: &Source, out: &mut Vec<Feature>) {
    if !source.is_polygon() {
        return;
    }
    match source.source_layer.as_str() {
        "ne_50m_urban_areas" => {
            let min = if parse_number(source.tag("scalerank")).is_some_and(|v| v <= 2.0) {
                4
            } else {
                5
            };
            let mut f = Feature::new(source, "landuse", source.geometry.clone(), min, 5);
            f.buffer_pixels = 4.0;
            f.attrs.insert("class".into(), json!("residential"));
            out.push(f);
            return;
        }
        "ne_110m_glaciated_areas"
        | "ne_50m_glaciated_areas"
        | "ne_10m_glaciated_areas"
        | "ne_50m_antarctic_ice_shelves_polys"
        | "ne_10m_antarctic_ice_shelves_polys" => {
            let (min, max) = if source.source_layer.contains("110m") {
                (0, 1)
            } else if source.source_layer.contains("50m") {
                (2, 4)
            } else {
                (5, 6)
            };
            let mut f = Feature::new(source, "landcover", source.geometry.clone(), min, max);
            f.buffer_pixels = 4.0;
            f.attrs.insert("class".into(), json!("ice"));
            f.attrs.insert(
                "subclass".into(),
                json!(if source.source_layer.contains("shelves") {
                    "ice_shelf"
                } else {
                    "glacier"
                }),
            );
            out.push(f);
            return;
        }
        _ => {}
    }
    if source.source_layer.starts_with("ne_") {
        return;
    }
    if (source.has("building")
        || source.has("building:part")
        || listed!(source.tag("aeroway"), "terminal" | "hangar"))
        && !listed!(source.tag("building"), "no" | "none" | "No")
        && !listed!(source.tag("building:part"), "no" | "none" | "No")
        && source.tag("man_made") != "bridge"
        && source.tag("location") != "underground"
    {
        // Building.process: heights go through Parse.meters and levels
        // through Parse.parseDoubleOrNull, coalescing the parsed values; then
        // `(int) Math.ceil` and `(int) Math.floor`, which `as i32` matches
        // (saturating, NaN to 0).
        let levels = |keys: [&str; 2]| {
            keys.iter()
                .find_map(|key| parse_profile_double(source.tag(key)))
        };
        let height = java_meters(first(source, &["height", "building:height"]))
            .unwrap_or_else(|| levels(["levels", "building:levels"]).map_or(5.0, |v| v * 3.66))
            .ceil() as i32;
        let min_height = java_meters(first(source, &["min_height", "building:min_height"]))
            .unwrap_or_else(|| {
                levels(["min_level", "building:min_level"]).map_or(0.0, |v| v * 3.66)
            })
            .floor() as i32;
        if height < 3660 && min_height < 3660 {
            let mut f = Feature::new_original_geometry(
                source,
                "building",
                source.geometry.clone(),
                13,
                TOP,
            );
            f.buffer_pixels = 4.0;
            f.min_size = 0.1;
            f.tolerance = 0.25;
            f.attrs.insert("render_height".into(), json!(height));
            f.attrs
                .insert("render_min_height".into(), json!(min_height));
            for key in ["render_height", "render_min_height"] {
                f.attr_minzoom.insert(key.into(), 14);
            }
            let color = if source.has("building:colour") {
                Some(source.tag("building:colour"))
            } else {
                material_color(source.tag("building:material"))
            };
            if let Some(color) = color {
                f.attrs.insert("colour".into(), json!(color.to_lowercase()));
                f.attr_minzoom.insert("colour".into(), 14);
            }
            if source.relations.iter().any(|r| {
                r.get("type").is_some_and(|v| v == "building")
                    && r.get("_role").is_some_and(|v| v == "outline")
            }) {
                f.attrs.insert("hide_3d".into(), json!(true));
                f.attr_minzoom.insert("hide_3d".into(), 14);
            }
            f.sort_key = i64::from(height);
            out.push(f);
        }
    }
    // The first of these keys whose value is listed for it; the lists are
    // the upstream `landcover` mapping's.
    let cover = |key| {
        let value = source.tag(key);
        match key {
            "landuse" => listed!(
                value,
                "allotments"
                    | "farm"
                    | "farmland"
                    | "orchard"
                    | "flowerbed"
                    | "plant_nursery"
                    | "vineyard"
                    | "grass"
                    | "grassland"
                    | "meadow"
                    | "forest"
                    | "village_green"
                    | "recreation_ground"
            ),
            "natural" => listed!(
                value,
                "wood"
                    | "wetland"
                    | "fell"
                    | "grassland"
                    | "heath"
                    | "scrub"
                    | "shrubbery"
                    | "tundra"
                    | "glacier"
                    | "bare_rock"
                    | "scree"
                    | "beach"
                    | "sand"
                    | "dune"
            ),
            "leisure" => listed!(value, "park" | "garden" | "golf_course"),
            _ => listed!(
                value,
                "bog"
                    | "swamp"
                    | "wet_meadow"
                    | "marsh"
                    | "reedbed"
                    | "saltern"
                    | "tidalflat"
                    | "saltmarsh"
                    | "mangrove"
            ),
        }
        .then_some(value)
    };
    if let Some(subclass) = ["landuse", "natural", "leisure", "wetland"]
        .into_iter()
        .find_map(cover)
        && let Some(class) = cover_class(subclass)
    {
        let mut f =
            Feature::new_original_geometry(source, "landcover", source.geometry.clone(), 7, TOP);
        f.buffer_pixels = 4.0;
        f.zoom_bands = LANDCOVER_BANDS.into();
        f.attrs.insert("class".into(), json!(class));
        f.attrs.insert("subclass".into(), json!(subclass));
        // Renderer replaces this marker with the zoom-simplified,
        // untiled vertex count, as FeatureRenderer.setNumPointsAttr does.
        // The tile postprocessor consumes it before writing MVT attrs.
        f.attrs.insert("_numpoints".into(), json!(0));
        out.push(f);
    }
    if listed!(
        source.tag("landuse"),
        "railway"
            | "cemetery"
            | "military"
            | "quarry"
            | "residential"
            | "commercial"
            | "industrial"
            | "garages"
            | "retail"
    ) || listed!(
        source.tag("amenity"),
        "bus_station"
            | "school"
            | "university"
            | "kindergarten"
            | "college"
            | "library"
            | "hospital"
            | "grave_yard"
    ) || listed!(
        source.tag("leisure"),
        "stadium" | "pitch" | "playground" | "track"
    ) || listed!(source.tag("tourism"), "theme_park" | "zoo")
        || listed!(source.tag("place"), "suburb" | "quarter" | "neighbourhood")
        || listed!(source.tag("waterway"), "dam")
    {
        let class = first(
            source,
            &[
                "landuse", "amenity", "leisure", "tourism", "place", "waterway",
            ],
        );
        let class = if class == "grave_yard" {
            "cemetery"
        } else {
            class
        };
        let min = if listed!(
            class,
            "residential" | "suburb" | "quarter" | "neighbourhood"
        ) {
            6
        } else {
            9
        };
        let bands: &'static [ZoomBand] = if class == "residential" {
            &RESIDENTIAL_BANDS
        } else {
            &LANDUSE_BANDS
        };
        // No feature below its first zoom, so no band that ends below it.
        let first = bands.partition_point(|band| band.max_zoom < min);
        let mut f =
            Feature::new_original_geometry(source, "landuse", source.geometry.clone(), min, TOP);
        f.buffer_pixels = 4.0;
        f.zoom_bands = bands[first..].into();
        f.attrs.insert("class".into(), json!(class));
        out.push(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn building_filter_height_and_zoom_gates_match_source_policy() {
        let mut source = Source {
            id: 11,
            osm_id: 1,
            kind: super::super::types::SourceKind::Way,
            source_layer: String::new(),
            tags: std::collections::BTreeMap::from([
                ("building".into(), "yes".into()),
                ("building:levels".into(), "3".into()),
                ("building:material".into(), "brick".into()),
            ])
            .into(),
            geometry: geo_types::Geometry::Polygon(geo_types::Polygon::new(
                geo_types::LineString::from(vec![
                    (19.0, 50.0),
                    (19.1, 50.0),
                    (19.1, 50.1),
                    (19.0, 50.0),
                ]),
                vec![],
            )),
            relations: vec![],
        };
        let mut out = vec![];
        process(&source, &mut out);
        let building = out.iter().find(|f| f.layer == "building").unwrap();
        assert_eq!(building.min_zoom, 13);
        assert_eq!(building.attrs["render_height"], json!(11));
        assert_eq!(building.attr_minzoom["render_height"], 14);
        assert_eq!(building.attrs["colour"], json!("#bd8161"));
        source.tags.insert("building".into(), "no".into());
        out.clear();
        process(&source, &mut out);
        assert!(out.is_empty());
    }
    #[test]
    fn material_and_landcover_mappings_match_profile() {
        assert_eq!(material_color("brick"), Some("#bd8161"));
        assert_eq!(cover_class("allotments"), Some("grass"));
        assert_eq!(cover_class("plant_nursery"), Some("farmland"));
        assert_eq!(cover_class("residential"), None);
    }
    #[test]
    fn osm_landcover_requests_zoom_specific_vertex_count_but_supplements_do_not() {
        let mut source = Source {
            id: 12,
            osm_id: 1,
            kind: super::super::types::SourceKind::Way,
            source_layer: String::new(),
            tags: std::collections::BTreeMap::from([("natural".into(), "wood".into())]).into(),
            geometry: geo_types::Geometry::Polygon(geo_types::Polygon::new(
                geo_types::LineString::from(vec![(0., 0.), (1., 0.), (1., 1.), (0., 0.)]),
                vec![],
            )),
            relations: vec![],
        };
        let mut out = vec![];
        process(&source, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].attrs.get("_numpoints"), Some(&json!(0)));
        // It stands for a feature per range of thresholds.
        assert_eq!(
            out[0].zoom_ranges().collect::<Vec<_>>(),
            [(7, 9), (10, 10), (11, 13), (14, TOP)]
        );
        let thresholds = [7, 9, 10, 11, 13, 14].map(|z| out[0].thresholds(z, 14));
        assert_eq!(
            thresholds,
            [
                (2.0, 0.25),
                (2.0, 0.25),
                (4.0, 0.25),
                (8.0, 0.1),
                (8.0, 0.1),
                (0.0625, 0.0625)
            ]
        );
        assert_eq!(out[0].thresholds(14, 15), (1.0, 0.1));
        // The thresholds up to z13 hold at the archive's top too.
        assert_eq!(out[0].thresholds(12, 12), (8.0, 0.1));
        source.source_layer = "ne_10m_glaciated_areas".into();
        out.clear();
        process(&source, &mut out);
        assert_eq!(out.len(), 1);
        assert!(!out[0].attrs.contains_key("_numpoints"));
    }
    #[test]
    fn building_heights_parse_like_planetiler() {
        let heights = |tags: &[(&str, &str)]| {
            let mut tags = tags
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<std::collections::BTreeMap<_, _>>();
            tags.insert("building".into(), "yes".into());
            let source = Source {
                id: 11,
                osm_id: 1,
                kind: super::super::types::SourceKind::Way,
                source_layer: String::new(),
                tags: tags.into(),
                geometry: geo_types::Geometry::Polygon(geo_types::Polygon::new(
                    geo_types::LineString::from(vec![
                        (19.0, 50.0),
                        (19.1, 50.0),
                        (19.1, 50.1),
                        (19.0, 50.0),
                    ]),
                    vec![],
                )),
                relations: vec![],
            };
            let mut out = vec![];
            process(&source, &mut out);
            let building = out.iter().find(|f| f.layer == "building").unwrap();
            (
                building.attrs["render_height"].as_i64().unwrap(),
                building.attrs["render_min_height"].as_i64().unwrap(),
                building.sort_key,
            )
        };
        // Parse.meters finds the number after a decimal comma (ways
        // 232083069 and 231816262 in the Malopolskie extract).
        assert_eq!(heights(&[("height", "2,5")]), (5, 0, 5));
        assert_eq!(
            heights(&[("height", "3,5"), ("building:levels", "1")]),
            (5, 0, 5)
        );
        assert_eq!(heights(&[("height", "10 ft")]), (4, 0, 4));
        assert_eq!(
            heights(&[("height", "12m"), ("min_height", "2.5")]),
            (12, 2, 12)
        );
        // Parse.parseDoubleOrNull reads a decimal comma as a grouping
        // separator (way 769281255), and the parsed level values are
        // coalesced, not the tag strings.
        assert_eq!(heights(&[("building:levels", "0,5")]), (19, 0, 19));
        assert_eq!(
            heights(&[("levels", "x"), ("building:levels", "2")]),
            (8, 0, 8)
        );
        assert_eq!(heights(&[("building:min_level", "1d")]), (5, 3, 5));
        // (int) Math.ceil(NaN) is 0.
        assert_eq!(heights(&[("building:levels", "NaN")]), (0, 0, 0));
    }
}
