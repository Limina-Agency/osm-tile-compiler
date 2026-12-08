# SPDX-License-Identifier: GPL-2.0-or-later
"""Package for teams, the terrain tools and "Append layers to archive" in a
headless QGIS against the fake compiler; the terrain layer's XYZ URI and
heights; capabilities gating."""

import json
import os
import sys
import types

import pytest

qgis_core = pytest.importorskip("qgis.core")

from conftest import MONACO, REPO  # noqa: E402
from test_qgis_headless import _envelopes, _memory_layer, _run  # noqa: E402

DEM = os.path.join(REPO, "osm-tile-compiler", "tests", "fixtures", "pl1992-dem.tif")
BOX = {"west": 7.40, "south": 43.72, "east": 7.44, "north": 43.75}
EXTENT = "7.40,7.44,43.72,43.75 [EPSG:4326]"

pytestmark = pytest.mark.usefixtures("clean_project")


@pytest.fixture(autouse=True)
def stop_servers(monkeypatch):
    # No .aux.xml beside the DEM fixture.
    monkeypatch.setenv("GDAL_PAM_ENABLED", "NO")
    yield
    from osm_tile_compiler_qgis import serving

    serving.shutdown()


def _kinds(recorded):
    out = []
    for envelope in _envelopes(recorded):
        kind = envelope["kind"]
        if kind == "style" and envelope["request"].get("format") == "qml":
            kind = "style:qml"
        out.append(kind)
    return out


def _layers():
    from qgis.core import QgsProject

    return list(QgsProject.instance().mapLayers().values())


# ------------------------------------------------------------ package


def _package_parameters(tmp_path, **changes):
    sectors = _memory_layer("Polygon", "Sectors")
    huts = _memory_layer("Point", "Huts")
    edits = tmp_path / "roads.gpkg"
    edits.write_bytes(b"gpkg")
    styles = tmp_path / "styles.yml"
    styles.write_text("layers:\n  - id: sectors\n    style:\n      fill: {color: '#ff000040'}\n")
    parameters = {
        "NAME": "Valley search",
        "EXTENT": EXTENT,
        "INPUT": MONACO,
        "EDITS": [str(edits)],
        "BASEMAP_LAYERS": [huts.id()],
        "OVERLAY_LAYERS": [sectors.id()],
        "DEMS": [DEM],
        "ELLIPSOIDAL": True,
        "BLEND": 120,
        "LAYER_STYLES": str(styles),
        "OUTPUT": str(tmp_path / "package"),
    }
    parameters.update(changes)
    return parameters, sectors


def test_package_for_teams_runs_every_step(fake, provider, tmp_path):
    from qgis.core import QgsRasterLayer, QgsVectorTileLayer

    recorded = fake()
    parameters, _ = _package_parameters(tmp_path)
    result = _run("osmtilecompiler:package_for_teams", parameters)
    folder = tmp_path / "package"
    assert result["OUTPUT"] == str(folder) and result["MANIFEST"] == str(folder / "manifest.json")
    assert _kinds(recorded) == [
        "pbf_info",
        "osm_edits",
        "compile_basemap",
        "compile_data_layers",
        "dem",
        "contours",
        "write_style_pack",
        "style",
        "style:qml",
        "style:qml",
    ]
    compile_request = _envelopes(recorded, "compile_basemap")[0]["request"]
    assert compile_request["area"] == {"bounds": BOX} and compile_request["sar"] is True
    assert [entry["layer"] for entry in compile_request["dataLayers"]] == ["huts"]
    assert compile_request["inputPbf"] == _envelopes(recorded, "osm_edits")[0]["request"]["output"]
    overlay = _envelopes(recorded, "compile_data_layers")[0]["request"]
    assert [entry["layer"] for entry in overlay["dataLayers"]] == ["sectors"]
    assert overlay["dataLayers"][0]["source"]["path"].endswith(".gpkg")
    dem = _envelopes(recorded, "dem")[0]["request"]
    assert dem["sources"] == [{"path": DEM, "verticalDatum": "ellipsoidal"}] and dem["blendWidth"] == 120.0
    manifest = json.loads(result["REPORT"])
    assert manifest["name"] == "Valley search" and manifest["steps"]["overlay"] == "built"
    assert (folder / "qgis" / "basemap.mbtiles").exists() and (folder / "layer-styles.yml").exists()
    tiles = [layer for layer in _layers() if isinstance(layer, QgsVectorTileLayer)]
    assert sorted(layer.name() for layer in tiles) == ["Valley search basemap", "Valley search overlay"]
    terrain = [layer for layer in _layers() if isinstance(layer, QgsRasterLayer)]
    assert len(terrain) == 1 and "interpretation=terrariumterrain" in terrain[0].source()


