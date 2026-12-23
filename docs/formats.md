# Formats and versions

The formats the compiler writes, and the version each one carries. Each
version is a named constant, and a test pins it.

## When a version changes

Bump a format's version only when a reader of the old version would misread
the new output: a field removed, renamed or given a new meaning, or a layout
changed. A new optional field doesn't need a bump, so readers ignore fields
they don't know. Note every bump in `CHANGELOG.md`.

## Formats this project owns

| Format | Where it is | Version now | Constant | Pinned by |
|---|---|---|---|---|
| Worker protocol | The request JSON a host passes with `--request` (a compile request, which `compile --request` also reads, or a jobs envelope), and the JSON lines on stdout, each with `protocolVersion`; error events carry `errorKind`, one of `CompileError::kind`'s identifiers or `internal`. See [The worker protocol](#the-worker-protocol) | 1 | `PROTOCOL_VERSION` (`src/jobs/mod.rs`) | `tests/cli.rs` |
| C ABI | `osm-tile-compiler-ffi`: the header's functions and `OTC_*` numbers, and the envelope (`abiVersion`), progress, result and error JSON; see `docs/c-abi.md`. The worker takes the same envelope | 1 | `ABI_VERSION` (`src/jobs/mod.rs`, re-exported by `osm-tile-compiler-ffi/src/lib.rs`), `OTC_ABI_VERSION` (the header) | `osm-tile-compiler-ffi/tests/header.rs` |
| Basemap manifest | `BasemapOutput::manifest()`, written by the worker to the request's `manifestPath`; `format` is `basemap-manifest` | `formatVersion` 1 | `MANIFEST_FORMAT`, `MANIFEST_VERSION` | `tests/formats.rs`, `tests/embedding.rs` |
| Building-level archives | The PMTiles metadata `{"format":"building-levels","version":1,"source_layer":"building"}` | 1 | `BUILDING_LEVELS_FORMAT`, `BUILDING_LEVELS_VERSION` | `tests/formats.rs`, `src/building_levels.rs`, `tests/building_levels.rs` |
| Search indexes | `<NAME>-search.idx` beside an archive: the magic `OTCSRCH\0`, a `u32` version, a section table, a JSON metadata section whose `format` is `search-index`, then fixed record rows, records, a dictionary and postings (`docs/search.md`). The text folding is part of the format | 1 | `SEARCH_INDEX_FORMAT`, `SEARCH_INDEX_VERSION` | `tests/formats.rs`, `tests/search.rs` |
| Tile schemas | The YAML schemas `--schema` reads: Planetiler's custom map format, the subset in `docs/schemas.md`, with our file source types and keys and a layer's `style`. An archive made with one records `schema` and `schema_digest` in its metadata | Planetiler's format, no version of its own | | `tests/schemas.rs`, `src/omt/schema/` |
| Style blocks and layer styles files | The `style` of a schema layer and the YAML file `style --layer-styles` reads (`layers:`, each `id` and `style`), [styles.md](styles.md) | none yet: keys are only added, and unknown ones are refused | `src/style_blocks.rs` | `src/style_blocks.rs`, `src/style.rs`, `tests/schemas.rs` |
| SAR layer schema | The `sar` layer's classes, subclasses, attributes and zooms (`docs/sar.md`), and `sar_schema` in the metadata of an archive that has it. Version 2 added the `status` class (`field:status`, `obstacle`); version 1 archives have none | 2 | `SAR_SCHEMA_VERSION` (`src/omt/sar.rs`) | `tests/sar.rs`, `src/omt/sar.rs` |
| Data layer configuration | The JSON form of `DataLayer` and `DataInput` that `--data-layers`, the C ABI's and worker's `dataLayers` and Python's `data_layers` take (`docs/data-layers.md`), and the `data_layers` list in the metadata of an archive that has data layers (`id`, `file`, `format`, `features`) | none yet: fields are only added, and unknown ones are refused | `DataLayer`, `DataInput` (`src/data_sources/mod.rs`) | `src/data_sources/tests.rs`, `tests/data_layers.rs` |
| Feature export | The GeoParquet files `compile --features` and `features` write, one per layer: the fixed columns `id`, `min_zoom`, `max_zoom`, `geometry`, `bbox`, then one per attribute (`docs/features.md`); and in Python the Arrow table `read_features` returns (`source_layer`, `id`, `zoom`, `tile_x`, `tile_y`, `geometry`, attributes) | GeoParquet 1.1.0; columns only added | `GEOPARQUET_VERSION` (`src/features/geoparquet.rs`) | `tests/features.rs`, `osm-tile-compiler-python/tests/test_features.py` |
| Delta archives (experimental) | The files `diff` writes and `apply` reads: the magic `OTCDELTA`, a `u32` version, a JSON manifest whose `format` is `osm-tile-compiler-delta`, then copy, literal and tile patch operations, then (version 2) a footer of ed25519 signatures ending in the magic `OTCSIGNS` (`src/archive/delta.rs`, `src/archive/tile_patch.rs`). Version 1 deltas, which have no footer, still apply, as unsigned deltas; version 3 added patches that rebuild tiles gzipped by libdeflate (levels 64 to 73), and version 2 deltas still apply | 3 | `DELTA_FORMAT`, `DELTA_VERSION` | `tests/formats.rs` |
| Signature files | `<FILE>.sig` beside a signed archive or other file: JSON whose `format` is `osm-tile-compiler-signature`, with the file's `bytes` and `sha256` and its ed25519 `signatures` (`src/archive/signing.rs`). Signing keys are 64 hex digits, a secret key's seed or a public key | 1 | `SIGNATURE_FORMAT`, `SIGNATURE_VERSION` | `tests/formats.rs` |
| Kits | The directory `kit` writes: `manifest.json`, whose `format` is `osm-tile-compiler-kit`, with every other file's `bytes` and `sha256`, the files it names, and `manifest.json.sig`, a signature file ([kit.md](kit.md)). The JSON requests of the `kit` and `verify_kit` jobs refuse unknown fields | 1 | `KIT_FORMAT`, `KIT_VERSION` (`src/kit/mod.rs`) | `tests/formats.rs`, `tests/kit.rs` |
| Tile lists | `update --changed-tiles`, `diff --changed-tiles` and `changed-area --tiles`: one `z/x/y` per line, rows counted from the north, as osm2pgsql's expire lists are written (`src/tile_list.rs`) | none: the format is osm2pgsql's | | `src/tile_list.rs` |
| Changed-area boxes | `changed-area --output`: a GeoJSON FeatureCollection of WGS84 polygons with `id` and `point` or `line` properties (`docs/pbf-tools.md`) | none: fields are only added | | `tests/pbf_tools.rs` |
| PBF tool requests | The JSON requests of `pbf_info`, `pbf_merge`, `pbf_clip` and `changed_area` (`docs/pbf-tools.md`) | none yet: fields are only added, and unknown ones are refused | `PbfInfoRequest`, `PbfMergeRequest`, `PbfClipRequest`, `ChangedAreaRequest` (`src/pbf_tools/`) | `tests/pbf_tools.rs` |
| OSM layers | The GeoPackage or GeoJSON file `osm-layers` writes: layers `points`, `lines`, `polygons` and `routes`, each with `osm_id`, `osm_type`, the `--tags` columns and, with `--all-tags`, `tags` as a JSON object (`docs/osm-layers.md`) | none yet: layers and columns are only added | | `tests/osm_layers.rs` |
| OSM edits tables | The `otc_source` (key and value) and `otc_original` (each feature's object: layer, type, id, tags JSON, WKB geometry, way node ids) tables of an `osm-layers` GeoPackage, which `osm-edits` reads; `otc_source`'s `otc_version` holds the version (`docs/osm-edits.md`) | 1 | `OSM_EDITS_TABLES_VERSION` (`src/osm_layers/mod.rs`) | `tests/osm_layers.rs`, `tests/osm_edits.rs` |
| OSM edits requests and change files | The JSON request and report of `osm_edits`, and the OsmChange files (`.osc`, version 0.6) it writes, new objects with negative ids (`docs/osm-edits.md`) | none yet: fields are only added, and unknown ones are refused; OsmChange is OSM's format | `OsmEditsRequest`, `OsmEditsReport` (`src/osm_edits/mod.rs`) | `tests/osm_edits.rs` |
| Data tile archives | The metadata of an archive `data-tiles` writes: `type` `overlay`, `vector_layers` with their fields typed, `data_layers` as above, and `generator` | none: the PMTiles and MBTiles metadata conventions | | `tests/data_tiles.rs` |
| Appended archives | The archive `append-layers` writes: the source archive's metadata, with the new layers added to `vector_layers` (a merged layer's zooms and fields grown) and `data_layers`, their credits to `attribution`, and `bounds` grown; its tiles' encoding and compression. The request is `AppendLayersRequest` (`archive`, `data` as data layers with an optional `merge`, `output`, `minZoom`, `maxZoom`) | none: fields are only added, and unknown ones are refused | `AppendLayersRequest` (`src/append_layers.rs`) | `tests/append_layers.rs` |
| Tile size grids | `tile-sizes --output`: a GeoJSON FeatureCollection with one polygon per tile, in WGS84, and the properties `z`, `x`, `y`, `tile`, `bytes`, `raw_bytes`, `features`, `layers`, then `<LAYER>_features` and `<LAYER>_bytes` for each layer of the metadata, in that order (`src/tile_sizes.rs`) | none: GeoJSON (RFC 7946); columns are only added | | `tests/tile_sizes.rs` |
| QGIS styles | `style --format qml`: a QGIS layer style (QML) with `styleCategories="Symbology\|Labeling"`, a basic vector tile renderer and labeling, for OpenMapTiles (with `sar`) or Shortbread, and the styles of style blocks (`src/qml_style.rs`, [qgis.md](qgis.md)) | none: QGIS's format, written as QGIS 3.40 does | | `src/qml_style.rs`, `tests/cli.rs` |
| Merge caches (experimental) | `<NAME>.merge-cache` beside an archive compiled with `--merge-cache`: the magic `OTCMRGC1` (its version), the build's code fingerprint, the gzip level, the archive's length and header, then a zstd stream of tile entries (`src/omt/merge_cache.rs`). An index from another build is ignored with a warning, so the fingerprint stands in for a version | `OTCMRGC1` | `MAGIC`, `FINGERPRINT` (`src/omt/merge_cache.rs`) | `tests/cli.rs` |
| Supplemental caches | `<sources>/.extracted/<archive>/.complete` and `<database>.geometry-counts`, each led by a stamp `v<version> <size> <mtime-ns>` | 1 | `CACHE_VERSION` (`src/omt/supplements.rs`) | its unit test |
| Benchmark reports | `format_version` in the harness's JSON reports and manifests | 1 | in each script | none (internal tooling) |

