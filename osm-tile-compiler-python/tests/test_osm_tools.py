"""The OSM and PBF tools, data-only archives, appended layers, tile sizes,
schemas, signing, and run_job: the operations the QGIS plugin drives
through the worker, from Python."""

import json
import shutil
import sqlite3
from pathlib import Path

import pytest

import osm_tile_compiler as otc

from conftest import MONACO

WEST = (7.40, 43.72, 7.425, 43.76)
EAST = (7.425, 43.72, 7.45, 43.76)


@pytest.fixture(scope="module")
def shops(tmp_path_factory) -> Path:
    """Monaco's shops as a GeoPackage, as osm_layers writes it."""
    path = tmp_path_factory.mktemp("shops") / "shops.gpkg"
    report = otc.osm_layers(MONACO, path, filters=["shop"], tags=["shop", "name"])
    assert report["format"] == "gpkg"
    return path


def test_pbf_info_reads_the_header():
    info = otc.pbf_info(MONACO)
    assert info["writingProgram"] == "osmium/1.8.0"
    assert info["replicationSequenceNumber"] == 2947
    west, south, east, north = info["bounds"]
    assert west < 7.42 < east and south < 43.74 < north


def test_pbf_clip_and_merge_round_trip(tmp_path):
    seen = []
    west = otc.pbf_clip(MONACO, tmp_path / "west.osm.pbf", bounds=WEST, progress=seen.append)
    east = otc.pbf_clip(MONACO, tmp_path / "east.osm.pbf", bounds=EAST)
    assert west["ways"] > 0 and east["ways"] > 0
    assert seen and all(isinstance(p, otc.Progress) for p in seen)
    merged = otc.pbf_merge([tmp_path / "west.osm.pbf", tmp_path / "east.osm.pbf"], tmp_path / "all.osm.pbf")
    assert merged["duplicates"] > 0
    assert otc.pbf_info(tmp_path / "all.osm.pbf")["sortedByTypeThenId"]
    # Outputs are not replaced unless asked.
    with pytest.raises(otc.Error):
        otc.pbf_clip(MONACO, tmp_path / "west.osm.pbf", bounds=WEST)
    otc.pbf_clip(MONACO, tmp_path / "west.osm.pbf", bounds=WEST, overwrite=True)


def test_pbf_split_writes_parts(tmp_path):
    report = otc.pbf_split(MONACO, tmp_path / "parts", parts=4)
    assert report["parts"] == 4
    assert (tmp_path / "parts" / "split.json").is_file()
    with pytest.raises(otc.Error):
        otc.pbf_split(MONACO, tmp_path / "parts")


def test_pbf_clip_keeps_tag_filtered_objects(tmp_path):
    report = otc.pbf_clip(MONACO, tmp_path / "parks.osm.pbf", filters=["leisure=park"], references="multipolygons")
    assert 0 < report["ways"] < 500


def test_pbf_clip_refuses_unknown_options(tmp_path):
    with pytest.raises(otc.InvalidRequest, match="way-nodes") as raised:
        otc.pbf_clip(MONACO, tmp_path / "x.osm.pbf", references="bogus")
    assert raised.value.kind == "invalid_request"


def test_osm_layers_writes_geopackage_and_geojson(tmp_path, shops):
    assert shops.stat().st_size > 0
    report = otc.osm_layers(
        MONACO, tmp_path / "benches.geojson", filters=["amenity=bench"], geometry=["point"], bounds=WEST
    )
    assert report["format"] == "geojson"
    assert [layer["name"] for layer in report["layers"]] == ["points"]
    collection = json.loads((tmp_path / "benches.geojson").read_text())
    assert len(collection["features"]) == report["layers"][0]["features"] > 0


def test_osm_tag_census_counts_keys_and_values():
    census = otc.osm_tag_census(MONACO, top=3)
    keys = {entry["key"]: entry for entry in census["keys"]}
    assert keys["highway"]["values"][0]["value"] == "footway"
    assert len(keys["highway"]["values"]) == 3
    one = otc.osm_tag_census(MONACO, key="amenity")
    assert [entry["key"] for entry in one["keys"]] == ["amenity"]


def test_data_info_reads_as_a_compile_would(shops):
    with pytest.raises(otc.Failed, match="several feature tables"):
        otc.data_info(shops)
    info = otc.data_info({"path": shops, "table": "points"})
    assert info["format"] == "geopackage"
    assert info["crs"] == "EPSG:4326"
    assert info["geometries"] == {"point": info["features"]}
    assert set(info["attributes"]) >= {"shop", "name", "osm_id"}
    west, south, east, north = info["bounds"]
    assert 7.40 < west < east < 7.45 and 43.72 < south < north < 43.76


def test_data_info_takes_arrow_tables():
    pa = pytest.importorskip("pyarrow")
    shapely = pytest.importorskip("shapely")
    points = shapely.points([7.42, 7.43], [43.73, 43.74])
    table = pa.table({"name": ["a", "b"], "geometry": pa.array(shapely.to_wkb(points), pa.binary())})
    info = otc.data_info(table)
    assert info["features"] == 2
    assert info["format"] == "geoparquet"


