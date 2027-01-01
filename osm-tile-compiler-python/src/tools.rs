//! The library's functions around a compile: downloading its inputs
//! (`fetch_sources`, `fetch_extract`), the files beside an archive (search
//! index, building levels, style and style pack, Martin config), and a local
//! tile server.

use super::{Hooks, Progress, invalid, to_py_err, to_python};
use osm_tile_compiler::{
    CompileBounds, CompileError, ExtractEvent, FetchEvent, FetchMode, GEOFABRIK_INDEX_URL,
    SearchIndex as RustSearchIndex, SearchQuery, ServeRequest, StylePackEvent, StylePackRequest,
    SupplementalDataset, TileServer as RustTileServer, martin::MartinConfigRequest,
};
use pyo3::prelude::*;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub(crate) fn default_threads(threads: Option<usize>) -> usize {
    threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()))
}

fn progress(stage: &str, message: String, fraction: Option<f64>, overall: Option<f64>) -> Progress {
    Progress {
        stage: stage.to_string(),
        message,
        fraction,
        overall,
    }
}

/// Downloads the supplemental datasets into `directory`, as the command
/// line's `fetch-sources` does.
#[pyfunction]
#[pyo3(signature = (directory, *, datasets = None, mode = "verify".to_string(), progress = None, cancel = None))]
pub(crate) fn fetch_sources(
    py: Python<'_>,
    directory: PathBuf,
    datasets: Option<Vec<String>>,
    mode: String,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let setup = || -> Result<(Vec<SupplementalDataset>, FetchMode), CompileError> {
        let datasets = match datasets {
            None => SupplementalDataset::ALL.to_vec(),
            Some(ids) => {
                let mut chosen = Vec::new();
                for id in &ids {
                    let dataset = SupplementalDataset::from_id(id).ok_or_else(|| {
                        let known: Vec<_> =
                            SupplementalDataset::ALL.iter().map(|d| d.id()).collect();
                        invalid(format!(
                            "unknown supplemental dataset '{id}': it is one of {}",
                            known.join(", ")
                        ))
                    })?;
                    if !chosen.contains(&dataset) {
                        chosen.push(dataset);
                    }
                }
                chosen.sort_by_key(|dataset| {
                    SupplementalDataset::ALL.iter().position(|d| d == dataset)
                });
                chosen
            }
        };
        if datasets.is_empty() {
            return Err(invalid(
                "datasets is empty: leave it out to fetch all three",
            ));
        }
        let mode = match mode.as_str() {
            "verify" => FetchMode::Verify,
            "only_missing" => FetchMode::OnlyMissing,
            other => {
                return Err(invalid(format!(
                    "unknown mode '{other}': it is verify or only_missing"
                )));
            }
        };
        Ok((datasets, mode))
    };
    let (datasets, mode) = setup().map_err(|error| to_py_err(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    // `overall` weighs each dataset by its usual size, as the compile does.
    let total: u64 = datasets.iter().map(|d| d.approximate_bytes()).sum();
    let before = |dataset: SupplementalDataset| -> u64 {
        datasets
            .iter()
            .take_while(|d| **d != dataset)
            .map(|d| d.approximate_bytes())
            .sum()
    };
    let report = |dataset: SupplementalDataset, message: String, fraction: Option<f64>| {
        let done =
            before(dataset) as f64 + fraction.unwrap_or(0.0) * dataset.approximate_bytes() as f64;
        hooks.report(self::progress(
            "fetch_sources",
            message,
            fraction,
            Some((done / total.max(1) as f64).min(1.0)),
        ));
    };
    let result = py.detach(|| {
        osm_tile_compiler::fetch_sources(
            &directory,
            &datasets,
            mode,
            |event| match event {
                FetchEvent::Checking {
                    dataset,
                    bytes,
                    total,
                } => report(
                    dataset,
                    format!("Verifying {}", dataset.file_name()),
                    Some(bytes as f64 / total.max(1) as f64),
                ),
                FetchEvent::Downloading { dataset, url } => {
                    report(dataset, format!("Downloading {url}"), Some(0.0))
                }
                FetchEvent::Received {
                    dataset,
                    bytes,
                    total,
                } => report(
                    dataset,
                    format!("Downloading {}", dataset.file_name()),
                    Some(
                        (bytes as f64 / total.unwrap_or(dataset.approximate_bytes()).max(1) as f64)
                            .min(1.0),
                    ),
                ),
                FetchEvent::Ready {
                    dataset,
                    downloaded,
                    ..
                } => report(
                    dataset,
                    format!(
                        "{} {}",
                        dataset.file_name(),
                        if downloaded {
                            "downloaded"
                        } else {
                            "up to date"
                        }
                    ),
                    Some(1.0),
                ),
                _ => {}
            },
            || hooks.should_cancel(),
        )
    });
    let inputs = hooks.finish(py, result)?;
    to_python(
        py,
        &json!({
            "directory": directory,
            "datasets": datasets.iter().map(|d| d.id()).collect::<Vec<_>>(),
            "inputs": inputs,
        }),
    )
}

/// Downloads the Geofabrik extract that `area` names (an identifier such as
/// `malopolskie` or `us/georgia`, a name, or an ISO code) into `directory`,
/// keeping one already there.
#[pyfunction]
#[pyo3(signature = (directory, area, *, index_url = None, progress = None, cancel = None))]
pub(crate) fn fetch_extract(
    py: Python<'_>,
    directory: PathBuf,
    area: String,
    index_url: Option<String>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    if area.trim().is_empty() {
        return Err(to_py_err(py, &invalid("area is empty")));
    }
    let index_url = index_url.unwrap_or_else(|| GEOFABRIK_INDEX_URL.to_string());
    if !index_url.starts_with("https://") && !index_url.starts_with("http://") {
        return Err(to_py_err(
            py,
            &invalid(format!(
                "index_url must be an http(s) URL, got '{index_url}'"
            )),
        ));
    }
    let hooks = Hooks::new(progress, cancel)?;
    let report = |message: String, fraction: Option<f64>, overall: f64| {
        hooks.report(self::progress(
            "fetch_extract",
            message,
            fraction,
            Some(overall),
        ));
    };
    let mut found = Value::Null;
    let mut ready = (0, false);
    let result = py.detach(|| {
        osm_tile_compiler::fetch_extract_from(
            &index_url,
            &directory,
            &area,
            |event| match event {
                ExtractEvent::Resolving { url } => {
                    report(format!("Looking up '{area}' in {url}"), None, 0.0)
                }
                ExtractEvent::Found { extract } => {
                    found = json!({
                        "id": extract.id,
                        "name": extract.name,
                        "parent": extract.parent,
                        "iso_codes": extract.iso_codes,
                        "url": extract.url,
                    });
                    report(format!("Found {}", extract.id), None, 0.0)
                }
                ExtractEvent::Downloading { url } => {
                    report(format!("Downloading {url}"), Some(0.0), 0.0)
                }
                ExtractEvent::Received { bytes, total } => {
                    let fraction = total.map(|total| (bytes as f64 / total.max(1) as f64).min(1.0));
                    report(
                        format!("Downloaded {:.1} MB", bytes as f64 / 1e6),
                        fraction,
                        fraction.unwrap_or(0.0),
                    )
                }
                ExtractEvent::Ready {
                    bytes, downloaded, ..
                } => ready = (bytes, downloaded),
                _ => {}
            },
            || hooks.should_cancel(),
        )
    });
    let path = hooks.finish(py, result)?;
    to_python(
        py,
        &json!({
            "path": path,
            "bytes": ready.0,
            "downloaded": ready.1,
            "extract": found,
        }),
    )
}

/// Writes the search index of a PMTiles archive, by default beside it as
/// `<NAME>-search.idx`.
#[pyfunction]
#[pyo3(signature = (archive, output = None, *, threads = None, cancel = None))]
pub(crate) fn write_search_index(
    py: Python<'_>,
    archive: PathBuf,
    output: Option<PathBuf>,
    threads: Option<usize>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let output = output.unwrap_or_else(|| osm_tile_compiler::search_index_path(&archive));
    let threads = default_threads(threads);
    let hooks = Hooks::new(None, cancel)?;
    let result = py.detach(|| {
        osm_tile_compiler::write_search_index_cancellable(&archive, &output, threads, || {
            hooks.should_cancel()
        })
    });
    let report = hooks.finish(py, result)?;
    let mut value = serde_json::to_value(&report).unwrap_or(Value::Null);
    value["path"] = json!(output);
    to_python(py, &value)
}

/// A search index opened for queries: the `.idx` file, or a PMTiles archive
/// standing for the index beside it.
#[pyclass(frozen, module = "osm_tile_compiler")]
pub(crate) struct SearchIndex {
    index: RustSearchIndex,
    path: PathBuf,
}

#[pymethods]
impl SearchIndex {
    #[new]
    fn new(py: Python<'_>, path: PathBuf) -> PyResult<Self> {
        let index_path = if path.extension().is_some_and(|e| e == "pmtiles") {
            osm_tile_compiler::search_index_path(&path)
        } else {
            path.clone()
        };
        if index_path != path && !index_path.exists() {
            return Err(to_py_err(
                py,
                &invalid(format!(
                    "{} does not exist; write it with write_search_index({:?})",
                    index_path.display(),
                    path.display().to_string()
                )),
            ));
        }
        let index = py
            .detach(|| RustSearchIndex::open(&index_path))
            .map_err(|error| to_py_err(py, &error))?;
        Ok(Self {
            index,
            path: index_path,
        })
    }

    /// Looks `text` up: every word must match a word of a name or of the
    /// nearest settlement, the last one as a prefix unless the text ends in a
    /// space. Hits are dicts, best first.
    #[pyo3(signature = (text, *, near = None, within = None, layers = None, limit = 10))]
    fn search(
        &self,
        py: Python<'_>,
        text: String,
        near: Option<(f64, f64)>,
        within: Option<(f64, f64, f64, f64)>,
        layers: Option<Vec<String>>,
        limit: usize,
    ) -> PyResult<Py<PyAny>> {
        let mut query = SearchQuery::new(text);
        query.near = near.map(|(longitude, latitude)| [longitude, latitude]);
        query.within =
            within.map(|(west, south, east, north)| CompileBounds::new(north, south, east, west));
        query.layers = layers.unwrap_or_default();
        query.limit = limit;
        let hits = py
            .detach(|| self.index.search(&query))
            .map_err(|error| to_py_err(py, &error))?;
        to_python(py, &hits)
    }

    /// The index file.
    #[getter]
    fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// What the index says about itself and the archive it was built from.
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_python(py, self.index.metadata())
    }

    fn __len__(&self) -> usize {
        self.index.len() as usize
    }

    fn __repr__(&self) -> String {
        format!(
            "SearchIndex({:?}, records={})",
            self.path.display().to_string(),
            self.index.len()
        )
    }
}

/// Writes the building levels of an OpenMapTiles archive (its buildings as
/// boxes at zooms 11, 12 and 14), by default beside it as
/// `<NAME>-buildings.pmtiles`.
#[pyfunction]
#[pyo3(signature = (archive, output = None, *, threads = None, cancel = None))]
pub(crate) fn write_building_levels(
    py: Python<'_>,
    archive: PathBuf,
    output: Option<PathBuf>,
    threads: Option<usize>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let output = output.unwrap_or_else(|| osm_tile_compiler::building_levels_path(&archive));
    let threads = default_threads(threads);
    let hooks = Hooks::new(None, cancel)?;
    let result = py.detach(|| {
        osm_tile_compiler::write_building_levels_cancellable(&archive, &output, threads, || {
            hooks.should_cancel()
        })
    });
    let report = hooks.finish(py, result)?;
    let mut value = serde_json::to_value(&report).unwrap_or(Value::Null);
    value["path"] = json!(output);
    to_python(py, &value)
}

fn tile_format(id: &str) -> Result<osm_tile_compiler::TileFormat, CompileError> {
    osm_tile_compiler::TileFormat::from_id(id)
        .ok_or_else(|| invalid(format!("unknown tile_format '{id}': it is mvt or mlt")))
}

fn style_schema(id: &str) -> Result<osm_tile_compiler::StyleSchema, CompileError> {
    osm_tile_compiler::StyleSchema::from_id(id).ok_or_else(|| {
        invalid(format!(
            "unknown schema '{id}': it is openmaptiles or shortbread"
        ))
    })
}

/// The MapLibre style (OSM Bright, adapted to the compiler's layers) for the
/// archive at `archive_url`, as JSON text: what the command line's `style`
/// prints. A URL without a scheme gets `pmtiles://`. `schema` is the
/// archive's, by default a local archive's own, else `"openmaptiles"`.
#[pyfunction]
#[pyo3(signature = (
    archive_url, *, glyphs = None, sprite = None, sar = false,
    tile_format = "mvt".to_string(), schema = None,
))]
pub(crate) fn style(
    py: Python<'_>,
    archive_url: String,
    glyphs: Option<String>,
    sprite: Option<String>,
    sar: bool,
    tile_format: String,
    schema: Option<String>,
) -> PyResult<String> {
    let mut request = osm_tile_compiler::StyleRequest::new(archive_url);
    request.glyphs = glyphs;
    request.sprite = sprite;
    request.sar = sar;
    let report = (|| {
        request.tile_format = self::tile_format(&tile_format)?;
        request.schema = schema.as_deref().map(style_schema).transpose()?;
        osm_tile_compiler::run_style(&request, &mut |_, _, _| {}, &|| false)
    })()
    .map_err(|error| to_py_err(py, &error))?;
    Ok(report.style.unwrap_or_default())
}

