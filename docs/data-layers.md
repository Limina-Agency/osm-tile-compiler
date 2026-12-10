# Data layers

A compile can write layers of other vector data beside the OpenMapTiles
basemap: parcels from a GeoPackage, stations from a CSV, districts from a
Shapefile, anything from GeoJSON, FlatGeobuf or GeoParquet. Each file
becomes one tile layer of the same archive, at the zooms you choose, with
the attributes you keep. Every reader is pure Rust; nothing needs GDAL, so
the same compile runs on a server, a laptop or a phone.

```sh
osm-tile-compiler compile berlin.osm.pbf --output berlin.pmtiles --sources omt-sources \
  --data "districts=bezirke.json,zoom=8-14,attributes=namgem,rename=namgem:name" \
  --data "landmarks=landmarks.csv,zoom=12-14" \
  --data "parcels=parcels.gpkg,table=flurstuecke,crs=EPSG:25833,min-zoom=13"
```

## Formats

| Format | Extensions | Geometry | Coordinate system read from |
|---|---|---|---|
| GeoJSON | `.geojson`, `.json` | any | RFC 7946 WGS84; a GeoJSON 2008 `crs` member at the start or end of the file |
| Newline-delimited GeoJSON | `.geojsonl`, `.geojsons`, `.ndjson`, `.jsonl` | any | WGS84 |
| CSV, TSV | `.csv`, `.tsv` | points from two columns, or WKT / hex WKB in one | WGS84 unless `crs` is given |
| Shapefile | `.shp` (with `.dbf`, `.shx`) | any | `.prj` beside it |
| GeoPackage | `.gpkg` | any, one feature table | `gpkg_spatial_ref_sys` |
| FlatGeobuf | `.fgb` | any | its header |
| GeoParquet 1.0, 1.1 | `.parquet`, `.geoparquet` | WKB | the `geo` metadata (PROJJSON); a plain Parquet file with a WKB `geometry`, `geom` or `wkb` column is read as WGS84 |

A `format` key overrides the extension. FlatGeobuf, GeoParquet and
reprojection from anything but WGS84 and Web Mercator come with the crate
features `flatgeobuf`, `geoparquet` and `reproject`, all in the default
`data-sources` feature; the C ABI and Python builds turn it on. A build
without one refuses that input when the request is checked.

Geometry collections are split into their parts, which keep the feature's
id and attributes. Z and M values are dropped. Features without geometry, or
with coordinates that are not finite, are skipped and counted.

## Coordinate systems

Coordinates are reprojected to WGS84 when they are read. A file's own
declaration is used unless the input's `crs` overrides it; `crs` takes
`EPSG:<code>` (also `urn:ogc:def:crs:EPSG::<code>`, an opengis.net URL or a
bare number), `OGC:CRS84`, a PROJ string or WKT 1 or 2. Reprojection is
proj4rs (a pure-Rust port of PROJ.4, 2D, no grid shifts) with the EPSG table
of crs-definitions; WKT goes through proj4wkt. WGS84, ETRS89, NAD83, GDA94
and the other datums within about a metre of it are read as WGS84 without a
shift: at zoom 14 a pixel is about ten metres.

A file that declares nothing is read as WGS84. If its coordinates cannot be
longitudes and latitudes (beyond ±360 or ±90), the read fails and says to
give the input's `crs`, rather than putting the features off the map.

Checked on Berlin's official district boundaries from the Geoportal Berlin
WFS: read in EPSG:25833 (whose GeoJSON names its CRS after the features),
they land within 10⁻⁶ degrees of the same service's EPSG:4326 output.

## Into tiles

Each data layer is written after the profile's layers, in the request's
order, with:

- **Zooms**: `min_zoom` and `max_zoom`, within the compile's zooms [default:
  the compile's]. The archive's `vector_layers` entry gives the zooms the
  layer actually holds.
- **Attributes**: all of them, or only `attributes`, less
  `exclude_attributes`, renamed by `rename_attributes`. Values keep their
  type: strings, numbers (whole numbers as integers) and booleans; nested
  values (GeoJSON objects and arrays, Parquet lists) become their JSON text,
  as Tippecanoe writes them. Empty values are left out.
