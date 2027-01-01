//! A layer's `tile_post_process`: how the encoder joins the lines and areas
//! of a finished tile that carry the same attributes.
//!
//! `merge_line_strings` and `merge_polygons` are Planetiler's, with its
//! `min_length`, `tolerance`, `buffer` and `min_area`. The zoom ranges,
//! `exclude_when`, `distance` and `min_hole_area`, and giving a list of rules,
//! are ours.
use super::matcher::Cond;
use super::value::Val;
use super::yaml::Node;
use super::{check_keys, number_of};
use std::collections::BTreeMap;

/// The rules of one layer; of each list, the first whose zooms hold the
/// tile's applies.
#[derive(Debug, Clone, Default)]
pub(crate) struct PostProcess {
    pub lines: Vec<MergeRule<LineMerge>>,
    pub polygons: Vec<MergeRule<PolygonMerge>>,
}

#[derive(Debug, Clone)]
pub(crate) struct MergeRule<T> {
    min_zoom: u8,
    max_zoom: u8,
    /// Features that stay as they are, by their attributes in the tile.
    exclude: Option<Cond>,
    pub how: T,
}

/// Lengths in pixels on a 256-pixel tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LineMerge {
    /// Joined lines shorter than this are dropped.
    pub min_length: f64,
    /// Joined lines are simplified by this much; negative for not at all.
    pub tolerance: f64,
    /// Detail further outside the tile is dropped; negative to keep it all.
    pub buffer: f64,
}

/// Areas in square pixels on a 256-pixel tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PolygonMerge {
    pub min_area: f64,
    pub min_hole_area: f64,
    /// Areas up to this many pixels apart become one.
    pub distance: f64,
}

/// The furthest apart two areas may be to merge, in pixels.
const MAX_DISTANCE: f64 = 4.0;

impl<T> MergeRule<T> {
    fn at(rules: &[Self], zoom: u8) -> Option<&Self> {
        rules
            .iter()
            .find(|rule| (rule.min_zoom..=rule.max_zoom).contains(&zoom))
    }

    /// Whether a feature with these attributes is left as it is.
    pub fn excludes<'a>(&self, attributes: impl Iterator<Item = (&'a str, String)>) -> bool {
        self.exclude.as_ref().is_some_and(|test| {
            let attributes = attributes.map(|(k, v)| (k.to_string(), v)).collect();
            test.eval(&AttributeScope(attributes), &mut Vec::new())
        })
    }
}

impl PostProcess {
    pub fn lines_at(&self, zoom: u8) -> Option<&MergeRule<LineMerge>> {
        MergeRule::at(&self.lines, zoom)
    }

    pub fn polygons_at(&self, zoom: u8) -> Option<&MergeRule<PolygonMerge>> {
        MergeRule::at(&self.polygons, zoom)
    }

    pub fn parse(node: &Node) -> Result<Self, String> {
        check_keys(
            node,
            "tile_post_process",
            &["merge_line_strings", "merge_polygons"],
        )?;
        Ok(Self {
            lines: rules(
                node,
                "merge_line_strings",
                &["min_length", "tolerance", "buffer"],
                |number| {
                    Ok(LineMerge {
                        min_length: number("min_length", 0.0, f64::MAX)?,
                        tolerance: number("tolerance", -1.0, 256.0)?,
                        buffer: number("buffer", -1.0, 256.0)?,
                    })
                },
            )?,
            polygons: rules(
                node,
                "merge_polygons",
                &["min_area", "min_hole_area", "distance"],
                |number| {
                    Ok(PolygonMerge {
                        min_area: number("min_area", 0.0, f64::MAX)?,
                        min_hole_area: number("min_hole_area", 0.0, f64::MAX)?,
                        distance: number("distance", 0.0, MAX_DISTANCE)?,
                    })
                },
            )?,
        })
    }
}