/// Writes an offline style pack (style, glyphs, sprite) for the archive at
/// `archive_url` into `directory`, which must not exist yet. `schema` is the
/// archive's, by default `archive_file`'s own, else `"openmaptiles"`.
#[pyfunction]
#[pyo3(signature = (
    directory, archive_url, *, archive_file = None, languages = None, glyphs = None,
    sprite = None, base_url = None, sar = false, tile_format = "mvt".to_string(),
    schema = None, progress = None, cancel = None,
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_style_pack(
    py: Python<'_>,
    directory: PathBuf,
    archive_url: String,
    archive_file: Option<PathBuf>,
    languages: Option<Vec<String>>,
    glyphs: Option<String>,
    sprite: Option<String>,
    base_url: Option<String>,
    sar: bool,
    tile_format: String,
    schema: Option<String>,
    progress: Option<Bound<'_, PyAny>>,
    cancel: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let mut request = StylePackRequest::new(directory, archive_url);
    request.archive_file = archive_file;
    request.languages = languages;
    request.base_url = base_url;
    request.sar = sar;
    let setup = (|| {
        request.tile_format = self::tile_format(&tile_format)?;
        request.schema = schema.as_deref().map(style_schema).transpose()?;
        if let Some(glyphs) = glyphs {
            request.glyphs = glyphs;
        }
        if let Some(sprite) = sprite {
            request.sprite = sprite;
        }
        request.validate()
    })();
    setup.map_err(|error| to_py_err(py, &error))?;
    let hooks = Hooks::new(progress, cancel)?;
    let result = py.detach(|| {
        osm_tile_compiler::write_style_pack(
            &request,
            |event| match event {
                StylePackEvent::ReadingArchive => hooks.report(self::progress(
                    "style_pack",
                    "Reading the archive's labels".into(),
                    None,
                    Some(0.0),
                )),
                StylePackEvent::Fetched { done, total, .. } => {
                    let fraction = done as f64 / total.max(1) as f64;
                    hooks.report(self::progress(
                        "style_pack",
                        format!("Fetched {done} of {total} files"),
                        Some(fraction),
                        Some(fraction),
                    ))
                }
                _ => {}
            },
            || hooks.should_cancel(),
        )
    });
    let report = hooks.finish(py, result)?;
    to_python(py, &report)
}

