# SPDX-License-Identifier: GPL-2.0-or-later
"""The input preview in a headless QGIS: what the layer checks find, each
tool's summary, the panel in the Processing dialog, the list at the top of
the run's log, and the dock's preview and layer list."""

import pytest

qgis_core = pytest.importorskip("qgis.core")

from conftest import MONACO  # noqa: E402

pytestmark = pytest.mark.usefixtures("clean_project")

AREA = "7.40,7.44,43.72,43.75 [EPSG:4326]"


def _layer(kind, name, wkts=("POINT(7.42 43.73)",), crs="EPSG:4326", fields="&field=name:string&field=kind:string"):
    from qgis.core import QgsFeature, QgsGeometry, QgsProject, QgsVectorLayer

    layer = QgsVectorLayer(f"{kind}?crs={crs}{fields}", name, "memory")
    features = []
    for wkt in wkts:
        feature = QgsFeature(layer.fields())
        if wkt:
            feature.setGeometry(QgsGeometry.fromWkt(wkt))
        features.append(feature)
    layer.dataProvider().addFeatures(features)
    layer.updateExtents()
    QgsProject.instance().addMapLayer(layer)
    return layer


def _context():
    from qgis.core import QgsProcessingContext, QgsProject

    context = QgsProcessingContext()
    context.setProject(QgsProject.instance())
    return context


def _summary(provider, name, parameters):
    algorithm = provider.algorithm(name).create()
    algorithm.initAlgorithm()
    return algorithm.preview_summary(parameters, _context())


def _item(summary, section_start, label):
    for section in summary.sections:
        if section.title.startswith(section_start):
            for item in section.items:
                if item.label == label:
                    return item
    raise AssertionError(f"no {label} in {section_start}: {summary.text()}")


# ------------------------------------------------------------------ layers


def test_describe_vector_layer_counts_the_area_and_finds_problems(qgis_app):
    from qgis.core import QgsRectangle

    from osm_tile_compiler_qgis.layer_inputs import describe_vector_layer, describe_vector_layers

    stations = _layer("Point", "My Stations", ("POINT(7.42 43.73)", "POINT(7.43 43.74)", "POINT(20 50)"))
    area = QgsRectangle(7.40, 43.72, 7.44, 43.75)
    info = describe_vector_layer(stations, "my_stations", 12, 14, area=area)
    assert info["geometry"] == "points" and info["features"] == 3 and info["features_in_area"] == "2"
    assert info["fields"] == ["name", "kind"] and info["crs"] == "EPSG:4326"
    assert "memory layer" in info["read_as"] and not info["problems"]

    stations.selectByIds([next(stations.getFeatures()).id()])
    assert any("not only the 1 selected" in note for note in describe_vector_layer(stations, "s")["notes"])

    far = _layer("Point", "Far", ("POINT(20 50)",))
    assert describe_vector_layer(far, "far", area=area)["features_in_area"] == "0"
    assert any(
        "none of its features is in the area" in p for p in describe_vector_layer(far, "far", area=area)["problems"]
    )

    projected = _layer("Point", "Projected", ("POINT(825990 5423750)",), crs="EPSG:3857")
    assert describe_vector_layer(projected, "p", area=area)["features_in_area"] == "1"

    empty = _layer("Polygon", "Empty", ())
    assert "it has no features" in describe_vector_layer(empty, "e")["problems"]

    table = _layer("None", "Table", ("",))
    assert any("no geometry" in p for p in describe_vector_layer(table, "t")["problems"])

    named = describe_vector_layers([stations, far], "Far=3-5")
    assert [(info["tile_layer"], info["min_zoom"], info["max_zoom"]) for info in named] == [
        ("my_stations", None, None),
        ("far", 3, 5),
    ]


