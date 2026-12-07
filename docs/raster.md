# Raster: elevation tiles and reprojection

`osm-raster` is the workspace's raster crate: it reads GeoTIFF and Cloud
Optimized GeoTIFF (COG) files, locally or over HTTP range requests, warps
them to Web Mercator, and writes the results as tiles. Nothing links GDAL or
PROJ; coordinate systems come from proj4rs and the EPSG definitions the
vector data layers already use.

The command line's raster commands are behind the `raster` feature, which is
on by default.

## Elevation tiles: `dem`

```sh
# Copernicus GLO-30 tiles in a directory, Terrarium PNG, zooms 0 to auto
osm-tile-compiler dem glo30/ -o terrain.pmtiles

# A national DEM in UTM, read over HTTP; only the blocks the tiles need are fetched
osm-tile-compiler dem https://example.org/dem/utm34.tif -o terrain.pmtiles --bounds 19.7 49.1 20.3 49.4

# Mapbox Terrain-RGB in MBTiles, up to zoom 13
osm-tile-compiler dem dem.tif -o terrain.mbtiles --encoding mapbox --max-zoom 13
```

`dem` writes raster-dem tiles, the elevation tiles MapLibre GL JS, MapLibre
Native (iOS, Android) and Mapbox draw hillshade and 3D terrain from:

- **Sources:** GeoTIFF or COG files with heights in one band (any sample
  type), directories of them, URLs, or `.txt` lists of any of these. Their
  coordinate system comes from their GeoKeys (`--source-crs` overrides it):
  any EPSG code, PROJ string or WKT proj4rs can express, so geographic
  grids, UTM zones and national grids all work. Their nodata value comes
  from the `GDAL_NODATA` tag (`--source-nodata` overrides it). Where sources
  overlap, the first wins.
- **Warp:** only the highest zoom is warped from the sources, choosing each
  source's overview as gdalwarp does and transforming coordinates on a
  lattice refined until it is within an eighth of a source pixel (gdalwarp's
  approximate transformer). Lower zooms average the zoom above, ignoring
  pixels with no data.
- **Highest zoom:** with `--max-zoom auto`, the first zoom whose pixels are
  as fine as the finest source's, at the source's latitude. 30 m data at
  49°N gives z12 with 512 px tiles.
- **Encoding:** `terrarium` (Mapzen; steps of 1/256 m) or `mapbox`
  (Terrain-RGB; steps of 0.1 m). Pixels with no data get `--nodata-height`
  (0 m by default).
- **Precision:** with `--precision auto` heights are rounded to about 1/64 of
  a pixel's ground width (a power of two of the encoding's step, at most
  16 m): a quarter metre at z12, 4 m at z8. Hillshade and terrain cannot show
  the difference at the zoom's scale, and the archive is about half the size.
  `full` keeps every step; a number fixes the step in metres.
- **Images:** PNG (default) or lossless WebP. With the pure-Rust encoders
  this build uses, PNG is about 35% smaller than WebP for elevation tiles.
- **Archive:** PMTiles (default) or MBTiles (`.mbtiles` or `--archive`),
  in tile-id order, with identical tiles stored once. The metadata records
  `encoding`, `tileSize`, the sources, the resampling and the precision.

The style needs a `raster-dem` source with the same `encoding` and
`tileSize`:

```json
"sources": {
  "dem": { "type": "raster-dem", "url": "pmtiles://terrain.pmtiles", "encoding": "terrarium", "tileSize": 512 }
},
"layers": [{ "id": "hillshade", "type": "hillshade", "source": "dem" }],
"terrain": { "source": "dem", "exaggeration": 1.0 }
```

`serve` gives a raster-dem archive such a style (hillshade over 3D terrain),
and `inspect` and `verify` check its images' signatures and sizes.

### Size and speed

Four GLO-30 tiles over Małopolska (2° × 2°, 30 m), z0–z12, 512 px tiles, on a
4 vCPU cloud container:

| Settings | Tiles | Archive | Time |
| --- | ---: | ---: | ---: |
| PNG, `--precision auto` (default) | 1148 | 222 MB | 12 s |
| PNG, `--precision full` | 1148 | 456 MB | 12 s |
| WebP, `--precision auto` | 1148 | 349 MB | 13 s |

The warp is 2.5 to 3 times as fast as gdalwarp on the same grid and matches
it to 0.0007 m with exact transforms; `benchmarks/raster/README.md` has the
comparison.

### Default data: Copernicus GLO-30

The examples and tests use the Copernicus GLO-30 DEM: global, 30 m, free to
use with attribution, and published as COGs on AWS open data
(`s3://copernicus-dem-30m/`, `https://copernicus-dem-30m.s3.amazonaws.com/`).
Its heights are orthometric (EGM2008). Credit it with `--attribution`, for
example `© DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018
provided under COPERNICUS by the European Union and ESA`.
