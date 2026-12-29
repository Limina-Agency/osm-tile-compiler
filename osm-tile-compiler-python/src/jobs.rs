//! The library's operations that take a request and report progress in the
//! jobs convention (`run_foo(request, progress, cancelled)`): OSM layers to
//! GeoPackage, the tag census, the PBF tools, changed areas, data-only
//! tiles, appended layers, tile sizes and OSM edits; with the data file
//! summary, schemas, signing, and `run_job`, which runs any request the C
//! ABI takes.
//!
//! Each function builds the request's JSON from its keywords, so it is
//! checked by the library's own serde types (unknown values are refused with
//! the library's message), and returns the report as the library writes it.

use super::{Cancelled, DownloadError, Error, Failed, Hooks, InvalidRequest, OutOfSpace};
use super::{Progress, annotate, invalid, to_py_err, to_python};
use crate::arrow_input::{self, Scratch};
use osm_tile_compiler::CompileError;
use osm_tile_compiler::archive::{self, PublicKey, SecretKey};
use osm_tile_compiler::jobs::{self, ConventionRun};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// `(west, south, east, north)` as the requests take a box.
fn bounds_json(bounds: Option<(f64, f64, f64, f64)>) -> Value {
    match bounds {
        None => Value::Null,
        Some((west, south, east, north)) => {
            json!({ "west": west, "south": south, "east": east, "north": north })
        }
    }
}

/// The object `fields` make, leaving out the ones that are None, so the
/// library's defaults apply.
fn request(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| (key.to_string(), value))
            .collect::<Map<_, _>>(),
    )
}

fn path(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

fn paths(paths: &[PathBuf]) -> Value {
    Value::Array(paths.iter().map(|p| path(p)).collect())
}

fn optional_path(value: &Option<PathBuf>) -> Value {
    value.as_deref().map_or(Value::Null, path)
}

/// Runs an operation of the jobs convention with `request`, reporting to
/// `progress` and stopping on `cancel`.
fn run<Req, Rep>(
    py: Python<'_>,
    kind: &str,
    request: Value,
    run: ConventionRun<Req, Rep>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>>
where
    Req: DeserializeOwned + Sync,
    Rep: Serialize + Send,
{
    let request: Req = serde_json::from_value(request)
        .map_err(|error| to_py_err(py, &invalid(format!("{kind}: {error}"))))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        run(
            &request,
            &mut |stage, message, fraction| {
                hooks.report(Progress {
                    stage: stage.to_string(),
                    message: message.to_string(),
                    fraction,
                    overall: None,
                })
            },
            &|| hooks.should_cancel(),
        )
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}

/// Writes the OSM objects of a PBF that match tag filters, in a box or a
/// polygon, as point, line, polygon and route layers of a GeoPackage (or
/// GeoJSON, by the output's extension).
#[pyfunction]
#[pyo3(signature = (
    input, output, *, filters = Vec::new(), bounds = None, polygon = None, geometry = None,
    routes = Vec::new(), tags = Vec::new(), all_tags = None, threads = None, temp_dir = None,
    overwrite = false, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn osm_layers(
    py: Python<'_>,
    input: PathBuf,
    output: PathBuf,
    filters: Vec<String>,
    bounds: Option<(f64, f64, f64, f64)>,
    polygon: Option<PathBuf>,
    geometry: Option<Vec<String>>,
    routes: Vec<String>,
    tags: Vec<String>,
    all_tags: Option<bool>,
    threads: Option<usize>,
    temp_dir: Option<PathBuf>,
    overwrite: bool,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("input", path(&input)),
        ("output", path(&output)),
        ("filters", json!(filters)),
        ("bounds", bounds_json(bounds)),
        ("polygon", optional_path(&polygon)),
        ("geometry", json!(geometry)),
        ("routes", json!(routes)),
        ("tags", json!(tags)),
        ("allTags", json!(all_tags)),
        ("threads", json!(threads)),
        ("tempDir", optional_path(&temp_dir)),
        ("overwrite", json!(overwrite)),
    ]);
    run(
        py,
        "osm_layers",
        request,
        osm_tile_compiler::run_osm_layers,
        progress,
        cancel,
    )
}