def test_describe_layer_read_from_its_file(qgis_app, tmp_path):
    from qgis.core import QgsProject, QgsVectorFileWriter, QgsVectorLayer

    from osm_tile_compiler_qgis.layer_inputs import describe_vector_layer

    memory = _layer("Point", "src")
    path = str(tmp_path / "stations.gpkg")
    options = QgsVectorFileWriter.SaveVectorOptions()
    options.driverName = "GPKG"
    QgsVectorFileWriter.writeAsVectorFormatV3(memory, path, QgsProject.instance().transformContext(), options)
    layer = QgsVectorLayer(path, "Stations file", "ogr")
    QgsProject.instance().addMapLayer(layer)
    info = describe_vector_layer(layer, "stations")
    assert info["read_as"] == f"read from {path}"
    layer.startEditing()
    layer.changeAttributeValue(next(layer.getFeatures()).id(), 1, "changed")
    assert any("unsaved edits" in note for note in describe_vector_layer(layer, "stations")["notes"])
    layer.rollBack()
    layer.setSubsetString("name = 'x'")
    assert describe_vector_layer(layer, "stations")["read_as"].startswith("filtered, saved to a GeoPackage")


# ------------------------------------------------------------------ tools


def test_compile_summary_lists_layers_datasets_and_warnings(fake, provider, tmp_path):
    fake()
    stations = _layer("Point", "My Stations")
    far = _layer("Point", "Far away", ("POINT(20 50)",))
    summary = _summary(
        provider,
        "compile_basemap",
        {
            "INPUT": MONACO,
            "EXTENT": AREA,
            "EXCLUDE_LAYERS": "poi, housenumber",
            "LANGUAGES": "en,fr",
            "SAR": True,
            "SOURCES": 0,
            "DATA_LAYERS": [stations.id(), far.id()],
            "DATA_ZOOMS": "my_stations=12-13",
            "TILE_FORMAT": 1,
            "OUTPUT": str(tmp_path / "monaco.mbtiles"),
        },
    )
    assert not summary.errors
    assert _item(summary, "OSM data", "monaco.osm.pbf").state == "included"
    assert _item(summary, "Basemap layers", "poi").state == "left_out"
    assert _item(summary, "Basemap layers", "sar").state == "included"
    assert _item(summary, "Basemap layers", "Names").detail == "name and name:en, name:fr"
    assert _item(summary, "Supplemental datasets", "Ocean polygons").state == "left_out"
    station = _item(summary, "Project layers added as tile layers", "My Stations")
    assert "zooms 12 to 13" in station.detail and "1 in the area" in station.detail
    assert _item(summary, "Project layers added as tile layers", "Far away").state == "warning"
    text = summary.text()
    assert "Far away: none of its features is in the area" in text
    assert "MLT tiles cannot be drawn in QGIS" in text
    assert "not in the sources directory" in text


def test_compile_summary_errors_the_dialog_would_refuse(fake, provider, tmp_path):
    fake()
    summary = _summary(
        provider,
        "compile_basemap",
        {"MIN_ZOOM": 9, "MAX_ZOOM": 4, "SEARCH_INDEX": True, "SCHEMA": 2, "OUTPUT": str(tmp_path / "x.mbtiles")},
    )
    assert "The lowest zoom is above the highest" in summary.errors
    assert "A search index needs a PMTiles basemap (.pmtiles)" in summary.errors
    assert "Choose the custom schema's YAML file" in summary.errors
    assert _item(summary, "OSM data", "No OSM extract or region chosen yet").state == "warning"


def test_compile_summary_custom_schema_and_bad_zooms(fake, provider, tmp_path):
    fake()
    schema = tmp_path / "field.yml"
    schema.write_text("layers:\n- id: roads\n- id: huts\n")
    stations = _layer("Point", "Stations")
    summary = _summary(
        provider,
        "compile_basemap",
        {
            "AREA": "monaco",
            "SCHEMA": 2,
            "SCHEMA_FILE": str(schema),
            "LAYERS": "roads",
            "DATA_LAYERS": [stations.id()],
            "DATA_ZOOMS": "stations=nonsense",
        },
    )
    assert _item(summary, "OSM data", "Geofabrik region 'monaco'").state == "download"
    assert _item(summary, "Basemap layers (field.yml schema)", "huts").state == "left_out"
    assert any("NAME=MIN-MAX" in error for error in summary.errors)
    assert _item(summary, "Written", "Not chosen yet")


