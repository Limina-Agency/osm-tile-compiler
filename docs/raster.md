# Raster: elevation tiles and reprojection

`osm-raster` is the workspace's raster crate: it reads GeoTIFF and Cloud
Optimized GeoTIFF (COG) files, locally or over HTTP range requests, warps
them to Web Mercator, and writes the results as tiles. Nothing links GDAL or
PROJ; coordinate systems come from proj4rs and the EPSG definitions the
vector data layers already use.

The command line's raster commands, `dem`, `contours` and `reproject`, are
behind the `raster` feature, which is on by default.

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

## Contour lines: `contours`

```sh
# GLO-30 tiles in a directory: zooms 9 to 14, intervals chosen by zoom
osm-tile-compiler contours glo30/ -o contours.pmtiles

# 10 m lines with every 50 m major, zooms 12 to 15, over HTTP
osm-tile-compiler contours https://example.org/dem/utm34.tif -o contours.pmtiles \
  --interval 10:50 --min-zoom 12 --max-zoom 15 --bounds 19.7 49.1 20.3 49.4
```

`contours` reads the same sources as `dem` and writes one vector layer
(`contour` by default, MVT, gzip) in PMTiles or MBTiles:

- **Lines:** each tile's heights are warped from the sources on a 256 px
  grid with an 8 px margin, so lines continue across tile edges, then traced
  with marching squares (the `contour` crate), clipped to the tile plus a
  4 px buffer and simplified (Douglas–Peucker, `--simplify` tile pixels,
  0.5 by default). No elevation archive is needed first.
- **Fields:** `ele`, the height in metres (an integer), and `level`, 1 on
  major lines and 0 on minor ones, for styling and labels.
- **Intervals:** `--interval auto` (default) gives minor/major spacing of
  100/500 m at z9, 50/250 at z10, 25/100 at z11, 20/100 at z12 and 10/50
  from z13. A number fixes the minor spacing at every zoom (every fifth line
  major); `MINOR:MAJOR` sets both.
- **No data:** lines stop where no source has data, instead of tracing the
  edge of the hole. The metadata lists the layer and its fields
  (`vector_layers`) and the intervals of each zoom.

The four GLO-30 tiles over Małopolska (2° × 2°), z9–z14 with the auto
intervals, on the same 4 vCPU container: 17,580 tiles, 1.35 million lines,
68 MB, 43 s, at most 380 MB of memory. `inspect` and `verify` read the
archive like any vector archive.

## Relief in the style

`style` adds relief to the basemap's style (OSM Bright), and so does an
offline style pack (`--offline`):

```sh
osm-tile-compiler style basemap.pmtiles --terrain terrain.pmtiles --contours contours.pmtiles > style.json
osm-tile-compiler style basemap.pmtiles --hillshade https://tiles.example.org/terrain.json --offline pack/
```

- `--hillshade URL` adds a `raster-dem` source (`--dem-encoding`,
  `--dem-tile-size`; Terrarium and 512 px by default, as `dem` writes) and a
  hillshade layer above the land cover and below the water, roads and
  labels. `--terrain URL` also raises the map in 3D, from a second source on
  the same archive, as MapLibre advises so that hillshade keeps its
  resolution.
- `--contours URL` adds minor and major contour lines at the same depth,
  and labels the major lines' heights below the basemap's labels, in the
  style's own Noto Sans (so an offline pack's glyphs cover them).
- URLs are PMTiles paths or URLs (`pmtiles://` is added), TileJSON URLs
  ending in `.json`, or `{z}/{x}/{y}` tile URLs.

## Reprojection: `reproject`

```sh
# Coordinates: X Y pairs, or the first two fields of each CSV line or stdin line
osm-tile-compiler reproject 426857.988 5427937.523 --from EPSG:32634 --to EPSG:4326
osm-tile-compiler reproject points.csv --from EPSG:2180 --to EPSG:3857 -o points-3857.csv
cut -f1,2 gps.tsv | osm-tile-compiler reproject - --from EPSG:4326 --to tile:14

# A vector file, written as GeoJSON
osm-tile-compiler reproject parcels.gpkg --to EPSG:3857 -o parcels-3857.geojson

# A UTM DEM to a Web Mercator COG whose blocks are the XYZ tiles of zoom 12
osm-tile-compiler reproject utm34.tif -o dem-3857.tif --align web-mercator
```

- **Coordinates:** each line's first two fields (split by commas, tabs or
  spaces) are replaced by the transformed ones, or by the `Z/X/Y` of the
  tile holding the point with `--to tile:Z`; headers and the other fields
  pass through. Degrees are written with 8 decimals and metres with 3, about
  a millimetre.
- **Vector files:** GeoJSON, Shapefile, GeoPackage, FlatGeobuf and
  GeoParquet, read as `compile --data` reads them (their declared system,
  or `--from`), written as a GeoJSON FeatureCollection with a `crs` member,
  or one feature a line for `.geojsonl`.
- **Rasters:** one band (`--band`) of GeoTIFFs, COGs, directories or URLs,
  mosaicked first wins, becomes a float32 COG: NaN where no source has data,
  DEFLATE with the floating-point predictor, average overviews until one
  block holds the image. The target needs an EPSG code (the GeoTIFF names its
  system by one). `--align pixels` (default) puts pixel edges on multiples
  of the resolution, as `gdalwarp -tap`; `--align web-mercator` uses the
  pixels and blocks of the XYZ tile grid at `--zoom` (GDAL's
  GoogleMapsCompatible tiling scheme), so each block is a tile and each
  overview the zoom below.

The COG is written by the crate's own writer: blocks are compressed in
parallel as they are warped and each overview is made from the level below
as its rows complete. GDAL's validator accepts the result. For the UTM 34N
COG above (4876 × 7475 pixels of 30 m) to zoom 12's grid (6144 × 9472
pixels, 6 overviews, 173 MB):

| | Time |
| --- | ---: |
| `reproject --align web-mercator` | 2.5 s |
| `gdalwarp -of COG -co TILING_SCHEME=GoogleMapsCompatible -r bilinear -multi` | 10.4 s |

The full-resolution values agree with gdalwarp's to 0.13 m on average. The
difference is a design choice, not a bug: when it shrinks a raster (here
30 m pixels to 38 m), gdalwarp widens its bilinear kernel to smooth, and
`reproject` does not. The overviews differ more, because GDAL's COG
driver makes them with another resampling.

### Default data: Copernicus GLO-30

The examples and tests use the Copernicus GLO-30 DEM: global, 30 m, free to
use with attribution, and published as COGs on AWS open data
(`s3://copernicus-dem-30m/`, `https://copernicus-dem-30m.s3.amazonaws.com/`).
Its heights are orthometric (EGM2008). Credit it with `--attribution`, for
example `© DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018
provided under COPERNICUS by the European Union and ESA`.