def test_package_overlay_rerun_rebuilds_only_overlay(fake, provider, tmp_path):
    from qgis.core import QgsFeature, QgsGeometry

    recorded = fake()
    parameters, sectors = _package_parameters(tmp_path, LOAD_OUTPUT=False)
    _run("osmtilecompiler:package_for_teams", parameters)
    first = len(_envelopes(recorded))
    # The same inputs again: nothing but the styles.
    _run("osmtilecompiler:package_for_teams", parameters)
    assert _kinds(recorded)[first:] == ["style", "style:qml", "style:qml"]
    second = len(_envelopes(recorded))
    # A new sector: the overlay and the styles.
    feature = QgsFeature(sectors.fields())
    feature.setAttributes(["y"])
    feature.setGeometry(QgsGeometry.fromWkt("POLYGON((7.42 43.73, 7.43 43.73, 7.43 43.74, 7.42 43.73))"))
    sectors.dataProvider().addFeatures([feature])
    result = _run("osmtilecompiler:package_for_teams", parameters)
    assert _kinds(recorded)[second:] == ["compile_data_layers", "style", "style:qml", "style:qml"]
    assert json.loads(result["REPORT"])["steps"] == {"basemap": "kept", "overlay": "built", "terrain": "kept"}
    third = len(_envelopes(recorded))
    # "Overlay only" with no extract given.
    parameters = dict(parameters, OVERLAY_ONLY=True)
    parameters.pop("INPUT")
    _run("osmtilecompiler:package_for_teams", parameters)
    assert _kinds(recorded)[third:] == ["compile_data_layers", "style", "style:qml", "style:qml"]


def test_package_refuses_unsaved_edits(fake, provider, tmp_path):
    from qgis.core import QgsFeature, QgsProcessingException, QgsProcessingFeedback, QgsProject, QgsVectorLayer

    fake()
    from osgeo import ogr

    gpkg = str(tmp_path / "edits.gpkg")
    source = ogr.GetDriverByName("GPKG").CreateDataSource(gpkg)
    source.CreateLayer("lines", None, ogr.wkbLineString)
    source = None
    layer = QgsVectorLayer(f"{gpkg}|layername=lines", "lines", "ogr")
    QgsProject.instance().addMapLayer(layer)
    layer.startEditing()
    layer.addFeature(QgsFeature(layer.fields()))
    parameters, _ = _package_parameters(tmp_path, EDITS=[gpkg])
    errors = []

    class Feedback(QgsProcessingFeedback):
        def reportError(self, text, fatal=False):  # noqa: N802
            errors.append(text)

    try:
        with pytest.raises(QgsProcessingException):
            _run("osmtilecompiler:package_for_teams", parameters, feedback=Feedback())
        assert any("unsaved edits" in text for text in errors), errors
    finally:
        layer.rollBack()


def test_package_needs_an_area(fake, provider, tmp_path):
    from qgis.core import QgsProcessingContext, QgsProject

    fake()
    algorithm = provider.algorithm("package_for_teams")
    context = QgsProcessingContext()
    context.setProject(QgsProject.instance())
    ok, message = algorithm.checkParameterValues({"INPUT": MONACO, "OUTPUT": str(tmp_path)}, context)
    assert not ok and "area" in message
    ok, message = algorithm.checkParameterValues({"EXTENT": EXTENT, "OUTPUT": str(tmp_path)}, context)
    assert not ok and "extract" in message


