"""Compile OpenStreetMap extracts into OpenMapTiles basemaps, and cut, diff,
patch and check the archives; make elevation tiles and reproject points and
rasters.

Python bindings for the osm-tile-compiler Rust library. Every function
releases the GIL while it works. ``compile`` and ``update`` take a
``progress`` callable, called with a :class:`Progress` on the calling thread;
``compile``, ``extract`` and ``update`` take ``cancel``, a
:class:`CancelToken` or a callable returning True to stop, and stop on Ctrl-C
too. A stopped call raises :class:`Cancelled` (or the KeyboardInterrupt) and
leaves nothing at its output.

``dem`` makes raster-dem elevation tiles (Terrarium or Terrain-RGB, in
PMTiles or MBTiles) from GeoTIFF or COG rasters, ``contours`` contour
lines from them as vector tiles, ``warp_raster`` warps
rasters to a Cloud Optimized GeoTIFF in another system (on the Web Mercator
tile grid with ``align="web-mercator"``), and ``reproject_points`` and
``point_to_tile`` transform coordinates; both take progress and cancel.

Output derived from OpenStreetMap data is under the ODbL: credit
"© OpenStreetMap contributors".
"""

from ._native import (
    COMPILE_STAGES,
    LANGUAGES,
    LAYERS,
    OMT_SCHEMA_VERSION,
    SUPPLEMENTAL_DATASETS,
    ArchiveInvalid,
    CancelToken,
    Cancelled,
    DownloadError,
    Error,
    Failed,
    Features,
    InvalidRequest,
    OutOfSpace,
    Progress,
    SearchIndex,
    TileServer,
    __version__,
    _reproject_xy,
    apply,
    compile,
    contours,
    dem,
    diff,
    extract,
    fetch_extract,
    fetch_sources,
    inspect,
    point_to_tile,
    read_delta_manifest,
    read_features,
    style,
    update,
    verify,
    warp_raster,
    write_archive_features,
    write_building_levels,
    write_martin_config,
    write_search_index,
    write_style_pack,
)


def reproject_points(x, y, from_crs, to_crs):
    """Transforms points from one coordinate system to another.

    ``x`` and ``y`` are numbers, sequences of numbers or numpy arrays (of
    any shape that broadcasts); the result is the same kind: a pair of
    floats, of lists or of float64 arrays. Systems are ``"EPSG:<code>"``, a
    PROJ string or WKT. A point that does not transform becomes NaN, NaN.
    Long inputs are transformed in parallel, without the GIL.
    """
    import struct

    numpy = _numpy_if(x, y)
    if numpy is not None:
        xs = numpy.asarray(x, dtype="<f8")
        ys = numpy.asarray(y, dtype="<f8")
        shape = numpy.broadcast_shapes(xs.shape, ys.shape)
        xy = numpy.empty(shape + (2,), dtype="<f8")
        xy[..., 0] = xs
        xy[..., 1] = ys
        out = numpy.frombuffer(_reproject_xy(xy.tobytes(), from_crs, to_crs), dtype="<f8")
        out = out.reshape(shape + (2,))
        return out[..., 0].copy(), out[..., 1].copy()
    scalar = isinstance(x, (int, float)) and isinstance(y, (int, float))
    xs = [float(x)] if scalar else [float(v) for v in x]
    ys = [float(y)] if scalar else [float(v) for v in y]
    if len(xs) != len(ys):
        raise ValueError(f"x and y differ in length: {len(xs)} and {len(ys)}")
    packed = struct.pack(f"<{2 * len(xs)}d", *(v for pair in zip(xs, ys) for v in pair))
    values = struct.unpack(f"<{2 * len(xs)}d", _reproject_xy(packed, from_crs, to_crs))
    out_x, out_y = list(values[0::2]), list(values[1::2])
    if scalar:
        return out_x[0], out_y[0]
    return out_x, out_y


def _numpy_if(*values):
    """numpy, when any of the values is a numpy array."""
    for value in values:
        if type(value).__module__ == "numpy":
            import numpy

            return numpy
    return None


__all__ = [
    "COMPILE_STAGES",
    "LANGUAGES",
    "LAYERS",
    "OMT_SCHEMA_VERSION",
    "SUPPLEMENTAL_DATASETS",
    "ArchiveInvalid",
    "CancelToken",
    "Cancelled",
    "DownloadError",
    "Error",
    "Failed",
    "Features",
    "InvalidRequest",
    "OutOfSpace",
    "Progress",
    "SearchIndex",
    "TileServer",
    "__version__",
    "apply",
    "compile",
    "contours",
    "dem",
    "diff",
    "extract",
    "fetch_extract",
    "fetch_sources",
    "inspect",
    "point_to_tile",
    "read_delta_manifest",
    "read_features",
    "reproject_points",
    "style",
    "update",
    "verify",
    "warp_raster",
    "write_archive_features",
    "write_building_levels",
    "write_martin_config",
    "write_search_index",
    "write_style_pack",
]
