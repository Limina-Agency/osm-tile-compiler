# C ABI

`osm-tile-compiler-ffi` gives native hosts (iOS and Android apps first, any
language with a C FFI after) the compiler as a static or dynamic library. Its
interface is small on purpose: requests and results are JSON, and every
long-running request is a **job** the host polls. No function calls back
into the host, so the bindings need no callbacks, no thread attachment
(JNI) and no `@convention(c)` closures (Swift).

The header is [`osm-tile-compiler-ffi/include/osm_tile_compiler.h`](../osm-tile-compiler-ffi/include/osm_tile_compiler.h).
`tests/header.rs` checks it against the library's exports and constants.

## Why JSON and a polled job

- **JSON in and out.** The request types will grow (0.2 reshapes them, later
  lanes add fields). A struct-based ABI would break with each change; a JSON
  envelope only breaks when a field's meaning changes. Swift's `Codable` and
  Kotlin's `kotlinx.serialization` decode it directly.
- **Polling, not callbacks.** A callback from a Rust thread into Swift or the
  JVM needs thread attachment and careful lifetimes on every platform. A
  poll is a plain call from whatever thread the host likes, at the rate its
  UI wants. The compile already throttles its own progress to 200 ms, so a
  poll every 100 to 500 ms misses nothing that matters.
- **One job type for every request kind.** Starting, polling, cancelling and
  collecting a result work the same for a compile, a download, an extract,
  an update or a delta apply. Wrappers write that once.

## Lifecycle

```c
OtcJob *job; char *error;
if (otc_job_start(request_json, &job, &error) != OTC_OK) {
    show(error); otc_string_free(error); return;
}
while (otc_job_wait(job, 250) == OTC_JOB_RUNNING) {   // or a timer calling otc_job_poll
    char *progress = otc_job_poll(job);
    update_ui(progress); otc_string_free(progress);
    if (user_pressed_stop) otc_job_cancel(job);
}
char *result; otc_job_result(job, &result);
handle(result); otc_string_free(result);
otc_job_free(job);
```

| Function | What it does |
|---|---|
| `otc_abi_version()` | The ABI version, `1`. Check it equals `OTC_ABI_VERSION` at startup. |
| `otc_version()` | The library's version string; static. |
| `otc_job_start(json, &job, &error)` | Parses the envelope and the kind's request, then starts the job on a thread of its own. A request that cannot be parsed fails here, synchronously, with `OTC_ERROR_INVALID_REQUEST` and an error JSON. |
| `otc_validate(json, &error)` | The same checks as `otc_job_start`, without starting a job: for forms that check as the user types. A request that passes can still fail its job once it reads files or the network. |
| `otc_job_state(job)` | `OTC_JOB_RUNNING`, `_SUCCEEDED`, `_FAILED` or `_CANCELLED`. |
| `otc_job_poll(job)` | The progress JSON. |
| `otc_job_wait(job, ms)` | Blocks up to `ms` for the job to end; returns the state. Not for a UI thread with a large timeout. |
| `otc_job_cancel(job)` | Returns at once; the job stops within about a second and removes its partial outputs. |
| `otc_job_result(job, &result)` | The result JSON once the job has ended; `OTC_ERROR_NOT_FINISHED` before. |
| `otc_job_free(job)` | Frees the handle. A running job is cancelled and cleans up on its own thread; the call does not wait. |
| `otc_string_free(s)` | Frees any string the library returned. Never use `free()`. |

Every function but `otc_job_free` may be called on the same job from several
threads at once. Every function catches panics, so nothing unwinds into the
host; this needs the default `panic = "unwind"`. A host built with
`panic = "abort"` loses that, and a panic then ends the app and leaves the
compile's scratch directory behind.

## The JSON

### Envelope (into `otc_job_start`)

```json
{ "abiVersion": 1, "kind": "compile_basemap", "request": { ... } }
```

Unknown envelope fields, an unknown `kind` and an `abiVersion` other than the
library's are rejected. Requests reject unknown fields too, as the worker
protocol does: a host and its library ship together.

