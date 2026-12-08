//! Writes vector layers as a GeoPackage or a GeoJSON file, for GIS
//! applications such as QGIS.
//!
//! A [`VectorWriter`] is created with the layers it will hold, each a
//! [`LayerSpec`]: a name, a [`GeometryType`] and typed attribute
//! [`Column`]s. Features are then written one at a time, in WGS84 degrees,
//! with one [`Value`] per column. The file is written beside the output under
//! a temporary name and moved into place by [`VectorWriter::finish`];
//! dropping the writer before that (on an error or a cancel) removes it, so
//! no partial output is ever left behind.
//!
//! ```no_run
//! use osm_tile_compiler::vector_out::{Column, ColumnType, GeometryType, LayerSpec, Value, VectorWriter};
//! use geo_types::{Geometry, Point};
//!
//! # fn main() -> Result<(), osm_tile_compiler::CompileError> {
//! let layers = [LayerSpec::new(
//!     "shelters",
//!     GeometryType::Point,
//!     vec![Column::new("name", ColumnType::Text)],
//! )];
//! let mut writer = VectorWriter::create("shelters.gpkg".as_ref(), None, &layers, false)?;
//! writer.write(0, &Geometry::Point(Point::new(19.9, 49.3)), &[Value::text("Hala")])?;
//! writer.finish()?;
//! # Ok(())
//! # }
//! ```
//!
//! A GeoPackage holds one table per layer (GeoPackage 1.3, EPSG:4326, with
//! an R-tree spatial index). A GeoJSON file holds one feature collection, so
//! the features of every layer go into it, each with its own layer's
//! properties; null values are left out.
//!
//! A GeoPackage may also hold plain tables of attributes
//! ([`VectorWriter::add_table`]) that are not layers: they are not in
//! `gpkg_contents`, unless registered there as attribute tables
//! ([`VectorWriter::register_table`]). GDAL, and so QGIS, lists the tables
//! missing from `gpkg_contents` as layers too, unless an attribute table is
//! registered: registering one hides the others. A GeoJSON file leaves them
//! out.
mod geojson;
mod gpkg;
mod wkb;

use crate::CompileError;
use geo_types::{Geometry, MultiLineString, MultiPoint, MultiPolygon};
use std::path::{Path, PathBuf};

/// The file formats a [`VectorWriter`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum VectorFormat {
    /// An OGC GeoPackage 1.3 (`.gpkg`).
    #[serde(rename = "gpkg")]
    GeoPackage,
    /// RFC 7946 GeoJSON (`.geojson` or `.json`).
    #[serde(rename = "geojson")]
    GeoJson,
}

impl VectorFormat {
    /// The format a path's extension names: `.geojson` or `.json` for
    /// GeoJSON, anything else (`.gpkg` included) for a GeoPackage.
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("geojson" | "json") => Self::GeoJson,
            _ => Self::GeoPackage,
        }
    }

    /// `gpkg` or `geojson`.
    pub fn id(self) -> &'static str {
        match self {
            Self::GeoPackage => "gpkg",
            Self::GeoJson => "geojson",
        }
    }
}

/// A layer's geometry type. A multi type takes single geometries too, which
/// are written as one-part multi geometries, so a layer's features share one
/// type as GeoPackage readers expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GeometryType {
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    /// Any geometry.
    Geometry,
}

