# SPDX-License-Identifier: GPL-2.0-or-later
"""Job kinds, their requests, and how a compiler without the job envelope
runs them as plain commands.

Every request here has the shape the job envelope carries (camelCase keys,
boxes as ``{"west", "south", "east", "north"}``, as the C ABI documents).
The requests of the kinds added after 0.6 follow the command line options
of their commands one to one; this module is the one place to adjust when
a request field is renamed.

Plain Python, no QGIS imports.
"""

import json
import os
import re

from .errors import UnsupportedKind

#: Every job kind the plugin knows, with a short description.
KINDS = {
    "compile_basemap": "Compile an OSM extract into a vector basemap",
    "fetch_sources": "Download the supplemental datasets",
    "fetch_extract": "Download a Geofabrik extract",
    "write_style_pack": "Write an offline style pack",
    "extract": "Cut an area out of a PMTiles archive",
    "update": "Apply OSM changes to an extract",
    "diff": "Write a delta between two archives",
    "apply": "Apply a delta",
    "inspect": "Describe an archive",
    "verify": "Check an archive",
    "verify_delta": "Check a delta's signatures",
    "capabilities": "What the compiler offers",
    "osm_layers": "Extract OSM layers to a GeoPackage",
    "osm_tag_census": "Count OSM tags",
    "pbf_info": "Describe an OSM extract",
    "pbf_merge": "Merge OSM extracts",
    "pbf_clip": "Clip an OSM extract",
    "changed_area": "Where OSM changes reach",
    "compile_data_layers": "Vector tiles from data layers",
    "style": "A style for an archive",
    "tile_size_grid": "Tile sizes as a grid",
    "osm_edits": "Apply edited OSM layers to an extract",
    "append_layers": "Add data layers to an archive",
    "dem": "Elevation rasters to terrain tiles",
    "contours": "Contour lines from elevation rasters",
    "raster_mosaic": "Merge elevation rasters into one",
}

#: Supplemental dataset ids and the file each is kept in under the sources
#: directory (what ``fetch-sources`` writes).
DATASETS = {
    "water_polygons": "water-polygons-split-3857.zip",
    "natural_earth": "natural_earth_vector.sqlite.zip",
    "lake_centerlines": "lake_centerline.shp.zip",
}

#: What a compiler without ``capabilities`` (0.6 and older) runs, each as
#: its command.
LEGACY_KINDS = (
    "compile_basemap",
    "fetch_sources",
    "write_style_pack",
    "extract",
    "update",
    "diff",
    "apply",
    "inspect",
    "verify",
)


# --------------------------------------------------------------------------
# Small helpers


def bounds(west, south, east, north):
    """A box in degrees, as requests take it."""
    return {"west": float(west), "south": float(south), "east": float(east), "north": float(north)}


def split_list(text):
    """``"a, b;c"`` as ``["a", "b", "c"]``; None for blank text."""
    if text is None:
        return None
    if isinstance(text, (list, tuple)):
        return [str(item).strip() for item in text if str(item).strip()]
    items = [item.strip() for item in re.split(r"[,;\n]", str(text))]
    items = [item for item in items if item]
    return items or None


def split_filters(text):
    """Tag filters, one per line (or separated by ``;``): each line is one
    ``--filter``, an AND of comma-separated terms; the lines are OR'ed."""
    if text is None:
        return None
    if isinstance(text, (list, tuple)):
        lines = list(text)
    else:
        lines = re.split(r"[;\n]", str(text))
    lines = [line.strip() for line in lines if line and line.strip()]
    return lines or None


def missing_datasets(sources_dir):
    """The dataset ids whose file is not in ``sources_dir``."""
    return [
        dataset
        for dataset, file_name in DATASETS.items()
        if not sources_dir or not os.path.isfile(os.path.join(sources_dir, file_name))
    ]


def tile_layer_name(text):
    """A layer name the archive accepts: lowercase letters, digits and
    underscores, starting with a letter."""
    name = re.sub(r"[^a-z0-9_]+", "_", str(text).strip().lower()).strip("_")
    if not name or not name[0].isalpha():
        name = "layer_" + name
    return name