A cache whose stamp doesn't match, because of an older version or a changed
file, is rebuilt rather than read.

The worker rejects request fields it doesn't know. A host that sends a new
field therefore needs a worker that knows it, which holds when they ship
together. The protocol version guards the stdout events and the meaning of
existing fields.

## The worker protocol

`osm-tile-compiler [--parent-stdin] --request <request.json>` reads one of
two request shapes:

- A compile request (`inputPbfPath`, `sourcesDir`, `outputPmtilesPath`,
  `tempDir`, `manifestPath` and the optional fields in
  `src/worker_request.rs`). The worker writes the manifest to
  `manifestPath` and prints
  `{"protocolVersion":1,"event":"progress","stage":"<message>","percent":<0..1 or null>,"message":"<message>"}`
  once per stage (and with the download's fraction while it downloads), then
  `{"protocolVersion":1,"event":"complete","tilesWritten":N,"featuresEmitted":N}`.
- A jobs envelope, `{"abiVersion": 1, "kind": "...", "request": {...}}`,
  the C ABI's (`docs/c-abi.md`), for any kind `capabilities` lists; a
  request with an `abiVersion` is an envelope. The worker prints
  `{"protocolVersion":1,"event":"progress","kind":"...","stage":"<id or null>","message":"...","fraction":<0..1 or null>,"overall":<0..1 or null>}`
  while the job runs (at most every 100 ms within a stage), then one
  `{"protocolVersion":1,"event":"result","kind":"...","result":{...}}`,
  where `result` is what the C ABI's result holds for that kind.

A request that fails ends with one
`{"protocolVersion":1,"event":"error","errorKind":"...","message":"..."}`
and exit status 1, or 130 when it was cancelled. For an envelope the error
event also has `kind` (the kind asked for, or `null` when it is not one
the worker runs) and `stage` (the compile stage it failed in, or `null`). A
request refused before it runs, for an unknown field, a bad value or an
output that already exists, fails with `invalid_request` and no progress
events. With `--parent-stdin`, closing stdin cancels the job, whatever its
kind; the worker exits within ten seconds even if the job cannot stop part
way. Ctrl-C, SIGTERM and SIGHUP cancel it too.

`capabilities --json` prints what a build runs, and the `capabilities` kind
returns the same:
`{"version":"0.7.1","protocolVersion":1,"abiVersion":1,"jobKinds":[...],"tileFormats":["mvt","mlt"],"schemas":["openmaptiles","shortbread"],"outputFormats":["pmtiles","mbtiles"]}`.
New kinds and formats are added to its lists without a version change.

The command line's `--json` output (`compile`, `inspect`, `verify`,
`osm-layers`, `osm-tags`, `pbf-info`, `pbf-merge`, `pbf-clip`, `changed-area`,
`data-tiles`, `tile-sizes`, `style`, `capabilities`) carries no version. It follows the crate's semantic versioning.