/// The rules under `key`: one map, or a list of them for different zooms.
fn rules<T>(
    node: &Node,
    key: &str,
    numbers: &[&str],
    read: impl Fn(&dyn Fn(&str, f64, f64) -> Result<f64, String>) -> Result<T, String>,
) -> Result<Vec<MergeRule<T>>, String> {
    let items = match node.get(key) {
        None | Some(Node::Null) => return Ok(Vec::new()),
        Some(Node::List(items)) => items.as_slice(),
        Some(one) => std::slice::from_ref(one),
    };
    let allowed = [numbers, &["min_zoom", "max_zoom", "exclude_when"]].concat();
    items
        .iter()
        .map(|item| {
            check_keys(item, key, &allowed)?;
            let number = |name: &str, low: f64, high: f64| {
                let value = match item.get(name) {
                    // Planetiler's defaults.
                    None | Some(Node::Null) => 0.0,
                    Some(n) => number_of(n)
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| format!("{key}: {name} must be a number"))?,
                };
                if value < low || value > high {
                    return Err(if high == f64::MAX {
                        format!("{key}: {name} must be at least {low}")
                    } else {
                        format!("{key}: {name} must be {low} to {high}")
                    });
                }
                Ok(value)
            };
            let zoom = |name: &str, default: u8| match item.get(name) {
                None | Some(Node::Null) => Ok(default),
                Some(Node::Int(z)) if (0..=255).contains(z) => Ok(*z as u8),
                Some(_) => Err(format!("{key}: {name} must be a zoom")),
            };
            Ok(MergeRule {
                min_zoom: zoom("min_zoom", 0)?,
                max_zoom: zoom("max_zoom", u8::MAX)?,
                exclude: item
                    .get("exclude_when")
                    .filter(|n| !n.is_null())
                    .map(Cond::parse)
                    .transpose()
                    .map_err(|e| format!("{key}: exclude_when: {e}"))?,
                how: read(&number)?,
            })
        })
        .collect()
}

/// A tile feature's attributes, read as tags by `exclude_when`.
struct AttributeScope(BTreeMap<String, String>);

impl super::expr::Scope for AttributeScope {
    fn tag(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    fn tags(&self) -> BTreeMap<String, Val> {
        self.0
            .iter()
            .map(|(k, v)| (k.clone(), Val::Str(v.clone())))
            .collect()
    }
    fn feature(&self, _: &str) -> Option<Val> {
        None
    }
    fn feature_call(&self, _: &str, _: &[Val]) -> Option<Val> {
        None
    }
    fn variable(&self, _: &str) -> Option<Val> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<PostProcess, String> {
        PostProcess::parse(&super::super::yaml::parse(text).unwrap())
    }

    #[test]
    fn planetilers_keys_and_defaults_are_read() {
        let post = parse(
            "{merge_line_strings: {min_length: 1, tolerance: 0.5, buffer: 4}, merge_polygons: {}}",
        )
        .unwrap();
        let lines = post.lines_at(0).unwrap();
        assert_eq!(
            lines.how,
            LineMerge {
                min_length: 1.0,
                tolerance: 0.5,
                buffer: 4.0
            }
        );
        let areas = post.polygons_at(14).unwrap();
        assert_eq!((areas.how.min_area, areas.how.distance), (0.0, 0.0));
    }

    #[test]
    fn the_first_rule_for_a_zoom_applies() {
        let post = parse("merge_line_strings:\n- {max_zoom: 8, min_length: 2}\n- {max_zoom: 13}\n")
            .unwrap();
        assert_eq!(post.lines_at(8).unwrap().how.min_length, 2.0);
        assert_eq!(post.lines_at(9).unwrap().how.min_length, 0.0);
        assert!(post.lines_at(14).is_none());
        assert!(post.polygons_at(3).is_none());
    }

    #[test]
    fn exclusions_read_the_attributes() {
        let post = parse("merge_line_strings: {exclude_when: {oneway: true}}").unwrap();
        let rule = post.lines_at(14).unwrap();
        assert!(rule.excludes([("oneway", "true".to_string())].into_iter()));
        assert!(!rule.excludes([("oneway", "false".to_string())].into_iter()));
    }

    #[test]
    fn mistakes_are_named() {
        let error = |text: &str| parse(text).unwrap_err();
        assert!(error("{merge_lines: {}}").contains("unknown key 'merge_lines'"));
        assert!(error("{merge_polygons: {min_length: 1}}").contains("unknown key 'min_length'"));
        assert!(error("{merge_polygons: {distance: 40}}").contains("distance must be 0 to 4"));
        assert!(error("{merge_line_strings: {buffer: wide}}").contains("buffer must be a number"));
    }
}