def parse_layer_zooms(text):
    """Per-layer zooms, ``"stations=12-14; parcels=13"`` (a single zoom is
    the lowest), as ``{"stations": (12, 14), "parcels": (13, None)}``."""
    zooms = {}
    if not text:
        return zooms
    for item in re.split(r"[;,\n]", str(text)):
        item = item.strip()
        if not item:
            continue
        name, separator, value = item.partition("=")
        if not separator:
            raise ValueError(f"layer zooms want NAME=MIN-MAX, got '{item}'")
        match = re.fullmatch(r"\s*(\d{1,2})?\s*(?:-\s*(\d{1,2})?)?\s*", value)
        if not match or (match.group(1) is None and match.group(2) is None):
            raise ValueError(f"layer zooms want NAME=MIN-MAX, got '{item}'")
        low = int(match.group(1)) if match.group(1) is not None else None
        high = int(match.group(2)) if match.group(2) is not None else None
        for zoom in (low, high):
            if zoom is not None and not 0 <= zoom <= 16:
                raise ValueError(f"zooms are 0 to 16, got '{item}'")
        if low is not None and high is not None and low > high:
            raise ValueError(f"the lowest zoom comes first, got '{item}'")
        zooms[name.strip()] = (low, high)
    return zooms


def assign_tile_layers(names, zooms_text=None, default_min=None, default_max=None):
    """The tile layer name and zooms each of ``names`` (project layer names,
    in order) gets: ``[(tile_layer, min_zoom, max_zoom)]``. Names are made
    unique with ``_2``; ``zooms_text`` is ``parse_layer_zooms``'s text, keyed
    by the project layer's name or its tile layer name. Raises ValueError
    for zooms it cannot read."""
    zooms = parse_layer_zooms(zooms_text)
    assigned, used = [], set()
    for name in names:
        tile = tile_layer_name(name)
        while tile in used:
            tile += "_2"
        used.add(tile)
        low, high = zooms.get(name, zooms.get(tile, (default_min, default_max)))
        assigned.append((tile, low, high))
    return assigned


# --------------------------------------------------------------------------
# Requests


def data_layer(layer, path, table=None, crs=None, min_zoom=None, max_zoom=None, attributes=None):
    """One entry of ``dataLayers`` (the form ``docs/data-layers.md`` gives)."""
    source = {"path": str(path)}
    if table:
        source["table"] = table
    if crs:
        source["crs"] = crs
    entry = {"layer": tile_layer_name(layer), "source": source}
    if min_zoom is not None:
        entry["min_zoom"] = int(min_zoom)
    if max_zoom is not None:
        entry["max_zoom"] = int(max_zoom)
    if attributes:
        entry["attributes"] = list(attributes)
    return entry


def compile_request(
    input_pbf,
    output,
    sources,
    temp_dir,
    extra_inputs=None,
    output_format=None,
    tile_format=None,
    sources_policy=None,
    omit_sources=None,
    area_bounds=None,
    polygon=None,
    area_only=False,
    min_zoom=None,
    max_zoom=None,
    layers=None,
    exclude_layers=None,
    languages=None,
    schema=None,
    sar=False,
    building_levels=False,
    search_index=False,
    threads=None,
    data_layers=None,
    name=None,
    resume=False,
):
    """A ``compile_basemap`` request."""
    request = {
        "inputPbf": str(input_pbf) if input_pbf else None,
        "output": str(output),
        "sources": str(sources),
        "tempDir": str(temp_dir),
    }
    if extra_inputs:
        request["extraInputs"] = [str(path) for path in extra_inputs]
    if output_format is None:
        output_format = "mbtiles" if str(output).lower().endswith(".mbtiles") else "pmtiles"
    request["format"] = output_format
    if tile_format and tile_format != "mvt":
        request["tileFormat"] = tile_format
    if sources_policy:
        request["sourcesPolicy"] = sources_policy
    if omit_sources:
        request["omitSources"] = list(omit_sources)
    area = {}
    if area_bounds:
        area["bounds"] = dict(area_bounds)
    if polygon:
        area["polygon"] = str(polygon)
    if area_only and area:
        area["read"] = "near_area"
    if area:
        request["area"] = area
    if min_zoom is not None or max_zoom is not None:
        request["zoom"] = {
            key: int(value) for key, value in (("min", min_zoom), ("max", max_zoom)) if value is not None
        }
    if layers:
        request["layers"] = {"only": list(layers)}
    elif exclude_layers:
        request["layers"] = {"except": list(exclude_layers)}
    if languages is not None:
        request["languages"] = list(languages)
    if schema and schema != "openmaptiles":
        request["schema"] = schema
    if sar:
        request["sar"] = True
    if building_levels:
        request["buildingLevels"] = True
    if search_index:
        request["searchIndex"] = True
    if threads:
        request["threads"] = int(threads)
    if data_layers:
        request["dataLayers"] = list(data_layers)
    if name:
        request["archive"] = {"name": name}
    if resume:
        request["resume"] = True
    return request


