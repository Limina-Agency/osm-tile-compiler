# osm-tile-compiler for Python

Python bindings for [osm-tile-compiler](https://github.com/Limina-Agency/osm-tile-compiler):
compile an OpenStreetMap `.osm.pbf` extract into an OpenMapTiles-schema
basemap (one PMTiles or MBTiles archive), bring an extract up to date with
change files, and cut, diff, patch, inspect and verify the archives; make
elevation tiles from GeoTIFF or COG rasters, and reproject points and rasters
without GDAL or PROJ.

The bindings are built with [PyO3](https://pyo3.rs) and
[maturin](https://www.maturin.rs) as abi3 wheels: one wheel per platform
serves CPython 3.10 and later. They are not on PyPI yet; build a wheel from
this directory:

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
| `write_martin_config(inputs, output, *, fonts, sprites)` | Writes a Martin tile server configuration | no | no |
| `TileServer(archives, *, address, style_pack)` | Serves archives, TileJSON, styles and a map page on a background thread; a context manager | no | no |
| `dem(sources, output, **options)` | Makes raster-dem elevation tiles from GeoTIFF or COG rasters | yes | yes |
| `warp_raster(sources, output, **options)` | Warps rasters to a float32 Cloud Optimized GeoTIFF in another system | yes | yes |
| `reproject_points(x, y, from_crs, to_crs)` | Transforms numbers, lists or numpy arrays of coordinates | no | no |
| `point_to_tile(x, y, zoom, crs="EPSG:4326")` | The `(z, x, y)` of the XYZ tile holding a point | no | no |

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

`diff`, `apply`, `inspect` and `verify` take no callbacks: the library offers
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
datasets and work on the archive.
