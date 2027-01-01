# Changelog

## 0.8.0 (2027-01-01)

The library's API takes no breaking change. It is a new minor version
because older builds cannot apply the deltas it writes, and because every
archive's stored bytes change.

### New

- `pbf-split` splits an extract once into a directory of parts, and `compile`
  takes that directory as its input for small areas: central Kraków out of
  Poland takes 2.3 s and 250 MiB instead of 26.7 s and 2.1 GiB, for the same
  tiles. The split takes 99 s and 2.1 GB of disk. A split extract compiles
  areas only: without bounds or a polygon, or together with other extracts,
  it is refused. The library has it as `run_pbf_split`, the Python package as
  `pbf_split`.

### Performance

Large compiles hold less than half the memory and take about a quarter less
CPU than with the code just before these changes. Europe on a 4-core, 16 GB
GitHub runner peaks at 2.9 to 3.2 GiB instead of 6.1 to 6.7, and compiled in
56 minutes instead of 72 on the same machine; the last of them, with
osm-pbf-ingest 0.9.0, took another 4 to 5% off in a separate comparison. None
of them alters a tile: before and after, the archives are byte-identical, on
Europe as on single regions. The percentages below were measured change by
change and do not add up.

- The tile sort's buffers, nearly all of a large compile's peak memory, are a
  third to 60% of their size: the final merge takes more, smaller runs, and a
  buffered record's sort entry is 12 bytes instead of 32. River members and
  transit stops wait for the end of the read stage packed. The command line
  raises its open file limit to 1024 where it is lower, for the merge (#118).
- What a feature's records share is buffered and sorted once instead of once
  per tile, and the final merge hands whole tiles to the encoder threads
  instead of merging every record on one: Poland takes 513 s of CPU instead
  of 588, and the sort's temporary files are 9% smaller. A sort directory
  kept from an older build is not resumed.
- Merging nearby buildings at zoom 13 takes 17-31% less CPU on Berlin and
  Małopolskie. Clusters that end up below the minimum area are recognized
  from closer bounds, before their members are buffered; members far from any
  other are no longer converted; and comparing, noding and uniting what is
  left does less work (#118).
- Encoding tiles takes 12-14% less CPU on Berlin and 6-9% less on
  Małopolskie. Records that repeat the attributes of the one before them, as
  almost all buildings do, share them; polygons whose rings touch are checked
  without building geo's geometry graph; and a dissolve whose curves touch or
  overlap reuses the meeting points already found.
- Landcover and landuse shapes are projected and simplified once for all
  their zooms, and lines are simplified once. Rings inside a tile are not
  clipped, and checking and repairing invalid slices does less work (#118).
- Merging nearby landuse polygons takes 5-9% less CPU. The segments that can
  meet are searched for by their bounding boxes, four at a time, and the
  sines and cosines of rounded joins come from a shorter series, with the
  full one kept for the few angles where that could round differently.
- An object's tags pass from the reader to the profile without a string for
  every key and value, and encoding a tile allocates less: about 3% less CPU.
- Contour lines take less than half the CPU, 145 s instead of 340 on four
  Copernicus GLO-30 tiles at zooms 9 to 14, with the same tiles: a level
  passes over the parts of a tile's heights that it does not cross.
- With osm-pbf-ingest 0.9.0, a node store that fits in memory stays in the
  page cache on Linux. Other files read during the compile used to push it
  out, and lookups then waited for the disk.

### Changed

- Tiles are gzipped by libdeflate instead of zlib-rs, at level 4 by default
  instead of 6. Gzip took about a sixth of the final merge's CPU on Europe;
  libdeflate at 4 takes 32-42% less time than zlib-rs at 6, and its tiles
  come out about 0.7% smaller. Every archive's stored bytes change, but not
  what its tiles decode to: Europe's 22.8 million tiles decode to the same
  bytes as before. `--gzip-level` (and `gzipLevel`, `gzip_level`) still takes
  0 to 9, now as libdeflate's levels (#102).
- Deltas are format version 3 (`DELTA_VERSION`): a patch can rebuild a tile
  gzipped by libdeflate, as this build stores tiles. Version 1 and 2 deltas
  still apply; older builds refuse version 3 deltas, so update the apps that
  apply deltas before the machine that writes them (#102).
- The release binaries are built with fat LTO and profile-guided
  optimization, trained on compiles of Berlin and Małopolskie, and the
  Python wheels with fat LTO. With the changes below, and before the change
  of gzip, sharded compiles took 10% less time on Poland and 15% less on
  Germany than a plain release build of 0.7.1's code, for the same archives.
  `scripts/pgo.sh` makes the same build from source (#103).
- Sharded compiles (`OTC_SHARDS`, still an experiment) take less than half
  the disk: `OTC_SHARDS_DELETE=1` deletes each shard but the input once it is read, and
  on Linux the final merge gives the temporary tile data back to the file
  system as it reads it. Together they take the disk peak from 11.8 to
  5.5 GiB on Germany and from 5.7 to 2.5 GiB on Poland. A compile stopped
  while it reads cannot resume with `OTC_SHARDS_DELETE=1`; one stopped later
  can (#103).
- Sharded compiles index the next shard, and read it into the page cache,
  while the current one finishes. `OTC_SHARDS_PIPELINE=0` and
  `OTC_SHARDS_PREFETCH=0` turn these off (#103).

### Fixed

- `inspect` and `verify` no longer run out of memory on a corrupt archive
  whose directory claims a run of billions of tiles: they took a size for
  each one. A file of 476 bytes was enough.
- `inspect` and `verify` report an MLT tile whose streams claim to expand
  past a fixed limit as a problem instead of reserving the memory (#114).
- `diff` no longer leaves a delta behind when its changed-tile list cannot
  be written, which made the same command fail when run again (#109).
- The Linux Python wheels are attached to the release again. In 0.7.1 they
  built and imported, but writing their checksums into the folder the
  manylinux container had created failed, so only the macOS and Windows
  wheels and the source distribution were attached (#107).
- The lowest versions `Cargo.toml` allows for its dependencies build again;
  ureq is now 3.6 or later, for its handling of ranges of exact length
  (#111).

## 0.7.1 (2026-12-13)

### Fixed

- The Python wheels and source distribution are built and attached to the
  release again; 0.7.0 went out with its native downloads only. The code is
  the same as 0.7.0.

## 0.7.0 (2026-12-10)

### New

- The QGIS plugin shows what a run will use before it runs: Compile OSM
  basemap, Data layers to vector tiles, Append layers to archive, Package
  for teams and the dock list the OSM extract, area and zooms, the schema
  layers written and left out, the supplemental datasets read or left out,
  each project layer's tile layer name, features (in the area too),
  attributes, CRS and how it is read, rasters, edits and the files written,
  with what to check first (empty layers, layers outside the area, unsaved
  edits, datasets left out, MLT tiles QGIS cannot draw). The list follows
  the dialog's fields and opens the run's log. The dock can add project
  layers as tile layers.
- The QGIS plugin edits OSM layers locally: layers of a GeoPackage written
  by Extract OSM layers get a form for the field tags and a style showing
  `field:status`; Set field status sets them on the selected features; Apply
  OSM edits runs `osm_edits` after checking the layers and the extract. New
  job from template makes a SAR incident or disaster response GeoPackage
  with forms, styles and a layer styles file, and Draw statistical rings
  draws rings around an IPP. `styles.write_layer_styles` converts QGIS
  renderers and labels into style blocks ([qgis/README.md](qgis/README.md)).
- Schemas read files of your own: `sources` of type `geojson`,
  `geopackage` (every table, or one with `table`), `shapefile`,
  `flatgeobuf`, `geoparquet` and `csv` read their `local_path` (relative to
  the schema) with the data layer readers, and their features go through
  the feature rules as OSM elements do, with their attributes as tags and
  the GeoPackage table as `feature.source_layer`. A file that cannot be read
  fails the compile before the OSM extract is read (`docs/schemas.md`).
- Style blocks (`docs/styles.md`): a schema layer's `style` key, or a layer
  styles file, says how a tile layer is drawn (fill, line, circle and label,
  with colours by category or range, attribute filters and zooms). `style
  --schema-file FILE` and `--layer-styles FILE` (the style job's
  `customSchema` and `layerStyles`) draw them after the basemap in the
  MapLibre style and the QML, or alone for an archive without the basemap's
  layers; `--layer-styles-archive` (`layerStylesArchive`) puts an overlay
  archive's layers on a source of their own. The style report adds
  `basemap` and `blockStyles`. A schema with `style` keys or non-Planetiler
  sources no longer runs in Planetiler.
- `osm-edits` (`run_osm_edits`, `docs/osm-edits.md`) applies the edits made
  in QGIS to `osm-layers` GeoPackages to the extract they came from: tag
  edits, moved points, reshaped ways (the nodes of unchanged vertices kept,
  vertices snapped onto other ways joining them), new points, lines,
  polygons and multipolygons, and deleted features (with the nodes nothing
  else uses). It writes the edited extract with osm-pbf-ingest's
  `apply_changes`, as `update` does, and with `--change` and
  `--upload-change` OsmChange files, the second for JOSM without the
  team's `field:*` tags or the objects whose only changes were those.
  Several teams' files are merged; an object two files change differently
  is reported as a conflict and left alone, and edits that cannot apply
  (relation geometry, members of relations deleted) are reported as
  skipped with the reason.
- `osm-layers` GeoPackages hold two more tables for `osm-edits`:
  `otc_source` (what they were extracted from) and `otc_original` (each
  feature's object as written, with way node ids), plain tables outside
  `gpkg_contents` (`docs/osm-layers.md`, version 1 in `docs/formats.md`). The layers, and GeoJSON output, are unchanged.
- `vector_out::VectorWriter` writes plain attribute tables beside the
  layers (`add_table`, `write_row`) and blob values.

- The worker (`osm-tile-compiler [--parent-stdin] --request req.json`) runs
  every job kind of the C ABI: a request file holding the C ABI's envelope
  `{"abiVersion": 1, "kind": "...", "request": {...}}` runs that kind, with
  `progress` events (stage, message, fraction, overall) while it runs, then
  one `result` event with the kind's result, or one `error` event with its
  `errorKind`, `kind` and `stage`. Closing stdin under `--parent-stdin`
  cancels any kind. The compile request and its events are unchanged, and
  the protocol stays at version 1 (`docs/formats.md`).
- `capabilities [--json]` prints the version, the worker protocol and C ABI
  versions, the job kinds the worker and the C ABI run, and the tile
  formats, built-in schemas and archive formats this build writes, for hosts
  that hide what a build lacks. It is also a job kind, `capabilities`.
- Releases attach the Python bindings' abi3 wheels for the five release
  targets (manylinux_2_28 on Linux), and sign the macOS binaries (with
  notarization) and the Windows binary when the signing secrets are set
  (`RELEASING.md`). `packaging/` holds a Homebrew formula and winget
  manifests, which `scripts/fill-packaging.py` fills in for a release.
- The job kinds live in the library's `osm_tile_compiler::jobs` module,
  shared by the C ABI and the worker, with an adapter for operations that
  follow the `run_foo(request, progress, cancelled)` convention.
- PBF tools (`docs/pbf-tools.md`), each a command and a library function
  with a JSON request, progress and cancel: `pbf-info` (`run_pbf_info`)
  prints a PBF's header box, data timestamp, replication sequence and
  server, features, writing program, sort order and block count, without
  decompressing any data block; `pbf-merge` (`run_pbf_merge`) merges sorted
  extracts as `osmium merge` does; `pbf-clip` (`run_pbf_clip`) cuts a box or
  polygon out of a PBF with whole ways, and with `--filter` keeps only the
  objects whose tags match, as `osmium extract --strategy complete_ways` and
  `osmium tags-filter` do (on a 20 by 20 km box of Małopolskie, 3.4 s
  against osmium's 5.8 s, the same objects); `changed-area`
  (`run_changed_area`) writes where change files or replication diffs change
  the map as GeoJSON boxes, and optionally the `z/x/y` tiles they reach,
  without writing the updated PBF. Outputs are written beside the target
  and moved into place, so a failed or cancelled run leaves none;
  `--overwrite` replaces an existing one.
- `osm-layers` writes the points, lines, polygons and routes of a PBF that
  match tag filters (`--filter "amenity=shelter|hut,access!=private"`),
  within a box or polygon, as a GeoPackage 1.3 with an R-tree index or as
  GeoJSON, for QGIS and other GIS applications. Objects that intersect the
  area are kept whole; multipolygons are assembled as the compile
  assembles them. Tags go into columns of their own (`--tags`) or one JSON
  column (`--all-tags`). From Rust, `run_osm_layers`; the filter syntax is
  `parse_tag_filter`'s. See `docs/osm-layers.md`.
- `osm-tags` counts the tags of a PBF or an area of it: tagged nodes, ways
  and relations, and per key its count and most common values
  (`run_osm_tag_census`).
- `vector_out` writes vector layers as a GeoPackage or GeoJSON file, with
  no partial file left on an error or a cancel.
- A QGIS plugin in `qgis/` (QGIS 3.40 to 4.x, pure Python, GPL-2.0-or-later):
  an "OSM Tile Compiler" Processing provider with a tool per job kind
  (compile a basemap, with project layers as data layers; download datasets;
  inspect, verify, cut and tile-size archives; export for devices; extract
  OSM layers, tag census, update, what changed, merge, clip and describe
  extracts), a dock panel to compile an area and open it, share archives with
  phones and show PMTiles through `serve`, and an offline place search in the
  locator bar. It runs the installed command line tool through the worker
  envelope (falling back to the commands of 0.6), or the Python wheel, hides
  or disables tools whose kind `capabilities` lacks, and never downloads
  programs. `qgis/build_plugin.py` builds the plugin zip.
- The QGIS plugin packages for field teams: "Package for teams" writes one
  folder with the basemap (OSM with the team's edits, the `sar` layer and
  data layers), an overlay, terrain and contour tiles, an offline MapLibre
  style pack with relief and layer styles, MBTiles copies with QML styles
  for QGIS and QField, `manifest.json` and a README, and rebuilds only what
  changed on a re-run. "DEM to terrain tiles", "Contours from DEM", "Merge
  DEMs" and "Append layers to archive" run `dem`, `contours`,
  `raster_mosaic` and `append_layers`, and the dock shows terrain tiles as an
  elevation layer through QGIS's Terrarium and Terrain-RGB interpretations.
- `data-tiles` tiles data layers (`--data`, `--data-layers`) into an archive
  of their own, without an OSM extract. It writes PMTiles or MBTiles, with
  MVT or MLT tiles, as an overlay for any basemap
  ([docs/data-layers.md](docs/data-layers.md)). From Rust, use
  `run_compile_data_layers`.
- `serve --mlt-as-mvt` serves the tiles of MLT archives as MVT, decoded and
  encoded again on the fly, for viewers that read only MVT, such as QGIS. The
  `Serving` line prints each archive's tile URL template, for a QGIS Vector
  Tiles connection ([docs/qgis.md](docs/qgis.md)).
- `style --format qml` writes a native QGIS style for a vector tile layer:
  OpenMapTiles (with the `sar` layer) or Shortbread, close to OSM Bright,
  with zoom-dependent widths and labels, and no icons. The schema comes from
  a local archive's metadata or `--schema`. `--output` and `--json` work for
  the MapLibre style too. From Rust, use `run_style` with a `StyleRequest`.
- `tile-sizes` writes a GeoJSON grid of an archive's tiles, with each tile's
  bytes and each layer's features and bytes, for a GIS. From Rust, use
  `run_tile_size_grid`.
- Features as GeoParquet ([docs/features.md](docs/features.md)).
  `compile --features <DIR>` (`BasemapRequest::features`, `features` in the
  C ABI's `compile_basemap`, `features=` in Python) writes every feature
  the compile renders, whole and with the zooms it shows at, as one
  GeoParquet 1.1 file per layer with a `bbox` covering column. The files
  do not depend on the threads. The `features` command
  (`features::write_archive_features`) writes the features of any
  archive's tiles at one zoom the same way, PMTiles or MBTiles, MVT or MLT,
  each feature cut to its tile's own square; `features::read_archive_features`
  returns them in memory.
- Python: `read_features` hands an archive's features to GeoPandas,
  PyArrow, Polars and DuckDB as an Arrow table through the PyCapsule
  interface (geometry as `geoarrow.wkb`), with no PyArrow needed by the
  wheel; `write_archive_features` writes them as GeoParquet.
- Python: a data layer's `source` can be a GeoDataFrame or any Arrow table
  with WKB geometry (PyArrow, Polars, DuckDB).
- Python: `fetch_sources`, `fetch_extract`, `write_search_index` and
  `SearchIndex`, `write_building_levels`, `style`, `write_style_pack`,
  `write_martin_config` and `TileServer`, which mirror their commands.
- `append-layers ARCHIVE --data ... --output OUT` adds data layers to an
  archive that is already compiled, without the extract, as Tippecanoe's
  `tile-join` does: PMTiles or MBTiles of MVT or MLT tiles. The layers are
  tiled as `data-tiles` tiles them and added to the tiles they reach, whose
  own layers keep their bytes; tiles the archive lacks are created and the
  others are copied byte for byte. A layer name the archive has is refused
  unless the layer says `merge`. The metadata lists the new layers, their
  files and credits, and bounds grow to hold them
  ([docs/data-layers.md](docs/data-layers.md)). From Rust, use
  `run_append_layers` with an `AppendLayersRequest`.

- One memory budget for a compile: `--memory` (`BasemapRequest::memory`),
  by default what the machine has available less a tenth or 512 MiB.
  `ResourcePlan` splits it between the read stage, threads, the tile sort
  and page cache for the node store; `--plan` prints the split, the disk
  space the compile needs and its warnings, and exits. On Linux, page cache
  no process maps no longer counts as used memory. A compile refuses to
  start when the scratch disk cannot hold the node store
  ([docs/performance.md](docs/performance.md)).
- Python:
  `osm_layers`, `osm_tag_census`, `osm_edits`, `pbf_info`, `pbf_clip`,
  `pbf_merge`, `changed_area`, `data_info`, `compile_data_layers`,
  `append_layers`, `tile_size_grid`, `schema_layers`, `verify_schema`,
  `capabilities`, `keygen`, `sign` and `verify_signature`, with snake_case
  keywords and progress and cancel where the operation reports them, and
  `run_job(kind, request)` for any C ABI job. GeoDataFrames and Arrow
  tables work as data sources, as in `compile`. Releases attach an sdist
  beside the abi3 wheels and publish both to PyPI as `osm-tile-compiler`
  once the repository is set up for it (`RELEASING.md`); both carry
  LICENSE, NOTICE and the licenses of the crates the extension includes. `data-info`'s summary is in the
  library as `DataInput::info`.
- `osm-raster`, the raster pipeline behind `dem`, `contours` and
  `reproject`, is a crate of its own on crates.io.

### Changed

- The `sar` layer's schema is at version 2 (`"sar_schema": 2`,
  `SAR_SCHEMA_VERSION`). It adds the class `status`: ways with `highway=*`
  or `bridge=*` that a field team marked with `field:status` (`open`,
  `closed`, `blocked`, `flooded`, `damaged`, `destroyed`) as lines from zoom
  10, nodes with one as points from zoom 12, each with `checked`, `note` and
  `team` from `field:checked`, `field:note` and `field:team`, and `highway`,
  `bridge` and `name`; and anything with `obstacle=*` as subclass
  `obstacle`. Every status feature is kept. `style --sar` and `style
  --format qml --sar` draw status lines above the roads, coloured by status
  and dashed where closed or blocked, and status points as labelled
  circles. The OpenMapTiles layers and the other `sar` classes are
  unchanged ([docs/sar.md](docs/sar.md)).
- `dem`, `contours` and `reproject` merge sources with more control
  (`docs/raster.md`). A source argument can carry keys, as `compile --data`
  values do: `vertical=ellipsoid` moves heights above the WGS84 ellipsoid
  (GNSS-referenced drone and LiDAR surveys) onto the geoid, `offset=<M>`
  adds metres, and `priority=<N>` puts a source above those listed before
  it. The geoid is a bundled 15-minute EGM2008 grid (GLO-30's geoid; 0.07 m
  RMS from the full grid), or `--geoid egm96` or a GeoTIFF of undulations;
  both bundled grids are public domain NGA data (`osm-raster/data/NOTICE`).
  `--blend <M>` feathers seams: where a source ends (its edge or its
  nodata) over another, the two are mixed over that many metres, so
  hillshade shows no steps. Without it, output is unchanged. Reports list
  each source with its system, size, resolution, datum, offset and
  priority.
- Raster jobs for hosts such as the QGIS plugin: `run_dem`, `run_contours`
  and `run_raster_mosaic` (sources mosaicked into one float32 COG, the raster
  form of `reproject`) follow the `run_foo(request, progress, cancelled)`
  convention, with requests that mirror the commands' options in camelCase
  and source entries as paths or `{"path", "verticalDatum",
  "verticalOffset", "priority"}` objects.
- Compiles take less time and memory. Poland on 4 threads went from 293 s
  to about 185 s, and under a 2.6 GB memory limit from 404 s to 204 s; a
  Małopolskie compile on 16 threads from 10.1 s to 8.8 s. Archives are byte
  for byte those of 0.6.0 on Berlin, Pomorskie, Małopolskie and Poland. The
  read stage keeps only the relations the profile uses (175,000 of Poland's
  292,000), works out a feature's attributes once per version rather than
  once per zoom, and looks up many node locations at once; the tile sort
  orders spilled runs on integer keys, and its final merge takes up to 256
  runs, so a spill that outruns its estimate skips the intermediate pass;
  encoders stay busy past heavy tiles, encode repeated small tiles once and
  reuse one deflate state. Supplemental downloads of 256 MB or more are
  fetched as 4 range requests checked against the first ETag.
- Experiment: `OTC_SHARDS` compiles from spatial shard extracts (as
  osm-pbf-ingest's splitter writes them) into one sort, for Europe-sized
  inputs.
- Depends on osm-pbf-ingest 0.8.0 from crates.io (no more git patch),
  roaring 0.12 and geo 0.34. geo 0.34 calls a ring with overlapping
  neighbouring segments (a spike, or a zero-area ring that doubles back)
  invalid, and the polygon validity checks now agree with it.

### Fixed

- Crafted archives that made reading panic now give errors.
- Python's `extract` raises when `min_zoom` is above `max_zoom`.
- `admin_level`, `population`, the lengths of merged lines and the overlay
  fallback are read as Planetiler reads them.
- The crate's NOTICE credits Planetiler's Shortbread schema, which the crate
  ships; 0.5.0 and 0.6.0 on crates.io went out without it. The published
  crate no longer lists test targets that cannot build from it.

## 0.6.0 (2026-12-02)

### Changed

- Compiles take less time: on 4 threads, CPU time is 21% lower on Berlin,
  15% on Małopolskie and 17% on Pomorskie, and wall time 16 to 20% lower.
  The archives are byte for byte those of 0.5.0, so Planetiler parity is
  unchanged. Most of it is in the merge of polygons: where buffered
  outlines only cross properly, their boundaries are traced directly
  instead of building a planar graph, which covers 95% of the dissolve
  builds on those extracts and gives the same rings; anything degenerate
  takes the graph path as before. Noding, snap rounding and the contact
  and hole checks after a merge got cheaper too, and so did the temporary
  data the compile spills to disk (same format) and lookups of tags an
  element doesn't have. `OTC_NO_TRACE=1` turns the boundary tracer off,
  for comparisons.
- ed25519-dalek 3 (curve25519-dalek 5.1) signs and checks deltas, for
  RUSTSEC-2026-0620 in curve25519-dalek 4. Signatures and keys are the
  same bytes as before, and none of its types are in the library's API.

### New

- Building-level archives name the OSM data of their basemap
  (`osm_data_timestamp`, `osm_replication_sequence`, `osm_replication_url`),
  as basemaps do, so that a region's archives can be told to belong together.
  Metadata without them keeps its bytes as before.
- `OsmDataInfo::of_extract` reads how current an extract is from its header,
  and `OsmDataInfo::with_metadata` adds those fields to an archive's metadata:
  for archives other tools compile beside the basemap.

### Fixed

- `compile` with a configured schema asks only for the supplemental datasets
  it reads: a schema without the water polygons no longer needs
  `--omit-sources` beside a `--sources` directory missing the others.
- `--area` finds a Geofabrik extract that covers several countries by any of
  its ISO codes: the index joins them with a comma (`"PS,IL"`).

## 0.5.0 (2026-11-25)

### Changed

- MapLibre Tile (MLT) output (`--tile-format mlt`) is supported, no longer
  experimental. It is read by MapLibre GL JS 5.12, MapLibre Native Android
  13.4 and iOS 6.28 and later; [docs/mlt.md](docs/mlt.md) says what is
  written and why older MapLibre Native draws polygon edges a few levels
  off. `--search-index` and `--building-levels` now work with MLT: both read
  the tiles through an MLT-to-MVT transcode, and on Berlin and Monaco the
  side files are byte for byte those of the MVT basemap.
- The `data-sources` feature (see below) is on by default, and the C ABI and
  Python crates turn it on.

### New

- `--max-zoom` goes up to 16, as Planetiler's `--maxzoom` does
  (`ZoomRange::LIMIT`, `ZoomRange::up_to`, the C ABI's `zoom.max`, Python's
  `max_zoom`). The default stays 14 (`ZoomRange::DEFAULT_MAX_ZOOM`) and its
  output is byte for byte what it was. Above 14 the profile follows
  Planetiler: features with an open zoom range reach the top, the max zoom
  tolerance and minimum size apply at the top only, and lake labels without
  a centerline go on to the top. `extract` without a max keeps what the
  source holds.
- Serving with Martin (experimental, [docs/martin.md](docs/martin.md)): the
  new `martin-config` command (`martin::write_martin_config`) writes a
  Martin config that serves the archives, watching the directories given,
  and an OSM Bright style per archive pointing at Martin's TileJSON, with MLT
  encoding and the `sar` layers where they apply.
- `apply --in-place` (`archive::apply_in_place`) writes the new archive
  beside the old one and renames it over the old one only after the delta's
  signature and the result's SHA-256 are checked, so a tile server reading
  the archive sees the old archive or the new one, never a mix.
- `--tile-compression none` (`ArchiveOptions::tile_compression`,
  `TileCompression`, `tileCompression` in the worker request) stores PMTiles
  tiles uncompressed, for Martin 2.0.0-beta.7, which refuses gzipped MLT
  archives. The tiles are the gzipped ones unzipped; on Berlin (MLT) the
  archive is 54.4 MB against 33.3 MB gzipped. PMTiles only, and not with the
  merge cache.
- C ABI: `compile_basemap` and `write_style_pack` take `tileFormat`. Python's
  `compile` takes `tile_format` and `search_index`, and returns the index's
  path.
- `scripts/check-mlt-conformance.sh` decodes an MLT compile's tiles with
  mlt-core, @maplibre/mlt and MapLibre Native's decoder and compares them
  with the features the tiles hold (CI runs it on Monaco), and
  `scripts/check-mlt-spec.sh` checks the vendored MLT specification fixtures
  (416 of them) against the specification's main branch (nightly).
- Tile schemas besides OpenMapTiles ([docs/schemas.md](docs/schemas.md)):
  `compile --schema shortbread` writes Shortbread, from the `shortbread.yml`
  Planetiler 0.10.2 ships, and `--schema FILE.yml` a schema in Planetiler's
  custom map YAML. On Berlin the Shortbread archive has the same 885 tiles
  and, in all 26 layers, the same features, attributes and geometry as
  Planetiler's, in 6.9 s against 35 s; its 67 specification examples pass.
  `schema verify FILE.yml` runs a schema's examples and `schema layers`
  lists its layers. The library takes `TileSchema` (`Schema::from_file`,
  `Schema::from_yaml`, `shortbread()`), the worker request and the C ABI a
  `schema` field (the C ABI also `{"yaml": "..."}`), and Python a `schema`
  argument. Only the supplemental datasets a schema reads are used; the
  archive's metadata carries the schema's name, description, attribution,
  `schema` and `schema_digest`. `BasemapRequest` and `BasemapOutput` gain
  `schema`.
- The engine renders through a `Profile` trait, with OpenMapTiles as one
  profile; OpenMapTiles archives are byte for byte as before.
- Data layers: a compile can write layers of other vector data beside the
  basemap, from GeoJSON, newline-delimited GeoJSON, CSV/TSV (coordinate
  columns, WKT or hex WKB), Shapefile, GeoPackage, FlatGeobuf and GeoParquet
  files, all read in pure Rust. Coordinates are reprojected to WGS84 from
  what each file declares, or from an input's `crs` (any EPSG code, PROJ
  string or WKT, through proj4rs). Each layer has its zooms, a choice and
  renaming of attributes, an id attribute and an attribution, and may add to
  a profile layer such as `poi`. `BasemapRequest::data_layers` with the new
  `DataLayer` and `DataInput` types (serde, for configuration files);
  `DataInput::read` hands a file's features to any caller, independent of
  tiles. The command line takes `compile --data LAYER=FILE[,KEY=VALUE...]`
  and `--data-layers FILE.json`, and the new `data-info` command describes a
  file. The C ABI's `compile_basemap` takes `dataLayers`, worker requests
  `dataLayers` and Python's `compile` `data_layers`. The archive's metadata
  lists the layers in `vector_layers` and their sources in `data_layers`;
  `CompileResult::data_layers` reports what each read. See
  [docs/data-layers.md](docs/data-layers.md).
- Crate features `flatgeobuf`, `geoparquet` and `reproject`, together the
  default `data-sources`. GeoJSON, CSV, Shapefile and GeoPackage in WGS84 or
  Web Mercator need none of them.
- [docs/comparison.md](docs/comparison.md) compares osm-tile-compiler 0.4.0
  with Planetiler, tilemaker, Tippecanoe, the OpenMapTiles tools and Martin.

### Deprecated

- `ZoomRange::MAX_ZOOM`: the highest zoom is no longer fixed. Use
  `ZoomRange::DEFAULT_MAX_ZOOM`, or `ZoomRange::LIMIT` for the highest
  allowed.

### Fixed

- `serve` accepts each connection at once. It used to sleep 100 ms whenever
  no connection was waiting, so clients that open a connection per request
  got about 80 tiles/s with 8 clients on Berlin; they now get 1,867 tiles/s,
  as with Martin.

## 0.4.0 (2026-11-24)

### Breaking

- Deltas are format version 2 (`DELTA_VERSION`): after the end operation
  comes a footer of ed25519 signatures, ending in the magic `OTCSIGNS`. This
  build still applies version 1 deltas, as unsigned deltas, but an older
  build cannot apply a version 2 delta.
- `archive::ApplyReport` gains `signed_by` and `trusted`, and
  `archive::DiffReport` gains `signed_by` and `changed_tiles`.
  `UpdateRequest` gains `changed_tiles` and `UpdateReport` gains
  `changed_tiles`, so code that builds either with a struct literal needs the
  new field (`UpdateRequest::new` sets it to `None`).
- `CompileStage` has a new `SearchIndex` stage, after `BuildingLevels`, and
  `CompileStage::ALL` lists eight stages. Like `FetchSources` it is not part
  of `overall`.
- `ExtractReport` gains `requests` and `bytes_read`.
- Depends on osm-pbf-ingest 0.7.0.

### New

- An offline search index beside the archive: `compile --search-index`
  (`BasemapRequest::search_index`) and the new `search-index` command write
  `<NAME>-search.idx`, the names of the archive's highest zoom: places, POIs,
  streets, peaks, lakes, rivers and the `sar` layer's huts, springs and
  emergency points (also by ref), each with the nearest city, town or
  village as its context. `search` and `SearchIndex::open`/`search` match
  words regardless of case and diacritics (`fold_search_text`: Łódź = lodz),
  the last word as a prefix, and rank by prominence, whole-name match and
  distance from an optional point, within an optional box and layers. On
  Małopolskie the index is 4.9 MB beside a 153.7 MB archive, built in 2.5 s,
  and queries take 0.3 to 2 ms. The format (version 1) is in
  [docs/search.md](docs/search.md). PMTiles and MVT archives only.
- Python bindings: the new `osm-tile-compiler-python` crate builds the
  `osm_tile_compiler` module (PyO3, abi3 wheels for CPython 3.10 and later,
  with maturin) over compile, extract, update, diff, apply,
  read_delta_manifest, inspect and verify. Every call releases the GIL;
  compile and update report progress to a callable, and compile, extract
  and update stop on a `CancelToken`, a callable or Ctrl-C. Errors are an
  exception tree under `osm_tile_compiler.Error` with stable `kind` and
  `stage`. CI builds and tests the wheels on Linux, macOS and Windows; they
  are not on PyPI yet.
- C ABI: new job kinds `extract`, `update`, `diff`, `apply` (with
  `trustedKeys`), `inspect`, `verify` and `verify_delta`, which do what their
  commands do and return the same reports, and `fetch_sources` and
  `fetch_extract`, which download a compile's supplemental datasets or a
  Geofabrik region ahead of it with byte progress. `otc_validate` runs
  `otc_job_start`'s checks without starting a job. `compile_basemap` takes
  `resume`. See [docs/c-abi.md](docs/c-abi.md).
- Experimental MapLibre Tile (MLT) output: `compile --tile-format mlt`
  (`ArchiveOptions::tile_format`, `TileFormat::Mlt`, `tileFormat: "mlt"` in
  the worker request) writes every tile as MLT instead of MVT, in PMTiles
  (tile type 6) or MBTiles (metadata `format` `mlt`). The default stays MVT,
  so parity and the Monaco fingerprint don't change. Our own encoder
  transcodes each finished MVT layer, so an MLT tile holds exactly the MVT
  tile's features; the MLT crates are still changing too fast to depend on.
  Berlin's archive is about 20% smaller (33.3 MB against 41.9 MB, both
  gzipped), and MapLibre GL JS 5.24 and MapLibre Native 6.4 render it the
  same as the MVT one. `style --tile-format mlt` (and
  `StylePackRequest::tile_format`, `with_tile_format`) sets the source's
  `encoding` to `mlt`, which MapLibre needs to read the tiles. `verify` and
  `inspect` decode MLT tiles, and `serve` serves them as `.mlt` with the
  source's `encoding` set. Building levels and the C ABI request don't take
  MLT yet, and a merge cache from an archive of the other tile format is not
  reused.
- Resumable compiles: `BasemapRequest::resume` and `compile --resume`. A
  resumable compile records the stages it completes in its scratch
  directory (the merged extracts, the sorted tile features once every source
  is read, each pass of the sort's merge, the archive and the building
  levels) and keeps them when it is killed, crashes, fails or is cancelled;
  the next resumable compile of the same request continues from the last
  one, and writes the same archive byte for byte. A checkpoint for a changed
  request or changed inputs is discarded with a warning.
  `BasemapOutput::resumed_from` names the stage a compile continued from;
  `checkpoint_directory` and `discard_checkpoint` find and remove a
  checkpoint. The desktop worker's request takes `resume` too.
- `serve` runs a small local HTTP server for previews: each PMTiles or
  MBTiles archive's tiles, TileJSON 3.0.0, MapLibre style and a map page,
  plus the glyphs and sprite of an offline style pack (`--style-pack`), so a
  browser or a phone on the same network (`--host 0.0.0.0`) draws the map
  with no other network. From Rust, `TileServer` and `ServeRequest`.
- `extract` reads a remote archive: give it an `http://` or `https://` URL
  instead of a file, on any server that answers range requests. Only the
  header, the root directory, the leaf directories that may address kept
  tiles and the kept tiles are downloaded, nearby tiles in one range and
  eight ranges at a time; the output is the same, byte for byte, as from a
  local copy. A server that ignores ranges, or an archive that changes
  while it is read, is an error and nothing is written. From Rust,
  `ExtractRequest::remote` (the new field `ExtractRequest::source_url`) and
  `archive::is_remote_source`. `ExtractReport` gains `requests` and
  `bytes_read`. Local extracts skip the leaf directories outside the area
  too.
- `compile --request <request.json>` runs a worker request from the command
  line, with its progress printed as `compile` prints it, and writes the
  request's manifest. Only `--threads` and `--json` go with it.
- `completions <bash|zsh|fish>` prints a shell completion script for the
  commands, their options and the values the tool knows (formats, layers,
  datasets, replication sources).
- Signed deltas, so a device can tell an update came from someone it trusts
  before applying it. `keygen FILE.key` writes an ed25519 key and
  `FILE.key.pub`; `diff --sign FILE.key`, `compile --delta-from OLD
  --sign-delta FILE.key` and `sign FILE.delta --key FILE.key` sign a delta
  in its footer, beside any other signatures; `apply --trusted-key KEY`
  (repeatable, 64 hex digits or a `.pub` file) refuses a delta without a
  valid signature by a trusted key before it writes anything, and checks the
  signed bytes again as it applies them. Without `--trusted-key` an unsigned
  delta applies as before, but one whose signature doesn't match never does.
  Each signature signs the SHA-256 of everything before the footer,
  manifest included, so it vouches for both archives' digests and every
  operation. From Rust: `archive::{PublicKey, SecretKey, diff_with,
  DiffOptions, apply_trusted, verify_delta, sign_delta}`.
- Signed archives: `sign FILE --key FILE.key` on anything other than a
  delta writes a detached signature file, `FILE.sig` (JSON, format
  `osm-tile-compiler-signature` version 1), and `verify-signature FILE
  [--trusted-key KEY]...` checks a delta's signatures or a file's `.sig`
  (`archive::{sign_file, verify_file_signature}`).
- `update --changed-tiles FILE` also writes the tiles the changes reach,
  one `z/x/y` per line as osm2pgsql's expire lists are, at zooms 0 to 14 or
  `--min-zoom`/`--max-zoom`: the boxes of every changed object before and
  after, of ways whose node moved and of multipolygons and boundaries whose
  member changed, widened by 64 pixels (`CHANGED_TILE_BUFFER_PIXELS`) for
  labels and cut to the extract's box. On Małopolskie with 13 hours of
  planet diffs it listed 5,112 tiles, every one of the 278 a recompile
  changed among them. The boxes come from osm-pbf-ingest's
  new `changes::changed_area`. `UpdateRequest::changed_tiles`
  (`ChangedTilesRequest`) does the same from Rust, and the report's
  `changed_tiles` says how many tiles at each zoom.
- `diff --changed-tiles FILE` writes the tiles that differ between the two
  archives (changed, added or removed), in the same format.
- `scripts/build-xcframework.sh` builds the C ABI as an iOS XCFramework
  (`aarch64-apple-ios` and `aarch64-apple-ios-sim`, header and module map).
- `ios/DeviceTest`, a SwiftUI app that compiles a region on an iPhone
  through the C ABI, writes its style pack, renders it with MapLibre Native,
  and reports time and peak memory per run.

## 0.3.0 (2026-11-23)

### Breaking

- `CompileStage` has a new `MergeExtracts` stage, between `FetchSources`
  and `ReadSources`, and `CompileStage::ALL` lists seven stages. Hosts that
  match on stages or index progress by them need the new one; like
  `FetchSources` it is not part of `overall`.
- The archive metadata gains `generator`, `osm_data_timestamp`,
  `osm_replication_sequence` and `osm_replication_url` (see below), so
  archives of the same data are no longer byte-identical to 0.2.0's. Every
  tile is the same.

### New

- The archive metadata records what made the archive and how current its
  OSM data is: `generator` (`osm-tile-compiler` and its version), and from
  the extract's header `osm_data_timestamp` (RFC 3339, UTC),
  `osm_replication_sequence` and `osm_replication_url`, each left out when
  the header doesn't give it. `inspect` and the compile's summary line print
  them, and `CompileResult::osm_data` (`OsmDataInfo`) carries them, so the
  manifest's `result` does too. The Monaco fingerprint changes for these
  keys only; every tile is the same.
- `update` with change files on the command line takes the newest timestamp
  from the state files beside them (`124347.osc.gz` and
  `124347.state.txt`), so an extract brought forward from downloaded diffs
  says how current it is. Before, its header kept the base extract's time.
- Several extracts compile as one (osm-pbf-ingest 0.6.0): `compile
  a.osm.pbf b.osm.pbf` (and `BasemapRequest::extra_inputs`, `extraInputs` in
  the C ABI request, `extraInputPbfPaths` in the worker request) merges them into one sorted
  file in the scratch directory first, with osm-pbf-ingest's `merge_files`,
  in a new `merge_extracts` stage (`CompileStage::MergeExtracts`, between
  `fetch_sources` and `read_sources`; like `fetch_sources`, not part of
  `overall`). Shared objects are read once, from the extract with the newest
  replication timestamp. Compiling Małopolskie and Pomorskie this way gives
  the same tiles as compiling the file `osmium merge` writes.
- MBTiles output: a compile writes MBTiles 1.3 when `--output` ends in
  `.mbtiles` or `--format mbtiles` is given (`BasemapRequest::format`,
  `"format"` in the C ABI request), and PMTiles otherwise. The tiles and
  metadata are the same as the PMTiles archive's, and identical tiles of up
  to 1 KiB are stored once. Building levels, `--delta-from` and the merge
  cache need PMTiles and refuse MBTiles.
- `extract` cuts an area out of an existing PMTiles archive into a new one:
  the tiles within `--bounds`, `--polygon` and `--min-zoom`/`--max-zoom`,
  copied byte for byte, at the positions a compile limited to the same area
  writes. From Rust, `archive::extract` with an `ExtractRequest`.
- Offline style pack: `style --offline DIR` writes `style.json` with the
  glyphs of its three Noto Sans fonts and its icon sprite as local files,
  fetched once from `--glyphs` and `--sprite` (URLs, `file://` URLs or
  local paths), so that labels and icons draw with no network. It holds the
  Latin glyph ranges, every range the archive's labels use (read from a
  local archive, or `--archive-file`) and the scripts of `--languages`.
  The style names them relative to itself, or under `--base-url`. From Rust,
  `write_style_pack` (`StylePackRequest`, `StylePackReport`), and
  `maplibre_style` prints the plain style; from C, the `write_style_pack`
  job kind.
- Opt-in search-and-rescue layer `sar` (schema version 1, `docs/sar.md`):
  shelters, water, emergency points, landing sites, hazards (power lines,
  cliffs, caves, mine shafts) and trails graded by `sac_scale`,
  `trail_visibility` and `via_ferrata_scale`, at zooms 10 to 14 without a
  label grid. `compile --sar`, `BasemapRequest::sar` or `"sar": true` in the
  C ABI request write it into the archive, and the metadata then carries
  `"sar_schema": 1`; `--layers`/`--exclude-layers` take `sar` too. The
  OpenMapTiles layers are byte-identical with or without it. `style --sar`
  (also with `--offline`, `StylePackRequest::sar`) adds layers that draw it,
  and `with_sar_layers` adds them to a style from Rust. `SAR_LAYER` and
  `SAR_SCHEMA_VERSION` are public.
- Experimental merge cache for recompiles after an update: `compile
  --merge-cache` writes `<NAME>.merge-cache` beside the archive, and
  `--reuse-from OLD.pmtiles` takes every tile layer whose input records are
  unchanged from that archive instead of merging and encoding it again. The
  archive is byte-identical to an uncached compile. From Rust,
  `BasemapRequest::merge_cache` (`MergeCacheOptions`), and
  `CompileResult::merge_cache` reports what was reused.
- `compile --profile FILE.json` and `building-levels --profile` measure each
  stage's wall time and CPU time, and on Linux CPU per thread group and peak
  RSS, plus timed work inside stages (render, queue waits, spills, tile
  encoding, archive writes). The report is printed as a table and written as
  JSON; library users get it from `stage_profile::start` and `finish`.
  Nothing is measured unless a profile runs. `docs/performance.md` has the
  first profiles.

### Performance

- Large compiles spill far fewer sort runs and skip most intermediate merge
  passes. The render workers' sort buffers start at 8 MiB and grow, from the
  input PBF's size, only as far as the compile needs to end with about 96
  runs, up to half of the memory available when rendering starts;
  `compile --sort-memory <MIB>` and `BasemapRequest::sort_memory` set that
  cap. An intermediate pass merges only the smallest runs needed. Regional
  extracts are unchanged; Poland compiles in 385 s with a 2865 MiB peak on 2
  threads, against 487 s and 2994 MiB in 0.1.3.
- The final merge decodes sort runs ahead of the merge on up to `threads`
  worker threads, so the merging thread only orders records. With the
  encoders stubbed out, merging Małopolskie's runs takes 1.6 s instead of
  6.4 s on four threads; with real encoding the phase gains 3 to 12%.
- Merging nearby buildings is cheaper: proximity uses an early-exit segment
  scan (4.5 to 5 times faster, same answers as geo), records decode without
  owned string maps, the JTS port's noding allocates less, and clusters the
  area filter is bound to drop skip the union, unbuffer and buffering. Encode
  CPU is 10 to 23% lower on Berlin, Pomorskie and Małopolskie, and merge CPU
  6 to 13% lower, with byte-identical archives.
- Way and relation rendering: relation rings nest by one vertex when their
  boundaries are apart, line merging uses hash maps and compares edges in
  place, and a feature's attributes are converted once and encoded once per
  zoom instead of per tile.

### Fixed

- `--polygon` rejects a ring that encloses no area, naming it. Before, a
  ring whose points lie on one line next to a hole tripped an assertion in
  geo in debug builds and was accepted silently in release builds.
- Geofabrik's index gives some ISO codes as a plain string rather than a
  list, which made every `compile --area` fail; both forms are read now.

## 0.2.0 (2026-11-19)

### Breaking: one entry point with a typed request

`compile_basemap` is the library's one compile entry point, and
`BasemapRequest` its typed request. To migrate:

- `omt::compile_openmaptiles`, `compile_openmaptiles_with_progress` and
  `OpenMapTilesRequest` are no longer public: build a `BasemapRequest` and
  call `compile_basemap`. `OpenMapTilesResult` is `CompileResult`.
- The `omt`, `sources`, `extracts` and `tile_stats` modules are private and
  their public items are re-exported at the crate root (`omt::LAYERS` is
  `OMT_LAYERS`, `omt::LANGUAGES` is `OMT_LANGUAGES`, `omt::PROFILE_REVISION`
  is `OMT_PROFILE_REVISION`).
- `BasemapRequest`: `min_zoom` and `max_zoom` are `zoom: ZoomRange`;
  `layers` and `exclude_layers` are `layers: LayerSelection` (`All`, `Only`
  or `Except` a list of `LayerName`); `bounds`, `polygon` and `area_only` are
  `area: Area`, with `polygon: Option<AreaPolygon>` (a file or a
  `CompileArea` in memory) and `read: ReadScope` (`WholeExtract`, or
  `NearArea` for the old `area_only`, which now needs bounds or a polygon).
- Public structs and enums are `#[non_exhaustive]`: use
  `BasemapRequest::new`, `ArchiveCenter::new`, `CompileBounds::new` and field
  assignment, and match enums with a wildcard arm.
- Every public fallible function returns `CompileError` instead of
  `String`, and `CompileError` no longer converts from `String`.
- `archive::delta::{diff, apply, read_manifest}` are
  `archive::{diff, apply, read_delta_manifest}`; `omt::select_layers` is
  `LayerSelection::resolve`.
- New: `BasemapRequest::validate` runs the checks that need no reading or
  network.

The command line and the worker protocol are unchanged, except that
`compile --area-only` now needs `--bounds` or `--polygon`.

### New

- A C ABI, the `osm-tile-compiler-ffi` crate (a staticlib and a cdylib, not
  on crates.io yet): `otc_job_start` takes a JSON request and runs it on a
  thread of its own, and the host polls progress, cancels and collects a
  JSON result. Its first request, `compile_basemap`, maps onto the 0.2
  request types. `docs/c-abi.md` describes it; CI builds it for iOS and
  Android, and iOS hosts need a deployment target of 13.0 or later.
- `compile --area NAME` downloads Geofabrik's extract of a region (by
  identifier, name with or without accents, or ISO code) into
  `--download-dir` and compiles it, reusing an extract already there. The
  library has the same as `find_extract` and `fetch_extract`.
- Experimental: `update` applies OSM change files, or every diff a
  replication server published since the extract, and writes the updated
  PBF without a database; planet diffs are clipped to the extract.
  `compile --changes` and `--replication` compile from the updated data, and
  `--delta-from OLD.pmtiles` writes the delta from the previous archive
  beside the new one. The library side is `update_extract`, on
  `osm-pbf-ingest` 0.4's change files.
- Ctrl-C, SIGTERM and SIGHUP cancel `compile`, `fetch-sources`, `--area`
  downloads and `building-levels` cleanly: scratch and partial outputs are
  removed and the exit code is 130. A second Ctrl-C quits at once. The
  handler is the binary's default `ctrlc` feature; the library never
  installs one.

### Performance

- Reading OSM takes less memory: pass 2 no longer decodes relations again
  (they come from pass 1), holds two decoded blocks per worker instead of
  16, and the render workers keep their sort buffers as frames with 32-byte
  sort entries instead of an 80-byte record and a heap block each. On Linux
  the binary has mimalloc commit memory on demand, so memory a compile
  frees leaves the RSS. Berlin on four threads peaks at 350 MiB instead of
  494 MiB in the same time, with the archive byte-identical.
- Sort runs are stored as columnar blocks, seven zstd streams per block: on
  Małopolskie they shrink from 225 to 168 MiB and peak scratch disk drops
  from 369 to 312 MiB, 1.7 times the extract. The archive is
  byte-identical.
- `building-levels` reads the basemap tile by tile instead of whole and
  keeps one grid per zoom open: on Małopolskie, peak RSS drops from 541 to
  195 MiB on four threads (310 to 88 MiB on one, 1179 to 544 MiB on 16), and
  the pass is about 15% faster. The output is byte-identical.
- `diff` and `apply` work on every thread: on Małopolskie with four cores,
  a delta that rewrites every tile takes 4.9 s instead of 17.1 s to diff and
  2.2 s instead of 6.9 s to apply. Deltas are byte-identical to 0.1.3's.
- Area-only reads drop the ways outside the area exactly before resolving
  them: central Kraków from the Małopolskie extract keeps 150 thousand of
  3.16 million ways instead of 1.16 million, and takes 2.40 s instead of
  2.63 s on four threads with `osm-pbf-ingest` 0.4. Archives are
  byte-identical.
- OSM is read with `osm-pbf-ingest` 0.4, which reads way groups straight
  from the wire.

### Fixes

- A GeoJSON `--polygon` with a too-short position, and PMTiles section or
  directory offsets that overflow, are errors instead of panics. Found by
  the new cargo-fuzz targets in `fuzz/`.
- A scratch directory's lock is released before its marker is closed, so a
  process spawned during a compile no longer keeps the next compile out.

### Other

- Our own overlay calls use `i_overlay` 9.2 (geo's still use 4.5).
- Parity with Planetiler 0.10.2 is verified on every tile of Małopolskie,
  Berlin and Pomorskie (`parity_verified` in the result), measured with
  `benchmarks/compiler-parity/pairdiff.py`.
- CI runs clippy and the tests on Windows and macOS, builds for Android and
  iOS, and reports public API changes with cargo-semver-checks on pull
  requests.

## 0.1.3 (2026-11-19)

- The disk node store (about twice the extract, 370 MiB for Małopolskie) is
  deleted as soon as OSM is read instead of when the compile ends, and on a
  failed or cancelled compile too. Peak scratch disk for Małopolskie drops
  from 1049 to 890 MiB (5.4 to 4.6 times the extract), and the peak moves
  from `write_tiles` to the end of `read_osm`. Time, memory and tiles are
  unchanged.
- The sort runs spilled to the scratch directory are compressed with zstd
  (level 1, in 64 KiB blocks), which makes them 2.4 times smaller. With the
  node store change, peak scratch disk for Małopolskie is 585 MiB, 3.0 times
  the extract. Compiles take under 1.5% longer on 2 threads and the same on
  4; the tiles are unchanged. The library now builds zstd's C sources
  (BSD-3-Clause).
- `compile --area-only` (`BasemapRequest::area_only`,
  `OpenMapTilesRequest::area_only`, `areaOnly` in the worker request) reads
  only the OSM objects in and near the area, so a small area compiles from a
  large extract in seconds. The tiles at the highest zoom are those of a full
  read; lower zooms show only what lies near the area. Off by default, which
  leaves every archive as it was. Code that builds `OpenMapTilesRequest`
  field by field needs `area_only: false`.

- OSM is read with `osm-pbf-ingest` 0.3, whose packed node store keeps the
  node locations of a file sorted by ID in 146 MiB instead of 370 MiB for
  Małopolskie, with no spill or sort. An area-only compile also skips the node
  blobs and drops the ways outside the area before decoding their tags. On
  four threads, an area-only compile of the Tatras takes 2.5 s instead of
  4.4 s, and the whole Małopolskie extract takes 26.4 s instead of 29.8 s,
  with peak memory 608 MiB instead of 895 MiB and peak scratch disk 666 MiB
  instead of 904 MiB. The tiles are unchanged.
- Experimental delta archives: `diff OLD.pmtiles NEW.pmtiles --output
  FILE.delta` writes what turns one archive into the next, and `apply
  OLD.pmtiles FILE.delta --output NEW.pmtiles` rebuilds the new one byte for
  byte. Both archives' SHA-256 are checked, and a failed apply leaves nothing
  behind. 11 hours of OSM edits to Małopolskie make a 63 kB delta for a
  153 MB archive.

## 0.1.2 (2026-11-17)

- OSM is read with `osm-pbf-ingest` 0.2, which no longer depends on
  `osmpbfreader` at runtime. The unmaintained `smartstring`, and `futures`
  0.1, `par-map`, `protobuf` and the crates under WTFPL and MPL-2.0 with it,
  are out of the binary; `deny.toml` needs no exceptions. The tiles are
  unchanged.

## 0.1.1 (2026-11-17)

- `CompileError` says what went wrong, and is `#[non_exhaustive]`:
  `InvalidRequest` (found before any work), `Download`, `OutOfSpace`, or
  `Failed { stage, message }`, with `kind()` and `message()`. Code that
  matched `Failed(message)` needs a change; 0.1.0 was out for a few hours.
- The worker's error events carry `errorKind`, one of those kinds.
- Release binaries for macOS (arm64 and x86_64) and Windows (x86_64), besides
  Linux.
- CI checks the declared minimum Rust (1.95), builds the library for iOS
  devices and the simulator, and runs `cargo deny`; its actions are pinned by
  commit.
- One changelog: this file. The crate no longer ships an internal
  development log.
- Documentation: what `panic = "abort"` means for the clean-up, which setup
  each README figure comes from, measurements on Apple silicon (macOS and the
  iOS simulator), and no references to pull requests or commits outside this
  repository.

## 0.1.0 (2026-11-17)

First public release: OpenMapTiles-schema basemaps from OSM PBF into PMTiles,
with a Planetiler comparison harness.

- Every format the compiler writes starts at version 1: the worker protocol
  (`protocolVersion` 1), the basemap manifest (`format` `basemap-manifest`,
  `formatVersion` 1), building-level archives and the supplemental caches.
  `docs/formats.md` lists them and when they change.
- Building levels are opt-in: `compile --building-levels`,
  `BasemapRequest::building_levels` or the worker's `buildingLevels` write
  them; by default a compile writes only the basemap.
- `compile_basemap` compiles inside an app's process: progress by stage
  with fractions, a cancel callback that stops every stage within about a
  second, a rayon pool of the request's threads, and clean-up of scratch
  and partial outputs. The command line and the desktop worker call it.
- The supplemental datasets and their download (`sources`,
  `fetch_sources`) are in the library, with progress and cancelling.
- A compile can leave out any supplemental dataset (`omit_sources`,
  `--omit-sources`, the worker's `omitSources`); the archive's metadata
  lists them as `omitted_sources`.
- mimalloc is the binary's allocator only, behind the default feature
  `mimalloc`.
- OSM is read with `osm-pbf-ingest` 0.1 from crates.io. Its buffa block
  decoding reads 1.2–1.3x faster in pass 1, and pass 2 about as fast as
  before; the tiles are unchanged (`fixtures/monaco-features.json`).
- rusqlite 0.41, whose bundled SQLite fixes RUSTSEC-2026-0459 (the Natural
  Earth dataset is an SQLite file read from a download).
- Tiles are encoded with fast-mvt instead of an in-tree codec.
  The tiles are unchanged: `fixtures/monaco-features.json` holds, and on
  Małopolskie fast-mvt rewound none of the 2.86 million polygon rings, so
  every geometry is written as before. Building levels read the basemap with
  fast-mvt's reader.
- The store's attribute group keys are written directly instead of through
  bincode, which is unmaintained (RUSTSEC-2025-0141); the bytes, and so the
  tiles, are the same.
