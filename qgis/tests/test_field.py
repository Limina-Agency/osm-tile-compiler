# SPDX-License-Identifier: GPL-2.0-or-later
"""Field teams: editing OSM layers locally, applying the edits, job
templates and statistical rings (headless QGIS, fake compiler)."""

import json
import os
import shutil
import sqlite3
import time

import pytest
from conftest import FAKE_CLI, MONACO  # noqa: F401

FIELD_KEYS = ["field:status", "field:checked", "field:note", "field:team"]


# ------------------------------------------------------------ plain Python


def test_osm_edits_request():
    from osm_tile_compiler_qgis.backend import field_jobs

    request = field_jobs.osm_edits_request(
        "/data/x.osm.pbf", ["/a.gpkg", "/b.gpkg"], "/out/edited.osm.pbf", upload_change_output="/out/up.osc"
    )
    assert request == {
        "extract": "/data/x.osm.pbf",
        "edits": ["/a.gpkg", "/b.gpkg"],
        "output": "/out/edited.osm.pbf",
        "changeOutput": None,
        "uploadChangeOutput": "/out/up.osc",
        "dryRun": None,
    }
    assert field_jobs.osm_edits_request("x", ["a"], "o", "c.osc", dry_run=True)["dryRun"] is True
    with pytest.raises(ValueError):
        field_jobs.osm_edits_request("x", [], "o")


def test_extract_changes(tmp_path):
    from osm_tile_compiler_qgis.backend import field_jobs

    extract = tmp_path / "x.osm.pbf"
    extract.write_bytes(b"12345")
    stat = os.stat(extract)
    source = {"extract": str(extract), "extract_size": "5", "extract_mtime": str(stat.st_mtime)}
    assert field_jobs.extract_changes(source) == []
    assert field_jobs.extract_changes(dict(source, extract_mtime="2001-01-01T00:00:00Z"))
    assert "size" in field_jobs.extract_changes(dict(source, extract_size="6"))[0]
    other = tmp_path / "y.osm.pbf"
    other.write_bytes(b"12345")
    os.utime(other, (stat.st_atime, stat.st_mtime))
    assert "not" in field_jobs.extract_changes(source, other)[0]
    assert field_jobs.extract_changes({}) == ["The GeoPackage does not say which extract it came from."]


def test_edits_summary():
    from osm_tile_compiler_qgis.backend import field_jobs

    lines = field_jobs.edits_summary(
        {
            "created": {"nodes": 2, "ways": 1, "relations": 0},
            "modified": {"ways": 3},
            "deleted": {},
            "skipped": [{"file": "/x/a.gpkg", "layer": "lines", "osmType": "way", "osmId": 7, "reason": "no nodes"}],
            "conflicts": [{"osmType": "node", "osmId": 5, "files": ["/x/a.gpkg", "/x/b.gpkg"]}],
            "output": "/x/out.osm.pbf",
        }
    )
    assert lines[0] == "Created: 2 nodes, 1 ways, 0 relations"
    assert lines[1] == "Modified: 0 nodes, 3 ways, 0 relations"
    assert "a.gpkg lines way 7: no nodes" in "\n".join(lines)
    assert "node 5: a.gpkg, b.gpkg" in "\n".join(lines)
    assert lines[-1] == "Extract: /x/out.osm.pbf"


# ------------------------------------------------------------ QGIS

qgis_core = pytest.importorskip("qgis.core")

pytestmark = pytest.mark.usefixtures("clean_project")


class Feedback(qgis_core.QgsProcessingFeedback):
    def __init__(self):
        super().__init__()
        self.warnings = []
        self.infos = []
        self.errors = []

    def reportError(self, text, fatal=False):  # noqa: N802
        self.errors.append(text)
        super().reportError(text, fatal)

    def pushWarning(self, text):  # noqa: N802
        self.warnings.append(text)
        super().pushWarning(text)

    def pushInfo(self, text):  # noqa: N802
        self.infos.append(text)
        super().pushInfo(text)


