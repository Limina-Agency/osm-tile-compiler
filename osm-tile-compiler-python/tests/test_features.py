"""Features for GIS tools: GeoParquet from a compile or an archive, and the
Arrow table read_features hands to PyArrow, GeoPandas and DuckDB."""

import json
from pathlib import Path

import pytest

import osm_tile_compiler as otc

from conftest import compile_monaco

FIXED = ["source_layer", "id", "zoom", "tile_x", "tile_y", "geometry"]


def test_compile_writes_features_as_geoparquet(tmp_path):
    result = compile_monaco(tmp_path, features=tmp_path / "features")
    report = result["features"]
    assert report == result["result"]["features"]
    assert Path(report["directory"]) == tmp_path / "features"
    layers = {layer["layer"]: layer for layer in report["layers"]}
    assert {"building", "poi", "transportation"} <= layers.keys()
    assert report["features"] == sum(layer["features"] for layer in layers.values())
    poi = layers["poi"]
    assert Path(poi["file"]) == tmp_path / "features" / "poi.parquet"
    assert poi["geometry_types"] == ["Point"]

    pq = pytest.importorskip("pyarrow.parquet")
    table = pq.read_table(poi["file"])
    assert table.num_rows == poi["features"]
    geo = json.loads(table.schema.metadata[b"geo"])
    assert geo["version"] == "1.1.0"
    assert geo["columns"]["geometry"]["encoding"] == "WKB"
    assert {"id", "min_zoom", "max_zoom", "geometry", "bbox", "class"} <= set(table.column_names)

    # The directory is not replaced.
    with pytest.raises(otc.InvalidRequest, match="refusing to replace"):
        compile_monaco(tmp_path, "again.pmtiles", features=tmp_path / "features")


def test_compiled_features_read_into_geopandas(tmp_path):
    geopandas = pytest.importorskip("geopandas")
    compile_monaco(tmp_path, features=tmp_path / "features", layers=["building"])
    gdf = geopandas.read_parquet(tmp_path / "features" / "building.parquet")
    assert len(gdf) > 0
    assert gdf.crs.to_string() == "OGC:CRS84"
    assert set(gdf.geom_type) <= {"Polygon", "MultiPolygon"}
    west, south, east, north = gdf.total_bounds
    assert 7.3 < west < east < 7.5 and 43.6 < south < north < 43.8


def test_read_features_is_an_arrow_table(monaco):
    features = otc.read_features(monaco)
    assert features.zoom == 14
    assert features.tiles > 0
    assert len(features) > 0
    assert features.columns[:6] == FIXED
    assert "class" in features.columns
    assert "rows" in repr(features)

    pa = pytest.importorskip("pyarrow")
    table = pa.table(features)
    assert table.num_rows == len(features)
    assert table.column_names == features.columns
    geometry = table.schema.field("geometry")
    assert geometry.metadata[b"ARROW:extension:name"] == b"geoarrow.wkb"
    assert table.schema.field("id").type == pa.uint64()
    assert set(table.column("zoom").to_pylist()) == {14}
    # The stream can be read again.
    assert features.to_pyarrow().num_rows == table.num_rows


def test_read_features_filters_and_clips(monaco):
    some = otc.read_features(
        monaco, zoom=12, layers=["water", "poi"], bounds=(7.40, 43.72, 7.44, 43.75), threads=2
    )
    assert some.zoom == 12
    pa = pytest.importorskip("pyarrow")
    layers = set(pa.table(some).column("source_layer").to_pylist())
    assert layers <= {"water", "poi"} and layers
    # Unclipped, features in the tiles' buffers repeat.
    assert len(otc.read_features(monaco, clip=False)) > len(otc.read_features(monaco))