/// Counts the tag keys of a PBF's objects, in a box or a polygon, with each
/// key's most common values; with `key`, every value of that key.
#[pyfunction]
#[pyo3(signature = (
    input, *, bounds = None, polygon = None, key = None, top = None, threads = None,
    temp_dir = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn osm_tag_census(
    py: Python<'_>,
    input: PathBuf,
    bounds: Option<(f64, f64, f64, f64)>,
    polygon: Option<PathBuf>,
    key: Option<String>,
    top: Option<usize>,
    threads: Option<usize>,
    temp_dir: Option<PathBuf>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("input", path(&input)),
        ("bounds", bounds_json(bounds)),
        ("polygon", optional_path(&polygon)),
        ("key", json!(key)),
        ("top", json!(top)),
        ("threads", json!(threads)),
        ("tempDir", optional_path(&temp_dir)),
    ]);
    run(
        py,
        "osm_tag_census",
        request,
        osm_tile_compiler::run_osm_tag_census,
        progress,
        cancel,
    )
}

/// A PBF's header (box, replication state, features) and block layout.
#[pyfunction]
pub(crate) fn pbf_info(py: Python<'_>, input: PathBuf) -> PyResult<Py<PyAny>> {
    let request = request(vec![("input", path(&input))]);
    run(
        py,
        "pbf_info",
        request,
        osm_tile_compiler::run_pbf_info,
        None,
        None,
    )
}

/// Merges two or more sorted PBFs into one; where several hold an object,
/// the first one's wins.
#[pyfunction]
#[pyo3(signature = (inputs, output, *, overwrite = false, threads = None, progress = None, cancel = None))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pbf_merge(
    py: Python<'_>,
    inputs: Vec<PathBuf>,
    output: PathBuf,
    overwrite: bool,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("inputs", paths(&inputs)),
        ("output", path(&output)),
        ("overwrite", json!(overwrite)),
        ("threads", json!(threads)),
    ]);
    run(
        py,
        "pbf_merge",
        request,
        osm_tile_compiler::run_pbf_merge,
        progress,
        cancel,
    )
}

/// Splits a sorted PBF by place into a directory that `compile` takes as its
/// input, to compile small areas from the parts near them.
#[pyfunction]
#[pyo3(signature = (input, output, *, parts = None, threads = None, progress = None, cancel = None))]
pub(crate) fn pbf_split(
    py: Python<'_>,
    input: PathBuf,
    output: PathBuf,
    parts: Option<usize>,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("input", path(&input)),
        ("output", path(&output)),
        ("parts", json!(parts)),
        ("threads", json!(threads)),
    ]);
    run(
        py,
        "pbf_split",
        request,
        osm_tile_compiler::run_pbf_split,
        progress,
        cancel,
    )
}

/// Cuts a box, a polygon or the objects matching tag filters out of a PBF
/// into a new PBF.
#[pyfunction]
#[pyo3(signature = (
    input, output, *, bounds = None, polygon = None, filters = Vec::new(),
    references = "way-nodes".to_string(), overwrite = false, threads = None, progress = None,
    cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pbf_clip(
    py: Python<'_>,
    input: PathBuf,
    output: PathBuf,
    bounds: Option<(f64, f64, f64, f64)>,
    polygon: Option<PathBuf>,
    filters: Vec<String>,
    references: String,
    overwrite: bool,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("input", path(&input)),
        ("output", path(&output)),
        ("bounds", bounds_json(bounds)),
        ("polygon", optional_path(&polygon)),
        ("filters", json!(filters)),
        ("references", json!(references)),
        ("overwrite", json!(overwrite)),
        ("threads", json!(threads)),
    ]);
    run(
        py,
        "pbf_clip",
        request,
        osm_tile_compiler::run_pbf_clip,
        progress,
        cancel,
    )
}

/// Writes where change files or replication diffs change a PBF's data: a
/// GeoJSON file of boxes, and with `tiles` the `z/x/y` list of the tiles
/// they reach.
#[pyfunction]
#[pyo3(signature = (
    input, output, *, changes = Vec::new(), replication = None, until = None, max_diffs = None,
    bounds = None, clip = true, tiles = None, zoom = None, min_zoom = None, overwrite = false,
    threads = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn changed_area(
    py: Python<'_>,
    input: PathBuf,
    output: PathBuf,
    changes: Vec<PathBuf>,
    replication: Option<String>,
    until: Option<u64>,
    max_diffs: Option<u64>,
    bounds: Option<(f64, f64, f64, f64)>,
    clip: bool,
    tiles: Option<PathBuf>,
    zoom: Option<u8>,
    min_zoom: Option<u8>,
    overwrite: bool,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("input", path(&input)),
        ("output", path(&output)),
        ("changes", paths(&changes)),
        ("replication", json!(replication)),
        ("until", json!(until)),
        ("maxDiffs", json!(max_diffs)),
        ("bounds", bounds_json(bounds)),
        ("noClip", json!(!clip)),
        ("tiles", optional_path(&tiles)),
        ("zoom", json!(zoom)),
        ("minZoom", json!(min_zoom)),
        ("overwrite", json!(overwrite)),
        ("threads", json!(threads)),
    ]);
    run(
        py,
        "changed_area",
        request,
        osm_tile_compiler::run_changed_area,
        progress,
        cancel,
    )
}

