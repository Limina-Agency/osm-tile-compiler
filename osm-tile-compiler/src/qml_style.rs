//! A native QGIS style (`.qml`) for a vector tile layer of an archive
//! `compile` writes: a `QgsVectorTileBasicRenderer` and a
//! `QgsVectorTileBasicLabeling` for the OpenMapTiles schema (with the opt-in
//! `sar` layer, `docs/sar.md`) or Shortbread. It follows the look of the
//! bundled MapLibre style, OSM Bright: its colours, its roads by class with
//! casings, its zoom-dependent widths and its labels, without the icon
//! sprite, which QGIS cannot load from a QML file.
//!
//! QGIS imports MapLibre styles too (`QgsMapBoxGlStyleConverter`), but drops
//! what it cannot convert; this style is written for QGIS, so nothing is
//! lost on the way. Widths follow the map's zoom through `@vector_tile_zoom`,
//! which QGIS counts as MapLibre does, so the stops are OSM Bright's.

use std::borrow::Cow;
use std::fmt::Write as _;

/// The schemas the QML style is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QmlSchema {
    OpenMapTiles,
    Shortbread,
}

/// The geometry a style draws, as QGIS numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Geom {
    Point = 0,
    Line = 1,
    Polygon = 2,
}

/// Width (or size) stops: (zoom, pixels), interpolated between as MapLibre
/// does with the line's base (see [`base_for`]); one stop is a fixed width.
type Stops = &'static [(f64, f64)];

/// A colour as `#rrggbb` or `#rrggbbaa`.
type Color = Cow<'static, str>;

enum Symbol {
    Fill {
        /// `None` draws no fill: only the outline.
        color: Option<Color>,
        outline: Option<(Color, f64)>,
    },
    Line {
        color: Color,
        width: Cow<'static, [(f64, f64)]>,
        /// The base of the exponential interpolation between the stops; 1
        /// is linear.
        base: f64,
        /// Dash and gap lengths in pixels, `;`-separated.
        dash: Option<Cow<'static, str>>,
        cap: &'static str,
    },
    Marker {
        color: Color,
        size: Cow<'static, [(f64, f64)]>,
        stroke: Option<(Color, f64)>,
    },
}

/// One style of the renderer: the features of `layer` that match
/// `filter`, drawn with `symbol` from `min` zoom up to `max` (-1 for none).
struct Rule {
    name: String,
    layer: Cow<'static, str>,
    filter: String,
    min: i32,
    max: i32,
    symbol: Symbol,
    /// The symbol's opacity, 0 to 1.
    opacity: f64,
    /// Data-defined properties of the symbol layer: (QGIS property key,
    /// expression).
    properties: Vec<(&'static str, String)>,
    /// A line symbol that draws the outlines of polygons.
    outlines: bool,
}

impl Rule {
    fn geom(&self) -> Geom {
        match self.symbol {
            Symbol::Fill { .. } => Geom::Polygon,
            Symbol::Line { .. } if self.outlines => Geom::Polygon,
            Symbol::Line { .. } => Geom::Line,
            Symbol::Marker { .. } => Geom::Point,
        }
    }

    /// A rule of the built-in styles: opaque, with nothing data-defined
    /// but its widths.
    fn plain(name: String, layer: &'static str, filter: String, min: i32, symbol: Symbol) -> Self {
        Self {
            name,
            layer: layer.into(),
            filter,
            min,
            max: -1,
            symbol,
            opacity: 1.0,
            properties: Vec::new(),
            outlines: false,
        }
    }
}

fn fill(name: &str, layer: &'static str, filter: &str, min: i32, color: &'static str) -> Rule {
    Rule::plain(
        name.into(),
        layer,
        filter.into(),
        min,
        Symbol::Fill {
            color: Some(color.into()),
            outline: None,
        },
    )
}

fn line(
    name: &str,
    layer: &'static str,
    filter: &str,
    min: i32,
    color: &'static str,
    width: Stops,
) -> Rule {
    Rule::plain(
        name.into(),
        layer,
        filter.into(),
        min,
        Symbol::Line {
            color: color.into(),
            width: Cow::Borrowed(width),
            base: base_for(name),
            dash: None,
            cap: "round",
        },
    )
}

/// The interpolation base OSM Bright gives the widths of the line style
/// `name`: 1.2 for roads and rivers, more for railways, streams and
/// aeroways, linear for boundaries and aerial ways.
fn base_for(name: &str) -> f64 {
    if name.contains("boundar") {
        if name.ends_with('4') { 1.4 } else { 1.0 }
    } else if name.contains("rail") || name.contains("transit") {
        1.4
    } else if name.contains("aeroway") {
        1.5
    } else if name.contains("stream")
        || name.contains("waterway-other")
        || name == "waterway-tunnel"
    {
        1.3
    } else if name.contains("cablecar") || name.contains("aerialway") {
        1.0
    } else {
        1.2
    }
}

impl Rule {
    fn dashed(mut self, pattern: &'static str) -> Self {
        if let Symbol::Line { dash, cap, .. } = &mut self.symbol {
            *dash = Some(pattern.into());
            *cap = "flat";
        }
        self
    }

