# SPDX-License-Identifier: GPL-2.0-or-later
"""The plugin in a headless QGIS: loading, the provider, every algorithm's
parameters, runs against the fake compiler, the dock and the locator."""

import json
import os

import pytest

qgis_core = pytest.importorskip("qgis.core")

from conftest import MONACO  # noqa: E402

pytestmark = pytest.mark.usefixtures("clean_project")


EXPECTED = {
    "compile_basemap": "compile_basemap",
    "download_datasets": "fetch_sources",
    "inspect_archive": "inspect",
    "verify_archive": "verify",
    "cut_area": "extract",
    "export_for_devices": "write_style_pack",
    "extract_osm_layers": "osm_layers",
    "osm_tag_census": "osm_tag_census",
    "update_extract": "update",
    "what_changed": "changed_area",
    "merge_extracts": "pbf_merge",
    "clip_extract": "pbf_clip",
    "extract_info": "pbf_info",
    "data_layers_to_tiles": "compile_data_layers",
    "tile_size_grid": "tile_size_grid",
    "package_for_teams": "compile_basemap",
    "dem_to_terrain": "dem",
    "contours_from_dem": "contours",
    "merge_dems": "raster_mosaic",
    "append_layers": "append_layers",
    "set_field_status": None,
    "apply_osm_edits": "osm_edits",
    "new_job_from_template": None,
    "draw_statistical_rings": None,
}
#: Tools that run no compiler job, so the compiler's capabilities never hide them.
NO_JOB = {name for name, kind in EXPECTED.items() if kind is None}


def test_plugin_loads_and_unloads(fake, iface):
    import osm_tile_compiler_qgis
    from qgis.core import QgsApplication

    fake()
    plugin = osm_tile_compiler_qgis.classFactory(iface)
    plugin.initGui()
    registry = QgsApplication.processingRegistry()
    provider = registry.providerById("osmtilecompiler")
    assert provider is not None and provider.name() == "OSM Tile Compiler"
    assert "0.7.0" in provider.longName()
    assert {algorithm.name() for algorithm in provider.algorithms()} == set(EXPECTED)
    assert iface.registerLocatorFilter.called
    assert iface.addDockWidget.called
    assert plugin.dock is not None and "0.7.0" in plugin.dock.backend_label.text()
    plugin.unload()
    assert registry.providerById("osmtilecompiler") is None
    assert iface.deregisterLocatorFilter.called


def test_algorithms_name_their_kinds(fake, provider):
    fake()
    for algorithm in provider.algorithms():
        assert (algorithm.KINDS[0] if algorithm.KINDS else None) == EXPECTED[algorithm.name()]
        ok, why = algorithm.canExecute()
        assert ok, (algorithm.name(), why)
        assert algorithm.shortHelpString()
        assert algorithm.icon() is not None


# ----------------------------------------------------------- parameters


def _memory_layer(kind, name):
    from qgis.core import QgsFeature, QgsGeometry, QgsProject, QgsVectorLayer

    layer = QgsVectorLayer(f"{kind}?crs=EPSG:4326&field=name:string", name, "memory")
    feature = QgsFeature(layer.fields())
    feature.setAttributes(["x"])
    if kind == "Polygon":
        feature.setGeometry(
            QgsGeometry.fromWkt("POLYGON((7.41 43.72, 7.44 43.72, 7.44 43.75, 7.41 43.75, 7.41 43.72))")
        )
    else:
        feature.setGeometry(QgsGeometry.fromWkt("POINT(7.42 43.73)"))
    layer.dataProvider().addFeatures([feature])
    QgsProject.instance().addMapLayer(layer)
    return layer