def _run(algorithm_id, parameters, feedback=None):
    import processing
    from qgis.core import QgsProcessingContext, QgsProject

    context = QgsProcessingContext()
    context.setProject(QgsProject.instance())
    return processing.run(algorithm_id, parameters, context=context, feedback=feedback or Feedback())


def _envelopes(recorded, kind):
    return [entry["envelope"] for entry in recorded() if "envelope" in entry and entry["envelope"]["kind"] == kind]


def _osm_gpkg(tmp_path, name="layers.gpkg", tags=None, extract=None):
    """A GeoPackage as osm-layers writes it (the fake compiler's writer)."""
    import importlib.util

    spec = importlib.util.spec_from_file_location("fake_cli_module", FAKE_CLI)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    path = tmp_path / name
    module.write_osm_layers(
        str(path), {"input": str(extract or MONACO), "tags": tags if tags is not None else FIELD_KEYS, "allTags": True}
    )
    return path


def _layer(path, table):
    from qgis.core import QgsVectorLayer

    layer = QgsVectorLayer(f"{path}|layername={table}", table, "ogr")
    assert layer.isValid()
    return layer


def _project_layers():
    from qgis.core import QgsProject

    return list(QgsProject.instance().mapLayers().values())


def test_extract_configures_layers_for_editing(fake, provider, tmp_path):
    from qgis.core import QgsRuleBasedRenderer

    from osm_tile_compiler_qgis import field_edit

    recorded = fake()
    gpkg = tmp_path / "osm.gpkg"
    _run("osmtilecompiler:extract_osm_layers", {"INPUT": MONACO, "TAGS": "highway, field:note", "OUTPUT": str(gpkg)})
    request = _envelopes(recorded, "osm_layers")[0]["request"]
    assert request["tags"] == FIELD_KEYS + ["highway"]
    assert request["allTags"] is True
    layers = _project_layers()
    assert sorted(layer.name() for layer in layers) == ["osm lines", "osm points"]  # no otc_* tables
    for layer in layers:
        assert layer.customProperty(field_edit.CONFIGURED)
        fields = layer.fields()
        status = fields.indexFromName("field:status")
        assert layer.editorWidgetSetup(status).type() == "ValueMap"
        values = [list(entry.values())[0] for entry in layer.editorWidgetSetup(status).config()["map"]]
        assert values[1:] == ["open", "closed", "blocked", "flooded", "damaged", "destroyed"]
        checked = layer.editorWidgetSetup(fields.indexFromName("field:checked"))
        assert checked.type() == "DateTime" and checked.config()["field_format"] == "yyyy-MM-dd"
        assert layer.editorWidgetSetup(fields.indexFromName("field:note")).type() == "TextEdit"
        assert layer.editorWidgetSetup(fields.indexFromName("field:team")).type() == "TextEdit"
        assert layer.attributeAlias(status) == "Status"
        assert layer.editFormConfig().readOnly(fields.indexFromName("osm_id"))
        renderer = layer.renderer()
        assert isinstance(renderer, QgsRuleBasedRenderer)
        filters = [rule.filterExpression() for rule in renderer.rootRule().children()]
        assert "\"field:status\" = 'flooded'" in filters
        assert renderer.rootRule().children()[-1].isElse()


def test_missing_field_columns_are_added_from_tags(qgis_app, plugin, tmp_path):
    from qgis.core import QgsProject

    gpkg = _osm_gpkg(tmp_path, tags=[])
    layer = _layer(gpkg, "lines")
    assert layer.fields().indexFromName("field:status") < 0
    QgsProject.instance().addMapLayer(layer)
    assert all(layer.fields().indexFromName(key) >= 0 for key in FIELD_KEYS)
    by_id = {feature["osm_id"]: feature for feature in layer.getFeatures()}
    # The original's field:status (in the tags JSON) is kept in the new column.
    assert by_id[201]["field:status"] == "open"
    assert by_id[202]["field:status"] in (None, qgis_core.NULL) or by_id[202]["field:status"].isNull()