    fn outlined(mut self, color: &'static str, width: f64) -> Self {
        if let Symbol::Fill { outline, .. } = &mut self.symbol {
            *outline = Some((color.into(), width));
        }
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Font {
    Regular,
    Bold,
    Italic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// Centred on the point.
    OverPoint,
    /// Beside the point, as for a POI whose marker it labels.
    AroundPoint,
    /// Along the line, following its curves.
    Curved,
    /// Horizontal, over a line.
    Horizontal,
}

/// One style of the labeling.
struct Label {
    name: String,
    layer: Cow<'static, str>,
    geom: Geom,
    filter: String,
    min: i32,
    max: i32,
    /// A QGIS expression for the text.
    text: String,
    size: f64,
    color: Color,
    halo: (Color, f64),
    font: Font,
    uppercase: bool,
    placement: Placement,
    /// 0 to 10: labels of higher priority are placed first.
    priority: u8,
    /// Data-defined label properties: (QGIS property key, expression).
    properties: Vec<(&'static str, String)>,
}

#[allow(clippy::too_many_arguments)]
fn label(
    name: &str,
    layer: &'static str,
    geom: Geom,
    filter: &str,
    min: i32,
    text: &str,
    size: f64,
    color: &'static str,
) -> Label {
    Label {
        name: name.into(),
        layer: layer.into(),
        geom,
        filter: filter.into(),
        min,
        max: -1,
        text: text.into(),
        size,
        color: color.into(),
        halo: ("#ffffffcc".into(), 1.2),
        font: Font::Regular,
        uppercase: false,
        placement: match geom {
            Geom::Line => Placement::Curved,
            _ => Placement::OverPoint,
        },
        priority: 5,
        properties: Vec::new(),
    }
}

impl Label {
    fn font(mut self, font: Font) -> Self {
        self.font = font;
        self
    }
    fn upper(mut self) -> Self {
        self.uppercase = true;
        self
    }
    fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }
    fn halo(mut self, color: &'static str, width: f64) -> Self {
        self.halo = (color.into(), width);
        self
    }
    fn around(mut self) -> Self {
        self.placement = Placement::AroundPoint;
        self
    }
    fn up_to(mut self, max: i32) -> Self {
        self.max = max;
        self
    }
}

/// The QML document for `schema`, with the `sar` layer's styles when `sar`
/// (OpenMapTiles only).
#[cfg(test)]
fn qml_style(schema: QmlSchema, sar: bool) -> String {
    qml_document(Some((schema, sar)), &[]).0
}

/// The QML document: the basemap's styles for `base` (none for an archive
/// of a schema of its own), then those each set of style blocks gives, in
/// order. Returns the document and its number of styles.
pub(crate) fn qml_document(
    base: Option<(QmlSchema, bool)>,
    blocks: &[&[crate::style_blocks::LayerStyle]],
) -> (String, usize) {
    let (mut rules, mut labels) = match base {
        Some((QmlSchema::OpenMapTiles, _)) => (omt_rules(), omt_labels()),
        Some((QmlSchema::Shortbread, _)) => (shortbread_rules(), shortbread_labels()),
        None => (Vec::new(), Vec::new()),
    };
    if let Some((QmlSchema::OpenMapTiles, true)) = base {
        rules.extend(sar_rules());
        labels.extend(sar_labels());
    }
    for styles in blocks {
        let (block_rules, block_labels) = block_styles(styles);
        rules.extend(block_rules);
        labels.extend(block_labels);
    }
    let mut out = String::new();
    out.push_str("<!DOCTYPE qgis PUBLIC 'http://mrcc.com/qgis.dtd' 'SYSTEM'>\n");
    out.push_str("<qgis version=\"3.40.0-Bratislava\" styleCategories=\"Symbology|Labeling\">\n");
    let _ = writeln!(
        out,
        "  <!-- {} for QGIS vector tile layers, written by {}.{} -->",
        match base {
            Some((QmlSchema::OpenMapTiles, true)) => "OpenMapTiles with the sar layer",
            Some((QmlSchema::OpenMapTiles, false)) => "OpenMapTiles",
            Some((QmlSchema::Shortbread, _)) => "Shortbread",
            None => "Style blocks",
        },
        crate::omt::GENERATOR,
        if base.is_some() {
            " Set the project's background colour to #f8f4f0 for OSM Bright's land."
        } else {
            ""
        }
    );
    out.push_str("  <renderer type=\"basic\">\n    <styles>\n");
    for rule in &rules {
        write_rule(&mut out, rule);
    }
    out.push_str("    </styles>\n  </renderer>\n");
    out.push_str("  <labeling type=\"basic\">\n    <styles>\n");
    for label in &labels {
        write_label(&mut out, label);
    }
    out.push_str("    </styles>\n  </labeling>\n");
    out.push_str("  <blendMode>0</blendMode>\n  <layerOpacity>1</layerOpacity>\n</qgis>\n");
    (out, rules.len() + labels.len())
}

/// `a AND b`, either of which may be empty.
fn and(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_owned(),
        (_, true) => a.to_owned(),
        _ => format!("({a}) AND ({b})"),
    }
}

/// The renderer and labeling styles of style blocks. A rule's colour by
/// category or range becomes one style per class, as QGIS's categorized
/// and graduated renderers list them, with the rule's `when` as each
/// style's filter; colours that vary besides it (an outline, a stroke, a
/// label's) are data-defined.
fn block_styles(styles: &[crate::style_blocks::LayerStyle]) -> (Vec<Rule>, Vec<Label>) {
    use crate::style_blocks::{Color as BlockColor, qgis_text, qgis_when};
    let mut rules = Vec::new();
    let mut labels = Vec::new();
    let varying = |color: &BlockColor| {
        (!matches!(color, BlockColor::Fixed(_))).then(|| color.qgis_expression())
    };
    for style in styles {
        let layer: Cow<'static, str> = style.layer.clone().into();
        // Point labels go beside the layer's circles rather than over them.
        let point_placement = if style.rules.iter().any(|rule| rule.circle.is_some()) {
            Placement::AroundPoint
        } else {
            Placement::OverPoint
        };
        for (index, block) in style.rules.iter().enumerate() {
            let when = qgis_when(block);
            let min = block.minzoom.map_or(-1, i32::from);
            // MapLibre's maxzoom is the first zoom not drawn; QGIS's the
            // last drawn.
            let max = block.maxzoom.map_or(-1, |z| i32::from(z) - 1);
            let name = |kind: &str, class: &str| {
                let name = format!("{} {index} {kind}", style.layer);
                if class.is_empty() {
                    name
                } else {
                    format!("{name}: {class}")
                }
            };
            let rule = |name: String, filter: String, symbol: Symbol, opacity: f64| Rule {
                name,
                layer: layer.clone(),
                filter,
                min,
                max,
                symbol,
                opacity,
                properties: Vec::new(),
                outlines: false,
            };
            if let Some(fill) = &block.fill {
                for (class, filter, color) in fill.color.qgis_classes() {
                    let mut out = rule(
                        name("fill", &class),
                        and(&when, &filter),
                        Symbol::Fill {
                            color: Some(color.hex().into()),
                            outline: fill.outline.as_ref().map(|c| (c.first().hex().into(), 1.0)),
                        },
                        fill.opacity,
                    );
                    if let Some(expression) = fill.outline.as_ref().and_then(varying) {
                        out.properties.push(("outlineColor", expression));
                    }
                    rules.push(out);
                }
            }
            if let Some(line) = &block.line {
                for (class, filter, color) in line.color.qgis_classes() {
                    let symbol = || Symbol::Line {
                        color: color.hex().into(),
                        width: Cow::Owned(vec![(0.0, line.width)]),
                        base: 1.0,
                        // MapLibre counts dashes in line widths, QGIS here
                        // in pixels.
                        dash: line.dash.as_ref().map(|dash| {
                            dash.iter()
                                .map(|d| number((d * line.width).max(0.01)))
                                .collect::<Vec<_>>()
                                .join(";")
                                .into()
                        }),
                        cap: if line.dash.is_some() { "flat" } else { "round" },
                    };
                    rules.push(rule(
                        name("line", &class),
                        and(&when, &filter),
                        symbol(),
                        line.opacity,
                    ));
                    if block.fill.is_none() {
                        let mut outline = rule(
                            name("outline", &class),
                            and(&when, &filter),
                            symbol(),
                            line.opacity,
                        );
                        outline.outlines = true;
                        rules.push(outline);
                    }
                }
            }
            if let Some(circle) = &block.circle {
                for (class, filter, color) in circle.color.qgis_classes() {
                    let mut out = rule(
                        name("circle", &class),
                        and(&when, &filter),
                        Symbol::Marker {
                            color: color.hex().into(),
                            size: Cow::Owned(vec![(0.0, circle.radius * 2.0)]),
                            stroke: circle
                                .stroke
                                .as_ref()
                                .map(|c| (c.first().hex().into(), circle.stroke_width)),
                        },
                        circle.opacity,
                    );
                    if let Some(expression) = circle.stroke.as_ref().and_then(varying) {
                        out.properties.push(("outlineColor", expression));
                    }
                    rules.push(out);
                }
            }
            if let Some(label) = &block.label {
                let geoms: &[(Geom, Placement)] = if label.along_lines {
                    &[(Geom::Line, Placement::Curved)]
                } else {
                    &[
                        (Geom::Point, point_placement),
                        (Geom::Polygon, Placement::OverPoint),
                        (Geom::Line, Placement::Horizontal),
                    ]
                };
                let mut properties = Vec::new();
                if let Some(expression) = varying(&label.color) {
                    properties.push(("Color", expression));
                }
                if let Some(expression) = varying(&label.halo) {
                    properties.push(("BufferColor", expression));
                }
                for (geom, placement) in geoms {
                    labels.push(Label {
                        name: name("label", ""),
                        layer: layer.clone(),
                        geom: *geom,
                        filter: when.clone(),
                        min: min.max(label.minzoom.map_or(-1, i32::from)),
                        max,
                        text: qgis_text(&label.text),
                        size: label.size,
                        color: label.color.first().hex().into(),
                        halo: (label.halo.first().hex().into(), 1.2),
                        font: Font::Regular,
                        uppercase: false,
                        placement: *placement,
                        priority: 5,
                        properties: properties.clone(),
                    });
                }
            }
        }
    }
    (rules, labels)
}

/// The number of renderer and labeling styles [`qml_style`] writes.
pub(crate) fn style_count(schema: QmlSchema, sar: bool) -> usize {
    let (rules, labels) = match schema {
        QmlSchema::OpenMapTiles => (omt_rules().len(), omt_labels().len()),
        QmlSchema::Shortbread => (shortbread_rules().len(), shortbread_labels().len()),
    };
    let extra = if sar && schema == QmlSchema::OpenMapTiles {
        sar_rules().len() + sar_labels().len()
    } else {
        0
    };
    rules + labels + extra
}

/// `text` escaped for an XML attribute.
fn xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            c => out.push(c),
        }
    }
    out
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` as QGIS's `r,g,b,a`.
fn rgba(color: &str) -> String {
    let hex = color.trim_start_matches('#');
    let hex = if hex.len() == 3 {
        hex.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        hex.to_owned()
    };
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("ff"), 16).unwrap_or(255);
    format!("{},{},{},{}", byte(0), byte(2), byte(4), byte(6))
}

fn number(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// How far `zoom` is between `z0` and `z1`, 0 to 1, with MapLibre's
/// exponential interpolation of the given base.
fn progress(zoom: f64, z0: f64, z1: f64, base: f64) -> f64 {
    if (base - 1.0).abs() < 1e-9 {
        (zoom - z0) / (z1 - z0)
    } else {
        (base.powf(zoom - z0) - 1.0) / (base.powf(z1 - z0) - 1.0)
    }
}

/// The width at `zoom`, interpolated between the stops.
fn width_at(stops: &[(f64, f64)], base: f64, zoom: f64) -> f64 {
    let (first, last) = (stops[0], stops[stops.len() - 1]);
    if zoom <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let ((z0, w0), (z1, w1)) = (pair[0], pair[1]);
        if zoom <= z1 {
            return w0 + (w1 - w0) * progress(zoom, z0, z1, base);
        }
    }
    last.1
}

/// A QGIS expression for the stops over `@vector_tile_zoom`, or `None` for
/// a fixed width. Widths stay above zero: QGIS draws a zero width as a
/// hairline, MapLibre not at all.
fn zoom_expression(stops: &[(f64, f64)], base: f64) -> Option<String> {
    if stops.len() < 2 {
        return None;
    }
    let w = |w: f64| number(w.max(0.1));
    let mut expression = format!(
        "CASE WHEN @vector_tile_zoom <= {} THEN {}",
        number(stops[0].0),
        w(stops[0].1)
    );
    for pair in stops.windows(2) {
        let ((z0, w0), (z1, w1)) = (pair[0], pair[1]);
        let segment = if (base - 1.0).abs() < 1e-9 {
            format!(
                "scale_linear(@vector_tile_zoom, {}, {}, {}, {})",
                number(z0),
                number(z1),
                w(w0),
                w(w1)
            )
        } else {
            // MapLibre's exponential interpolation, which QGIS's
            // scale_exponential (a power curve) is not.
            format!(
                "{} + {} * (power({}, @vector_tile_zoom - {}) - 1) / {}",
                w(w0),
                number(w1.max(0.1) - w0.max(0.1)),
                number(base),
                number(z0),
                number(base.powf(z1 - z0) - 1.0)
            )
        };
        let _ = write!(
            expression,
            " WHEN @vector_tile_zoom <= {} THEN {segment}",
            number(z1)
        );
    }
    let _ = write!(expression, " ELSE {} END", w(stops[stops.len() - 1].1));
    Some(expression)
}

/// The zoom from which the stops give a width above zero.
fn visible_from(stops: &[(f64, f64)]) -> i32 {
    match stops.iter().position(|&(_, w)| w > 0.0) {
        Some(0) | None => 0,
        Some(i) => {
            // Halfway into the segment where the width grows from zero.
            let (z0, z1) = (stops[i - 1].0, stops[i].0);
            ((z0 + z1) / 2.0).floor() as i32
        }
    }
}

fn option(out: &mut String, indent: &str, name: &str, value: &str) {
    let _ = writeln!(
        out,
        "{indent}<Option name=\"{name}\" value=\"{}\" type=\"QString\"/>",
        xml(value)
    );
}

/// Data-defined properties: each (QGIS property key, expression).
fn data_defined(out: &mut String, indent: &str, tag: &str, properties: &[(&str, String)]) {
    let _ = writeln!(out, "{indent}<{tag}>");
    let _ = writeln!(out, "{indent}  <Option type=\"Map\">");
    let _ = writeln!(
        out,
        "{indent}    <Option name=\"name\" value=\"\" type=\"QString\"/>"
    );
    if properties.is_empty() {
        let _ = writeln!(out, "{indent}    <Option name=\"properties\"/>");
    } else {
        let _ = writeln!(out, "{indent}    <Option name=\"properties\" type=\"Map\">");
        for (key, expression) in properties {
            let _ = writeln!(out, "{indent}      <Option name=\"{key}\" type=\"Map\">");
            let _ = writeln!(
                out,
                "{indent}        <Option name=\"active\" value=\"true\" type=\"bool\"/>"
            );
            let _ = writeln!(
                out,
                "{indent}        <Option name=\"expression\" value=\"{}\" type=\"QString\"/>",
                xml(expression)
            );
            let _ = writeln!(
                out,
                "{indent}        <Option name=\"type\" value=\"3\" type=\"int\"/>"
            );
            let _ = writeln!(out, "{indent}      </Option>");
        }
        let _ = writeln!(out, "{indent}    </Option>");
    }
    let _ = writeln!(
        out,
        "{indent}    <Option name=\"type\" value=\"collection\" type=\"QString\"/>"
    );
    let _ = writeln!(out, "{indent}  </Option>");
    let _ = writeln!(out, "{indent}</{tag}>");
}

fn write_rule(out: &mut String, rule: &Rule) {
    let min = match &rule.symbol {
        Symbol::Line { width, .. } => rule.min.max(visible_from(width)),
        _ => rule.min,
    };
    let _ = writeln!(
        out,
        "      <style name=\"{}\" layer=\"{}\" geometry=\"{}\" enabled=\"1\" expression=\"{}\" \
         min-zoom=\"{}\" max-zoom=\"{}\">",
        xml(&rule.name),
        xml(&rule.layer),
        rule.geom() as u8,
        xml(&rule.filter),
        if min <= 0 { -1 } else { min },
        rule.max
    );
    out.push_str("        <symbols>\n");
    // A line that outlines polygons is a line symbol layer in a fill
    // symbol.
    let (kind, class) = match rule.symbol {
        Symbol::Fill { .. } => ("fill", "SimpleFill"),
        Symbol::Line { .. } if rule.outlines => ("fill", "SimpleLine"),
        Symbol::Line { .. } => ("line", "SimpleLine"),
        Symbol::Marker { .. } => ("marker", "SimpleMarker"),
    };
    let _ = writeln!(
        out,
        "          <symbol type=\"{kind}\" name=\"0\" alpha=\"{}\" clip_to_extent=\"1\" \
         force_rhr=\"0\">",
        number(rule.opacity)
    );
    let _ = writeln!(
        out,
        "            <layer class=\"{class}\" enabled=\"1\" pass=\"0\" locked=\"0\">"
    );
    out.push_str("              <Option type=\"Map\">\n");
    let indent = "                ";
    let mut properties = Vec::new();
    match &rule.symbol {
        Symbol::Fill { color, outline } => {
            match color {
                Some(color) => {
                    option(out, indent, "color", &rgba(color));
                    option(out, indent, "style", "solid");
                }
                None => {
                    option(out, indent, "color", "0,0,0,0");
                    option(out, indent, "style", "no");
                }
            }
            match outline {
                Some((color, width)) => {
                    option(out, indent, "outline_style", "solid");
                    option(out, indent, "outline_color", &rgba(color));
                    option(out, indent, "outline_width", &number(*width));
                    option(out, indent, "outline_width_unit", "Pixel");
                }
                None => option(out, indent, "outline_style", "no"),
            }
        }
        Symbol::Line {
            color,
            width,
            base,
            dash,
            cap,
        } => {
            option(out, indent, "line_color", &rgba(color));
            option(
                out,
                indent,
                "line_width",
                &number(width_at(width, *base, 14.0).max(0.1)),
            );
            option(out, indent, "line_width_unit", "Pixel");
            option(out, indent, "capstyle", cap);
            option(out, indent, "joinstyle", "round");
            option(out, indent, "line_style", "solid");
            if let Some(dash) = dash {
                option(out, indent, "use_custom_dash", "1");
                option(out, indent, "customdash", dash);
                option(out, indent, "customdash_unit", "Pixel");
            }
            if let Some(expression) = zoom_expression(width, *base) {
                properties.push(("outlineWidth", expression));
            }
        }
        Symbol::Marker {
            color,
            size,
            stroke,
        } => {
            option(out, indent, "name", "circle");
            option(out, indent, "color", &rgba(color));
            option(out, indent, "size", &number(width_at(size, 1.0, 14.0)));
            option(out, indent, "size_unit", "Pixel");
            match stroke {
                Some((color, width)) => {
                    option(out, indent, "outline_style", "solid");
                    option(out, indent, "outline_color", &rgba(color));
                    option(out, indent, "outline_width", &number(*width));
                    option(out, indent, "outline_width_unit", "Pixel");
                }
                None => option(out, indent, "outline_style", "no"),
            }
            if let Some(expression) = zoom_expression(size, 1.0) {
                properties.push(("size", expression));
            }
        }
    }
    out.push_str("              </Option>\n");
    properties.extend(rule.properties.iter().cloned());
    data_defined(
        out,
        "              ",
        "data_defined_properties",
        &properties,
    );
    out.push_str("            </layer>\n          </symbol>\n        </symbols>\n      </style>\n");
}

fn write_label(out: &mut String, label: &Label) {
    let _ = writeln!(
        out,
        "      <style name=\"{}\" layer=\"{}\" geometry=\"{}\" enabled=\"1\" expression=\"{}\" \
         min-zoom=\"{}\" max-zoom=\"{}\">",
        xml(&label.name),
        xml(&label.layer),
        label.geom as u8,
        xml(&label.filter),
        if label.min <= 0 { -1 } else { label.min },
        label.max
    );
    out.push_str("        <settings calloutType=\"simple\">\n");
    let (weight, italic, named) = match label.font {
        Font::Regular => (50, 0, "Regular"),
        Font::Bold => (75, 0, "Bold"),
        Font::Italic => (50, 1, "Italic"),
    };
    let _ = writeln!(
        out,
        "          <text-style fieldName=\"{}\" isExpression=\"1\" fontFamily=\"Noto Sans\" \
         namedStyle=\"{named}\" fontWeight=\"{weight}\" fontItalic=\"{italic}\" fontSize=\"{}\" \
         fontSizeUnit=\"Pixel\" textColor=\"{}\" textOpacity=\"1\" capitalization=\"{}\" \
         fontLetterSpacing=\"0\" fontWordSpacing=\"0\" multilineHeight=\"1\" fontKerning=\"1\">",
        xml(&label.text),
        number(label.size),
        rgba(&label.color),
        u8::from(label.uppercase),
    );
    let _ = writeln!(
        out,
        "            <text-buffer bufferDraw=\"1\" bufferSize=\"{}\" bufferSizeUnits=\"Pixel\" \
         bufferColor=\"{}\" bufferOpacity=\"1\" bufferNoFill=\"1\" bufferJoinStyle=\"128\"/>",
        number(label.halo.1),
        rgba(&label.halo.0)
    );
    out.push_str("          </text-style>\n");
    out.push_str(
        "          <text-format wrapChar=\"\" autoWrapLength=\"12\" \
         useMaxLineLengthForAutoWrap=\"1\" multilineAlign=\"1\"/>\n",
    );
    let (placement, flags, dist, repeat) = match label.placement {
        Placement::OverPoint => (1, 10, 0.0, 0.0),
        Placement::AroundPoint => (0, 10, 2.0, 0.0),
        Placement::Curved => (3, 9, 0.0, 250.0),
        Placement::Horizontal => (4, 10, 0.0, 250.0),
    };
    let _ = writeln!(
        out,
        "          <placement placement=\"{placement}\" placementFlags=\"{flags}\" \
         dist=\"{}\" distUnits=\"Pixel\" quadOffset=\"4\" priority=\"{}\" \
         overlapHandling=\"PreventOverlap\" repeatDistance=\"{}\" repeatDistanceUnits=\"Pixel\" \
         maxCurvedCharAngleIn=\"25\" maxCurvedCharAngleOut=\"-25\" offsetType=\"0\" \
         xOffset=\"0\" yOffset=\"0\" offsetUnits=\"Pixel\" centroidInside=\"1\"/>",
        number(dist),
        label.priority,
        number(repeat)
    );
    let _ = writeln!(
        out,
        "          <rendering drawLabels=\"1\" obstacle=\"1\" obstacleType=\"1\" \
         obstacleFactor=\"1\" mergeLines=\"{}\" labelPerPart=\"0\" upsidedownLabels=\"0\" \
         minFeatureSize=\"0\" fontMinPixelSize=\"3\" fontMaxPixelSize=\"10000\" \
         fontLimitPixelSize=\"0\" scaleVisibility=\"0\" limitNumLabels=\"0\" \
         maxNumLabels=\"2000\" zIndex=\"0\" unplacedVisibility=\"0\"/>",
        u8::from(label.geom == Geom::Line)
    );
    data_defined(out, "          ", "dd_properties", &label.properties);
    out.push_str("        </settings>\n      </style>\n");
}

// The OpenMapTiles schema, after OSM Bright (style/osm-bright.json).

const NOT_BRIDGE_TUNNEL: &str = "coalesce(\"brunnel\", '') NOT IN ('bridge', 'tunnel')";
const NAME_LATIN: &str = "coalesce(\"name:latin\", \"name\")";
const NAME_TWO_LINES: &str = "concat(coalesce(\"name:latin\", \"name\"), CASE WHEN \
\"name:nonlatin\" IS NOT NULL THEN '\\n' || \"name:nonlatin\" ELSE '' END)";

/// A road class: its filter, casing and fill, and the zoom it starts at.
struct RoadClass {
    name: &'static str,
    filter: &'static str,
    casing: &'static str,
    casing_width: Stops,
    fill: &'static str,
    fill_width: Stops,
    min: i32,
}

/// OSM Bright's road classes, in the order they are drawn.
fn omt_road_classes() -> Vec<RoadClass> {
    const LINK_CASING: Stops = &[(12.0, 1.0), (13.0, 3.0), (14.0, 4.0), (20.0, 15.0)];
    const LINK_FILL: Stops = &[(12.5, 0.0), (13.0, 1.5), (14.0, 2.5), (20.0, 11.5)];
    vec![
        RoadClass {
            name: "motorway-link",
            filter: "\"class\" = 'motorway' AND coalesce(\"ramp\", 0) = 1",
            casing: "#e9ac77",
            casing_width: &[(12.0, 3.0), (13.0, 3.0), (14.0, 4.0), (20.0, 15.0)],
            fill: "#ffcc88",
            fill_width: &[(12.5, 1.5), (13.0, 1.5), (14.0, 2.5), (20.0, 11.5)],
            min: 11,
        },
        RoadClass {
            name: "link",
            filter: "\"class\" IN ('trunk', 'primary', 'secondary', 'tertiary') AND \
                     coalesce(\"ramp\", 0) = 1",
            casing: "#e9ac77",
            casing_width: LINK_CASING,
            fill: "#ffeeaa",
            fill_width: LINK_FILL,
            min: 13,
        },
        RoadClass {
            name: "minor",
            filter: "\"class\" IN ('minor', 'service', 'track')",
            casing: "#cfcdca",
            casing_width: &[(12.0, 0.5), (13.0, 1.0), (14.0, 4.0), (20.0, 15.0)],
            fill: "#ffffff",
            fill_width: &[(13.5, 0.0), (14.0, 2.5), (20.0, 11.5)],
            min: 12,
        },
        RoadClass {
            name: "secondary-tertiary",
            filter: "\"class\" IN ('secondary', 'tertiary') AND coalesce(\"ramp\", 0) <> 1",
            casing: "#e9ac77",
            casing_width: &[(8.0, 1.5), (20.0, 17.0)],
            fill: "#ffeeaa",
            fill_width: &[(6.5, 0.0), (8.0, 0.5), (20.0, 13.0)],
            min: 8,
        },
        RoadClass {
            name: "primary",
            filter: "\"class\" = 'primary' AND coalesce(\"ramp\", 0) <> 1",
            casing: "#e9ac77",
            casing_width: &[(7.0, 0.0), (8.0, 0.6), (9.0, 1.5), (20.0, 22.0)],
            fill: "#ffeeaa",
            fill_width: &[(8.5, 0.0), (9.0, 0.5), (20.0, 18.0)],
            min: 7,
        },
        RoadClass {
            name: "trunk",
            filter: "\"class\" = 'trunk' AND coalesce(\"ramp\", 0) <> 1",
            casing: "#e9ac77",
            casing_width: &[(5.0, 0.0), (6.0, 0.6), (7.0, 1.5), (20.0, 22.0)],
            fill: "#ffeeaa",
            fill_width: &[(6.5, 0.0), (7.0, 0.5), (20.0, 18.0)],
            min: 5,
        },
        RoadClass {
            name: "motorway",
            filter: "\"class\" = 'motorway' AND coalesce(\"ramp\", 0) <> 1",
            casing: "#e9ac77",
            casing_width: &[(4.0, 0.0), (5.0, 0.4), (6.0, 0.6), (7.0, 1.5), (20.0, 22.0)],
            fill: "#ffcc88",
            fill_width: &[(6.5, 0.0), (7.0, 0.5), (20.0, 18.0)],
            min: 4,
        },
    ]
}

/// The roads of one kind of crossing (tunnels, ground level or bridges):
/// every class's casing, then every class's fill, then the railways.
fn omt_roads(rules: &mut Vec<Rule>, brunnel: &str, tunnel: bool, bridge: bool) {
    let prefix = match (tunnel, bridge) {
        (true, _) => "tunnel-",
        (_, true) => "bridge-",
        _ => "highway-",
    };
    let and = |filter: &str| format!("{brunnel} AND ({filter})");
    let path = "\"class\" = 'path'";
    let path_casing = if bridge {
        &[(15.0, 1.2), (20.0, 18.0)][..]
    } else {
        &[(12.0, 0.5), (13.0, 1.0), (14.0, 2.0), (20.0, 9.25)][..]
    };
    let mut casing = line(
        &format!("{prefix}path-casing"),
        "transportation",
        &and(if bridge {
            path
        } else {
            "\"class\" = 'path' AND \"subclass\" = 'steps'"
        }),
        13,
        "#cfcdca",
        path_casing,
    );
    if tunnel {
        casing = casing.dashed("3;1.5");
    }
    rules.push(casing);
    for class in omt_road_classes() {
        let mut casing = line(
            &format!("{prefix}{}-casing", class.name),
            "transportation",
            &and(class.filter),
            class.min,
            if bridge && class.casing == "#e9ac77" {
                "#eba76b"
            } else {
                class.casing
            },
            class.casing_width,
        );
        if tunnel {
            casing = casing.dashed("4;2");
        }
        rules.push(casing);
    }
    rules.push(
        line(
            &format!("{prefix}path"),
            "transportation",
            &and("\"class\" = 'path' AND coalesce(\"subclass\", '') <> 'steps'"),
            14,
            "#ccbbaa",
            &[(15.0, 1.2), (20.0, 4.0)],
        )
        .dashed("3;1.5"),
    );
    rules.push(
        line(
            &format!("{prefix}path-steps"),
            "transportation",
            &and("\"class\" = 'path' AND \"subclass\" = 'steps'"),
            14,
            "#ffffff",
            &[(13.5, 0.0), (14.0, 1.25), (20.0, 5.75)],
        )
        .dashed("1;0.5"),
    );
    for class in omt_road_classes() {
        let fill = match (tunnel, class.fill) {
            (true, "#ffcc88") => "#ffdaa6",
            (true, "#ffeeaa") => "#fff4c6",
            (_, fill) => fill,
        };
        rules.push(line(
            &format!("{prefix}{}", class.name),
            "transportation",
            &and(class.filter),
            class.min,
            fill,
            class.fill_width,
        ));
    }
    const RAIL: Stops = &[(14.0, 0.4), (15.0, 0.75), (20.0, 2.0)];
    let rail = line(
        &format!("{prefix}railway"),
        "transportation",
        &and("\"class\" = 'rail' AND \"service\" IS NULL"),
        10,
        "#bbbbbb",
        RAIL,
    );
    if tunnel {
        rules.push(rail.dashed("3;3"));
        return;
    }
    rules.push(rail);
    rules.push(
        line(
            &format!("{prefix}railway-hatching"),
            "transportation",
            &and("\"class\" = 'rail' AND \"service\" IS NULL"),
            15,
            "#bbbbbb",
            &[(14.5, 0.0), (15.0, 3.0), (20.0, 8.0)],
        )
        .dashed("0.6;20"),
    );
    rules.push(line(
        &format!("{prefix}railway-transit"),
        "transportation",
        &and("\"class\" = 'transit' OR (\"class\" = 'rail' AND \"service\" IS NOT NULL)"),
        12,
        "#bababac4",
        &[(14.0, 0.4), (20.0, 1.0)],
    ));
}

fn omt_rules() -> Vec<Rule> {
    let mut rules = vec![
        fill(
            "landcover-glacier",
            "landcover",
            "\"subclass\" = 'glacier'",
            0,
            "#ffffff99",
        ),
        fill(
            "landuse-residential",
            "landuse",
            "\"class\" IN ('residential', 'suburb', 'neighbourhood')",
            0,
            "#eae6e166",
        ),
        fill(
            "landuse-commercial",
            "landuse",
            "\"class\" IN ('commercial', 'retail')",
            0,
            "#f2caca3b",
        ),
        fill(
            "landuse-industrial",
            "landuse",
            "\"class\" IN ('industrial', 'garages', 'dam', 'quarry')",
            0,
            "#fff4c257",
        ),
        fill(
            "landuse-cemetery",
            "landuse",
            "\"class\" = 'cemetery'",
            0,
            "#e0e4dd",
        ),
        fill(
            "landuse-hospital",
            "landuse",
            "\"class\" = 'hospital'",
            0,
            "#ffddee",
        ),
        fill(
            "landuse-school",
            "landuse",
            "\"class\" IN ('school', 'university', 'college', 'kindergarten')",
            0,
            "#f0e8f8",
        ),
        fill(
            "landuse-railway",
            "landuse",
            "\"class\" = 'railway'",
            0,
            "#eae6e166",
        ),
        fill(
            "landuse-stadium",
            "landuse",
            "\"class\" IN ('stadium', 'pitch', 'playground', 'track')",
            0,
            "#d8e8c8",
        ),
        fill(
            "landcover-wood",
            "landcover",
            "\"class\" = 'wood'",
            0,
            "#66aa441a",
        )
        .outlined("#00000008", 0.5),
        fill(
            "landcover-grass",
            "landcover",
            "\"class\" = 'grass'",
            0,
            "#d8e8c8",
        ),
        fill(
            "landcover-farmland",
            "landcover",
            "\"class\" = 'farmland'",
            0,
            "#eef0d5",
        ),
        fill(
            "landcover-wetland",
            "landcover",
            "\"class\" = 'wetland'",
            0,
            "#d6e8e4",
        ),
        fill("park", "park", "", 0, "#d8e8c8cc"),
        line(
            "waterway-tunnel",
            "waterway",
            "\"brunnel\" = 'tunnel'",
            14,
            "#a0c8f0",
            &[(13.0, 0.5), (20.0, 6.0)],
        )
        .dashed("2;4"),
        line(
            "waterway-other",
            "waterway",
            "\"class\" NOT IN ('canal', 'river', 'stream') AND coalesce(\"intermittent\", 0) \
             <> 1 AND coalesce(\"brunnel\", '') <> 'tunnel'",
            13,
            "#a0c8f0",
            &[(13.0, 0.5), (20.0, 2.0)],
        ),
        line(
            "waterway-stream-canal",
            "waterway",
            "\"class\" IN ('canal', 'stream') AND coalesce(\"intermittent\", 0) <> 1 AND \
             coalesce(\"brunnel\", '') <> 'tunnel'",
            12,
            "#a0c8f0",
            &[(13.0, 0.5), (20.0, 6.0)],
        ),
        line(
            "waterway-river",
            "waterway",
            "\"class\" = 'river' AND coalesce(\"intermittent\", 0) <> 1 AND \
             coalesce(\"brunnel\", '') <> 'tunnel'",
            0,
            "#a0c8f0",
            &[(10.0, 0.8), (20.0, 6.0)],
        ),
        line(
            "waterway-intermittent",
            "waterway",
            "\"intermittent\" = 1 AND coalesce(\"brunnel\", '') <> 'tunnel'",
            12,
            "#a0c8f0",
            &[(13.0, 0.5), (20.0, 4.0)],
        )
        .dashed("4;3"),
        fill(
            "water",
            "water",
            "coalesce(\"intermittent\", 0) <> 1 AND coalesce(\"brunnel\", '') <> 'tunnel'",
            0,
            "#bfd9f2",
        ),
        fill(
            "water-intermittent",
            "water",
            "\"intermittent\" = 1",
            0,
            "#bfd9f2b3",
        ),
        fill(
            "landcover-ice-shelf",
            "landcover",
            "\"subclass\" = 'ice_shelf'",
            0,
            "#ffffff99",
        ),
        fill(
            "landcover-sand",
            "landcover",
            "\"class\" = 'sand'",
            0,
            "#f5eebc",
        ),
        fill("building", "building", "", 13, "#dfdbd7").outlined("#cfc8c0", 0.5),
    ];
    omt_roads(&mut rules, "\"brunnel\" = 'tunnel'", true, false);
    rules.push(
        line(
            "ferry",
            "transportation",
            "\"class\" = 'ferry'",
            0,
            "#6c9fb6",
            &[(0.0, 1.1)],
        )
        .dashed("4;4"),
    );
    rules.extend([
        line(
            "aeroway-taxiway-casing",
            "aeroway",
            "\"class\" = 'taxiway'",
            12,
            "#999999",
            &[(11.0, 2.0), (17.0, 12.0)],
        ),
        line(
            "aeroway-runway-casing",
            "aeroway",
            "\"class\" = 'runway'",
            12,
            "#999999",
            &[(11.0, 5.0), (17.0, 55.0)],
        ),
        fill(
            "aeroway-area",
            "aeroway",
            "\"class\" IN ('runway', 'taxiway')",
            13,
            "#ffffff",
        ),
        line(
            "aeroway-taxiway",
            "aeroway",
            "\"class\" = 'taxiway'",
            12,
            "#ffffff",
            &[(11.0, 1.0), (17.0, 10.0)],
        ),
        line(
            "aeroway-runway",
            "aeroway",
            "\"class\" = 'runway'",
            12,
            "#ffffff",
            &[(11.0, 4.0), (17.0, 50.0)],
        ),
        fill(
            "road-area-pier",
            "transportation",
            "\"class\" = 'pier'",
            0,
            "#f8f4f0",
        ),
        line(
            "road-pier",
            "transportation",
            "\"class\" = 'pier'",
            0,
            "#f8f4f0",
            &[(15.0, 1.0), (17.0, 4.0)],
        ),
        fill(
            "highway-area",
            "transportation",
            "\"class\" <> 'pier'",
            0,
            "#e3e3e38f",
        )
        .outlined("#cfcdca", 0.5),
    ]);
    omt_roads(&mut rules, NOT_BRIDGE_TUNNEL, false, false);
    omt_roads(&mut rules, "\"brunnel\" = 'bridge'", false, true);
    rules.extend([
        line(
            "cablecar",
            "transportation",
            "\"subclass\" = 'cable_car'",
            13,
            "#b3b3b3",
            &[(11.0, 1.0), (19.0, 2.5)],
        ),
        line(
            "boundary-land-level-4",
            "boundary",
            "\"admin_level\" >= 3 AND \"admin_level\" <= 8 AND coalesce(\"maritime\", 0) <> 1",
            2,
            "#9e9cab",
            &[(4.0, 0.4), (5.0, 1.0), (12.0, 3.0)],
        )
        .dashed("6;2;2;2"),
        line(
            "boundary-land-level-2",
            "boundary",
            "\"admin_level\" = 2 AND coalesce(\"maritime\", 0) <> 1 AND \
             coalesce(\"disputed\", 0) <> 1",
            0,
            "#a4a2ae",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        ),
        line(
            "boundary-land-disputed",
            "boundary",
            "coalesce(\"maritime\", 0) <> 1 AND \"disputed\" = 1",
            0,
            "#afadb8",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        )
        .dashed("2;6"),
        line(
            "boundary-water",
            "boundary",
            "\"admin_level\" IN (2, 4) AND \"maritime\" = 1",
            4,
            "#9abdd6",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        ),
        Rule {
            name: "poi".into(),
            layer: "poi".into(),
            filter: "\"rank\" <= 14 AND \"name\" IS NOT NULL".into(),
            min: 14,
            max: -1,
            opacity: 1.0,
            properties: Vec::new(),
            outlines: false,
            symbol: Symbol::Marker {
                color: "#8c8279".into(),
                size: Cow::Borrowed(&[(14.0, 4.0), (18.0, 6.0)]),
                stroke: Some(("#ffffff".into(), 1.0)),
            },
        },
        Rule {
            name: "poi-minor".into(),
            layer: "poi".into(),
            filter: "\"rank\" > 14 AND \"name\" IS NOT NULL".into(),
            min: 16,
            max: -1,
            opacity: 1.0,
            properties: Vec::new(),
            outlines: false,
            symbol: Symbol::Marker {
                color: "#a69e96".into(),
                size: Cow::Borrowed(&[(16.0, 3.0), (18.0, 5.0)]),
                stroke: Some(("#ffffff".into(), 1.0)),
            },
        },
    ]);
    rules
}

fn omt_labels() -> Vec<Label> {
    let point = Geom::Point;
    let water = "#74aee9";
    vec![
        label(
            "waterway-name",
            "waterway",
            Geom::Line,
            "\"name\" IS NOT NULL",
            13,
            NAME_LATIN,
            14.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label(
            "water-name-lakeline",
            "water_name",
            Geom::Line,
            "",
            0,
            NAME_LATIN,
            14.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label(
            "water-name-ocean",
            "water_name",
            point,
            "\"class\" = 'ocean'",
            0,
            NAME_LATIN,
            14.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label(
            "water-name-other",
            "water_name",
            point,
            "\"class\" <> 'ocean'",
            0,
            NAME_TWO_LINES,
            13.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label(
            "poi-level-3",
            "poi",
            point,
            "\"rank\" >= 25 AND coalesce(\"level\", 0) = 0",
            16,
            NAME_TWO_LINES,
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .around()
        .priority(2),
        label(
            "poi-level-2",
            "poi",
            point,
            "\"rank\" >= 15 AND \"rank\" <= 24 AND coalesce(\"level\", 0) = 0",
            15,
            NAME_TWO_LINES,
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .around()
        .priority(3),
        label(
            "poi-level-1",
            "poi",
            point,
            "\"rank\" <= 14 AND \"name\" IS NOT NULL AND coalesce(\"level\", 0) = 0",
            14,
            NAME_TWO_LINES,
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .around()
        .priority(4),
        label(
            "poi-railway",
            "poi",
            point,
            "\"name\" IS NOT NULL AND \"class\" = 'railway' AND \"subclass\" = 'station'",
            13,
            NAME_TWO_LINES,
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .around()
        .priority(5),
        label(
            "highway-name-path",
            "transportation_name",
            Geom::Line,
            "\"class\" = 'path'",
            15,
            NAME_LATIN,
            12.0,
            "#b49e88",
        )
        .halo("#f8f4f0", 0.5)
        .priority(2),
        label(
            "highway-name-minor",
            "transportation_name",
            Geom::Line,
            "\"class\" IN ('minor', 'service', 'track')",
            15,
            NAME_LATIN,
            12.0,
            "#776655",
        )
        .halo("#ffffff", 1.0)
        .priority(3),
        label(
            "highway-name-major",
            "transportation_name",
            Geom::Line,
            "\"class\" IN ('primary', 'secondary', 'tertiary', 'trunk')",
            12,
            NAME_LATIN,
            12.5,
            "#776655",
        )
        .halo("#ffffff", 1.0)
        .priority(4),
        label(
            "highway-ref",
            "transportation_name",
            Geom::Line,
            "\"ref\" IS NOT NULL AND \"ref_length\" <= 6 AND \"class\" IN ('motorway', 'trunk')",
            8,
            "\"ref\"",
            10.0,
            "#555555",
        )
        .halo("#ffffff", 1.5)
        .priority(4),
        label(
            "airport-label-major",
            "aerodrome_label",
            point,
            "\"iata\" IS NOT NULL",
            10,
            NAME_TWO_LINES,
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .priority(6),
        label(
            "place-other",
            "place",
            point,
            "\"class\" NOT IN ('city', 'town', 'village', 'state', 'country', 'continent')",
            0,
            NAME_TWO_LINES,
            11.0,
            "#663333",
        )
        .font(Font::Bold)
        .upper()
        .priority(6),
        label(
            "place-village",
            "place",
            point,
            "\"class\" = 'village'",
            0,
            NAME_TWO_LINES,
            14.0,
            "#333333",
        )
        .priority(7),
        label(
            "place-town",
            "place",
            point,
            "\"class\" = 'town'",
            0,
            NAME_TWO_LINES,
            16.0,
            "#333333",
        )
        .priority(8),
        label(
            "place-state",
            "place",
            point,
            "\"class\" = 'state'",
            0,
            NAME_LATIN,
            11.0,
            "#663333",
        )
        .font(Font::Bold)
        .upper()
        .priority(8),
        label(
            "place-city",
            "place",
            point,
            "\"class\" = 'city'",
            0,
            NAME_TWO_LINES,
            18.0,
            "#333333",
        )
        .priority(9),
        label(
            "place-country",
            "place",
            point,
            "\"class\" = 'country'",
            0,
            NAME_LATIN,
            14.0,
            "#333344",
        )
        .font(Font::Bold)
        .upper()
        .halo("#ffffffcc", 2.0)
        .priority(10),
        label(
            "place-continent",
            "place",
            point,
            "\"class\" = 'continent'",
            0,
            NAME_LATIN,
            14.0,
            "#333344",
        )
        .font(Font::Bold)
        .upper()
        .halo("#ffffffcc", 2.0)
        .priority(10)
        .up_to(1),
    ]
}

// The opt-in `sar` layer, after style/sar-layers.json.

fn sar_rules() -> Vec<Rule> {
    let trail = |name: &str, filter: &str, color: &'static str| {
        line(
            name,
            "sar",
            &format!("\"class\" = 'trail' AND ({filter})"),
            12,
            color,
            &[(12.0, 1.5), (16.0, 3.5)],
        )
        .dashed("6;3")
    };
    let point = |name: &str, filter: &str, color: &'static str| Rule {
        name: name.into(),
        layer: "sar".into(),
        filter: filter.into(),
        min: 10,
        max: -1,
        opacity: 1.0,
        properties: Vec::new(),
        outlines: false,
        symbol: Symbol::Marker {
            color: color.into(),
            size: Cow::Borrowed(&[(10.0, 6.0), (14.0, 12.0)]),
            stroke: Some(("#ffffff".into(), 1.5)),
        },
    };
    let mut rules = vec![
        line(
            "sar-cliff",
            "sar",
            "\"class\" = 'hazard' AND \"subclass\" = 'cliff'",
            13,
            "#7a5c3d",
            &[(13.0, 1.5), (16.0, 4.0)],
        )
        .dashed("2;2"),
        line(
            "sar-power-line",
            "sar",
            "\"class\" = 'hazard' AND \"subclass\" = 'power_line'",
            11,
            "#5f5f5f",
            &[(11.0, 1.2)],
        )
        .dashed("6;2;1;2"),
        line(
            "sar-minor-line",
            "sar",
            "\"class\" = 'hazard' AND \"subclass\" = 'minor_line'",
            11,
            "#5f5f5f",
            &[(11.0, 0.6)],
        )
        .dashed("6;2;1;2"),
        trail(
            "sar-trail",
            "\"sac_scale\" IS NULL OR \"sac_scale\" NOT IN ('hiking', 'mountain_hiking', \
             'demanding_mountain_hiking', 'alpine_hiking', 'demanding_alpine_hiking', \
             'difficult_alpine_hiking')",
            "#ff7f00",
        ),
        trail("sar-trail-hiking", "\"sac_scale\" = 'hiking'", "#33a02c"),
        trail(
            "sar-trail-mountain-hiking",
            "\"sac_scale\" = 'mountain_hiking'",
            "#1f78b4",
        ),
        trail(
            "sar-trail-demanding-mountain-hiking",
            "\"sac_scale\" = 'demanding_mountain_hiking'",
            "#ff7f00",
        ),
        trail(
            "sar-trail-alpine-hiking",
            "\"sac_scale\" = 'alpine_hiking'",
            "#e31a1c",
        ),
        trail(
            "sar-trail-demanding-alpine-hiking",
            "\"sac_scale\" = 'demanding_alpine_hiking'",
            "#b10026",
        ),
        trail(
            "sar-trail-difficult-alpine-hiking",
            "\"sac_scale\" = 'difficult_alpine_hiking'",
            "#000000",
        ),
    ];
    // Version 2's status lines, above the trails, coloured by status and
    // dashed where the way is closed or blocked.
    let status_width: Stops = &[(10.0, 2.0), (14.0, 4.0), (18.0, 10.0)];
    for &(subclass, color) in SAR_STATUS_COLORS {
        let rule = line(
            &format!("sar-status-{subclass}"),
            "sar",
            &format!("\"class\" = 'status' AND \"subclass\" = '{subclass}'"),
            10,
            color,
            status_width,
        );
        rules.push(if matches!(subclass, "closed" | "blocked") {
            rule.dashed("4;2")
        } else {
            rule
        });
    }
    rules.extend([
        point(
            "sar-point",
            "\"class\" NOT IN ('shelter', 'water', 'emergency', 'landing', 'hazard', 'status')",
            "#000000",
        ),
        point("sar-shelter", "\"class\" = 'shelter'", "#8a4b08"),
        point("sar-water", "\"class\" = 'water'", "#1f78b4"),
        point("sar-emergency", "\"class\" = 'emergency'", "#e31a1c"),
        point("sar-landing", "\"class\" = 'landing'", "#6a3d9a"),
        point("sar-hazard", "\"class\" = 'hazard'", "#4d4d4d"),
    ]);
    for &(subclass, color) in SAR_STATUS_COLORS {
        rules.push(Rule {
            min: 12,
            symbol: Symbol::Marker {
                color: color.into(),
                size: std::borrow::Cow::Borrowed(&[(12.0, 8.0), (16.0, 16.0)]),
                stroke: Some(("#ffffff".into(), 1.5)),
            },
            ..point(
                &format!("sar-status-point-{subclass}"),
                &format!("\"class\" = 'status' AND \"subclass\" = '{subclass}'"),
                color,
            )
        });
    }
    rules
}

/// The colour of each `status` subclass, as style/sar-layers.json has them.
const SAR_STATUS_COLORS: &[(&str, &str)] = &[
    ("open", "#1a9641"),
    ("closed", "#d7191c"),
    ("blocked", "#d7191c"),
    ("destroyed", "#7f0000"),
    ("flooded", "#2c7bb6"),
    ("damaged", "#fd8d3c"),
    ("obstacle", "#7b3294"),
];

fn sar_labels() -> Vec<Label> {
    vec![
        label(
            "sar-trail-name",
            "sar",
            Geom::Line,
            "\"class\" = 'trail' AND \"name\" IS NOT NULL",
            14,
            "\"name\"",
            11.0,
            "#444444",
        )
        .halo("#ffffffcc", 1.5)
        .priority(5),
        label(
            "sar-point-label",
            "sar",
            Geom::Point,
            "\"class\" <> 'status' AND (\"name\" IS NOT NULL OR \"ref\" IS NOT NULL)",
            12,
            "coalesce(\"name\", \"ref\")",
            11.0,
            "#333333",
        )
        .halo("#ffffffe6", 1.5)
        .around()
        .priority(7),
        label(
            "sar-status-label",
            "sar",
            Geom::Point,
            "\"class\" = 'status'",
            13,
            "coalesce(\"name\", \"obstacle\", \"subclass\")",
            11.0,
            "#7f0000",
        )
        .halo("#ffffffe6", 1.5)
        .around()
        .priority(8),
    ]
}

// Shortbread, in OSM Bright's colours.

fn shortbread_rules() -> Vec<Rule> {
    let kind = |kinds: &str| format!("\"kind\" IN ({kinds})");
    let mut rules = vec![
        fill("ocean", "ocean", "", 0, "#bfd9f2"),
        fill(
            "land-residential",
            "land",
            &kind("'residential'"),
            0,
            "#eae6e166",
        ),
        fill(
            "land-commercial",
            "land",
            &kind("'commercial', 'retail'"),
            0,
            "#f2caca3b",
        ),
        fill(
            "land-industrial",
            "land",
            &kind(
                "'industrial', 'garages', 'railway', 'quarry', 'landfill', 'brownfield', \
                 'greenfield'",
            ),
            0,
            "#fff4c257",
        ),
        fill(
            "land-cemetery",
            "land",
            &kind("'cemetery', 'grave_yard'"),
            0,
            "#e0e4dd",
        ),
        fill(
            "land-farmland",
            "land",
            &kind(
                "'farmland', 'farmyard', 'orchard', 'vineyard', 'plant_nursery', 'greenhouse_horticulture'",
            ),
            0,
            "#eef0d5",
        ),
        fill(
            "land-grass",
            "land",
            &kind(
                "'grass', 'grassland', 'meadow', 'park', 'village_green', 'recreation_ground', \
                 'garden', 'golf_course', 'miniature_golf', 'playground', 'allotments', \
                 'heath', 'scrub'",
            ),
            0,
            "#d8e8c8",
        ),
        fill("land-forest", "land", &kind("'forest'"), 0, "#66aa4433"),
        fill(
            "land-wetland",
            "land",
            &kind("'swamp', 'bog', 'string_bog', 'wet_meadow', 'marsh'"),
            0,
            "#d6e8e4",
        ),
        fill("land-sand", "land", &kind("'sand', 'beach'"), 0, "#f5eebc"),
        fill(
            "land-rock",
            "land",
            &kind("'bare_rock', 'scree', 'shingle'"),
            0,
            "#e0dcd6",
        ),
        fill("sites-hospital", "sites", &kind("'hospital'"), 0, "#ffddee"),
        fill(
            "sites-school",
            "sites",
            &kind("'school', 'university', 'college'"),
            0,
            "#f0e8f8",
        ),
        line(
            "water-lines-river",
            "water_lines",
            &kind("'river', 'canal'"),
            0,
            "#a0c8f0",
            &[(10.0, 0.8), (20.0, 6.0)],
        ),
        line(
            "water-lines-stream",
            "water_lines",
            &kind("'stream', 'ditch', 'drain'"),
            13,
            "#a0c8f0",
            &[(13.0, 0.5), (20.0, 2.0)],
        ),
        fill(
            "water-polygons",
            "water_polygons",
            "\"kind\" <> 'glacier'",
            0,
            "#bfd9f2",
        ),
        fill(
            "water-glacier",
            "water_polygons",
            &kind("'glacier'"),
            0,
            "#ffffff99",
        ),
        fill("dam-polygons", "dam_polygons", "", 0, "#f0ece8"),
        line(
            "dam-lines",
            "dam_lines",
            "",
            12,
            "#cfcdca",
            &[(12.0, 1.0), (18.0, 4.0)],
        ),
        fill("pier-polygons", "pier_polygons", "", 0, "#f8f4f0"),
        line(
            "pier-lines",
            "pier_lines",
            "",
            0,
            "#f8f4f0",
            &[(15.0, 1.0), (17.0, 4.0)],
        ),
        fill("buildings", "buildings", "", 13, "#dfdbd7").outlined("#cfc8c0", 0.5),
        fill("street-polygons", "street_polygons", "", 0, "#e3e3e38f").outlined("#cfcdca", 0.5),
        fill("bridges", "bridges", "", 0, "#f0ece8").outlined("#cfcdca", 0.5),
        line("ferries", "ferries", "", 0, "#6c9fb6", &[(0.0, 1.1)]).dashed("4;4"),
    ];
    shortbread_streets(&mut rules, "coalesce(\"tunnel\", false)", "tunnel-");
    shortbread_streets(
        &mut rules,
        "NOT coalesce(\"tunnel\", false) AND NOT coalesce(\"bridge\", false)",
        "streets-",
    );
    shortbread_streets(&mut rules, "coalesce(\"bridge\", false)", "bridge-");
    rules.extend([
        line(
            "aerialways",
            "aerialways",
            "",
            13,
            "#b3b3b3",
            &[(11.0, 1.0), (19.0, 2.5)],
        ),
        line(
            "boundaries-4",
            "boundaries",
            "\"admin_level\" >= 3 AND NOT coalesce(\"maritime\", false)",
            2,
            "#9e9cab",
            &[(4.0, 0.4), (5.0, 1.0), (12.0, 3.0)],
        )
        .dashed("6;2;2;2"),
        line(
            "boundaries-2",
            "boundaries",
            "\"admin_level\" = 2 AND NOT coalesce(\"maritime\", false) AND \
             NOT coalesce(\"disputed\", false)",
            0,
            "#a4a2ae",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        ),
        line(
            "boundaries-disputed",
            "boundaries",
            "NOT coalesce(\"maritime\", false) AND coalesce(\"disputed\", false)",
            0,
            "#afadb8",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        )
        .dashed("2;6"),
        line(
            "boundaries-maritime",
            "boundaries",
            "coalesce(\"maritime\", false)",
            4,
            "#9abdd6",
            &[(0.0, 0.6), (4.0, 1.4), (5.0, 2.0), (12.0, 8.0)],
        ),
        Rule {
            name: "public-transport".into(),
            layer: "public_transport".into(),
            filter: String::new(),
            min: 14,
            max: -1,
            opacity: 1.0,
            properties: Vec::new(),
            outlines: false,
            symbol: Symbol::Marker {
                color: "#7a8ca8".into(),
                size: Cow::Borrowed(&[(14.0, 4.0), (18.0, 6.0)]),
                stroke: Some(("#ffffff".into(), 1.0)),
            },
        },
        Rule {
            name: "pois".into(),
            layer: "pois".into(),
            filter: "\"name\" IS NOT NULL".into(),
            min: 15,
            max: -1,
            opacity: 1.0,
            properties: Vec::new(),
            outlines: false,
            symbol: Symbol::Marker {
                color: "#8c8279".into(),
                size: Cow::Borrowed(&[(15.0, 4.0), (18.0, 6.0)]),
                stroke: Some(("#ffffff".into(), 1.0)),
            },
        },
    ]);
    rules
}

/// Shortbread's street kinds as OSM Bright's road classes.
fn shortbread_streets(rules: &mut Vec<Rule>, crossing: &str, prefix: &str) {
    let tunnel = prefix == "tunnel-";
    let bridge = prefix == "bridge-";
    let classes: [(&str, &str, &str); 7] = [
        (
            "motorway-link",
            "\"kind\" = 'motorway' AND coalesce(\"link\", false)",
            "motorway-link",
        ),
        (
            "link",
            "\"kind\" IN ('trunk', 'primary', 'secondary', 'tertiary') AND coalesce(\"link\", false)",
            "link",
        ),
        (
            "minor",
            "\"kind\" IN ('unclassified', 'residential', 'living_street', 'pedestrian', \
             'service', 'track')",
            "minor",
        ),
        (
            "secondary-tertiary",
            "\"kind\" IN ('secondary', 'tertiary') AND NOT coalesce(\"link\", false)",
            "secondary-tertiary",
        ),
        (
            "primary",
            "\"kind\" = 'primary' AND NOT coalesce(\"link\", false)",
            "primary",
        ),
        (
            "trunk",
            "\"kind\" = 'trunk' AND NOT coalesce(\"link\", false)",
            "trunk",
        ),
        (
            "motorway",
            "\"kind\" = 'motorway' AND NOT coalesce(\"link\", false)",
            "motorway",
        ),
    ];
    let omt = omt_road_classes();
    let class = |name: &str| {
        omt.iter()
            .find(|c| c.name == name)
            .expect("an OSM Bright class")
    };
    let and = |filter: &str| format!("{crossing} AND ({filter})");
    for (name, filter, omt_name) in classes {
        let c = class(omt_name);
        let mut casing = line(
            &format!("{prefix}{name}-casing"),
            "streets",
            &and(filter),
            c.min,
            if bridge && c.casing == "#e9ac77" {
                "#eba76b"
            } else {
                c.casing
            },
            c.casing_width,
        );
        if tunnel {
            casing = casing.dashed("4;2");
        }
        rules.push(casing);
    }
    rules.push(
        line(
            &format!("{prefix}path"),
            "streets",
            &and("\"kind\" IN ('footway', 'path', 'cycleway', 'bridleway', 'steps')"),
            14,
            "#ccbbaa",
            &[(15.0, 1.2), (20.0, 4.0)],
        )
        .dashed("3;1.5"),
    );
    for (name, filter, omt_name) in classes {
        let c = class(omt_name);
        let fill = match (tunnel, c.fill) {
            (true, "#ffcc88") => "#ffdaa6",
            (true, "#ffeeaa") => "#fff4c6",
            (_, fill) => fill,
        };
        rules.push(line(
            &format!("{prefix}{name}"),
            "streets",
            &and(filter),
            c.min,
            fill,
            c.fill_width,
        ));
    }
    let rail = line(
        &format!("{prefix}rail"),
        "streets",
        &and("\"kind\" IN ('rail', 'narrow_gauge', 'preserved', 'funicular')"),
        10,
        "#bbbbbb",
        &[(14.0, 0.4), (15.0, 0.75), (20.0, 2.0)],
    );
    rules.push(if tunnel { rail.dashed("3;3") } else { rail });
    rules.push(line(
        &format!("{prefix}transit"),
        "streets",
        &and("\"kind\" IN ('light_rail', 'tram', 'subway', 'monorail')"),
        12,
        "#bababac4",
        &[(14.0, 0.4), (20.0, 1.0)],
    ));
}

fn shortbread_labels() -> Vec<Label> {
    let point = Geom::Point;
    let water = "#74aee9";
    let kind = |kinds: &str| format!("\"kind\" IN ({kinds})");
    vec![
        label(
            "water-lines-labels",
            "water_lines_labels",
            Geom::Line,
            "",
            13,
            "\"name\"",
            14.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label(
            "water-polygons-labels",
            "water_polygons_labels",
            point,
            "",
            0,
            "\"name\"",
            13.0,
            water,
        )
        .font(Font::Italic)
        .halo("#ffffffb3", 1.5),
        label("pois", "pois", point, "\"name\" IS NOT NULL", 15, "\"name\"", 12.0, "#666666")
            .halo("#ffffff", 1.0)
            .around()
            .priority(3),
        label(
            "public-transport",
            "public_transport",
            point,
            "\"name\" IS NOT NULL",
            14,
            "\"name\"",
            12.0,
            "#666666",
        )
        .halo("#ffffff", 1.0)
        .around()
        .priority(4),
        label(
            "street-labels-minor",
            "street_labels",
            Geom::Line,
            &kind("'unclassified', 'residential', 'living_street', 'pedestrian', 'service', 'track'"),
            15,
            "\"name\"",
            12.0,
            "#776655",
        )
        .halo("#ffffff", 1.0)
        .priority(3),
        label(
            "street-labels-major",
            "street_labels",
            Geom::Line,
            &kind("'motorway', 'trunk', 'primary', 'secondary', 'tertiary'"),
            12,
            "coalesce(\"name\", \"ref\")",
            12.5,
            "#776655",
        )
        .halo("#ffffff", 1.0)
        .priority(4),
        label(
            "place-labels-other",
            "place_labels",
            point,
            &kind("'suburb', 'neighbourhood', 'quarter', 'hamlet', 'locality', 'isolated_dwelling', 'farm'"),
            0,
            "\"name\"",
            11.0,
            "#663333",
        )
        .font(Font::Bold)
        .upper()
        .priority(6),
        label("place-labels-village", "place_labels", point, &kind("'village'"), 0, "\"name\"", 14.0, "#333333")
            .priority(7),
        label("place-labels-town", "place_labels", point, &kind("'town'"), 0, "\"name\"", 16.0, "#333333")
            .priority(8),
        label(
            "place-labels-city",
            "place_labels",
            point,
            &kind("'city', 'capital', 'state_capital'"),
            0,
            "\"name\"",
            18.0,
            "#333333",
        )
        .priority(9),
        label(
            "boundary-labels",
            "boundary_labels",
            point,
            "\"admin_level\" = 2",
            0,
            "\"name\"",
            14.0,
            "#333344",
        )
        .font(Font::Bold)
        .upper()
        .halo("#ffffffcc", 2.0)
        .priority(10),
        label(
            "boundary-labels-state",
            "boundary_labels",
            point,
            "\"admin_level\" = 4",
            5,
            "\"name\"",
            11.0,
            "#663333",
        )
        .font(Font::Bold)
        .upper()
        .priority(8),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_widths_convert() {
        assert_eq!(rgba("#fea"), "255,238,170,255");
        assert_eq!(rgba("#bfd9f2"), "191,217,242,255");
        assert_eq!(rgba("#66aa441a"), "102,170,68,26");
        assert_eq!(width_at(&[(8.0, 1.5), (20.0, 17.0)], 1.0, 14.0), 9.25);
        assert_eq!(width_at(&[(8.0, 1.5), (20.0, 17.0)], 1.0, 2.0), 1.5);
        // OSM Bright's primary road at z14: 4.55 px, not 8.45 linearly.
        let primary = width_at(&[(9.0, 0.5), (20.0, 18.0)], 1.2, 14.0);
        assert!((primary - 4.55).abs() < 0.01, "{primary}");
        assert_eq!(zoom_expression(&[(0.0, 1.1)], 1.2), None);
        assert_eq!(
            zoom_expression(&[(9.0, 0.5), (20.0, 18.0)], 1.2).unwrap(),
            "CASE WHEN @vector_tile_zoom <= 9 THEN 0.5 WHEN @vector_tile_zoom <= 20 THEN \
             0.5 + 17.5 * (power(1.2, @vector_tile_zoom - 9) - 1) / 6.43 ELSE 18 END"
        );
        assert_eq!(
            zoom_expression(&[(6.5, 0.0), (7.0, 0.5)], 1.0).unwrap(),
            "CASE WHEN @vector_tile_zoom <= 6.5 THEN 0.1 WHEN @vector_tile_zoom <= 7 THEN \
             scale_linear(@vector_tile_zoom, 6.5, 7, 0.1, 0.5) ELSE 0.5 END"
        );
        assert_eq!(visible_from(&[(6.5, 0.0), (7.0, 0.5)]), 6);
        assert_eq!(visible_from(&[(8.0, 1.5)]), 0);
        assert_eq!(
            xml("\"a\" < 'b' & c"),
            "&quot;a&quot; &lt; &apos;b&apos; &amp; c"
        );
    }

    #[test]
    fn every_schema_writes_a_well_formed_document() {
        for (schema, sar) in [
            (QmlSchema::OpenMapTiles, false),
            (QmlSchema::OpenMapTiles, true),
            (QmlSchema::Shortbread, false),
        ] {
            let qml = qml_style(schema, sar);
            assert!(qml.starts_with("<!DOCTYPE qgis"));
            assert!(qml.trim_end().ends_with("</qgis>"));
            // Every element opened is closed: count the tags.
            for tag in [
                "style",
                "symbols",
                "symbol",
                "layer",
                "settings",
                "text-style",
            ] {
                let open = qml.matches(&format!("<{tag} ")).count()
                    + qml.matches(&format!("<{tag}>")).count();
                assert_eq!(open, qml.matches(&format!("</{tag}>")).count(), "{tag}");
            }
            let styles = qml.matches("<style ").count();
            assert_eq!(styles, style_count(schema, sar));
            assert_eq!(qml.contains("layer=\"sar\""), sar);
            // Style names are unique within the renderer and the labeling.
            for section in qml.split("<labeling") {
                let names = section
                    .split("<style name=\"")
                    .skip(1)
                    .map(|s| s.split('"').next().unwrap())
                    .collect::<Vec<_>>();
                let unique = names.iter().collect::<std::collections::BTreeSet<_>>();
                assert_eq!(unique.len(), names.len(), "{names:?}");
            }
        }
        let omt = qml_style(QmlSchema::OpenMapTiles, false);
        for layer in [
            "water",
            "landcover",
            "landuse",
            "park",
            "building",
            "transportation",
            "boundary",
            "place",
            "transportation_name",
            "poi",
        ] {
            assert!(omt.contains(&format!("layer=\"{layer}\"")), "{layer}");
        }
        let shortbread = qml_style(QmlSchema::Shortbread, false);
        for layer in [
            "ocean",
            "water_polygons",
            "land",
            "buildings",
            "streets",
            "boundaries",
            "place_labels",
            "street_labels",
        ] {
            assert!(
                shortbread.contains(&format!("layer=\"{layer}\"")),
                "{layer}"
            );
        }
    }
}
