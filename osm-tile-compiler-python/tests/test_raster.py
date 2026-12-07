"""dem, contours, warp_raster, reproject_points and point_to_tile."""

import math
from pathlib import Path

import pytest

import osm_tile_compiler as otc

# A 96 x 96 COG of 30 m pixels in EPSG:2180, made with GDAL.
DEM = Path(__file__).resolve().parents[2] / "osm-tile-compiler" / "tests" / "fixtures" / "pl1992-dem.tif"


def test_dem_writes_an_archive(tmp_path):
    seen = []
    report = otc.dem(DEM, tmp_path / "terrain.pmtiles", name="Test", progress=seen.append)
    assert report["max_zoom"] == 11
    assert report["encoding"] == "terrarium"
    assert report["archive"] == "pmtiles"
    assert {p.stage for p in seen} >= {"open", "write"}
    inspected = otc.inspect(tmp_path / "terrain.pmtiles")
    assert inspected["tile_type"] == "png"
    assert inspected["metadata"]["encoding"] == "terrarium"
    otc.verify(tmp_path / "terrain.pmtiles")

    report = otc.dem([DEM], tmp_path / "terrain.mbtiles", encoding="mapbox", format="webp", max_zoom=9, precision=1.0)
    assert report["archive"] == "mbtiles"
    assert report["precision"] == {"metres": 1.0}


def test_dem_rejects_bad_options(tmp_path):
    with pytest.raises(otc.InvalidRequest, match="terrarium or mapbox"):
        otc.dem(DEM, tmp_path / "x.pmtiles", encoding="rgb")
    with pytest.raises(otc.Failed):
        otc.dem(tmp_path / "missing.tif", tmp_path / "x.pmtiles")


def test_contours_write_vector_tiles(tmp_path):
    report = otc.contours(DEM, tmp_path / "contours.pmtiles", interval=(10, 50), min_zoom=10, max_zoom=12)
    assert report["lines"] > 0
    assert report["archive"] == "pmtiles"
    inspected = otc.inspect(tmp_path / "contours.pmtiles")
    assert inspected["tile_type"] == "mvt"
    assert inspected["metadata"]["vector_layers"][0]["id"] == "contour"
    otc.verify(tmp_path / "contours.pmtiles")
    assert otc.contours([DEM], tmp_path / "c.mbtiles", interval="auto", max_zoom=11)["archive"] == "mbtiles"
    with pytest.raises(otc.InvalidRequest, match="interval"):
        otc.contours(DEM, tmp_path / "x.pmtiles", interval=(50, 10))


def test_cancel_stops_and_leaves_nothing(tmp_path):
    token = otc.CancelToken()
    token.cancel()
    with pytest.raises(otc.Cancelled):
        otc.dem(DEM, tmp_path / "x.pmtiles", cancel=token)
    with pytest.raises(otc.Cancelled):
        otc.warp_raster(DEM, tmp_path / "x.tif", cancel=lambda: True)
    with pytest.raises(otc.Cancelled):
        otc.contours(DEM, tmp_path / "x.pmtiles", cancel=lambda: True)
    assert sorted(p.name for p in tmp_path.iterdir()) == []


def test_warp_raster_to_the_tile_grid(tmp_path):
    report = otc.warp_raster(DEM, tmp_path / "mercator.tif", align="web-mercator")
    assert report["crs"] == "EPSG:3857"
    assert report["zoom"] == 12
    assert report["width"] % 256 == 0
    # A COG is a source like any other.
    assert otc.dem(tmp_path / "mercator.tif", tmp_path / "t.pmtiles")["tiles"] > 0
    report = otc.warp_raster(DEM, tmp_path / "utm.tif", to="EPSG:32634", resolution=50.0, overviews=False)
    assert report["resolution"] == 50.0
    assert report["overviews"] == []


def test_reproject_points():
    # gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32634: 426857.988 5427937.523
    x, y = otc.reproject_points(20.0, 49.0, "EPSG:4326", "EPSG:32634")
    assert x == pytest.approx(426857.988, abs=0.001)
    assert y == pytest.approx(5427937.523, abs=0.001)
    xs, ys = otc.reproject_points([426857.988, 500000.0], [5427937.523, 0.0], "EPSG:32634", "EPSG:4326")
    assert xs[0] == pytest.approx(20.0, abs=1e-7)
    assert ys[0] == pytest.approx(49.0, abs=1e-7)
    assert xs[1] == pytest.approx(21.0)
    with pytest.raises(otc.InvalidRequest):
        otc.reproject_points(1.0, 2.0, "EPSG:4326", "nonsense")


def test_reproject_points_on_numpy_arrays():
    numpy = pytest.importorskip("numpy")
    lon = numpy.linspace(19.0, 21.0, 50_000).reshape(250, 200)
    x, y = otc.reproject_points(lon, 49.0, "EPSG:4326", "EPSG:3857")
    assert x.shape == (250, 200) and y.shape == (250, 200)
    assert x.dtype == numpy.float64
    assert x[0, 0] == pytest.approx(19.0 * math.pi / 180 * 6378137.0)
    assert numpy.allclose(y, y[0, 0])


def test_point_to_tile():
    assert otc.point_to_tile(-73.9857, 40.7484, 10) == (10, 301, 384)
    assert otc.point_to_tile(426857.988, 5427937.523, 12, crs="EPSG:32634") == (12, 2275, 1406)
    assert otc.point_to_tile(0.0, 89.0, 3) is None