The envelope and its kinds live in the library's `osm_tile_compiler::jobs`
module, which the binary's worker shares: `osm-tile-compiler --request
req.json` takes the same envelope and runs the same kinds, reporting JSON
lines on stdout instead of a polled job (`docs/formats.md`).

### Progress (from `otc_job_poll`)

```json
{
  "state": "running",
  "kind": "compile_basemap",
  "cancelRequested": false,
  "updates": 12,
  "stage": "read_osm",
  "message": "Reading OSM and preparing vector tiles",
  "fraction": 0.42,
  "overall": 0.31
}
```

`state` is `running`, `succeeded`, `failed` or `cancelled`. `updates` counts
the reports so far, so a host can skip redrawing when it has not moved.
`stage` is a stable identifier: for `compile_basemap` one of
`CompileStage::id`'s, for the other kinds those their sections list.
`fraction` is the stage's share done (or `null`), and `overall` the whole
job's (1 once it succeeded).
Before the first report, `stage` is `null` and `message` empty.

### Result (from `otc_job_result`)

```json
{ "ok": true,  "kind": "compile_basemap", "result": { ... } }
{ "ok": false, "kind": "compile_basemap",
  "error": { "kind": "out_of_space", "message": "...", "stage": "write_tiles" } }
```

`error.kind` is one of `CompileError::kind`'s identifiers (`cancelled`,
`invalid_request`, `download`, `out_of_space`, `failed`), or `internal` for a
fault of the library. `stage` is set for `failed`. Messages are fit to show.
`otc_job_start`'s error JSON has the same `{kind, message, stage}` shape.

### `compile_basemap`

```json
{
  "inputPbf": "/…/monaco.osm.pbf",
  "extraInputs": ["/…/more.osm.pbf"],
  "output": "/…/monaco.pmtiles",
  "format": "pmtiles",
  "tileFormat": "mvt",
  "sources": "/…/omt-sources",
  "tempDir": "/…/tmp",
  "sourcesPolicy": "use_present",
  "omitSources": ["water_polygons", "natural_earth", "lake_centerlines"],
  "area": {
    "bounds": { "north": 43.76, "south": 43.72, "east": 7.45, "west": 7.40 },
    "polygon": "/…/area.geojson",
    "read": "near_area"
  },
  "center": { "longitude": 7.42, "latitude": 43.73, "zoom": 13 },
  "zoom": { "min": 0, "max": 14 },
  "layers": { "except": ["poi"] },
  "languages": ["en", "pl"],
  "archive": { "name": "Monaco", "description": "…", "attribution": "…", "gzipLevel": 6 },
  "threads": 2,
  "buildingLevels": false,
  "sar": false,
  "resume": false,
  "features": "/…/monaco-features",
  "schema": "openmaptiles",
  "dataLayers": [
    { "layer": "stations", "source": { "path": "/…/stations.csv" }, "minZoom": 12 },
    { "layer": "parcels", "source": { "path": "/…/parcels.gpkg", "table": "parcels", "crs": "EPSG:2180" } }
  ]
}
```

Only the four paths are required; everything else defaults as
`BasemapRequest::new` does (every core, zooms 0 to 14, all layers and
languages, the datasets present in `sources`). `zoom.max` may go up to 16;
above 14 each zoom has four times the tiles. `sourcesPolicy` is
`use_present`, `fetch_missing` or `fetch_and_verify`. `layers` is
`{"only": [...]}` or `{"except": [...]}`. `area.read` is `whole_extract` (the
default) or `near_area`, which reads only the OSM data in and near the area.
`format` is `pmtiles` or `mbtiles`; without it, an `output` ending in
`.mbtiles` is MBTiles and anything else PMTiles. `tileFormat` is `mvt` (the
default) or `mlt` for MapLibre Tiles ([formats.md](formats.md)); a style for
an MLT archive needs `"encoding": "mlt"` on its source, which
`write_style_pack` with `tileFormat: "mlt"` writes. Building levels need
PMTiles. `sar` also writes the search-and-rescue layer
([sar.md](sar.md)); `layers` may still leave it out, and `{"only": [...]}`
naming `sar` writes it too. `resume` makes the compile resumable
(`BasemapRequest::resume`): when the app is killed or the job cancelled, its
checkpoints stay in `tempDir`, and starting the same request again continues
from the last stage completed, with the same archive. `schema` is
`openmaptiles` (the default), `shortbread`, the path of a YAML schema, or
`{"yaml": "..."}` holding the schema's text ([schemas.md](schemas.md)); with
another schema, `layers` names its layers, and `sar`, `languages` and
`buildingLevels` are refused. `features` also writes every feature the
compile renders into that directory as GeoParquet, one file per layer
([features.md](features.md)); the directory must not exist, and it cannot
be combined with `resume`. The report is the manifest's `result.features`.
`dataLayers` adds
layers of other vector data (GeoJSON, CSV, Shapefile, GeoPackage, FlatGeobuf,
GeoParquet) to the archive, in the form [data-layers.md](data-layers.md)
gives; the C ABI library is built with every reader and reprojection.

The result is the basemap manifest the worker writes (`format`,
`formatVersion`, `schema`, `version`, `result`, `supplementalInputs`,
`omittedSources`), plus `archive`, `archiveFormat` (`pmtiles` or
`mbtiles`), `buildingLevels` (a path or `null`), `resumedFrom` (the stage
id a resumed compile continued from, or `null`) and the `bounds` compiled.

The field layout follows the 0.2 request types (`ZoomRange`,
`LayerSelection`, `Area` with its `ReadScope`), and the library maps it onto
`BasemapRequest` field by field. `otc_job_start` then runs
`BasemapRequest::validate()`, so whatever needs no reading or network fails
synchronously: unknown layers or languages, zooms outside 0 to 16,
`threads` of 0, a gzip level above 9, bad bounds or center, building levels
with MBTiles, `near_area`
without bounds or a polygon, an output that already exists. What needs
reading (a PBF or polygon that cannot be opened, missing datasets) fails the
job instead, with `error.kind` `invalid_request`. Once the request types get
serde support with these names (roadmap item A9), the mapping goes away.

### `write_style_pack`

```json
{
  "directory": "/…/maps/berlin-style",
  "archiveUrl": "pmtiles://file:///…/maps/berlin.pmtiles",
  "archiveFile": "/…/maps/berlin.pmtiles",
  "languages": ["uk"],
  "glyphs": "https://demotiles.maplibre.org/font/{fontstack}/{range}.pbf",
  "sprite": "https://openmaptiles.github.io/osm-bright-gl-style/sprite",
  "baseUrl": "file:///…/maps/berlin-style",
  "tileFormat": "mvt"
}
```

Writes an offline style pack (see the README): `style.json` pointing at
`archiveUrl`, the glyph ranges its labels need under `fonts/`, the sprite and
`LICENSE.md`. Only `directory` (which must not exist) and `archiveUrl` are
required. `archiveFile` is a local copy of the archive whose labels decide
the glyph ranges beyond Latin; `languages` adds their scripts. `glyphs` and
`sprite` say where to fetch from (URLs, `file://` URLs or local paths) and
default to the servers above; `baseUrl` goes before the style's glyph and
sprite paths, which MapLibre Native needs; `sar: true` also draws the
opt-in `sar` layer, for an archive compiled with it; `tileFormat: "mlt"`
marks the source `"encoding": "mlt"`, for an archive compiled with MLT tiles. Progress reports `Fetched N of M
files` with a fraction and no stage. The result is the `StylePackReport`:

