//! A configured schema's `tile_post_process`, applied to a layer of a
//! finished tile: lines and areas with the same attributes join, as
//! Planetiler's `FeatureMerge.mergeLineStrings` and
//! `mergeOverlappingPolygons` join them. The OpenMapTiles profile's own
//! merging (`store::merge_geometries_controlled`) goes by its layers and
//! shares the geometry work.
use super::line_merge::merge_graph_with_pruning;
use super::render::Record;
use super::schema::merge::{LineMerge, PolygonMerge, PostProcess};
use super::store::{
    AttrValue, GroupKeys, dissolve_members, drop_detail_outside, order, snap_line_paths,
    write_group_key,
};
use crate::control::Control;
use crate::tile_geometry::TileGeometry;

/// Merges a layer's features as its schema says. Features that merge take
/// the first one's place in the layer's order and an ID ending in 0, as
/// Planetiler gives them, since no one OSM element made them.
pub(super) fn merge_layer(
    mut records: Vec<Record>,
    rules: &PostProcess,
    control: &Control,
) -> Result<Vec<Record>, String> {
    let Some(zoom) = records.first().map(|record| record.zoom) else {
        return Ok(records);
    };
    let (lines, polygons) = (rules.lines_at(zoom), rules.polygons_at(zoom));
    if lines.is_none() && polygons.is_none() {
        return Ok(records);
    }
    if let Some(rule) = lines {
        records = merge_groups(
            records,
            |record| {
                matches!(record.geometry, TileGeometry::Line { .. })
                    && !rule.excludes(attributes(record))
            },
            |members| merge_lines(members, &rule.how),
            control,
        )?;
    }
    if let Some(rule) = polygons {
        records = merge_groups(
            records,
            |record| {
                matches!(record.geometry, TileGeometry::Polygon(_))
                    && !rule.excludes(attributes(record))
            },
            |members| Ok(merge_polygons(members, &rule.how)),
            control,
        )?;
    }
    records.sort_by(order);
    Ok(records)
}

/// A record's attributes as text, for `exclude_when`.
fn attributes(record: &Record) -> impl Iterator<Item = (&str, String)> {
    record.attrs.iter().map(|(key, value)| {
        let text = match value {
            AttrValue::String(v) => v.to_string(),
            AttrValue::Int(v) => v.to_string(),
            AttrValue::UInt(v) => v.to_string(),
            AttrValue::Double(v) => v.to_string(),
            AttrValue::Bool(v) => v.to_string(),
        };
        (&**key, text)
    })
}

/// Replaces the records `picks` takes by one for each set of attributes, its
/// geometry made by `merge` from the members' in their order;
/// `None` drops it. The other records stay as they are.
fn merge_groups(
    records: Vec<Record>,
    picks: impl Fn(&Record) -> bool,
    merge: impl Fn(Vec<TileGeometry>) -> Result<Option<TileGeometry>, String>,
    control: &Control,
) -> Result<Vec<Record>, String> {
    let mut output = Vec::with_capacity(records.len());
    let mut keys = GroupKeys::default();
    // Of all but its first record, a group needs only the geometry.
    let mut groups: Vec<(Record, Vec<TileGeometry>)> = Vec::new();
    let mut scratch = Vec::new();
    for mut record in records {
        if !picks(&record) {
            output.push(record);
            continue;
        }
        write_group_key(&mut scratch, &record, None);
        let geometry = std::mem::replace(&mut record.geometry, TileGeometry::Point(Vec::new()));
        match groups.get_mut(keys.group(&scratch)) {
            Some((_, members)) => members.push(geometry),
            None => groups.push((record, vec![geometry])),
        }
    }
    for (mut first, members) in groups {
        control.check()?;
        if members.len() > 1 {
            first.id = (first.id / 10) * 10;
        }
        if let Some(geometry) = merge(members)? {
            first.geometry = geometry;
            output.push(first);
        }
    }
    Ok(output)
}

fn merge_lines(
    members: Vec<TileGeometry>,
    how: &LineMerge,
) -> Result<Option<TileGeometry>, String> {
    // Planetiler's shortcut: one line that nothing would change.
    if members.len() == 1 && how.buffer <= 0. && how.min_length <= 0. {
        return Ok(members.into_iter().next());
    }
    let mut paths = Vec::new();
    let mut scale = None;
    for member in members {
        if let TileGeometry::Line {
            paths: more,
            scale_exp,
        } = member
        {
            if *scale.get_or_insert(scale_exp) != scale_exp {
                return Err("a line merge met two precisions".into());
            }
            paths.extend(more);
        }
    }
    // Sixteen grid units are one pixel of a 256-pixel tile.
    snap_line_paths(&mut paths, scale.unwrap_or(0));
    merge_graph_with_pruning(&mut paths, how.tolerance * 16., how.min_length * 16.);
    if how.buffer >= 0. {
        drop_detail_outside(&mut paths, how.buffer);
    }
    Ok((!paths.is_empty()).then_some(TileGeometry::Line {
        paths,
        scale_exp: 0,
    }))
}

fn merge_polygons(members: Vec<TileGeometry>, how: &PolygonMerge) -> Option<TileGeometry> {
    let members = members
        .into_iter()
        .filter_map(|member| match member {
            TileGeometry::Polygon(groups) => Some(groups),
            _ => None,
        })
        .collect();
    let merged = dissolve_members(members, how.distance, how.min_area, how.min_hole_area);
    (!merged.is_empty()).then_some(TileGeometry::Polygon(merged))
}

#[cfg(test)]
mod tests {
    use super::super::schema::yaml;
    use super::super::store::AttrMap;
    use super::*;
    use crate::tile_geometry::{TilePoint, TileRingGroup};
    use std::borrow::Cow;

