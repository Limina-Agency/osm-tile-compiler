//! An archive's features for Python's GIS tools: written as GeoParquet, or
//! handed over in memory as Arrow through the PyCapsule interface, which
//! GeoPandas, PyArrow, Polars and DuckDB read without a copy and without
//! this module needing PyArrow.

use super::{Hooks, bounds, to_python};
use crate::tools::default_threads;
use arrow_array::builder::{
    BinaryBuilder, BooleanBuilder, Float64Builder, Int64Builder, StringBuilder, UInt8Builder,
    UInt32Builder, UInt64Builder,
};
use arrow_array::ffi_stream::FFI_ArrowArrayStream;
use arrow_array::{ArrayRef, RecordBatch, RecordBatchIterator};
use arrow_schema::{ArrowError, DataType, Field, Schema, SchemaRef};
use osm_tile_compiler::features::{ArchiveFeature, FeatureExport, FeatureQuery, wkb};
use osm_tile_compiler::{CompileError, PropertyValue};
use pyo3::prelude::*;
use pyo3::types::PyCapsule;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// Rows per record batch.
const BATCH: usize = 65_536;

/// The columns every table has, before the attributes.
const FIXED: [&str; 6] = ["source_layer", "id", "zoom", "tile_x", "tile_y", "geometry"];

/// GeoArrow's metadata for the geometry column: WKB in WGS84 longitude and
/// latitude.
const GEOARROW_WKB: &str = "geoarrow.wkb";
const GEOARROW_METADATA: &str = r#"{"crs":"OGC:CRS84","crs_type":"authority_code"}"#;

/// The type of an attribute column: the one that holds every value of it,
/// as in the GeoParquet files (integers and doubles make a double, any
/// other mix a string).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    String,
}

impl Kind {
    fn of(value: &PropertyValue) -> Self {
        match value {
            PropertyValue::Bool(_) => Self::Bool,
            PropertyValue::Int(_) => Self::Int,
            PropertyValue::Float(_) => Self::Float,
            PropertyValue::String(_) => Self::String,
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Int, Self::Float) | (Self::Float, Self::Int) => Self::Float,
            _ => Self::String,
        }
    }

    fn data_type(self) -> DataType {
        match self {
            Self::Bool => DataType::Boolean,
            Self::Int => DataType::Int64,
            Self::Float => DataType::Float64,
            Self::String => DataType::Utf8,
        }
    }
}

fn text(value: &PropertyValue) -> String {
    match value {
        PropertyValue::Bool(v) => v.to_string(),
        PropertyValue::Int(v) => v.to_string(),
        PropertyValue::Float(v) => v.to_string(),
        PropertyValue::String(v) => v.clone(),
    }
}