def test_data_layers_and_append_summaries(fake, provider, tmp_path):
    fake()
    stations = _layer("Point", "Stations")
    summary = _summary(provider, "data_layers_to_tiles", {"LAYERS": [stations.id()], "EXTENT": AREA})
    assert _item(summary, "Layers", "Stations").state == "included" and not summary.errors
    summary = _summary(provider, "data_layers_to_tiles", {})
    assert "Choose at least one vector layer" in summary.errors

    archive = tmp_path / "base.mbtiles"
    import sqlite3

    connection = sqlite3.connect(archive)
    connection.execute("CREATE TABLE metadata (name TEXT, value TEXT)")
    connection.execute(
        "INSERT INTO metadata VALUES ('json', ?), ('format', 'pbf'), ('minzoom', '0'), ('maxzoom', '14')",
        ('{"vector_layers": [{"id": "water"}, {"id": "stations"}]}',),
    )
    connection.commit()
    connection.close()
    summary = _summary(
        provider, "append_layers", {"ARCHIVE": str(archive), "LAYERS": [stations.id()], "OUTPUT": str(archive)}
    )
    assert _item(summary, "Archive read", "Layers it has").detail == "water, stations"
    assert any("'stations' is already a layer of the archive" in warning for warning in summary.warnings)
    assert "Write to a new archive, not over the one read" in summary.errors


def test_package_summary(fake, provider, tmp_path):
    fake()
    sectors = _layer("Polygon", "Sectors", ("POLYGON((7.41 43.72, 7.44 43.72, 7.44 43.75, 7.41 43.72))",))
    edits = tmp_path / "roads.gpkg"
    edits.write_bytes(b"x")
    summary = _summary(
        provider,
        "package_for_teams",
        {
            "INPUT": MONACO,
            "EXTENT": AREA,
            "EDITS": [str(edits)],
            "BASEMAP_LAYERS": [sectors.id()],
            "OVERLAY_LAYERS": [sectors.id()],
            "MBTILES": 1,
            "OUTPUT": str(tmp_path / "pkg"),
        },
    )
    assert any("both the basemap and the overlay" in error for error in summary.errors)
    assert _item(summary, "OSM edits applied first", "roads.gpkg").state == "included"
    assert _item(summary, "Basemap layers", "sar").state == "included"
    assert _item(summary, "Elevation rasters", "None").state == "left_out"
    written = {
        item.label for section in summary.sections if section.title.startswith("Written") for item in section.items
    }
    assert {"basemap.pmtiles", "overlay.pmtiles", "style/", "qgis/", "README.txt", "manifest.json"} <= written
    assert "compiled again" in _item(summary, "Written", "qgis/").detail

    summary = _summary(provider, "package_for_teams", {"OVERLAY_ONLY": True, "OUTPUT": str(tmp_path / "new")})
    assert "Give the package's area: an extent or a polygon layer" in summary.errors
    assert any("folder has no package yet" in warning for warning in summary.warnings)


def test_inputs_are_written_at_the_top_of_the_log(fake, provider, tmp_path):
    import processing
    from qgis.core import QgsProcessingFeedback

    fake()
    stations = _layer("Point", "Stations")

    class Recording(QgsProcessingFeedback):
        def __init__(self):
            super().__init__()
            self.messages = []

        def pushFormattedMessage(self, html, text):  # noqa: N802
            self.messages.append(text)

        def pushInfo(self, info):  # noqa: N802
            self.messages.append(info)

    feedback = Recording()
    processing.run(
        "osmtilecompiler:compile_basemap",
        {
            "INPUT": MONACO,
            "SOURCES": 2,
            "DATA_LAYERS": [stations.id()],
            "OUTPUT": str(tmp_path / "m.mbtiles"),
            "LOAD_OUTPUT": False,
        },
        context=_context(),
        feedback=feedback,
    )
    first = feedback.messages[0]
    assert first.startswith("What this compile will use")
    assert "Stations" in first and "monaco.osm.pbf" in first and "The ocean polygons are left out" in first


# ------------------------------------------------------------------ dialog


def _dialog(iface, algorithm_id, parameters):
    from processing.gui.AlgorithmDialog import AlgorithmDialog
    from qgis.core import QgsApplication

    algorithm = QgsApplication.processingRegistry().createAlgorithmById(algorithm_id)
    dialog = AlgorithmDialog(algorithm, False, iface.mainWindow())
    dialog.setParameters(parameters)
    return dialog