def sample_parameters(algorithm, tmp_path):
    """Valid values for every parameter of ``algorithm``."""
    from qgis.core import (
        QgsProcessingParameterBoolean,
        QgsProcessingParameterEnum,
        QgsProcessingParameterExtent,
        QgsProcessingParameterFeatureSink,
        QgsProcessingParameterFeatureSource,
        QgsProcessingParameterFile,
        QgsProcessingParameterFileDestination,
        QgsProcessingParameterFolderDestination,
        QgsProcessingParameterMultipleLayers,
        QgsProcessingParameterNumber,
        QgsProcessingParameterString,
        QgsProcessingParameterVectorLayer,
    )

    archive = tmp_path / "in.pmtiles"
    archive.write_bytes(b"PMTiles")
    change = tmp_path / "changes.osc.gz"
    change.write_bytes(b"x")
    values = {}
    for definition in algorithm.parameterDefinitions():
        name = definition.name()
        if isinstance(definition, QgsProcessingParameterFileDestination):
            extension = definition.defaultFileExtension() or "out"
            values[name] = str(tmp_path / f"{algorithm.name()}-{name.lower()}.{extension}")
        elif isinstance(definition, QgsProcessingParameterFeatureSink):
            values[name] = "TEMPORARY_OUTPUT"
        elif isinstance(definition, QgsProcessingParameterFolderDestination):
            values[name] = str(tmp_path / f"{algorithm.name()}-folder")
        elif isinstance(definition, QgsProcessingParameterFile):
            text = definition.fileFilter() + " " + (definition.extension() or "")
            if "pbf" in text:
                values[name] = MONACO
            elif "pmtiles" in text or "mbtiles" in text:
                values[name] = str(archive)
            elif definition.behavior() == qgis_core.Qgis.ProcessingFileParameterBehavior.Folder:
                values[name] = str(tmp_path)
            elif definition.flags() & qgis_core.Qgis.ProcessingParameterFlag.Optional:
                continue
            else:
                values[name] = str(archive)
        elif isinstance(definition, QgsProcessingParameterExtent):
            values[name] = "7.40,7.44,43.72,43.75 [EPSG:4326]"
        elif isinstance(definition, QgsProcessingParameterFeatureSource):
            if qgis_core.Qgis.ProcessingSourceType.VectorPoint in definition.dataTypes():
                values[name] = _memory_layer("Point", "point").id()
            else:
                values[name] = _memory_layer("Polygon", "area").id()
        elif isinstance(definition, QgsProcessingParameterVectorLayer):
            if definition.flags() & qgis_core.Qgis.ProcessingParameterFlag.Optional:
                continue
            values[name] = _memory_layer("Point", "layer").id()
        elif isinstance(definition, QgsProcessingParameterMultipleLayers):
            if definition.layerType() == qgis_core.Qgis.ProcessingSourceType.File:
                values[name] = [MONACO, MONACO] if name == "INPUTS" else [str(change)]
            else:
                values[name] = [_memory_layer("Point", "stations").id()]
        elif isinstance(definition, QgsProcessingParameterString):
            values[name] = "" if definition.flags() & qgis_core.Qgis.ProcessingParameterFlag.Optional else str(archive)
        elif isinstance(
            definition, (QgsProcessingParameterEnum, QgsProcessingParameterNumber, QgsProcessingParameterBoolean)
        ):
            values[name] = definition.defaultValue()
            if values[name] is None and isinstance(definition, QgsProcessingParameterNumber):
                values[name] = 1.0
    return values


def test_every_algorithm_validates(fake, provider, tmp_path):
    from qgis.core import QgsProcessingContext, QgsProject

    fake()
    context = QgsProcessingContext()
    context.setProject(QgsProject.instance())
    for algorithm in provider.algorithms():
        parameters = sample_parameters(algorithm, tmp_path)
        assert parameters, algorithm.name()
        ok, message = algorithm.checkParameterValues(parameters, context)
        assert ok, (algorithm.name(), message)
        for definition in algorithm.parameterDefinitions():
            assert definition.description(), (algorithm.name(), definition.name())
        missing = {}
        mandatory = [
            d
            for d in algorithm.parameterDefinitions()
            if not d.flags() & qgis_core.Qgis.ProcessingParameterFlag.Optional and d.defaultValue() is None
        ]
        if mandatory:
            assert not algorithm.checkParameterValues(missing, context)[0], algorithm.name()