/// Writes a Martin config serving `inputs` (archives, or directories Martin
/// watches) and a style per archive into `output`, which must not exist.
#[pyfunction]
#[pyo3(signature = (inputs, output, *, fonts = None, sprites = None))]
pub(crate) fn write_martin_config(
    py: Python<'_>,
    inputs: Vec<PathBuf>,
    output: PathBuf,
    fonts: Option<PathBuf>,
    sprites: Option<PathBuf>,
) -> PyResult<Py<PyAny>> {
    let mut request = MartinConfigRequest::new(inputs, output);
    request.fonts = fonts;
    request.sprites = sprites;
    let report = py
        .detach(|| osm_tile_compiler::martin::write_martin_config(&request))
        .map_err(|error| to_py_err(py, &error))?;
    to_python(py, &report)
}

/// A local tile server for previews and field use, as the command line's
/// `serve`: tiles, TileJSON, a MapLibre style and a map page per archive.
/// It listens from construction (port 0 picks a free port); `start` serves
/// on a background thread until `stop`, or the end of a `with` block.
#[pyclass(module = "osm_tile_compiler")]
pub(crate) struct TileServer {
    server: Mutex<Option<RustTileServer>>,
    address: std::net::SocketAddr,
    archives: Value,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<Result<(), CompileError>>>>,
}