#: ``osm_layers``'s geometry layers, by the name the plugin shows.
OSM_GEOMETRIES = {"points": "point", "lines": "line", "polygons": "polygon"}


def osm_layers_request(
    input_pbf, output, geometry=None, filters=None, area_bounds=None, polygon=None, tags=None, routes=None
):
    """``osm_layers``: OSM features as points, lines and polygons (and route
    relations) in a GeoPackage or GeoJSON file, as ``osm-layers`` writes
    them. ``geometry`` takes ``point``, ``line``, ``polygon`` (or their
    plurals); ``tags`` are the keys written as columns of their own. A
    polygon replaces the box: the request takes one of them."""
    if geometry:
        geometry = [OSM_GEOMETRIES.get(item.lower(), item.lower()) for item in geometry]
    return {
        "input": str(input_pbf),
        "output": str(output),
        "filters": list(filters) if filters else None,
        "bounds": None if polygon else area_bounds,
        "polygon": str(polygon) if polygon else None,
        "geometry": geometry or None,
        "routes": list(routes) if routes else None,
        "tags": list(tags) if tags else None,
    }


def osm_tag_census_request(input_pbf, key=None, area_bounds=None, polygon=None, top=None):
    """``osm_tag_census``: how often each key, and its commonest values,
    occur; with ``key``, that key's every value."""
    return {
        "input": str(input_pbf),
        "key": key or None,
        "bounds": None if polygon else area_bounds,
        "polygon": str(polygon) if polygon else None,
        "top": int(top) if top else None,
    }


def pbf_info_request(input_pbf):
    return {"input": str(input_pbf)}


def pbf_merge_request(inputs, output):
    return {"inputs": [str(path) for path in inputs], "output": str(output)}


def pbf_clip_request(input_pbf, output, area_bounds=None, polygon=None, filters=None):
    """``pbf_clip``. Its box is the C ABI's ``{north, south, east, west}``."""
    return {
        "input": str(input_pbf),
        "output": str(output),
        "bounds": None if polygon else area_bounds,
        "polygon": str(polygon) if polygon else None,
        "filters": list(filters) if filters else None,
    }


def changed_area_request(input_pbf, changes, output, tiles=None, zoom=None, min_zoom=None):
    """``changed_area``: GeoJSON boxes, and with ``tiles`` the z/x/y list
    from ``min_zoom`` (default ``zoom``) to ``zoom`` (default 14)."""
    return {
        "input": str(input_pbf),
        "changes": [str(path) for path in changes],
        "output": str(output),
        "tiles": str(tiles) if tiles else None,
        "zoom": int(zoom) if tiles and zoom is not None else None,
        "minZoom": int(min_zoom) if tiles and min_zoom is not None else None,
    }


def compile_data_layers_request(
    data_layers, output, min_zoom=None, max_zoom=None, tile_format=None, area_bounds=None, name=None
):
    """``compile_data_layers``: vector tiles of data layers alone."""
    return {
        "dataLayers": list(data_layers),
        "output": str(output),
        "tileFormat": tile_format if tile_format and tile_format != "mvt" else None,
        "minZoom": int(min_zoom) if min_zoom is not None else None,
        "maxZoom": int(max_zoom) if max_zoom is not None else None,
        "bounds": area_bounds,
        "name": name or None,
    }


def tile_size_grid_request(archive, output, zoom=None):
    """``tile_size_grid``: one GeoJSON polygon per tile, of every zoom or of ``zoom``."""
    return {"archive": str(archive), "output": str(output), "zooms": [int(zoom)] if zoom is not None else None}