def test_other_layers_are_left_alone(qgis_app, plugin, tmp_path):
    from qgis.core import QgsProject, QgsVectorLayer

    from osm_tile_compiler_qgis import field_edit

    layer = QgsVectorLayer("Point?crs=EPSG:4326&field=osm_id:integer", "plain", "memory")
    QgsProject.instance().addMapLayer(layer)
    assert not layer.customProperty(field_edit.CONFIGURED)


def test_field_status_qml():
    from qgis.core import QgsWkbTypes

    from osm_tile_compiler_qgis import field_edit

    qml = field_edit.field_status_qml(QgsWkbTypes.GeometryType.LineGeometry)
    assert "RuleRenderer" in qml and "field:status" in qml and "flooded" in qml


def test_field_status_style_converts(qgis_app, tmp_path):
    import yaml
    from qgis.core import QgsVectorLayer

    from osm_tile_compiler_qgis import field_edit
    from osm_tile_compiler_qgis.styles import write_layer_styles

    line = QgsVectorLayer("LineString?crs=EPSG:4326&field=field:status:string", "roads", "memory")
    line.setRenderer(field_edit.field_status_renderer(line.geometryType()))
    report = write_layer_styles([line], str(tmp_path / "styles.yml"))
    rules = yaml.safe_load((tmp_path / "styles.yml").read_text())["layers"][0]["style"]
    assert rules[0] == {"line": {"color": "#9e9e9e", "width": 1.32}}
    assert {rule["when"]["field:status"]: rule["line"]["color"] for rule in rules[1:]} == field_edit.STATUS_COLORS
    assert len(report["warnings"]) == 1 and "ELSE" in report["warnings"][0]


def test_set_field_status(fake, plugin, provider, tmp_path):
    from qgis.core import QgsProcessingException, QgsProject

    fake()
    gpkg = _osm_gpkg(tmp_path)
    layer = _layer(gpkg, "lines")
    QgsProject.instance().addMapLayer(layer)
    with pytest.raises(QgsProcessingException, match="Select"):
        _run("osmtilecompiler:set_field_status", {"INPUT": layer.id(), "STATUS": 3})
    target = [feature.id() for feature in layer.getFeatures() if feature["osm_id"] == 202]
    layer.selectByIds(target)
    result = _run(
        "osmtilecompiler:set_field_status",
        {"INPUT": layer.id(), "STATUS": 4, "CHECKED": "2026-12-01", "NOTE": "Water over the track", "TEAM": "B"},
    )
    assert result["COUNT"] == 1
    assert layer.isEditable() and layer.isModified()
    feature = layer.getFeature(target[0])
    assert feature["field:status"] == "flooded"
    assert feature["field:checked"] == "2026-12-01"
    assert feature["field:note"] == "Water over the track" and feature["field:team"] == "B"
    layer.undoStack().undo()
    assert (
        layer.getFeature(target[0])["field:note"] in (None, qgis_core.NULL)
        or not layer.getFeature(target[0])["field:note"]
    )
    layer.undoStack().redo()
    # Leave as it is: only the date changes (today by default).
    _run("osmtilecompiler:set_field_status", {"INPUT": layer.id(), "STATUS": 0})
    feature = layer.getFeature(target[0])
    assert feature["field:status"] == "flooded"
    assert feature["field:checked"] == time.strftime("%Y-%m-%d")
    assert layer.commitChanges()
    assert _layer(gpkg, "lines").getFeature(target[0])["field:status"] == "flooded"

    with pytest.raises(QgsProcessingException, match="YYYY-MM-DD"):
        _run("osmtilecompiler:set_field_status", {"INPUT": layer.id(), "STATUS": 1, "CHECKED": "1.12.2026"})