impl GeometryType {
    /// The GeoPackage name: `POINT`, `MULTIPOLYGON`, `GEOMETRY`, ...
    pub fn gpkg_name(self) -> &'static str {
        match self {
            Self::Point => "POINT",
            Self::LineString => "LINESTRING",
            Self::Polygon => "POLYGON",
            Self::MultiPoint => "MULTIPOINT",
            Self::MultiLineString => "MULTILINESTRING",
            Self::MultiPolygon => "MULTIPOLYGON",
            Self::Geometry => "GEOMETRY",
        }
    }

    /// `geometry` as this type stores it: single geometries promoted to the
    /// multi type, others unchanged. `None` for a geometry the type cannot
    /// hold.
    fn conform<'a>(
        self,
        geometry: &'a Geometry<f64>,
    ) -> Option<std::borrow::Cow<'a, Geometry<f64>>> {
        use std::borrow::Cow;
        let fits = match (self, geometry) {
            (Self::Geometry, _)
            | (Self::Point, Geometry::Point(_))
            | (Self::LineString, Geometry::LineString(_))
            | (Self::Polygon, Geometry::Polygon(_))
            | (Self::MultiPoint, Geometry::MultiPoint(_))
            | (Self::MultiLineString, Geometry::MultiLineString(_))
            | (Self::MultiPolygon, Geometry::MultiPolygon(_)) => true,
            (Self::MultiPoint, Geometry::Point(p)) => {
                return Some(Cow::Owned(MultiPoint(vec![*p]).into()));
            }
            (Self::MultiLineString, Geometry::LineString(l)) => {
                return Some(Cow::Owned(MultiLineString(vec![l.clone()]).into()));
            }
            (Self::MultiPolygon, Geometry::Polygon(p)) => {
                return Some(Cow::Owned(MultiPolygon(vec![p.clone()]).into()));
            }
            _ => false,
        };
        fits.then_some(Cow::Borrowed(geometry))
    }
}

/// An attribute column's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ColumnType {
    Integer,
    Real,
    Text,
    Boolean,
    /// Bytes; only plain tables ([`VectorWriter::add_table`]) take them.
    Blob,
}

impl ColumnType {
    fn sql(self) -> &'static str {
        match self {
            Self::Integer => "INTEGER",
            Self::Real => "REAL",
            Self::Text => "TEXT",
            Self::Boolean => "BOOLEAN",
            Self::Blob => "BLOB",
        }
    }
}

/// An attribute column.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Column {
    pub name: String,
    pub kind: ColumnType,
}

impl Column {
    pub fn new(name: impl Into<String>, kind: ColumnType) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }
}

/// A layer: its name (the GeoPackage table), geometry type and columns.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayerSpec {
    pub name: String,
    pub geometry_type: GeometryType,
    pub columns: Vec<Column>,
}

impl LayerSpec {
    pub fn new(name: impl Into<String>, geometry_type: GeometryType, columns: Vec<Column>) -> Self {
        Self {
            name: name.into(),
            geometry_type,
            columns,
        }
    }
}

/// One attribute value. A value of another type than its column's is
/// written as it is (GeoPackage columns are SQLite's, which allow it), but
/// readers may not expect it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Boolean(bool),
    /// Bytes, for a plain table's blob column; a layer's features write
    /// them as null in GeoJSON.
    Blob(Vec<u8>),
}

impl Value {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }
}

/// `geometry` as little-endian ISO WKB, as plain tables store geometries.
pub fn to_wkb(geometry: &Geometry<f64>, out: &mut Vec<u8>) {
    wkb::write(geometry, out);
}

/// What a finished [`VectorWriter`] wrote.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct VectorReport {
    pub path: PathBuf,
    pub format: VectorFormat,
    /// Features written per layer, in the order the layers were given.
    pub features: Vec<(String, u64)>,
    pub bytes: u64,
}

enum Backend {
    GeoPackage(gpkg::GpkgWriter),
    GeoJson(geojson::GeoJsonWriter),
}

/// Writes layers of features into one file. See the [module docs](self).
pub struct VectorWriter {
    backend: Option<Backend>,
    layers: Vec<LayerSpec>,
    /// The plain tables' names and column counts.
    tables: Vec<(String, usize)>,
    counts: Vec<u64>,
    format: VectorFormat,
    output: PathBuf,
    partial: PathBuf,
}

