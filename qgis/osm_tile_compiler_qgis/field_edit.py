# SPDX-License-Identifier: GPL-2.0-or-later
"""Editing OSM layers locally: the layers of a GeoPackage written by
"Extract OSM layers" (it has an ``otc_source`` table) get a form for the
field tags and a style that shows ``field:status``; the check that runs
before the edits are applied.

Runs on the main thread (it changes layers of the project)."""

import json
import os
from datetime import date

from qgis.core import (
    Qgis,
    QgsEditorWidgetSetup,
    QgsFeatureRequest,
    QgsField,
    QgsFillSymbol,
    QgsGeometry,
    QgsLineSymbol,
    QgsMarkerSymbol,
    QgsMessageLog,
    QgsProviderRegistry,
    QgsRuleBasedRenderer,
    QgsVectorLayer,
    QgsWkbTypes,
)
from qgis.PyQt.QtCore import QMetaType
from qgis.PyQt.QtXml import QDomDocument

from .backend import field_jobs
from .backend.field_jobs import FIELD_KEYS, FIELD_STATUSES

#: Layer property set once a layer has been configured for field edits (it
#: is saved with the project, so a reopened project keeps the user's style).
CONFIGURED = "osm_tile_compiler/field_layer"

#: Colours of ``field:status``.
STATUS_COLORS = {
    "open": "#2ca02c",
    "closed": "#d62728",
    "blocked": "#ff7f0e",
    "flooded": "#1f78b4",
    "damaged": "#9467bd",
    "destroyed": "#3b3b3b",
}
UNCHECKED_COLOR = "#9e9e9e"

ALIASES = {
    "field:status": "Status",
    "field:checked": "Checked on",
    "field:note": "Note",
    "field:team": "Team",
}

#: QGIS keeps a NULL entry in a value map under this key.
try:
    from qgis.core import QgsValueMapFieldFormatter

    NULL_VALUE = QgsValueMapFieldFormatter.NULL_VALUE
except ImportError:  # pragma: no cover
    NULL_VALUE = "{2839923C-8B7D-419E-B84B-CA2FE9B80EC7}"


def log(message, level=Qgis.MessageLevel.Info):
    QgsMessageLog.logMessage(message, "OSM Tile Compiler", level)


def string_field(name):
    return QgsField(name, QMetaType.Type.QString)


def value_map(values, labels=None, allow_null=True):
    """A value map widget: ``values`` shown as ``labels`` (default: the
    values), with an empty entry for NULL."""
    labels = labels or {}
    entries = [{labels.get(value, value): value} for value in values]
    if allow_null:
        entries.insert(0, {"(not set)": NULL_VALUE})
    return QgsEditorWidgetSetup("ValueMap", {"map": entries})


def date_widget(with_time=False):
    text_format = "yyyy-MM-ddTHH:mm:ss" if with_time else "yyyy-MM-dd"
    shown = "yyyy-MM-dd HH:mm" if with_time else "yyyy-MM-dd"
    return QgsEditorWidgetSetup(
        "DateTime",
        {
            "field_format": text_format,
            "display_format": shown,
            "calendar_popup": True,
            "allow_null": True,
            "field_iso_format": False,
        },
    )


def text_widget(multiline=False):
    return QgsEditorWidgetSetup("TextEdit", {"IsMultiline": bool(multiline), "UseHtml": False})


# --------------------------------------------------------------------------
# Which layers


def layer_path_and_table(layer):
    """``(path, table)`` of an OGR layer's source (table None when the URI
    names none)."""
    parts = QgsProviderRegistry.instance().decodeUri("ogr", layer.source())
    return parts.get("path") or "", parts.get("layerName") or None


def is_field_layer(layer):
    """Whether ``layer`` is a layer of a GeoPackage written by "Extract OSM
    layers" (not one of its bookkeeping tables)."""
    if not isinstance(layer, QgsVectorLayer) or not layer.isValid() or layer.providerType() != "ogr":
        return False
    path, table = layer_path_and_table(layer)
    if table in field_jobs.NOT_LAYERS or not field_jobs.has_source_table(path):
        return False
    return layer.fields().indexFromName("osm_id") >= 0 and layer.isSpatial()


# --------------------------------------------------------------------------
# Columns, form and style


def ensure_field_columns(layer):
    """Adds the field tag columns a layer lacks, filled from its ``tags``
    JSON (a NULL column where the feature had the tag would remove it).
    Returns the keys added; changes the file, not the edit buffer."""
    missing = [key for key in FIELD_KEYS if layer.fields().indexFromName(key) < 0]
    if not missing:
        return []
    if layer.isEditable():
        raise ValueError(
            f"{layer.name()} has no {', '.join(missing)} column(s); save or discard its edits and try again."
        )
    provider = layer.dataProvider()
    if not provider.addAttributes([string_field(key) for key in missing]):
        raise ValueError(f"Could not add the columns {', '.join(missing)} to {layer.name()}.")
    layer.updateFields()
    tags_index = layer.fields().indexFromName("tags")
    if tags_index >= 0:
        indexes = {key: layer.fields().indexFromName(key) for key in missing}
        changes = {}
        request = QgsFeatureRequest().setFlags(QgsFeatureRequest.Flag.NoGeometry)
        request.setSubsetOfAttributes([tags_index])
        for feature in provider.getFeatures(request):
            try:
                tags = json.loads(feature[tags_index] or "{}")
            except (TypeError, ValueError):
                continue
            values = {indexes[key]: str(tags[key]) for key in missing if isinstance(tags, dict) and key in tags}
            if values:
                changes[feature.id()] = values
        if changes:
            provider.changeAttributeValues(changes)
    layer.reload()
    return missing