#[pymethods]
impl TileServer {
    #[new]
    #[pyo3(signature = (archives, *, address = "127.0.0.1:0".to_string(), style_pack = None))]
    fn new(
        py: Python<'_>,
        archives: Vec<PathBuf>,
        address: String,
        style_pack: Option<PathBuf>,
    ) -> PyResult<Self> {
        let mut request = ServeRequest::new(archives, address);
        request.style_pack = style_pack;
        let server = py
            .detach(|| RustTileServer::bind(&request))
            .map_err(|error| to_py_err(py, &error))?;
        let address = server.local_addr();
        let host = match address.ip() {
            ip if ip.is_unspecified() => "127.0.0.1".to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
            ip => ip.to_string(),
        };
        let base = format!("http://{host}:{}", address.port());
        let archives = server
            .archives()
            .into_iter()
            .map(|archive| {
                let mut value = serde_json::to_value(&archive).unwrap_or(Value::Null);
                let name = &archive.name;
                value["tilejson"] = json!(format!("{base}/tiles/{name}.json"));
                value["style"] = json!(format!("{base}/styles/{name}.json"));
                value["map"] = json!(format!("{base}/maps/{name}"));
                value
            })
            .collect();
        Ok(Self {
            server: Mutex::new(Some(server)),
            address,
            archives: Value::Array(archives),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        })
    }

