//! Data layers from Python objects: a GeoDataFrame, or anything with the
//! Arrow PyCapsule interface (a PyArrow table, a Polars frame, a DuckDB
//! relation) whose geometry is WKB. Each is written to a GeoParquet file in
//! the compile's temporary directory, which the compile then reads as it
//! reads any other GeoParquet file.

use super::{invalid, to_py_err};
use arrow_array::RecordBatchReader;
use arrow_array::ffi_stream::{FFI_ArrowArrayStream, RecordBatchStreamReader};
use arrow_schema::{DataType, Schema};
use parquet::arrow::ArrowWriter;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use pyo3::prelude::*;
use pyo3::types::{PyCapsule, PyDict, PyList, PyString};
use serde_json::{Value, json};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where a compile's Arrow sources are written, removed when dropped.
pub(crate) struct Scratch(Option<PathBuf>);

impl Scratch {
    pub(crate) fn none() -> Self {
        Self(None)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(directory) = &self.0 {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

/// Names a geometry column may have when no GeoArrow metadata marks one.
const GEOMETRY_NAMES: [&str; 4] = ["geometry", "geom", "wkb_geometry", "wkb"];

const HINT: &str = "give the geometry as WKB: a GeoDataFrame works as it is, \
    PyArrow and Polars need a WKB column named geometry (shapely.to_wkb), and DuckDB \
    ST_AsWKB(geom) AS geometry";

/// The data layers a Python list of dicts describes, as the Rust
/// `DataLayer` reads them from JSON. A layer's `source` may be a path, a
/// dict, or a GeoDataFrame or Arrow object; a dict's `data` may be one too,
/// with the dict's other options (`crs`, `id_attribute`) applying to it.
pub(crate) fn data_layers_from(
    py: Python<'_>,
    layers: &Bound<'_, PyAny>,
    temp_dir: &Path,
) -> PyResult<(Vec<osm_tile_compiler::DataLayer>, Scratch)> {
    let (json, scratch) = data_layers_json(py, layers, temp_dir)?;
    let layers = serde_json::from_value(json)
        .map_err(|error| to_py_err(py, &invalid(format!("data_layers: {error}"))))?;
    Ok((layers, scratch))
}

/// The data layers as JSON, with each GeoDataFrame or Arrow source written
/// to a GeoParquet file in a directory of its own under `temp_dir`, removed
/// when the returned scratch is dropped. Other keys pass through, so a
/// request type may take more than a `DataLayer` has (`merge`).
pub(crate) fn data_layers_json(
    py: Python<'_>,
    layers: &Bound<'_, PyAny>,
    temp_dir: &Path,
) -> PyResult<(Value, Scratch)> {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    // One directory per call, so calls sharing a temporary directory (the
    // system's, by default) do not meet.
    let directory = temp_dir.join(format!(
        "python-data-layers-{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    let mut scratch = Scratch(None);
    let copied = PyList::empty(py);
    for (index, layer) in layers.try_iter()?.enumerate() {
        let layer = layer?;
        let Ok(layer) = layer.cast::<PyDict>() else {
            copied.append(layer)?;
            continue;
        };
        let layer = layer.copy()?;
        if let Some(source) = layer.get_item("source")? {
            let file = || -> PyResult<PathBuf> {
                std::fs::create_dir_all(&directory).map_err(|e| {
                    to_py_err(
                        py,
                        &invalid(format!("Failed to create {}: {e}", directory.display())),
                    )
                })?;
                Ok(directory.join(format!("{index}.parquet")))
            };
            if let Ok(options) = source.cast::<PyDict>() {
                if let Some(data) = options.get_item("data")? {
                    let path = file()?;
                    scratch.0 = Some(directory.clone());
                    write_geoparquet(py, &data, &path)?;
                    let options = options.copy()?;
                    options.del_item("data")?;
                    options.set_item("path", path.to_string_lossy())?;
                    layer.set_item("source", options)?;
                }
            } else if !source.is_instance_of::<PyString>() && is_table(&source)? {
                let path = file()?;
                scratch.0 = Some(directory.clone());
                write_geoparquet(py, &source, &path)?;
                let options = PyDict::new(py);
                options.set_item("path", path.to_string_lossy())?;
                layer.set_item("source", options)?;
            } else if !source.is_instance_of::<PyString>()
                && source.is_instance(&py.import("os")?.getattr("PathLike")?)?
            {
                // A pathlib.Path as the whole source: the file, read as its
                // extension says.
                let options = PyDict::new(py);
                options.set_item("path", py.import("os")?.call_method1("fspath", (source,))?)?;
                layer.set_item("source", options)?;
            } else if source.is_instance_of::<PyString>() {
                let options = PyDict::new(py);
                options.set_item("path", source)?;
                layer.set_item("source", options)?;
            }
        }
        copied.append(layer)?;
    }
    let json = to_json(py, copied.as_any())
        .map_err(|message| to_py_err(py, &invalid(format!("data_layers: {message}"))))?;
    Ok((json, scratch))
}

/// A Python value of dicts, lists, strings, numbers and paths as JSON.
pub(crate) fn to_json(py: Python<'_>, value: &Bound<'_, PyAny>) -> Result<Value, String> {
    let dumps = || -> PyResult<String> {
        let options = PyDict::new(py);
        // Paths may be pathlib.Path objects.
        options.set_item("default", py.import("os")?.getattr("fspath")?)?;
        py.import("json")?
            .call_method("dumps", (value,), Some(&options))?
            .extract()
    };
    let text = dumps().map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

fn is_geodataframe(object: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(object.hasattr("set_geometry")? && object.hasattr("to_arrow")?)
}

fn is_table(object: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(is_geodataframe(object)? || object.hasattr("__arrow_c_stream__")?)
}

/// Writes a GeoDataFrame or Arrow object to `path` as GeoParquet.
fn write_geoparquet(py: Python<'_>, object: &Bound<'_, PyAny>, path: &Path) -> PyResult<()> {
    let table = if is_geodataframe(object)? {
        let options = PyDict::new(py);
        options.set_item("index", false)?;
        options.set_item("geometry_encoding", "WKB")?;
        object.call_method("to_arrow", (), Some(&options))?
    } else if object.hasattr("__arrow_c_stream__")? {
        object.clone()
    } else {
        return Err(to_py_err(
            py,
            &invalid(format!(
                "data_layers: a source of type {} is not a path, a dict, a GeoDataFrame or an \
                 Arrow table",
                object.get_type().name()?
            )),
        ));
    };
    let capsule = table.call_method1("__arrow_c_stream__", (py.None(),))?;
    let capsule = capsule.cast_into::<PyCapsule>()?;
    let pointer = capsule
        .pointer_checked(Some(c"arrow_array_stream"))?
        .cast::<FFI_ArrowArrayStream>();
    // SAFETY: the capsule holds an ArrowArrayStream; from_raw moves it out
    // and marks the capsule's released, as the PyCapsule interface asks.
    let stream = unsafe { FFI_ArrowArrayStream::from_raw(pointer.as_ptr()) };
    let reader = RecordBatchStreamReader::try_new(stream).map_err(|e| {
        to_py_err(
            py,
            &invalid(format!("data_layers: not an Arrow stream: {e}")),
        )
    })?;
    let path = path.to_path_buf();
    py.detach(move || write(reader, &path))
        .map_err(|message| to_py_err(py, &invalid(format!("data_layers: {message}"))))
}

/// The geometry column: its name, and the coordinate system its GeoArrow
/// metadata gives.
fn geometry_column(schema: &Schema) -> Result<(String, Option<Value>), String> {
    for field in schema.fields() {
        let metadata = field.metadata();
        match metadata.get("ARROW:extension:name").map(String::as_str) {
            Some("geoarrow.wkb" | "ogc.wkb") => {
                let crs = metadata
                    .get("ARROW:extension:metadata")
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .and_then(|value| value.get("crs").cloned())
                    .filter(|crs| !crs.is_null());
                return Ok((field.name().clone(), crs));
            }
            Some(name) if name.starts_with("geoarrow.") => {
                return Err(format!(
                    "column {} is {name}, a native GeoArrow encoding; {HINT}",
                    field.name()
                ));
            }
            _ => {}
        }
    }
    for name in GEOMETRY_NAMES {
        if let Ok(field) = schema.field_with_name(name)
            && matches!(
                field.data_type(),
                DataType::Binary | DataType::LargeBinary | DataType::BinaryView
            )
        {
            return Ok((field.name().clone(), None));
        }
    }
    Err(format!("the table has no geometry column; {HINT}"))
}

fn write(reader: RecordBatchStreamReader, path: &Path) -> Result<(), String> {
    let schema = reader.schema();
    let (column, crs) = geometry_column(&schema)?;
    let mut spec = json!({ "encoding": "WKB", "geometry_types": [] });
    if let Some(crs) = crs {
        spec["crs"] = crs;
    }
    let geo = json!({
        "version": osm_tile_compiler::features::GEOPARQUET_VERSION,
        "primary_column": column,
        "columns": { column.clone(): spec },
    });
    let properties = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![KeyValue::new(
            "geo".to_string(),
            geo.to_string(),
        )]))
        .build();
    let failed = |e: &dyn std::fmt::Display| format!("Failed to write {}: {e}", path.display());
    let file = File::create(path).map_err(|e| failed(&e))?;
    let mut writer =
        ArrowWriter::try_new(file, schema.clone(), Some(properties)).map_err(|e| failed(&e))?;
    for batch in reader {
        let batch = batch.map_err(|e| format!("Failed to read the Arrow table: {e}"))?;
        writer.write(&batch).map_err(|e| failed(&e))?;
    }
    writer.close().map_err(|e| failed(&e))?;
    Ok(())
}
