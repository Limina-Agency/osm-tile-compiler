# OSM Tile Compiler for QGIS

A QGIS plugin (QGIS 3.40 LTR to 4.x) for osm-tile-compiler: compile an
OpenStreetMap extract into a vector basemap and open it styled in QGIS, add
project layers to it as tile layers, cut and check archives, export them for
phones or share them over the network, and extract, clip, merge, update and
describe OSM extracts. It adds a Processing provider, a dock panel and an
offline place search to the locator bar.

The plugin is pure Python and ships no programs. It drives osm-tile-compiler
as an external tool that you install once, as the WhiteboxTools plugin does,
and it never downloads or installs programs (plugins.qgis.org refuses plugins
that do). The plugin is under the GNU GPL 2.0 or later
([`osm_tile_compiler_qgis/LICENSE`](osm_tile_compiler_qgis/LICENSE)); the
compiler is under Apache 2.0.

## Installing the compiler

Either of these; the plugin finds what is there:

- **The command line tool.** Download the build for your system from the
  [releases page](https://github.com/Limina-Agency/osm-tile-compiler/releases)
  (or run `cargo install osm-tile-compiler`), then put `osm-tile-compiler` on
  your PATH or set its path under *Settings > Options > Processing >
  Providers > OSM Tile Compiler*. `~/.cargo/bin` is searched too.
- **The Python wheel.** Install the `osm_tile_compiler` package into the
  Python QGIS runs. It covers compile, extract, update, inspect and verify;
  the other tools, sharing and search need the command line tool.

Without either, the dock panel shows how to install it and the tools say why
they cannot run.

## How the plugin runs the compiler

Two backends sit behind one interface (`osm_tile_compiler_qgis/backend/`):

- **CLI.** It runs `osm-tile-compiler capabilities --json` once to learn the
  version and the job kinds the build offers, then runs each job with an
  argument list (never a shell) as
  `osm-tile-compiler --parent-stdin --request <envelope.json>`, where the
  envelope is `{"abiVersion": 1, "kind": ..., "request": {...}}`. The
  compiler reports JSON lines on stdout (`progress`, then `result` or
  `error`), which go to the Processing feedback or the dock's progress bar;
  Cancel closes its stdin, and the compiler stops and removes its partial
  output. A compiler from before the envelope (0.6 and older, no
  `capabilities`) runs the kinds it has as commands with `--json`, with
  stderr lines as progress and a cancel sent as SIGTERM.
- **Wheel.** When `import osm_tile_compiler` works, its functions run in
  QGIS's process, with the same progress and cancel callables.

In the default `auto` mode the command line tool comes first when it is
found: it offers every job kind of its version and runs outside QGIS, so
neither a crash nor a cancel can take QGIS with it. A kind it lacks goes to
the wheel. The Backend setting can force `cli` or `wheel`.

A tool whose job kind the installed compiler does not list is disabled, with
the reason in its help and when you try to run it; the "Hide tools the
installed compiler does not offer" setting hides them instead.

## Seeing what a run will use

Before you run them, Compile OSM basemap, Data layers to vector tiles,
Append layers to archive, Package for teams and the dock's compile section
list what the run will take in and write. The list follows the dialog's
fields as you change them (the "What this run will use" panel), and the
same list is written at the top of the run's log:

- **OSM data**: the extract (size and date), or the Geofabrik region that is
  downloaded first.
- **Area and zooms**: the extent, the polygon layer, and whether only the
  data near the area is read.
- **Basemap layers**: which of the schema's layers are written and which
  are left out (OpenMapTiles and Shortbread are built in; a custom YAML
  schema's layers come from `osm-tile-compiler schema layers`, or from the
  file), the `sar` layer, and the `name:<language>` tags kept.
- **Supplemental datasets**: which are read, downloaded first, or left out,
  and what the map lacks without them.
- **Project layers**: for each layer, the tile layer name it gets, its
  geometry, how many features it has and how many lie in the area, its
  zooms, the attributes that become tile properties, its CRS, and whether
  its file is read or it is saved to a GeoPackage first (memory, database
  and filtered layers).
- Edits, elevation rasters (in priority order), layer styles, and the files
  the run writes, with how QGIS will show them.

"Check before running" at the top lists what would surprise: a layer with
no features, or none in the area; a layer without a CRS; all features used
when some are selected; unsaved edits the compiler would not see; a tile
layer name the archive already has; datasets left out; MLT tiles QGIS
cannot draw; an output that exists. What the dialog would refuse (zooms the
wrong way round, a search index for MBTiles) shows in red.

The panel is the widget of an optional `INPUTS_PREVIEW` parameter whose
value is never used; scripts and `qgis_process` leave it out.

## Processing tools

| Tool | Job kind |
|---|---|
| Compile OSM basemap | `compile_basemap` (and `fetch_extract` for a Geofabrik region) |
| Download supplemental datasets | `fetch_sources` |
| Inspect archive | `inspect` |
| Verify archive | `verify` |
| Cut area from PMTiles | `extract` |
| Export for devices | `write_style_pack` (and `extract` with an extent) |
| Data layers to vector tiles | `compile_data_layers` |
| Tile size grid | `tile_size_grid` |
| Extract OSM layers | `osm_layers` |
| OSM tag census | `osm_tag_census` |
| Update extract | `update` |
| What changed | `changed_area` |
| Merge extracts | `pbf_merge` |
| Clip extract to PBF | `pbf_clip` |
| Extract info | `pbf_info` |
| Package for teams | `compile_basemap`, `compile_data_layers`, `write_style_pack`, `style` (and `osm_edits`, `dem`, `contours`, `pbf_info`, `fetch_extract` when used) |
| DEM to terrain tiles | `dem` |
| Contours from DEM | `contours` |
| Merge DEMs | `raster_mosaic` |
| Append layers to archive | `append_layers` |
| Set field status | none |
| Apply OSM edits | `osm_edits` |
| New job from template | none |
| Draw statistical rings | none |

Compile OSM basemap takes a `.osm.pbf` or a Geofabrik region's name, an
extent (from the canvas, a layer or drawn) and/or a polygon layer, zooms,
layers, languages, the schema (OpenMapTiles, Shortbread or a custom YAML),
the search-and-rescue layer, MVT or MLT tiles, and project vector layers to
add as tile layers with their zooms (`stations=12-14; parcels=13`). Memory,
database and filtered layers are saved to a GeoPackage first. The
supplemental datasets are taken from the sources directory, and those
missing are left out unless you ask to download them (about 1 GB once).

Outputs open in the project: MBTiles (the default) as a vector tile layer
with the compiler's style, from `style --format qml` when the compiler has
it and otherwise its MapLibre style converted by QGIS; PMTiles, which QGIS
cannot open, through `serve` on 127.0.0.1 and its XYZ endpoint
`/tiles/<name>/{z}/{x}/{y}.<ext>` (with `--mlt-as-mvt` for MLT archives,
when the compiler has it); GeoPackage and GeoJSON as vector layers.
QGIS draws MVT tiles only, so a basemap for QGIS should keep the default
MVT encoding.

The tag filters of Extract OSM layers and Clip extract to PBF are one per
line, each an AND of comma-separated terms: `key`, `key=value`,
`key=v1|v2`, `key!=value`, `!key`, `key=*`; the lines are OR'ed.

### Package for teams

Package for teams writes one folder a field team takes offline:

| File | What it is |
|---|---|
| `basemap.pmtiles` | OSM for the area, with the team's edits (`osm_edits` on the edit GeoPackages that Extract OSM layers wrote), the `sar` layer and the "basemap" project layers |
| `overlay.pmtiles` | The "overlay" project layers: what changes often (sectors, assignments) |
| `terrain.pmtiles`, `contours.pmtiles` | Raster-dem tiles and contour lines from the elevation rasters |
| `style/` | An offline MapLibre style pack: hillshade, contours and the layer styles; the overlay's layers draw from an `overlay` source |
| `qgis/` | MBTiles copies of the vector archives with QML styles, for QGIS and QField |
| `layer-styles.yml`, `area.geojson` | The layer styles file and the area polygon used |
| `manifest.json`, `README.txt` | Job name, area, the extract's date, edit counts, build time, the files and their sizes |

The MBTiles copies are made by copying the PMTiles archives' tiles (no
compiler job converts an archive to MBTiles); "Compile them again" runs
the compiles a second time with MBTiles outputs, which takes as long as
the first. The terrain tiles stay PMTiles: QGIS reads them as heights
through "Show terrain tiles".

