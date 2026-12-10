"""Vector tiles of your own data, without any OSM extract.

    python own_data.py OUTPUT_DIR

Makes a few points and a polygon (as a GeoDataFrame when GeoPandas is
installed, else as GeoJSON), tiles them into a PMTiles archive, adds a
second layer to it, measures the tiles and reads the features back.
"""

import argparse
import json
from pathlib import Path

import osm_tile_compiler as otc

STATIONS = [("Central", 7.4196, 43.7392), ("Harbour", 7.4253, 43.7348), ("Beach", 7.4358, 43.7469)]
PARK = [[7.4140, 43.7300], [7.4190, 43.7300], [7.4190, 43.7330], [7.4140, 43.7330], [7.4140, 43.7300]]


def stations_source(out: Path):
    """The stations as a GeoDataFrame in Web Mercator, or a GeoJSON file."""
    try:
        import geopandas
    except ImportError:
        path = out / "stations.geojson"
        features = [
            {"type": "Feature", "properties": {"name": n}, "geometry": {"type": "Point", "coordinates": [x, y]}}
            for n, x, y in STATIONS
        ]
        path.write_text(json.dumps({"type": "FeatureCollection", "features": features}))
        return path
    frame = geopandas.GeoDataFrame(
        {"name": [n for n, _, _ in STATIONS]},
        geometry=geopandas.points_from_xy([x for _, x, _ in STATIONS], [y for _, _, y in STATIONS]),
        crs="EPSG:4326",
    )
    return frame.to_crs(3857)  # reprojected back to WGS84 by the compile


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    for name in ["stations.pmtiles", "stations-parks.pmtiles"]:
        (out / name).unlink(missing_ok=True)

    built = otc.compile_data_layers(
        [{"layer": "stations", "source": stations_source(out), "min_zoom": 10}],
        out / "stations.pmtiles",
        max_zoom=15,
        name="Stations",
        attribution="Example data",
        temp_dir=out,
    )
    print("stations.pmtiles:", built["dataLayers"][0]["features"], "stations,", built["bytes"], "bytes")

    park = out / "park.geojson"
    park.write_text(json.dumps({
        "type": "Feature", "properties": {"name": "Park"}, "geometry": {"type": "Polygon", "coordinates": [PARK]},
    }))
    print("park.geojson:", otc.data_info(park)["geometries"])
    appended = otc.append_layers(out / "stations.pmtiles", [{"layer": "parks", "source": park}], out / "stations-parks.pmtiles")
    print("stations-parks.pmtiles: changed", appended["tilesChanged"], "tiles")

    grid = otc.tile_size_grid(out / "stations-parks.pmtiles", out / "sizes.geojson")
    print("largest tile per zoom:", {z["zoom"]: z["maxBytes"] for z in grid["zooms"]})

    features = otc.read_features(out / "stations-parks.pmtiles", zoom=15, clip=False)
    print(f"{len(features)} features at zoom 15")


if __name__ == "__main__":
    main()
