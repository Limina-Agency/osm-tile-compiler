"""Compile OpenStreetMap extracts into vector tile basemaps, and cut, diff,
patch, sign and check the archives; read their features as Arrow tables;
work with OSM extracts (GIS layers, tag counts, clip, merge, edits); tile
your own data; make elevation tiles and reproject points and rasters.

Python bindings for the osm-tile-compiler Rust library. Every function
releases the GIL while it works. The long ones take ``progress``, a callable
called with a :class:`Progress` on the calling thread, and ``cancel``, a
:class:`CancelToken` or a callable returning True to stop; ``compile``,
``extract`` and ``update`` stop on Ctrl-C too. A stopped call raises
:class:`Cancelled` (or the KeyboardInterrupt) and leaves nothing at its
output. Reports are dicts, as the command line prints them with ``--json``.

``osm_layers`` writes the OSM objects that match tag filters as GeoPackage
layers, ``osm_tag_census`` counts tags, ``osm_edits`` applies GeoPackage
edits back to the extract, and ``pbf_info``, ``pbf_clip``, ``pbf_merge``,
``pbf_split`` and ``changed_area`` work on PBFs. ``data_info`` reads a data file as a data
layer would; ``compile_data_layers`` and ``append_layers`` tile data layers
on their own or into an archive. ``run_job`` runs any C ABI request.

``dem`` makes raster-dem elevation tiles (Terrarium or Terrain-RGB, in
PMTiles or MBTiles) from GeoTIFF or COG rasters, ``contours`` contour
lines from them as vector tiles, ``warp_raster`` warps
rasters to a Cloud Optimized GeoTIFF in another system (on the Web Mercator
tile grid with ``align="web-mercator"``), and ``reproject_points`` and
``point_to_tile`` transform coordinates.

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
    append_layers,
    apply,
    capabilities,
    changed_area,
    compile,
    compile_data_layers,
    contours,
    data_info,
    dem,
    diff,
    extract,
    fetch_extract,
    fetch_sources,
    inspect,
    keygen,
    osm_edits,
    osm_layers,
    osm_tag_census,
    pbf_clip,
    pbf_info,
    pbf_merge,
    pbf_split,
    point_to_tile,
    read_delta_manifest,
    read_features,
    run_job,
    schema_layers,
    sign,
    style,
    tile_size_grid,
    update,
    verify,
    verify_schema,
    verify_signature,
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
    "append_layers",
    "apply",
    "capabilities",
    "changed_area",
    "compile",
    "compile_data_layers",
    "contours",
    "data_info",
    "dem",
    "diff",
    "extract",
    "fetch_extract",
    "fetch_sources",
    "inspect",
    "keygen",
    "osm_edits",
    "osm_layers",
    "osm_tag_census",
    "pbf_clip",
    "pbf_info",
    "pbf_merge",
    "pbf_split",
    "point_to_tile",
    "read_delta_manifest",
    "read_features",
    "reproject_points",
    "run_job",
    "schema_layers",
    "sign",
    "style",
    "tile_size_grid",
    "update",
    "verify",
    "verify_schema",
    "verify_signature",
    "warp_raster",
    "write_archive_features",
    "write_building_levels",
    "write_martin_config",
    "write_search_index",
    "write_style_pack",
]
