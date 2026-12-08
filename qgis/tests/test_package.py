# SPDX-License-Identifier: GPL-2.0-or-later
"""Team packages and terrain without QGIS: the new kinds' requests, the
PMTiles to MBTiles copy, and the package's steps against the fake compiler."""

import gzip
import json
import os
import sqlite3
import sys

import pytest

from conftest import HERE, MONACO
from osm_tile_compiler_qgis import package
from osm_tile_compiler_qgis.backend import JobCancelled, JobError, jobs, pmtiles
from osm_tile_compiler_qgis.backend.protocol import build_envelope

sys.path.insert(0, HERE)
import fake_cli  # noqa: E402

BOX = {"west": 7.40, "south": 43.72, "east": 7.44, "north": 43.75}

# ---------------------------------------------------------------- requests


def test_osm_edits_request():
    request = jobs.osm_edits_request("/x/monaco.osm.pbf", ["/x/a.gpkg", "/x/b.gpkg"], "/x/edited.osm.pbf")
    assert build_envelope("osm_edits", request)["request"] == {
        "extract": "/x/monaco.osm.pbf",
        "edits": ["/x/a.gpkg", "/x/b.gpkg"],
        "output": "/x/edited.osm.pbf",
    }
    request = jobs.osm_edits_request(
        "/x/m.pbf",
        ["/x/a.gpkg"],
        "/x/e.pbf",
        change_output="/x/all.osc",
        upload_change_output="/x/up.osc",
        dry_run=True,
    )
    assert build_envelope("osm_edits", request)["request"] == {
        "extract": "/x/m.pbf",
        "edits": ["/x/a.gpkg"],
        "output": "/x/e.pbf",
        "changeOutput": "/x/all.osc",
        "uploadChangeOutput": "/x/up.osc",
        "dryRun": True,
    }


def test_append_layers_request():
    layer = jobs.data_layer("Sectors", "/x/sectors.gpkg", table="sectors", crs="EPSG:2180", min_zoom=10)
    request = jobs.append_layers_request("/x/basemap.pmtiles", [layer], "/x/out.pmtiles")
    assert build_envelope("append_layers", request)["request"] == {
        "archive": "/x/basemap.pmtiles",
        "dataLayers": [
            {
                "layer": "sectors",
                "source": {"path": "/x/sectors.gpkg", "table": "sectors", "crs": "EPSG:2180"},
                "min_zoom": 10,
            }
        ],
        "output": "/x/out.pmtiles",
    }


def test_raster_sources_and_datums():
    assert jobs.raster_sources(["/a.tif", "/b.tif"]) == [
        {"path": "/a.tif", "verticalDatum": None, "crs": None, "nodata": None, "band": None},
        {"path": "/b.tif", "verticalDatum": None, "crs": None, "nodata": None, "band": None},
    ]
    sources = jobs.raster_sources(["/a.tif", "/b.tif", "/c.tif"], ["ellipsoid", "", "geoid"])
    assert [source["verticalDatum"] for source in sources] == ["ellipsoidal", None, None]
    sources = jobs.raster_sources(["/a.tif", "/b.tif"], ["orthometric"], ellipsoidal=True)
    assert [source["verticalDatum"] for source in sources] == [None, "ellipsoidal"]
    with pytest.raises(ValueError):
        jobs.raster_sources(["/a.tif"], ["sideways"])
    with pytest.raises(ValueError):
        jobs.raster_sources(["/a.tif"], ["ellipsoidal", "ellipsoidal"])