The manifest records what each part (basemap, overlay, terrain) was made
from. A re-run into the same folder keeps a part whose inputs did not
change, so changing only the overlay layers rebuilds `overlay.pmtiles`, the
styles and the manifest. "Overlay only" keeps the basemap and terrain even
when their inputs changed. Everything is built in `.building/` and moved
into place when every step succeeded, so a failed or cancelled run leaves
the previous package as it was.

Layer styles come from a layer styles YAML file, or, with "convert the
layers' QGIS styles", from the layers' QGIS styles when the plugin has the
converter.

### Terrain

DEM to terrain tiles, Contours from DEM and Merge DEMs take elevation
rasters (GeoTIFF or COG files, or raster layers of the project) in priority
order: where they overlap, the first wins. "Heights are above the WGS84
ellipsoid" (or one vertical datum per raster, `orthometric` or
`ellipsoidal`) moves GNSS and lidar heights to sea level, and the seam
blend width feathers the edge where a raster meets the next. Terrain tiles
open as a raster layer of heights (one float32 band) through `serve` and
QGIS's XYZ provider with `interpretation=terrariumterrain` (Terrarium) or
`interpretation=maptilerterrain` (Mapbox Terrain-RGB), so identify,
profiles and 3D views read elevations. Merge DEMs writes one Cloud
Optimized GeoTIFF and opens it.
## Field teams