def _wait_for(app, condition, seconds=5.0):
    import time

    end = time.time() + seconds
    while time.time() < end:
        app.processEvents()
        if condition():
            return True
        time.sleep(0.02)
    return False


def test_dialog_panel_follows_the_parameters(fake, provider, iface, qgis_app, tmp_path):
    from qgis.PyQt.QtWidgets import QTextBrowser

    fake()
    stations = _layer("Point", "Field stations")
    dialog = _dialog(
        iface,
        "osmtilecompiler:compile_basemap",
        {"INPUT": MONACO, "EXTENT": AREA, "DATA_LAYERS": [stations.id()], "OUTPUT": str(tmp_path / "d.mbtiles")},
    )
    dialog.show()
    try:
        browser = dialog.findChild(QTextBrowser, "otcInputsPreview")
        assert browser is not None
        assert _wait_for(qgis_app, lambda: "Field stations" in browser.toPlainText())
        assert "monaco.osm.pbf" in browser.toPlainText() and "d.mbtiles" in browser.toPlainText()
        dialog.setParameters({"MIN_ZOOM": 10, "MAX_ZOOM": 5})
        assert _wait_for(qgis_app, lambda: "The lowest zoom is above the highest" in browser.toPlainText())
        # The panel is not a value the run gets.
        parameters = dialog.mainWidget().createProcessingParameters()
        assert parameters.get("INPUTS_PREVIEW") in (None, "")
    finally:
        dialog.close()
        dialog.deleteLater()


def test_dialog_panel_in_every_tool_with_inputs(fake, provider, iface, qgis_app):
    from qgis.PyQt.QtWidgets import QTextBrowser

    fake()
    for name in ("compile_basemap", "data_layers_to_tiles", "package_for_teams", "append_layers"):
        dialog = _dialog(iface, f"osmtilecompiler:{name}", {})
        dialog.show()
        try:
            browser = dialog.findChild(QTextBrowser, "otcInputsPreview")
            assert browser is not None, name
            assert _wait_for(qgis_app, lambda: "Listing" not in browser.toPlainText()), name
            assert "Could not list the inputs" not in browser.toPlainText(), (name, browser.toPlainText())
        finally:
            dialog.close()
            dialog.deleteLater()


def test_batch_dialog_and_qgis_process_style_runs_ignore_the_panel(fake, provider, iface):
    from processing.gui.BatchAlgorithmDialog import BatchAlgorithmDialog
    from qgis.core import QgsApplication

    fake()
    algorithm = QgsApplication.processingRegistry().createAlgorithmById("osmtilecompiler:data_layers_to_tiles")
    dialog = BatchAlgorithmDialog(algorithm, iface.mainWindow())
    dialog.close()
    dialog.deleteLater()
    parameter = algorithm.parameterDefinition("INPUTS_PREVIEW")
    assert parameter is not None and parameter.flags() & parameter.Flag.FlagOptional


# ------------------------------------------------------------------ dock


def test_dock_preview_and_project_layers(fake, plugin, qgis_app, tmp_path):
    from qgis.core import QgsProject
    from qgis.PyQt.QtCore import Qt

    fake()
    dock = plugin.dock
    stations = _layer("Point", "Field stations")
    _layer("Polygon", "Sectors", ())
    names = [dock.layer_list.item(i).text() for i in range(dock.layer_list.count())]
    assert names == ["Field stations", "Sectors"]
    dock.from_file.setChecked(True)
    dock.pbf.setFilePath(MONACO)
    dock.output.setFilePath(str(tmp_path / "dock.mbtiles"))
    for index in range(dock.layer_list.count()):
        dock.layer_list.item(index).setCheckState(Qt.CheckState.Checked)
    assert _wait_for(qgis_app, lambda: "Sectors: it has no features." in dock.preview.toPlainText())
    assert "Field stations" in dock.preview.toPlainText() and "dock.mbtiles" in dock.preview.toPlainText()

    request, _area = dock.build_request()
    assert [entry["layer"] for entry in request["dataLayers"]] == ["field_stations", "sectors"]
    assert all(entry["source"]["path"] for entry in request["dataLayers"])

    QgsProject.instance().removeMapLayer(stations.id())
    names = [dock.layer_list.item(i).text() for i in range(dock.layer_list.count())]
    assert names == ["Sectors"] and dock.checked_layer_ids()