def test_dem_contours_mosaic_requests():
    sources = jobs.raster_sources(["/lidar.tif", "https://example.org/srtm.tif"], ["ellipsoidal"])
    dem = jobs.dem_request(sources, "/x/terrain.pmtiles", area_bounds=BOX, blend_width=150, max_zoom=13)
    assert build_envelope("dem", dem)["request"] == {
        "sources": [
            {"path": "/lidar.tif", "verticalDatum": "ellipsoidal"},
            {"path": "https://example.org/srtm.tif"},
        ],
        "output": "/x/terrain.pmtiles",
        "maxZoom": 13,
        "bounds": BOX,
        "blendWidth": 150.0,
    }
    dem = jobs.dem_request(
        sources[1:], "/x/t.mbtiles", encoding="mapbox", image_format="webp", tile_size=256, min_zoom=2
    )
    assert build_envelope("dem", dem)["request"] == {
        "sources": [{"path": "https://example.org/srtm.tif"}],
        "output": "/x/t.mbtiles",
        "encoding": "mapbox",
        "format": "webp",
        "tileSize": 256,
        "minZoom": 2,
    }
    contours = jobs.contours_request(sources, "/x/contours.pmtiles", interval="10:50", min_zoom=11, layer="contour")
    assert build_envelope("contours", contours)["request"] == {
        "sources": [{"path": "/lidar.tif", "verticalDatum": "ellipsoidal"}, {"path": "https://example.org/srtm.tif"}],
        "output": "/x/contours.pmtiles",
        "interval": "10:50",
        "minZoom": 11,
    }
    assert (
        "interval" not in build_envelope("contours", jobs.contours_request(sources, "/c", interval="auto"))["request"]
    )
    mosaic = jobs.raster_mosaic_request(sources, "/x/merged.tif", crs="EPSG:2180", resolution=1, blend_width=50)
    assert build_envelope("raster_mosaic", mosaic)["request"] == {
        "sources": [{"path": "/lidar.tif", "verticalDatum": "ellipsoidal"}, {"path": "https://example.org/srtm.tif"}],
        "output": "/x/merged.tif",
        "to": "EPSG:2180",
        "resolution": 1.0,
        "blendWidth": 50.0,
    }


def test_style_request_with_relief_and_layer_styles():
    relief = jobs.relief(dem_url="pmtiles://terrain.pmtiles", contours_url="pmtiles://contours.pmtiles")
    request = jobs.style_request(
        "pmtiles://basemap.pmtiles",
        output="/x/style/style.json",
        glyphs="fonts/{fontstack}/{range}.pbf",
        sprite="sprite",
        sar=True,
        relief=relief,
        layer_styles="/x/layer-styles.yml",
    )
    assert build_envelope("style", request)["request"] == {
        "archive": "pmtiles://basemap.pmtiles",
        "output": "/x/style/style.json",
        "glyphs": "fonts/{fontstack}/{range}.pbf",
        "sprite": "sprite",
        "sar": True,
        "relief": {
            "demUrl": "pmtiles://terrain.pmtiles",
            "encoding": "terrarium",
            "tileSize": 512,
            "terrain": False,
            "contoursUrl": "pmtiles://contours.pmtiles",
            "contourLayer": "contour",
        },
        "layerStyles": "/x/layer-styles.yml",
    }
    qml = jobs.style_request("/x/qgis/basemap.mbtiles", output="/x/b.qml", style_format="qml", custom_schema="/s.yml")
    assert build_envelope("style", qml)["request"] == {
        "archive": "/x/qgis/basemap.mbtiles",
        "format": "qml",
        "output": "/x/b.qml",
        "customSchema": "/s.yml",
    }
    assert jobs.relief() is None


# ---------------------------------------------------------------- PMTiles


def test_tile_ids_round_trip():
    assert [pmtiles.tile_id_to_zxy(tile_id) for tile_id in range(5)] == [
        (0, 0, 0),
        (1, 0, 0),
        (1, 0, 1),
        (1, 1, 1),
        (1, 1, 0),
    ]
    for z in range(6):
        for x in range(1 << z):
            for y in range(1 << z):
                assert pmtiles.tile_id_to_zxy(pmtiles.zxy_to_tile_id(z, x, y)) == (z, x, y)


def test_pmtiles_to_mbtiles(tmp_path):
    source = str(tmp_path / "basemap.pmtiles")
    fake_cli.write_archive("compile_basemap", {"dataLayers": [{"layer": "stations"}]}, source)
    assert pmtiles.vector_layer_names(source) == ["water", "transportation", "stations"]
    output = tmp_path / "basemap.mbtiles"
    fractions = []
    result = pmtiles.to_mbtiles(source, output, progress=fractions.append, batch=2)
    assert result["tiles"] == 4 and fractions[-1] == 1.0
    connection = sqlite3.connect(output)
    metadata = dict(connection.execute("SELECT name, value FROM metadata"))
    rows = sorted(connection.execute("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles"))
    connection.close()
    assert metadata["format"] == "pbf" and json.loads(metadata["json"])["vector_layers"][2]["id"] == "stations"
    assert [row[:3] for row in rows] == [
        (0, 0, 0),
        (10, 533, 1023 - 373),
        (12, 2132, 4095 - 1493),
        (12, 2133, 4095 - 1493),
    ]
    assert gzip.decompress(rows[0][3]) == b"fake tile"
    with pytest.raises(Exception):
        pmtiles.to_mbtiles(source, output)
    terrain = str(tmp_path / "terrain.pmtiles")
    fake_cli.write_archive("dem", {}, terrain)
    info = pmtiles.archive_metadata(terrain)
    assert info["tile_type"] == "png" and info["metadata"]["encoding"] == "terrarium"