/// The features as Arrow record batches, with their schema.
fn to_batches(features: Vec<ArchiveFeature>) -> Result<(SchemaRef, Vec<RecordBatch>), ArrowError> {
    let mut kinds: BTreeMap<&str, Kind> = BTreeMap::new();
    for feature in &features {
        for (name, value) in &feature.properties {
            let kind = Kind::of(value);
            kinds
                .entry(name.as_str())
                .and_modify(|k| *k = k.merge(kind))
                .or_insert(kind);
        }
    }
    let mut column_names: Vec<String> = Vec::with_capacity(kinds.len());
    for name in kinds.keys() {
        let mut column = name.to_string();
        while FIXED.contains(&column.as_str()) || column_names.contains(&column) {
            column.push('_');
        }
        column_names.push(column);
    }
    let column_kinds: Vec<Kind> = kinds.values().copied().collect();
    let index: HashMap<&str, usize> = kinds.keys().enumerate().map(|(i, n)| (*n, i)).collect();

    let geometry = Field::new("geometry", DataType::Binary, false).with_metadata(HashMap::from([
        ("ARROW:extension:name".to_string(), GEOARROW_WKB.to_string()),
        (
            "ARROW:extension:metadata".to_string(),
            GEOARROW_METADATA.to_string(),
        ),
    ]));
    let mut fields = vec![
        Field::new("source_layer", DataType::Utf8, false),
        Field::new("id", DataType::UInt64, true),
        Field::new("zoom", DataType::UInt8, false),
        Field::new("tile_x", DataType::UInt32, false),
        Field::new("tile_y", DataType::UInt32, false),
        geometry,
    ];
    for (name, kind) in column_names.iter().zip(&column_kinds) {
        fields.push(Field::new(name, kind.data_type(), true));
    }
    let schema = Arc::new(Schema::new(fields));

    let mut batches = Vec::with_capacity(features.len().div_ceil(BATCH));
    let mut wkb_buffer = Vec::new();
    for chunk in features.chunks(BATCH) {
        let n = chunk.len();
        let mut layer = StringBuilder::with_capacity(n, n * 8);
        let mut id = UInt64Builder::with_capacity(n);
        let mut zoom = UInt8Builder::with_capacity(n);
        let mut tile_x = UInt32Builder::with_capacity(n);
        let mut tile_y = UInt32Builder::with_capacity(n);
        let mut geometry = BinaryBuilder::with_capacity(n, n * 64);
        // Each attribute's value in each row of the chunk.
        let mut values: Vec<Vec<Option<&PropertyValue>>> = vec![vec![None; n]; column_kinds.len()];
        for (row, feature) in chunk.iter().enumerate() {
            layer.append_value(&feature.layer);
            id.append_option(feature.id);
            zoom.append_value(feature.zoom);
            tile_x.append_value(feature.tile_x);
            tile_y.append_value(feature.tile_y);
            wkb_buffer.clear();
            wkb::write_wkb(&feature.geometry, &mut wkb_buffer);
            geometry.append_value(&wkb_buffer);
            for (name, value) in &feature.properties {
                values[index[name.as_str()]][row] = Some(value);
            }
        }
        let mut columns: Vec<ArrayRef> = vec![
            Arc::new(layer.finish()),
            Arc::new(id.finish()),
            Arc::new(zoom.finish()),
            Arc::new(tile_x.finish()),
            Arc::new(tile_y.finish()),
            Arc::new(geometry.finish()),
        ];
        for (kind, values) in column_kinds.iter().zip(values) {
            let column: ArrayRef = match kind {
                Kind::Bool => {
                    let mut b = BooleanBuilder::with_capacity(n);
                    for v in values {
                        b.append_option(match v {
                            Some(PropertyValue::Bool(v)) => Some(*v),
                            _ => None,
                        });
                    }
                    Arc::new(b.finish())
                }
                Kind::Int => {
                    let mut b = Int64Builder::with_capacity(n);
                    for v in values {
                        b.append_option(match v {
                            Some(PropertyValue::Int(v)) => Some(*v),
                            _ => None,
                        });
                    }
                    Arc::new(b.finish())
                }
                Kind::Float => {
                    let mut b = Float64Builder::with_capacity(n);
                    for v in values {
                        b.append_option(match v {
                            Some(PropertyValue::Int(v)) => Some(*v as f64),
                            Some(PropertyValue::Float(v)) => Some(*v),
                            _ => None,
                        });
                    }
                    Arc::new(b.finish())
                }
                Kind::String => {
                    let mut b = StringBuilder::with_capacity(n, n * 8);
                    for v in values {
                        b.append_option(v.map(text));
                    }
                    Arc::new(b.finish())
                }
            };
            columns.push(column);
        }
        batches.push(RecordBatch::try_new(schema.clone(), columns)?);
    }
    Ok((schema, batches))
}

fn query(
    zoom: Option<u8>,
    layers: Option<Vec<String>>,
    area: Option<(f64, f64, f64, f64)>,
    clip: bool,
) -> FeatureQuery {
    let mut query = FeatureQuery::default();
    query.zoom = zoom;
    query.layers = layers.unwrap_or_default();
    query.bounds = area.map(bounds);
    query.clip = clip;
    query
}

/// The features of an archive's tiles at one zoom, as an Arrow table that
/// GeoPandas, PyArrow, Polars and DuckDB read through `__arrow_c_stream__`.
/// The geometry is WKB in WGS84 (`geoarrow.wkb`, `OGC:CRS84`).
#[pyclass(module = "osm_tile_compiler._native", frozen)]
pub(crate) struct Features {
    schema: SchemaRef,
    batches: Vec<RecordBatch>,
    rows: usize,
    zoom: u8,
    tiles: u64,
}

