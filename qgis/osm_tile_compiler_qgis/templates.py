# SPDX-License-Identifier: GPL-2.0-or-later
"""Job templates: a GeoPackage made at run time with the QGIS API (nothing
binary ships with the plugin), each table with a form and a style, and the
layer styles file the package step draws them with on devices. Also the
statistical rings around an initial planning point.

Every table is in EPSG:4326. The style is saved in the GeoPackage as each
table's default, so the forms come back wherever the file is opened."""

import os

from qgis.core import (
    Qgis,
    QgsCategorizedSymbolRenderer,
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsCoordinateTransformContext,
    QgsEditorWidgetSetup,
    QgsField,
    QgsFields,
    QgsFillSymbol,
    QgsGeometry,
    QgsLineSymbol,
    QgsMarkerSymbol,
    QgsPalLayerSettings,
    QgsPointXY,
    QgsProject,
    QgsRendererCategory,
    QgsSingleSymbolRenderer,
    QgsTextBufferSettings,
    QgsTextFormat,
    QgsVectorFileWriter,
    QgsVectorLayer,
    QgsVectorLayerSimpleLabeling,
)
from qgis.PyQt.QtCore import QMetaType
from qgis.PyQt.QtGui import QColor

from .backend.field_jobs import FIELD_STATUSES
from .field_edit import STATUS_COLORS, date_widget, text_widget, value_map
from .styles.convert import write_layer_styles

WGS84 = "EPSG:4326"

_TYPES = {
    "string": QMetaType.Type.QString,
    "int": QMetaType.Type.Int,
    "real": QMetaType.Type.Double,
    "datetime": QMetaType.Type.QDateTime,
}

_GEOMETRIES = {
    "point": Qgis.WkbType.Point,
    "line": Qgis.WkbType.LineString,
    "polygon": Qgis.WkbType.Polygon,
}


class Field:
    """A column: ``kind`` is string, int, real or datetime; ``values`` makes
    a value map; ``widget`` is note, photo or ``(min, max)`` for a range."""

    def __init__(self, name, kind="string", values=None, widget=None, alias=None):
        self.name = name
        self.kind = kind
        self.values = tuple(values) if values else None
        self.widget = widget
        self.alias = alias or name.replace("_", " ").capitalize()

    def editor(self):
        if self.values:
            return value_map(self.values)
        if self.kind == "datetime":
            return date_widget(with_time=True)
        if self.widget == "note":
            return text_widget(multiline=True)
        if self.widget == "photo":
            return QgsEditorWidgetSetup(
                "ExternalResource",
                {"DocumentViewer": 1, "FileWidget": True, "FileWidgetButton": True, "RelativeStorage": 1},
            )
        if isinstance(self.widget, tuple):
            low, high = self.widget
            return QgsEditorWidgetSetup(
                "Range",
                {"Min": low, "Max": high, "Step": 1, "Style": "SpinBox", "AllowNull": True, "Precision": 0},
            )
        return text_widget()

    def schema(self):
        entry = {"name": self.name, "type": self.kind}
        if self.values:
            entry["values"] = list(self.values)
        return entry


class Table:
    """A layer of a template: its geometry, columns and style.

    ``style`` is ``("single", colour)`` or ``("categorized", attribute,
    {value: colour}, default colour or None)``; ``label`` a QGIS expression
    of fields and text; ``outline_only`` draws polygons as outlines."""

    def __init__(self, name, geometry, fields, style, label=None, dashed=False, outline_only=False):
        self.name = name
        self.geometry = geometry
        self.fields = list(fields)
        self.style = style
        self.label = label
        self.dashed = dashed
        self.outline_only = outline_only

    def schema(self):
        return {"table": self.name, "geometry": self.geometry, "fields": [field.schema() for field in self.fields]}


NOTE = Field("note", widget="note")
TIME = Field("time", "datetime")
TEAM = Field("team")