def test_capabilities_gate_algorithms(fake, provider):
    from osm_tile_compiler_qgis import settings
    from qgis.core import QgsSettings

    fake(FAKE_OTC_KINDS="compile_basemap,inspect,verify,extract")
    by_name = {algorithm.name(): algorithm for algorithm in provider.algorithms()}
    assert by_name["compile_basemap"].canExecute()[0]
    ok, why = by_name["extract_osm_layers"].canExecute()
    assert not ok and "osm_layers" in why and "0.7.0" in why
    assert "Not available" in by_name["extract_osm_layers"].shortHelpString()
    QgsSettings().setValue(settings.PREFIX + settings.HIDE_UNSUPPORTED, True)
    try:
        provider.refreshAlgorithms()
        settings.clear_cache()
        names = {algorithm.name() for algorithm in provider.algorithms()}
        assert names == {"compile_basemap", "inspect_archive", "verify_archive", "cut_area"} | NO_JOB
    finally:
        QgsSettings().setValue(settings.PREFIX + settings.HIDE_UNSUPPORTED, False)
        provider.refreshAlgorithms()


def test_missing_compiler_explains_install(qgis_app, provider, monkeypatch, tmp_path):
    from osm_tile_compiler_qgis import settings
    from osm_tile_compiler_qgis.backend import BackendConfig

    import osm_tile_compiler_qgis.backend as backend_module

    monkeypatch.setattr(backend_module, "load_module", lambda: None)
    monkeypatch.setattr(settings, "CONFIG_OVERRIDE", BackendConfig(compiler_path=str(tmp_path / "missing")))
    settings.clear_cache()
    ok, why = provider.algorithms()[0].canExecute()
    assert not ok and "not installed" in why and "never downloads" in why
    settings.clear_cache()


# ------------------------------------------------------------- runs


def _run(algorithm_id, parameters, feedback=None):
    import processing
    from qgis.core import QgsProcessingContext, QgsProcessingFeedback, QgsProject

    context = QgsProcessingContext()
    context.setProject(QgsProject.instance())
    return processing.run(algorithm_id, parameters, context=context, feedback=feedback or QgsProcessingFeedback())


def _envelopes(recorded, kind=None):
    return [
        entry["envelope"]
        for entry in recorded()
        if "envelope" in entry and (kind is None or entry["envelope"]["kind"] == kind)
    ]


def test_run_new_kinds_with_fake(fake, provider, tmp_path):
    from qgis.core import QgsProject, QgsVectorLayer

    recorded = fake()
    gpkg = tmp_path / "layers.gpkg"
    result = _run(
        "osmtilecompiler:extract_osm_layers",
        {
            "INPUT": MONACO,
            "FILTERS": "highway\namenity=shelter|hut,access!=private",
            "EXTENT": "7.40,7.44,43.72,43.75 [EPSG:4326]",
            "OUTPUT": str(gpkg),
        },
    )
    assert result["OUTPUT"] == str(gpkg)
    request = _envelopes(recorded, "osm_layers")[0]["request"]
    assert request["filters"] == ["highway", "amenity=shelter|hut,access!=private"]
    assert request["bounds"] == {"west": 7.40, "south": 43.72, "east": 7.44, "north": 43.75}
    assert request["geometry"] == ["point", "line", "polygon"]
    assert request["tags"][:4] == ["field:status", "field:checked", "field:note", "field:team"]
    assert request["allTags"] is True
    loaded = [layer for layer in QgsProject.instance().mapLayers().values() if isinstance(layer, QgsVectorLayer)]
    assert sorted(layer.name() for layer in loaded) == ["layers lines", "layers points"]
    assert all(layer.isValid() for layer in loaded)
    assert sum(layer.featureCount() for layer in loaded) == 3

    grid = tmp_path / "grid.geojson"
    archive = tmp_path / "in.pmtiles"
    archive.write_bytes(b"PMTiles")
    _run("osmtilecompiler:tile_size_grid", {"INPUT": str(archive), "OUTPUT": str(grid)})
    assert any(layer.name() == "Tile sizes" for layer in QgsProject.instance().mapLayers().values())

    html = tmp_path / "info.html"
    result = _run("osmtilecompiler:extract_info", {"INPUT": MONACO, "OUTPUT_HTML": str(html)})
    assert json.loads(result["REPORT"])["nodes"] == 30000
    assert "30000" in html.read_text()

    _run("osmtilecompiler:osm_tag_census", {"INPUT": MONACO, "KEY": "highway", "TOP": 5})
    assert _envelopes(recorded, "osm_tag_census")[0]["request"] == {"input": MONACO, "key": "highway", "top": 5}

    merged = tmp_path / "merged.osm.pbf"
    _run("osmtilecompiler:merge_extracts", {"INPUTS": [MONACO, MONACO], "OUTPUT": str(merged)})
    assert _envelopes(recorded, "pbf_merge")[0]["request"] == {"inputs": [MONACO, MONACO], "output": str(merged)}

    polygon = _memory_layer("Polygon", "area")
    clipped = tmp_path / "clip.osm.pbf"
    _run(
        "osmtilecompiler:clip_extract",
        {"INPUT": MONACO, "POLYGON": polygon.id(), "FILTERS": "building", "OUTPUT": str(clipped)},
    )
    request = _envelopes(recorded, "pbf_clip")[0]["request"]
    with open(request["polygon"]) as file:
        assert json.load(file)["features"][0]["geometry"]["type"] == "Polygon"
    assert request["filters"] == ["building"] and "bounds" not in request

    change = tmp_path / "a.osc.gz"
    change.write_bytes(b"x")
    _run(
        "osmtilecompiler:what_changed",
        {"INPUT": MONACO, "CHANGES": [str(change)], "OUTPUT": str(tmp_path / "changed.geojson")},
    )
    assert _envelopes(recorded, "changed_area")[0]["request"]["changes"] == [str(change)]


