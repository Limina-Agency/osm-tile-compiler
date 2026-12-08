# Features as GeoParquet and Arrow

The features of a map can leave it as tables for GIS tools: GeoPandas,
DuckDB, QGIS, Polars, GDAL, Apache Sedona, BigQuery. There are two ways to
get them.

- **With a compile** (`compile --features <DIR>`): every feature the compile
  renders, once, whole, with its attributes and the zooms it shows at. This
  is the data of the map before it is cut into tiles.
- **From an archive** (`features <ARCHIVE> --output <DIR>`): the features of
  the tiles at one zoom, read back out of any PMTiles or MBTiles archive,
  MVT or MapLibre Tiles, including ones another tool wrote. Geometry is as
  the tiles hold it: simplified for that zoom and cut at the tile edges.

Both write one [GeoParquet 1.1](https://geoparquet.org/releases/v1.1.0/)
file per layer. From Python, `read_features` also hands an archive's
features straight to GeoPandas, DuckDB, Polars or PyArrow as an Arrow table,
with no file in between.

```sh
osm-tile-compiler compile monaco.osm.pbf --output monaco.pmtiles --sources sources/ --features monaco-features
osm-tile-compiler features monaco.pmtiles --output monaco-z14
osm-tile-compiler features monaco.pmtiles --output centre --zoom 12 --layers water,poi --bounds 7.40 43.72 7.44 43.75
```

```python
import geopandas
buildings = geopandas.read_parquet("monaco-features/building.parquet")
```

```sql
-- DuckDB
SELECT class, count(*) FROM 'monaco-features/poi.parquet' GROUP BY class;
```

From Rust, set `BasemapRequest::features` to a `FeatureExport`, or call
`features::write_archive_features`; `features::read_archive_features` returns
the features in memory. The export needs the `geoparquet` cargo feature,
which is on by default (inside `data-sources`).

## The files

Each layer is `<layer>.parquet` in the directory (characters other than
letters, digits, `_` and `-` become `_`). The directory must not exist; it
is written beside itself as `<DIR>.part` and renamed into place only when
everything succeeded, so a failed or cancelled run leaves nothing behind.

| Column | Type | |
|---|---|---|
| `id` | uint64, optional | The feature id: in an OpenMapTiles archive the OSM id × 10, plus 1 for a node, 2 for a way, 3 for a relation. Empty when the feature has none. |
| `min_zoom`, `max_zoom` | uint8 | With a compile, the zooms the feature shows at, within the compile's zooms. From an archive, the zoom read. |
| `geometry` | WKB | Longitude and latitude, WGS84 (`OGC:CRS84`). |
| `bbox` | struct of `xmin`, `ymin`, `xmax`, `ymax` (double) | The geometry's box, GeoParquet 1.1's covering column, so readers can skip row groups by area. |
| attributes | | One optional column per attribute any feature of the layer has, sorted by name. |

An attribute's column is boolean, int64, double or string: integers and
doubles in the same attribute make a double, and any other mix makes a
string. An attribute whose name is one of the fixed columns gets `_`
appended (`id_`). With a compile, attributes the profile keeps for itself
(names starting with `__`) are left out.

The `geo` metadata gives the GeoParquet version, the geometry types the file
holds and its bounds. Rows are in source order, with a compile, or tile by
tile, from an archive, in row groups of 65,536, compressed with zstd. The
bytes depend only on the input and the request, not on the threads.

## With a compile

The export takes the features as the profile renders them, after the layer
and zoom selection and before they are cut into tiles. So a road is one
line however many tiles it crosses, a polygon keeps its holes, and nothing
is simplified. Features outside `--bounds` or the area are left out by their
box.

`--features` cannot be combined with `--resume`. It costs a spill of every
feature to the temporary directory while tiles are rendered, about as many
bytes as the feature files themselves, and the merge after the pipeline.

## From an archive

`features` reads every tile of one zoom: the archive's highest by default,
where features have their full detail. Each feature comes once per tile it
is in. By default it is cut to the tile's own square, so a point in a tile's
buffer is left to the tile it lies in and the pieces of a line or polygon
from neighbouring tiles meet without overlapping; `--no-clip` keeps each
feature as its tile holds it, buffer included. Join a feature's pieces by
`id` (GeoPandas `dissolve(by="id")`, PostGIS `ST_Union ... GROUP BY id`).

Polygons are rebuilt from the tile's rings by their winding, as the vector
tile specification says: each exterior ring with the holes that follow it. A
few polygons may not be valid as GIS tools check it: the tiles' integer
coordinates can make a small ring touch itself, and a concave polygon cut at
a tile edge can run along that edge. `shapely.make_valid` (GeoPandas
`make_valid()`, DuckDB `ST_MakeValid`) repairs them.
`--layers` keeps only some layers and `--bounds` only the tiles that meet a
box.

## In Python

```python
import osm_tile_compiler as otc

otc.compile("monaco.osm.pbf", "monaco.pmtiles", "sources", "temp", features="monaco-features")
otc.write_archive_features("monaco.pmtiles", "monaco-z14", zoom=14)

features = otc.read_features("monaco.pmtiles", layers=["building"])
gdf = features.to_geopandas()                      # or geopandas.GeoDataFrame.from_arrow(features)
table = pyarrow.table(features)                    # any Arrow PyCapsule consumer
duckdb.sql("SELECT source_layer, count(*) FROM features GROUP BY ALL")
```

`read_features` returns an object with `__arrow_c_stream__`, the [Arrow
PyCapsule interface](https://arrow.apache.org/docs/format/CDataInterface/PyCapsuleInterface.html),
so the wheel needs no PyArrow of its own. Its columns are `source_layer`, `id`,
`zoom`, `tile_x`, `tile_y`, `geometry` (`geoarrow.wkb`, `OGC:CRS84`), then
one column per attribute any feature has, typed as in the files. The
attribute columns of every layer are together in one table; select a layer
for its own.