**Editing OSM locally.** Extract OSM layers always writes the field tags
(`field:status`, `field:checked`, `field:note`, `field:team`) as columns of
their own, with every tag in the `tags` JSON column, so edits land in
columns. When a layer of a GeoPackage written by Extract OSM layers (it has
an `otc_source` table) is added to the project, the plugin sets it up once:
a value map for `field:status` (`open`, `closed`, `blocked`, `flooded`,
`damaged`, `destroyed`), a date for `field:checked`, text for the note and
the team, read-only `osm_id` and `osm_type`, and a rule-based style with a
colour per status. A field tag column the file lacks is added, filled from
the `tags` JSON. Edit OSM tags in the `tags` JSON or in their own columns; a
feature with an empty `osm_id` is new.

*Set field status* sets the field tags of the selected features in the
layer's edit session, so Undo takes it back and saving keeps it. *Apply OSM
edits* runs `osm_edits` on the saved GeoPackages and the extract they came
from: it writes an edited `.osm.pbf` (with the field tags, to compile from),
optionally the change as an `.osc`, and the change to upload with JOSM
(without field tags). Before it runs it refuses layers with unsaved edits,
warns when the extract's size or time differs from the one recorded at
extraction, and lists features without a geometry or with an invalid one
(an invalid geometry that came from OSM unchanged is not listed) and layers
without `osm_type`/`osm_id`; it stops unless you tell it to apply anyway.
The log shows what was created, modified, deleted and skipped, and the
conflicts between files.

**Job templates.** *New job from template* makes a GeoPackage with the QGIS
API (the plugin ships no data files), adds its layers to the project in a
group, and writes a layer styles file (`<name>-styles.yml`) beside it, which
the package step uses to draw the layers the same way on devices. Each table
has a form with lists of values and a style, saved in the GeoPackage as its
default. All tables are in EPSG:4326.

| Template | Table | Geometry | Columns |
|---|---|---|---|
| SAR incident | `ipp` | point | `kind` (ipp, lkp, pls), `time`, `note` |
| | `clues` | point | `kind` (footprint, clothing, equipment, scent, sighting, witness, other), `time`, `team`, `note` |
| | `hazards_points` | point | `kind` (water, cliff, unstable_ground, animal, power_line, traffic, other), `note` |
| | `tracks` | line | `team`, `time` |
| | `hazards_lines` | line | `kind`, `note` |
| | `assignments_lines` | line | `team`, `task`, `start`, `end` |
| | `assignments_areas` | polygon | `team`, `task`, `start`, `end` |
| | `segments` | polygon | `name`, `status` (assigned, active, searched, cleared), `team`, `pod` (0 to 100), `priority` (1 to 5) |
| | `rings` | polygon | `percent` |
| Disaster response | `damage` | point | `grade` (none, minor, major, destroyed), `kind` (building, road, bridge, utility, vehicle, other), `note`, `photo` |
| | `sites` | point | `kind` (camp, distribution, medical, water), `capacity`, `note` |
| | `road_status` | line | `status` (the `field:status` values), `note` |
| | `access` | polygon | `status` (open, restricted, closed) |

`time`, `start` and `end` are date-times; `photo` holds a file path, shown
as a picture. *Draw statistical rings* draws rings around the first point
of a layer (the IPP) from the distances, in kilometres, within which 25, 50,
75 and 95% of lost persons were found: enter the numbers from the
statistics you use, as the plugin has none built in. The first ring is a
disc, each next one the band out to its distance, and they can also be
added to a SAR job's `rings` layer.