def test_compile_data_layers_append_layers_and_tile_sizes(tmp_path, shops):
    points = {"path": shops, "table": "points"}
    built = otc.compile_data_layers(
        [{"layer": "shops", "source": points, "min_zoom": 10}],
        tmp_path / "shops.pmtiles",
        max_zoom=14,
        name="Shops",
    )
    assert built["layers"] == ["shops"]
    assert built["dataLayers"][0]["features"] > 100
    assert otc.inspect(tmp_path / "shops.pmtiles")["problems"] == []

    otc.osm_layers(MONACO, tmp_path / "benches.geojson", filters=["amenity=bench"], geometry=["point"])
    appended = otc.append_layers(
        tmp_path / "shops.pmtiles",
        [{"layer": "benches", "source": tmp_path / "benches.geojson"}],
        tmp_path / "both.pmtiles",
    )
    assert appended["layers"] == ["benches"]
    assert appended["tilesChanged"] > 0
    for layer in ["shops", "benches"]:
        assert len(otc.read_features(tmp_path / "both.pmtiles", zoom=14, layers=[layer])) > 0

    grid = otc.tile_size_grid(tmp_path / "both.pmtiles", tmp_path / "sizes.geojson", zooms=[14])
    assert [zoom["zoom"] for zoom in grid["zooms"]] == [14]
    squares = json.loads((tmp_path / "sizes.geojson").read_text())["features"]
    assert len(squares) == grid["tiles"]


def test_compile_data_layers_takes_geodataframes(tmp_path):
    geopandas = pytest.importorskip("geopandas")
    frame = geopandas.GeoDataFrame(
        {"name": ["a", "b"]},
        geometry=geopandas.points_from_xy([7.42, 7.43], [43.73, 43.74]),
        crs="EPSG:4326",
    ).to_crs(3857)
    built = otc.compile_data_layers([{"layer": "frame", "source": frame}], tmp_path / "frame.pmtiles", temp_dir=tmp_path)
    assert built["dataLayers"][0]["features"] == 2
    assert not list(tmp_path.glob("python-data-layers-*"))


def test_osm_edits_and_changed_area(tmp_path, shops):
    edited = tmp_path / "edited.gpkg"
    shutil.copy(shops, edited)
    with sqlite3.connect(edited) as db:
        # The GeoPackage's R-tree triggers call SpatiaLite functions that
        # Python's sqlite3 lacks; a name edit does not need them.
        for (name,) in db.execute("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'points'").fetchall():
            db.execute(f'DROP TRIGGER "{name}"')
        db.execute("UPDATE points SET name = 'Renamed' WHERE fid = 1")
    dry = otc.osm_edits(MONACO, [edited], dry_run=True)
    assert dry["modified"]["nodes"] == 1
    assert dry["output"] is None

    report = otc.osm_edits(MONACO, [edited], tmp_path / "edited.osm.pbf", change_output=tmp_path / "edit.osc")
    assert report["modified"] == {"nodes": 1, "ways": 0, "relations": 0}
    assert 'v="Renamed"' in (tmp_path / "edit.osc").read_text()

    area = otc.changed_area(
        MONACO, tmp_path / "changed.geojson", changes=[tmp_path / "edit.osc"], tiles=tmp_path / "tiles.txt", zoom=14
    )
    boxes = json.loads((tmp_path / "changed.geojson").read_text())["features"]
    assert len(boxes) >= 1
    tiles = (tmp_path / "tiles.txt").read_text().split()
    assert tiles and all(tile.startswith("14/") for tile in tiles)
    assert area["output"].endswith("changed.geojson")


def test_schemas():
    assert otc.schema_layers() == otc.LAYERS
    shortbread = otc.schema_layers("shortbread")
    assert "streets" in shortbread and "pois" in shortbread
    verified = otc.verify_schema("shortbread")
    assert verified["failed"] == 0 and verified["examples"] > 0
    with pytest.raises(otc.InvalidRequest):
        otc.verify_schema("openmaptiles")


def test_capabilities_list_the_job_kinds():
    capabilities = otc.capabilities()
    assert capabilities["version"] == otc.__version__
    assert {"osm_layers", "pbf_clip", "compile_basemap"} <= set(capabilities["jobKinds"])


def test_sign_and_verify_signature(tmp_path, monaco):
    archive = tmp_path / "signed.pmtiles"
    shutil.copy(monaco, archive)
    public = otc.keygen(tmp_path / "key")
    assert len(public) == 64 and (tmp_path / "key.pub").exists()
    assert otc.sign(archive, tmp_path / "key")["signed_by"] == [public]
    assert otc.verify_signature(archive, trusted_keys=[public])["trusted"] is True
    assert otc.verify_signature(archive, trusted_keys=[str(tmp_path / "key.pub")])["trusted"] is True
    assert otc.verify_signature(archive)["trusted"] is False
    with archive.open("r+b") as file:
        file.seek(-1, 2)
        last = file.read(1)
        file.seek(-1, 2)
        file.write(bytes([last[0] ^ 0xFF]))
    with pytest.raises(otc.Failed, match="changed after it was signed"):
        otc.verify_signature(archive)


def test_run_job_runs_any_c_abi_request(tmp_path):
    info = otc.run_job("pbf_info", {"input": MONACO})
    assert info == otc.pbf_info(MONACO)
    seen = []
    report = otc.run_job(
        "pbf_clip",
        {"input": MONACO, "output": tmp_path / "west.osm.pbf", "bounds": {"west": 7.40, "south": 43.72, "east": 7.425, "north": 43.76}},
        progress=seen.append,
    )
    assert report["ways"] > 0 and seen
    with pytest.raises(otc.InvalidRequest, match="Unknown request kind"):
        otc.run_job("nope")
    with pytest.raises(otc.InvalidRequest, match="unknown field"):
        otc.run_job("pbf_info", {"input": MONACO, "extra": 1})


def test_jobs_stop_when_cancelled(tmp_path):
    token = otc.CancelToken()
    token.cancel()
    with pytest.raises(otc.Cancelled):
        otc.osm_layers(MONACO, tmp_path / "all.gpkg", cancel=token)
    assert not (tmp_path / "all.gpkg").exists()
    with pytest.raises(otc.Cancelled):
        otc.run_job("pbf_clip", {"input": MONACO, "output": tmp_path / "x.osm.pbf"}, cancel=lambda: True)
