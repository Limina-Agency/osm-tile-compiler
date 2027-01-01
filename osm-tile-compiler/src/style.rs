//! A style for an archive ([`run_style`], the CLI's `style` without
//! `--offline`): the MapLibre style (OSM Bright, JSON) or a native QGIS
//! style (`.qml`, [`crate::qml_style`]) for a vector tile layer, with the
//! style blocks of a custom schema's layers and of a layer styles file
//! ([`crate::style_blocks`]) drawn after the basemap.

use crate::CompileError;
use crate::qml_style::{QmlSchema, qml_document, style_count};
use crate::style_blocks::LayerStyle;
use crate::style_pack::basemap_source;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The kinds of style [`run_style`] writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum StyleFormat {
    /// The MapLibre style JSON: OSM Bright, for OpenMapTiles or Shortbread.
    #[default]
    Maplibre,
    /// A QGIS layer style (QML) for a vector tile layer of the archive.
    Qml,
}

impl StyleFormat {
    /// The format named `id`: `maplibre` or `qml`.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "maplibre" => Some(Self::Maplibre),
            "qml" => Some(Self::Qml),
            _ => None,
        }
    }
}

/// The tile schemas [`run_style`] has styles for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum StyleSchema {
    Openmaptiles,
    Shortbread,
}

impl StyleSchema {
    /// The schema of an archive that holds `layers`: Shortbread for one with
    /// its streets and water and without OpenMapTiles' roads.
    pub(crate) fn of_layers<S: AsRef<str>>(layers: &[S]) -> Self {
        let has = |name: &str| layers.iter().any(|layer| layer.as_ref() == name);
        if has("streets") && has("water_polygons") && !has("transportation") {
            Self::Shortbread
        } else {
            Self::Openmaptiles
        }
    }

    /// The schema named `id`: `openmaptiles` or `shortbread`.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "openmaptiles" => Some(Self::Openmaptiles),
            "shortbread" => Some(Self::Shortbread),
            _ => None,
        }
    }
}

/// What [`run_style`] writes.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct StyleRequest {
    /// The archive: the URL MapLibre loads it from (`pmtiles://` is
    /// prepended unless present), or a path on this machine. A local
    /// archive's metadata tells its schema, and for a QML style whether it
    /// has the `sar` layer.
    pub archive: String,
    /// `maplibre` or `qml` [default: maplibre].
    #[serde(default)]
    pub format: StyleFormat,
    /// The file to write; one already there is replaced. Without it the
    /// report carries the style.
    #[serde(default)]
    pub output: Option<PathBuf>,
    /// MapLibre: the glyph URL, with `{fontstack}` and `{range}`.
    #[serde(default)]
    pub glyphs: Option<String>,
    /// MapLibre: the sprite URL, without its extension.
    #[serde(default)]
    pub sprite: Option<String>,
    /// Also style the opt-in `sar` layer. A QML style for a local archive
    /// does when the archive has the layer.
    #[serde(default)]
    pub sar: bool,
    /// MapLibre: the encoding of the archive's tiles.
    #[serde(default)]
    pub tile_format: crate::TileFormat,
    /// The archive's schema [default: from the custom schema's layers or a
    /// local archive's metadata, else `openmaptiles`].
    #[serde(default)]
    pub schema: Option<StyleSchema>,
    /// MapLibre: hillshade, 3D terrain and contours from raster-dem and
    /// contour archives (`dem` and `contours` write them).
    #[serde(default)]
    pub relief: crate::Relief,
    /// The archive's YAML schema (as compile's `--schema` reads it): the
    /// `style` blocks of its layers are drawn after the basemap. Without the
    /// basemap's roads layer (OpenMapTiles' `transportation` or Shortbread's
    /// `streets`), the style holds only these.
    #[serde(default)]
    pub custom_schema: Option<PathBuf>,
    /// A layer styles file (`layers:`, each an `id` and a `style`): style
    /// blocks for data layers and overlays of the same archive, drawn after
    /// everything else.
    #[serde(default)]
    pub layer_styles: Option<PathBuf>,
    /// MapLibre: the archive the layer styles' layers are in, when it is
    /// not `archive` (an overlay archive): a URL or path as `archive` is
    /// given. Their layers get a source of their own, `layer-styles`.
    #[serde(default)]
    pub layer_styles_archive: Option<String>,
}