Scratch directories (`.osm-tile-compiler-scratch`) are removed after every
compile, so they carry no version.

## External versions

These belong to other projects and follow them:

| What | Version | Where |
|---|---|---|
| OpenMapTiles schema | 3.16.0 | `OMT_SCHEMA_VERSION`; written as the archive metadata's `version` and the manifest's `version`, as OpenMapTiles does |
| Planetiler OpenMapTiles profile | commit `91516fdf` | `omt::PROFILE_REVISION`; written as `planetiler_openmaptiles_profile_commit` |
| This crate | its version | written as the archive metadata's `generator`, `osm-tile-compiler <version>`; `tests/monaco.rs` records it as `osm-tile-compiler <version>` so a release doesn't change the fingerprint |
| OSM replication | the extract's header | written as `osm_data_timestamp` (RFC 3339, UTC), `osm_replication_sequence` and `osm_replication_url` when the header gives them, in basemaps and building-level archives alike (and by other tools through `OsmDataInfo::of_extract` and `with_metadata`), so that archives compiled from one extract can be told to belong together |
| Planetiler (comparison) | 0.10.2 | `benchmarks/compiler-parity/` |
| PMTiles | specification v3 | the archive header; tile compression gzip (2), or none (1) with `--tile-compression none` (`tileCompression: "none"` in the worker request) |
| GeoPackage | 1.3.0 | `application_id` 0x47504B47 and `user_version` 10300 of the files `osm-layers` (`vector_out`) writes, EPSG:4326, with the `gpkg_rtree_index` extension |
| GeoJSON | RFC 7946 | `.geojson` outputs of `osm-layers` (`vector_out`): one feature collection, exterior rings counterclockwise |
| MBTiles | specification 1.3 | `application_id` 0x4d504258 and the `metadata` table of `--format mbtiles` archives |
| Mapbox Vector Tiles | specification 2.1 | every tile, unless the compile asks for MLT |
| MapLibre Tiles | specification v1, frame tag `0x01` | every tile of a `--tile-format mlt` compile (`tileFormat: "mlt"` in the worker request and the C ABI, `tile_format="mlt"` in Python): PMTiles tile type 6, metadata `format` `mlt`. Written by our own encoder (`src/mlt/`) from each finished MVT layer, so the features are the MVT ones, in the plain encodings only. Checked against the specification's fixtures and, in CI, decoded by mlt-core, @maplibre/mlt and MapLibre Native's C++ decoder ([mlt.md](mlt.md)) |
