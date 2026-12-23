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
edits back to the extract, and ``pbf_info``, ``pbf_clip``, ``pbf_merge`` and
``changed_area`` work on PBFs. ``data_info`` reads a data file as a data
layer would; ``compile_data_layers`` and ``append_layers`` tile data layers
on their own or into an archive. ``kit`` writes one area as one signed
directory for offline use, and ``verify_kit`` checks it. ``run_job`` runs any
C ABI request.

``dem`` makes raster-dem elevation tiles (Terrarium or Terrain-RGB, in
PMTiles or MBTiles) from GeoTIFF or COG rasters, ``contours`` contour
lines from them as vector tiles, ``warp_raster`` warps
rasters to a Cloud Optimized GeoTIFF in another system (on the Web Mercator
tile grid with ``align="web-mercator"``), and ``reproject_points`` and
``point_to_tile`` transform coordinates.

Output derived from OpenStreetMap data is under the ODbL: credit
"© OpenStreetMap contributors".
"""

import os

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


def kit(
    input_pbf,
    directory,
    sources,
    temp_dir,
    *,
    name=None,
    dem=None,
    contours=True,
    blend=0.0,
    dem_attribution=None,
    sign_key=None,
    glyphs=None,
    sprite=None,
    base_url=None,
    sar=True,
    search_index=True,
    building_levels=False,
    extra_inputs=(),
    sources_policy="use_present",
    omit_sources=(),
    bounds=None,
    polygon=None,
    read="whole_extract",
    center=None,
    description=None,
    attribution=None,
    gzip_level=None,
    min_zoom=None,
    max_zoom=None,
    threads=None,
    layers=None,
    exclude_layers=None,
    languages=None,
    tile_format="mvt",
    data_layers=None,
    progress=None,
    cancel=None,
):
    """Writes one area as one directory for offline use.

    It holds the basemap with the ``sar`` layer, its search index, a style
    with its fonts and icons, and a manifest of every file's SHA-256, which
    ``sign_key`` (a file ``keygen`` wrote) signs. ``dem``, an elevation raster
    or a list of them as :func:`dem` takes them, adds hillshade and, unless
    ``contours`` is False, contour lines; ``"copernicus-glo30"`` stands for
    the Copernicus 30 m model over the area. ``base_url`` is the URL the kit
    will have where it is used; without it the style's URLs are relative.
    The other options are :func:`compile`'s, but the sources of
    ``data_layers`` must be files. ``directory`` must not exist.

    Returns the ``manifest`` as written, the kit's ``bytes``, ``signedBy``
    and the reports of its parts.
    """
    if layers is not None and exclude_layers is not None:
        raise InvalidRequest("layers and exclude_layers cannot be combined")
    area = {"polygon": polygon, "read": read}
    if bounds is not None:
        west, south, east, north = bounds
        area["bounds"] = {"west": west, "south": south, "east": east, "north": north}
    basemap = {
        "inputPbf": input_pbf,
        "extraInputs": list(extra_inputs),
        "sources": sources,
        "tempDir": temp_dir,
        "sourcesPolicy": sources_policy,
        "omitSources": list(SUPPLEMENTAL_DATASETS if list(omit_sources) == ["all"] else omit_sources),
        "area": area,
        "archive": {"description": description, "attribution": attribution, "gzipLevel": gzip_level},
        "zoom": {"min": min_zoom, "max": max_zoom},
        "threads": threads,
        "languages": None if languages is None else list(languages),
        "buildingLevels": building_levels,
        "sar": sar,
        "tileFormat": tile_format,
        "dataLayers": list(data_layers or ()),
    }
    if center is not None:
        longitude, latitude, zoom = center
        basemap["center"] = {"longitude": longitude, "latitude": latitude, "zoom": zoom}
    if layers is not None:
        basemap["layers"] = {"only": list(layers)}
    elif exclude_layers is not None:
        basemap["layers"] = {"except": list(exclude_layers)}
    request = {
        "directory": directory,
        "name": name,
        "basemap": basemap,
        "searchIndex": search_index,
        "glyphs": glyphs,
        "sprite": sprite,
        "baseUrl": base_url,
        "signKey": sign_key,
    }
    if dem is not None:
        one = isinstance(dem, (str, os.PathLike, dict))
        request["terrain"] = {
            "sources": [dem] if one else list(dem),
            "contours": contours,
            "blend": blend,
            "attribution": dem_attribution,
        }
    return run_job("kit", request, progress=progress, cancel=cancel)


def verify_kit(directory, *, trusted_keys=(), progress=None, cancel=None):
    """Checks a kit's signature and every file its manifest lists.

    With ``trusted_keys`` (64 hex digits or a ``.pub`` file each), one of them
    must have signed it. Returns the ``manifest``, ``bytes``, ``signedBy``,
    ``trusted`` and ``unlisted``, the files that are not part of the kit;
    raises :class:`Failed` when one is missing or changed.
    """
    request = {"directory": directory, "trustedKeys": list(trusted_keys)}
    return run_job("verify_kit", request, progress=progress, cancel=cancel)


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
    "kit",
    "osm_edits",
    "osm_layers",
    "osm_tag_census",
    "pbf_clip",
    "pbf_info",
    "pbf_merge",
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
    "verify_kit",
    "verify_schema",
    "verify_signature",
    "warp_raster",
    "write_archive_features",
    "write_building_levels",
    "write_martin_config",
    "write_search_index",
    "write_style_pack",
]