impl VectorWriter {
    /// Starts writing `layers` to `output` in `format`, or the format its
    /// extension names. An existing `output` is a
    /// [`CompileError::InvalidRequest`] unless `overwrite`, when it is
    /// replaced by `finish`. Layer names must be distinct and not empty, and
    /// a layer's column names distinct and none of `fid` and `geom`.
    pub fn create(
        output: &Path,
        format: Option<VectorFormat>,
        layers: &[LayerSpec],
        overwrite: bool,
    ) -> Result<Self, CompileError> {
        let format = format.unwrap_or_else(|| VectorFormat::from_path(output));
        check_layers(layers).map_err(CompileError::InvalidRequest)?;
        if !overwrite && output.exists() {
            return Err(CompileError::InvalidRequest(format!(
                "{} already exists",
                output.display()
            )));
        }
        let name = output.file_name().ok_or_else(|| {
            CompileError::InvalidRequest(format!("{} is not a file path", output.display()))
        })?;
        let mut partial_name = name.to_os_string();
        partial_name.push(format!(".partial-{}", std::process::id()));
        let partial = output.with_file_name(partial_name);
        // A leftover from a run that was killed.
        let _ = std::fs::remove_file(&partial);
        let backend = match format {
            VectorFormat::GeoPackage => {
                gpkg::GpkgWriter::create(&partial, layers).map(Backend::GeoPackage)
            }
            VectorFormat::GeoJson => geojson::GeoJsonWriter::create(&partial).map(Backend::GeoJson),
        };
        let backend = match backend {
            Ok(backend) => backend,
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                return Err(CompileError::other(format!(
                    "Failed to create {}: {error}",
                    output.display()
                )));
            }
        };
        Ok(Self {
            backend: Some(backend),
            layers: layers.to_vec(),
            tables: Vec::new(),
            counts: vec![0; layers.len()],
            format,
            output: output.to_path_buf(),
            partial,
        })
    }

    /// The layers, as given to [`create`](Self::create).
    pub fn layers(&self) -> &[LayerSpec] {
        &self.layers
    }

    /// Writes one feature of layer number `layer` (its position in the
    /// list given to [`create`](Self::create)), with one value per column.
    /// A geometry the layer's type cannot hold is an error; an empty
    /// geometry is written as GeoPackage's empty geometry or GeoJSON's null.
    pub fn write(
        &mut self,
        layer: usize,
        geometry: &Geometry<f64>,
        values: &[Value],
    ) -> Result<(), CompileError> {
        let spec = self
            .layers
            .get(layer)
            .ok_or_else(|| CompileError::other(format!("no layer number {layer}")))?;
        if values.len() != spec.columns.len() {
            return Err(CompileError::other(format!(
                "layer {} has {} columns, got {} values",
                spec.name,
                spec.columns.len(),
                values.len()
            )));
        }
        let Some(geometry) = spec.geometry_type.conform(geometry) else {
            return Err(CompileError::other(format!(
                "layer {} holds {} geometries, got {}",
                spec.name,
                spec.geometry_type.gpkg_name(),
                wkb::type_name(geometry)
            )));
        };
        let result = match self.backend.as_mut().expect("written before finish") {
            Backend::GeoPackage(writer) => writer.write(layer, &geometry, values),
            Backend::GeoJson(writer) => writer.write(spec, &geometry, values),
        };
        result.map_err(|error| {
            CompileError::other(format!(
                "Failed to write {}: {error}",
                self.output.display()
            ))
        })?;
        self.counts[layer] += 1;
        Ok(())
    }

    /// The format being written.
    pub fn format(&self) -> VectorFormat {
        self.format
    }

    /// Adds a plain table of attributes, without geometry, that is not a
    /// layer, and returns its number for [`write_row`](Self::write_row).
    /// GeoPackage readers don't list it; a GeoJSON file leaves it out. Its
    /// name must differ from the layers' and the other tables' names and not
    /// start with `gpkg_` or `rtree_`; `primary_key`, if given, names one of
    /// its columns.
    pub fn add_table(
        &mut self,
        name: &str,
        columns: &[Column],
        primary_key: Option<&str>,
    ) -> Result<usize, CompileError> {
        let lower = name.to_ascii_lowercase();
        let taken = self
            .layers
            .iter()
            .map(|l| &l.name)
            .chain(self.tables.iter().map(|(n, _)| n))
            .any(|n| n.eq_ignore_ascii_case(name));
        if name.is_empty()
            || taken
            || lower.starts_with("gpkg_")
            || lower.starts_with("rtree_")
            || lower.starts_with("sqlite_")
        {
            return Err(CompileError::InvalidRequest(format!(
                "a table cannot be named '{name}'"
            )));
        }
        let mut seen = std::collections::HashSet::new();
        if columns.is_empty()
            || !columns
                .iter()
                .all(|c| !c.name.is_empty() && seen.insert(c.name.to_ascii_lowercase()))
            || primary_key.is_some_and(|key| !columns.iter().any(|c| c.name == key))
        {
            return Err(CompileError::InvalidRequest(format!(
                "table {name} needs distinct, named columns, its primary key among them"
            )));
        }
        if let Some(Backend::GeoPackage(writer)) = self.backend.as_mut() {
            writer
                .add_table(name, columns, primary_key)
                .map_err(|error| {
                    CompileError::other(format!(
                        "Failed to write {}: {error}",
                        self.output.display()
                    ))
                })?;
        }
        self.tables.push((name.to_string(), columns.len()));
        Ok(self.tables.len() - 1)
    }

    /// Registers plain table number `table` in `gpkg_contents` as an
    /// attribute table, which GDAL and QGIS list; from then on they list no
    /// table missing from `gpkg_contents`.
    pub fn register_table(&mut self, table: usize, description: &str) -> Result<(), CompileError> {
        let (name, _) = self
            .tables
            .get(table)
            .ok_or_else(|| CompileError::other(format!("no table number {table}")))?;
        if let Some(Backend::GeoPackage(writer)) = self.backend.as_mut() {
            writer.register_table(name, description).map_err(|error| {
                CompileError::other(format!(
                    "Failed to write {}: {error}",
                    self.output.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Writes one row of plain table number `table`, one value per column.
    pub fn write_row(&mut self, table: usize, values: &[Value]) -> Result<(), CompileError> {
        let (name, columns) = self
            .tables
            .get(table)
            .ok_or_else(|| CompileError::other(format!("no table number {table}")))?;
        if values.len() != *columns {
            return Err(CompileError::other(format!(
                "table {name} has {columns} columns, got {} values",
                values.len()
            )));
        }
        if let Some(Backend::GeoPackage(writer)) = self.backend.as_mut() {
            writer.write_row(table, values).map_err(|error| {
                CompileError::other(format!(
                    "Failed to write {}: {error}",
                    self.output.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Features written so far per layer.
    pub fn counts(&self) -> &[u64] {
        &self.counts
    }

    /// Completes the file and moves it into place.
    pub fn finish(mut self) -> Result<VectorReport, CompileError> {
        let fail = |error: String, output: &Path| {
            CompileError::other(format!("Failed to write {}: {error}", output.display()))
        };
        match self.backend.take().expect("finished once") {
            Backend::GeoPackage(writer) => writer.finish(),
            Backend::GeoJson(writer) => writer.finish(),
        }
        .map_err(|error| fail(error, &self.output))?;
        std::fs::rename(&self.partial, &self.output)
            .map_err(|e| fail(e.to_string(), &self.output))?;
        let bytes = std::fs::metadata(&self.output).map_or(0, |m| m.len());
        Ok(VectorReport {
            path: self.output.clone(),
            format: self.format,
            features: self
                .layers
                .iter()
                .zip(&self.counts)
                .map(|(layer, count)| (layer.name.clone(), *count))
                .collect(),
            bytes,
        })
    }
}

impl Drop for VectorWriter {
    fn drop(&mut self) {
        if let Some(backend) = self.backend.take() {
            // Not finished: the connection or file closes first, then the
            // partial file goes.
            drop(backend);
            let _ = std::fs::remove_file(&self.partial);
        }
    }
}

fn check_layers(layers: &[LayerSpec]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for layer in layers {
        if layer.name.is_empty() {
            return Err("a layer needs a name".into());
        }
        if !names.insert(layer.name.to_ascii_lowercase()) {
            return Err(format!("two layers are named {}", layer.name));
        }
        let mut columns = std::collections::HashSet::new();
        for column in &layer.columns {
            let lower = column.name.to_ascii_lowercase();
            if column.name.is_empty() || lower == "fid" || lower == "geom" {
                return Err(format!(
                    "layer {} cannot have a column named '{}'",
                    layer.name, column.name
                ));
            }
            if !columns.insert(lower) {
                return Err(format!(
                    "layer {} has two columns named {}",
                    layer.name, column.name
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