def test_read_features_into_geopandas_and_duckdb(monaco):
    geopandas = pytest.importorskip("geopandas")
    features = otc.read_features(monaco, layers=["building"])
    gdf = features.to_geopandas()
    assert isinstance(gdf, geopandas.GeoDataFrame)
    assert len(gdf) == len(features)
    assert gdf.crs.to_string() == "OGC:CRS84"
    assert set(gdf.geom_type) <= {"Polygon", "MultiPolygon"}
    # The pieces of one building join by id.
    assert gdf.dissolve(by="id").index.is_unique

    duckdb = pytest.importorskip("duckdb")
    rows = duckdb.sql("SELECT source_layer, count(*) FROM features GROUP BY ALL").fetchall()
    assert rows == [("building", len(features))]


def test_write_archive_features(monaco, tmp_path):
    report = otc.write_archive_features(monaco, tmp_path / "z14", layers=["poi"], threads=2)
    assert [layer["layer"] for layer in report["layers"]] == ["poi"]
    assert report["features"] == len(otc.read_features(monaco, layers=["poi"]))
    assert (tmp_path / "z14" / "poi.parquet").stat().st_size == report["layers"][0]["bytes"]
    with pytest.raises(otc.InvalidRequest, match="refusing to replace"):
        otc.write_archive_features(monaco, tmp_path / "z14")


def test_read_features_refuses_what_it_cannot_read(tmp_path):
    with pytest.raises(otc.Error):
        otc.read_features(tmp_path / "missing.pmtiles")
    with pytest.raises(otc.InvalidRequest, match="refusing to replace"):
        compile_monaco(tmp_path, features=tmp_path, layers=["poi"])


def test_read_features_into_polars(monaco):
    polars = pytest.importorskip("polars")
    features = otc.read_features(monaco, layers=["poi"])
    frame = polars.DataFrame(features)
    assert frame.shape == (len(features), len(features.columns))
    assert frame["source_layer"].unique().to_list() == ["poi"]


def test_data_layers_from_geodataframes_and_arrow_tables(tmp_path):
    geopandas = pytest.importorskip("geopandas")
    pa = pytest.importorskip("pyarrow")
    shapely = pytest.importorskip("shapely")
    points = geopandas.GeoDataFrame(
        {"name": ["a", "b"], "rank": [1, 2]},
        geometry=geopandas.points_from_xy([7.42, 7.43], [43.73, 43.74]),
        crs="EPSG:4326",
    )
    wkb = shapely.to_wkb(points.geometry.values)
    table = pa.table({"name": ["c", "d"], "geometry": pa.array(wkb, pa.binary())})
    result = compile_monaco(
        tmp_path,
        layers=["poi"],
        data_layers=[
            {"layer": "frame", "source": points},
            # Reprojected from the frame's own crs.
            {"layer": "mercator", "source": points.to_crs(3857)},
            {"layer": "table", "source": {"data": table, "crs": "EPSG:4326"}},
        ],
    )
    reports = {r["layer"]: r for r in result["result"]["data_layers"]}
    assert {name: r["features"] for name, r in reports.items()} == {
        "frame": 2,
        "mercator": 2,
        "table": 2,
    }
    # The files the tables were written to are gone.
    assert not list((tmp_path / "temp").glob("**/*.parquet"))

    read = otc.read_features(result["archive"], layers=["frame", "mercator", "table"])
    gdf = read.to_geopandas()
    assert sorted(gdf["name"]) == ["a", "a", "b", "b", "c", "d"]
    for layer in ["frame", "mercator", "table"]:
        x = sorted(gdf[gdf.source_layer == layer].geometry.x)
        assert x == pytest.approx([7.42, 7.43], abs=1e-4)


def test_data_layers_refuse_tables_without_wkb_geometry(tmp_path):
    pa = pytest.importorskip("pyarrow")
    table = pa.table({"name": ["a"], "x": [7.42]})
    with pytest.raises(otc.InvalidRequest, match="no geometry column"):
        compile_monaco(tmp_path, data_layers=[{"layer": "t", "source": table}])
    with pytest.raises(otc.InvalidRequest, match="not a path"):
        compile_monaco(tmp_path, data_layers=[{"layer": "t", "source": {"data": 3}}])