def update_request(
    input_pbf,
    output,
    change_files=None,
    replication=None,
    until=None,
    max_diffs=None,
    area_bounds=None,
    no_clip=False,
    threads=None,
):
    return {
        "input": str(input_pbf),
        "output": str(output),
        "changeFiles": [str(path) for path in change_files] if change_files else None,
        "replication": replication or None,
        "until": until,
        "maxDiffs": max_diffs,
        "bounds": area_bounds,
        "noClip": True if no_clip else None,
        "threads": int(threads) if threads else None,
    }


def extract_request(source, output, area_bounds=None, polygon=None, min_zoom=None, max_zoom=None):
    request = {"source": str(source), "output": str(output), "bounds": area_bounds}
    if polygon:
        request["polygon"] = str(polygon)
    if min_zoom is not None or max_zoom is not None:
        request["zoom"] = {
            key: int(value) for key, value in (("min", min_zoom), ("max", max_zoom)) if value is not None
        }
    return request


def style_pack_request(directory, archive_url, archive_file=None, languages=None, sar=False, tile_format=None):
    return {
        "directory": str(directory),
        "archiveUrl": archive_url,
        "archiveFile": str(archive_file) if archive_file else None,
        "languages": list(languages) if languages else None,
        "sar": True if sar else None,
        "tileFormat": tile_format if tile_format and tile_format != "mvt" else None,
    }


# --------------------------------------------------------------------------
# Team packages and terrain (field teams)


def osm_edits_request(extract, edits, output, change_output=None, upload_change_output=None, dry_run=False):
    """``osm_edits``: the edits in GeoPackages written by ``osm_layers``
    applied to the extract they came from, written as a new extract (with
    the ``field:*`` tags), and optionally as change files: ``changeOutput``
    with everything, ``uploadChangeOutput`` without the ``field:*`` tags."""
    return {
        "extract": str(extract),
        "edits": [str(path) for path in edits],
        "output": str(output),
        "changeOutput": str(change_output) if change_output else None,
        "uploadChangeOutput": str(upload_change_output) if upload_change_output else None,
        "dryRun": True if dry_run else None,
    }


def append_layers_request(archive, data_layers, output, min_zoom=None, max_zoom=None):
    """``append_layers``: an archive's tiles with data layers added, written
    to ``output`` (``append-layers ARCHIVE --data ... --output``)."""
    return {
        "archive": str(archive),
        "dataLayers": list(data_layers),
        "output": str(output),
        "minZoom": int(min_zoom) if min_zoom is not None else None,
        "maxZoom": int(max_zoom) if max_zoom is not None else None,
    }


#: Vertical datums a DEM source may be in: heights above the geoid (sea
#: level, what most national DEMs give) or above the WGS84 ellipsoid (GNSS,
#: some lidar and satellite DEMs), which the compiler moves to the geoid.
VERTICAL_DATUMS = ("orthometric", "ellipsoidal")
_DATUM_ALIASES = {
    "": None,
    "orthometric": "orthometric",
    "geoid": "orthometric",
    "msl": "orthometric",
    "sea": "orthometric",
    "ellipsoidal": "ellipsoidal",
    "ellipsoid": "ellipsoidal",
    "wgs84": "ellipsoidal",
    "gnss": "ellipsoidal",
}


def vertical_datum(text):
    """``orthometric``, ``ellipsoidal`` or None (the default) for a word the
    user typed; raises ValueError for anything else."""
    key = str(text or "").strip().lower()
    if key not in _DATUM_ALIASES:
        raise ValueError(f"vertical datum is orthometric or ellipsoidal, got '{text}'")
    return _DATUM_ALIASES[key]


def raster_source(path, vertical_datum=None, vertical_offset=None):
    """One entry of a raster job's ``sources`` list (``dem``, ``contours``,
    ``raster_mosaic``): ``{"path", "verticalDatum"?, "verticalOffset"?}``.
    The list is in priority order: where sources overlap, the first wins.
    The compiler names ellipsoidal heights ``ellipsoid`` and leaves geoid
    (orthometric) heights as the default."""
    return {
        "path": str(path),
        "verticalDatum": "ellipsoid" if vertical_datum == "ellipsoidal" else None,
        "verticalOffset": float(vertical_offset) if vertical_offset else None,
    }


