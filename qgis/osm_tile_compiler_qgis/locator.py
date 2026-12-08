# SPDX-License-Identifier: GPL-2.0-or-later
"""Offline place search in the locator bar (prefix ``osm``), over the
search index a compile writes beside its archive (``<name>-search.idx``),
or the one set in the settings."""

import os

from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsGeometry,
    QgsLocatorFilter,
    QgsLocatorResult,
    QgsPointXY,
    QgsProject,
    QgsRectangle,
    QgsVectorTileLayer,
)

from . import settings
from .backend import BackendError

#: Hits per index and query.
LIMIT = 10


def index_beside(path):
    """The search index a compile writes beside an archive, if there."""
    base, _ = os.path.splitext(str(path))
    candidate = base + "-search.idx"
    return candidate if os.path.isfile(candidate) else None


def project_indexes(project):
    """Indexes beside the archives of the project's vector tile layers."""
    found = []
    for layer in project.mapLayers().values():
        if not isinstance(layer, QgsVectorTileLayer):
            continue
        source = layer.source()
        for part in source.split("&"):
            if part.startswith("url="):
                from urllib.parse import unquote

                path = unquote(part[4:])
                index = index_beside(path) if os.path.isfile(path) else None
                if index and index not in found:
                    found.append(index)
    return found


def hit_label(hit):
    name = hit.get("name") or "?"
    context = hit.get("context")
    parts = [part for part in (hit.get("class"), hit.get("subclass")) if part]
    kind = " / ".join(dict.fromkeys(parts))
    text = f"{name}, {context}" if context and context != name else name
    return text, (kind or hit.get("layer") or "")


class OsmSearchFilter(QgsLocatorFilter):
    def __init__(self, iface=None, backend_getter=None):
        super().__init__()
        self.iface = iface
        self.backend_getter = backend_getter or settings.get_backend
        self.indexes = []
        self.near = None

    def clone(self):
        copy = OsmSearchFilter(self.iface, self.backend_getter)
        copy.indexes = list(self.indexes)
        copy.near = self.near
        return copy

    def name(self):
        return "osm_tile_compiler_search"

    def displayName(self):  # noqa: N802
        return "OSM places (offline)"

    def prefix(self):
        return "osm"

    def priority(self):
        return QgsLocatorFilter.Priority.Medium

    def hasConfigWidget(self):  # noqa: N802
        return False

    def prepare(self, string, context):
        # On the main thread: collect what fetchResults needs.
        configured = settings.text(settings.SEARCH_INDEX)
        indexes = [configured] if configured and os.path.isfile(configured) else []
        for index in project_indexes(QgsProject.instance()):
            if index not in indexes:
                indexes.append(index)
        self.indexes = indexes
        self.near = None
        if self.iface is not None and self.iface.mapCanvas() is not None:
            canvas = self.iface.mapCanvas()
            center = canvas.extent().center()
            transform = QgsCoordinateTransform(
                canvas.mapSettings().destinationCrs(), QgsCoordinateReferenceSystem("EPSG:4326"), QgsProject.instance()
            )
            try:
                point = transform.transform(center)
                self.near = (point.x(), point.y())
            except Exception:  # noqa: BLE001 (a canvas CRS without a transform)
                self.near = None
        return []

    def fetchResults(self, string, context, feedback):  # noqa: N802
        query = (string or "").strip()
        if len(query) < 2 or not self.indexes:
            return
        try:
            backend = self.backend_getter()
        except BackendError:
            return
        for index in self.indexes:
            if feedback.isCanceled():
                return
            try:
                hits = backend.search(index, query, near=self.near, limit=LIMIT)
            except (BackendError, ValueError, OSError):
                continue
            for rank, hit in enumerate(hits):
                if hit.get("longitude") is None or hit.get("latitude") is None:
                    continue
                result = QgsLocatorResult()
                result.filter = self
                text, kind = hit_label(hit)
                result.displayString = text
                result.description = kind
                result.group = os.path.basename(index)
                result.userData = {
                    "longitude": float(hit["longitude"]),
                    "latitude": float(hit["latitude"]),
                    "layer": hit.get("layer"),
                }
                result.score = 1.0 - rank / (LIMIT + 1)
                self.resultFetched.emit(result)

    def triggerResult(self, result):  # noqa: N802
        if self.iface is None:
            return
        data = result.userData() if callable(getattr(result, "userData", None)) else result.userData
        canvas = self.iface.mapCanvas()
        transform = QgsCoordinateTransform(
            QgsCoordinateReferenceSystem("EPSG:4326"), canvas.mapSettings().destinationCrs(), QgsProject.instance()
        )
        point = transform.transform(QgsPointXY(data["longitude"], data["latitude"]))
        # About a street's width around a POI, a town's around a place.
        half = 0.01 if data.get("layer") == "place" else 0.002
        corner_a = transform.transform(QgsPointXY(data["longitude"] - half, data["latitude"] - half))
        corner_b = transform.transform(QgsPointXY(data["longitude"] + half, data["latitude"] + half))
        canvas.setExtent(QgsRectangle(corner_a, corner_b))
        canvas.refresh()
        canvas.flashGeometries([QgsGeometry.fromPointXY(point)], canvas.mapSettings().destinationCrs())