**Layer styles.** `osm_tile_compiler_qgis.styles.write_layer_styles(layers,
path)` writes the style blocks of vector layers as a layer styles file and
returns a report of what it could not convert. It converts single symbols
(simple fill, line and marker: colour, width, outline, opacity, dash),
categorized renderers (`match`; categories that differ in more than colour
become rules), graduated renderers (`steps` of the colours), rule-based
renderers whose filters compare attributes with values (`"a" = 'v'`,
`"a" IN (...)`, joined by AND, or OR over one attribute) as `when`, scale
ranges as `minzoom`/`maxzoom`, and labels of a field or of fields joined
with text (`||`, `+` or `concat`) with their size, colour, buffer (halo) and
placement. Other symbol layers, renderers, filters and label expressions
fall back to a default, with a warning naming the layer. Sizes in
millimetres or points are converted to pixels at 96 DPI; dashes are in line
widths. Layer ids are the tile layer names the data layer step uses.

## Dock panel

*Plugins > OSM Tile Compiler* (or the toolbar button) opens the panel:

- **Compile a basemap**: pick an extract or type a Geofabrik region, limit
  it to an area (canvas extent, a layer's, or drawn on the map), choose
  zooms and where to save it, tick the project layers to add as tile
  layers, check "What this compile will use", then Compile; progress shows
  below and the result opens when it is done. Cancel stops it cleanly.
- **Share to phones**: serves an archive (and optionally an offline style
  pack) to the network with `serve --host 0.0.0.0` and shows the address to
  open on a phone. Anyone on the network can reach it while it is on; Stop
  ends it, and so does closing QGIS.
- **Show PMTiles in QGIS**: shows a PMTiles archive through a local server.
- **Field teams**: "Package for teams…" opens the Processing dialog with the
  canvas extent as the area; "Show terrain tiles" adds a terrain archive as
  an elevation layer.

## Offline place search

Type `osm ` and a name in the locator bar (Ctrl+K) to search the search
index beside the open basemaps (`<name>-search.idx`, written by Compile with
"Also write a search index", PMTiles only) or the index set in the
settings. (Through the envelope, the index is written right after the
compile with `osm-tile-compiler search-index`, since `compile_basemap`'s
request has no field for it.) It runs `osm-tile-compiler search`, or the wheel's `SearchIndex`
when it has one, nearest the map's centre first, and zooms to the hit.

## Settings

Under *Settings > Options > Processing > Providers > OSM Tile Compiler*:
the compiler's path, the backend, threads (0 for every core), the scratch
directory, the directory for supplemental datasets and downloaded extracts,
the search index, whether to hide unsupported tools, and the port for
sharing.

## Building the plugin zip

```sh
python3 qgis/build_plugin.py            # writes qgis/dist/osm_tile_compiler_qgis-<version>.zip
```

The zip holds `osm_tile_compiler_qgis/` without tests or caches, and the
script refuses to package binaries or scripts (`.exe`, `.dll`, `.so`,
`.sh`, `.bat`, ...). [`plugins.xml`](plugins.xml) is the template of our own
plugin repository's index: fill in the version, the zip's URL and the date,
and serve it beside the zip; QGIS users add its URL under *Plugins > Manage
and Install Plugins > Settings*.

## Tests

```sh
cd qgis
python3 -m pytest tests/test_backend.py      # any Python 3.10+, no QGIS needed
QT_QPA_PLATFORM=offscreen python3 -m pytest  # with QGIS's Python bindings
```

`tests/fake_cli.py` stands in for the compiler (run as
`sys.executable fake_cli.py`): it speaks `capabilities`, the envelope and its
events (writing `osm_layers` GeoPackages with `otc_source` and `otc_original`
and an `osm_edits` report), the old commands, `serve`, `style` and `search`, and can be slow,
fail or crash on request. The headless QGIS tests load the plugin with a
mocked `QgisInterface`, check that every algorithm's parameters validate,
run the tools against the fake compiler, and drive the dock and the
locator. The end-to-end tests compile `fixtures/monaco.osm.pbf` with
`--omit-sources all` using a real build (`$OTC_CLI`, or
`cargo build --release -p osm-tile-compiler`), load it as a vector tile
layer, render it to a PNG (`$OTC_QGIS_PNG`), show the PMTiles through
`serve`, search it, and run Compile through `qgis_process` with the plugin
installed into a scratch QGIS profile.

Checks plugins.qgis.org's scanner makes: `bandit -r osm_tile_compiler_qgis`
and `flake8` (configured in `setup.cfg`) both pass.