def raster_sources(paths, datums=None, ellipsoidal=False):
    """``sources`` for ``paths`` in priority order; ``datums`` gives one
    vertical datum per path (blank for the default), ``ellipsoidal`` the
    default for all."""
    datums = list(datums or [])
    if len(datums) > len(paths):
        raise ValueError(f"{len(datums)} vertical datums for {len(paths)} sources")
    default = "ellipsoidal" if ellipsoidal else None
    sources = []
    for index, path in enumerate(paths):
        datum = vertical_datum(datums[index]) if index < len(datums) else None
        sources.append(raster_source(path, datum or default))
    return sources


def _blend(blend_width):
    return float(blend_width) if blend_width else None


def dem_request(
    sources,
    output,
    encoding="terrarium",
    image_format=None,
    tile_size=None,
    min_zoom=None,
    max_zoom=None,
    area_bounds=None,
    blend_width=None,
    resampling=None,
    nodata_height=None,
    precision=None,
    name=None,
    attribution=None,
):
    """``dem``: raster-dem tiles (Terrarium or Mapbox Terrain-RGB) from
    elevation rasters, as the ``dem`` command makes them. ``sources`` from
    ``raster_sources``; ``blend`` (metres) feathers the seams where a
    source of higher priority ends over one of lower priority."""
    return {
        "sources": list(sources),
        "output": str(output),
        "encoding": encoding if encoding and encoding != "terrarium" else None,
        "format": image_format if image_format and image_format != "png" else None,
        "tileSize": int(tile_size) if tile_size and int(tile_size) != 512 else None,
        "minZoom": int(min_zoom) if min_zoom is not None else None,
        "maxZoom": int(max_zoom) if max_zoom is not None else None,
        "bounds": area_bounds,
        "blend": _blend(blend_width),
        "resampling": resampling or None,
        "nodataHeight": float(nodata_height) if nodata_height is not None else None,
        "precision": precision if precision not in (None, "", "auto") else None,
        "name": name or None,
        "attribution": attribution or None,
    }


def contours_request(
    sources,
    output,
    interval=None,
    min_zoom=None,
    max_zoom=None,
    layer=None,
    simplify=None,
    area_bounds=None,
    blend_width=None,
    name=None,
    attribution=None,
):
    """``contours``: contour lines (``ele`` in metres, ``level`` 1 on major
    lines) traced from elevation rasters into a vector tile archive.
    ``interval`` is ``auto``, a minor interval in metres or ``MINOR:MAJOR``."""
    interval = str(interval).strip() if interval not in (None, "") else None
    return {
        "sources": list(sources),
        "output": str(output),
        "interval": interval if interval and interval != "auto" else None,
        "minZoom": int(min_zoom) if min_zoom is not None else None,
        "maxZoom": int(max_zoom) if max_zoom is not None else None,
        "layer": layer if layer and layer != "contour" else None,
        "simplify": float(simplify) if simplify is not None else None,
        "bounds": area_bounds,
        "blend": _blend(blend_width),
        "name": name or None,
        "attribution": attribution or None,
    }


def raster_mosaic_request(
    sources, output, crs=None, resolution=None, area_bounds=None, blend_width=None, resampling=None
):
    """``raster_mosaic``: elevation rasters merged into one Cloud Optimized
    GeoTIFF (float32, NaN where none has data), first source winning where
    they overlap (``reproject RASTERS... --output merged.tif``)."""
    return {
        "sources": list(sources),
        "output": str(output),
        "to": crs or None,
        "resolution": float(resolution) if resolution else None,
        "bounds": area_bounds,
        "blend": _blend(blend_width),
        "resampling": resampling or None,
    }


def relief(dem_url=None, encoding="terrarium", tile_size=512, terrain=False, contours_url=None, contour_layer=None):
    """``style``'s ``relief``: hillshade (and 3D terrain) from a raster-dem
    archive and contour lines from a contour archive; None when neither."""
    if not dem_url and not contours_url:
        return None
    return {
        "demUrl": dem_url or None,
        "encoding": encoding or "terrarium",
        "tileSize": int(tile_size or 512),
        "terrain": bool(terrain),
        "contoursUrl": contours_url or None,
        "contourLayer": contour_layer or "contour",
    }