SEGMENT_STATUSES = ("assigned", "active", "searched", "cleared")
DAMAGE_GRADES = ("none", "minor", "major", "destroyed")
SITE_KINDS = ("camp", "distribution", "medical", "water")
ACCESS_STATUSES = ("open", "restricted", "closed")
CLUE_KINDS = ("footprint", "clothing", "equipment", "scent", "sighting", "witness", "other")
HAZARD_KINDS = ("water", "cliff", "unstable_ground", "animal", "power_line", "traffic", "other")
DAMAGE_KINDS = ("building", "road", "bridge", "utility", "vehicle", "other")

TEMPLATES = {
    "sar": {
        "title": "SAR incident",
        "tables": [
            Table(
                "ipp",
                "point",
                [Field("kind", values=("ipp", "lkp", "pls")), TIME, NOTE],
                ("categorized", "kind", {"ipp": "#e31a1c", "lkp": "#ff7f00", "pls": "#6a3d9a"}, "#e31a1c"),
                label='"kind"',
            ),
            Table(
                "clues",
                "point",
                [Field("kind", values=CLUE_KINDS), TIME, TEAM, NOTE],
                ("single", "#ffeb3b"),
                label='"kind"',
            ),
            Table(
                "hazards_points",
                "point",
                [Field("kind", values=HAZARD_KINDS), NOTE],
                ("single", "#d7191c"),
                label='"kind"',
            ),
            Table(
                "tracks",
                "line",
                [TEAM, TIME],
                ("single", "#e7298a"),
                label='"team"',
            ),
            Table(
                "hazards_lines",
                "line",
                [Field("kind", values=HAZARD_KINDS), NOTE],
                ("single", "#d7191c"),
                dashed=True,
            ),
            Table(
                "assignments_lines",
                "line",
                [TEAM, Field("task"), Field("start", "datetime"), Field("end", "datetime")],
                ("single", "#1f78b4"),
                label='concat("team", \': \', "task")',
            ),
            Table(
                "assignments_areas",
                "polygon",
                [TEAM, Field("task"), Field("start", "datetime"), Field("end", "datetime")],
                ("single", "#1f78b4"),
                label='concat("team", \': \', "task")',
                dashed=True,
                outline_only=True,
            ),
            Table(
                "segments",
                "polygon",
                [
                    Field("name"),
                    Field("status", values=SEGMENT_STATUSES),
                    TEAM,
                    Field("pod", "real", widget=(0, 100), alias="POD (%)"),
                    Field("priority", "int", widget=(1, 5)),
                ],
                (
                    "categorized",
                    "status",
                    {"assigned": "#ffd92f", "active": "#fc8d62", "searched": "#66c2a5", "cleared": "#1b9e77"},
                    "#bdbdbd",
                ),
                label='"name"',
            ),
            Table(
                "rings",
                "polygon",
                [Field("percent", "int", widget=(0, 100))],
                ("single", "#252525"),
                label="concat(\"percent\", '%')",
                dashed=True,
                outline_only=True,
            ),
        ],
    },
    "disaster": {
        "title": "Disaster response",
        "tables": [
            Table(
                "damage",
                "point",
                [
                    Field("grade", values=DAMAGE_GRADES),
                    Field("kind", values=DAMAGE_KINDS),
                    NOTE,
                    Field("photo", widget="photo"),
                ],
                (
                    "categorized",
                    "grade",
                    {"none": "#1a9641", "minor": "#fdae61", "major": "#f46d43", "destroyed": "#a50026"},
                    "#bdbdbd",
                ),
            ),
            Table(
                "sites",
                "point",
                [Field("kind", values=SITE_KINDS), Field("capacity", "int", widget=(0, 1000000)), NOTE],
                (
                    "categorized",
                    "kind",
                    {"camp": "#1f78b4", "distribution": "#33a02c", "medical": "#e31a1c", "water": "#a6cee3"},
                    "#bdbdbd",
                ),
                label='"kind"',
            ),
            Table(
                "road_status",
                "line",
                [Field("status", values=FIELD_STATUSES), NOTE],
                ("categorized", "status", dict(STATUS_COLORS), "#9e9e9e"),
            ),
            Table(
                "access",
                "polygon",
                [Field("status", values=ACCESS_STATUSES)],
                ("categorized", "status", {"open": "#1a9641", "restricted": "#fdae61", "closed": "#d7191c"}, "#bdbdbd"),
            ),
        ],
    },
}