    /// The server's base URL, such as `http://127.0.0.1:8080`.
    #[getter]
    fn url(&self) -> String {
        let host = match self.address.ip() {
            ip if ip.is_unspecified() => "127.0.0.1".to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
            ip => ip.to_string(),
        };
        format!("http://{host}:{}", self.address.port())
    }

    /// The archives served, each with its `tilejson`, `style` and `map` URL.
    #[getter]
    fn archives(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_python(py, &self.archives)
    }

    /// Whether `start` was called and `stop` not yet.
    #[getter]
    fn running(&self) -> bool {
        self.thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    /// Starts serving on a background thread. A server starts once.
    fn start(&self, py: Python<'_>) -> PyResult<()> {
        let Some(server) = self.server.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return Err(to_py_err(
                py,
                &invalid("the server was already started; make a new TileServer"),
            ));
        };
        let stop = Arc::clone(&self.stop);
        let thread = std::thread::spawn(move || server.run(|| stop.load(Ordering::Relaxed)));
        *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread);
        Ok(())
    }

    /// Stops serving and waits for the server thread (about a tenth of a
    /// second); connections open then finish in the background.
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        self.stop.store(true, Ordering::Relaxed);
        // A server never started stops listening when it is dropped.
        self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread {
            let result = py.detach(|| thread.join()).unwrap_or_else(|_| {
                Err(CompileError::Failed {
                    stage: None,
                    message: "the server thread panicked".into(),
                })
            });
            result.map_err(|error| to_py_err(py, &error))?;
        }
        Ok(())
    }

    fn __enter__(slf: Bound<'_, Self>) -> PyResult<Bound<'_, Self>> {
        if !slf.borrow().running() {
            slf.borrow().start(slf.py())?;
        }
        Ok(slf)
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, pyo3::types::PyTuple>) -> PyResult<bool> {
        self.stop(py)?;
        Ok(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "TileServer({:?}, running={})",
            self.url(),
            if self.running() { "True" } else { "False" }
        )
    }
}

impl Drop for TileServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
