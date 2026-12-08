# SPDX-License-Identifier: GPL-2.0-or-later
"""The team package's pieces with a real osm-tile-compiler (``$OTC_CLI``):
the PMTiles to MBTiles copy against the compiler's own MBTiles, terrain
tiles from ``dem`` read as heights in QGIS, and a package of Monaco."""

import os
import sqlite3

# Runs the compiler's dem command with an argument list.
import subprocess  # nosec B404

import pytest

pytest.importorskip("qgis.core")

from conftest import MONACO, REPO, real_cli  # noqa: E402

CLI = real_cli()
DEM = os.path.join(REPO, "osm-tile-compiler", "tests", "fixtures", "pl1992-dem.tif")
pytestmark = [
    pytest.mark.skipif(CLI is None, reason="no osm-tile-compiler build (set OTC_CLI)"),
    pytest.mark.usefixtures("clean_project"),
]


@pytest.fixture
def real(qgis_app, tmp_path, monkeypatch):
    from osm_tile_compiler_qgis import serving, settings
    from osm_tile_compiler_qgis.backend import BackendConfig

    settings.clear_cache()
    # No .aux.xml beside the DEM fixture.
    monkeypatch.setenv("GDAL_PAM_ENABLED", "NO")
    monkeypatch.setattr(settings, "CONFIG_OVERRIDE", BackendConfig(compiler_path=CLI, temp_dir=str(tmp_path)))
    yield settings.get_backend()
    serving.shutdown()
    settings.clear_cache()


def _tiles(path):
    connection = sqlite3.connect(path)
    try:
        return {row[:3]: row[3] for row in connection.execute("SELECT * FROM tiles")}
    finally:
        connection.close()


def test_mbtiles_copy_matches_compiled_mbtiles(real, tmp_path):
    import gzip

    from osm_tile_compiler_qgis.backend import jobs, pmtiles

    for name in ("monaco.pmtiles", "monaco.mbtiles"):
        real.run(
            "compile_basemap",
            jobs.compile_request(
                MONACO, tmp_path / name, tmp_path / "sources", tmp_path, omit_sources=list(jobs.DATASETS)
            ),
        )
    pmtiles.to_mbtiles(tmp_path / "monaco.pmtiles", tmp_path / "copy.mbtiles")
    compiled = _tiles(tmp_path / "monaco.mbtiles")
    copied = _tiles(tmp_path / "copy.mbtiles")
    assert compiled.keys() == copied.keys() and len(compiled) > 10
    assert all(gzip.decompress(compiled[key]) == gzip.decompress(copied[key]) for key in compiled)


def test_dem_tiles_are_heights_in_qgis(real, tmp_path):
    from osm_tile_compiler_qgis import serving
    from qgis.core import QgsCoordinateTransform, QgsPointXY, QgsProject, QgsRasterLayer

    output = tmp_path / "terrain.pmtiles"
    if real.supports("dem"):
        from osm_tile_compiler_qgis.backend import jobs

        real.run("dem", jobs.dem_request(jobs.raster_sources([DEM]), output))
    else:
        subprocess.run([CLI, "dem", DEM, "--output", str(output)], check=True, capture_output=True)  # nosec B603
    layer, _warnings = serving.manager().terrain_layer(output)
    assert layer.isValid() and "interpretation=terrariumterrain" in layer.source()
    source = QgsRasterLayer(DEM, "source")
    point = QgsPointXY(560000 + 48.5 * 30, 180000 - 48.5 * 30)
    expected, ok = source.dataProvider().sample(point, 1)
    assert ok
    value, ok = layer.dataProvider().sample(
        QgsCoordinateTransform(source.crs(), layer.crs(), QgsProject.instance()).transform(point), 1
    )
    assert ok and value == pytest.approx(expected, abs=2.0)


def test_package_of_monaco(real, tmp_path):
    from osm_tile_compiler_qgis import package
    from osm_tile_compiler_qgis.backend import BackendError, jobs

    sectors = tmp_path / "sectors.geojson"
    sectors.write_text(
        '{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"S1"},'
        '"geometry":{"type":"Polygon","coordinates":[[[7.41,43.72],[7.44,43.72],[7.44,43.75],[7.41,43.72]]]}}]}'
    )
    inputs = package.PackageInputs(
        tmp_path / "package",
        name="Monaco",
        extract=MONACO,
        bounds=jobs.bounds(7.40, 43.72, 7.45, 43.76),
        overlay_layers=[jobs.data_layer("sectors", sectors)],
        overlay_layers_hash="1",
        omit_sources=list(jobs.DATASETS),
        sources_dir=str(tmp_path / "sources"),
        temp_dir=str(tmp_path),
    )
    step = []
    builder = package.PackageBuilder(real, inputs, on_step=lambda index, total, label: step.append(label))
    try:
        manifest = builder.build()
    except BackendError as error:
        if step and step[-1].startswith("Writing the offline style pack"):
            pytest.skip(f"the style pack needs the network: {error}")
        raise
    paths = {entry["path"] for entry in manifest["files"]}
    assert {
        "basemap.pmtiles",
        "overlay.pmtiles",
        "qgis/basemap.mbtiles",
        "qgis/basemap.qml",
        "style/style.json",
    } <= paths
    assert manifest["extract"]["osmDataTime"] == "2021-04-21T20:21:46Z"
    again = package.PackageBuilder(real, inputs).build()
    assert again["steps"] == {"basemap": "kept", "overlay": "kept", "terrain": "none"}