def test_compile_request_from_parameters(fake, provider, tmp_path):
    recorded = fake()
    stations = _memory_layer("Point", "My Stations")
    polygon = _memory_layer("Polygon", "area")
    output = tmp_path / "monaco.mbtiles"
    _run(
        "osmtilecompiler:compile_basemap",
        {
            "INPUT": MONACO,
            "EXTENT": "7.40,7.44,43.72,43.75 [EPSG:4326]",
            "POLYGON": polygon.id(),
            "AREA_ONLY": True,
            "MIN_ZOOM": 3,
            "MAX_ZOOM": 13,
            "SOURCES": 2,
            "EXCLUDE_LAYERS": "poi, housenumber",
            "LANGUAGES": "en,fr",
            "SAR": True,
            "DATA_LAYERS": [stations.id()],
            "DATA_ZOOMS": "my_stations=12-13",
            "OUTPUT": str(output),
            "LOAD_OUTPUT": False,
        },
    )
    request = _envelopes(recorded, "compile_basemap")[0]["request"]
    assert request["inputPbf"] == MONACO and request["output"] == str(output) and request["format"] == "mbtiles"
    assert request["omitSources"] == ["water_polygons", "natural_earth", "lake_centerlines"]
    assert request["area"]["bounds"] == {"west": 7.40, "south": 43.72, "east": 7.44, "north": 43.75}
    assert request["area"]["read"] == "near_area" and request["area"]["polygon"].endswith(".geojson")
    assert request["zoom"] == {"min": 3, "max": 13}
    assert request["layers"] == {"except": ["poi", "housenumber"]}
    assert request["languages"] == ["en", "fr"] and request["sar"] is True
    data = request["dataLayers"][0]
    assert data["layer"] == "my_stations" and (data["min_zoom"], data["max_zoom"]) == (12, 13)
    assert data["source"]["path"].endswith(".gpkg") and os.path.isfile(
        data["source"]["path"]
    ), "memory layer saved to a GeoPackage"


def test_compile_area_name_fetches_extract_first(fake, provider, tmp_path):
    recorded = fake()
    _run(
        "osmtilecompiler:compile_basemap",
        {"AREA": "monaco", "SOURCES": 2, "OUTPUT": str(tmp_path / "m.mbtiles"), "LOAD_OUTPUT": False},
    )
    kinds = [envelope["kind"] for envelope in _envelopes(recorded)]
    assert kinds == ["fetch_extract", "compile_basemap"]
    assert _envelopes(recorded, "compile_basemap")[0]["request"]["inputPbf"].endswith("fake.osm.pbf")