def template_schema(template):
    """The tables of a template as plain data (for the docs and tests)."""
    return [table.schema() for table in TEMPLATES[template]["tables"]]


# --------------------------------------------------------------------------
# Styles


def _symbol(table, color):
    if table.geometry == "point":
        return QgsMarkerSymbol.createSimple(
            {"name": "circle", "color": color, "size": "3.4", "outline_color": "#202020", "outline_width": "0.3"}
        )
    if table.geometry == "line":
        properties = {"color": color, "width": "0.9"}
        if table.dashed:
            properties["line_style"] = "dash"
        return QgsLineSymbol.createSimple(properties)
    if table.outline_only:
        return QgsFillSymbol.createSimple(
            {
                "style": "no",
                "outline_color": color,
                "outline_width": "0.7",
                "outline_style": "dash" if table.dashed else "solid",
            }
        )
    rgb = QColor(color)
    return QgsFillSymbol.createSimple(
        {"color": f"{rgb.red()},{rgb.green()},{rgb.blue()},90", "outline_color": "#333333", "outline_width": "0.4"}
    )


def _renderer(table):
    if table.style[0] == "single":
        return QgsSingleSymbolRenderer(_symbol(table, table.style[1]))
    _, attribute, colors, default = table.style
    categories = [QgsRendererCategory(value, _symbol(table, color), value) for value, color in colors.items()]
    if default:
        categories.append(QgsRendererCategory("", _symbol(table, default), "other"))
    return QgsCategorizedSymbolRenderer(attribute, categories)


def _labeling(table):
    settings = QgsPalLayerSettings()
    settings.fieldName = table.label
    settings.isExpression = not table.label.startswith('"') or table.label.count('"') != 2
    if not settings.isExpression:
        settings.fieldName = table.label.strip('"')
    text_format = QgsTextFormat()
    text_format.setSize(9)
    text_format.setColor(QColor("#202020"))
    buffer = QgsTextBufferSettings()
    buffer.setEnabled(True)
    buffer.setColor(QColor("#ffffff"))
    buffer.setSize(1)
    text_format.setBuffer(buffer)
    settings.setFormat(text_format)
    settings.placement = Qgis.LabelPlacement.Line if table.geometry == "line" else Qgis.LabelPlacement.OverPoint
    return QgsVectorLayerSimpleLabeling(settings)


def style_layer(layer, table):
    """Gives ``layer`` the form and style of ``table``."""
    fields = layer.fields()
    for field in table.fields:
        index = fields.indexFromName(field.name)
        if index < 0:
            continue
        layer.setEditorWidgetSetup(index, field.editor())
        layer.setFieldAlias(index, field.alias)
    layer.setRenderer(_renderer(table))
    if table.label:
        layer.setLabeling(_labeling(table))
        layer.setLabelsEnabled(True)


def _save_default_style(layer):
    if hasattr(layer, "saveStyleToDatabaseV2"):
        result = layer.saveStyleToDatabaseV2("default", "Job template style", True, "")
        message = result[1] if isinstance(result, tuple) else ""
    else:  # pragma: no cover - QGIS before 3.42
        message = layer.saveStyleToDatabase("default", "Job template style", True, "")
    return message or ""


# --------------------------------------------------------------------------
# Making a job


def styles_path(gpkg_path):
    """Where the layer styles file of a job's GeoPackage goes."""
    return os.path.splitext(str(gpkg_path))[0] + "-styles.yml"