impl StyleRequest {
    /// The MapLibre style for the archive at `archive`.
    pub fn new(archive: impl Into<String>) -> Self {
        Self {
            archive: archive.into(),
            format: StyleFormat::Maplibre,
            output: None,
            glyphs: None,
            sprite: None,
            sar: false,
            tile_format: crate::TileFormat::Mvt,
            schema: None,
            relief: crate::Relief::default(),
            custom_schema: None,
            layer_styles: None,
            layer_styles_archive: None,
        }
    }
}

/// What [`run_style`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StyleReport {
    pub format: StyleFormat,
    pub schema: StyleSchema,
    /// Whether the `sar` layer is styled.
    pub sar: bool,
    /// The file written, if the request named one.
    pub output: Option<PathBuf>,
    /// The style's size in bytes.
    pub bytes: u64,
    /// MapLibre layers, or QGIS renderer and labeling styles.
    pub styles: usize,
    /// Whether the basemap's styles are drawn: false for a custom schema
    /// that shares no layer with them.
    pub basemap: bool,
    /// The styles of those that the style blocks of `customSchema` and
    /// `layerStyles` gave.
    pub block_styles: usize,
    /// The style itself, when the request named no output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

/// The local archive `archive` names, if it names a file on this machine.
fn local_archive(archive: &str) -> Option<&Path> {
    let path = archive.strip_prefix("pmtiles://").unwrap_or(archive);
    let path = Path::new(path.strip_prefix("file://").unwrap_or(path));
    path.is_file().then_some(path)
}

/// Why `sar` is refused for a Shortbread archive.
pub(crate) const NO_SAR: &str = "the sar layer is an OpenMapTiles layer; Shortbread has none";

/// The layers the metadata of the local archive lists, or none when it
/// cannot be read.
pub(crate) fn archive_layers(path: &Path) -> Vec<String> {
    crate::tile_sizes::Source::open(path)
        .map(|mut source| source.metadata_layers())
        .unwrap_or_default()
}