```json
{
  "directory": "/…/maps/berlin-style",
  "style": "/…/maps/berlin-style/style.json",
  "fontstacks": ["Noto Sans Regular", "Noto Sans Bold", "Noto Sans Italic"],
  "ranges": ["0-255", "256-511", "…"],
  "files": 87,
  "bytes": 11631298,
  "missing": []
}
```

`missing` lists files the source lacked (a glyph range, or the `@2x`
sprite), which are left out; a missing 1x sprite fails the job with
`download`. A failed or cancelled job leaves no directory behind.

### `kit` and `verify_kit`

```json
{
  "directory": "/…/maps/tatras",
  "name": "Tatras",
  "basemap": {
    "inputPbf": "/…/malopolskie.osm.pbf",
    "sources": "/…/sources",
    "tempDir": "/…/tmp",
    "area": {"polygon": "/…/sector.geojson", "read": "near_area"}
  },
  "terrain": {"sources": ["copernicus-glo30"], "contours": true, "blend": 0},
  "signKey": "/…/team.key"
}
```

`kit` writes one area as one directory for offline use ([kit.md](kit.md)).
Only `directory`, which must not exist, and `basemap` are required. `basemap`
is `compile_basemap`'s request without `output` and `format`, `sar` defaulting
to true; its `schema` must be OpenMapTiles, and `resume` and `features` are
refused. `terrain` gives the elevation for hillshade and contour lines: its
`sources` are the `dem` job's, or `copernicus-glo30`, and `attribution` credits
them. `searchIndex: false` leaves the search index out. `glyphs`, `sprite` and
`baseUrl` are `write_style_pack`'s, but `baseUrl` is the kit's own URL. The
stages are `terrain`, `contours`, the compile's, `style_pack` and `manifest`.
The result holds the `manifest` as written, the kit's `bytes`, `signedBy`, and
the reports of its parts.