def test_set_field_status_refuses_other_layers(fake, provider):
    from qgis.core import QgsFeature, QgsProcessingException, QgsProject, QgsVectorLayer

    fake()
    layer = QgsVectorLayer("Point?crs=EPSG:4326&field=name:string", "plain", "memory")
    layer.dataProvider().addFeatures([QgsFeature(layer.fields())])
    QgsProject.instance().addMapLayer(layer)
    layer.selectAll()
    with pytest.raises(QgsProcessingException, match="not a layer written by Extract OSM layers"):
        _run("osmtilecompiler:set_field_status", {"INPUT": layer.id(), "STATUS": 1})


def _copy_extract(tmp_path):
    extract = tmp_path / "area.osm.pbf"
    shutil.copyfile(MONACO, extract)
    return extract


def test_apply_osm_edits(fake, plugin, provider, tmp_path):
    from qgis.core import QgsProject

    recorded = fake()
    extract = _copy_extract(tmp_path)
    first = _osm_gpkg(tmp_path, "a.gpkg", extract=extract)
    second = _osm_gpkg(tmp_path, "b.gpkg", extract=extract)
    lines = _layer(first, "lines")
    points = _layer(first, "points")
    QgsProject.instance().addMapLayers([lines, points])
    output = tmp_path / "edited.osm.pbf"
    change = tmp_path / "all.osc"
    upload = tmp_path / "upload.osc"
    html = tmp_path / "report.html"
    feedback = Feedback()
    result = _run(
        "osmtilecompiler:apply_osm_edits",
        {
            "EDITS": [lines.id(), points.id(), str(second)],
            "OUTPUT": str(output),
            "CHANGE": str(change),
            "UPLOAD_CHANGE": str(upload),
            "OUTPUT_HTML": str(html),
        },
        feedback,
    )
    request = _envelopes(recorded, "osm_edits")[0]["request"]
    assert request == {
        "extract": str(extract),
        "edits": [str(first), str(second)],
        "output": str(output),
        "changeOutput": str(change),
        "uploadChangeOutput": str(upload),
    }
    assert output.exists() and change.exists() and upload.exists()
    assert result["CHANGE"] == str(change) and result["UPLOAD_CHANGE"] == str(upload)
    report = json.loads(result["REPORT"])
    assert report["created"]["nodes"] == 1 and report["check"] == [] and report["extractChanged"] == []
    assert "Created: 1 nodes, 0 ways, 0 relations" in feedback.infos
    assert any("conflict" in text for text in feedback.infos + feedback.warnings)
    assert "osmType" in html.read_text()


def test_apply_osm_edits_warns_when_the_extract_changed(fake, provider, tmp_path):
    recorded = fake()
    extract = _copy_extract(tmp_path)
    gpkg = _osm_gpkg(tmp_path, extract=extract)
    with open(extract, "ab") as file:
        file.write(b"more")
    feedback = Feedback()
    result = _run(
        "osmtilecompiler:apply_osm_edits",
        {"EDITS": [str(gpkg)], "OUTPUT": str(tmp_path / "out.osm.pbf"), "DRY_RUN": True},
        feedback,
    )
    request = _envelopes(recorded, "osm_edits")[0]["request"]
    assert request["dryRun"] is True and request["extract"] == str(extract)
    assert not (tmp_path / "out.osm.pbf").exists()
    assert any("size changed" in text for text in feedback.warnings)
    assert any("not the one the layers were extracted from" in text for text in feedback.warnings)
    assert json.loads(result["REPORT"])["extractChanged"]