def style_request(
    archive,
    output=None,
    style_format="maplibre",
    glyphs=None,
    sprite=None,
    sar=False,
    tile_format=None,
    schema=None,
    relief=None,
    custom_schema=None,
    layer_styles=None,
):
    """``style``: the MapLibre style (or QGIS QML, ``style_format="qml"``)
    for an archive. ``relief`` from ``relief()``; ``customSchema`` is a
    YAML schema file whose layers' ``style:`` blocks are drawn,
    ``layerStyles`` a layer styles file for data layers and overlays."""
    return {
        "archive": str(archive),
        "format": style_format if style_format and style_format != "maplibre" else None,
        "output": str(output) if output else None,
        "glyphs": glyphs or None,
        "sprite": sprite or None,
        "sar": True if sar else None,
        "tileFormat": tile_format if tile_format and tile_format != "mvt" else None,
        "schema": schema or None,
        "relief": relief or None,
        "customSchema": str(custom_schema) if custom_schema else None,
        "layerStyles": str(layer_styles) if layer_styles else None,
    }


# --------------------------------------------------------------------------
# Compilers without the envelope: each kind as its command


def _box(value):
    return [repr(float(value[key])) for key in ("west", "south", "east", "north")]


def legacy_argv(kind, request, scratch_dir):
    """The command line that runs ``kind`` on a compiler without the job
    envelope, with ``--json`` where the command has it. ``scratch_dir`` is
    where files the command needs (a data layers list) may be written."""
    builder = _LEGACY_BUILDERS.get(kind)
    if builder is None:
        raise UnsupportedKind(kind, "command line, without job envelope")
    return builder(request, scratch_dir)


def _legacy_compile(request, scratch_dir):
    args = ["compile"]
    area_name = request.get("geofabrikArea")
    if area_name:
        args += ["--area", area_name, "--download-dir", request.get("downloadDir") or request["sources"]]
    else:
        args.append(request["inputPbf"])
        args += list(request.get("extraInputs") or [])
    args += ["--output", request["output"]]
    if request.get("format"):
        args += ["--format", request["format"]]
    omit = list(request.get("omitSources") or [])
    if "all" in omit or set(DATASETS) <= set(omit):
        args += ["--omit-sources", "all"]
        # --download-dir defaults to --sources, which "all" leaves out.
    else:
        args += ["--sources", request["sources"]]
        if omit:
            args += ["--omit-sources", ",".join(omit)]
        if request.get("sourcesPolicy") in ("fetch_missing", "fetch_and_verify"):
            args.append("--fetch")
    # The command keeps a --temp-dir it was given; the job's scratch
    # directory is removed when the job ends.
    args += ["--temp-dir", os.path.join(scratch_dir, "compile")]
    area = request.get("area") or {}
    if area.get("bounds"):
        args += ["--bounds"] + _box(area["bounds"])
    if area.get("polygon"):
        args += ["--polygon", area["polygon"]]
    if area.get("read") == "near_area":
        args.append("--area-only")
    zoom = request.get("zoom") or {}
    if zoom.get("min") is not None:
        args += ["--min-zoom", str(zoom["min"])]
    if zoom.get("max") is not None:
        args += ["--max-zoom", str(zoom["max"])]
    layers = request.get("layers") or {}
    if layers.get("only"):
        args += ["--layers", ",".join(layers["only"])]
    if layers.get("except"):
        args += ["--exclude-layers", ",".join(layers["except"])]
    if request.get("languages") is not None:
        args += ["--languages", ",".join(request["languages"])]
    schema = request.get("schema")
    if isinstance(schema, dict):
        path = os.path.join(scratch_dir, "schema.yml")
        with open(path, "w", encoding="utf-8") as file:
            file.write(schema.get("yaml", ""))
        schema = path
    if schema:
        args += ["--schema", schema]
    if request.get("tileFormat"):
        args += ["--tile-format", request["tileFormat"]]
    if request.get("tileCompression"):
        args += ["--tile-compression", request["tileCompression"]]
    for flag, key in (
        ("--sar", "sar"),
        ("--building-levels", "buildingLevels"),
        ("--search-index", "searchIndex"),
        ("--resume", "resume"),
    ):
        if request.get(key):
            args.append(flag)
    if request.get("threads"):
        args += ["--threads", str(request["threads"])]
    center = request.get("center")
    if center:
        args += ["--center", str(center["longitude"]), str(center["latitude"]), str(center["zoom"])]
    archive = request.get("archive") or {}
    for flag, key in (("--name", "name"), ("--description", "description"), ("--attribution", "attribution")):
        if archive.get(key):
            args += [flag, archive[key]]
    if archive.get("gzipLevel") is not None:
        args += ["--gzip-level", str(archive["gzipLevel"])]
    if request.get("dataLayers"):
        path = os.path.join(scratch_dir, "data-layers.json")
        with open(path, "w", encoding="utf-8") as file:
            json.dump(request["dataLayers"], file, indent=1)
        args += ["--data-layers", path]
    args.append("--json")
    return args


