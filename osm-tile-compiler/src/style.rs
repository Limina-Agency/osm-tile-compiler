//! A style for an archive ([`run_style`], the CLI's `style` without
//! `--offline`): the MapLibre style (OSM Bright, JSON) or a native QGIS
//! style (`.qml`, [`crate::qml_style`]) for a vector tile layer.

use crate::CompileError;
use crate::qml_style::{QmlSchema, qml_style, style_count};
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
    /// MapLibre: hillshade, 3D terrain and contours from raster-dem and
    /// contour archives (`dem` and `contours` write them).
    #[serde(default)]
    pub relief: crate::Relief,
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
    let (style, schema, sar, styles) = match request.format {
        StyleFormat::Maplibre => {
            if request.schema == Some(StyleSchema::Shortbread) {
                return Err(invalid(
                    "the MapLibre style is for OpenMapTiles archives; the QML style \
                     (format qml) has one for Shortbread"
                        .into(),
                ));
            }
            progress("style", "Writing the MapLibre style", None);
            let style = crate::maplibre_style(
                &request.archive,
                request.glyphs.as_deref(),
                request.sprite.as_deref(),
            );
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
            let layers = serde_json::from_str::<serde_json::Value>(&style)
                .ok()
                .and_then(|style| style["layers"].as_array().map(Vec::len))
                .unwrap_or(0);
            (style, StyleSchema::Openmaptiles, request.sar, layers)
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
            let schema = request.schema.unwrap_or(
                if has("streets") && has("water_polygons") && !has("transportation") {
                    StyleSchema::Shortbread
                } else {
                    StyleSchema::Openmaptiles
                },
            );
            let qml_schema = match schema {
                StyleSchema::Openmaptiles => QmlSchema::OpenMapTiles,
                StyleSchema::Shortbread => QmlSchema::Shortbread,
            };
            if request.sar && schema == StyleSchema::Shortbread {
                return Err(invalid(
                    "the sar layer is an OpenMapTiles layer; Shortbread has none".into(),
                ));
            }
            let sar = request.sar || (schema == StyleSchema::Openmaptiles && has("sar"));
            progress("style", "Writing the QGIS style", None);
            (
                qml_style(qml_schema, sar),
                schema,
                sar,
                style_count(qml_schema, sar),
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
        style: None,
    })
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
