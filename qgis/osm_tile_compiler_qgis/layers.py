# SPDX-License-Identifier: GPL-2.0-or-later
"""Loading the compiler's outputs into a QGIS project, with its style.

``fetch_style`` runs the compiler and may run on any thread; the functions
that make layers run on the main thread.
"""

import json
import os
import sqlite3
import struct

from qgis.core import (
    QgsDataSourceUri,
    QgsMapBoxGlStyleConversionContext,
    QgsMapBoxGlStyleConverter,
    QgsProviderRegistry,
    QgsRasterLayer,
    QgsVectorLayer,
    QgsVectorTileLayer,
)
from qgis.PyQt.QtXml import QDomDocument

from .backend import BackendError

#: PMTiles v3 tile types (the header's byte 99).
_PMTILES_TILE_TYPES = {1: "mvt", 6: "mlt"}


def archive_tile_format(path):
    """``mvt`` or ``mlt`` for a PMTiles or MBTiles archive, None when the
    file says neither or cannot be read."""
    try:
        if str(path).lower().endswith(".mbtiles"):
            connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
            try:
                row = connection.execute("SELECT value FROM metadata WHERE name = 'format'").fetchone()
            finally:
                connection.close()
            if not row:
                return None
            value = str(row[0]).lower()
            return "mlt" if value == "mlt" else ("mvt" if value in ("pbf", "mvt") else None)
        with open(path, "rb") as file:
            header = file.read(127)
        if len(header) < 127 or not header.startswith(b"PMTiles") or header[7] != 3:
            return None
        return _PMTILES_TILE_TYPES.get(struct.unpack_from("<B", header, 99)[0])
    except (OSError, sqlite3.Error):
        return None


def mbtiles_uri(path):
    uri = QgsDataSourceUri()
    uri.setParam("type", "mbtiles")
    uri.setParam("url", str(path))
    return bytes(uri.encodedUri()).decode()


def xyz_uri(url, min_zoom=0, max_zoom=14):
    uri = QgsDataSourceUri()
    uri.setParam("type", "xyz")
    uri.setParam("url", url)
    uri.setParam("zmin", str(int(min_zoom)))
    uri.setParam("zmax", str(int(max_zoom)))
    return bytes(uri.encodedUri()).decode()


#: The XYZ provider's ``interpretation`` for each raster-dem encoding the
#: compiler writes (QGIS 3.40+ decodes the tiles to one float32 band of
#: heights, so the layer works as an elevation source, in identify and in
#: profiles).
TERRAIN_INTERPRETATIONS = {"terrarium": "terrariumterrain", "mapbox": "maptilerterrain"}


def terrain_uri(url, encoding="terrarium", min_zoom=0, max_zoom=14, tile_size=256):
    """The ``wms`` provider URI of an XYZ raster-dem source whose tiles QGIS
    reads as heights: ``interpretation=terrariumterrain`` (Terrarium) or
    ``maptilerterrain`` (Mapbox/MapTiler Terrain-RGB)."""
    interpretation = TERRAIN_INTERPRETATIONS.get(str(encoding or "terrarium").lower())
    if interpretation is None:
        raise ValueError(f"unknown raster-dem encoding '{encoding}' (terrarium or mapbox)")
    uri = QgsDataSourceUri()
    uri.setParam("type", "xyz")
    uri.setParam("url", url)
    uri.setParam("zmin", str(int(min_zoom)))
    uri.setParam("zmax", str(int(max_zoom)))
    if int(tile_size or 256) == 512:
        uri.setParam("tilePixelRatio", "2")
    uri.setParam("interpretation", interpretation)
    return bytes(uri.encodedUri()).decode()


def terrain_layer(url, name, encoding="terrarium", min_zoom=0, max_zoom=14, tile_size=256):
    """A raster layer of heights from an XYZ raster-dem URL template."""
    return QgsRasterLayer(terrain_uri(url, encoding, min_zoom, max_zoom, tile_size), name, "wms")