/// The data layers as JSON, with GeoDataFrame and Arrow sources written to
/// GeoParquet under `temp_dir` (the system's when None) until the returned
/// scratch is dropped.
fn layers_json(
    py: Python<'_>,
    data_layers: &Bound<'_, PyAny>,
    temp_dir: Option<PathBuf>,
) -> PyResult<(Value, Scratch)> {
    let temp_dir = temp_dir.unwrap_or_else(std::env::temp_dir);
    arrow_input::data_layers_json(py, data_layers, &temp_dir)
}

/// Tiles layers of vector data (GeoJSON, CSV, Shapefile, GeoPackage,
/// FlatGeobuf, GeoParquet, a GeoDataFrame or an Arrow table) into an
/// archive of their own, without any OSM data.
#[pyfunction]
#[pyo3(signature = (
    data_layers, output, *, tile_format = "mvt".to_string(), min_zoom = None, max_zoom = None,
    bounds = None, name = None, description = None, attribution = None, temp_dir = None,
    progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_data_layers(
    py: Python<'_>,
    data_layers: Bound<'_, PyAny>,
    output: PathBuf,
    tile_format: String,
    min_zoom: Option<u8>,
    max_zoom: Option<u8>,
    bounds: Option<(f64, f64, f64, f64)>,
    name: Option<String>,
    description: Option<String>,
    attribution: Option<String>,
    temp_dir: Option<PathBuf>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let (layers, _scratch) = layers_json(py, &data_layers, temp_dir)?;
    let request = request(vec![
        ("dataLayers", layers),
        ("output", path(&output)),
        ("tileFormat", json!(tile_format)),
        ("minZoom", json!(min_zoom)),
        ("maxZoom", json!(max_zoom)),
        ("bounds", bounds_json(bounds)),
        ("name", json!(name)),
        ("description", json!(description)),
        ("attribution", json!(attribution)),
    ]);
    run(
        py,
        "compile_data_layers",
        request,
        osm_tile_compiler::run_compile_data_layers,
        progress,
        cancel,
    )
}

/// Adds layers of vector data to the tiles of an existing archive, written
/// to a new archive. A layer with `"merge": True` goes into the archive's
/// layer of the same name.
#[pyfunction]
#[pyo3(signature = (
    archive, data_layers, output, *, min_zoom = None, max_zoom = None, temp_dir = None,
    progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_layers(
    py: Python<'_>,
    archive: PathBuf,
    data_layers: Bound<'_, PyAny>,
    output: PathBuf,
    min_zoom: Option<u8>,
    max_zoom: Option<u8>,
    temp_dir: Option<PathBuf>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let (layers, _scratch) = layers_json(py, &data_layers, temp_dir)?;
    let request = request(vec![
        ("archive", path(&archive)),
        ("data", layers),
        ("output", path(&output)),
        ("minZoom", json!(min_zoom)),
        ("maxZoom", json!(max_zoom)),
    ]);
    run(
        py,
        "append_layers",
        request,
        osm_tile_compiler::run_append_layers,
        progress,
        cancel,
    )
}

/// Writes every tile of an archive (or of `zooms`) as a GeoJSON square with
/// its size, to find the heavy tiles.
#[pyfunction]
#[pyo3(signature = (archive, output, *, zooms = Vec::new(), progress = None, cancel = None))]
pub(crate) fn tile_size_grid(
    py: Python<'_>,
    archive: PathBuf,
    output: PathBuf,
    zooms: Vec<u8>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("archive", path(&archive)),
        ("output", path(&output)),
        ("zooms", json!(zooms)),
    ]);
    run(
        py,
        "tile_size_grid",
        request,
        osm_tile_compiler::run_tile_size_grid,
        progress,
        cancel,
    )
}

