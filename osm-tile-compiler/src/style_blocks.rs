//! Style blocks: how a tile layer is drawn, written beside the layer in a
//! YAML schema (its `style` key) or in a standalone layer styles file for
//! data layers and overlays. The `style` job turns them into MapLibre
//! layers ([`maplibre_layers`]) and QGIS styles (`qml_style`), drawn after
//! the basemap's.
//!
//! ```yaml
//! layers:
//!   - id: segments
//!     style:
//!       when: {status: [assigned, active]}
//!       minzoom: 10
//!       fill: {color: "#ff000040", outline: "#ff0000"}
//!       line: {color: {match: status, values: {active: "#d00000"}, else: "#888888"}, width: 1.5}
//!       label: {text: "{name} {team}", size: 12, placement: point}
//! ```
//!
//! The format is checked strictly: unknown keys and malformed values are
//! errors that name where they are (`layers[0].style[1].line.width`).
use crate::omt::schema::yaml::{self, Node};
use serde_json::{Value, json};
use std::path::Path;

/// The highest zoom a block may name.
const MAX_ZOOM: u8 = 24;
/// The font stack MapLibre labels use: one of the style's fonts.
const FONT: &str = crate::STYLE_FONTSTACKS[0];

/// One style rule: what it draws, for which features, at which zooms.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StyleRule {
    /// Attribute tests, all of which must pass: the attribute's value as
    /// text is one of the values.
    pub when: Vec<(String, Vec<String>)>,
    pub minzoom: Option<u8>,
    pub maxzoom: Option<u8>,
    pub fill: Option<Fill>,
    pub line: Option<Line>,
    pub circle: Option<Circle>,
    pub label: Option<Label>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fill {
    pub color: Color,
    pub opacity: f64,
    pub outline: Option<Color>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub color: Color,
    pub width: f64,
    /// Dash and gap lengths, in line widths as MapLibre takes them.
    pub dash: Option<Vec<f64>>,
    pub opacity: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Circle {
    pub color: Color,
    pub radius: f64,
    pub stroke: Option<Color>,
    pub stroke_width: f64,
    pub opacity: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Label {
    /// The text: literal parts and attributes, from `"{name} {team}"`.
    pub text: Vec<TextPart>,
    pub size: f64,
    pub color: Color,
    pub halo: Color,
    pub minzoom: Option<u8>,
    /// Along lines rather than at a point.
    pub along_lines: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TextPart {
    Literal(String),
    Attribute(String),
}

/// A colour, red, green, blue and alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rgba(pub [u8; 4]);

impl Rgba {
    /// As MapLibre takes it: `#rrggbb`, or `rgba(...)` when not opaque.
    pub fn css(self) -> String {
        let [r, g, b, a] = self.0;
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            let alpha = format!("{:.3}", f64::from(a) / 255.0);
            let alpha = alpha.trim_end_matches('0').trim_end_matches('.');
            format!(
                "rgba({r},{g},{b},{})",
                if alpha.is_empty() { "0" } else { alpha }
            )
        }
    }

    /// `#rrggbbaa`.
    pub fn hex(self) -> String {
        let [r, g, b, a] = self.0;
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }

    /// As QGIS takes it: `r,g,b,a`.
    pub fn qgis(self) -> String {
        let [r, g, b, a] = self.0;
        format!("{r},{g},{b},{a}")
    }
}

/// A fixed colour, one by category, or one by range.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Color {
    Fixed(Rgba),
    /// The colour of the attribute's value (as text), else `otherwise`
    /// (none: not drawn).
    Match {
        attribute: String,
        values: Vec<(String, Rgba)>,
        otherwise: Option<Rgba>,
    },
    /// The colour of the highest stop the attribute's value reaches; values
    /// below the first stop, and features without the attribute, take the
    /// first stop's colour.
    Steps {
        attribute: String,
        stops: Vec<(f64, Rgba)>,
    },
}

/// Fully transparent: what a category without a colour draws.
const NONE: Rgba = Rgba([0, 0, 0, 0]);

impl Color {
    fn parse(node: &Node, at: &str) -> Result<Self, String> {
        match node {
            Node::Str(_) => Ok(Self::Fixed(rgba(node, at)?)),
            Node::Map(_) if node.get("match").is_some() => {
                check_keys(node, at, &["match", "values", "else"])?;
                let attribute = attribute(node.get("match"), &format!("{at}.match"))?;
                let Some(Node::Map(entries)) = node.get("values") else {
                    return Err(format!(
                        "{at}.values must be a map of attribute value to colour"
                    ));
                };
                if entries.is_empty() {
                    return Err(format!("{at}.values is empty"));
                }
                let values = entries
                    .iter()
                    .map(|(value, color)| {
                        Ok((value.clone(), rgba(color, &format!("{at}.values.{value}"))?))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let otherwise = match node.get("else") {
                    None | Some(Node::Null) => None,
                    Some(color) => Some(rgba(color, &format!("{at}.else"))?),
                };
                Ok(Self::Match {
                    attribute,
                    values,
                    otherwise,
                })
            }
            Node::Map(_) if node.get("steps").is_some() => {
                check_keys(node, at, &["steps", "stops"])?;
                let attribute = attribute(node.get("steps"), &format!("{at}.steps"))?;
                let Some(Node::List(items)) = node.get("stops") else {
                    return Err(format!(
                        "{at}.stops must be a list of [value, colour] pairs"
                    ));
                };
                if items.is_empty() {
                    return Err(format!("{at}.stops is empty"));
                }
                let mut stops: Vec<(f64, Rgba)> = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    let at = format!("{at}.stops[{i}]");
                    let Node::List(pair) = item else {
                        return Err(format!("{at} must be a [value, colour] pair"));
                    };
                    let [value, color] = pair.as_slice() else {
                        return Err(format!("{at} must be a [value, colour] pair"));
                    };
                    let value =
                        number(value).ok_or_else(|| format!("{at}: the value must be a number"))?;
                    if stops.last().is_some_and(|(last, _)| *last >= value) {
                        return Err(format!("{at}: the stops must rise"));
                    }
                    stops.push((value, rgba(color, &at)?));
                }
                Ok(Self::Steps { attribute, stops })
            }
            Node::Map(_) => Err(format!(
                "{at} must be a colour \"#rrggbb\" or \"#rrggbbaa\", {{match: ATTR, values: {{...}}, \
                 else: COLOR}} or {{steps: ATTR, stops: [[VALUE, COLOR], ...]}}"
            )),
            other => Err(format!(
                "{at} must be a colour such as \"#rrggbb\", not {}",
                other.kind()
            )),
        }
    }

    /// The colour as a MapLibre expression or value.
    pub fn maplibre(&self) -> Value {
        match self {
            Self::Fixed(color) => color.css().into(),
            Self::Match {
                attribute,
                values,
                otherwise,
            } => {
                let mut expression = vec![json!("match"), json!(["to-string", ["get", attribute]])];
                for (value, color) in values {
                    expression.push(value.as_str().into());
                    expression.push(color.css().into());
                }
                expression.push(otherwise.unwrap_or(NONE).css().into());
                Value::Array(expression)
            }
            Self::Steps { attribute, stops } => {
                let mut expression = vec![
                    json!("step"),
                    json!(["to-number", ["get", attribute], 0]),
                    stops[0].1.css().into(),
                ];
                for (value, color) in &stops[1..] {
                    expression.push(json!(value));
                    expression.push(color.css().into());
                }
                Value::Array(expression)
            }
        }
    }

    /// The colour as a QGIS expression giving `r,g,b,a`.
    pub fn qgis_expression(&self) -> String {
        let text = |color: Rgba| qgis_string(&color.qgis());
        match self {
            Self::Fixed(color) => text(*color),
            Self::Match {
                attribute,
                values,
                otherwise,
            } => {
                let mut expression = String::from("CASE");
                for (value, color) in values {
                    expression.push_str(&format!(
                        " WHEN to_string({}) = {} THEN {}",
                        qgis_field(attribute),
                        qgis_string(value),
                        text(*color)
                    ));
                }
                expression.push_str(&format!(" ELSE {} END", text(otherwise.unwrap_or(NONE))));
                expression
            }
            Self::Steps { attribute, stops } => {
                let mut expression = String::from("CASE");
                for (value, color) in stops[1..].iter().rev() {
                    expression.push_str(&format!(
                        " WHEN {} >= {} THEN {}",
                        qgis_number_of(attribute),
                        number_text(*value),
                        text(*color)
                    ));
                }
                expression.push_str(&format!(" ELSE {} END", text(stops[0].1)));
                expression
            }
        }
    }

    /// The colour's classes for a QGIS renderer: each a filter (empty for
    /// every feature) and its colour, as a categorized or graduated
    /// renderer would list them. A category without a colour is left out.
    pub fn qgis_classes(&self) -> Vec<(String, String, Rgba)> {
        match self {
            Self::Fixed(color) => vec![(String::new(), String::new(), *color)],
            Self::Match {
                attribute,
                values,
                otherwise,
            } => {
                let field = format!("to_string({})", qgis_field(attribute));
                let mut classes = values
                    .iter()
                    .map(|(value, color)| {
                        (
                            value.clone(),
                            format!("{field} = {}", qgis_string(value)),
                            *color,
                        )
                    })
                    .collect::<Vec<_>>();
                // A transparent `else` draws nothing, as none does.
                if let Some(otherwise) = otherwise.filter(|c| c.0[3] > 0) {
                    let listed = values
                        .iter()
                        .map(|(value, _)| qgis_string(value))
                        .collect::<Vec<_>>()
                        .join(", ");
                    classes.push((
                        "other".into(),
                        format!("coalesce({field} NOT IN ({listed}), true)"),
                        otherwise,
                    ));
                }
                classes
            }
            Self::Steps { attribute, stops } => {
                let value = qgis_number_of(attribute);
                (0..stops.len())
                    .map(|i| {
                        let low =
                            (i > 0).then(|| format!("{value} >= {}", number_text(stops[i].0)));
                        let high = stops
                            .get(i + 1)
                            .map(|(next, _)| format!("{value} < {}", number_text(*next)));
                        let name = match stops.get(i + 1) {
                            Some((next, _)) => {
                                format!("{} to {}", number_text(stops[i].0), number_text(*next))
                            }
                            None => format!("{} and more", number_text(stops[i].0)),
                        };
                        let filter = [low, high].into_iter().flatten().collect::<Vec<_>>();
                        (name, filter.join(" AND "), stops[i].1)
                    })
                    .collect()
            }
        }
    }

    /// The colour as a fixed one: its own, or the first class's.
    pub fn first(&self) -> Rgba {
        match self {
            Self::Fixed(color) => *color,
            Self::Match { values, .. } => values[0].1,
            Self::Steps { stops, .. } => stops[0].1,
        }
    }
}

/// A QGIS field reference.
pub(crate) fn qgis_field(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A QGIS string literal.
pub(crate) fn qgis_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The attribute as a number in QGIS, 0 when it is missing, as MapLibre's
/// `to-number` reads it.
fn qgis_number_of(attribute: &str) -> String {
    format!("coalesce(to_real({}), 0)", qgis_field(attribute))
}

/// A number as text, without a needless fraction: `3`, `1.5`.
pub(crate) fn number_text(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn check_keys(node: &Node, at: &str, allowed: &[&str]) -> Result<(), String> {
    let Node::Map(entries) = node else {
        return Err(format!("{at} must be a map, not {}", node.kind()));
    };
    for (key, _) in entries {
        if !allowed.contains(&key.as_str()) {
            return Err(format!(
                "{at}: unknown key '{key}'; the keys are {}",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn number(node: &Node) -> Option<f64> {
    match node {
        Node::Int(i) => Some(*i as f64),
        Node::Double(d) if d.is_finite() => Some(*d),
        _ => None,
    }
}

fn attribute(node: Option<&Node>, at: &str) -> Result<String, String> {
    match node {
        Some(Node::Str(name)) if !name.is_empty() => Ok(name.clone()),
        _ => Err(format!("{at} must name an attribute")),
    }
}

/// `#rrggbb` or `#rrggbbaa`.
fn rgba(node: &Node, at: &str) -> Result<Rgba, String> {
    let text = node.as_str().unwrap_or_default();
    let hex = text.strip_prefix('#').unwrap_or("");
    let valid = matches!(hex.len(), 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(format!(
            "{at}: '{}' is not a colour; write \"#rrggbb\" or \"#rrggbbaa\"",
            node.text()
        ));
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255);
    Ok(Rgba([
        byte(0),
        byte(2),
        byte(4),
        if hex.len() == 8 { byte(6) } else { 255 },
    ]))
}

/// A positive number, `default` when the key is absent.
fn positive(node: &Node, key: &str, at: &str, default: f64) -> Result<f64, String> {
    match node.get(key) {
        None | Some(Node::Null) => Ok(default),
        Some(value) => number(value)
            .filter(|v| *v > 0.0)
            .ok_or_else(|| format!("{at}.{key} must be a number above 0")),
    }
}

fn opacity(node: &Node, at: &str) -> Result<f64, String> {
    match node.get("opacity") {
        None | Some(Node::Null) => Ok(1.0),
        Some(value) => number(value)
            .filter(|v| (0.0..=1.0).contains(v))
            .ok_or_else(|| format!("{at}.opacity must be a number from 0 to 1")),
    }
}

fn zoom(node: &Node, key: &str, at: &str) -> Result<Option<u8>, String> {
    match node.get(key) {
        None | Some(Node::Null) => Ok(None),
        Some(Node::Int(z)) if (0..=i64::from(MAX_ZOOM)).contains(z) => Ok(Some(*z as u8)),
        Some(_) => Err(format!("{at}.{key} must be a zoom from 0 to {MAX_ZOOM}")),
    }
}

fn color(node: &Node, key: &str, at: &str) -> Result<Option<Color>, String> {
    match node.get(key) {
        None | Some(Node::Null) => Ok(None),
        Some(value) => Color::parse(value, &format!("{at}.{key}")).map(Some),
    }
}

fn required_color(node: &Node, key: &str, at: &str) -> Result<Color, String> {
    color(node, key, at)?.ok_or_else(|| format!("{at} needs a {key}"))
}

/// A scalar `when` value as text, as the tile attribute's value reads.
fn when_value(node: &Node, at: &str) -> Result<String, String> {
    match node {
        Node::Str(s) => Ok(s.clone()),
        Node::Int(i) => Ok(i.to_string()),
        Node::Double(d) => Ok(number_text(*d)),
        Node::Bool(b) => Ok(b.to_string()),
        other => Err(format!(
            "{at} must be a value or a list of values, not {}",
            other.kind()
        )),
    }
}

/// Parses a `style` value: a rule, or a list of rules drawn in order.
pub(crate) fn parse_style(node: &Node, at: &str) -> Result<Vec<StyleRule>, String> {
    match node {
        Node::Map(_) => Ok(vec![parse_rule(node, at)?]),
        Node::List(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| parse_rule(item, &format!("{at}[{i}]")))
            .collect(),
        other => Err(format!(
            "{at} must be a map or a list of maps, not {}",
            other.kind()
        )),
    }
}

fn parse_rule(node: &Node, at: &str) -> Result<StyleRule, String> {
    check_keys(
        node,
        at,
        &[
            "when", "minzoom", "maxzoom", "fill", "line", "circle", "label",
        ],
    )?;
    let when = match node.get("when") {
        None | Some(Node::Null) => Vec::new(),
        Some(Node::Map(entries)) => entries
            .iter()
            .map(|(key, value)| {
                let at = format!("{at}.when.{key}");
                let values = match value {
                    Node::List(items) if items.is_empty() => {
                        return Err(format!("{at} is an empty list"));
                    }
                    Node::List(items) => items
                        .iter()
                        .map(|v| when_value(v, &at))
                        .collect::<Result<_, _>>()?,
                    single => vec![when_value(single, &at)?],
                };
                Ok((key.clone(), values))
            })
            .collect::<Result<_, String>>()?,
        Some(other) => {
            return Err(format!(
                "{at}.when must be a map of attribute to value, not {}",
                other.kind()
            ));
        }
    };
    let minzoom = zoom(node, "minzoom", at)?;
    let maxzoom = zoom(node, "maxzoom", at)?;
    if let (Some(min), Some(max)) = (minzoom, maxzoom)
        && min >= max
    {
        return Err(format!("{at}: minzoom must be below maxzoom"));
    }
    let fill = match node.get("fill") {
        None | Some(Node::Null) => None,
        Some(fill) => {
            let at = format!("{at}.fill");
            check_keys(fill, &at, &["color", "opacity", "outline"])?;
            Some(Fill {
                color: required_color(fill, "color", &at)?,
                opacity: opacity(fill, &at)?,
                outline: color(fill, "outline", &at)?,
            })
        }
    };
    let line = match node.get("line") {
        None | Some(Node::Null) => None,
        Some(line) => {
            let at = format!("{at}.line");
            check_keys(line, &at, &["color", "width", "dash", "opacity"])?;
            let dash = match line.get("dash") {
                None | Some(Node::Null) => None,
                Some(Node::List(items)) if !items.is_empty() => {
                    let dash = items
                        .iter()
                        .map(|n| number(n).filter(|v| *v >= 0.0))
                        .collect::<Option<Vec<_>>>()
                        .filter(|d| d.iter().any(|v| *v > 0.0))
                        .ok_or_else(|| {
                            format!(
                                "{at}.dash must be a list of dash and gap lengths, such as [4, 2]"
                            )
                        })?;
                    Some(dash)
                }
                Some(_) => {
                    return Err(format!(
                        "{at}.dash must be a list of dash and gap lengths, such as [4, 2]"
                    ));
                }
            };
            Some(Line {
                color: required_color(line, "color", &at)?,
                width: positive(line, "width", &at, 1.0)?,
                dash,
                opacity: opacity(line, &at)?,
            })
        }
    };
    let circle = match node.get("circle") {
        None | Some(Node::Null) => None,
        Some(circle) => {
            let at = format!("{at}.circle");
            check_keys(
                circle,
                &at,
                &["color", "radius", "stroke", "strokeWidth", "opacity"],
            )?;
            let stroke = color(circle, "stroke", &at)?;
            Some(Circle {
                color: required_color(circle, "color", &at)?,
                radius: positive(circle, "radius", &at, 4.0)?,
                stroke_width: positive(
                    circle,
                    "strokeWidth",
                    &at,
                    if stroke.is_some() { 1.0 } else { 0.0 },
                )?,
                stroke,
                opacity: opacity(circle, &at)?,
            })
        }
    };
    let label = match node.get("label") {
        None | Some(Node::Null) => None,
        Some(label) => {
            let at = format!("{at}.label");
            check_keys(
                label,
                &at,
                &["text", "size", "color", "halo", "minzoom", "placement"],
            )?;
            let text = match label.get("text") {
                Some(Node::Str(text)) => parse_text(text, &format!("{at}.text"))?,
                _ => return Err(format!("{at} needs a text, such as \"{{name}}\"")),
            };
            let along_lines = match label.get("placement") {
                None | Some(Node::Null) => false,
                Some(Node::Str(p)) if p == "point" => false,
                Some(Node::Str(p)) if p == "line" => true,
                Some(other) => {
                    return Err(format!(
                        "{at}.placement must be point or line, not '{}'",
                        other.text()
                    ));
                }
            };
            Some(Label {
                text,
                size: positive(label, "size", &at, 12.0)?,
                color: color(label, "color", &at)?.unwrap_or(Color::Fixed(Rgba([51, 51, 51, 255]))),
                halo: color(label, "halo", &at)?
                    .unwrap_or(Color::Fixed(Rgba([255, 255, 255, 255]))),
                minzoom: zoom(label, "minzoom", &at)?,
                along_lines,
            })
        }
    };
    if fill.is_none() && line.is_none() && circle.is_none() && label.is_none() {
        return Err(format!(
            "{at} draws nothing: give it a fill, line, circle or label"
        ));
    }
    Ok(StyleRule {
        when,
        minzoom,
        maxzoom,
        fill,
        line,
        circle,
        label,
    })
}

/// `"{name} {team}"` as its parts. `{{` and `}}` are literal braces.
fn parse_text(text: &str, at: &str) -> Result<Vec<TextPart>, String> {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                literal.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => return Err(format!("{at}: '{{' is not closed in \"{text}\"")),
                    }
                }
                let name = name.trim();
                if name.is_empty() {
                    return Err(format!("{at}: empty '{{}}' in \"{text}\""));
                }
                if !literal.is_empty() {
                    parts.push(TextPart::Literal(std::mem::take(&mut literal)));
                }
                parts.push(TextPart::Attribute(name.to_string()));
            }
            '}' => return Err(format!("{at}: '}}' without '{{' in \"{text}\"")),
            c => literal.push(c),
        }
    }
    if !literal.is_empty() {
        parts.push(TextPart::Literal(literal));
    }
    if parts.is_empty() {
        return Err(format!("{at} is empty"));
    }
    Ok(parts)
}

/// One tile layer's style rules.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LayerStyle {
    pub layer: String,
    pub rules: Vec<StyleRule>,
}

/// Reads a layer styles file: `layers:`, a list of `{id, style}`.
pub(crate) fn read_layer_styles(path: &Path) -> Result<Vec<LayerStyle>, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("could not read layer styles {}: {e}", path.display()))?;
    if metadata.len() > yaml::MAX_SCHEMA_BYTES as u64 {
        return Err(format!("layer styles {} are too large", path.display()));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read layer styles {}: {e}", path.display()))?;
    parse_layer_styles(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parses a layer styles file's text.
pub(crate) fn parse_layer_styles(text: &str) -> Result<Vec<LayerStyle>, String> {
    let root = yaml::parse(text)?;
    check_keys(&root, "the layer styles", &["layers"])?;
    let Some(Node::List(items)) = root.get("layers") else {
        return Err("the layer styles need a list of layers, each with an id and a style".into());
    };
    let mut layers: Vec<LayerStyle> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let at = format!("layers[{index}]");
        check_keys(item, &at, &["id", "style"])?;
        let layer = match item.get("id") {
            Some(Node::Str(id)) if !id.is_empty() => id.clone(),
            _ => return Err(format!("{at} needs an id: the tile layer it styles")),
        };
        let rules = match item.get("style") {
            None | Some(Node::Null) => return Err(format!("{at} ({layer}) needs a style")),
            Some(style) => parse_style(style, &format!("{at}.style"))?,
        };
        layers.push(LayerStyle { layer, rules });
    }
    Ok(layers)
}

/// MapLibre's filter for features of these geometry types.
fn geometry_filter(types: &[&str]) -> Value {
    json!(["match", ["geometry-type"], types, true, false])
}

const POLYGONS: &[&str] = &["Polygon", "MultiPolygon"];
const LINES: &[&str] = &["LineString", "MultiLineString"];
const POINTS: &[&str] = &["Point", "MultiPoint"];

/// The `when` tests as MapLibre filters.
fn when_filters(rule: &StyleRule) -> Vec<Value> {
    rule.when
        .iter()
        .map(|(attribute, values)| match values.as_slice() {
            [value] => json!(["==", ["to-string", ["get", attribute]], value]),
            values => json!(["in", ["to-string", ["get", attribute]], ["literal", values]]),
        })
        .collect()
}

/// The `when` tests as a QGIS expression (empty for none).
pub(crate) fn qgis_when(rule: &StyleRule) -> String {
    rule.when
        .iter()
        .map(|(attribute, values)| {
            let field = format!("to_string({})", qgis_field(attribute));
            match values.as_slice() {
                [value] => format!("{field} = {}", qgis_string(value)),
                values => format!(
                    "{field} IN ({})",
                    values
                        .iter()
                        .map(|v| qgis_string(v))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// The label's text as a MapLibre expression.
fn text_expression(parts: &[TextPart]) -> Value {
    let part = |part: &TextPart| match part {
        TextPart::Literal(text) => json!(text),
        TextPart::Attribute(name) => json!(["to-string", ["get", name]]),
    };
    match parts {
        [one] => part(one),
        parts => {
            let mut expression = vec![json!("concat")];
            expression.extend(parts.iter().map(part));
            Value::Array(expression)
        }
    }
}

/// The label's text as a QGIS expression.
pub(crate) fn qgis_text(parts: &[TextPart]) -> String {
    let part = |part: &TextPart| match part {
        TextPart::Literal(text) => qgis_string(text),
        TextPart::Attribute(name) => qgis_field(name),
    };
    match parts {
        [TextPart::Attribute(name)] => qgis_field(name),
        parts => format!(
            "concat({})",
            parts.iter().map(part).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// The MapLibre layers that draw `styles` from the vector source `source`.
/// Each rule's fills, lines and circles come in the layers' order; their
/// labels after all of them, so that no later fill covers them. Layer ids
/// are `{prefix}{layer}-{rule}-{fill|line|circle|label}`.
pub(crate) fn maplibre_layers(styles: &[LayerStyle], source: &str, prefix: &str) -> Vec<Value> {
    let mut shapes = Vec::new();
    let mut labels = Vec::new();
    for style in styles {
        let circles = style.rules.iter().any(|rule| rule.circle.is_some());
        for (index, rule) in style.rules.iter().enumerate() {
            let id = |kind: &str| format!("{prefix}{}-{index}-{kind}", style.layer);
            let layer = |kind: &str, kind_id: &str, geometry: Option<&[&str]>| {
                let mut filters = Vec::new();
                if let Some(types) = geometry {
                    filters.push(geometry_filter(types));
                }
                filters.extend(when_filters(rule));
                let mut layer = json!({
                    "id": id(kind_id),
                    "type": kind,
                    "source": source,
                    "source-layer": style.layer,
                });
                match filters.len() {
                    0 => {}
                    1 => layer["filter"] = filters.remove(0),
                    _ => {
                        let mut all = vec![json!("all")];
                        all.extend(filters);
                        layer["filter"] = Value::Array(all);
                    }
                }
                if let Some(min) = rule.minzoom {
                    layer["minzoom"] = min.into();
                }
                if let Some(max) = rule.maxzoom {
                    layer["maxzoom"] = max.into();
                }
                layer
            };
            if let Some(fill) = &rule.fill {
                let mut out = layer("fill", "fill", Some(POLYGONS));
                out["paint"] = json!({
                    "fill-color": fill.color.maplibre(),
                    "fill-opacity": fill.opacity,
                });
                if let Some(outline) = &fill.outline {
                    out["paint"]["fill-outline-color"] = outline.maplibre();
                }
                shapes.push(out);
            }
            if let Some(line) = &rule.line {
                let types: &[&str] = if rule.fill.is_some() {
                    LINES
                } else {
                    &["LineString", "MultiLineString", "Polygon", "MultiPolygon"]
                };
                let mut out = layer("line", "line", Some(types));
                out["layout"] = json!({
                    "line-join": "round",
                    "line-cap": if line.dash.is_some() { "butt" } else { "round" },
                });
                out["paint"] = json!({
                    "line-color": line.color.maplibre(),
                    "line-width": line.width,
                    "line-opacity": line.opacity,
                });
                if let Some(dash) = &line.dash {
                    out["paint"]["line-dasharray"] = json!(dash);
                }
                shapes.push(out);
            }
            if let Some(circle) = &rule.circle {
                let mut out = layer("circle", "circle", Some(POINTS));
                out["paint"] = json!({
                    "circle-color": circle.color.maplibre(),
                    "circle-radius": circle.radius,
                    "circle-opacity": circle.opacity,
                });
                if let Some(stroke) = &circle.stroke {
                    out["paint"]["circle-stroke-color"] = stroke.maplibre();
                    out["paint"]["circle-stroke-width"] = circle.stroke_width.into();
                    out["paint"]["circle-stroke-opacity"] = circle.opacity.into();
                }
                shapes.push(out);
            }
            if let Some(label) = &rule.label {
                let mut out = layer("symbol", "label", label.along_lines.then_some(LINES));
                let min = match (rule.minzoom, label.minzoom) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if let Some(min) = min {
                    out["minzoom"] = min.into();
                }
                out["layout"] = json!({
                    "text-field": text_expression(&label.text),
                    "text-font": [FONT],
                    "text-size": label.size,
                    "symbol-placement": if label.along_lines { "line" } else { "point" },
                });
                if label.along_lines {
                    out["layout"]["text-max-angle"] = 30.into();
                } else if circles {
                    // Below the layer's circles rather than over them.
                    out["layout"]["text-anchor"] = "top".into();
                    out["layout"]["text-offset"] = json!([0, 0.8]);
                }
                out["paint"] = json!({
                    "text-color": label.color.maplibre(),
                    "text-halo-color": label.halo.maplibre(),
                    "text-halo-width": 1.2,
                });
                labels.push(out);
            }
        }
    }
    shapes.extend(labels);
    shapes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Result<Vec<StyleRule>, String> {
        parse_style(&yaml::parse(text).unwrap(), "style")
    }

    #[test]
    fn reads_the_contract_example() {
        let rules = rules(
            r##"
when: {status: [assigned, active]}
minzoom: 10
maxzoom: 24
fill:   {color: "#ff000040", opacity: 0.25, outline: "#ff0000"}
line:   {color: {match: status, values: {active: "#d00000", assigned: "#ff8800"}, else: "#888888"}, width: 1.5, dash: [4, 2], opacity: 1}
circle: {color: {steps: size, stops: [[0, "#00ff00"], [10, "#0000ff"]]}, radius: 5, stroke: "#ffffff", strokeWidth: 1, opacity: 1}
label:  {text: "{name} {team}", size: 12, color: "#333333", halo: "#ffffff", minzoom: 13, placement: point}
"##,
        )
        .unwrap();
        assert_eq!(rules.len(), 1);
        let rule = &rules[0];
        assert_eq!(
            rule.when,
            [(
                "status".to_string(),
                vec!["assigned".into(), "active".into()]
            )]
        );
        assert_eq!((rule.minzoom, rule.maxzoom), (Some(10), Some(24)));
        assert_eq!(
            rule.fill.as_ref().unwrap().color,
            Color::Fixed(Rgba([255, 0, 0, 0x40]))
        );
        assert_eq!(rule.line.as_ref().unwrap().dash, Some(vec![4.0, 2.0]));
        let label = rule.label.as_ref().unwrap();
        assert_eq!(
            label.text,
            [
                TextPart::Attribute("name".into()),
                TextPart::Literal(" ".into()),
                TextPart::Attribute("team".into())
            ]
        );
        assert!(!label.along_lines);

        let layers = maplibre_layers(
            &[LayerStyle {
                layer: "segments".into(),
                rules: rules.clone(),
            }],
            "openmaptiles",
            "",
        );
        let ids = layers
            .iter()
            .map(|l| l["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            [
                "segments-0-fill",
                "segments-0-line",
                "segments-0-circle",
                "segments-0-label"
            ]
        );
        assert_eq!(layers[0]["paint"]["fill-color"], "rgba(255,0,0,0.251)");
        assert_eq!(
            layers[0]["filter"],
            json!([
                "all",
                [
                    "match",
                    ["geometry-type"],
                    ["Polygon", "MultiPolygon"],
                    true,
                    false
                ],
                [
                    "in",
                    ["to-string", ["get", "status"]],
                    ["literal", ["assigned", "active"]]
                ]
            ])
        );
        assert_eq!(
            layers[1]["paint"]["line-color"],
            json!([
                "match",
                ["to-string", ["get", "status"]],
                "active",
                "#d00000",
                "assigned",
                "#ff8800",
                "#888888"
            ])
        );
        assert_eq!(
            layers[1]["filter"][1],
            json!([
                "match",
                ["geometry-type"],
                ["LineString", "MultiLineString"],
                true,
                false
            ])
        );
        assert_eq!(
            layers[2]["paint"]["circle-color"],
            json!([
                "step",
                ["to-number", ["get", "size"], 0],
                "#00ff00",
                10.0,
                "#0000ff"
            ])
        );
        assert_eq!(layers[3]["minzoom"], 13);
        assert_eq!(layers[3]["maxzoom"], 24);
        assert_eq!(
            layers[3]["layout"]["text-field"],
            json!([
                "concat",
                ["to-string", ["get", "name"]],
                " ",
                ["to-string", ["get", "team"]]
            ])
        );
    }

    #[test]
    fn a_line_without_a_fill_outlines_polygons_and_labels_follow_every_shape() {
        let styles = [
            LayerStyle {
                layer: "a".into(),
                rules: rules(
                    "[{line: {color: '#000000'}}, {label: {text: '{ref}', placement: line}}]",
                )
                .unwrap(),
            },
            LayerStyle {
                layer: "b".into(),
                rules: rules("{circle: {color: '#000000'}}").unwrap(),
            },
        ];
        let layers = maplibre_layers(&styles, "src", "styles-");
        let ids = layers
            .iter()
            .map(|l| l["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            ["styles-a-0-line", "styles-b-0-circle", "styles-a-1-label"]
        );
        assert_eq!(
            layers[0]["filter"][2],
            json!(["LineString", "MultiLineString", "Polygon", "MultiPolygon"])
        );
        assert_eq!(layers[2]["layout"]["symbol-placement"], "line");
        assert_eq!(
            layers[2]["layout"]["text-field"],
            json!(["to-string", ["get", "ref"]])
        );
        assert_eq!(layers[2]["source"], "src");
    }

    #[test]
    fn mistakes_name_their_place() {
        let error = |text: &str| rules(text).unwrap_err();
        assert_eq!(
            error("{line: {colour: '#000000'}}"),
            "style.line: unknown key 'colour'; the keys are color, width, dash, opacity"
        );
        assert!(error("[{fill: {color: '#000'}}]").starts_with("style[0].fill.color: '#000'"));
        assert!(error("{fill: {color: red}}").contains("not a colour"));
        assert!(error("{fill: {}}").contains("style.fill needs a color"));
        assert!(error("{when: {a: 1}}").contains("draws nothing"));
        assert!(error("{line: {color: '#000000', width: 0}}").contains("style.line.width"));
        assert!(error("{line: {color: '#000000', dash: 4}}").contains("style.line.dash"));
        assert!(error("{minzoom: 12, maxzoom: 10, line: {color: '#000000'}}").contains("below"));
        assert!(error("{minzoom: 25, line: {color: '#000000'}}").contains("minzoom"));
        assert!(
            error("{fill: {color: {match: a, values: {x: '#00000'}}}}")
                .contains("style.fill.color.values.x")
        );
        assert!(
            error("{fill: {color: {steps: a, stops: [[10, '#000000'], [5, '#ffffff']]}}}")
                .contains("style.fill.color.stops[1]: the stops must rise")
        );
        assert!(
            error("{fill: {color: {steps: a, stops: [[0, '#000000']], else: '#ffffff'}}}")
                .contains("unknown key 'else'")
        );
        assert!(error("{label: {text: '{name'}}").contains("not closed"));
        assert!(error("{label: {text: '{name}', placement: curved}}").contains("point or line"));
        assert!(error("{when: {a: {b: 1}}, line: {color: '#000000'}}").contains("style.when.a"));
        assert!(error("fill").contains("a map or a list"));
    }

    #[test]
    fn layer_styles_files_are_strict() {
        let styles =
            parse_layer_styles("layers:\n  - id: teams\n    style: {fill: {color: '#00ff00'}}\n")
                .unwrap();
        assert_eq!(styles[0].layer, "teams");
        assert!(
            parse_layer_styles("layers: [{id: a, style: {fill: {color: '#00ff00'}}, extra: 1}]")
                .unwrap_err()
                .contains("layers[0]: unknown key 'extra'")
        );
        assert!(
            parse_layer_styles("layers: [{id: a}]")
                .unwrap_err()
                .contains("needs a style")
        );
        assert!(
            parse_layer_styles("styles: []")
                .unwrap_err()
                .contains("unknown key 'styles'")
        );
    }

    #[test]
    fn colours_become_qgis_expressions_and_classes() {
        let color = Color::Steps {
            attribute: "n".into(),
            stops: vec![
                (0.0, Rgba([0, 0, 0, 255])),
                (10.0, Rgba([255, 255, 255, 255])),
            ],
        };
        assert_eq!(
            color.qgis_expression(),
            "CASE WHEN coalesce(to_real(\"n\"), 0) >= 10 THEN '255,255,255,255' ELSE '0,0,0,255' END"
        );
        let classes = color.qgis_classes();
        assert_eq!(classes[0].1, "coalesce(to_real(\"n\"), 0) < 10");
        assert_eq!(classes[1].1, "coalesce(to_real(\"n\"), 0) >= 10");
        let color = Color::Match {
            attribute: "s".into(),
            values: vec![("a'b".into(), Rgba([1, 2, 3, 255]))],
            otherwise: Some(Rgba([0, 0, 0, 255])),
        };
        let classes = color.qgis_classes();
        assert_eq!(classes[0].1, "to_string(\"s\") = 'a''b'");
        assert_eq!(
            classes[1].1,
            "coalesce(to_string(\"s\") NOT IN ('a''b'), true)"
        );
    }
}