```json
{"directory": "/…/maps/tatras", "trustedKeys": ["/…/team.key.pub"]}
```

`verify_kit` checks the signature and every file. With `trustedKeys` (64 hex
digits or a file each), one of them must have signed the kit. The result holds
the `manifest`, `bytes`, `signedBy`, `trusted` and `unlisted`, the files that
are not part of the kit; a damaged kit fails the job.

### Archives and updates

These kinds do what the command line's `extract`, `update`, `diff`, `apply`,
`inspect` and `verify` do, and `verify_delta` what `verify-signature` does
for a delta. Their results are the same reports the commands
print with `--json`, so their fields are `snake_case`. Paths to write must
not exist yet; one that does fails `otc_job_start`. Unknown fields are
refused, and so is anything else wrong that needs no reading: zooms outside
0 to 16 or the wrong way round, a bad box, an unknown replication source.

| Kind | Request | Result |
|---|---|---|
| `extract` | `source`, `output`, and optionally `bounds`, `polygon`, `zoom` | `ExtractReport` |
| `update` | `input`, `output`, `changeFiles` and/or `replication`, optionally `until`, `maxDiffs`, `bounds` or `noClip`, `threads` | `UpdateReport` |
| `diff` | `base`, `target`, `output` (the delta) | `DiffReport` |
| `apply` | `base`, `delta`, `output`, optionally `trustedKeys` | `ApplyReport` |
| `inspect` | `archive` | `ArchiveReport` |
| `verify` | `archive` | `ArchiveReport`, or a failed job |
| `verify_delta` | `delta`, optionally `trustedKeys` | `DeltaVerification`, or a failed job |

#### `extract`

```json
{
  "source": "/…/maps/poland.pmtiles",
  "output": "/…/maps/krakow.pmtiles",
  "bounds": { "north": 50.13, "south": 49.97, "east": 20.22, "west": 19.79 },
  "polygon": "/…/krakow.geojson",
  "zoom": { "min": 0, "max": 14 }
}
```

