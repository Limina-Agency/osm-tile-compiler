#!/usr/bin/env python3
"""Rebuilds osm-raster/data/egm96-15.bin, the EGM96 geoid grid osm-raster
bundles for `vertical=ellipsoid` sources.

Source: us_nga_egm96_15.tif from the PROJ data CDN (OSGeo PROJ-data,
us_nga/), "Derived from work by NGA. Public Domain": the US National
Geospatial-Intelligence Agency's EGM96 15-minute geoid undulation grid,
converted from egm96_15.gtx by PROJ.

    curl -O https://cdn.proj.org/us_nga_egm96_15.tif
    # sha256 db493027562c9b004d7220fa881f5603adada4e1c5029b933fa7de4547b0e78d
    gdal_translate -of ENVI us_nga_egm96_15.tif egm96.bin
    python3 scripts/egm96-grid.py egm96.bin osm-raster/data/egm96-15.bin

The grid is 1440 x 721 points, 0.25 degrees apart: row 0 is 90N, row 720 is
90S, column 0 is 180W, column 1439 is 179.75E. Undulations are rounded to
centimetres, differenced along each row and then down each column, zigzag
encoded as 16-bit integers, split into a plane of low bytes and a plane of
high bytes, and compressed with zlib: 0.58 MB instead of 4.2 MB of floats.
src/vertical.rs decodes it.
"""

import sys
import zlib

import numpy as np

ROWS, COLS = 721, 1440


def main(source: str, target: str) -> None:
    grid = np.fromfile(source, dtype="<f4").reshape(ROWS, COLS)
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
    main(sys.argv[1], sys.argv[2])