def test_apply_osm_edits_checks_before_running(fake, provider, tmp_path):
    from osgeo import ogr
    from qgis.core import QgsFeature, QgsGeometry, QgsProcessingException

    recorded = fake()
    extract = _copy_extract(tmp_path)
    gpkg = _osm_gpkg(tmp_path, extract=extract)
    lines = _layer(gpkg, "lines")
    bad = QgsFeature(lines.fields())
    bad.setGeometry(QgsGeometry.fromWkt("LINESTRING(7.42 43.73, 7.42 43.73)"))
    empty = QgsFeature(lines.fields())
    assert lines.dataProvider().addFeatures([bad, empty])[0]
    source = ogr.Open(str(gpkg), 1)
    table = source.CreateLayer("notes", source.GetLayer(0).GetSpatialRef(), ogr.wkbPoint)
    table.CreateField(ogr.FieldDefn("text", ogr.OFTString))
    feature = ogr.Feature(table.GetLayerDefn())
    feature.SetGeometry(ogr.CreateGeometryFromWkt("POINT (7.42 43.73)"))
    table.CreateFeature(feature)
    source = None

    feedback = Feedback()
    parameters = {"EDITS": [str(gpkg)], "OUTPUT": str(tmp_path / "out.osm.pbf")}
    with pytest.raises(QgsProcessingException, match="3 problem"):
        _run("osmtilecompiler:apply_osm_edits", parameters, feedback)
    assert not _envelopes(recorded, "osm_edits")
    text = "\n".join(feedback.warnings)
    assert "invalid geometry" in text and "no geometry" in text and "notes: the layer has no osm_type or osm_id" in text

    result = _run("osmtilecompiler:apply_osm_edits", dict(parameters, APPLY_ANYWAY=True), Feedback())
    assert len(json.loads(result["REPORT"])["check"]) == 3
    assert _envelopes(recorded, "osm_edits")


def test_check_keeps_quiet_about_invalid_originals(qgis_app, tmp_path):
    from qgis.core import QgsGeometry

    from osm_tile_compiler_qgis import field_edit

    gpkg = _osm_gpkg(tmp_path)
    bowtie = "POLYGON((7.40 43.70, 7.41 43.71, 7.41 43.70, 7.40 43.71, 7.40 43.70))"
    lines = _layer(gpkg, "lines")
    # An invalid geometry that came from OSM as it is: not the user's doing.
    from osgeo import ogr

    source = ogr.Open(str(gpkg), 1)
    table = source.CreateLayer("polygons", source.GetLayer(0).GetSpatialRef(), ogr.wkbMultiPolygon)
    table.CreateField(ogr.FieldDefn("osm_id", ogr.OFTInteger64))
    table.CreateField(ogr.FieldDefn("osm_type", ogr.OFTString))
    for osm_id in (301, 302):
        feature = ogr.Feature(table.GetLayerDefn())
        feature.SetField("osm_id", osm_id)
        feature.SetField("osm_type", "way")
        feature.SetGeometry(ogr.ForceToMultiPolygon(ogr.CreateGeometryFromWkt(bowtie)))
        table.CreateFeature(feature)
    source = None
    original = QgsGeometry.fromWkt(bowtie)
    connection = sqlite3.connect(gpkg)
    connection.execute(
        "INSERT INTO otc_original VALUES ('polygons', 'way', 301, '{}', ?, NULL)", (bytes(original.asWkb()),)
    )
    connection.commit()
    connection.close()
    problems = field_edit.check_edit_layers([gpkg])
    assert [(problem["layer"], problem["osmId"]) for problem in problems] == [("polygons", 302)]
    assert lines.isValid()


def test_apply_osm_edits_refuses_unsaved_edits(fake, provider, tmp_path):
    from qgis.core import QgsProcessingException, QgsProject

    fake()
    gpkg = _osm_gpkg(tmp_path, extract=_copy_extract(tmp_path))
    lines = _layer(gpkg, "lines")
    QgsProject.instance().addMapLayer(lines)
    lines.startEditing()
    first = next(lines.getFeatures())
    lines.changeAttributeValue(first.id(), lines.fields().indexFromName("field:note"), "x")
    feedback = Feedback()
    with pytest.raises(QgsProcessingException):
        _run(
            "osmtilecompiler:apply_osm_edits", {"EDITS": [lines.id()], "OUTPUT": str(tmp_path / "o.osm.pbf")}, feedback
        )
    assert any("Save the edits of lines first" in text for text in feedback.errors)
    lines.rollBack()