/// Applies the edits made to GeoPackages that `osm_layers` wrote back to
/// the extract they came from: a new extract, and optionally an OsmChange.
#[pyfunction]
#[pyo3(signature = (
    extract, edits, output = None, *, change_output = None, upload_change_output = None,
    dry_run = false, threads = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn osm_edits(
    py: Python<'_>,
    extract: PathBuf,
    edits: Vec<PathBuf>,
    output: Option<PathBuf>,
    change_output: Option<PathBuf>,
    upload_change_output: Option<PathBuf>,
    dry_run: bool,
    threads: Option<usize>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = request(vec![
        ("extract", path(&extract)),
        ("edits", paths(&edits)),
        ("output", optional_path(&output)),
        ("changeOutput", optional_path(&change_output)),
        ("uploadChangeOutput", optional_path(&upload_change_output)),
        ("dryRun", json!(dry_run)),
        ("threads", json!(threads)),
    ]);
    run(
        py,
        "osm_edits",
        request,
        osm_tile_compiler::run_osm_edits,
        progress,
        cancel,
    )
}

/// What a data file holds, read as a compile's data layer would read it:
/// format, coordinate system, features by geometry kind, extent and
/// attributes. `source` is a path, a data layer's `source` dict (`path`,
/// `format`, `table`, `crs`, `csv`), or a GeoDataFrame or Arrow table.
#[pyfunction]
#[pyo3(signature = (source, *, temp_dir = None))]
pub(crate) fn data_info(
    py: Python<'_>,
    source: Bound<'_, PyAny>,
    temp_dir: Option<PathBuf>,
) -> PyResult<Py<PyAny>> {
    let layer = PyDict::new(py);
    layer.set_item("layer", "data_info")?;
    layer.set_item("source", source)?;
    let (layers, _scratch) = layers_json(py, PyList::new(py, [layer])?.as_any(), temp_dir)?;
    let input: osm_tile_compiler::DataInput =
        serde_json::from_value(layers[0]["source"].clone())
            .map_err(|error| to_py_err(py, &invalid(format!("data_info: {error}"))))?;
    let info = py
        .detach(|| input.info())
        .map_err(|error| to_py_err(py, &error))?;
    to_python(py, &info)
}

fn schema(py: Python<'_>, schema: &str) -> PyResult<osm_tile_compiler::TileSchema> {
    osm_tile_compiler::TileSchema::from_name_or_path(schema)
        .map_err(|message| to_py_err(py, &invalid(message)))
}

/// The layers a tile schema writes: `"openmaptiles"`, `"shortbread"` or a
/// YAML schema file.
#[pyfunction]
#[pyo3(signature = (schema = "openmaptiles"))]
pub(crate) fn schema_layers(py: Python<'_>, schema: &str) -> PyResult<Vec<String>> {
    Ok(match self::schema(py, schema)?.configured() {
        None => osm_tile_compiler::OMT_LAYERS
            .iter()
            .map(|l| l.to_string())
            .collect(),
        Some(schema) => schema.layers().iter().map(|l| l.to_string()).collect(),
    })
}

/// Runs the examples of a YAML tile schema (or `"shortbread"`): `failed`
/// counts the ones whose output differs, `results` lists each with its
/// issues.
#[pyfunction]
pub(crate) fn verify_schema(py: Python<'_>, schema: &str) -> PyResult<Py<PyAny>> {
    let Some(configured) = self::schema(py, schema)?.configured() else {
        return Err(to_py_err(
            py,
            &invalid("the OpenMapTiles schema is built in and has no examples to verify"),
        ));
    };
    let results = py.detach(|| configured.verify());
    let failed = results.iter().filter(|r| !r.issues.is_empty()).count();
    to_python(
        py,
        &json!({
            "schema": configured.name(),
            "examples": results.len(),
            "failed": failed,
            "warnings": configured.warnings(),
            "results": results
                .iter()
                .map(|r| json!({ "name": r.name, "issues": r.issues }))
                .collect::<Vec<_>>(),
        }),
    )
}

/// What this build runs: its version, the C ABI's job kinds, tile formats,
/// schemas and output formats.
#[pyfunction]
pub(crate) fn capabilities(py: Python<'_>) -> PyResult<Py<PyAny>> {
    to_python(py, &jobs::capabilities())
}

fn failed(message: String) -> CompileError {
    CompileError::Failed {
        stage: None,
        message,
    }
}

