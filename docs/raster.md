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
  overlap, the first wins, unless priorities or `--blend` say otherwise;
  each source can also say what its heights are measured from (see
  [Merging sources](#merging-sources-priorities-datums-and-seams)).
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
  `encoding`, `tileSize`, the sources, the resampling and the precision,
  and when used, the blend width (`raster.blend_m`) and each source's
  datum, offset, priority and geoid (`raster.sources`).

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
  mosaicked as `dem` mosaics them (priorities, datums, `--blend`), becomes
  a float32 COG: NaN where no source has data,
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

## Merging sources: priorities, datums and seams

Field teams fly drones and borrow LiDAR over the places that matter, and
want them merged with a national DEM and Copernicus GLO-30 into one DEM and
one elevation archive. `dem`, `contours` and `reproject` all take several
sources, and each source argument can carry keys after it, separated by
commas, as `compile --data` does:

```sh
# A drone survey (ellipsoidal heights, 1.5 m too high on the checkpoints) over
# a national DEM and GLO-30, with 50 m seams
osm-tile-compiler dem "drone.tif,vertical=ellipsoid,offset=-1.5" nmt-pl/ glo30/ \
  -o terrain.pmtiles --blend 50

# The same mosaic as one float32 COG in the national grid
osm-tile-compiler reproject "drone.tif,vertical=ellipsoid,offset=-1.5" nmt-pl/ glo30/ \
  --to EPSG:2180 --resolution 1 --blend 50 -o merged.tif
```

- **`priority=<N>`:** where sources overlap, the higher priority wins; equal
  priorities (0 by default) keep the order given, the first winning. A
  directory or list file passes its keys to every file in it, and a line of
  a list file may carry keys of its own.
- **`vertical=geoid|ellipsoid`:** what the heights are measured from.
  GLO-30 and most national DEMs give heights above the geoid (roughly mean
  sea level, or a national height system close to it); this is the
  default, and such heights are kept. Drone photogrammetry and LiDAR
  referenced to GNSS often give heights above the WGS84 ellipsoid instead,
  which are higher by the geoid undulation N: from -107 to +86 m worldwide,
  about +40 m over southern Poland. With `vertical=ellipsoid`, N is
  subtracted at each pixel, `H = h - N`.
- **`offset=<M>`:** metres added to every height, after the datum change:
  a known bias, or the difference between the geoid and a national height
  system.
- **`--geoid <NAME|FILE>`:** the geoid model `vertical=ellipsoid` uses.
  `egm2008` (the default) is the model GLO-30's heights refer to; `egm96` is
  SRTM's. Both are bundled as 15-minute grids (0.74 and 0.58 MB in the
  binary), public domain data from the US National Geospatial-Intelligence
  Agency, by way of PROJ's grids (`osm-raster/data/NOTICE`). A GeoTIFF of
  undulations in metres also works: PROJ's full 2.5-minute
  `us_nga_egm08_25.tif` (80 MB, from `https://cdn.proj.org/`) or a national
  geoid model. Grids are interpolated bilinearly. Where a grid has no value,
  the source's pixels count as nodata.
- **`--blend <M>`:** by default the first source wins up to its edge, which
  leaves a step wherever two surveys disagree, and hillshade draws every
  step as a line. With `--blend`, where a source ends (its edge, or a hole of
  nodata) over a source below it, the two are mixed over that many metres
  of ground: the weight of the upper source is a smoothstep of the distance
  to its boundary divided by the blend width, 0 at the boundary and 1 a
  blend width inside. Heights stay the upper source's beyond the band, and
  the lower source's outside it; where nothing lies below, the upper source
  is kept to its edge. The band is measured on a grid widened by the blend
  width, so it continues across tile and block edges. 0 (the default)
  writes exactly what earlier versions wrote. Widths over 1024 pixels at the
  warped resolution are narrowed to that.

Accuracy of the datum change:

| Geoid | Against | RMS | 99% of points | Worst |
| --- | --- | ---: | ---: | ---: |
| bundled EGM96, bilinear | NGA's EGM96 test points (spherical harmonics) | | | 0.06 m |
| bundled EGM2008, bilinear | the full 2.5' EGM2008 grid, within 80° | 0.07 m | 0.31 m | 2.7 m |
| bundled EGM96 | the full 2.5' EGM2008 grid, within 80° | 0.64 m | 2.8 m | 12 m |
| bundled EGM96 | the same, over Poland | 0.24 m | | 0.85 m |

The worst cases of the 15-minute grids are in high mountains, where the
geoid has detail finer than 28 km: in the Tatras the bundled EGM2008 misses
0.3 m. GLO-30's own vertical accuracy is a few metres, so the bundled grid
is enough to merge with it; give the full grid with `--geoid` for
centimetre work. The tests check the six EGM96 test values NGA publishes
with its F477 program, and EGM2008 against the full grid at Kraków,
Zakopane and Rysy.

A test with GLO-30 itself, near Zakopane: one GLO-30 tile copied to a 10 m
UTM raster 40 m higher, as an ellipsoidal survey would be, mosaicked over
GLO-30 (`reproject`, 10 m pixels, 4.4 by 4.5 km of survey):

| Mosaic | Inside the survey, against GLO-30 | Step at its edge |
| --- | ---: | ---: |
| first wins | +40.00 m | 40.00 m |
| `--blend 150` | +40.00 m | 0.13 m |
| `vertical=ellipsoid` (bundled EGM2008) | -2.46 m | 2.46 m |
| `vertical=ellipsoid --blend 150` | -2.46 m | 0.008 m |
| `vertical=ellipsoid --geoid us_nga_egm08_25.tif` | -2.44 m | 2.43 m |
| `vertical=ellipsoid --geoid egm96` | -2.06 m | 2.06 m |

EGM2008's N is about 42.4 m there, not the flat 40 m the copy added, hence
the -2.4 m; with real ellipsoidal heights the remainder is the two surveys'
disagreement. Over the survey the bundled EGM2008 grid stays within 0.07 m
of the full one (0.035 m RMS).

Blending costs time only where sources meet: each tile or block there warps
every source over the widened grid instead of stopping at the first that
covers it.

## Job API

The QGIS plugin and other hosts run the raster commands as job kinds of the
worker protocol and the C ABI, through the library's convention functions:
`run_dem` (kind `dem`), `run_contours` (kind `contours`) and
`run_raster_mosaic` (kind `raster_mosaic`, the raster form of `reproject`).
Each takes a JSON request mirroring the command's options in camelCase,
reports progress as stages (`open`, then `tiles` or `blocks`, then `write`)
with fractions, stops when cancelled (returning `cancelled`, with no output
left behind), and returns a report with what the command prints.

`sources` entries are strings (a path, directory, URL or `.txt` list, as
on the command line, without keys) or objects:

```json
{"path": "drone.tif", "verticalDatum": "ellipsoid", "verticalOffset": -1.5, "priority": 1}
```

Every kind also takes `band`, `sourceCrs`, `sourceNodata`, `cache` (`"2G"`,
`"512M"` or a number of MiB), `threads`, `blend` (metres) and `geoid`
(`"egm2008"`, `"egm96"` or a GeoTIFF path). `bounds` is
`{"north", "south", "east", "west"}` and cannot cross the antimeridian.

`dem`:

```json
{
  "sources": [{"path": "drone.tif", "verticalDatum": "ellipsoid", "priority": 1}, "glo30/"],
  "output": "terrain.pmtiles",
  "archive": "pmtiles", "encoding": "terrarium", "format": "png",
  "precision": "auto", "tileSize": 512, "minZoom": 0, "maxZoom": "auto",
  "bounds": {"north": 49.4, "south": 49.1, "east": 20.3, "west": 19.7},
  "resampling": "bilinear", "nodataHeight": 0, "blend": 50,
  "name": "Terrain", "description": "...", "attribution": "..."
}
```

Its report, here for the survey test above (`drone.tif` over one GLO-30
tile, zooms 10 to auto, `blend` 150; the second source shortened):

```json
{
  "output": "terrain.pmtiles", "archive": "pmtiles", "encoding": "terrarium",
  "format": "png", "precision": "auto", "tileSize": 512, "minZoom": 10, "maxZoom": 13,
  "bounds": {"north": 49.3, "south": 49.24, "east": 19.98, "west": 19.88},
  "tiles": 16, "bytes": 1659688, "warpedTiles": 9, "sourcePixelsRead": 434612,
  "httpRequests": 0, "httpBytes": 0, "blend": 150.0, "seconds": 0.20,
  "sources": [
    {
      "path": "drone.tif", "crs": "EPSG:32634", "width": 444, "height": 452,
      "overviews": 0, "sampleType": "Float32", "nodata": null, "resolution": 9.98,
      "bounds": {"north": 49.2906, "south": 49.2494, "east": 19.9609, "west": 19.8990},
      "verticalDatum": "ellipsoid", "verticalOffset": 0.0, "priority": 1,
      "geoid": "EGM2008 (15' grid)"
    },
    {"path": "glo30/Copernicus_DSM_COG_10_N49_00_E019_00_DEM.tif", "crs": "EPSG:4326",
     "verticalDatum": "geoid", "priority": 0, "geoid": null, "...": "..."}
  ]
}
```

`resolution` is the ground size of a pixel's shorter side at the source's
centre, in metres.

`contours` takes `sources`, `output`, `archive`, `minZoom` (9), `maxZoom`
(14), `bounds`, `interval` (`"auto"`, a number of metres or
`"MINOR:MAJOR"`), `simplify` (0.5), `layer` (`"contour"`), `resampling`,
`name` and `attribution`, with the shared keys. Its report has `output`,
`archive`, `layer`, `minZoom`, `maxZoom`, `intervals` (`[{"zoom", "minor",
"major"}]`), `bounds`, `tiles`, `tilesChecked`, `lines`, `bytes`,
`httpRequests`, `httpBytes`, `blend`, `seconds` and `sources`.

`raster_mosaic` takes `sources`, `output` (a `.tif`), `to` (the target, an
EPSG code; `EPSG:3857` by default), `align` (`pixels` or `web-mercator`),
`zoom` (with `web-mercator`: a zoom or `"auto"`), `resolution` (with
`pixels`), `bounds`, `resampling`, `blockSize` (256 or 512) and `overviews`
(true), with the shared keys. Its report has `output`, `crs`, `width`,
`height`, `resolution`, `extent` (`[min x, min y, max x, max y]` in the
target), `zoom`, `overviews` (the factors), `blockSize`, `blocks`,
`emptyBlocks`, `bytes`, `httpRequests`, `httpBytes`, `blend`, `seconds` and
`sources`.

Requests are checked before any work starts: unknown keys, bad choices,
zooms beyond 24, a missing output directory or geoid grid fail as
`invalid_request`, and so does a source that cannot be opened.

### Default data: Copernicus GLO-30

The examples and tests use the Copernicus GLO-30 DEM: global, 30 m, free to
use with attribution, and published as COGs on AWS open data
(`s3://copernicus-dem-30m/`, `https://copernicus-dem-30m.s3.amazonaws.com/`).
Its heights are orthometric (EGM2008), the default geoid of
`vertical=ellipsoid`. Credit it with `--attribution`, for
example `© DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018
provided under COPERNICUS by the European Union and ESA`.