#[pymethods]
impl Features {
    /// The zoom read.
    #[getter]
    fn zoom(&self) -> u8 {
        self.zoom
    }

    /// Tiles read.
    #[getter]
    fn tiles(&self) -> u64 {
        self.tiles
    }

    /// The column names, in order.
    #[getter]
    fn columns(&self) -> Vec<String> {
        self.schema
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect()
    }

    fn __len__(&self) -> usize {
        self.rows
    }

    fn __repr__(&self) -> String {
        format!(
            "<Features: {} rows from {} tiles at zoom {}, {} columns>",
            self.rows,
            self.tiles,
            self.zoom,
            self.schema.fields().len()
        )
    }

    /// The Arrow PyCapsule interface: a new stream over the table each
    /// time. A requested schema is not followed; the consumer casts.
    #[pyo3(signature = (requested_schema = None))]
    fn __arrow_c_stream__<'py>(
        &self,
        py: Python<'py>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyCapsule>> {
        let _ = requested_schema;
        let reader = RecordBatchIterator::new(
            self.batches.clone().into_iter().map(Ok),
            self.schema.clone(),
        );
        let stream = FFI_ArrowArrayStream::new(Box::new(reader));
        PyCapsule::new_with_value(py, stream, c"arrow_array_stream")
    }

    /// The table as a GeoPandas GeoDataFrame (needs geopandas).
    fn to_geopandas<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        py.import("geopandas")?
            .getattr("GeoDataFrame")?
            .call_method1("from_arrow", (slf,))
    }

    /// The table as a PyArrow Table (needs pyarrow).
    fn to_pyarrow<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.py().import("pyarrow")?.call_method1("table", (slf,))
    }
}

/// Reads the features of an archive's tiles (PMTiles or MBTiles, MVT or
/// MapLibre Tiles) at one zoom, by default the archive's highest, into an
/// Arrow table. With `clip`, each feature is cut to its tile's own square.
#[pyfunction]
#[pyo3(signature = (archive, *, zoom = None, layers = None, bounds = None, clip = true, threads = None, cancel = None))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_features(
    py: Python<'_>,
    archive: PathBuf,
    zoom: Option<u8>,
    layers: Option<Vec<String>>,
    bounds: Option<(f64, f64, f64, f64)>,
    clip: bool,
    threads: Option<usize>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Features> {
    let query = query(zoom, layers, bounds, clip);
    let threads = default_threads(threads);
    let hooks = Hooks::new(None, cancel)?;
    let result = py.detach(|| {
        let read =
            osm_tile_compiler::features::read_archive_features(&archive, &query, threads, || {
                hooks.should_cancel()
            })?;
        let rows = read.features.len();
        let (schema, batches) =
            to_batches(read.features).map_err(|error| CompileError::Failed {
                stage: None,
                message: format!("Failed to build the Arrow table: {error}"),
            })?;
        Ok(Features {
            schema,
            batches,
            rows,
            zoom: read.zoom,
            tiles: read.tiles,
        })
    });
    hooks.finish(py, result)
}

/// Writes the features of an archive's tiles at one zoom as GeoParquet,
/// one file per layer, into `output`, a directory that must not exist.
#[pyfunction]
#[pyo3(signature = (archive, output, *, zoom = None, layers = None, bounds = None, clip = true, threads = None, cancel = None))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_archive_features(
    py: Python<'_>,
    archive: PathBuf,
    output: PathBuf,
    zoom: Option<u8>,
    layers: Option<Vec<String>>,
    bounds: Option<(f64, f64, f64, f64)>,
    clip: bool,
    threads: Option<usize>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let query = query(zoom, layers, bounds, clip);
    let threads = default_threads(threads);
    let hooks = Hooks::new(None, cancel)?;
    let export = FeatureExport::new(output);
    let result = py.detach(|| {
        osm_tile_compiler::features::write_archive_features(
            &archive,
            &export,
            &query,
            threads,
            || hooks.should_cancel(),
        )
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}
