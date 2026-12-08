# SPDX-License-Identifier: GPL-2.0-or-later
"""End to end with a real osm-tile-compiler (``$OTC_CLI`` or a release
build of this checkout) in a headless QGIS: compile Monaco without the
supplemental datasets and load the result."""

import json
import os
import shutil

# Runs qgis_process with an argument list.
import subprocess  # nosec B404
import sys
from urllib.parse import unquote

import pytest

pytest.importorskip("qgis.core")

from conftest import MONACO, QGIS_DIR, real_cli  # noqa: E402
from test_qgis_headless import _run  # noqa: E402

CLI = real_cli()
pytestmark = [
    pytest.mark.skipif(CLI is None, reason="no osm-tile-compiler build (set OTC_CLI)"),
    pytest.mark.usefixtures("clean_project"),
]

PNG = os.environ.get("OTC_QGIS_PNG", "/mnt/project-files/qgis-plugin/plugin-monaco.png")
MONACO_BOUNDS = (7.409205, 43.72335, 7.448637, 43.75169)


@pytest.fixture
def real(qgis_app, tmp_path, monkeypatch):
    from osm_tile_compiler_qgis import serving, settings
    from osm_tile_compiler_qgis.backend import BackendConfig

    settings.clear_cache()
    monkeypatch.setattr(settings, "CONFIG_OVERRIDE", BackendConfig(compiler_path=CLI, temp_dir=str(tmp_path)))
    yield
    serving.shutdown()
    settings.clear_cache()


def _vector_tile_layers():
    from qgis.core import QgsProject, QgsVectorTileLayer

    return [layer for layer in QgsProject.instance().mapLayers().values() if isinstance(layer, QgsVectorTileLayer)]


def render(layer, path, size=(1200, 900)):
    from qgis.core import (
        QgsCoordinateReferenceSystem,
        QgsCoordinateTransform,
        QgsMapRendererSequentialJob,
        QgsMapSettings,
        QgsProject,
        QgsRectangle,
    )
    from qgis.PyQt.QtCore import QSize
    from qgis.PyQt.QtGui import QColor

    mercator = QgsCoordinateReferenceSystem("EPSG:3857")
    transform = QgsCoordinateTransform(QgsCoordinateReferenceSystem("EPSG:4326"), mercator, QgsProject.instance())
    extent = transform.transformBoundingBox(QgsRectangle(*MONACO_BOUNDS))
    settings = QgsMapSettings()
    settings.setLayers([layer])
    settings.setDestinationCrs(mercator)
    settings.setOutputSize(QSize(*size))
    settings.setExtent(extent)
    settings.setBackgroundColor(QColor("#f8f4f0"))
    job = QgsMapRendererSequentialJob(settings)
    job.start()
    job.waitForFinished()
    image = job.renderedImage()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    assert image.save(path, "PNG")
    # Not a blank image: count distinct colours on a coarse grid.
    colours = {image.pixel(x, y) for x in range(0, size[0], 20) for y in range(0, size[1], 20)}
    return len(colours)


def test_backend_is_the_real_cli(real):
    from osm_tile_compiler_qgis import settings

    backend = settings.get_backend()
    caps = backend.capabilities()
    assert backend.cli is not None and caps.version
    # A main-branch build has no `capabilities`: the plugin falls back to
    # the commands; a newer one speaks the envelope.
    assert caps.supports("compile_basemap")


def test_compile_monaco_mbtiles(real, provider, tmp_path):
    from qgis.core import QgsVectorTileBasicRenderer

    output = tmp_path / "monaco.mbtiles"
    result = _run("osmtilecompiler:compile_basemap", {"INPUT": MONACO, "SOURCES": 2, "OUTPUT": str(output)})
    assert result["OUTPUT"] == str(output) and output.stat().st_size > 10000
    layers = _vector_tile_layers()
    assert len(layers) == 1
    layer = layers[0]
    assert layer.isValid() and layer.providerType() == "mbtilesvectortiles"
    assert layer.sourceMaxZoom() == 14
    renderer = layer.renderer()
    assert (
        isinstance(renderer, QgsVectorTileBasicRenderer) and len(renderer.styles()) > 20
    ), "the compiler's style was applied"
    colours = render(layer, PNG)
    assert colours > 5, "the render is not blank"


def test_pmtiles_through_serve_and_archive_tools(real, provider, tmp_path):
    from osm_tile_compiler_qgis.locator import OsmSearchFilter
    from qgis.core import QgsFeedback, QgsLocatorContext

    output = tmp_path / "monaco.pmtiles"
    _run(
        "osmtilecompiler:compile_basemap",
        {"INPUT": MONACO, "SOURCES": 2, "SEARCH_INDEX": True, "MAX_ZOOM": 14, "OUTPUT": str(output)},
    )
    assert (tmp_path / "monaco-search.idx").is_file()
    layers = _vector_tile_layers()
    assert len(layers) == 1 and layers[0].isValid()
    # QGIS 4.4 percent-encodes the url parameter of the layer source.
    source = unquote(layers[0].source())
    assert "xyz" in source and "/tiles/monaco/" in source
    assert render(layers[0], str(tmp_path / "pmtiles.png")) > 5

    report = json.loads(_run("osmtilecompiler:inspect_archive", {"INPUT": str(output)})["REPORT"])
    assert report["problem_count"] == 0
    _run("osmtilecompiler:verify_archive", {"INPUT": str(output)})
    cut = tmp_path / "cut.pmtiles"
    report = json.loads(
        _run(
            "osmtilecompiler:cut_area",
            {"INPUT": str(output), "EXTENT": "7.42,7.43,43.73,43.74 [EPSG:4326]", "MAX_ZOOM": 13, "OUTPUT": str(cut)},
        )["REPORT"]
    )
    assert cut.is_file() and report["tiles"] > 0

    locator = OsmSearchFilter(None)
    locator.indexes = [str(tmp_path / "monaco-search.idx")]
    results = []
    locator.resultFetched.connect(results.append)
    locator.fetchResults("monte carlo", QgsLocatorContext(), QgsFeedback())
    assert any("Monte" in result.displayString for result in results)


