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