def test_package_converts_qgis_styles(fake, provider, tmp_path, monkeypatch):
    recorded = fake()
    calls = []

    def write_layer_styles(layers, path, names=None):
        calls.append(([layer.name() for layer in layers], names))
        with open(path, "w") as file:
            file.write("layers:\n  - id: sectors\n")

    styles = types.ModuleType("osm_tile_compiler_qgis.styles")
    convert = types.ModuleType("osm_tile_compiler_qgis.styles.convert")
    convert.write_layer_styles = write_layer_styles
    styles.convert = convert
    monkeypatch.setitem(sys.modules, "osm_tile_compiler_qgis.styles", styles)
    monkeypatch.setitem(sys.modules, "osm_tile_compiler_qgis.styles.convert", convert)
    parameters, _ = _package_parameters(
        tmp_path, LAYER_STYLES=None, CONVERT_STYLES=True, DEMS=None, EDITS=None, LOAD_OUTPUT=False
    )
    _run("osmtilecompiler:package_for_teams", parameters)
    assert calls and calls[0][0] == ["Huts", "Sectors"] and sorted(calls[0][1].values()) == ["huts", "sectors"]
    style = [env["request"] for env in _envelopes(recorded, "style") if "format" not in env["request"]][0]
    assert style["layerStyles"].endswith("layer-styles.yml")


def test_package_without_style_converter(fake, provider, tmp_path, monkeypatch):
    from qgis.core import QgsProcessingFeedback

    recorded = fake()
    monkeypatch.setitem(sys.modules, "osm_tile_compiler_qgis.styles.convert", None)
    warnings = []

    class Feedback(QgsProcessingFeedback):
        def pushWarning(self, text):  # noqa: N802
            warnings.append(text)

    parameters, _ = _package_parameters(
        tmp_path, LAYER_STYLES=None, CONVERT_STYLES=True, DEMS=None, EDITS=None, LOAD_OUTPUT=False
    )
    _run("osmtilecompiler:package_for_teams", parameters, feedback=Feedback())
    assert any("cannot convert QGIS styles" in text for text in warnings)
    style = [env["request"] for env in _envelopes(recorded, "style") if "format" not in env["request"]][0]
    assert "layerStyles" not in style


# ------------------------------------------------------------ terrain


def test_dem_to_terrain_request_and_elevation_layer(fake, provider, tmp_path):
    from qgis.core import QgsCoordinateReferenceSystem, QgsCoordinateTransform, QgsPointXY, QgsProject, QgsRasterLayer

    recorded = fake()
    output = tmp_path / "terrain.pmtiles"
    _run(
        "osmtilecompiler:dem_to_terrain",
        {
            "DEMS": [DEM, DEM],
            "VERTICAL_DATUMS": "ellipsoidal, orthometric",
            "BLEND": 80,
            "MAX_ZOOM": 12,
            "EXTENT": EXTENT,
            "OUTPUT": str(output),
        },
    )
    request = _envelopes(recorded, "dem")[0]["request"]
    assert request == {
        "sources": [{"path": DEM, "verticalDatum": "ellipsoidal"}, {"path": DEM}],
        "output": str(output),
        "minZoom": 0,
        "maxZoom": 12,
        "bounds": BOX,
        "blendWidth": 80.0,
    }
    layers = [layer for layer in _layers() if isinstance(layer, QgsRasterLayer)]
    assert len(layers) == 1
    layer = layers[0]
    source = layer.source()
    assert "interpretation=terrariumterrain" in source and "type=xyz" in source and "tilePixelRatio=2" in source
    assert layer.isValid() and layer.dataProvider().bandCount() == 1
    assert layer.dataProvider().dataType(1) == qgis_core.Qgis.DataType.Float32
    point = QgsCoordinateTransform(
        QgsCoordinateReferenceSystem("EPSG:4326"), layer.crs(), QgsProject.instance()
    ).transform(QgsPointXY(7.42, 43.73))
    value, ok = layer.dataProvider().sample(point, 1)
    assert ok and value == pytest.approx(1234.0)


def test_terrain_uri_encodings():
    from osm_tile_compiler_qgis.layers import terrain_uri

    assert "interpretation=maptilerterrain" in terrain_uri("http://x/{z}/{x}/{y}.png", "mapbox")
    uri = terrain_uri("http://x/{z}/{x}/{y}.png", "terrarium", 0, 11, 256)
    assert "interpretation=terrariumterrain" in uri and "zmax=11" in uri and "tilePixelRatio" not in uri
    with pytest.raises(ValueError):
        terrain_uri("http://x", "lerc")


