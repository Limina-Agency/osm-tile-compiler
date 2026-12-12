# SPDX-License-Identifier: GPL-2.0-or-later
"""What the input preview needs to know about project layers: for a vector
layer, its geometry, feature count, how many features lie in the area, its
attributes, its CRS, whether it is read from its file or saved to a
GeoPackage first, and what would surprise; for a raster, its size,
resolution and CRS.

Runs on the main thread (it reads project layers). Counting the features in
the area stops at ``COUNT_CAP`` so a preview of a large layer stays quick.
"""

import os

from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsFeatureRequest,
    QgsProject,
    QgsProviderRegistry,
    QgsRasterLayer,
    QgsRectangle,
    QgsVectorLayer,
)

from .backend import jobs

WGS84 = "EPSG:4326"
#: Stop counting the features in the area after this many.
COUNT_CAP = 100000
#: File extensions the compiler reads directly (others are saved to a
#: GeoPackage first, as Processing's convertToCompatibleFormat does).
READABLE = {".gpkg", ".geojson", ".json", ".shp", ".fgb", ".parquet", ".geoparquet"}

_GEOMETRY_NAMES = {0: "points", 1: "lines", 2: "polygons"}


def geometry_name(layer):
    try:
        kind = int(layer.geometryType())
    except (TypeError, ValueError):
        kind = getattr(layer.geometryType(), "value", -1)
    return _GEOMETRY_NAMES.get(kind, "no geometry")


def layer_file(layer):
    """The file a vector layer reads, or None for memory, database and web
    layers."""
    if layer.providerType() != "ogr":
        return None
    path = layer.source().split("|", 1)[0]
    return path if os.path.isfile(path) else None


def read_as(layer):
    """How the run passes the layer to the compiler, in words, and whether
    it is the file itself (so unsaved edits are not in it)."""
    path = layer_file(layer)
    if path and not layer.subsetString() and os.path.splitext(path)[1].lower() in READABLE:
        return f"read from {path}", True
    if layer.subsetString():
        why = "filtered"
    elif layer.providerType() == "memory":
        why = "a memory layer"
    elif layer.providerType() in ("postgres", "spatialite", "mssql", "oracle", "hana"):
        why = "a database layer"
    elif path:
        why = f"a {os.path.splitext(path)[1].lstrip('.') or 'file'} file the compiler does not read"
    else:
        why = f"a {layer.providerType()} layer"
    return f"{why}, saved to a GeoPackage when the run starts", False


def wgs84_rectangle(box):
    if not box:
        return None
    return QgsRectangle(box["west"], box["south"], box["east"], box["north"])


def features_in_area(layer, area, project=None, cap=COUNT_CAP):
    """How many features of ``layer`` have a bounding box touching ``area``
    (a WGS84 QgsRectangle), as text: ``"412"``, ``"more than 100,000"``;
    None when it cannot tell."""
    if area is None or not layer.crs().isValid():
        return None
    project = project or QgsProject.instance()
    try:
        to_layer = QgsCoordinateTransform(QgsCoordinateReferenceSystem(WGS84), layer.crs(), project.transformContext())
        rectangle = to_layer.transformBoundingBox(area)
    except Exception:  # noqa: BLE001 - QgsCsException and friends: the area is outside the CRS
        return "0"
    extent = layer.extent()
    if extent.isNull() or not extent.intersects(rectangle):
        return "0"
    request = QgsFeatureRequest().setFilterRect(rectangle).setNoAttributes().setLimit(cap + 1)
    found = 0
    for _feature in layer.getFeatures(request):
        found += 1
    if found > cap:
        return f"more than {cap:,}"
    return f"{found:,}"


def describe_vector_layer(layer, tile_layer, min_zoom=None, max_zoom=None, area=None, project=None):
    """A dict for ``inputs.data_layers_section``."""
    info = {
        "name": layer.name(),
        "tile_layer": tile_layer,
        "min_zoom": min_zoom,
        "max_zoom": max_zoom,
        "problems": [],
        "notes": [],
    }
    if not isinstance(layer, QgsVectorLayer) or not layer.isValid():
        info["problems"].append("the layer cannot be read")
        return info
    info["geometry"] = geometry_name(layer)
    if info["geometry"] == "no geometry":
        info["problems"].append("it has no geometry, so it has nothing to draw in tiles")
    total = layer.featureCount()
    info["features"] = total
    if total == 0:
        info["problems"].append("it has no features")
    info["fields"] = [field.name() for field in layer.fields()]
    crs = layer.crs()
    if crs.isValid():
        info["crs"] = crs.authid() or crs.description()
    else:
        info["problems"].append("it has no CRS: set one in its properties")
    if area is not None and total != 0:
        inside = features_in_area(layer, area, project)
        info["features_in_area"] = inside
        if inside == "0":
            info["problems"].append("none of its features is in the area, so its tile layer stays empty")
    how, is_file = read_as(layer)
    info["read_as"] = how
    selected = layer.selectedFeatureCount()
    if selected:
        info["notes"].append(f"all its features are used, not only the {selected:,} selected")
    if is_file and layer.isEditable() and layer.isModified():
        info["notes"].append("it has unsaved edits, and the compiler reads the file without them: save them first")
    return info


def describe_vector_layers(layers, zooms_text=None, default_min=None, default_max=None, area=None, project=None):
    """``describe_vector_layer`` for each layer, with the tile layer names
    and zooms the run gives them. Raises ValueError for zooms it cannot
    read."""
    assigned = jobs.assign_tile_layers([layer.name() for layer in layers], zooms_text, default_min, default_max)
    return [
        describe_vector_layer(layer, tile, low, high, area=area, project=project)
        for layer, (tile, low, high) in zip(layers, assigned)
    ]


def describe_raster_layer(layer, datum=None):
    """A dict for ``inputs.rasters_section``."""
    info = {"name": layer.name(), "problems": []}
    if not isinstance(layer, QgsRasterLayer) or not layer.isValid():
        info["problems"].append("the raster cannot be read")
        return info
    info["size"] = f"{layer.width():,} × {layer.height():,} px"
    crs = layer.crs()
    if crs.isValid():
        info["crs"] = crs.authid() or crs.description()
        units = "°" if crs.isGeographic() else " m"
        x = layer.rasterUnitsPerPixelX()
        info["resolution"] = f"{x:.6f}{units} per pixel" if crs.isGeographic() else f"{x:.2f}{units} per pixel"
    else:
        info["problems"].append("it has no CRS")
    if datum:
        info["datum"] = f"heights {datum}"
    if layer.bandCount() != 1:
        info["problems"].append(f"it has {layer.bandCount()} bands; the first is read as heights")
    if layer.providerType() != "gdal":
        info["problems"].append(f"it comes from {layer.providerType()}, not a GeoTIFF: save it as a GeoTIFF first")
        return info
    parts = QgsProviderRegistry.instance().decodeUri("gdal", layer.source())
    path = parts.get("path") or layer.source()
    info["path"] = path[len("/vsicurl/") :] if path.startswith("/vsicurl/") else path
    return info
