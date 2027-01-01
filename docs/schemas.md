# Tile schemas

A compile writes OpenMapTiles 3.16 by default. It can instead write
[Shortbread](https://shortbread-tiles.org), which is built in, or a schema of
your own written in YAML. The YAML format is the one Planetiler's
[custom map](https://github.com/onthegomap/planetiler/blob/main/planetiler-custommap/README.md)
reads, so a schema written for `planetiler generate-custom` compiles here as
it is, within the subset listed below.

```sh
osm-tile-compiler compile berlin.osm.pbf --output berlin.pmtiles \
  --sources sources --schema shortbread
osm-tile-compiler compile monaco.osm.pbf --output roads.pmtiles --schema roads.yml
osm-tile-compiler schema verify roads.yml   # run the examples the schema lists
osm-tile-compiler schema layers shortbread  # list a schema's layers
```

| Where | How to choose the schema |
| --- | --- |
| Command line | `--schema openmaptiles\|shortbread\|FILE.yml` |
| Library | `BasemapRequest::schema`: `TileSchema::OpenMapTiles`, `TileSchema::Shortbread` or `TileSchema::Custom(Arc<Schema>)`, from `Schema::from_file` or `Schema::from_yaml` |
| Worker request | `"schema": "shortbread"` or the path of a YAML file |
| C ABI (`compile_basemap` job) | `"schema": "shortbread"`, a path, or `{"yaml": "..."}` with the schema's text, for an app that bundles its schema |
| Python | `compile(..., schema="shortbread")` or a path |

## Why YAML and not Lua

A schema here is data, not a program. The YAML is read and checked in full
before a compile starts: unknown keys, unknown geometry types, bad tag tests
and malformed expressions are errors that name where they are, and
`schema verify` runs the examples a schema carries without any OSM data. Its
`${ ... }` expressions are a small subset of CEL that always finishes: no
loops, no recursion, no file or network access, and nesting and input sizes
are capped (8 MiB of text, 2 million nodes after YAML aliases, 128 levels).
Nothing in it can hang a compile or reach outside it.

That matters most where the library is embedded. On iOS and Android a Lua
schema would mean bundling and sandboxing an interpreter, and Apple's rules
on downloaded code make a scripted schema that an app fetches doubtful. A
YAML schema is a file like any other input, the same on every platform. And
because the format is Planetiler's, schemas and their tests carry over in
both directions, Shortbread among them.

## Shortbread

The built-in Shortbread schema writes version 1.1 of the
[specification](https://shortbread-tiles.org/schema/1.1/), the version
openstreetmap.org's vector tiles follow: all 26 layers, with their
attributes, zooms and feature order. It is the `shortbread.yml` Planetiler
0.10.2 ships, a 1.0 schema, completed. Its specification
`shortbread.spec.yml` holds 96 examples, which pass (`schema verify
shortbread`). Beyond Planetiler's file it has:

- `name_<lang>` for every language an object has a `name:<lang>` in.
  `--languages en,pl` keeps those two and `name`.
- Borders from the boundary relations: `boundaries` holds the ways of
  administrative relations of level 2 and 4, whatever the ways' own tags,
  with the lowest `admin_level` of their relations, and `disputed` also from
  `boundary=disputed` relations.
- The order the specification gives: streets by importance, then layer,
  tunnel and bridge; water lines by layer; places by population; labels of
  water and borders by area. A renderer that draws in file order, or places
  labels first come first served, needs no sorting of its own.
- `motorcar`, `bicycle`, `foot` and `horse` on roads from zoom 13, as `yes`,
  `limited` or `no`.
- `kind=river` for river areas, `drain` lines, schools in `sites`, `fuel`,
  `dog_park`, `park` and `playground` in `pois`, and `way_area` of water in
  square meters of Web Mercator.
- Water labels from the zoom that shows their water, at 4 at the earliest.

Below zoom 14, streets and waterways with the same attributes are one
feature in a tile, and up to zoom 12 land of one kind is too. Labels of
streets and waterways, borders and the ocean merge at every zoom. At zoom 14
streets, land and buildings stay as OSM has them, with their IDs. On the
Berlin extract of 2026-11-18 this makes the archive 44 MB instead of 52 MB,
and its largest tile 252 KiB instead of 374 KiB.

Three things to know when comparing with other Shortbread tiles:

- Attributes the specification gives an empty string by default (`surface`,
  and `service` of street areas) are left out when empty, as
  openstreetmap.org's tiles do.
- `way_area` of `boundary_labels` is in hectares on the ground.
- Where a region's extract lacks a border's relation, the border is missing.

`style` draws a Shortbread archive in MapLibre and in QGIS as it draws an
OpenMapTiles one: in OSM Bright's look, every layer of the schema included.
It knows the schema from a local archive's metadata, or from `--schema
shortbread` for a remote one. `serve`, `martin-config` and offline style packs
do the same, except that the opt-in `sar` layer is OpenMapTiles only.

Shortbread reads only the water polygons dataset, for its `ocean` layer, so
`--sources` needs only `water-polygons-split-3857.zip`.

## What changes with another schema

- `--layers` and `--exclude-layers` name the schema's layers.
- `--languages` chooses among the schema's
  [attributes by language](#names-by-language), and is refused when it has
  none.
- `--sar`, `--building-levels` and `--search-index` go by OpenMapTiles'
  layers and are refused.
- The merge cache works, and takes nothing from an archive of another schema
  or another version of the same one.
- Only the supplemental datasets the schema reads are fetched and read. A
  schema with OSM and file sources only needs no `--sources`.
- OpenMapTiles' post-processing (merging buildings, landuse and roads,
  label density, ranks) applies to the OpenMapTiles schema only, even when
  another schema has a layer of the same name. A schema's layers merge as
  their [`tile_post_process`](#merging-lines-and-areas) says.
- The archive's metadata takes `name`, `description` and `attribution` from
  the schema (`schema_name`, `schema_description`, `attribution`) unless the
  request sets them; without an attribution it credits OpenStreetMap
  contributors. `type` is `overlay` for a schema with `is_overlay: true`.
  The metadata adds `schema` and `schema_digest` (a hash of the schema's
  text), gives `version` only when the schema has one, and leaves out
  OpenMapTiles' `planetiler_openmaptiles_profile_commit`.
- The manifest's `schema` and `version` are the schema's, and the compile
  result's `parity_verified` is false.
- Zooms go up to 14, as for OpenMapTiles.

## The supported subset

Everything in Planetiler's custom map format applies except what this list
leaves out or limits.

- **Top level**: `schema_name`, `schema_description`, `attribution`,
  `version`, `is_overlay`, `args`, `definitions` (with YAML anchors and
  aliases), `sources`, `layers`, `examples` (a list, or a file beside the
  schema), `tag_mappings` (`name: type`, or `name: {type, input}` to read
  another tag), and `languages`, which is ours
  ([Names by language](#names-by-language)).
- **Sources**: `type: osm` reads the compile's PBF; its `relations` is ours
  ([Relations](#relations)). A `shapefile` or
  `geopackage` source whose `url` or `local_path` is the
  `water-polygons-split` dataset reads the water polygons from `--sources`.
  Other `geojson`, `geopackage`, `shapefile`, `flatgeobuf`, `geoparquet`
  and `csv` sources read a file of yours ([File sources](#file-sources)).
- **Layers**: `id`, `features`, `buffer`, `tile_post_process`
  ([Merging](#merging-lines-and-areas)), and `style`, which is ours
  ([Style blocks](#style-blocks)).
- **Features**: `source`, `id`, `geometry`, `include_when`, `exclude_when`,
  `min_zoom`, `max_zoom`, `min_size`, `min_size_at_max_zoom`, `tolerance`,
  `tolerance_at_max_zoom`, `attributes`, and `sort_key` and
  `sort_key_descending`, which are ours ([Order](#order)). Geometry types are `point`, `line`,
  `polygon`, `any`, `centroid`, `polygon_centroid`, `line_centroid`,
  `line_midpoint`, `polygon_centroid_if_convex`, `polygon_point_on_surface`,
  `point_on_line` and `innermost_point`; `split_line` is refused.
- **Attributes**: `key`, `value`, `tag_value`, `arg_value`, `type`,
  `coalesce`, `else`, `include_when`, `exclude_when`, `min_zoom`,
  `min_zoom_by_value`, `min_tile_cover_size`. Keys starting with `_` are
  refused, since the encoder drops them.
- **Tag tests**: maps of tag to value or list of values, `__any__`, `''` for
  a missing tag, `%` wildcards, `__all__`, `__any__` and `__not__` blocks,
  and `${ ... }` scripts.
- **Expressions**: `match`, `coalesce`, `default_value`, `overrides`, type
  casts, and `${ ... }` scripts with literals, arithmetic, comparisons,
  `&&`, `||`, `!`, `? :`, `in`, indexing, `has()`, the macros `map`,
  `filter`, `exists`, `exists_one` and `all`, the functions `size`,
  `coalesce`, `nullif`, `min`, `max`, `int`, `double`, `string` and `bool`,
  and the string and list methods `contains`, `startsWith`, `endsWith`,
  `indexOf`, `lowerAscii`, `upperAscii`, `replace`, `split`, `substring`,
  `trim`, `join`, `get` and `has`. The variables are those Planetiler gives
  (`feature.tags`, `feature.relations` (ours), `feature.id`, `feature.source`, `feature.source_layer`,
  `feature.osm_type`, `feature.area(unit)`, `feature.length(unit)`,
  `feature.min_lat` and the like, `match_key`, `match_value`, `value`,
  `args`). A script that fails, such as one dividing by zero, gives null.

Measures follow Planetiler: OSM geometries are read from 31-bit world
coordinates, as Planetiler's node store keeps them, and areas and lengths in
meters use its spherical formulas.

## Merging lines and areas

OSM splits a road wherever a tag changes and a forest wherever a mapper
stopped. `tile_post_process` joins the features of a layer that carry the
same attributes in a tile, which makes tiles smaller and labels run along
whole roads:

```yaml
layers:
  - id: roads
    tile_post_process:
      merge_line_strings:
        - {max_zoom: 11, min_length: 0.5, tolerance: 0.1, buffer: 4}
        - {min_zoom: 12, tolerance: 0.1, buffer: 4, exclude_when: {oneway: true}}
    features: [...]
  - id: forest
    tile_post_process:
      merge_polygons: {min_area: 1, distance: 0.5, max_zoom: 12}
    features: [...]
```

Lengths are in pixels of a 256-pixel tile, areas in square pixels; all
default to 0.

| Key | |
| --- | --- |
| `merge_line_strings` | Joins lines that meet end to end. |
| `min_length` | Joined lines shorter than this are dropped. |
| `tolerance` | Joined lines are simplified by this much; 0 removes only points on a straight line, a negative number none. |
| `buffer` | Detail further outside the tile is cut; a negative number keeps all. Give the layer's `buffer` (4 unless it says otherwise), so that lines do not end at the tile's edge. |
| `merge_polygons` | Joins areas that touch or overlap. |
| `min_area` | Joined areas smaller than this are dropped. |
| `min_hole_area` | Holes smaller than this are filled. |
| `distance` | Areas up to this far apart are joined too, 4 at most. |
| `min_zoom`, `max_zoom` | The zooms the rule is for. |
| `exclude_when` | A tag test on the feature's attributes in the tile: features that pass it stay as they are. Oneway lines are the usual case, since joining may turn a line around. |

A list gives rules for different zooms; the first whose zooms fit applies. A
feature that is dropped for its size before merging cannot be joined: for
roads and rivers made of many short ways set the feature's `min_size: 0` and
let `min_length` remove what stays short. Merged features take the place of
the first of them in the layer's order, and an ID ending in 0, since no one
OSM object made them.

`merge_line_strings` and `merge_polygons` with `min_length`, `tolerance`,
`buffer` and `min_area` are Planetiler's keys, done as its `FeatureMerge`
does them; the output has not been compared with Planetiler's tile by tile.
The other keys are ours.

## Order

`sort_key` puts a layer's features in order in each tile, smallest first, and
`sort_key_descending` largest first. Renderers draw in this order and place
labels first come first served. The value is a number, rounded to a whole
one, from any expression:

```yaml
    - source: osm
      geometry: point
      include_when: {place: [city, town]}
      sort_key_descending: '${ int(feature.tags.get("population", "0")) }'
```

Features with the same key are in the order of their IDs.

## Relations

Some things are said by the relations a way is in: borders, routes. The OSM
source's `relations` picks relations by their tags, and `feature.relations`
lists the tags of those a way is in, each relation a map:

```yaml
sources:
  osm:
    type: osm
    relations: {__all__: {type: route, route: [bus, trolleybus]}}
layers:
  - id: bus
    features:
      - source: osm
        geometry: line
        include_when: '${ size(feature.relations) > 0 }'
        attributes:
          - key: lines
            value: '${ feature.relations.map(r, r.get("ref", "")).join(", ") }'
```

`_id` and `_role` beside the tags are the relation's ID and the way's role in
it. Relations are in the order of their IDs. Mind that a map of several tags
passes when any of them matches, as everywhere in the format; `__all__` asks
for all. The test cannot hold scripts. Nodes have no relations here.

A split extract (`pbf-split`) keeps only multipolygon and boundary relations
whole, so a schema whose `relations` may take others cannot be compiled from
one.

## Names by language

A key with `{lang}` in it makes one attribute for each language:

```yaml
languages: [en, de, pl]
layers:
  - id: place
    features:
      - source: osm
        geometry: point
        attributes:
          - key: name
          - key: name_{lang}
            tag_value: name:{lang}
```

`languages` is the schema's own list; without one, every language in the data
is written. A compile's `--languages` chooses others: codes, `default` for the
schema's list, `*` for every language, `-ru` to leave one out. Only suffixes
written like a language code count (`ko`, `zh-Hant`), not `name:left` or
`name:etymology`.

## File sources

A source may read a file of yours with the readers of the data layers
([data-layers.md](data-layers.md)), reprojected to WGS84. Its features go
through the same feature rules as OSM elements: `source: <name>` picks them,
`include_when` and `exclude_when` test their attributes as tags, and
`attributes`, zooms, `min_size` and the geometry types apply as they do to
OSM data.

```yaml
sources:
  osm: {type: osm}
  team: {type: geopackage, local_path: data/field.gpkg}     # every table
  segments: {type: geopackage, local_path: data/field.gpkg, table: segments}
  notes: {type: geojson, local_path: data/notes.geojson}
  roads: {type: shapefile, local_path: data/roads.shp, projection: EPSG:2180}
  stations: {type: csv, local_path: data/stations.csv, csv: {longitude: x, latitude: y}}
layers:
  - id: segments
    features:
      - source: team
        geometry: polygon
        include_when: {status: [assigned, active]}
        attributes:
          - key: status
          - key: layer
            value: "${ feature.source_layer }"
```

| Key | |
| --- | --- |
| `type` | `geojson` (also newline-delimited GeoJSON, by its extension), `geopackage`, `shapefile` (the `.shp`, not a zip), `flatgeobuf`, `geoparquet` or `csv`. FlatGeobuf and GeoParquet need the `flatgeobuf` and `geoparquet` crate features, which the binary has. |
| `local_path` | The file, relative to the schema's directory (to the working directory for a schema given as text). Files are not downloaded: a `url` alone works only when it is a local path or `file://` URL. |
| `projection` | The coordinate system, overriding what the file declares: `EPSG:<code>`, a PROJ string or WKT, as a data layer's `crs`. |
| `table` or `layer` | `geopackage`: the one feature table to read. Without it every feature table is read, as Planetiler does. |
| `id_attribute` | The attribute whose whole-number value is the feature's id, as a data layer's. |
| `csv` | `csv`: `{longitude, latitude, geometry, delimiter}`, the columns as a data layer's `csv` names them. |

Attribute values become text tags (`3`, `1.5`, `true`), so `include_when:
{lines: 3}` matches the number 3, and `type: integer` or `double` on an
attribute writes a number again. `feature.source_layer` is the GeoPackage
table, or the file's name without its extension; `feature.id` the feature's
id; `feature.osm_type` is null. An example in `examples` names a file
source as its `source`, and may give `source_layer`.

A compile reads the files before the OSM extract, in and near its bounds,
and a file that is missing or cannot be read fails it at once, naming the
source. A file source with no features in the bounds is a warning. Their
features are made once every OSM element is read. The file contents are not
part of the schema's digest, so a resumed compile does not notice a file
that changed.

## Style blocks

A layer may carry a `style`: how the `style` command draws it, in MapLibre
and in QGIS, as [docs/styles.md](styles.md) describes.

```yaml
layers:
  - id: segments
    features: [...]
    style:
      - fill: {color: {match: status, values: {assigned: "#ffaa00", active: "#e63946"}, else: "#888888"}, opacity: 0.3}
      - label: {text: "{name} {team}", size: 13}
```

```sh
osm-tile-compiler style field.pmtiles --schema-file field.yml > style.json
osm-tile-compiler style field.mbtiles --format qml --schema-file field.yml --output field.qml
```

The blocks are checked when the schema loads, like the rest of it, and
`schema verify` reports their mistakes.

## Compatibility with Planetiler

Planetiler's custom map format defines `osm`, `shapefile`, `geopackage` and
`geojson` sources with `type`, `url`, `local_path` and `projection`; those
keys mean the same here, except that files are not downloaded and
`local_path` is taken from the schema's directory. `flatgeobuf`,
`geoparquet` and `csv` sources, and the `table`, `layer`, `id_attribute` and
`csv` keys, are ours, as are a layer's `style`, `relations`, `languages` and
`{lang}`, `sort_key`, and the merge keys marked so above. The built-in
Shortbread uses them. A schema that uses them no longer runs in Planetiler; keep the styles in a layer styles file to share a
schema with it. A key that neither Planetiler nor this compiler knows is
still an error here.