/// Writes a new signing key pair: the secret key at `path` and the public
/// key beside it (`.pub`). Returns the public key, 64 hex digits.
#[pyfunction]
pub(crate) fn keygen(py: Python<'_>, path: PathBuf) -> PyResult<String> {
    let key = SecretKey::generate().map_err(|message| to_py_err(py, &failed(message)))?;
    key.write_pair(&path)
        .map_err(|message| to_py_err(py, &failed(message)))?;
    Ok(key.public_key().to_string())
}

/// Signs an archive, extract or other file with the secret key at `key`
/// (a delta holds its signatures; any other file gets a `.sig` beside it).
#[pyfunction]
pub(crate) fn sign(py: Python<'_>, file: PathBuf, key: PathBuf) -> PyResult<Py<PyAny>> {
    let key = SecretKey::read(&key).map_err(|message| to_py_err(py, &invalid(message)))?;
    let checked = py.detach(|| {
        if archive::is_delta(&file) {
            archive::sign_delta(&file, &key)
        } else {
            archive::sign_file(&file, &key)
        }
    });
    to_python(py, &checked.map_err(|error| to_py_err(py, &error))?)
}

/// Checks a file's signatures, raising `Failed` if one does not match;
/// `trusted` says whether one is by a key of `trusted_keys` (64 hex digits
/// or `.pub` files). `signature` is the `.sig` file, for files other than
/// deltas [default: the one beside the file].
#[pyfunction]
#[pyo3(signature = (file, *, trusted_keys = Vec::new(), signature = None))]
pub(crate) fn verify_signature(
    py: Python<'_>,
    file: PathBuf,
    trusted_keys: Vec<String>,
    signature: Option<PathBuf>,
) -> PyResult<Py<PyAny>> {
    let trusted = trusted_keys
        .iter()
        .map(|key| PublicKey::parse(key))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|message| to_py_err(py, &invalid(format!("trusted_keys: {message}"))))?;
    if archive::is_delta(&file) {
        if signature.is_some() {
            return Err(to_py_err(
                py,
                &invalid("a delta carries its own signatures; signature is for other files"),
            ));
        }
        let verified = py
            .detach(|| archive::verify_delta(&file, &trusted))
            .map_err(|error| to_py_err(py, &error))?;
        return to_python(py, &verified);
    }
    let checked = py
        .detach(|| archive::verify_file_signature(&file, signature.as_deref(), &trusted))
        .map_err(|error| to_py_err(py, &error))?;
    to_python(py, &checked)
}

/// Runs any request the C ABI takes (`docs/c-abi.md`): `kind` such as
/// `"pbf_info"`, and `request`, its camelCase JSON as a dict. For
/// operations this module has no function of its own for.
#[pyfunction]
#[pyo3(signature = (kind, request = None, *, progress = None, cancel = None))]
pub(crate) fn run_job(
    py: Python<'_>,
    kind: String,
    request: Option<Bound<'_, PyAny>>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let request = match request {
        None => Value::Null,
        Some(request) => arrow_input::to_json(py, &request)
            .map_err(|message| to_py_err(py, &invalid(format!("request: {message}"))))?,
    };
    let envelope = json!({ "abiVersion": jobs::ABI_VERSION, "kind": kind, "request": request });
    let (_, work) = jobs::parse(&envelope.to_string()).map_err(|error| job_error(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        jobs::run(
            work,
            &|progress| {
                hooks.report(Progress {
                    stage: progress.stage.map(|s| s.into_owned()).unwrap_or_default(),
                    message: progress.message,
                    fraction: progress.fraction,
                    overall: progress.overall,
                })
            },
            &|| hooks.should_cancel(),
        )
    });
    let result = hooks.finish(py, Ok(result))?;
    let value = result.map_err(|error| job_error(py, &error))?;
    to_python(py, &value)
}

/// A job's error as the exception for its kind.
fn job_error(py: Python<'_>, error: &jobs::JobError) -> PyErr {
    let error_type = match error.kind {
        "cancelled" => py.get_type::<Cancelled>(),
        "invalid_request" => py.get_type::<InvalidRequest>(),
        "download" => py.get_type::<DownloadError>(),
        "out_of_space" => py.get_type::<OutOfSpace>(),
        "failed" => py.get_type::<Failed>(),
        _ => py.get_type::<Error>(),
    };
    let py_error = PyErr::from_type(error_type, error.message.clone());
    annotate(py, &py_error, error.kind, error.stage);
    py_error
}
