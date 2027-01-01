# Type stubs for the extension module; the docstrings are in __init__.py and
# the README.
from collections.abc import Callable, Mapping, Sequence
from os import PathLike
from typing import Any, Literal

_Path = str | PathLike[str]
#: (west, south, east, north), degrees.
_Bounds = tuple[float, float, float, float]
_Cancel = CancelToken | Callable[[], bool] | None
_Report = dict[str, Any]

__version__: str
OMT_SCHEMA_VERSION: str
LAYERS: list[str]
LANGUAGES: list[str]
SUPPLEMENTAL_DATASETS: list[str]
#: Compile stage ids, in order, with their typical weight in `overall`.
COMPILE_STAGES: dict[str, float]

class Error(Exception):
    kind: str
    stage: str | None

class Cancelled(Error): ...
class InvalidRequest(Error): ...
class DownloadError(Error): ...
class OutOfSpace(Error): ...
class Failed(Error): ...

class ArchiveInvalid(Error):
    report: _Report

class CancelToken:
    def __init__(self) -> None: ...
    def cancel(self) -> None: ...
    @property
    def cancelled(self) -> bool: ...

class Progress:
    @property
    def stage(self) -> str: ...
    @property
    def message(self) -> str: ...
    @property
    def fraction(self) -> float | None: ...
    @property
    def overall(self) -> float | None: ...