def test_mbtiles_copy_cancel_leaves_nothing(tmp_path):
    source = str(tmp_path / "a.pmtiles")
    fake_cli.write_archive("compile_basemap", {}, source)
    with pytest.raises(JobCancelled):
        pmtiles.to_mbtiles(source, tmp_path / "a.mbtiles", cancelled=lambda: True, batch=1)
    assert sorted(os.listdir(tmp_path)) == ["a.pmtiles"]


# ---------------------------------------------------------------- package


def _inputs(tmp_path, folder, **changes):
    sectors = tmp_path / "sectors.geojson"
    if not sectors.exists():
        sectors.write_text(json.dumps(fake_cli.SQUARE))
    huts = tmp_path / "huts.geojson"
    if not huts.exists():
        huts.write_text(json.dumps(fake_cli.SQUARE))
    edits = tmp_path / "roads.gpkg"
    if not edits.exists():
        edits.write_bytes(b"gpkg")
    dem = tmp_path / "dem.tif"
    if not dem.exists():
        dem.write_bytes(b"tif")
    styles = tmp_path / "styles.yml"
    if not styles.exists():
        styles.write_text("layers:\n  - id: sectors\n    style:\n      line: {color: '#ff0000'}\n  - id: huts\n")
    values = dict(
        name="Valley search",
        extract=MONACO,
        bounds=BOX,
        basemap_layers=[jobs.data_layer("huts", huts)],
        basemap_layers_hash="h1",
        overlay_layers=[jobs.data_layer("sectors", sectors)],
        overlay_layers_hash="o1",
        edits=[str(edits)],
        dem_sources=jobs.raster_sources([str(dem)], ["ellipsoidal"]),
        blend_width=100,
        layer_styles=str(styles),
        sources_dir=str(tmp_path / "sources"),
        omit_sources=list(jobs.DATASETS),
        temp_dir=str(tmp_path),
    )
    values.update(changes)
    return package.PackageInputs(str(folder), **values)


def _kinds(recorded, start=0):
    out = []
    for entry in recorded()[start:]:
        if "envelope" in entry:
            envelope = entry["envelope"]
            kind = envelope["kind"]
            if kind == "style" and envelope["request"].get("format") == "qml":
                kind = "style:qml"
            out.append(kind)
    return out


def _request(recorded, kind):
    return [entry["envelope"]["request"] for entry in recorded() if entry.get("envelope", {}).get("kind") == kind]