def _legacy_extract(request, scratch_dir):
    args = ["extract", request["source"], "--output", request["output"]]
    if request.get("bounds"):
        args += ["--bounds"] + _box(request["bounds"])
    if request.get("polygon"):
        args += ["--polygon", request["polygon"]]
    zoom = request.get("zoom") or {}
    if zoom.get("min") is not None:
        args += ["--min-zoom", str(zoom["min"])]
    if zoom.get("max") is not None:
        args += ["--max-zoom", str(zoom["max"])]
    return args + ["--json"]


def _legacy_update(request, scratch_dir):
    args = ["update", request["input"]] + list(request.get("changeFiles") or [])
    args += ["--output", request["output"]]
    if request.get("replication"):
        args += ["--replication", request["replication"]]
    if request.get("until") is not None:
        args += ["--until", str(request["until"])]
    if request.get("maxDiffs") is not None:
        args += ["--max-diffs", str(request["maxDiffs"])]
    if request.get("bounds"):
        args += ["--bounds"] + _box(request["bounds"])
    if request.get("noClip"):
        args.append("--no-clip")
    if request.get("threads"):
        args += ["--threads", str(request["threads"])]
    return args + ["--json"]


def _legacy_style_pack(request, scratch_dir):
    args = ["style", request["archiveUrl"], "--offline", request["directory"]]
    for flag, key in (
        ("--archive-file", "archiveFile"),
        ("--glyphs", "glyphs"),
        ("--sprite", "sprite"),
        ("--base-url", "baseUrl"),
        ("--tile-format", "tileFormat"),
    ):
        if request.get(key):
            args += [flag, request[key]]
    if request.get("languages"):
        args += ["--languages", ",".join(request["languages"])]
    if request.get("sar"):
        args.append("--sar")
    return args


_LEGACY_BUILDERS = {
    "compile_basemap": _legacy_compile,
    "fetch_sources": lambda request, scratch: ["fetch-sources", request["directory"]],
    "write_style_pack": _legacy_style_pack,
    "extract": _legacy_extract,
    "update": _legacy_update,
    "diff": lambda request, scratch: [
        "diff",
        request["base"],
        request["target"],
        "--output",
        request["output"],
        "--json",
    ],
    "apply": lambda request, scratch: [
        "apply",
        request["base"],
        request["delta"],
        "--output",
        request["output"],
        "--json",
    ],
    "inspect": lambda request, scratch: ["inspect", request["archive"], "--json"],
    "verify": lambda request, scratch: ["verify", request["archive"], "--json"],
}


def legacy_result(kind, request, stdout_text):
    """The result of a command run by ``legacy_argv``: its ``--json`` output,
    or what it wrote for the commands without one."""
    text = (stdout_text or "").strip()
    if text.startswith("{") or text.startswith("["):
        try:
            return json.loads(text)
        except ValueError:
            pass
    if kind == "write_style_pack":
        return {"directory": request["directory"], "style": os.path.join(request["directory"], "style.json")}
    if kind == "fetch_sources":
        return {"directory": request["directory"], "datasets": list(DATASETS)}
    return {"output": text} if text else {}