def create_job(template, path, transform_context=None):
    """Writes the GeoPackage of ``template`` (``sar`` or ``disaster``) at
    ``path`` (replacing it), styles its layers, saves each style in the file
    and writes the layer styles file beside it. Returns ``(layers, report)``:
    the styled layers (not added to a project) and ``{"output", "styles",
    "tables", "warnings"}``."""
    if template not in TEMPLATES:
        raise ValueError(f"Unknown template '{template}': use one of {', '.join(TEMPLATES)}")
    path = str(path)
    if os.path.exists(path):
        os.remove(path)
    crs = QgsCoordinateReferenceSystem(WGS84)
    context = transform_context or QgsCoordinateTransformContext()
    warnings = []
    for position, table in enumerate(TEMPLATES[template]["tables"]):
        fields = QgsFields()
        for field in table.fields:
            fields.append(QgsField(field.name, _TYPES[field.kind]))
        options = QgsVectorFileWriter.SaveVectorOptions()
        options.driverName = "GPKG"
        options.layerName = table.name
        options.fileEncoding = "UTF-8"
        options.actionOnExistingFile = (
            QgsVectorFileWriter.ActionOnExistingFile.CreateOrOverwriteFile
            if position == 0
            else QgsVectorFileWriter.ActionOnExistingFile.CreateOrOverwriteLayer
        )
        writer = QgsVectorFileWriter.create(path, fields, _GEOMETRIES[table.geometry], crs, context, options)
        if writer is None or writer.hasError() != QgsVectorFileWriter.WriterError.NoError:
            message = writer.errorMessage() if writer is not None else "no writer"
            raise OSError(f"Could not write the table {table.name} to {path}: {message}")
        del writer
    layers = []
    for table in TEMPLATES[template]["tables"]:
        layer = QgsVectorLayer(f"{path}|layername={table.name}", table.name, "ogr")
        if not layer.isValid():
            raise OSError(f"Could not open the table {table.name} of {path}")
        style_layer(layer, table)
        message = _save_default_style(layer)
        if message:
            warnings.append(f"{table.name}: the style was not saved in the GeoPackage: {message}")
        layers.append(layer)
    styles = styles_path(path)
    style_report = write_layer_styles([(layer.name(), layer) for layer in layers], styles)
    warnings.extend(style_report["warnings"])
    return layers, {
        "output": path,
        "styles": styles,
        "tables": [table.name for table in TEMPLATES[template]["tables"]],
        "warnings": warnings,
    }


def add_to_project(layers, group_name, project=None):
    """Adds ``layers`` to a new group at the top of the layer tree."""
    project = project or QgsProject.instance()
    root = project.layerTreeRoot()
    group = root.insertGroup(0, group_name)
    for layer in layers:
        project.addMapLayer(layer, False)
        group.addLayer(layer)
    return group


# --------------------------------------------------------------------------
# Statistical rings


def ring_polygons(center, distances, crs=None, transform_context=None, segments=32):
    """Rings around ``center`` (a ``QgsPointXY`` in ``crs``, default WGS84)
    for ``distances``, ``[(percent, kilometres)]`` growing outwards: the
    first ring is a disc, each next one the band out to its distance.
    Returns ``[(percent, QgsGeometry)]`` in ``crs``."""
    crs = crs or QgsCoordinateReferenceSystem(WGS84)
    context = transform_context or QgsCoordinateTransformContext()
    distances = [(int(percent), float(km)) for percent, km in distances]
    previous = 0.0
    for _, km in distances:
        if km <= previous:
            raise ValueError("The ring distances must be above zero and grow from one ring to the next")
        previous = km
    wgs84 = QgsCoordinateReferenceSystem(WGS84)
    to_wgs84 = QgsCoordinateTransform(crs, wgs84, context)
    point = to_wgs84.transform(QgsPointXY(center))
    local = QgsCoordinateReferenceSystem.fromProj(
        f"+proj=aeqd +lat_0={point.y()} +lon_0={point.x()} +datum=WGS84 +units=m +no_defs"
    )
    back = QgsCoordinateTransform(local, crs, context)
    rings = []
    inner = None
    origin = QgsGeometry.fromPointXY(QgsPointXY(0, 0))
    for percent, km in distances:
        outer = origin.buffer(km * 1000.0, segments)
        ring = QgsGeometry(outer) if inner is None else outer.difference(inner)
        ring.transform(back)
        rings.append((percent, ring))
        inner = outer
    return rings