def test_cancel_from_processing_feedback(fake, provider, tmp_path):
    from qgis.core import QgsProcessingException, QgsProcessingFeedback

    fake(FAKE_OTC_BEHAVIOR="slow")

    class Cancelling(QgsProcessingFeedback):
        def setProgressText(self, text):  # noqa: N802
            super().setProgressText(text)
            self.cancel()

    with pytest.raises(QgsProcessingException) as raised:
        _run("osmtilecompiler:extract_info", {"INPUT": MONACO}, feedback=Cancelling())
    assert "Cancelled" in str(raised.value)


def test_job_failure_is_a_processing_error(fake, provider):
    from qgis.core import QgsProcessingException

    fake(FAKE_OTC_BEHAVIOR="fail")
    with pytest.raises(QgsProcessingException) as raised:
        _run("osmtilecompiler:extract_info", {"INPUT": MONACO})
    assert "fake failure" in str(raised.value) and "read_osm" in str(raised.value)


def test_export_for_devices(fake, provider, tmp_path):
    recorded = fake()
    archive = tmp_path / "monaco.pmtiles"
    archive.write_bytes(b"PMTiles")
    folder = tmp_path / "device"
    _run("osmtilecompiler:export_for_devices", {"INPUT": str(archive), "LANGUAGES": "uk", "OUTPUT": str(folder)})
    assert (folder / "monaco.pmtiles").exists() and (folder / "style" / "style.json").exists()
    request = _envelopes(recorded, "write_style_pack")[0]["request"]
    assert request["archiveUrl"] == "pmtiles://monaco.pmtiles" and request["languages"] == ["uk"]


# ------------------------------------------------------- dock, locator


def test_dock_builds_compile_request(fake, plugin, tmp_path):
    fake()
    dock = plugin.dock
    dock.pbf.setFilePath(MONACO)
    dock.output.setFilePath(str(tmp_path / "dock.mbtiles"))
    dock.min_zoom.setValue(2)
    dock.max_zoom.setValue(12)
    request, area = dock.build_request()
    assert area is None
    assert request["inputPbf"] == MONACO and request["zoom"] == {"min": 2, "max": 12}
    assert request["format"] == "mbtiles"
    dock.from_area.setChecked(True)
    dock.area_name.setText("monaco")
    request, area = dock.build_request()
    assert area == "monaco" and request["inputPbf"] is None


def test_dock_compile_task_runs(fake, plugin, tmp_path):
    from osm_tile_compiler_qgis import settings
    from osm_tile_compiler_qgis.gui.dock import CompileTask

    recorded = fake()
    dock = plugin.dock
    dock.pbf.setFilePath(MONACO)
    dock.output.setFilePath(str(tmp_path / "task.mbtiles"))
    request, area = dock.build_request()
    task = CompileTask(settings.get_backend(), request, area)
    messages = []
    task.message.connect(messages.append)
    assert task.run(), task.error
    assert task.style and "qml" in task.style
    assert "Stage read_osm" in messages
    assert [envelope["kind"] for envelope in _envelopes(recorded)] == ["compile_basemap"]


def test_dock_share_to_phones(fake, plugin, tmp_path):
    fake()
    archive = tmp_path / "monaco.pmtiles"
    archive.write_bytes(b"PMTiles")
    dock = plugin.dock
    dock.share_archive.setFilePath(str(archive))
    dock.share_button.setChecked(True)
    try:
        assert "192.168.1.20" in dock.share_url.text() and "/maps/monaco" in dock.share_url.text()
    finally:
        dock.share_button.setChecked(False)
    assert dock.share_url.text() == "Not sharing"


def test_locator_search_with_fake(fake, qgis_app, iface, tmp_path, monkeypatch):
    from osm_tile_compiler_qgis import settings
    from osm_tile_compiler_qgis.locator import OsmSearchFilter
    from qgis.core import QgsFeedback, QgsLocatorContext

    fake()
    index = tmp_path / "monaco-search.idx"
    index.write_bytes(b"idx")
    monkeypatch.setattr(settings, "text", lambda key: str(index) if key == settings.SEARCH_INDEX else "")
    locator = OsmSearchFilter(iface)
    locator.prepare("monte", QgsLocatorContext())
    results = []
    clone = locator.clone()
    clone.resultFetched.connect(results.append)
    clone.fetchResults("monte", QgsLocatorContext(), QgsFeedback())
    assert results and results[0].displayString == "Monte-Carlo, Monaco"
    locator.triggerResult(results[0])