Cuts the tiles that meet the box, the polygon (a GeoJSON or Osmosis
`.poly` file) and the zooms out of a PMTiles archive, byte for byte. With
none of the three it copies every tile; `zoom.min` defaults to 0 and
`zoom.max` to the highest zoom the source holds. A polygon that cannot be read, a source that is not
PMTiles v3, or an area or zooms with none of its tiles fail the job with
`invalid_request`. Progress has the stage `extract` and no fraction; a cancel
stops it within 4096 directory entries and leaves no output. The result has
`tiles`, `tile_contents`, `source_tiles`, `bytes`, `tile_bytes`, `zooms`,
`bounds` (west, south, east, north) and `center`.

#### `update`

```json
{
  "input": "/…/malopolskie.osm.pbf",
  "output": "/…/malopolskie-new.osm.pbf",
  "changeFiles": ["/…/124335.osc.gz"],
  "replication": "header",
  "until": 124347,
  "maxDiffs": 2000,
  "bounds": { "north": 50.6, "south": 49.1, "east": 21.5, "west": 19.0 },
  "threads": 2
}
```

Experimental, like the command. Applies the change files in order, then
the diffs a replication server has beyond the input: `replication` is
`header` (the server the PBF's header names, as Geofabrik's do), `minute`,
`hour`, `day` (the planet servers) or a server's URL. At least one of
`changeFiles` and `replication` is needed; `until` and `maxDiffs` need
`replication`. Changes are kept only within the input header's box, or
`bounds`; `noClip: true` keeps every change, for diffs already cut to the
extract. The output is a PBF to compile like any other, and `diff` then
turns the old and new archives into a delta.

Progress goes through `read_input`, `read_changes` (the fraction counts
change files and diffs read) and `write_output`. A cancel is seen between
steps: after the input is read and before each file or diff, not while the
output is written. Failed downloads fail with `download`. The result has
`changes_read`, `changes_kept`, `created`, `modified`, `deleted`, the
`diffs` applied (first and last sequence), the header's
`replication_timestamp` and `replication_sequence_number` after the update,
`output_bytes` and `seconds`.

#### `diff` and `apply`

```json
{ "base": "/…/old.pmtiles", "target": "/…/new.pmtiles", "output": "/…/new.delta" }
{ "base": "/…/old.pmtiles", "delta": "/…/new.delta", "output": "/…/new.pmtiles" }
```

Experimental, like the commands. `diff` writes the delta that turns `base`
into `target` and checks it by rebuilding `target` from it; `apply` checks
`base` against the delta's manifest, writes the new archive and checks its
SHA-256. Both report the stage `diff` or `apply` with no fraction, and both
leave nothing at `output` when they fail. Neither can stop part way: a
cancel before they start ends the job at once, and one that arrives while
they run takes effect when they end, removing the output and ending
`cancelled`. The result is the delta's manifest, flattened, plus
`delta_bytes`: `format`, `version`, `base` and `target` (`bytes`, `sha256`),
`copied_bytes`, `literal_bytes`, `patched_bytes`, `patched_tiles` and
`tiles` (`unchanged`, `changed`, `added`, `removed`), and `signed_by`, the
public keys (64 hex digits) whose valid signatures the delta carries.

`apply` takes `trustedKeys`, as `apply --trusted-key` does: each one 64 hex
digits or the path of a `.pub` file. With any, the delta must carry a valid
signature by one of them, or the job fails before anything is written; a
key that cannot be parsed fails `otc_job_start`. Without, an unsigned delta
applies, but one with a signature that doesn't match never does. `apply`'s
result also has `trusted`, whether a trusted key signed it.

#### `verify_delta`

```json
{ "delta": "/…/new.delta", "trustedKeys": ["3b6a27bc…"] }
```

Checks a delta's signatures without applying it, so an app can refuse a
download before it keeps it. Every signature must match the delta, and with
`trustedKeys` one must be by a trusted key, or the job fails with `failed`.
The stage is `verify_delta`, with no fraction. The result is the delta's
manifest, flattened, plus `delta_bytes`, `signed_by` and `trusted`.

#### `inspect` and `verify`

```json
{ "archive": "/…/maps/krakow.pmtiles" }
```

