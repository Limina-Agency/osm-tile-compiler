//! A schema's file sources: GeoJSON, GeoPackage, Shapefile, FlatGeobuf,
//! GeoParquet and CSV files read with the data layer readers
//! ([`crate::DataInput`]), whose features go through the schema's feature
//! rules as OSM elements do.
//!
//! A compile reads them before the OSM extract ([`Schema::load_files`]),
//! so that a file that cannot be read fails it at once, and the profile
//! makes their features once every OSM element is read.
use super::yaml::Node;
use super::{Schema, SourceInput, check_keys};
use crate::omt::types::{Source, SourceKind};
use crate::{CompileBounds, DataFormat, DataInput, PropertyValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The features one file source (one table of a GeoPackage) holds.
#[derive(Debug, Clone)]
pub(crate) struct LoadedSource {
    /// Index into [`Schema::sources`].
    pub source: usize,
    /// `feature.source_layer`: the GeoPackage table, or the file's name
    /// without its extension.
    pub layer: String,
    pub features: Vec<crate::SourceFeature>,
}

/// What reading one file source found, for the compile's messages.
#[derive(Debug, Clone)]
pub(crate) struct FileRead {
    pub source: String,
    pub layer: String,
    pub file: PathBuf,
    pub features: u64,
}

/// The [`DataInput`] a `sources` entry of a file type describes.
/// `local_path` is taken from `base`, the schema's directory.
pub(crate) fn parse_file_source(
    definition: &Node,
    kind: &str,
    base: &Path,
    at: &str,
) -> Result<DataInput, String> {
    let mut keys = vec!["type", "url", "local_path", "projection", "id_attribute"];
    match kind {
        "geopackage" => keys.extend(["table", "layer"]),
        "csv" => keys.push("csv"),
        _ => {}
    }
    check_keys(definition, at, &keys)?;
    let text = |key: &str| definition.get(key).filter(|n| !n.is_null()).map(Node::text);
    let path = match (text("local_path"), text("url")) {
        (Some(path), _) => path,
        (None, Some(url)) if url.contains("://") && !url.starts_with("file://") => {
            return Err(format!(
                "{at}: {kind} sources are read from a file, not downloaded; give its local_path"
            ));
        }
        (None, Some(url)) => url.trim_start_matches("file://").to_string(),
        (None, None) => return Err(format!("{at}: a {kind} source needs a local_path")),
    };
    if path.is_empty() {
        return Err(format!("{at}: local_path is empty"));
    }
    let path = base.join(path);
    let format = match kind {
        "geojson" => match DataFormat::from_path(&path) {
            Some(DataFormat::GeoJsonSeq) => DataFormat::GeoJsonSeq,
            _ => DataFormat::GeoJson,
        },
        "geopackage" => DataFormat::GeoPackage,
        "shapefile" => DataFormat::Shapefile,
        "flatgeobuf" => DataFormat::FlatGeobuf,
        "geoparquet" => DataFormat::GeoParquet,
        _ => DataFormat::Csv,
    };
    if format == DataFormat::Shapefile
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return Err(format!(
            "{at}: zipped Shapefiles are not read; unzip it and give the .shp as local_path"
        ));
    }
    let mut input = DataInput::new(path);
    input.format = Some(format);
    input.crs = text("projection");
    input.id_attribute = text("id_attribute");
    input.table = match (text("table"), text("layer")) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "{at}: give one of table and layer, which are the same"
            ));
        }
        (table, layer) => table.or(layer),
    };
    if let Some(csv) = definition.get("csv").filter(|n| !n.is_null()) {
        let at = format!("{at}.csv");
        check_keys(
            csv,
            &at,
            &["longitude", "latitude", "geometry", "delimiter"],
        )?;
        let column = |key: &str| csv.get(key).filter(|n| !n.is_null()).map(Node::text);
        input.csv.longitude = column("longitude");
        input.csv.latitude = column("latitude");
        input.csv.geometry = column("geometry");
        input.csv.delimiter = match column("delimiter") {
            None => None,
            Some(d) if d.chars().count() == 1 => d.chars().next(),
            Some(d) if d == "\\t" => Some('\t'),
            Some(d) => return Err(format!("{at}.delimiter must be one character, not '{d}'")),
        };
    }
    input
        .resolved_format()
        .map_err(|e| format!("{at}: {}", e.message()))?;
    if let Some(crs) = &input.crs {
        crate::data_sources::Crs::parse(crs).map_err(|e| format!("{at}.projection: {e}"))?;
    }
    Ok(input)
}