def _symbol(geometry_type, color, strong=True):
    if geometry_type == QgsWkbTypes.GeometryType.PointGeometry:
        return QgsMarkerSymbol.createSimple(
            {
                "name": "circle",
                "color": color,
                "size": "3.2" if strong else "2",
                "outline_color": "#202020",
                "outline_width": "0.3",
            }
        )
    if geometry_type == QgsWkbTypes.GeometryType.LineGeometry:
        return QgsLineSymbol.createSimple({"color": color, "width": "1.0" if strong else "0.35"})
    rgb = color.lstrip("#")
    red, green, blue = (int(rgb[i : i + 2], 16) for i in (0, 2, 4))
    return QgsFillSymbol.createSimple(
        {
            "color": f"{red},{green},{blue},{90 if strong else 30}",
            "outline_color": color,
            "outline_width": "0.6" if strong else "0.26",
        }
    )


def field_status_renderer(geometry_type):
    """A rule-based renderer with a rule per ``field:status`` value and a
    quiet one for features nobody checked."""
    root = QgsRuleBasedRenderer.Rule(None)
    for status in FIELD_STATUSES:
        rule = QgsRuleBasedRenderer.Rule(
            _symbol(geometry_type, STATUS_COLORS[status]),
            filterExp=f"\"field:status\" = '{status}'",
            label=status,
        )
        root.appendChild(rule)
    rest = QgsRuleBasedRenderer.Rule(_symbol(geometry_type, UNCHECKED_COLOR, strong=False), label="not checked")
    rest.setIsElse(True)
    root.appendChild(rest)
    return QgsRuleBasedRenderer(root)


def field_status_qml(geometry_type):
    """The status style as QML text, for a layer of ``geometry_type``."""
    kind = {
        QgsWkbTypes.GeometryType.PointGeometry: "Point",
        QgsWkbTypes.GeometryType.LineGeometry: "LineString",
    }.get(geometry_type, "Polygon")
    layer = QgsVectorLayer(f"{kind}?crs=EPSG:4326&field=field:status:string", "status", "memory")
    layer.setRenderer(field_status_renderer(geometry_type))
    document = QDomDocument("qgis")
    layer.exportNamedStyle(document)
    return document.toString()


def configure_field_layer(layer, style=True):
    """Sets up an OSM layer for field edits: the field tag columns, their
    form widgets, read-only OSM ids and (with ``style``) the status style.
    Returns warnings."""
    warnings = []
    try:
        added = ensure_field_columns(layer)
        if added:
            warnings.append(f"Added the column(s) {', '.join(added)} to {layer.name()}.")
    except ValueError as error:
        warnings.append(str(error))
    fields = layer.fields()
    widgets = {
        "field:status": value_map(FIELD_STATUSES),
        "field:checked": date_widget(),
        "field:note": text_widget(multiline=True),
        "field:team": text_widget(),
    }
    for key, setup in widgets.items():
        index = fields.indexFromName(key)
        if index < 0:
            continue
        layer.setEditorWidgetSetup(index, setup)
        layer.setFieldAlias(index, ALIASES[key])
    form = layer.editFormConfig()
    for name in ("osm_id", "osm_type"):
        index = fields.indexFromName(name)
        if index >= 0:
            form.setReadOnly(index, True)
    layer.setEditFormConfig(form)
    if style:
        layer.setRenderer(field_status_renderer(layer.geometryType()))
        layer.triggerRepaint()
    layer.setCustomProperty(CONFIGURED, 1)
    return warnings


class FieldLayerWatcher:
    """Configures each OSM edit layer added to ``project`` once."""

    def __init__(self, project):
        self.project = project
        project.layersAdded.connect(self.on_layers_added)

    def on_layers_added(self, layers):
        for layer in layers:
            try:
                if layer.customProperty(CONFIGURED) or not is_field_layer(layer):
                    continue
                for warning in configure_field_layer(layer):
                    log(warning)
            except Exception as error:  # noqa: BLE001 - never break adding layers
                log(f"Could not set up {layer.name()} for field edits: {error}", Qgis.MessageLevel.Warning)

    def disconnect(self):
        try:
            self.project.layersAdded.disconnect(self.on_layers_added)
        except (TypeError, RuntimeError):
            pass


# --------------------------------------------------------------------------
# Setting the status