def test_apply_osm_edits_needs_the_kind(fake, provider):
    fake(FAKE_OTC_KINDS="compile_basemap,osm_layers")
    by_name = {algorithm.name(): algorithm for algorithm in provider.algorithms()}
    ok, why = by_name["apply_osm_edits"].canExecute()
    assert not ok and "osm_edits" in why
    for name in ("set_field_status", "new_job_from_template", "draw_statistical_rings"):
        assert by_name[name].canExecute() == (True, "")


# ------------------------------------------------------------ templates


SAR_SCHEMA = {
    "ipp": ("point", ["kind", "time", "note"]),
    "clues": ("point", ["kind", "time", "team", "note"]),
    "hazards_points": ("point", ["kind", "note"]),
    "tracks": ("line", ["team", "time"]),
    "hazards_lines": ("line", ["kind", "note"]),
    "assignments_lines": ("line", ["team", "task", "start", "end"]),
    "assignments_areas": ("polygon", ["team", "task", "start", "end"]),
    "segments": ("polygon", ["name", "status", "team", "pod", "priority"]),
    "rings": ("polygon", ["percent"]),
}
DISASTER_SCHEMA = {
    "damage": ("point", ["grade", "kind", "note", "photo"]),
    "sites": ("point", ["kind", "capacity", "note"]),
    "road_status": ("line", ["status", "note"]),
    "access": ("polygon", ["status"]),
}


@pytest.mark.parametrize(
    "choice,template,schema", [(0, "sar", SAR_SCHEMA), (1, "disaster", DISASTER_SCHEMA)], ids=["sar", "disaster"]
)
def test_new_job_from_template(fake, provider, tmp_path, choice, template, schema):
    import yaml
    from qgis.core import QgsCategorizedSymbolRenderer, QgsProject, QgsVectorLayer, QgsWkbTypes

    from osm_tile_compiler_qgis import templates

    fake()
    gpkg = tmp_path / "job.gpkg"
    result = _run("osmtilecompiler:new_job_from_template", {"TEMPLATE": choice, "NAME": "Job 7", "OUTPUT": str(gpkg)})
    assert result["OUTPUT"] == str(gpkg) and result["STYLES"] == str(tmp_path / "job-styles.yml")
    assert {item["table"]: item["geometry"] for item in templates.template_schema(template)} == {
        name: geometry for name, (geometry, _) in schema.items()
    }
    kinds = {"point": "Point", "line": "Line", "polygon": "Polygon"}
    for table, (geometry, columns) in schema.items():
        layer = QgsVectorLayer(f"{gpkg}|layername={table}", table, "ogr")
        assert layer.isValid(), table
        assert [field.name() for field in layer.fields()][1:] == columns
        assert QgsWkbTypes.geometryType(layer.wkbType()).name == kinds[geometry]
        # The style and form were saved in the GeoPackage as the default.
        spec = next(item for item in templates.TEMPLATES[template]["tables"] if item.name == table)
        assert layer.renderer().type() == {"single": "singleSymbol", "categorized": "categorizedSymbol"}[spec.style[0]]
        assert layer.editorWidgetSetup(1).type() == spec.fields[0].editor().type()
    group = QgsProject.instance().layerTreeRoot().findGroup("Job 7")
    assert group is not None and len(group.findLayers()) == len(schema)
    styles = yaml.safe_load(open(result["STYLES"]))
    assert [entry["id"] for entry in styles["layers"]] == list(schema)
    assert json.loads(result["REPORT"])["warnings"] == []

    by_table = {entry["id"]: entry["style"] for entry in styles["layers"]}
    if template == "sar":
        segments = _project_layer("segments")
        status = segments.fields().indexFromName("status")
        assert segments.editorWidgetSetup(status).type() == "ValueMap"
        assert isinstance(segments.renderer(), QgsCategorizedSymbolRenderer)
        assert segments.editorWidgetSetup(segments.fields().indexFromName("pod")).type() == "Range"
        assert by_table["segments"]["fill"]["color"]["match"] == "status"
        assert set(by_table["segments"]["fill"]["color"]["values"]) == {"assigned", "active", "searched", "cleared"}
        assert by_table["rings"]["label"]["text"] == "{percent}%"
        assert by_table["assignments_lines"]["label"]["text"] == "{team}: {task}"
        ipp = _project_layer("ipp")
        assert ipp.editorWidgetSetup(ipp.fields().indexFromName("time")).type() == "DateTime"
    else:
        damage = _project_layer("damage")
        assert damage.editorWidgetSetup(damage.fields().indexFromName("photo")).type() == "ExternalResource"
        assert by_table["damage"]["circle"]["color"]["values"]["destroyed"] == "#a50026"
        assert set(by_table["road_status"]["line"]["color"]["values"]) == {
            "open",
            "closed",
            "blocked",
            "flooded",
            "damaged",
            "destroyed",
        }
        assert by_table["sites"]["circle"]["color"]["match"] == "kind"