Both read every part of the archive: header, directories, metadata and
every tile. `inspect` succeeds for any readable PMTiles v3 file and lists
what is wrong in `problems` (the first 50) and `problem_count`; `verify`
fails the job with `failed` when `problem_count` is not 0, naming the first
five problems in the message, so a host that only needs a yes or no checks
`ok`. A file that is not PMTiles v3 fails either. The stage is `inspect` or
`verify`, with no fraction. The report also has the header's fields
(`tile_type`, `tile_compression`, `zooms`, `bounds`, `center`,
`addressed_tiles`, `tile_entries`, `tile_contents`), `file_bytes`, the
parsed `metadata` and `tile_stats`.

### `fetch_sources` and `fetch_extract`

```json
{ "directory": "/…/omt-sources", "datasets": ["natural_earth", "lake_centerlines"], "mode": "verify" }
{ "directory": "/…/downloads", "area": "Małopolskie", "indexUrl": "https://download.geofabrik.de/index-v1-nogeom.json" }
```

`fetch_sources` downloads the supplemental datasets into `directory` ahead
of a compile, which then runs with `sourcesPolicy` `use_present`.
`datasets` defaults to all three (`water_polygons`, about 1 GB,
`natural_earth`, `lake_centerlines`); they are fetched smallest first.
`mode` `verify` (the default) keeps a file whose recorded SHA-256 still
matches and downloads the rest; `only_missing` keeps any file present,
unchecked. Progress has the stage `fetch_sources`; `fraction` is the current
dataset's bytes and `overall` weighs each dataset by its size. The result is
`{"directory", "datasets": [ids], "inputs": [{"file", "url", "bytes",
"sha256"}]}`, with the provenance of each dataset checked or downloaded
(none for files `only_missing` kept). Failed downloads fail with `download`;
a cancel takes effect within one 256 KB read and leaves no partial file.

`fetch_extract` looks `area` up in Geofabrik's index, as `compile --area`
does (an identifier such as `malopolskie` or `us/georgia`, a name in any
case and with or without diacritics, or an ISO code), and downloads its
`.osm.pbf` into `directory` as `<id>.osm.pbf`, which `compile_basemap`
then takes as `inputPbf`. An extract already there is kept; remove it for a
newer one. `indexUrl` points at a mirror's index. Progress has the stage
`fetch_extract`, with the download's fraction when the server sends a
length. The result is `{"path", "bytes", "downloaded", "extract": {"id",
"name", "parent", "isoCodes", "url"}}`. A name the index lacks, or one that
matches several extracts, fails with `invalid_request`; the message of an
ambiguous one lists the candidates.

### `capabilities`

Takes no request (leave `request` out, or pass `{}`) and returns what this
build runs, as `osm-tile-compiler capabilities --json` prints it:

```json
{
  "version": "0.7.1",
  "protocolVersion": 1,
  "abiVersion": 1,
  "jobKinds": ["compile_basemap", "write_style_pack", "extract", "…", "capabilities"],
  "tileFormats": ["mvt", "mlt"],
  "schemas": ["openmaptiles", "shortbread"],
  "outputFormats": ["pmtiles", "mbtiles"]
}
```

A host shows only the tools whose kind `jobKinds` lists.

## Versioning

`OTC_ABI_VERSION` covers the function signatures, the status and state
numbers, and the envelope, progress, result and error shapes. It changes only
when a host written for the old version would misbehave; new optional fields
and new request kinds do not change it. Request fields follow the crate's
semantic versioning, like the Rust API.

## Planned next

- Packaging: `scripts/build-xcframework.sh` builds the iOS XCFramework
  (device and Apple-silicon simulator, with a module map, so Swift can
  `import OsmTileCompilerFFI`), and `ios/DeviceTest` is a SwiftUI app that
  measures a compile on a phone with it. Still to come: a JNI-ready `.so`
  per Android ABI, then the Swift package (F4) and Kotlin AAR (F5) as thin
  wrappers over these eleven functions.
- On-device numbers (F6) and a low-memory mode for phones (P8).