def test_qgis_process_run(real, tmp_path):
    """The plugin installed into a QGIS profile, run by qgis_process."""
    qgis_process = shutil.which("qgis_process") or "/usr/bin/qgis_process"
    if not os.path.isfile(qgis_process):
        pytest.skip("qgis_process is not installed")
    config = tmp_path / "qgis-config"
    plugins = config / "profiles" / "default" / "python" / "plugins"
    plugins.mkdir(parents=True)
    # Our own build script.
    build = subprocess.run(  # nosec B603
        [sys.executable, os.path.join(QGIS_DIR, "build_plugin.py"), "--output", str(tmp_path / "dist")],
        capture_output=True,
        text=True,
        check=True,
    )
    archive = build.stdout.strip().splitlines()[-1]
    shutil.unpack_archive(archive, str(plugins))
    assert (plugins / "osm_tile_compiler_qgis" / "metadata.txt").is_file()
    assert not (plugins / "osm_tile_compiler_qgis" / "tests").exists()
    env = dict(os.environ)
    env.update(
        {
            "QGIS_CUSTOM_CONFIG_PATH": str(config),
            "QT_QPA_PLATFORM": "offscreen",
            "PATH": os.path.dirname(CLI) + os.pathsep + env.get("PATH", ""),
        }
    )
    enabled = subprocess.run(
        [qgis_process, "plugins", "enable", "osm_tile_compiler_qgis"],
        capture_output=True,
        text=True,
        env=env,
        timeout=120,
    )  # nosec B603
    assert enabled.returncode == 0, enabled.stdout + enabled.stderr
    listed = subprocess.run([qgis_process, "list"], capture_output=True, text=True, env=env, timeout=120)  # nosec B603
    assert "osmtilecompiler:compile_basemap" in listed.stdout, listed.stdout[-2000:] + listed.stderr[-2000:]
    output = tmp_path / "qp-monaco.mbtiles"
    run = subprocess.run(  # nosec B603
        [
            qgis_process,
            "--json",
            "run",
            "osmtilecompiler:compile_basemap",
            "--",
            f"INPUT={MONACO}",
            "SOURCES=2",
            f"OUTPUT={output}",
        ],
        capture_output=True,
        text=True,
        env=env,
        timeout=600,
    )
    assert run.returncode == 0, run.stdout[-3000:] + run.stderr[-3000:]
    document = json.loads(run.stdout[run.stdout.index("{") :])
    assert document["results"]["OUTPUT"] == str(output)
    assert output.stat().st_size > 10000


def test_extract_edit_and_apply(real, plugin, tmp_path):
    """Extract OSM layers from Monaco, set a field status in QGIS, and (when
    the build has osm_edits) apply the edit to the extract."""
    from qgis.core import QgsProject, QgsRuleBasedRenderer

    from osm_tile_compiler_qgis import field_edit, settings
    from osm_tile_compiler_qgis.backend import field_jobs

    extract = tmp_path / "monaco.osm.pbf"
    shutil.copyfile(MONACO, extract)
    gpkg = tmp_path / "roads.gpkg"
    _run(
        "osmtilecompiler:extract_osm_layers",
        {"INPUT": str(extract), "FILTERS": "highway", "GEOMETRY": [1], "TAGS": "highway", "OUTPUT": str(gpkg)},
    )
    layers = list(QgsProject.instance().mapLayers().values())
    assert [layer.name() for layer in layers] == ["roads"]
    lines = layers[0]
    names = [field.name() for field in lines.fields()]
    assert names[names.index("osm_type") + 1 :] == [
        "field:status",
        "field:checked",
        "field:note",
        "field:team",
        "highway",
        "tags",
    ]
    if not field_jobs.has_source_table(gpkg):
        pytest.skip("this build writes no otc_source table")
    assert field_edit.is_field_layer(lines) and lines.customProperty(field_edit.CONFIGURED)
    assert isinstance(lines.renderer(), QgsRuleBasedRenderer)
    first = next(lines.getFeatures())
    lines.selectByIds([first.id()])
    _run("osmtilecompiler:set_field_status", {"INPUT": lines.id(), "STATUS": 2, "TEAM": "A"})
    assert lines.commitChanges()

    if not settings.get_backend().supports("osm_edits"):
        pytest.skip("this build has no osm_edits")
    output = tmp_path / "edited.osm.pbf"
    upload = tmp_path / "upload.osc"
    result = _run(
        "osmtilecompiler:apply_osm_edits",
        {"EDITS": [lines.id()], "OUTPUT": str(output), "UPLOAD_CHANGE": str(upload)},
    )
    report = json.loads(result["REPORT"])
    assert report["modified"]["ways"] == 1 and output.exists()
    assert "field:" not in upload.read_text()