def fetch_style(backend, archive, sar=False, tile_format=None):
    """The archive's style from the compiler: ``{"qml": text}`` from
    ``style --format qml`` when the compiler has it, else
    ``{"maplibre": dict}``; None when neither works (a custom schema, no
    command line tool). Runs the compiler, so call it off the main thread
    when you can."""
    cli = getattr(backend, "cli", None)
    if cli is None:
        return None
    caps = cli.capabilities()
    if not caps.legacy or caps.supports("style"):
        try:
            return {"qml": cli.style(str(archive), style_format="qml", sar=sar, tile_format=tile_format)}
        except (BackendError, ValueError):
            pass
    try:
        return {"maplibre": cli.style(str(archive), sar=sar, tile_format=tile_format)}
    except (BackendError, ValueError):
        return None


def apply_style(layer, style):
    """Applies ``fetch_style``'s result to a vector tile layer; returns a
    list of warnings."""
    if not style:
        return ["No style from the compiler; QGIS's default style is used."]
    if "qml" in style:
        document = QDomDocument("qgis")
        parsed = document.setContent(style["qml"])
        ok = parsed[0] if isinstance(parsed, tuple) else bool(parsed)
        if ok:
            imported = layer.importNamedStyle(document)
            if isinstance(imported, tuple) and imported[0]:
                return []
            if imported is True:
                return []
        warnings = ["The compiler's QML style could not be read; using its MapLibre style."]
        if "maplibre" not in style:
            return warnings
    else:
        warnings = []
    converter = QgsMapBoxGlStyleConverter()
    context = QgsMapBoxGlStyleConversionContext()
    converter.convert(style["maplibre"], context)
    if converter.renderer() is not None:
        layer.setRenderer(converter.renderer())
    if converter.labeling() is not None:
        layer.setLabeling(converter.labeling())
    if converter.errorMessage():
        warnings.append(converter.errorMessage())
    # Icons and some expressions have no QGIS equivalent; say how many.
    if converter.warnings():
        warnings.append(f"{len(converter.warnings())} style parts could not be converted.")
    return warnings


def vector_tile_layer(path_or_url, name, style=None, min_zoom=0, max_zoom=14):
    """A vector tile layer for an MBTiles file or an XYZ URL template, with
    ``style`` applied. Returns ``(layer, warnings)``; check ``isValid()``."""
    if str(path_or_url).startswith(("http://", "https://")):
        uri = xyz_uri(path_or_url, min_zoom, max_zoom)
    else:
        uri = mbtiles_uri(path_or_url)
    layer = QgsVectorTileLayer(uri, name)
    warnings = apply_style(layer, style) if layer.isValid() else []
    return layer, warnings


def vector_layers(path, base_name=None):
    """A vector layer for each table of a GeoPackage, GeoJSON or other OGR
    file (only the valid ones)."""
    base_name = base_name or os.path.splitext(os.path.basename(str(path)))[0]
    layers = []
    details = QgsProviderRegistry.instance().querySublayers(str(path))
    for detail in details:
        if detail.providerKey() != "ogr":
            continue
        # The bookkeeping tables osm-layers adds are not layers to show.
        if detail.name() in ("otc_source", "otc_original"):
            continue
        name = base_name
        if len(details) > 1 and detail.name():
            name = f"{base_name} {detail.name()}"
        layer = QgsVectorLayer(detail.uri(), name, "ogr")
        if layer.isValid():
            layers.append(layer)
    if not layers:
        layer = QgsVectorLayer(str(path), base_name, "ogr")
        if layer.isValid():
            layers.append(layer)
    return layers


def report_html(title, report):
    """A small HTML page showing a JSON report."""
    from html import escape

    body = escape(json.dumps(report, indent=2, ensure_ascii=False))
    return (
        "<!DOCTYPE html><html><head><meta charset='utf-8'><title>"
        f"{escape(title)}</title></head><body><h1>{escape(title)}</h1><pre>{body}</pre></body></html>"
    )
