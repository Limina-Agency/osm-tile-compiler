# OSM layers for GIS

`osm-layers` writes the OpenStreetMap objects of a local `.osm.pbf` that
match tag filters, within an area, as GIS layers: a GeoPackage for QGIS and
other GIS applications, or a GeoJSON file. It is the offline counterpart of
an Overpass query (QuickOSM) and a faster alternative to GDAL's OSM driver:
the filters run while the file is decoded, so nothing they reject is built,
and an area skips most of what lies outside it without locating its nodes.
`osm-tags` counts the tags of the same file or area, to find out what to
filter for.

```sh
# Roads of an extract, with their name and class as columns
osm-tile-compiler osm-layers berlin.osm.pbf --output roads.gpkg --filter highway --geometry line --tags highway,name
# Shelters and huts open to the public, as points and polygons, in a box
osm-tile-compiler osm-layers malopolskie.osm.pbf --output huts.gpkg \
  --filter "amenity=shelter,access!=private" --filter "tourism=alpine_hut|wilderness_hut" \
  --bounds 19.7 49.15 20.3 49.35
# Hiking and cycling routes inside a polygon, as GeoJSON
osm-tile-compiler osm-layers malopolskie.osm.pbf --output routes.geojson \
  --geometry none --routes hiking,bicycle --polygon tatras.poly
# What is tagged in the area, and all values of one key
osm-tile-compiler osm-tags berlin.osm.pbf --bounds 13.36 52.50 13.43 52.54
osm-tile-compiler osm-tags berlin.osm.pbf --key amenity --json
```

From Rust, `run_osm_layers(&OsmLayersRequest, progress, cancelled)` and
`run_osm_tag_census(&OsmTagCensusRequest, progress, cancelled)`; the
GeoPackage and GeoJSON writer is `vector_out::VectorWriter`. From Python,
`osm_tile_compiler.osm_layers(input, output, filters=[...], ...)` and
`osm_tag_census(input, key=..., top=...)`, with the request's options as
snake_case keywords.

## Filters

One `--filter` is an AND of comma-separated terms; several `--filter`
options are OR'ed. Without any, every tagged object is written.

| Term | Matches an object that |
| --- | --- |
| `key` or `key=*` | has the key |
| `key=value` | has the key with that value |
| `key=v1\|v2` | has the key with one of the values |
| `key!=value`, `key!=v1\|v2` | lacks the key, or has another value |
| `!key` | lacks the key |

Keys and values are compared exactly, case included, and spaces around them
are ignored. There is no escaping: a key holding `=`, `!`, `,` or `|`, or a
value holding `,` or `|`, cannot be matched. In a request, `"filters":
["highway", "amenity=shelter|hut,access!=private"]`. `parse_tag_filter`
parses one filter.

Filters apply to tagged nodes, ways and multipolygon and boundary
relations, on the object's own tags. A multipolygon tagged the old way,
with its tags on the outer way rather than on the relation, matches through
that way, which is then written as a polygon of its own; the relation is
written only if its own tags match. Routes are chosen by `--routes`, not by
the filters.

## Layers

| Layer | Geometry | What goes in |
| --- | --- | --- |
| `points` | Point | Tagged nodes |
| `lines` | LineString | Open ways, and closed ways that are not areas |
| `polygons` | MultiPolygon | Closed ways that are areas, and `type=multipolygon`, `boundary` and `land_area` relations |
| `routes` | MultiLineString | `type=route` relations whose `route` is one asked for |

`--geometry point,line,polygon` picks the first three (all by default;
`none` for routes only). A GeoPackage holds one table per layer. A GeoJSON
file holds one feature collection with the features of every layer, which
QGIS splits by geometry type.

A closed way is an area when it has `area=yes`, and never with `area=no`.
Without an `area` tag it is an area when it has one of the keys GDAL's OSM
driver treats as areas (`closed_ways_are_polygons` in GDAL's
`osmconf.ini`: `aeroway`, `amenity`, `boundary`, `building`, `craft`,
`geological`, `historic`, `landuse`, `leisure`, `military`, `natural`,
`office`, `place`, `shop`, `sport`, `tourism`, `highway=platform`,
`public_transport=platform`), or one of `building:part`, `area:highway`
and `water`; otherwise it is a line, like a closed road or fence. The first
two rules and the ring assembly are the compiler's read stage's: ways need
four nodes to be areas, multipolygon rings are joined by node identity and
closed when their ends lie within 10 cm, inner rings are nested by
containment, and a relation keeps the rings the extract holds whole.

A route's member ways (all but those whose role starts with `platform` or
`stop`) are joined end to end where exactly two of them meet, so a route is
a few long lines rather than one per way. Routes inside routes
(superroutes) are not followed.

## Attributes

Every feature has `osm_id` and `osm_type` (`node`, `way` or `relation`).
`--tags name,highway` adds a text column per key, null where the object
lacks it; `--all-tags` adds a `tags` column holding every tag as a JSON
object (`{"highway":"primary","name":"Unter den Linden"}`), which QGIS reads
with `map_get(json_to_map("tags"), 'name')`. Without `--tags`, `--all-tags`
is the default.

## Tables for edits

A GeoPackage also holds `otc_source`, what the layers were extracted from
and how (the PBF's path, size and modification time, the filters, the area,
the version and time), and `otc_original`, each feature's object as it was
written: its layer, `osm_type`, `osm_id`, every tag as JSON, its geometry as
WKB and, for ways, its node ids. `osm-edits` compares the edited layers with
them to apply the edits to the PBF ([osm-edits.md](osm-edits.md) describes
both tables). They are plain tables, not in `gpkg_contents`; GDAL and QGIS
still list them as tables without geometry, and the QGIS field plugin leaves
them out. A GeoJSON file holds neither.