/// Writes the style `request` asks for. Progress goes to `progress` as
/// (`style`, message, None). When `cancelled` returns true before the file
/// is written the run stops with [`CompileError::Cancelled`] and writes
/// nothing.
pub fn run_style(
    request: &StyleRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<StyleReport, CompileError> {
    let invalid = CompileError::InvalidRequest;
    if request.archive.is_empty() {
        return Err(invalid("the style needs an archive".into()));
    }
    if let Some(glyphs) = &request.glyphs
        && (!glyphs.contains("{fontstack}") || !glyphs.contains("{range}"))
    {
        return Err(invalid(format!(
            "the glyph URL must contain {{fontstack}} and {{range}}, got '{glyphs}'"
        )));
    }
    let mut blocks: Vec<Vec<LayerStyle>> = Vec::new();
    let mut custom_layers = None;
    if let Some(path) = &request.custom_schema {
        progress(
            "style",
            &format!("Reading the schema {}", path.display()),
            None,
        );
        let schema = crate::Schema::from_file(path).map_err(invalid)?;
        blocks.push(schema.style_blocks());
        custom_layers = Some(
            schema
                .layers()
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>(),
        );
    }
    let mut overlays = Vec::new();
    if let Some(path) = &request.layer_styles {
        progress(
            "style",
            &format!("Reading the layer styles {}", path.display()),
            None,
        );
        overlays = crate::style_blocks::read_layer_styles(path).map_err(invalid)?;
    }
    if request.layer_styles_archive.is_some() {
        if request.layer_styles.is_none() {
            return Err(invalid("layerStylesArchive needs layerStyles".into()));
        }
        if request.format == StyleFormat::Qml {
            return Err(invalid(
                "a QGIS style is for one archive: write the overlay's with the overlay as the \
                 archive and the layer styles, without layerStylesArchive"
                    .into(),
            ));
        }
    }
    let archive_layers = local_archive(&request.archive)
        .map(archive_layers)
        .unwrap_or_default();
    // The layers that decide whether the basemap is drawn: the custom
    // schema's, or with layer styles for the same archive, those a local
    // archive lists (an archive of data layers alone gets only their
    // styles).
    let known_layers = custom_layers.clone().or_else(|| {
        (request.layer_styles.is_some()
            && request.layer_styles_archive.is_none()
            && !archive_layers.is_empty())
        .then(|| archive_layers.clone())
    });
    // Whether those layers hold the basemap's roads, which decide that it
    // is drawn: OpenMapTiles' `transportation` or Shortbread's `streets`.
    // Without them, any.
    let holds = |name: &str| {
        known_layers
            .as_ref()
            .is_none_or(|layers| layers.iter().any(|layer| layer == name))
    };
    let (omt, shortbread) = (holds("transportation"), holds("streets"));
    let schema = request.schema.unwrap_or(match known_layers {
        Some(_) if shortbread && !omt => StyleSchema::Shortbread,
        Some(_) => StyleSchema::Openmaptiles,
        None => StyleSchema::of_layers(&archive_layers),
    });
    let basemap = request.schema.is_some() || omt || shortbread;
    if request.sar && schema == StyleSchema::Shortbread {
        return Err(invalid(NO_SAR.into()));
    }
    if request.sar && !basemap {
        return Err(invalid(
            "the sar layer is drawn with the OpenMapTiles basemap, which the custom schema \
             has no layer of"
                .into(),
        ));
    }
    let (style, sar, styles, block_count) = match request.format {
        StyleFormat::Maplibre => {
            progress("style", "Writing the MapLibre style", None);
            let style = crate::maplibre_style_for(
                schema,
                &request.archive,
                request.glyphs.as_deref(),
                request.sprite.as_deref(),
            );
            let style = if basemap { style } else { blocks_only(&style) };
            let style = if request.sar {
                crate::with_sar_layers(&style)
            } else {
                style
            };
            let style = match request.tile_format {
                crate::TileFormat::Mvt => style,
                format => crate::with_tile_format(&style, format),
            };
            let style = if request.relief.is_empty() {
                style
            } else {
                crate::with_relief(&style, &request.relief)
            };
            let (style, block_count) = with_blocks(
                &style,
                &blocks,
                &overlays,
                request.layer_styles_archive.as_deref(),
            );
            let layers = serde_json::from_str::<serde_json::Value>(&style)
                .ok()
                .and_then(|style| style["layers"].as_array().map(Vec::len))
                .unwrap_or(0);
            (style, request.sar, layers, block_count)
        }
        StyleFormat::Qml => {
            if !request.relief.is_empty() {
                return Err(invalid(
                    "hillshade, terrain and contours are for the MapLibre style".into(),
                ));
            }
            let has_sar = archive_layers.iter().any(|layer| layer == crate::SAR_LAYER);
            let qml_schema = match schema {
                StyleSchema::Openmaptiles => QmlSchema::OpenMapTiles,
                StyleSchema::Shortbread => QmlSchema::Shortbread,
            };
            let sar = request.sar || (schema == StyleSchema::Openmaptiles && has_sar);
            progress("style", "Writing the QGIS style", None);
            let base_count = if basemap {
                style_count(qml_schema, sar)
            } else {
                0
            };
            let mut sets: Vec<&[LayerStyle]> = blocks.iter().map(Vec::as_slice).collect();
            sets.push(&overlays);
            let (style, count) = qml_document(basemap.then_some((qml_schema, sar)), &sets);
            (style, sar && basemap, count, count - base_count)
        }
    };
    if cancelled() {
        return Err(CompileError::Cancelled);
    }
    let bytes = style.len() as u64;
    let Some(output) = &request.output else {
        return Ok(StyleReport {
            format: request.format,
            schema,
            sar,
            output: None,
            bytes,
            styles,
            basemap,
            block_styles: block_count,
            style: Some(style),
        });
    };
    let mut partial = output.as_os_str().to_owned();
    partial.push(format!(".{}.partial", std::process::id()));
    let partial = PathBuf::from(partial);
    let written = std::fs::write(&partial, &style).and_then(|()| std::fs::rename(&partial, output));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(CompileError::other(format!(
            "Failed to write {}: {e}",
            output.display()
        )));
    }
    Ok(StyleReport {
        format: request.format,
        schema,
        sar,
        output: Some(output.clone()),
        bytes,
        styles,
        basemap,
        block_styles: block_count,
        style: None,
    })
}