    fn rules(text: &str) -> PostProcess {
        PostProcess::parse(&yaml::parse(text).unwrap()).unwrap()
    }

    fn record(id: u64, attrs: &[(&'static str, AttrValue)], geometry: TileGeometry) -> Record {
        Record {
            tile_id: 1,
            zoom: 10,
            id,
            layer: Cow::Borrowed("roads"),
            geometry,
            attrs: attrs
                .iter()
                .map(|(k, v)| (Cow::Borrowed(*k), v.clone()))
                .collect::<AttrMap>(),
            sort_key: 0,
            grid_size: 0.,
            grid_cell: None,
            grid_limit: 0,
            rank: false,
        }
    }

    fn line(points: &[(i32, i32)]) -> TileGeometry {
        TileGeometry::Line {
            scale_exp: 0,
            paths: vec![points.iter().map(|&(x, y)| TilePoint::new(x, y)).collect()],
        }
    }

    fn square(x: i32, y: i32, size: i32) -> TileGeometry {
        let ring = [(0, 0), (size, 0), (size, size), (0, size), (0, 0)];
        TileGeometry::Polygon(vec![TileRingGroup {
            exterior: ring.map(|(a, b)| TilePoint::new(x + a, y + b)).to_vec(),
            holes: vec![],
        }])
    }

    fn kind(name: &str) -> (&'static str, AttrValue) {
        ("kind", AttrValue::String(name.into()))
    }

    fn merge(records: Vec<Record>, text: &str) -> Vec<Record> {
        merge_layer(records, &rules(text), &Control::detached()).unwrap()
    }

    #[test]
    fn touching_lines_with_equal_attributes_become_one() {
        let merged = merge(
            vec![
                record(12, &[kind("a")], line(&[(0, 0), (100, 0)])),
                record(22, &[kind("b")], line(&[(0, 50), (100, 50)])),
                record(32, &[kind("a")], line(&[(200, 0), (100, 0)])),
            ],
            "merge_line_strings: {buffer: 4}",
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, 10);
        let TileGeometry::Line { paths, .. } = &merged[0].geometry else {
            panic!("a line");
        };
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].len(), 2, "the middle point is on the line");
        assert_eq!(merged[1].id, 22, "a line alone keeps its ID");
    }

    #[test]
    fn excluded_lines_stay_apart_and_the_first_gives_the_order() {
        let oneway = ("oneway", AttrValue::Bool(true));
        let text = "merge_line_strings: {buffer: 4, exclude_when: {oneway: true}}";
        let lines = || [line(&[(0, 0), (100, 0)]), line(&[(100, 0), (200, 0)])];
        let [a, b] = lines();
        let both = merge(
            vec![
                record(12, std::slice::from_ref(&oneway), a),
                record(22, std::slice::from_ref(&oneway), b),
            ],
            text,
        );
        assert_eq!(both.iter().map(|r| r.id).collect::<Vec<_>>(), [12, 22]);
        let [a, b] = lines();
        let (mut low, mut high) = (record(12, &[], a), record(22, &[], b));
        (low.sort_key, high.sort_key) = (3, 4);
        let one = merge(vec![low, high], text);
        assert_eq!((one.len(), one[0].sort_key), (1, 3));
    }

    #[test]
    fn short_lines_go_and_a_negative_tolerance_keeps_every_point() {
        let bent = [(0, 0), (50, 0), (100, 0)];
        let merged = merge(
            vec![
                record(12, &[kind("a")], line(&bent)),
                record(22, &[kind("b")], line(&[(0, 90), (8, 90)])),
            ],
            "merge_line_strings: {min_length: 1, tolerance: -1, buffer: 4}",
        );
        assert_eq!(merged.len(), 1);
        let TileGeometry::Line { paths, .. } = &merged[0].geometry else {
            panic!("a line");
        };
        assert_eq!(paths[0].len(), 3);
    }

    #[test]
    fn touching_areas_become_one_and_small_ones_go() {
        let merged = merge(
            vec![
                record(12, &[kind("a")], square(0, 0, 160)),
                record(22, &[kind("a")], square(160, 0, 160)),
                record(32, &[kind("a")], square(1000, 1000, 8)),
            ],
            "merge_polygons: {min_area: 1}",
        );
        assert_eq!(merged.len(), 1);
        let TileGeometry::Polygon(groups) = &merged[0].geometry else {
            panic!("an area");
        };
        assert_eq!(groups.len(), 1);
        let (xs, ys): (Vec<_>, Vec<_>) = groups[0].exterior.iter().map(|p| (p.x, p.y)).unzip();
        assert_eq!((xs.iter().max(), ys.iter().max()), (Some(&320), Some(&160)));
    }

    #[test]
    fn a_distance_joins_areas_with_a_gap() {
        let gap = || {
            vec![
                record(12, &[], square(0, 0, 160)),
                record(22, &[], square(168, 0, 160)),
            ]
        };
        let parts = |text: &str| {
            let merged = merge(gap(), text);
            let TileGeometry::Polygon(groups) = &merged[0].geometry else {
                panic!("an area");
            };
            groups.len()
        };
        assert_eq!(parts("merge_polygons: {}"), 2);
        assert_eq!(parts("merge_polygons: {distance: 1}"), 1);
    }

    #[test]
    fn zooms_outside_the_rules_are_left_alone() {
        let records = vec![
            record(12, &[], line(&[(0, 0), (100, 0)])),
            record(22, &[], line(&[(100, 0), (200, 0)])),
        ];
        assert_eq!(merge(records, "merge_line_strings: {max_zoom: 9}").len(), 2);
    }
}