## Area

`--bounds W S E N` or `--polygon FILE` (GeoJSON or an Osmosis `.poly` file,
read as `compile --polygon` reads it) keeps the objects that intersect the
area, whole: a node inside it, edges included, and a way or relation whose
geometry crosses, touches or lies within it. Nothing is clipped, so roads
and buildings at the edge stay complete. A box may cross the antimeridian
(W greater than E).

Pass 1 keeps only the tagged nodes inside the area's box, and pass 2 drops
the ways the node store's block boxes place outside it before their tags are
read (`NodeLocationStore::may_touch`); the exact test runs on the
geometries that are left. Relations are assembled from all their member
ways and then tested.

## How it reads

Two passes over the file. Pass 1 (`index`) builds the node-location store
and keeps the tagged nodes the filters accept and the relations asked for:
area relations the filters accept and routes of the asked types. Pass 2
(`ways`) reads only the way blocks, keeping the ways the filters accept and
the member ways of the kept relations. The relations are then assembled
(`relations`) and the file finished (`write`). These are the progress
stages. Ways or relations the extract holds incomplete (a node or every
member missing, as at an extract's edge) are left out and counted in the
report.

The GeoPackage is a GeoPackage 1.3 file (EPSG:4326) with an R-tree spatial
index on every layer. The index is packed in one go when the file is
finished, rather than grown feature by feature, and its triggers are in
place so that editing the file in QGIS keeps it up to date. A cancel, or
any error, leaves nothing at the output; an existing output is refused
unless `--overwrite`.

## The tag census

`osm-tags` counts the tagged nodes, ways and relations, and for every key
how many objects carry it (by type), how many distinct values it has and
its most common values (`--top`, 20 by default). `--key K` counts only that
key and lists all its values. Without an area it is one pass over the file
that builds no geometry; with `--bounds` or `--polygon` it is two, as the
ways' nodes must be located, and a relation counts when one of its member
ways or tagged member nodes is in the area. Untagged objects are not
counted.

## Requests

The worker and library requests take the same options. `OsmLayersRequest`:

```json
{
  "input": "berlin.osm.pbf",
  "output": "roads.gpkg",
  "filters": ["highway"],
  "bounds": {"west": 13.36, "south": 52.50, "east": 13.43, "north": 52.54},
  "geometry": ["line", "polygon"],
  "routes": ["hiking", "bicycle"],
  "tags": ["name", "highway"],
  "allTags": true,
  "threads": 4,
  "tempDir": "/tmp",
  "overwrite": false
}
```

Only `input` and `output` are required; `polygon` (a path) replaces
`bounds`. The report (`--json`) names the output, its `format` (`gpkg` or
`geojson`), the features of each layer, `incompleteWays`,
`incompleteRelations`, `bytes` and `seconds`.

`OsmTagCensusRequest` takes `input`, `bounds` or `polygon`, `key`, `top`,
`threads` and `tempDir`; its report has `nodes`, `ways`, `relations` and
`keys`, each with `key`, `count`, `nodes`, `ways`, `relations`,
`distinctValues` and `values` (`value`, `count`).

## Speed

On the Berlin extract (100 MB), on 4 cores shared with other work, the
fastest of three runs, against `ogr2ogr` from GDAL 3.8.4 writing the same
features. The box is the city centre, 4.7 by 4.4 km (`--bounds 13.36 52.50
13.43 52.54`).

| Command | Time | Peak memory | Features |
| --- | --- | --- | --- |
| `osm-layers --filter highway --geometry line` | 3.1 s | 284 MiB | 474,327 lines |
| `ogr2ogr -f GPKG out.gpkg berlin.osm.pbf lines -where "highway is not null"` | 5.5 s | 346 MiB | 474,390 lines |
| `osm-layers --filter building --geometry polygon` | 2.7 s | 303 MiB | 539,043 polygons |
| `ogr2ogr ... multipolygons -where "building is not null"` | 10.7 s | 385 MiB | 539,016 polygons |
| `osm-layers --filter highway` (points, lines, polygons) | 3.5 s | 303 MiB | 638,897 |
| the same in the box | 1.2 s | 223 MiB | 41,363 |
| `ogr2ogr ... lines -where "highway is not null" -spat` (the box) | 3.6 s | 314 MiB | |
| `osm-layers --filter building` | 3.1 s | 300 MiB | 539,124 |
| the same in the box | 0.9 s | 192 MiB | 14,244 |
| `osm-layers` (every tagged object, all layers) | 10.6 s | 560 MiB | 2,540,680 |
| `osm-tags` | 1.7 s | 223 MiB | |
| `osm-tags` in the box | 2.1 s | 270 MiB | |

The line counts differ by the closed `highway` ways that are also
`building:part` or `area:highway`, which `osm-layers` writes as polygons;
the polygon counts by building ways that are also members of a
multipolygon, which GDAL leaves out and `osm-layers` writes beside the
relation. GDAL reads the whole file whatever the area; `osm-layers` reads
less the smaller it is.

The times above were measured before GeoPackages held the tables for edits.
`otc_original` repeats each feature's tags and geometry, so a GeoPackage is
about twice as large and takes 10 to 30% longer to write. Measured the same
way, before and after: highway lines 2.7 s and 167 MiB, then 3.2 s and
326 MiB; building polygons 2.4 s and 186 MiB, then 3.2 s and 391 MiB; every
highway 3.3 s and 196 MiB, then 3.6 s and 378 MiB; every highway in the box
1.1 s, then 1.2 s. Peak memory is unchanged, and GeoJSON output is not
affected.