def test_contours_and_merge_requests(fake, provider, tmp_path):
    from qgis.core import QgsRasterLayer

    recorded = fake()
    contours = tmp_path / "contours.mbtiles"
    _run(
        "osmtilecompiler:contours_from_dem",
        {"DEMS": [DEM], "INTERVAL": "10:50", "MIN_ZOOM": 11, "MAX_ZOOM": 14, "OUTPUT": str(contours)},
    )
    assert _envelopes(recorded, "contours")[0]["request"] == {
        "sources": [{"path": DEM}],
        "output": str(contours),
        "interval": "10:50",
        "minZoom": 11,
        "maxZoom": 14,
    }
    merged = tmp_path / "merged.tif"
    _run(
        "osmtilecompiler:merge_dems",
        {"DEMS": [DEM, DEM], "ELLIPSOIDAL": True, "CRS": "EPSG:2180", "BLEND": 30, "OUTPUT": str(merged)},
    )
    assert _envelopes(recorded, "raster_mosaic")[0]["request"] == {
        "sources": [{"path": DEM, "verticalDatum": "ellipsoidal"}, {"path": DEM, "verticalDatum": "ellipsoidal"}],
        "output": str(merged),
        "to": "EPSG:2180",
        "blendWidth": 30.0,
    }
    rasters = [layer for layer in _layers() if isinstance(layer, QgsRasterLayer)]
    assert [layer.name() for layer in rasters] == ["merged"] and rasters[0].isValid()


def test_append_layers_request(fake, provider, tmp_path):
    recorded = fake()
    archive = tmp_path / "basemap.pmtiles"
    archive.write_bytes(b"PMTiles")
    stations = _memory_layer("Point", "Stations")
    output = tmp_path / "with-stations.pmtiles"
    _run(
        "osmtilecompiler:append_layers",
        {"ARCHIVE": str(archive), "LAYERS": [stations.id()], "OUTPUT": str(output), "LOAD_OUTPUT": False},
    )
    request = _envelopes(recorded, "append_layers")[0]["request"]
    assert request["archive"] == str(archive) and request["output"] == str(output)
    assert request["dataLayers"][0]["layer"] == "stations" and request["dataLayers"][0]["source"]["path"].endswith(
        ".gpkg"
    )


# ------------------------------------------------------------ dock, gating


def test_dock_shows_terrain(fake, plugin, tmp_path):
    from osm_tile_compiler_qgis import settings
    from osm_tile_compiler_qgis.backend import jobs

    fake()
    output = tmp_path / "terrain.pmtiles"
    settings.get_backend().run("dem", jobs.dem_request(jobs.raster_sources([DEM]), output))
    dock = plugin.dock
    dock.refresh_backend()
    assert dock.package_button.isEnabled() and dock.terrain_button.isEnabled()
    dock.terrain_archive.setFilePath(str(output))
    layer = dock.show_terrain()
    assert layer is not None and layer.isValid() and "terrariumterrain" in layer.source()
    assert layer.id() in {item.id() for item in _layers()}


def test_capabilities_gate_new_tools(fake, plugin, provider):
    from osm_tile_compiler_qgis import settings
    from qgis.core import QgsSettings

    fake(FAKE_OTC_KINDS="compile_basemap,style,write_style_pack,dem")
    by_name = {algorithm.name(): algorithm for algorithm in provider.algorithms()}
    assert by_name["dem_to_terrain"].canExecute()[0]
    for name, kind in (
        ("package_for_teams", "compile_data_layers"),
        ("contours_from_dem", "contours"),
        ("merge_dems", "raster_mosaic"),
        ("append_layers", "append_layers"),
    ):
        ok, why = by_name[name].canExecute()
        assert not ok and kind in why, name
    plugin.dock.refresh_backend()
    assert not plugin.dock.package_button.isEnabled()
    assert "compile_data_layers" in plugin.dock.package_button.toolTip()
    QgsSettings().setValue(settings.PREFIX + settings.HIDE_UNSUPPORTED, True)
    try:
        provider.refreshAlgorithms()
        names = {algorithm.name() for algorithm in provider.algorithms()}
        assert "dem_to_terrain" in names and not names & {"package_for_teams", "contours_from_dem", "merge_dems"}
    finally:
        QgsSettings().setValue(settings.PREFIX + settings.HIDE_UNSUPPORTED, False)
        provider.refreshAlgorithms()