def set_field_status(layer, feature_ids, status=None, checked=None, note=None, team=None):
    """Sets the field tags of ``feature_ids`` in ``layer``'s edit buffer (an
    edit session is started when needed and left open, so the change can be
    undone, then saved). ``None`` leaves a tag as it is; ``checked`` True
    means today. Returns how many features changed."""
    values = {
        "field:status": status,
        "field:checked": date.today().isoformat() if checked is True else checked,
        "field:note": note,
        "field:team": team,
    }
    values = {key: value for key, value in values.items() if value is not None}
    if status is not None and status not in FIELD_STATUSES:
        raise ValueError(f"Unknown status '{status}': use one of {', '.join(FIELD_STATUSES)}")
    missing = [key for key in values if layer.fields().indexFromName(key) < 0]
    if missing:
        ensure_field_columns(layer)
    indexes = {layer.fields().indexFromName(key): value for key, value in values.items()}
    if not indexes or not feature_ids:
        return 0
    if not layer.isEditable() and not layer.startEditing():
        raise ValueError(f"{layer.name()} cannot be edited")
    layer.beginEditCommand("Set field status")
    changed = 0
    try:
        for feature_id in feature_ids:
            ok = True
            for index, value in indexes.items():
                ok = layer.changeAttributeValue(feature_id, index, value) and ok
            changed += 1 if ok else 0
    except Exception:
        layer.destroyEditCommand()
        raise
    layer.endEditCommand()
    return changed


# --------------------------------------------------------------------------
# The check before applying edits


def _geometry_text(geometry):
    copy = QgsGeometry(geometry)
    copy.convertToMultiType()
    return copy.asWkt(7)


def sublayers(path):
    """``(table, uri)`` of the spatial layers of a GeoPackage, without its
    bookkeeping tables."""
    found = []
    for detail in QgsProviderRegistry.instance().querySublayers(str(path)):
        if detail.providerKey() != "ogr" or detail.name() in field_jobs.NOT_LAYERS:
            continue
        if QgsWkbTypes.geometryType(detail.wkbType()) in (
            QgsWkbTypes.GeometryType.NullGeometry,
            QgsWkbTypes.GeometryType.UnknownGeometry,
        ):
            continue
        found.append((detail.name(), detail.uri()))
    return found


def check_edit_layers(paths, cancelled=None):
    """Problems that would make the compiler skip edits, found before it
    runs: layers without ``osm_type``/``osm_id``, features without a
    geometry or with an invalid one (unless the original was the same).
    Returns ``[{"file", "layer", "fid", "osmType", "osmId", "reason"}]``."""
    problems = []
    for path in paths:
        if not field_jobs.has_source_table(path):
            problems.append(
                {
                    "file": str(path),
                    "layer": None,
                    "fid": None,
                    "osmType": None,
                    "osmId": None,
                    "reason": "not a GeoPackage written by Extract OSM layers (no otc_source table)",
                }
            )
            continue
        for table, uri in sublayers(path):
            layer = QgsVectorLayer(uri, table, "ogr")
            if not layer.isValid():
                continue
            fields = layer.fields()
            lacking = [name for name in ("osm_type", "osm_id") if fields.indexFromName(name) < 0]
            if lacking:
                problems.append(
                    {
                        "file": str(path),
                        "layer": table,
                        "fid": None,
                        "osmType": None,
                        "osmId": None,
                        "reason": f"the layer has no {' or '.join(lacking)} column, so its features cannot be applied",
                    }
                )
                continue
            originals = None
            for feature in layer.getFeatures():
                if cancelled is not None and cancelled():
                    return problems
                osm_type = feature["osm_type"]
                osm_id = feature["osm_id"]
                osm_type = None if osm_type in (None, "") or _is_null(osm_type) else str(osm_type)
                osm_id = None if _is_null(osm_id) else int(osm_id)
                reason = None
                geometry = feature.geometry()
                if geometry is None or geometry.isNull() or geometry.isEmpty():
                    reason = "no geometry"
                elif osm_id is not None and osm_type is None:
                    reason = "an osm_id without an osm_type"
                elif not geometry.isGeosValid():
                    if originals is None:
                        originals = field_jobs.original_geometries(path, table)
                    original = originals.get((osm_type, osm_id)) if osm_id is not None else None
                    if original is not None:
                        before = QgsGeometry()
                        before.fromWkb(original)
                        if _geometry_text(before) == _geometry_text(geometry):
                            continue
                    errors = geometry.validateGeometry(Qgis.GeometryValidationEngine.Geos)
                    detail = "; ".join(error.what() for error in errors[:3]) or "not valid"
                    reason = f"invalid geometry: {detail}"
                if reason:
                    problems.append(
                        {
                            "file": str(path),
                            "layer": table,
                            "fid": feature.id(),
                            "osmType": osm_type,
                            "osmId": osm_id,
                            "reason": reason,
                        }
                    )
    return problems


def _is_null(value):
    if value is None:
        return True
    is_null = getattr(value, "isNull", None)
    return bool(is_null()) if callable(is_null) else False


def problem_text(problem):
    where = problem.get("layer") or ""
    if problem.get("osmId") is not None:
        where += f" {problem.get('osmType')} {problem['osmId']}"
    elif problem.get("fid") is not None:
        where += f" new feature {problem['fid']}"
    return f"{os.path.basename(problem['file'])} {where.strip()}: {problem['reason']}"
