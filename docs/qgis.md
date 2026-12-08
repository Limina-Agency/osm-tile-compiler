# QGIS

QGIS (3.40 and later; checked with 3.44) shows the archives as vector tile
layers. It reads MBTiles directly, and PMTiles or MLT archives through
`serve`. There are two ways to style them: QGIS's import of the MapLibre
style, or the native QGIS style that `style --format qml` writes.

## Adding an archive

An MBTiles archive opens as it is: Layer > Add Layer > Add Vector Tile
Layer, then a file connection to the `.mbtiles` file.

For PMTiles, and for MLT tiles, which QGIS does not decode, serve the
archive and add it as a connection to the server:

```sh
osm-tile-compiler serve berlin.pmtiles --mlt-as-mvt
```

`serve` prints the tile URL template of each archive:

```text
http://127.0.0.1:8080/tiles/<NAME>/{z}/{x}/{y}.<EXT>
```

`<NAME>` is the archive's file name without the extension. `<EXT>` is
`mvt`, or `mlt` for an MLT archive. With `--mlt-as-mvt`, an MLT archive's
tiles are decoded and written again as MVT, so the template ends in `.mvt`
for every archive. Then, in QGIS:

1. In the Browser panel, right-click Vector Tiles and choose New Generic
   Connection.
2. Give it a name and paste the URL template, for example
   `http://127.0.0.1:8080/tiles/berlin/{z}/{x}/{y}.mvt`.
3. Set Min. Zoom to 0 and Max. Zoom to the archive's top zoom (14 by
   default). QGIS zooms past it by scaling the top zoom's tiles.
4. Under Style URL, put `http://127.0.0.1:8080/styles/berlin.json`: the
   server's MapLibre style for the archive, which QGIS imports.
5. Click OK, then drag the connection onto the map.

Another device on the network can do the same when the server is started
with `--host 0.0.0.0`, using the server's address instead of 127.0.0.1.

## The native style

```sh
osm-tile-compiler style berlin.mbtiles --format qml --output berlin.qml
```

In the layer's properties, go to Symbology, then Style > Load Style, and
choose `berlin.qml`. Python does the same with
`layer.loadNamedStyle("berlin.qml")`. Set the project's background colour to
`#f8f4f0`, OSM Bright's land.

The style is written for the layer's schema: OpenMapTiles, with the `sar`
layer's styles when the archive has that layer, or Shortbread. When the
archive is a local file, its metadata says which. Otherwise give
`--schema openmaptiles|shortbread`, and `--sar` for the `sar` layer. It
follows OSM Bright, the bundled MapLibre style:

- the same colours;
- roads by class, with casings, tunnels and bridges;
- line widths that follow the zoom through `@vector_tile_zoom`, with OSM
  Bright's stops and the same exponential interpolation;
- labels for places, roads, waters, POIs and the `sar` layer.

There are no icons, because a QML file cannot carry a sprite. POIs and `sar`
points are drawn as coloured circles instead.

From Rust, the `run_style` job takes a `StyleRequest` with
`format: "qml"`. Without an `output`, the report carries the style.

An archive compiled with a YAML schema whose layers carry `style` blocks,
or with data layers, gets their styles too:

```sh
osm-tile-compiler style field.mbtiles --format qml --schema-file field.yml \
  --layer-styles teams.yml --output field.qml
```

Without the basemap's layers in the schema (or, with `--layer-styles` alone,
in a local archive's metadata) the QML holds only those styles. Colours by
category or range become a style per class, as QGIS's categorized and
graduated renderers list them ([styles.md](styles.md)).

## Compared with QGIS's import of the MapLibre style

QGIS converts a MapLibre style when it loads one from a Style URL or a
file (`QgsMapBoxGlStyleConverter`). Converting OSM Bright for a Monaco
archive with the `sar` layer gave 114 renderer styles, 28 labeling styles
and these warnings:

- `water-pattern`, `road_oneway`, `road_oneway_opposite`,
  `airport-label-major` and `place-city-capital`: the sprite icons could
  not be found. This was a converter run without a sprite. QGIS's dialog
  fetches the sprite when the style comes from a URL.
- `sar-point-label`: the expression `coalesce` is not supported, so the
  labels of `sar` points are left out.

Without the sprite, the POI icons, whose names are built from the POI's
class (`{class}_11`), are drawn as black dots, with no warning.

The native style has none of these gaps, except for the icons.

## Tile sizes

```sh
osm-tile-compiler tile-sizes berlin.pmtiles --output berlin-tiles.geojson --zoom 14
```

This writes a GeoJSON grid of the archive's tiles. Each feature is one
tile's square, with these properties:

- `bytes`: the size the tile is stored in;
- `raw_bytes`: its size decompressed;
- `features`;
- `<LAYER>_features` and `<LAYER>_bytes` for each layer.

Load the grid in QGIS and colour it by `bytes`, or by one layer's bytes, to
see where tiles are large and which layer makes them so. The grid reads
PMTiles and MBTiles, with MVT or MLT tiles. For raster tiles, it has only
the sizes. From Rust, use the `run_tile_size_grid` job.

## Data tiles

`data-tiles` tiles data layers into an archive of their own, without an OSM
extract. Draw it as a second vector tile layer over a basemap in QGIS. See
[data-layers.md](data-layers.md#without-a-basemap-data-tiles).
