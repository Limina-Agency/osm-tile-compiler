#!/usr/bin/env python3
"""Rebuilds osm-raster/data/egm2008-15.bin and egm96-15.bin, the geoid grids
osm-raster bundles for `vertical=ellipsoid` sources.

Sources, from the PROJ data CDN (OSGeo PROJ-data, us_nga/), both "Derived
from work by NGA. Public Domain": the US National Geospatial-Intelligence
Agency's EGM2008 2.5-minute and EGM96 15-minute geoid undulation grids.

    curl -O https://cdn.proj.org/us_nga_egm08_25.tif
    # sha256 4191d471eefebf24091b56dbc604353cb3b8cf8cc70e448bb9ae56a272bef17a
    curl -O https://cdn.proj.org/us_nga_egm96_15.tif
    # sha256 db493027562c9b004d7220fa881f5603adada4e1c5029b933fa7de4547b0e78d
    gdal_translate -of ENVI us_nga_egm08_25.tif egm08.bin
    gdal_translate -of ENVI us_nga_egm96_15.tif egm96.bin
    python3 scripts/geoid-grids.py egm08.bin 4321 8640 6 osm-raster/data/egm2008-15.bin
    python3 scripts/geoid-grids.py egm96.bin 721 1440 1 osm-raster/data/egm96-15.bin

EGM2008 keeps every sixth point of every sixth row (the 15-minute points of
the 2.5-minute grid). Each output grid is 1440 x 721 points, 0.25 degrees
apart: row 0 is 90N, row 720 is 90S, column 0 is 180W, column 1439 is
179.75E. Undulations are rounded to
centimetres, differenced along each row and then down each column, zigzag
encoded as 16-bit integers, split into a plane of low bytes and a plane of
high bytes, and compressed with zlib: 0.74 MB (EGM2008) and 0.58 MB (EGM96)
instead of 4.2 MB of floats each. src/vertical.rs decodes them.
"""

import sys
import zlib

import numpy as np

ROWS, COLS = 721, 1440


def main(source: str, rows: int, cols: int, every: int, target: str) -> None:
    grid = np.fromfile(source, dtype="<f4").reshape(rows, cols)[::every, ::every]
    assert grid.shape == (ROWS, COLS), grid.shape
    cm = np.round(grid.astype(np.float64) * 100).astype(np.int64)
    rows = np.diff(cm, axis=1, prepend=0)
    both = np.diff(rows, axis=0, prepend=0)
    assert np.abs(both).max() < 2**15
    both = both.astype(np.int32)
    zigzag = ((both << 1) ^ (both >> 31)).astype("<u2")
    planes = zigzag.view(np.uint8).reshape(-1, 2)
    data = planes[:, 0].tobytes() + planes[:, 1].tobytes()
    with open(target, "wb") as out:
        out.write(zlib.compress(data, 9))


if __name__ == "__main__":
    main(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5])