def compile(
    input_pbf: _Path,
    output: _Path,
    sources: _Path,
    temp_dir: _Path,
    *,
    extra_inputs: Sequence[_Path] = ...,
    format: Literal["pmtiles", "mbtiles"] | None = None,
    sources_policy: Literal["use_present", "fetch_missing", "fetch_and_verify"] = "use_present",
    omit_sources: Sequence[str] = ...,
    bounds: _Bounds | None = None,
    polygon: _Path | None = None,
    read: Literal["whole_extract", "near_area"] = "whole_extract",
    center: tuple[float, float, int] | None = None,
    name: str | None = None,
    description: str | None = None,
    attribution: str | None = None,
    gzip_level: int | None = None,
    min_zoom: int | None = None,
    max_zoom: int | None = None,
    threads: int | None = None,
    layers: Sequence[str] | None = None,
    exclude_layers: Sequence[str] | None = None,
    languages: Sequence[str] | None = None,
    building_levels: bool = False,
    search_index: bool = False,
    tile_format: Literal["mvt", "mlt"] = "mvt",
    sar: bool = False,
    sort_memory: int | None = None,
    schema: str | None = None,
    data_layers: Sequence[Mapping[str, Any]] | None = None,
    features: _Path | None = None,
    progress: Callable[[Progress], object] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def extract(
    source: _Path,
    output: _Path,
    *,
    bounds: _Bounds | None = None,
    polygon: _Path | None = None,
    min_zoom: int | None = None,
    max_zoom: int | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def update(
    input: _Path,
    output: _Path,
    *,
    change_files: Sequence[_Path] = ...,
    replication: str | None = None,
    until: int | None = None,
    max_diffs: int | None = None,
    clip: Literal["header", "none"] | _Bounds | None = None,
    threads: int | None = None,
    progress: Callable[[Progress], object] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def diff(base: _Path, target: _Path, output: _Path) -> _Report: ...
def apply(base: _Path, delta: _Path, output: _Path) -> _Report: ...
def read_delta_manifest(path: _Path) -> _Report: ...
def inspect(path: _Path) -> _Report: ...
def verify(path: _Path) -> _Report: ...
def fetch_sources(
    directory: _Path,
    *,
    datasets: Sequence[str] | None = None,
    mode: Literal["verify", "only_missing"] = "verify",
    progress: Callable[[Progress], object] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def fetch_extract(
    directory: _Path,
    area: str,
    *,
    index_url: str | None = None,
    progress: Callable[[Progress], object] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def write_search_index(
    archive: _Path,
    output: _Path | None = None,
    *,
    threads: int | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def write_building_levels(
    archive: _Path,
    output: _Path | None = None,
    *,
    threads: int | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def read_features(
    archive: _Path,
    *,
    zoom: int | None = None,
    layers: Sequence[str] | None = None,
    bounds: _Bounds | None = None,
    clip: bool = True,
    threads: int | None = None,
    cancel: _Cancel = None,
) -> Features: ...
def write_archive_features(
    archive: _Path,
    output: _Path,
    *,
    zoom: int | None = None,
    layers: Sequence[str] | None = None,
    bounds: _Bounds | None = None,
    clip: bool = True,
    threads: int | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def style(
    archive_url: str,
    *,
    glyphs: str | None = None,
    sprite: str | None = None,
    sar: bool = False,
    tile_format: Literal["mvt", "mlt"] = "mvt",
    schema: Literal["openmaptiles", "shortbread"] | None = None,
) -> str: ...
def write_style_pack(
    directory: _Path,
    archive_url: str,
    *,
    archive_file: _Path | None = None,
    languages: Sequence[str] | None = None,
    glyphs: str | None = None,
    sprite: str | None = None,
    base_url: str | None = None,
    sar: bool = False,
    tile_format: Literal["mvt", "mlt"] = "mvt",
    schema: Literal["openmaptiles", "shortbread"] | None = None,
    progress: Callable[[Progress], object] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def write_martin_config(
    inputs: Sequence[_Path],
    output: _Path,
    *,
    fonts: _Path | None = None,
    sprites: _Path | None = None,
) -> _Report: ...

class SearchIndex:
    def __init__(self, path: _Path) -> None: ...
    def search(
        self,
        text: str,
        *,
        near: tuple[float, float] | None = None,
        within: _Bounds | None = None,
        layers: Sequence[str] | None = None,
        limit: int = 10,
    ) -> list[dict[str, Any]]: ...
    @property
    def path(self) -> PathLike[str]: ...
    @property
    def metadata(self) -> dict[str, Any]: ...
    def __len__(self) -> int: ...

class TileServer:
    def __init__(
        self,
        archives: Sequence[_Path],
        *,
        address: str = "127.0.0.1:0",
        style_pack: _Path | None = None,
    ) -> None: ...
    @property
    def url(self) -> str: ...
    @property
    def archives(self) -> list[dict[str, Any]]: ...
    @property
    def running(self) -> bool: ...
    def start(self) -> None: ...
    def stop(self) -> None: ...
    def __enter__(self) -> TileServer: ...
    def __exit__(self, *args: object) -> bool: ...

class Features:
    @property
    def zoom(self) -> int: ...
    @property
    def tiles(self) -> int: ...
    @property
    def columns(self) -> list[str]: ...
    def __len__(self) -> int: ...
    def __arrow_c_stream__(self, requested_schema: object | None = None) -> object: ...
    def to_geopandas(self) -> Any: ...
    def to_pyarrow(self) -> Any: ...

def dem(
    sources: _Path | Sequence[_Path],
    output: _Path,
    *,
    encoding: Literal["terrarium", "mapbox"] = "terrarium",
    format: Literal["png", "webp"] = "png",
    precision: Literal["auto", "full"] | float | None = None,
    archive: Literal["pmtiles", "mbtiles"] | None = None,
    tile_size: Literal[256, 512] = 512,
    min_zoom: int = 0,
    max_zoom: int | None = None,
    bounds: _Bounds | None = None,
    resampling: Literal["nearest", "bilinear", "cubic"] = "bilinear",
    nodata_height: float = 0.0,
    band: int = 1,
    source_crs: str | None = None,
    source_nodata: float | None = None,
    cache_mib: int = 1024,
    threads: int | None = None,
    name: str | None = None,
    description: str | None = None,
    attribution: str | None = None,
    progress: Callable[[Progress], None] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def contours(
    sources: _Path | Sequence[_Path],
    output: _Path,
    *,
    interval: Literal["auto"] | float | tuple[float, float] | str | None = None,
    min_zoom: int = 9,
    max_zoom: int = 14,
    layer: str = "contour",
    simplify: float = 0.5,
    archive: Literal["pmtiles", "mbtiles"] | None = None,
    bounds: _Bounds | None = None,
    resampling: Literal["nearest", "bilinear", "cubic"] = "bilinear",
    band: int = 1,
    source_crs: str | None = None,
    source_nodata: float | None = None,
    cache_mib: int = 1024,
    threads: int | None = None,
    name: str | None = None,
    attribution: str | None = None,
    progress: Callable[[Progress], None] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def warp_raster(
    sources: _Path | Sequence[_Path],
    output: _Path,
    *,
    to: str = "EPSG:3857",
    align: Literal["pixels", "web-mercator"] = "pixels",
    zoom: int | None = None,
    resolution: float | None = None,
    bounds: _Bounds | None = None,
    resampling: Literal["nearest", "bilinear", "cubic"] = "bilinear",
    block_size: Literal[256, 512] = 256,
    overviews: bool = True,
    band: int = 1,
    source_crs: str | None = None,
    source_nodata: float | None = None,
    cache_mib: int = 1024,
    threads: int | None = None,
    progress: Callable[[Progress], None] | None = None,
    cancel: _Cancel = None,
) -> _Report: ...
def point_to_tile(x: float, y: float, zoom: int, crs: str = "EPSG:4326") -> tuple[int, int, int] | None: ...
def _reproject_xy(xy: bytes, from_crs: str, to_crs: str) -> bytes: ...

# The OSM and PBF tools, data-only archives and the rest of the job kinds.
_ProgressCallback = Callable[[Progress], object] | None
_DataLayers = Sequence[Mapping[str, Any]]
_Geometry = Literal["point", "line", "polygon"]

def osm_layers(
    input: _Path,
    output: _Path,
    *,
    filters: Sequence[str] = ...,
    bounds: _Bounds | None = None,
    polygon: _Path | None = None,
    geometry: Sequence[_Geometry] | None = None,
    routes: Sequence[str] = ...,
    tags: Sequence[str] = ...,
    all_tags: bool | None = None,
    threads: int | None = None,
    temp_dir: _Path | None = None,
    overwrite: bool = False,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def osm_tag_census(
    input: _Path,
    *,
    bounds: _Bounds | None = None,
    polygon: _Path | None = None,
    key: str | None = None,
    top: int | None = None,
    threads: int | None = None,
    temp_dir: _Path | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def pbf_info(input: _Path) -> _Report: ...
def pbf_merge(
    inputs: Sequence[_Path],
    output: _Path,
    *,
    overwrite: bool = False,
    threads: int | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def pbf_clip(
    input: _Path,
    output: _Path,
    *,
    bounds: _Bounds | None = None,
    polygon: _Path | None = None,
    filters: Sequence[str] = ...,
    references: Literal["none", "way-nodes", "multipolygons"] = "way-nodes",
    overwrite: bool = False,
    threads: int | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def pbf_split(
    input: _Path,
    output: _Path,
    *,
    parts: int | None = None,
    threads: int | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def changed_area(
    input: _Path,
    output: _Path,
    *,
    changes: Sequence[_Path] = ...,
    replication: str | None = None,
    until: int | None = None,
    max_diffs: int | None = None,
    bounds: _Bounds | None = None,
    clip: bool = True,
    tiles: _Path | None = None,
    zoom: int | None = None,
    min_zoom: int | None = None,
    overwrite: bool = False,
    threads: int | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def compile_data_layers(
    data_layers: _DataLayers,
    output: _Path,
    *,
    tile_format: Literal["mvt", "mlt"] = "mvt",
    min_zoom: int | None = None,
    max_zoom: int | None = None,
    bounds: _Bounds | None = None,
    name: str | None = None,
    description: str | None = None,
    attribution: str | None = None,
    temp_dir: _Path | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def append_layers(
    archive: _Path,
    data_layers: _DataLayers,
    output: _Path,
    *,
    min_zoom: int | None = None,
    max_zoom: int | None = None,
    temp_dir: _Path | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def tile_size_grid(
    archive: _Path,
    output: _Path,
    *,
    zooms: Sequence[int] = ...,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def osm_edits(
    extract: _Path,
    edits: Sequence[_Path],
    output: _Path | None = None,
    *,
    change_output: _Path | None = None,
    upload_change_output: _Path | None = None,
    dry_run: bool = False,
    threads: int | None = None,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
def data_info(source: _Path | Mapping[str, Any] | Any, *, temp_dir: _Path | None = None) -> _Report: ...
def schema_layers(schema: str = "openmaptiles") -> list[str]: ...
def verify_schema(schema: str) -> _Report: ...
def capabilities() -> _Report: ...
def keygen(path: _Path) -> str: ...
def sign(file: _Path, key: _Path) -> _Report: ...
def verify_signature(
    file: _Path,
    *,
    trusted_keys: Sequence[str] = ...,
    signature: _Path | None = None,
) -> _Report: ...
def run_job(
    kind: str,
    request: Mapping[str, Any] | None = None,
    *,
    progress: _ProgressCallback = None,
    cancel: _Cancel = None,
) -> _Report: ...