- **Ids**: the `id_attribute`'s whole-number value, else the format's own id
  (GeoJSON's `id`, GeoPackage's primary key, the record number of a
  Shapefile or FlatGeobuf), else the feature's position in the file.
- **Geometry**: clipped to each tile with the profile's 4-pixel buffer,
  simplified per zoom as the profile's features are (0.1 pixels, 1/16 at the
  highest zoom), and polygons under a pixel are dropped at the zooms where
  they are that small. Features are not merged, thinned or ranked.

Features are read within the compile's bounds plus one tile at the layer's
highest zoom, so the tiles there are complete; lower zooms, like a compile
that reads only near its area, show what lies near the area. The archive
covers the compile's area, as it does without data layers.

A data layer may be named like one of the profile's layers, such as `poi`,
to add features to it; that layer must then be one the compile writes, and
the compile is no longer one the parity measurement covers
(`parity_verified` is false). Two data layers may share a name: their
features go into one layer.

Data layers work with any schema ([schemas.md](schemas.md)). With Shortbread
or a YAML schema, "the profile's layers" are that schema's: a data layer named
like one of them adds to it, and OpenMapTiles' post-processing (point density
and geometry merging) applies to no layer, data layers included. The
attribution is the schema's, followed by each data layer's. A YAML schema
can also read the same files as sources of its own, through its feature
rules ([schemas.md](schemas.md#file-sources)). `style --layer-styles`
draws data layers with [style blocks](styles.md).

The archive's metadata lists each data layer in `vector_layers` with its
fields, as it lists the profile's, and under `data_layers` with the file
name, format and number of features it came from. Each layer's
`attribution` is added to the archive's. The compile's result
(`CompileResult::data_layers`, `--json`) reports per layer the features
read, those outside the area, those without geometry and the coordinate
system they were read in.

Data layers work with MVT and MLT tiles, PMTiles and MBTiles, area and
polygon compiles, and resumable compiles: a checkpoint records the data
files' sizes and times and is discarded when one changes.

## Command line

`--data <LAYER>=<FILE>[,<KEY>=<VALUE>...]`, repeated for more layers. Keys:

| Key | Meaning |
|---|---|
| `format` | `geojson`, `geojson_seq`, `csv`, `shapefile`, `geopackage`, `flatgeobuf`, `geoparquet` (or an extension) |
| `table` | the GeoPackage feature table, needed when the file holds several |
| `crs` | the coordinate system, over what the file says |
| `zoom` | `<MIN>-<MAX>`, or one zoom |
| `min-zoom`, `max-zoom` | each on its own |
| `attributes` | the attributes to keep, separated by `\|` |
| `exclude` | attributes to leave out, separated by `\|` |
| `rename` | `<FROM>:<TO>` pairs, separated by `\|` |
| `id` | the attribute that holds the feature id |
| `attribution` | credit added to the archive's attribution |
| `lon`, `lat` | CSV coordinate columns [default: found by name: `longitude`, `lon`, `lng`, `long`, `x`; `latitude`, `lat`, `y`] |
| `geometry` | a CSV column of WKT or hex WKB [default: `wkt`, `geometry`, `geom`, `the_geom`, `wkb`] |
| `delimiter` | the CSV separator, one character or `tab` [default: tab for `.tsv`, else a comma] |

A comma that is not followed by one of these keys belongs to the value
before it, so paths, PROJ strings and WKT may hold commas.

`--data-layers <FILE.json>` reads a JSON array of data layers (or an object
with one under `data_layers`), in the Rust API's form; relative paths are
relative to the file:

```json
[
  {
    "layer": "parcels",
    "source": { "path": "parcels.gpkg", "table": "flurstuecke", "crs": "EPSG:25833" },
    "min_zoom": 13,
    "attributes": ["id", "area"],
    "rename_attributes": { "id": "parcel" },
    "attribution": "© GeoBasis-DE"
  },
  {
    "layer": "stations",
    "source": { "path": "stations.csv", "csv": { "longitude": "x", "latitude": "y" } }
  }
]
```

`data-info <FILE>[,<KEY>=<VALUE>...] [--json]` reads a file as `--data`
would and prints its format, coordinate system, feature count, geometry
types, bounds in WGS84 and attributes with their types, for checking a file
before compiling it.

## Without a basemap: data-tiles

`data-tiles` tiles data layers into an archive of their own, with no OSM
extract and no supplemental datasets. The result is an overlay to draw
over a basemap, for example as a second source in MapLibre or a second
vector tile layer in QGIS ([qgis.md](qgis.md)):

```sh
osm-tile-compiler data-tiles --data "districts=bezirke.json,attributes=name" \
  --data "stations=stations.csv" --output overlay.pmtiles --max-zoom 14
```

It takes the same `--data` and `--data-layers`, and writes PMTiles or
MBTiles (by the extension), with MVT or MLT tiles (`--tile-format`). The
options:

- `--min-zoom` and `--max-zoom` set the zooms [default: 0 to 14]. Each
  layer's own zooms narrow them.
- `--bounds W S E N` keeps only the tiles within a box. The default is the
  data's extent. The header declares those bounds.
- `--name`, `--description` and `--attribution` set the metadata. The
  attribution is the layers' own, with no OpenMapTiles or OpenStreetMap
  credit added.

Geometry is clipped to each tile with a 4-pixel buffer. Below the top zoom
it is simplified to a tenth of a pixel, and features under a pixel are
dropped. The metadata says `"type": "overlay"`. It lists the layers in
`vector_layers`, with their fields typed `String`, `Number` or `Boolean`,
and in `data_layers` as a compile does. A run that finds no features, or
that is cancelled, leaves no archive. From Rust, the
`run_compile_data_layers` job takes a `CompileDataLayersRequest`.

## Into an archive already compiled: append-layers

`append-layers` adds data layers to an existing archive without the OSM
extract and without compiling again, as Tippecanoe's `tile-join` adds
layers. It is for a team in the field that has only the `.pmtiles`:

```sh
osm-tile-compiler append-layers krakow.pmtiles \
  --data "sectors=sectors.gpkg,attributes=name|team|status" \
  --data "found=finds.csv,zoom=12-14" \
  --output krakow-field.pmtiles
```

The archive may be PMTiles or MBTiles (by its extension), of MVT or MLT
tiles, gzipped or, in PMTiles, uncompressed; it is only read. The output is
a new file, PMTiles or MBTiles by its extension, which must not exist yet
and must not be the archive. It keeps the archive's tile encoding,
compression, zooms and center. The options:

- `--data` and `--data-layers` give the layers as for `data-tiles`. A layer
  is tiled exactly as `data-tiles` and `compile --data` tile it: the same
  readers, attributes, simplification, dropping of features under a pixel
  below the top zoom, and 4-pixel buffer, within the new features' extent.
- `--min-zoom` and `--max-zoom` set the zooms the layers are added at,
  within the archive's [default: the archive's]. Each layer's own zooms
  narrow them.
- A layer name the archive already has is refused, unless the layer says
  `merge=true` (`"merge": true` in JSON). Its features are then appended to
  that layer in the tiles they reach, after the layer's own.

Each tile the new features reach is decompressed, the new layers are added
after its own layers, which keep their bytes, and it is compressed again. A
layer that merges is decoded and written again with the new features after
its own. A tile the new features reach that the archive lacks is created
with only the new layers; every other tile is copied byte for byte. The
metadata is the archive's, with the new layers in `vector_layers` (with
their fields typed; a merged layer's zooms and fields grow), in
`data_layers`, their credits after the `attribution`, and the bounds grown
if the new features reach beyond them. A run that is cancelled or fails
leaves no output.

From Rust, `run_append_layers` takes an `AppendLayersRequest`. As JSON, for
the job kind `append_layers`:

```json
{
  "archive": "krakow.pmtiles",
  "data": [
    {"layer": "sectors", "source": {"path": "sectors.gpkg"}, "attributes": ["name", "team"]},
    {"layer": "poi", "source": {"path": "finds.csv"}, "minZoom": 12, "merge": true}
  ],
  "output": "krakow-field.pmtiles",
  "minZoom": 10,
  "maxZoom": 14
}
```

`minZoom` and `maxZoom` are optional. The report (also what `--json`
prints), here for 2,000 points and 200 polygons added to a Berlin basemap:

```json
{
  "archive": "berlin.pmtiles",
  "output": "berlin-field.pmtiles",
  "format": "pmtiles",
  "tileFormat": "mvt",
  "minZoom": 0,
  "maxZoom": 14,
  "bounds": {"north": 52.6783, "south": 52.33446, "east": 13.762245, "west": 13.08283},
  "layers": ["field"],
  "mergedLayers": [],
  "tiles": 1075,
  "tilesCopied": 95,
  "tilesChanged": 843,
  "tilesCreated": 137,
  "bytes": 42310671,
  "dataLayers": [{"layer": "field", "file": "berlin-field.geojson", "format": "geojson", "features": 2200, "outside_bounds": 0, "without_geometry": 0, "crs": "EPSG:4326"}],
  "warnings": [],
  "seconds": 0.59
}
```

That took 0.6 s, against 14 s to compile Berlin again. On a Małopolskie
basemap of 11,264 tiles (52 s to compile), 110 features in one valley took
0.65 s (84 tiles changed), and 22,000 features over the whole region 4.9 s
(8,925 tiles changed, 1,084 created).

## Rust

```rust
use osm_tile_compiler::{BasemapRequest, DataInput, DataLayer};

let mut request = BasemapRequest::new("berlin.osm.pbf", "berlin.pmtiles", "omt-sources", "tmp");
let mut parcels = DataInput::new("parcels.gpkg");
parcels.table = Some("flurstuecke".into());
let mut layer = DataLayer::new("parcels", parcels).zooms(13, 14);
layer.attributes = Some(vec!["id".into(), "area".into()]);
request.data_layers.push(layer);
```

`DataInput` describes only where features come from and how to read them;
it knows nothing of tiles or schemas. `DataInput::read(bounds, visit)` hands
every feature to `visit` as a `SourceFeature` (an id, a WGS84 `geo_types`
geometry and typed properties), for code that maps features itself, such as
a custom schema. `DataLayer` adds the tile layer, zooms and attributes. Both
are `serde` types: snake_case keys, camelCase accepted for the multi-word
ones.

## C ABI and Python

The `compile_basemap` job takes `dataLayers`, a list in the same JSON form
(camelCase keys such as `minZoom` and `idAttribute` work too). Python's
`compile` takes `data_layers`, a list of dicts in that form; paths may be
`pathlib.Path` objects. Unknown keys are refused, so a typo fails the
request rather than being ignored.

In Python a `source` may also be a table in memory: a GeoDataFrame, whose
`crs` is used, or any object with the Arrow PyCapsule interface
(`__arrow_c_stream__`: PyArrow, Polars, DuckDB) whose geometry is WKB, in a
column marked `geoarrow.wkb` or a binary column named `geometry`. Options
for it go in a dict with the table as `data`:
`{"layer": "sensors", "source": {"data": table, "crs": "EPSG:2180"}}`. The
table is written to GeoParquet in the compile's temporary directory and
read like any other GeoParquet file.

The same layers go to Python's `compile_data_layers` (an archive of only
data layers) and `append_layers` (added to an archive; a layer may carry
`"merge": True`), and a `source` alone to `data_info`, which reports what
a compile would read from it: format, coordinate system, features by
geometry kind, extent and attributes, as `data-info --json` does.

## Limits

- Only GeoParquet's WKB encoding is read, not GeoArrow's native encodings;
  the same holds for Arrow tables given in Python.
- GeoJSON's legacy `crs` member is found only in the first or last 64 KiB.
- Reprojection is 2D and has no grid shifts (NTv2, NADCON): datums that
  need one for sub-metre accuracy are a few metres off.
- A Shapefile's `.cpg` and its `.dbf` code page mark are not applied: text
  is read as UTF-8, with invalid bytes replaced. Most current Shapefiles
  (Natural Earth's among them) are UTF-8.
- Features are not merged or thinned at low zooms, so a dense point layer
  should start at a zoom where its tiles stay small; the compile warns about
  tiles above 1 MiB.
