"""Compile a basemap from an OSM extract, check it, and look at its features.

    python basemap.py EXTRACT.osm.pbf OUTPUT_DIR [--bounds W,S,E,N] [--fetch-sources]

Without --fetch-sources the compile leaves out the supplemental datasets
(ocean, lakes, Natural Earth), so it needs no download; with it they are
downloaded once into OUTPUT_DIR/sources (about 1 GB). With GeoPandas
installed, the buildings at zoom 14 are read into a GeoDataFrame.
"""

import argparse
from pathlib import Path

import osm_tile_compiler as otc


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("extract", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--bounds", help="west,south,east,north in degrees")
    parser.add_argument("--fetch-sources", action="store_true")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    bounds = tuple(float(v) for v in args.bounds.split(",")) if args.bounds else None

    info = otc.pbf_info(args.extract)
    print(f"{args.extract.name}: written by {info['writingProgram']}, data of {info['osmDataTime']}")

    def show(progress: otc.Progress) -> None:
        if progress.overall is not None:
            print(f"\r{progress.overall:6.1%} {progress.stage:<16} {progress.message[:50]:<50}", end="")

    result = otc.compile(
        args.extract.resolve(),
        out / "basemap.pmtiles",
        out / "sources",
        out / "temp",
        bounds=bounds,
        read="near_area" if bounds else "whole_extract",
        sources_policy="fetch_missing" if args.fetch_sources else "use_present",
        omit_sources=[] if args.fetch_sources else ["all"],
        search_index=True,
        progress=show,
    )
    print(f"\n{result['result']['tiles']} tiles in {result['archive']}")

    otc.verify(result["archive"])
    print("verified; layers:", ", ".join(otc.schema_layers()))

    hits = otc.SearchIndex(result["archive"]).search("museum", limit=3)
    print("search 'museum':", [hit.get("name") for hit in hits])

    features = otc.read_features(result["archive"], layers=["building"], zoom=14)
    print(f"{len(features)} building pieces at zoom 14, columns {features.columns[:8]}")
    try:
        gdf = features.to_geopandas()
    except ImportError:
        print("(install geopandas to get a GeoDataFrame)")
        return
    print(f"{gdf['id'].nunique()} buildings; the tallest:")
    print(gdf.sort_values("render_height", ascending=False)[["id", "render_height"]].head(3).to_string(index=False))


if __name__ == "__main__":
    main()
