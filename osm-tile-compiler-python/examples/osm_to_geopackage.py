"""See what an OSM extract holds, then pull objects out of it as GIS layers.

    python osm_to_geopackage.py EXTRACT.osm.pbf OUTPUT_DIR [--bounds W,S,E,N]

Counts the tags in the area, writes the amenities and shops as a
GeoPackage (points, lines, polygons) and the footpaths as GeoJSON, reads
them back as a compile's data layer would, and cuts the area into a smaller
PBF.
"""

import argparse
from pathlib import Path

import osm_tile_compiler as otc


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("extract", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bounds", help="west,south,east,north in degrees")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    bounds = tuple(float(v) for v in args.bounds.split(",")) if args.bounds else None

    census = otc.osm_tag_census(args.extract, bounds=bounds, top=3)
    print("most used keys:")
    for key in census["keys"][:8]:
        values = ", ".join(f"{v['value']} ({v['count']})" for v in key["values"])
        print(f"  {key['key']:<16} {key['count']:>7}  {values}")

    places = otc.osm_layers(
        args.extract,
        out / "places.gpkg",
        bounds=bounds,
        filters=["amenity", "shop"],
        tags=["name", "amenity", "shop", "opening_hours"],
        overwrite=True,
    )
    print("places.gpkg:", {layer["name"]: layer["features"] for layer in places["layers"]})

    paths = otc.osm_layers(
        args.extract,
        out / "paths.geojson",
        bounds=bounds,
        filters=["highway=footway|path|steps"],
        geometry=["line"],
        tags=["highway", "surface"],
        overwrite=True,
    )
    print("paths.geojson:", paths["layers"][0]["features"], "lines")

    for table in ["points", "polygons"]:
        info = otc.data_info({"path": out / "places.gpkg", "table": table})
        print(f"{table}: {info['features']} features in {info['crs']}, attributes {sorted(info['attributes'])}")

    if bounds:
        clipped = otc.pbf_clip(args.extract, out / "area.osm.pbf", bounds=bounds, overwrite=True)
        print(f"area.osm.pbf: {clipped['nodes']} nodes, {clipped['ways']} ways, {clipped['relations']} relations")


if __name__ == "__main__":
    main()