/// The MapLibre style without the basemap's layers: its source, glyphs
/// and sprite only, for the style blocks.
fn blocks_only(style: &str) -> String {
    let mut style: serde_json::Value = serde_json::from_str(style).expect("the style is JSON");
    style["name"] = "Style blocks".into();
    style["id"] = "style-blocks".into();
    style["layers"] = serde_json::json!([]);
    // No icons, and no OpenMapTiles layers to credit.
    if let Some(style) = style.as_object_mut() {
        style.remove("sprite");
    }
    let source = basemap_source(&style);
    style["sources"][source]["attribution"] =
        "<a href=\"https://www.openstreetmap.org/copyright\" \
         target=\"_blank\">&copy; OpenStreetMap contributors</a>"
            .into();
    if let Some(metadata) = style.get_mut("metadata").and_then(|m| m.as_object_mut()) {
        metadata.retain(|key, _| !key.starts_with("mapbox:") && !key.starts_with("openmaptiles:"));
    }
    serde_json::to_string_pretty(&style).expect("a style serializes")
}

/// `style` with the MapLibre layers of the schema's style blocks, then the
/// layer styles', after all of its own; and how many there are.
fn with_blocks(
    style: &str,
    blocks: &[Vec<LayerStyle>],
    overlays: &[LayerStyle],
    overlay_archive: Option<&str>,
) -> (String, usize) {
    if blocks.iter().all(Vec::is_empty) && overlays.is_empty() {
        return (style.to_owned(), 0);
    }
    let mut style: serde_json::Value = serde_json::from_str(style).expect("the style is JSON");
    let basemap = basemap_source(&style);
    let mut added = Vec::new();
    for set in blocks {
        added.extend(crate::style_blocks::maplibre_layers(set, basemap, ""));
    }
    let overlay_source = match overlay_archive {
        Some(url) => {
            let url = if url.starts_with("pmtiles://") {
                url.to_owned()
            } else {
                format!("pmtiles://{url}")
            };
            let mut source = serde_json::json!({"type": "vector", "url": url});
            if style["sources"][basemap]["encoding"] == "mlt" {
                source["encoding"] = "mlt".into();
            }
            style["sources"]["layer-styles"] = source;
            "layer-styles"
        }
        None => basemap,
    };
    added.extend(crate::style_blocks::maplibre_layers(
        overlays,
        overlay_source,
        "styles-",
    ));
    let count = added.len();
    style["layers"]
        .as_array_mut()
        .expect("the style has layers")
        .extend(added);
    (
        serde_json::to_string_pretty(&style).expect("a style serializes"),
        count,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(request: &StyleRequest) -> Result<StyleReport, CompileError> {
        run_style(request, &mut |_, _, _| {}, &|| false)
    }

    #[test]
    fn relief_from_the_request_reaches_the_maplibre_style_only() {
        let request: StyleRequest = serde_json::from_value(serde_json::json!({
            "archive": "https://example.com/a.pmtiles",
            "relief": {
                "demUrl": "https://example.com/terrain.pmtiles",
                "terrain": true,
                "contoursUrl": "https://example.com/contours.pmtiles",
            },
        }))
        .unwrap();
        assert!(request.relief.terrain);
        let style: serde_json::Value =
            serde_json::from_str(&run(&request).unwrap().style.unwrap()).unwrap();
        let layers = style["layers"].as_array().unwrap();
        assert!(layers.iter().any(|layer| layer["type"] == "hillshade"));
        assert!(style.get("terrain").is_some());
        let mut qml = request.clone();
        qml.format = StyleFormat::Qml;
        assert!(run(&qml).is_err());
        assert!(
            serde_json::from_value::<StyleRequest>(serde_json::json!({
                "archive": "a.pmtiles", "relief": {"shade": true},
            }))
            .is_err()
        );
    }

    #[test]
    fn the_request_reads_camel_case_and_defaults_to_maplibre() {
        let request: StyleRequest = serde_json::from_value(serde_json::json!({
            "archive": "https://example.com/a.pmtiles",
        }))
        .unwrap();
        assert_eq!(request.format, StyleFormat::Maplibre);
        let request: StyleRequest = serde_json::from_value(serde_json::json!({
            "archive": "a.pmtiles", "format": "qml", "schema": "shortbread",
            "tileFormat": "mlt", "output": "a.qml",
        }))
        .unwrap();
        assert_eq!(request.format, StyleFormat::Qml);
        assert_eq!(request.schema, Some(StyleSchema::Shortbread));
        assert_eq!(request.tile_format, crate::TileFormat::Mlt);
        assert!(
            serde_json::from_value::<StyleRequest>(serde_json::json!({
                "archive": "a.pmtiles", "colour": "red",
            }))
            .is_err()
        );
    }

    #[test]
    fn maplibre_is_the_default_and_qml_is_written_on_request() {
        let report = run(&StyleRequest::new("https://example.com/a.pmtiles")).unwrap();
        let style = report.style.unwrap();
        assert_eq!(
            style,
            crate::maplibre_style("https://example.com/a.pmtiles", None, None)
        );
        assert!(report.styles > 50);

        let mut request = StyleRequest::new("https://example.com/a.pmtiles");
        request.format = StyleFormat::Qml;
        request.sar = true;
        let report = run(&request).unwrap();
        assert_eq!(report.schema, StyleSchema::Openmaptiles);
        assert!(report.sar);
        assert!(report.style.unwrap().contains("layer=\"sar\""));

        request.schema = Some(StyleSchema::Shortbread);
        assert!(matches!(
            run(&request),
            Err(CompileError::InvalidRequest(_))
        ));
        request.sar = false;
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("shortbread.qml");
        request.output = Some(output.clone());
        let report = run(&request).unwrap();
        assert!(report.style.is_none());
        let text = std::fs::read_to_string(&output).unwrap();
        assert_eq!(report.bytes, text.len() as u64);
        assert!(text.contains("layer=\"streets\""));

        request.format = StyleFormat::Maplibre;
        request.output = None;
        let report = run(&request).unwrap();
        assert_eq!(report.schema, StyleSchema::Shortbread);
        assert!(report.basemap);
        assert_eq!(
            report.style.unwrap(),
            crate::maplibre_style_for(
                StyleSchema::Shortbread,
                "https://example.com/a.pmtiles",
                None,
                None
            )
        );
        request.sar = true;
        assert!(matches!(
            run(&request),
            Err(CompileError::InvalidRequest(_))
        ));
    }

    #[test]
    fn the_schema_is_read_from_the_layers() {
        let of = |layers: &[&str]| StyleSchema::of_layers(layers);
        assert_eq!(
            of(&["ocean", "streets", "water_polygons"]),
            StyleSchema::Shortbread
        );
        assert_eq!(
            of(&["transportation", "streets", "water_polygons"]),
            StyleSchema::Openmaptiles
        );
        assert_eq!(of(&[]), StyleSchema::Openmaptiles);
    }

    const FIELD_SCHEMA: &str = r##"
sources: {osm: {type: osm}, team: {type: geopackage, local_path: missing.gpkg}}
layers:
  - id: segments
    features: [{source: team, geometry: polygon}]
    style:
      fill: {color: {match: status, values: {active: "#ff0000", assigned: "#ffaa00"}}, opacity: 0.3}
      label: {text: "{team}"}
  - id: plain
    features: [{source: osm, geometry: point}]
"##;

    const LAYER_STYLES: &str = r##"
layers:
  - id: teams
    style:
      - when: {kind: base}
        circle: {color: "#0000ff", radius: 6, stroke: "#ffffff"}
      - line: {color: "#00000080", width: 2, dash: [3, 1]}
"##;

    #[test]
    fn style_blocks_follow_the_basemap_or_stand_alone() {
        let directory = tempfile::tempdir().unwrap();
        let schema = directory.path().join("field.yml");
        std::fs::write(&schema, FIELD_SCHEMA).unwrap();
        let styles = directory.path().join("styles.yml");
        std::fs::write(&styles, LAYER_STYLES).unwrap();

        // No OpenMapTiles layer: the style holds only the blocks, even
        // though the schema's data file is not on this machine.
        let mut request = StyleRequest::new("field.pmtiles");
        request.custom_schema = Some(schema.clone());
        request.layer_styles = Some(styles.clone());
        let report = run(&request).unwrap();
        assert!(!report.basemap);
        let style: serde_json::Value = serde_json::from_str(&report.style.unwrap()).unwrap();
        let ids = style["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            [
                "segments-0-fill",
                "segments-0-label",
                "styles-teams-0-circle",
                "styles-teams-1-line"
            ]
        );
        assert_eq!(report.styles, 4);
        assert_eq!(report.block_styles, 4);
        assert_eq!(
            style["sources"]["openmaptiles"]["url"],
            "pmtiles://field.pmtiles"
        );
        assert!(style["glyphs"].as_str().unwrap().contains("{fontstack}"));
        assert!(style["layers"][0]["paint"]["fill-color"][0] == "match");

        // A schema with OpenMapTiles' roads draws OSM Bright first.
        std::fs::write(
            &schema,
            FIELD_SCHEMA.replace("id: plain", "id: transportation"),
        )
        .unwrap();
        let report = run(&request).unwrap();
        assert!(report.basemap);
        let style: serde_json::Value = serde_json::from_str(&report.style.unwrap()).unwrap();
        let layers = style["layers"].as_array().unwrap();
        assert_eq!(layers[0]["id"], "background");
        assert_eq!(layers[layers.len() - 1]["id"], "styles-teams-1-line");
        assert_eq!(report.block_styles, 4);
        assert_eq!(report.styles, layers.len());

        // With Shortbread's streets instead, its basemap, and the blocks on
        // its source.
        std::fs::write(&schema, FIELD_SCHEMA.replace("id: plain", "id: streets")).unwrap();
        let report = run(&request).unwrap();
        assert!(report.basemap);
        assert_eq!(report.schema, StyleSchema::Shortbread);
        let style: serde_json::Value = serde_json::from_str(&report.style.unwrap()).unwrap();
        let layers = style["layers"].as_array().unwrap();
        assert_eq!(layers[layers.len() - 1]["id"], "styles-teams-1-line");
        assert_eq!(layers[layers.len() - 1]["source"], "shortbread");
        assert_eq!(style["sources"].as_object().unwrap().len(), 1);

        // The QML: one style per category (no else: other values are not
        // drawn), labels for each geometry type, the dashes in pixels.
        request.format = StyleFormat::Qml;
        request.custom_schema = Some(schema.clone());
        std::fs::write(&schema, FIELD_SCHEMA).unwrap();
        let report = run(&request).unwrap();
        assert!(!report.basemap);
        let qml = report.style.unwrap();
        assert!(!qml.contains("layer=\"transportation\""));
        assert!(qml.contains("name=\"segments 0 fill: active\""));
        assert!(qml.contains("to_string(&quot;status&quot;) = &apos;assigned&apos;"));
        assert!(!qml.contains("segments 0 fill: other"));
        assert_eq!(qml.matches("name=\"segments 0 label\"").count(), 3);
        assert!(qml.contains("name=\"teams 1 outline\""));
        assert!(qml.contains("value=\"6;2\""));
        assert!(qml.contains("alpha=\"0.3\""));
        // fills (2), a circle, a line and its outline, three labels.
        assert_eq!(report.styles, 8);

        // Mistakes in the blocks name the file and the place.
        std::fs::write(
            &styles,
            "layers: [{id: a, style: {line: {colour: '#000000'}}}]",
        )
        .unwrap();
        let error = run(&request).unwrap_err();
        assert!(error.message().contains("styles.yml"), "{error}");
        assert!(
            error
                .message()
                .contains("layers[0].style.line: unknown key 'colour'"),
            "{error}"
        );
    }

    #[test]
    fn layer_styles_for_an_archive_of_data_layers_or_an_overlay() {
        let directory = tempfile::tempdir().unwrap();
        let styles = directory.path().join("styles.yml");
        std::fs::write(&styles, LAYER_STYLES).unwrap();
        // A local archive of data layers alone.
        let archive = directory.path().join("teams.mbtiles");
        let db = rusqlite::Connection::open(&archive).unwrap();
        db.execute_batch(
            "CREATE TABLE metadata (name TEXT, value TEXT);
             CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER,
                                 tile_data BLOB);
             INSERT INTO metadata VALUES ('format', 'pbf'),
               ('json', '{\"vector_layers\": [{\"id\": \"teams\"}]}');",
        )
        .unwrap();
        drop(db);
        let mut request = StyleRequest::new(archive.to_string_lossy());
        request.layer_styles = Some(styles.clone());
        for format in [StyleFormat::Maplibre, StyleFormat::Qml] {
            request.format = format;
            let report = run(&request).unwrap();
            assert!(!report.basemap, "{format:?}");
            assert_eq!(report.styles, report.block_styles, "{format:?}");
        }
        let qml = run(&request).unwrap().style.unwrap();
        assert!(!qml.contains("transportation"));

        // An overlay archive beside the basemap's: its own source.
        let mut request = StyleRequest::new("https://example.com/basemap.pmtiles");
        request.layer_styles = Some(styles);
        request.layer_styles_archive = Some("overlay.pmtiles".into());
        request.tile_format = crate::TileFormat::Mlt;
        let report = run(&request).unwrap();
        assert!(report.basemap);
        let style: serde_json::Value = serde_json::from_str(&report.style.unwrap()).unwrap();
        assert_eq!(
            style["sources"]["layer-styles"],
            serde_json::json!({"type": "vector", "url": "pmtiles://overlay.pmtiles", "encoding": "mlt"})
        );
        let layers = style["layers"].as_array().unwrap();
        assert_eq!(layers[layers.len() - 1]["source"], "layer-styles");
        assert_eq!(layers[0]["id"], "background");
        request.format = StyleFormat::Qml;
        assert!(matches!(
            run(&request),
            Err(CompileError::InvalidRequest(_))
        ));
    }

    #[test]
    fn a_cancelled_run_writes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let mut request = StyleRequest::new("a.pmtiles");
        request.format = StyleFormat::Qml;
        request.output = Some(directory.path().join("a.qml"));
        assert_eq!(
            run_style(&request, &mut |_, _, _| {}, &|| true).unwrap_err(),
            CompileError::Cancelled
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