def test_package_steps_and_outputs(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    folder = tmp_path / "package"
    steps = []
    builder = package.PackageBuilder(
        backend, _inputs(tmp_path, folder), on_step=lambda index, total, label: steps.append((index, total, label))
    )
    planned = [step for step, _label in builder.plan()]
    assert planned == [
        "pbf_info",
        "osm_edits",
        "compile_basemap",
        "compile_data_layers",
        "dem",
        "contours",
        "write_style_pack",
        "style",
        "mbtiles",
        "qml",
        "manifest",
    ]
    manifest = builder.build()
    assert [index for index, _total, _label in steps] == list(range(len(planned)))
    assert _kinds(fake_env) == [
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
    # Each job reads what the one before wrote.
    edits = _request(fake_env, "osm_edits")[0]
    compile_request = _request(fake_env, "compile_basemap")[0]
    assert edits["extract"] == MONACO and edits["edits"] == [str(tmp_path / "roads.gpkg")]
    assert compile_request["inputPbf"] == edits["output"]
    assert compile_request["sar"] is True and compile_request["dataLayers"][0]["layer"] == "huts"
    assert compile_request["area"] == {"bounds": BOX} and compile_request["archive"] == {"name": "Valley search"}
    overlay = _request(fake_env, "compile_data_layers")[0]
    assert overlay["dataLayers"][0]["layer"] == "sectors" and overlay["output"].endswith("overlay.pmtiles")
    dem = _request(fake_env, "dem")[0]
    assert dem["sources"] == [{"path": str(tmp_path / "dem.tif"), "verticalDatum": "ellipsoidal"}]
    assert dem["blendWidth"] == 100.0 and dem["bounds"] == BOX
    assert _request(fake_env, "contours")[0]["sources"] == dem["sources"]
    pack = _request(fake_env, "write_style_pack")[0]
    assert pack["archiveUrl"] == "pmtiles://basemap.pmtiles" and pack["sar"] is True
    maplibre, basemap_qml, overlay_qml = _request(fake_env, "style")
    assert maplibre["archive"] == "pmtiles://basemap.pmtiles"
    assert maplibre["glyphs"] == package.PACK_GLYPHS and maplibre["sprite"] == "sprite"
    assert maplibre["relief"]["demUrl"] == "pmtiles://terrain.pmtiles"
    assert maplibre["relief"]["contoursUrl"] == "pmtiles://contours.pmtiles"
    assert maplibre["layerStyles"].endswith(package.LAYER_STYLES)
    assert basemap_qml["archive"].endswith(os.path.join("qgis", "basemap.mbtiles")) and basemap_qml["sar"] is True
    assert overlay_qml["output"].endswith(os.path.join("qgis", "overlay.qml"))

    names = sorted(entry["path"] for entry in manifest["files"])
    assert names == [
        "README.txt",
        "basemap.pmtiles",
        "contours.pmtiles",
        "layer-styles.yml",
        "overlay.pmtiles",
        "qgis/basemap.mbtiles",
        "qgis/basemap.qml",
        "qgis/contours.mbtiles",
        "qgis/overlay.mbtiles",
        "qgis/overlay.qml",
        "style/style.json",
        "terrain.pmtiles",
    ]
    assert not (folder / package.STAGING).exists()
    assert all(entry["bytes"] > 0 for entry in manifest["files"])
    on_disk = json.loads((folder / "manifest.json").read_text())
    assert on_disk == manifest
    assert manifest["name"] == "Valley search" and manifest["area"]["bounds"] == BOX
    assert manifest["edits"]["created"] == {"nodes": 2, "ways": 1, "relations": 0}
    assert manifest["layers"] == {"basemap": ["huts"], "overlay": ["sectors"]}
    assert manifest["steps"] == {"basemap": "built", "overlay": "built", "terrain": "built"}
    assert set(manifest["inputs"]) == {"basemap", "overlay", "terrain"}
    assert manifest["compiler"] == "0.7.0" and manifest["buildSeconds"] >= 0
    style = json.loads((folder / "style" / "style.json").read_text())
    by_id = {layer["id"]: layer for layer in style["layers"]}
    assert style["sources"]["overlay"] == {"type": "vector", "url": "pmtiles://overlay.pmtiles"}
    assert by_id["sectors-line"]["source"] == "overlay" and by_id["huts-line"]["source"] == "openmaptiles"
    assert style["sources"]["terrain"]["url"] == "pmtiles://terrain.pmtiles"
    readme = (folder / "README.txt").read_text()
    assert "Valley search" in readme and "qgis/basemap.mbtiles" in readme and "3 created" in readme


def test_package_rebuilds_only_what_changed(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    folder = tmp_path / "package"
    package.PackageBuilder(backend, _inputs(tmp_path, folder)).build()
    basemap_mtime = os.stat(folder / "basemap.pmtiles").st_mtime_ns
    fonts_dir_before = sorted(os.listdir(folder / "style"))
    first = len(fake_env())

    # Only the overlay changed: overlay.pmtiles and the styles are rebuilt.
    builder = package.PackageBuilder(backend, _inputs(tmp_path, folder, overlay_layers_hash="o2"))
    assert [step for step, _ in builder.plan()] == ["compile_data_layers", "style", "mbtiles", "qml", "manifest"]
    manifest = builder.build()
    assert _kinds(fake_env, first) == ["compile_data_layers", "style", "style:qml", "style:qml"]
    assert manifest["steps"] == {"basemap": "kept", "overlay": "built", "terrain": "kept"}
    assert os.stat(folder / "basemap.pmtiles").st_mtime_ns == basemap_mtime
    assert sorted(os.listdir(folder / "style")) == fonts_dir_before
    assert manifest["edits"]["created"] == {"nodes": 2, "ways": 1, "relations": 0}, "kept from the first build"
    assert json.loads((folder / "style" / "style.json").read_text())["sources"]["overlay"]
    second = len(fake_env())

    # Nothing changed: only the styles and the manifest.
    manifest = package.PackageBuilder(backend, _inputs(tmp_path, folder, overlay_layers_hash="o2")).build()
    assert _kinds(fake_env, second) == ["style", "style:qml", "style:qml"]
    assert manifest["steps"] == {"basemap": "kept", "overlay": "kept", "terrain": "kept"}
    third = len(fake_env())

    # "Overlay only" keeps the basemap even though its inputs changed.
    builder = package.PackageBuilder(
        backend, _inputs(tmp_path, folder, basemap_layers_hash="h2", overlay_only=True, extract=None)
    )
    manifest = builder.build()
    assert _kinds(fake_env, third) == ["compile_data_layers", "style", "style:qml", "style:qml"]
    assert manifest["steps"]["basemap"] == "kept"
    fourth = len(fake_env())

    # A basemap input changed: the basemap and its style pack are rebuilt.
    manifest = package.PackageBuilder(backend, _inputs(tmp_path, folder, basemap_layers_hash="h2")).build()
    assert _kinds(fake_env, fourth) == [
        "pbf_info",
        "osm_edits",
        "compile_basemap",
        "write_style_pack",
        "style",
        "style:qml",
        "style:qml",
    ]


def test_package_leaves_out_and_removes(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    folder = tmp_path / "package"
    package.PackageBuilder(backend, _inputs(tmp_path, folder)).build()
    start = len(fake_env())
    manifest = package.PackageBuilder(
        backend, _inputs(tmp_path, folder, overlay_layers=[], dem_sources=[], layer_styles=None, mbtiles="none")
    ).build()
    assert _kinds(fake_env, start) == ["style"]
    assert sorted(entry["path"] for entry in manifest["files"]) == ["README.txt", "basemap.pmtiles", "style/style.json"]
    assert manifest["terrain"] is None and manifest["layers"]["overlay"] == []


def test_package_mbtiles_compiled_again(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    folder = tmp_path / "package"
    inputs = _inputs(tmp_path, folder, edits=[], dem_sources=[], mbtiles="compile", readme=False)
    package.PackageBuilder(backend, inputs).build()
    compiles = _request(fake_env, "compile_basemap")
    assert [os.path.basename(request["output"]) for request in compiles] == ["basemap.pmtiles", "basemap.mbtiles"]
    assert compiles[1]["format"] == "mbtiles" and compiles[1]["inputPbf"] == MONACO
    overlays = _request(fake_env, "compile_data_layers")
    assert [os.path.basename(request["output"]) for request in overlays] == ["overlay.pmtiles", "overlay.mbtiles"]
    assert not (folder / "README.txt").exists() and (folder / "qgis" / "basemap.mbtiles").exists()


def test_package_failure_keeps_previous_package(fake_backend, fake_env, tmp_path, monkeypatch):
    backend = fake_backend()
    folder = tmp_path / "package"
    package.PackageBuilder(backend, _inputs(tmp_path, folder)).build()
    before = (folder / "manifest.json").read_text()
    monkeypatch.setenv("FAKE_OTC_BEHAVIOR", "fail")
    with pytest.raises(JobError):
        package.PackageBuilder(backend, _inputs(tmp_path, folder, overlay_layers_hash="o9")).build()
    assert (folder / "manifest.json").read_text() == before
    assert not (folder / package.STAGING).exists() and (folder / "overlay.pmtiles").exists()


def test_package_needs_kinds_and_inputs(fake_backend, tmp_path):
    backend = fake_backend(FAKE_OTC_KINDS="compile_basemap,compile_data_layers,style,write_style_pack,pbf_info")
    folder = tmp_path / "package"
    with pytest.raises(package.PackageError) as raised:
        package.PackageBuilder(backend, _inputs(tmp_path, folder)).build()
    assert "osm_edits" in str(raised.value) and "dem" in str(raised.value)
    assert not folder.exists()
    with pytest.raises(package.PackageError):
        package.PackageBuilder(backend, _inputs(tmp_path, folder, overlay_only=True)).plan()
    with pytest.raises(package.PackageError):
        package.PackageBuilder(backend, _inputs(tmp_path, folder, extract=None)).plan()
    package.PackageBuilder(backend, _inputs(tmp_path, folder, edits=[], dem_sources=[])).build()
    assert (folder / "basemap.pmtiles").exists()


def test_attach_overlay():
    style = {
        "sources": {"openmaptiles": {"type": "vector"}},
        "layers": [
            {"id": "a", "source": "openmaptiles", "source-layer": "sectors"},
            {"id": "b", "source": "openmaptiles", "source-layer": "water"},
        ],
    }
    assert package.attach_overlay(style, "pmtiles://overlay.pmtiles", ["sectors"]) == 1
    assert style["layers"][0]["source"] == "overlay" and style["layers"][1]["source"] == "openmaptiles"
