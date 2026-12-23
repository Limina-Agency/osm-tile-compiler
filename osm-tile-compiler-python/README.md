# osm-tile-compiler for Python

Python bindings for [osm-tile-compiler](https://github.com/Limina-Agency/osm-tile-compiler):
compile an OpenStreetMap `.osm.pbf` extract into an OpenMapTiles or
Shortbread basemap (one PMTiles or MBTiles archive), with your own GeoJSON,
GeoPackage, GeoParquet or GeoDataFrame layers; read the tiles back as Arrow
tables for GeoPandas, DuckDB and Polars, or write them as GeoParquet; pull
OSM objects into GeoPackages, count tags, clip and merge PBFs and apply edits
back; bring an extract up to date with change files, and cut, diff, patch,
sign and verify the archives; make elevation and contour tiles from GeoTIFF
or COG rasters, and reproject points and rasters without GDAL or PROJ.

The bindings are built with [PyO3](https://pyo3.rs) and
[maturin](https://www.maturin.rs) as abi3 wheels: one wheel per platform
serves CPython 3.10 and later, with nothing else to install (no GDAL, PROJ
or PyArrow).

## Install

```sh
pip install osm-tile-compiler              # from PyPI, once a release is published there
pip install "osm-tile-compiler[geopandas]" # with GeoPandas, PyArrow and Shapely
```

Wheels are built for Linux (x86_64 and arm64, glibc 2.28 or later), macOS
(arm64 and x86_64) and Windows (x86_64); each GitHub release also carries
them. Elsewhere pip builds the source distribution, which needs a Rust
toolchain. To build a wheel from a checkout:

```sh
pip install maturin
maturin build --release        # the wheel lands in ../target/wheels
pip install ../target/wheels/osm_tile_compiler-*.whl
```

Output derived from OpenStreetMap data is under the ODbL: credit
"© OpenStreetMap contributors". The OpenMapTiles schema and each supplemental
dataset carry their own terms; see the crate README.

## Example

```python
import threading
import osm_tile_compiler as otc

token = otc.CancelToken()       # token.cancel() from any thread stops the compile

def show(progress: otc.Progress) -> None:
    print(f"{progress.stage}: {progress.message} {progress.overall:.0%}")

try:
    result = otc.compile(
        "/data/poland.osm.pbf",
        "/data/maps/krakow.pmtiles",
        "/data/omt-sources",
        "/data/tmp",
        bounds=(19.79, 49.97, 20.22, 50.13),  # west, south, east, north
        read="near_area",
        max_zoom=14,
        exclude_layers=["housenumber"],
        sources_policy="fetch_missing",
        threads=4,
        progress=show,
        cancel=token,
    )
    print(result["result"]["tiles"], "tiles in", result["archive"])
except otc.Cancelled:
    print("stopped")
except otc.Error as error:
    print(error.kind, error.stage, error)

otc.verify("/data/maps/krakow.pmtiles")
otc.extract("/data/maps/krakow.pmtiles", "/data/maps/old-town.pmtiles",
            bounds=(19.92, 50.05, 19.95, 50.07))
delta = otc.diff("/data/maps/old.pmtiles", "/data/maps/new.pmtiles", "/data/maps/update.delta")
otc.apply("/data/maps/old.pmtiles", "/data/maps/update.delta", "/data/maps/rebuilt.pmtiles")
```

## Functions

Paths are `str` or `os.PathLike`; pass absolute ones. Boxes are
`(west, south, east, north)` in degrees; one whose west is greater than its
east crosses the antimeridian. Outputs must not exist yet. Reports are plain
dicts, the same fields the command line prints with `--json`.

| Function | What it does | `progress` | `cancel` |
|---|---|---|---|
| `compile(input_pbf, output, sources, temp_dir, **options)` | Compiles a basemap | yes | yes |
| `extract(source, output, *, bounds, polygon, min_zoom, max_zoom)` | Cuts an area or zooms out of a PMTiles archive | no | yes |
| `update(input, output, *, change_files, replication, until, max_diffs, clip, threads)` | Applies `.osc`/`.osc.gz` files and replication diffs to a PBF (experimental) | yes | yes |
| `diff(base, target, output)` | Writes the delta from one archive to another | no | no |
| `apply(base, delta, output)` | Applies a delta | no | no |
| `read_delta_manifest(path)` | Reads a delta's manifest | no | no |
| `inspect(path)` | Reads every part of an archive; problems are listed, not raised | no | no |
| `verify(path)` | `inspect`, raising `ArchiveInvalid` (with `.report`) on any problem | no | no |
| `read_features(archive, *, zoom, layers, bounds, clip, threads)` | An archive's features at one zoom as an Arrow table (`Features`) | no | yes |
| `write_archive_features(archive, output, *, zoom, layers, bounds, clip, threads)` | Writes them as GeoParquet, one file per layer | no | yes |
| `fetch_sources(directory, *, datasets, mode)` | Downloads or checks the supplemental datasets | yes | yes |
| `fetch_extract(directory, area, *, index_url)` | Downloads a Geofabrik extract by name or id | yes | yes |
| `write_search_index(archive, output, *, threads)` | Builds the offline search index of an archive | no | yes |
| `SearchIndex(path)` | Opens an index, or the one beside an archive; `.search(text, *, near, within, layers, limit)` | no | no |
| `write_building_levels(archive, output, *, threads)` | Writes the building-level archive of a basemap | no | yes |
| `style(archive_url, *, glyphs, sprite, sar, tile_format)` | The MapLibre style for an archive, as JSON text | no | no |
| `write_style_pack(directory, archive_url, **options)` | Writes the style with its glyphs and sprite for offline use | yes | yes |
| `kit(input_pbf, directory, sources, temp_dir, *, dem, sign_key, **options)` | Writes one area as one signed directory for offline use: basemap, search index, relief and style | yes | yes |
| `verify_kit(directory, *, trusted_keys)` | Checks a kit's signature and every file | yes | yes |
| `write_martin_config(inputs, output, *, fonts, sprites)` | Writes a Martin tile server configuration | no | no |
| `TileServer(archives, *, address, style_pack)` | Serves archives, TileJSON, styles and a map page on a background thread; a context manager | no | no |
| `dem(sources, output, **options)` | Makes raster-dem elevation tiles from GeoTIFF or COG rasters | yes | yes |
| `warp_raster(sources, output, **options)` | Warps rasters to a float32 Cloud Optimized GeoTIFF in another system | yes | yes |
| `reproject_points(x, y, from_crs, to_crs)` | Transforms numbers, lists or numpy arrays of coordinates | no | no |
| `point_to_tile(x, y, zoom, crs="EPSG:4326")` | The `(z, x, y)` of the XYZ tile holding a point | no | no |
| `osm_layers(input, output, *, filters, bounds, polygon, geometry, routes, tags, all_tags, threads, temp_dir, overwrite)` | Writes the OSM objects matching tag filters as point, line, polygon and route layers of a GeoPackage (or GeoJSON) | yes | yes |
| `osm_tag_census(input, *, bounds, polygon, key, top, threads, temp_dir)` | Counts tag keys, with each key's most common values | yes | yes |
| `osm_edits(extract, edits, output=None, *, change_output, upload_change_output, dry_run, threads)` | Applies edits made to `osm_layers` GeoPackages back to the extract, and writes the OsmChange | yes | yes |
| `pbf_info(input)` | A PBF's header: box, replication state, writing program | no | no |
| `pbf_clip(input, output, *, bounds, polygon, filters, references, overwrite, threads)` | Cuts an area or the objects matching tag filters into a new PBF | yes | yes |
| `pbf_merge(inputs, output, *, overwrite, threads)` | Merges sorted PBFs | yes | yes |
| `changed_area(input, output, *, changes, replication, until, max_diffs, bounds, clip, tiles, zoom, min_zoom, overwrite, threads)` | Writes where change files or diffs change the data, as GeoJSON boxes and a tile list | yes | yes |
| `data_info(source, *, temp_dir)` | What a data file (or GeoDataFrame) holds, read as a data layer would read it | no | no |
| `compile_data_layers(data_layers, output, *, tile_format, min_zoom, max_zoom, bounds, name, description, attribution, temp_dir)` | Tiles data layers into an archive of their own, without OSM data | yes | yes |
| `append_layers(archive, data_layers, output, *, min_zoom, max_zoom, temp_dir)` | Adds data layers to an existing archive's tiles, as a new archive | yes | yes |
| `tile_size_grid(archive, output, *, zooms)` | Writes every tile as a GeoJSON square with its size | yes | yes |
| `schema_layers(schema="openmaptiles")` | The layers a schema (`"openmaptiles"`, `"shortbread"` or a YAML file) writes | no | no |
| `verify_schema(schema)` | Runs a YAML schema's examples | no | no |
| `keygen(path)`, `sign(file, key)`, `verify_signature(file, *, trusted_keys, signature)` | Ed25519 keys and signatures for archives, deltas and extracts | no | no |
| `capabilities()` | This build's version, job kinds, tile formats, schemas and output formats | no | no |
| `run_job(kind, request=None)` | Runs any request of the C ABI (`docs/c-abi.md`), as a dict | yes | yes |

`compile`'s options mirror the Rust `BasemapRequest`: `extra_inputs`,
`format` (`"pmtiles"`/`"mbtiles"`, default by extension), `sources_policy`
(`"use_present"`, `"fetch_missing"`, `"fetch_and_verify"`), `omit_sources`
(ids from `SUPPLEMENTAL_DATASETS`, or `["all"]`), `bounds`, `polygon` (a
GeoJSON or `.poly` file), `read` (`"whole_extract"`, `"near_area"`), `center`
(`(longitude, latitude, zoom)`), `name`, `description`, `attribution`,
`gzip_level`, `min_zoom`, `max_zoom`, `threads`, `layers` or `exclude_layers`
(names from `LAYERS`), `languages`, `building_levels`, `search_index`,
`tile_format` (`"mvt"`, the default, or `"mlt"` for MapLibre Tiles), `sar`,
`sort_memory`, `schema`, and `data_layers`: a list of dicts that add layers of
other vector data (GeoJSON, CSV, Shapefile, GeoPackage, FlatGeobuf,
GeoParquet), such as
`{"layer": "stations", "source": {"path": "stations.csv"}, "min_zoom": 12}`
(the form is in the repository's `docs/data-layers.md`); a `source` may
also be a GeoDataFrame or any Arrow table with WKB geometry (see below).
`features` names a directory to also write every feature as GeoParquet.
It returns `archive`, `format`, `bounds`, `building_levels`,
`search_index` and `features` (each a path or report, or None),
`result` (the compile's statistics), `supplemental_inputs`,
`omitted_sources` and `manifest` (the `basemap-manifest` document).

## GeoPandas, DuckDB, Polars and PyArrow

`read_features` returns a `Features` table with `__arrow_c_stream__`, the
Arrow PyCapsule interface, so the tools read it without a copy and the
wheel needs no PyArrow. Its columns are `source_layer`, `id`, `zoom`,
`tile_x`, `tile_y`, `geometry` (WKB in WGS84, `geoarrow.wkb`), then one per
attribute. By default each feature is cut to its tile's own square, so the
pieces of neighbouring tiles meet without overlapping; join them by `id`.

```python
features = otc.read_features("monaco.pmtiles", layers=["building"])
gdf = features.to_geopandas()          # geopandas.GeoDataFrame.from_arrow(features)
table = pyarrow.table(features)
frame = polars.DataFrame(features)
duckdb.sql("SELECT class, count(*) FROM features GROUP BY ALL")
```

The other way, a data layer's `source` can be a GeoDataFrame (its `crs` is
used), or any object with `__arrow_c_stream__` whose geometry is WKB: a
column marked `geoarrow.wkb`, or a binary column named `geometry`. Give
options for it as `{"data": table, "crs": "EPSG:2180"}`.

```python
parcels = geopandas.read_file("parcels.gpkg")
otc.compile(pbf, "out.pmtiles", "sources", "temp", data_layers=[
    {"layer": "parcels", "source": parcels, "min_zoom": 13},
    {"layer": "sensors", "source": duckdb.sql("SELECT id, ST_AsWKB(geom) AS geometry FROM sensors")},
])
```

The table is written to GeoParquet in `temp_dir` for the compile and
removed afterwards. With `features="out-features"`, `compile` writes every
feature it renders as GeoParquet, one file per layer, whole and with the
zooms it shows at; the repository's `docs/features.md` has the columns.

The raster functions take the command line's options as keywords
(`docs/raster.md` in the repository). `sources` is one path or URL, or a
list of GeoTIFFs, COGs, directories, URLs or `.txt` lists.

- `dem`: `encoding` (`"terrarium"` or `"mapbox"`), `format` (`"png"` or
  `"webp"`), `precision` (`"auto"`, `"full"` or metres), `archive`,
  `tile_size`, `min_zoom`, `max_zoom` (None for the data's own), `bounds`,
  `resampling`, `nodata_height`, `band`, `source_crs`, `source_nodata`,
  `cache_mib`, `threads`, `name`, `description` and `attribution`.
- `warp_raster`: `to` (an EPSG code, default `"EPSG:3857"`), `align`
  (`"pixels"` or `"web-mercator"`, which puts the COG on the XYZ tile grid
  of `zoom`), `zoom`, `resolution`, `bounds`, `resampling`, `block_size`,
  `overviews`, `band`, `source_crs`, `source_nodata`, `cache_mib` and
  `threads`.
- `reproject_points` returns what it was given: a pair of floats, of lists,
  or of float64 numpy arrays (any shapes that broadcast). Points that do not
  transform become NaN.

```python
otc.dem("glo30/", "terrain.pmtiles", attribution="© Copernicus")
otc.warp_raster("utm34.tif", "dem-3857.tif", align="web-mercator")
x, y = otc.reproject_points(easting, northing, "EPSG:32634", "EPSG:4326")
```

## OSM data, PBF tools and edits

These are the operations the QGIS plugin runs. Reports are the library's
own, with camelCase keys, as the command line prints them with `--json`.

```python
otc.pbf_info("poland.osm.pbf")["replicationSequenceNumber"]

# What is in the area, before choosing what to extract or compile.
census = otc.osm_tag_census("poland.osm.pbf", bounds=(19.79, 49.97, 20.22, 50.13), top=5)
for key in census["keys"][:10]:
    print(key["key"], key["count"], [v["value"] for v in key["values"]])

# OSM objects into a GeoPackage: points, lines, polygons and hiking routes.
otc.osm_layers("poland.osm.pbf", "krakow.gpkg", bounds=(19.79, 49.97, 20.22, 50.13),
               filters=["amenity", "shop", "highway=footway|path"], routes=["hiking"],
               tags=["name", "amenity", "shop", "highway"])
gdf = geopandas.read_file("krakow.gpkg", layer="points")

# A smaller PBF to compile from: the area, with every way kept whole.
otc.pbf_clip("poland.osm.pbf", "krakow.osm.pbf", bounds=(19.79, 49.97, 20.22, 50.13))
```

Edits made in the GeoPackage (in QGIS, or with GeoPandas and Fiona) go back
into the extract with `osm_edits`, which also writes them as an OsmChange
for JOSM; `changed_area` then lists the tiles they touch, for a partial
rebuild. The repository's `docs/osm-layers.md`, `docs/osm-edits.md` and
`docs/pbf-tools.md` describe the filters and files.

## Your own data, with or without OSM

`data_info` reads a file as a data layer would, so you see its coordinate
system, geometry kinds, extent and attributes before a compile. A GeoPackage
with several tables needs `{"path": ..., "table": ...}`.

```python
otc.data_info({"path": "parcels.gpkg", "table": "parcels"})
# {'format': 'geopackage', 'crs': 'EPSG:2180', 'features': 18234,
#  'geometries': {'polygon': 18234}, 'bounds': [...], 'attributes': {...}}

# An archive of only your layers: no OSM extract, no supplemental datasets.
otc.compile_data_layers(
    [{"layer": "parcels", "source": parcels_gdf, "min_zoom": 12},
     {"layer": "sensors", "source": "sensors.csv"}],
    "parcels.pmtiles", max_zoom=15,
)

# Or added to a basemap you already have; "merge": True puts the features
# into the archive's layer of the same name.
otc.append_layers("krakow.pmtiles", [{"layer": "sensors", "source": "sensors.geojson"}],
                  "krakow-sensors.pmtiles")
otc.tile_size_grid("krakow-sensors.pmtiles", "sizes.geojson", zooms=[14])
```

`schema_layers("shortbread")` lists a schema's layers, for `layers=` and
`exclude_layers=`. A layer's `source` is a path, a dict, a GeoDataFrame or an
Arrow table, as for `compile`.

`kit` takes `compile`'s options but `format`, `schema`, `features` and
`sort_memory`, writes the `sar` layer and the search index unless told not to,
and makes hillshade and contour lines from `dem`:

```python
otc.kit("malopolskie.osm.pbf", "tatras", "sources", "tmp",
        bounds=(19.70, 49.15, 20.25, 49.35), read="near_area",
        dem="copernicus-glo30", sign_key="team.key")
otc.verify_kit("tatras", trusted_keys=["team.key.pub"])["trusted"]  # True
```

`run_job(kind, request)` runs any request the C ABI takes, in the camelCase
form `docs/c-abi.md` gives, for anything without a function here; for
example `otc.run_job("style", {...})`. `capabilities()["jobKinds"]` lists
them.

## Progress and cancellation

`progress` is called on the calling thread with a `Progress`: `stage` (for
`compile`, an id from `COMPILE_STAGES`; for `update`, `scan`, `replication`,
`read_changes` or `apply`), `message`, `fraction` of the stage (or None) and
`overall` (or None). A compile reports each stage as it starts and then at
most every 200 ms.

`cancel` is a `CancelToken`, which any thread can set without the GIL, or a
callable returning True to stop; a compile asks about every 50 ms and stops
within about a second. A stopped call raises `Cancelled` and leaves nothing
at its output. Ctrl-C on the main thread stops `compile`, `extract` and
`update` the same way and raises `KeyboardInterrupt`. An exception raised by
`progress` or `cancel` stops the call and is raised from it.

`diff`, `apply`, `inspect`, `verify`, `pbf_info`, `data_info` and the
signing functions take no callbacks: the library offers
none for them. They release the GIL; a Ctrl-C is raised when they return.

## Errors

Every library error is an `osm_tile_compiler.Error` with `kind` (a stable id)
and `stage` (the compile stage of a failure, or None): `Cancelled`,
`InvalidRequest`, `DownloadError`, `OutOfSpace`, `Failed`, and
`ArchiveInvalid` from `verify`.

## Tests

```sh
pip install maturin pytest
maturin build --release && pip install ../target/wheels/osm_tile_compiler-*.whl
pytest
```

The tests compile `../fixtures/monaco.osm.pbf` without the supplemental
datasets and work on the archive, and run the scripts in `examples/`. The
GeoPandas, PyArrow, Polars and DuckDB tests are skipped unless those are
installed; `OTC_TEST_GIS=1 scripts/check-python.sh` installs them.

## Examples

`examples/` holds scripts that run on any extract (Monaco's is in
`../fixtures`):

- `basemap.py`: compile, verify, search, and read buildings into GeoPandas.
- `osm_to_geopackage.py`: count tags, write amenities and shops as a
  GeoPackage and footpaths as GeoJSON, and cut a smaller PBF.
- `own_data.py`: tile a GeoDataFrame and a GeoJSON polygon without OSM data,
  then measure and read the tiles.