impl Schema {
    /// The file sources: (source index, its id, its file).
    fn file_sources(&self) -> impl Iterator<Item = (usize, &str, &DataInput)> {
        self.sources
            .iter()
            .enumerate()
            .filter(|(_, s)| s.input == SourceInput::File)
            .filter_map(|(i, s)| Some((i, s.id.as_str(), s.file.as_ref()?)))
    }

    /// Whether the schema reads files of its own.
    pub fn reads_files(&self) -> bool {
        self.file_sources().next().is_some()
    }

    /// Checks that every file source names a file this build reads.
    pub(crate) fn check_files(&self) -> Result<(), String> {
        for (_, id, input) in self.file_sources() {
            input
                .validate()
                .map_err(|e| format!("sources.{id}: {}", e.message()))?;
        }
        Ok(())
    }

    /// Reads every file source's features in and near `bounds` (all of
    /// them without bounds), and keeps them for the compile's profile.
    pub(crate) fn load_files(
        &self,
        bounds: Option<CompileBounds>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<FileRead>, String> {
        let (loaded, reads) = self.read_files(bounds, cancelled)?;
        *self.loaded.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded);
        Ok(reads)
    }

    /// The features [`Self::load_files`] kept, read now when it was not
    /// called.
    pub(crate) fn take_loaded(&self) -> Result<Vec<LoadedSource>, String> {
        let kept = self.loaded.lock().unwrap_or_else(|e| e.into_inner()).take();
        match kept {
            Some(loaded) => Ok(loaded),
            None if self.reads_files() => Ok(self.read_files(None, &|| false)?.0),
            None => Ok(Vec::new()),
        }
    }

    fn read_files(
        &self,
        bounds: Option<CompileBounds>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<LoadedSource>, Vec<FileRead>), String> {
        let mut loaded = Vec::new();
        let mut reads = Vec::new();
        for (index, id, input) in self.file_sources() {
            input
                .validate()
                .map_err(|e| format!("sources.{id}: {}", e.message()))?;
            let tables = match (input.resolved_format(), &input.table) {
                // Planetiler reads every table of a GeoPackage.
                (Ok(DataFormat::GeoPackage), None) => {
                    crate::data_sources::gpkg::tables(&input.path)
                        .map_err(|e| format!("sources.{id}: {e}"))?
                        .into_iter()
                        .map(Some)
                        .collect()
                }
                (_, table) => vec![table.clone()],
            };
            for table in tables {
                let mut one = input.clone();
                one.table = table.clone();
                let layer = table.unwrap_or_else(|| {
                    input
                        .path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                });
                let mut features = Vec::new();
                let report = one
                    .read_inner(bounds, &mut |feature| {
                        if features.len() % 4096 == 4095 && cancelled() {
                            return Err("cancelled".into());
                        }
                        features.push(feature);
                        Ok(())
                    })
                    .map_err(|e| format!("sources.{id}: {e}"))?;
                reads.push(FileRead {
                    source: id.to_string(),
                    layer: layer.clone(),
                    file: input.path.clone(),
                    features: report.features,
                });
                loaded.push(LoadedSource {
                    source: index,
                    layer,
                    features,
                });
            }
        }
        Ok((loaded, reads))
    }
}

/// A file feature as a profile source: its attributes become its tags, as
/// text.
pub(crate) fn source_of(layer: &str, feature: crate::SourceFeature) -> Source {
    let tags = feature
        .properties
        .into_iter()
        .map(|(key, value)| (key, property_text(value)))
        .collect::<BTreeMap<_, _>>();
    Source {
        id: feature.id,
        osm_id: feature.id as i64,
        kind: SourceKind::Supplement,
        source_layer: layer.to_string().into(),
        tags: tags.into(),
        geometry: feature.geometry,
        relations: Vec::new(),
    }
}

fn property_text(value: PropertyValue) -> String {
    match value {
        PropertyValue::Bool(v) => v.to_string(),
        PropertyValue::Int(v) => v.to_string(),
        PropertyValue::Float(v) => v.to_string(),
        PropertyValue::String(v) => v,
    }
}

/// `bounds` grown by a tile at `max_zoom` on each side, as data layers are
/// read: the tiles at the edge get every feature that reaches them.
pub(crate) fn read_bounds(bounds: CompileBounds, max_zoom: u8) -> CompileBounds {
    let margin = 360.0 / f64::from(1u32 << max_zoom.min(30));
    if bounds.wraps() || bounds.width() + 2.0 * margin >= 360.0 {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            180.0,
            -180.0,
        )
    } else {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            bounds.east + margin,
            bounds.west - margin,
        )
        .normalized()
    }
}