def _project_layer(table):
    from osm_tile_compiler_qgis.field_edit import layer_path_and_table

    for layer in _project_layers():
        if layer_path_and_table(layer)[1] == table:
            return layer
    raise AssertionError(table)


def test_statistical_rings(qgis_app):
    from qgis.core import QgsDistanceArea, QgsPointXY, QgsProject

    from osm_tile_compiler_qgis import templates

    rings = templates.ring_polygons(QgsPointXY(19.94, 50.06), [(25, 1.1), (50, 3), (75, 6.5), (95, 12)])
    assert [percent for percent, _ in rings] == [25, 50, 75, 95]
    measure = QgsDistanceArea()
    measure.setEllipsoid("WGS84")
    measure.setSourceCrs(qgis_core.QgsCoordinateReferenceSystem("EPSG:4326"), QgsProject.instance().transformContext())
    inner = 0.0
    import math

    for (percent, geometry), km in zip(rings, (1.1, 3, 6.5, 12)):
        assert geometry.isGeosValid()
        area = measure.measureArea(geometry) / 1e6
        expected = math.pi * (km**2) - inner
        assert abs(area - expected) / expected < 0.01, percent
        inner = math.pi * km**2
    assert rings[0][1].intersection(rings[1][1]).area() < 1e-12
    with pytest.raises(ValueError):
        templates.ring_polygons(QgsPointXY(0, 0), [(25, 2), (50, 1)])


def test_draw_statistical_rings_into_a_sar_job(fake, provider, tmp_path):
    from qgis.core import QgsFeature, QgsGeometry, QgsPointXY, QgsProcessingException, QgsProject, QgsVectorLayer

    fake()
    gpkg = tmp_path / "sar.gpkg"
    _run("osmtilecompiler:new_job_from_template", {"TEMPLATE": 0, "OUTPUT": str(gpkg)})
    ipp = _project_layer("ipp")
    rings = _project_layer("rings")
    feature = QgsFeature(ipp.fields())
    feature.setAttribute("kind", "ipp")
    feature.setGeometry(QgsGeometry.fromPointXY(QgsPointXY(20.0, 49.3)))
    assert ipp.dataProvider().addFeatures([feature])[0]
    result = _run(
        "osmtilecompiler:draw_statistical_rings",
        {"IPP": ipp.id(), "D25": 0.8, "D50": 2, "D75": 4, "D95": 9.5, "RINGS_LAYER": rings.id(), "OUTPUT": "memory:"},
    )
    out = result["OUTPUT"]
    out = out if isinstance(out, QgsVectorLayer) else QgsProject.instance().mapLayer(out) or QgsVectorLayer(out)
    assert sorted(f["percent"] for f in out.getFeatures()) == [25, 50, 75, 95]
    assert rings.isEditable() and rings.featureCount() == 4
    assert rings.commitChanges()
    assert sorted(f["percent"] for f in rings.getFeatures()) == [25, 50, 75, 95]
    with pytest.raises(QgsProcessingException, match="grow"):
        _run(
            "osmtilecompiler:draw_statistical_rings",
            {"IPP": ipp.id(), "D25": 3, "D50": 2, "D75": 4, "D95": 9.5, "OUTPUT": "memory:"},
        )
