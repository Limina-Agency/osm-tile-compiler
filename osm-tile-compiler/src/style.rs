//! A style for an archive ([`run_style`], the CLI's `style` without
//! `--offline`): the MapLibre style (OSM Bright, JSON) or a native QGIS
//! style (`.qml`, [`crate::qml_style`]) for a vector tile layer, with the
//! style blocks of a custom schema's layers and of a layer styles file
//! ([`crate::style_blocks`]) drawn after the basemap.

use crate::CompileError;
use crate::qml_style::{QmlSchema, qml_document, style_count};
use crate::style_blocks::LayerStyle;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The kinds of style [`run_style`] writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum StyleFormat {
    /// The MapLibre style JSON, OSM Bright, for OpenMapTiles archives.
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
    /// prepended unless present), or a path on this machine. A QML style
    /// reads a local archive's metadata for its schema and `sar` layer.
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
    /// QML: the archive's schema [default: from a local archive's
    /// metadata, else `openmaptiles`]. The MapLibre style is OpenMapTiles
    /// only.
    #[serde(default)]
    pub schema: Option<StyleSchema>,
    /// MapLibre: hillshade, 3D terrain and contour lines to add (see
    /// [`crate::with_relief`]), as `{"demUrl", "encoding", "tileSize",
    /// "terrain", "contoursUrl", "contourLayer"}`.
    #[serde(default)]
    pub relief: crate::Relief,
    /// The archive's YAML schema (as compile's `--schema` reads it): the
    /// `style` blocks of its layers are drawn after the basemap. When none
    /// of its layers is one the basemap style draws (OpenMapTiles' for
    /// MapLibre; OpenMapTiles' or Shortbread's for QML), the style holds
    /// only these.
    #[serde(default)]
    pub custom_schema: Option<PathBuf>,
    /// A layer styles file (`layers:`, each an `id` and a `style`): style
    /// blocks for data layers and overlays of the same archive, drawn after
    /// everything else.
    #[serde(default)]
    pub layer_styles: Option<PathBuf>,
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

/// The layers the metadata of the local archive lists, or none when it
/// cannot be read.
fn archive_layers(path: &Path) -> Vec<String> {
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
    // How many of `names` a schema of the caller's shares.
    let shared = |names: &[&str]| {
        custom_layers.as_ref().map_or(usize::MAX, |layers| {
            layers
                .iter()
                .filter(|layer| names.contains(&layer.as_str()))
                .count()
        })
    };
    let (style, schema, sar, styles, basemap, block_count) = match request.format {
        StyleFormat::Maplibre => {
            if request.schema == Some(StyleSchema::Shortbread) {
                return Err(invalid(
                    "the MapLibre style is for OpenMapTiles archives; the QML style \
                     (format qml) has one for Shortbread"
                        .into(),
                ));
            }
            let basemap = request.schema == Some(StyleSchema::Openmaptiles)
                || shared(&crate::omt::LAYERS) > 0;
            if request.sar && !basemap {
                return Err(invalid(
                    "the sar layer is drawn with the OpenMapTiles basemap, which the custom \
                     schema has no layer of"
                        .into(),
                ));
            }
            progress("style", "Writing the MapLibre style", None);
            let style = crate::maplibre_style(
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
            let (style, block_count) = with_blocks(&style, &blocks, &overlays);
            let layers = serde_json::from_str::<serde_json::Value>(&style)
                .ok()
                .and_then(|style| style["layers"].as_array().map(Vec::len))
                .unwrap_or(0);
            (
                style,
                StyleSchema::Openmaptiles,
                request.sar,
                layers,
                basemap,
                block_count,
            )
        }
        StyleFormat::Qml => {
            if !request.relief.is_empty() {
                return Err(invalid(
                    "hillshade, terrain and contours are for the MapLibre style".into(),
                ));
            }
            let layers = local_archive(&request.archive)
                .map(archive_layers)
                .unwrap_or_default();
            let has = |name: &str| layers.iter().any(|layer| layer == name);
            let shortbread_layers = crate::shortbread()
                .layers()
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
            let shortbread_names = shortbread_layers
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let (omt_shared, shortbread_shared) =
                (shared(&crate::omt::LAYERS), shared(&shortbread_names));
            let schema = request.schema.unwrap_or(match custom_layers {
                Some(_) if shortbread_shared > omt_shared => StyleSchema::Shortbread,
                Some(_) => StyleSchema::Openmaptiles,
                None if has("streets") && has("water_polygons") && !has("transportation") => {
                    StyleSchema::Shortbread
                }
                None => StyleSchema::Openmaptiles,
            });
            let basemap = request.schema.is_some() || omt_shared.max(shortbread_shared) > 0;
            let qml_schema = match schema {
                StyleSchema::Openmaptiles => QmlSchema::OpenMapTiles,
                StyleSchema::Shortbread => QmlSchema::Shortbread,
            };
            if request.sar && schema == StyleSchema::Shortbread {
                return Err(invalid(
                    "the sar layer is an OpenMapTiles layer; Shortbread has none".into(),
                ));
            }
            if request.sar && !basemap {
                return Err(invalid(
                    "the sar layer is drawn with the OpenMapTiles basemap, which the custom \
                     schema has no layer of"
                        .into(),
                ));
            }
            let sar = request.sar || (schema == StyleSchema::Openmaptiles && has("sar"));
            progress("style", "Writing the QGIS style", None);
            let base_count = if basemap {
                style_count(qml_schema, sar)
            } else {
                0
            };
            let mut sets: Vec<&[LayerStyle]> = blocks.iter().map(Vec::as_slice).collect();
            sets.push(&overlays);
            let (style, count) = qml_document(basemap.then_some((qml_schema, sar)), &sets);
            (
                style,
                schema,
                sar && basemap,
                count,
                basemap,
                count - base_count,
            )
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
    style["layers"] = serde_json::json!([]);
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
) -> (String, usize) {
    if blocks.iter().all(Vec::is_empty) && overlays.is_empty() {
        return (style.to_owned(), 0);
    }
    let mut style: serde_json::Value = serde_json::from_str(style).expect("the style is JSON");
    let mut added = Vec::new();
    for set in blocks {
        added.extend(crate::style_blocks::maplibre_layers(
            set,
            "openmaptiles",
            "",
        ));
    }
    added.extend(crate::style_blocks::maplibre_layers(
        overlays,
        "openmaptiles",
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
