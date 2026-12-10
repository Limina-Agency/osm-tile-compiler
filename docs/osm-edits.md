# Applying QGIS edits to an extract

Field teams fix the map where they are: a bridge that is gone, a path that
runs elsewhere, a shelter that is not on the map, a road that is blocked
today. `osm-edits` takes those fixes, made in QGIS to the GeoPackage
`osm-layers` wrote, and applies them to a copy of the `.osm.pbf` the layers
came from. The normal compile then draws them. The same edits can also be
written as OsmChange files: one with everything, and one without the team's
own `field:*` tags, to upload to OpenStreetMap with JOSM.

```sh
# Extract what the team checks, and edit it in QGIS
osm-tile-compiler osm-layers region.osm.pbf --output team-a.gpkg --filter highway --filter amenity --filter building
cp team-a.gpkg team-b.gpkg
# ... edit team-a.gpkg and team-b.gpkg in QGIS ...
# Apply both, and write the change files
osm-tile-compiler osm-edits region.osm.pbf --edits team-a.gpkg --edits team-b.gpkg \
  --output region-edited.osm.pbf --change edits.osc --upload-change upload.osc
# Compile the edited extract as any other
osm-tile-compiler compile region-edited.osm.pbf --output region.pmtiles --sources sources
# See what would change, without writing anything
osm-tile-compiler osm-edits region.osm.pbf --edits team-a.gpkg --dry-run --json
```

From Rust, `run_osm_edits(&OsmEditsRequest, progress, cancelled)`.

## What osm-layers records

A GeoPackage from `osm-layers` holds, besides its layers, two tables that
tell later edits apart from what was extracted (a GeoJSON file holds
neither):

- `otc_source(key TEXT PRIMARY KEY, value TEXT)`: `extract` (the absolute
  path of the PBF), `extract_size` (bytes) and `extract_mtime` (seconds since
  1970), `filters` (a JSON list), `bounds` (a JSON object with `north`,
  `south`, `east` and `west`) or `polygon` (a path), the other NULL,
  `tool_version`, `written_at` (RFC 3339, UTC) and `otc_version`, the
  version of these two tables (1; see [formats.md](formats.md)).
- `otc_original(layer TEXT, osm_type TEXT, osm_id INTEGER, tags TEXT,
  geom BLOB, node_refs TEXT)`: one row per feature written, with the
  object's tags as a JSON object (all of them, whatever the layer's
  columns), its geometry as little-endian WKB in EPSG:4326, as its layer
  holds it (a closed way as a one-part multipolygon), and, for ways, its
  node ids as a JSON list of lists, one per line or ring:
  `[[21912089,7265761724,1079750744]]`. Relations have NULL `node_refs`.

Both are plain tables, not in `gpkg_contents`. GDAL lists such tables as
layers without geometry, and QGIS's Browser and "Add layer" dialog show them
too (QGIS asks GDAL for every table, so registering one as an attribute table
would not hide the other); the QGIS field plugin leaves them out. Neither
should be edited: they are what the edits are compared with.

## What counts as an edit

Each layer that has `osm_id` and `osm_type` columns is compared, feature by
feature, with its `otc_original` rows. Other feature tables are left out with
a warning. Geometries are compared at 1e-7 degrees, OSM's precision.

**Tags.** A feature's tags are its `tags` JSON object; every other column
but `fid`, the geometry, `osm_id` and `osm_type` holds one tag, named by the
column (`name`, `field:status`, or one added in QGIS). A tag column overrides
the JSON when its value differs from the original tag: a column still
holding the original value leaves the JSON's, so a tag edited in either place
counts, and where both were edited the column wins. A NULL or empty column
where the original had the tag removes it. In a layer without a `tags`
column, the original's tags are the start. A NULL `tags` value where the
object had tags is skipped as a likely mistake; write `{}` to remove every
tag. The edit is applied as the tags set and removed, on top of the object's
tags in the extract.

**Geometry.**

- A moved point moves its node. When the node is also a vertex of ways, they
  move with it, and a note in the report says which.
- A reshaped way keeps the nodes of the vertices whose positions are
  unchanged, matched in order along the line (a longest common
  subsequence). Between them, a new vertex at a node the edits files know
  (another way's vertex, as QGIS snaps to) uses that node, so a line drawn
  onto a road joins it; the other new vertices take over the old vertices
  there, in order, as moved nodes, while there are any (so dragging a vertex
  moves its node); the rest become new nodes. A node a moved vertex keeps
  that other ways use moves them too, with a note. Removed vertices leave the
  way, and their nodes are deleted when nothing else uses them and they have
  no tags. A closed way's ring may start at another vertex than before. A
  way's line must stay one line, and a closed way's polygon one ring: holes
  and extra parts are skipped.
- Relation geometry edits are skipped, with a reason; edit their member
  ways instead. Tag edits on relations are applied.

**New features**, with an empty `osm_id`, need tags. A point becomes a node;
a line a way (a multi-line one way per part); a polygon a closed way, with
`area=yes` added when its tags would not make it an area; a polygon with
holes, or several polygons, a `type=multipolygon` relation of untagged
closed ways (`outer` and `inner`). Vertices at the position of a known node
use that node, and new vertices at the same position share one node.
Features in a `routes` layer are not created.

**Deleted features**, an `otc_original` row without its feature in that
layer, delete the object. A deleted way's nodes go too when nothing else in
the extract or the change uses them and they have no tags. A deleted point
that is a vertex of a way stays as the vertex and loses its tags, with a
note. An object that is a member of a relation is not deleted (skipped,
with the relation named), as the OSM API would refuse.

Two features of one layer with the same `osm_type` and `osm_id` (a copy
made in QGIS) are skipped after the first: give a copy an empty `osm_id` to
create it.

## Several files and conflicts

Each file's features are applied whole or not at all. An object two files
change differently, a tag set to different values or set in one and removed
in the other, a node moved to different places, a way given different
nodes, or deleted in one and changed in the other, is listed in `conflicts`
with the files, and none of the edits that touch it are applied. Edits that
agree, such as one team's `field:status` and another's corrected name on the
same road, are both applied. Within one file, a feature whose edit disagrees
with an earlier feature's is skipped.

## The extract

The extract must be the one the files were written from: if its size or
modification time differs from `otc_source`'s, the report warns. Edits are
applied on top of the objects as the extract holds them, so a reshaped way
whose nodes changed since is skipped.

The edited extract is written by osm-pbf-ingest's `apply_changes`, as
`update` writes its output: only the blocks the change touches are decoded
and written again. New objects get ids from `LOCAL_ID_BASE`
(1,000,000,000,000) up, or after the extract's highest id of their type if
that is higher (an extract an earlier run wrote), so the file stays sorted
and the compile treats them as any other object. Every output is written
beside its path and moved into place, replacing a file there; a failed or
cancelled run leaves none.

## The change files

`--change` writes the change as an OsmChange file (`.osc`): creations
(nodes, ways, relations, with negative ids), modifications, then deletions,
each modified or deleted object with its `version` from the extract's
metadata when it has one. `--upload-change` writes the same for upload with
JOSM, with every `field:*` tag removed and without the objects whose only
changes were `field:*` tags; new objects whose only tags were `field:*` ones
are left out too, unless a kept object uses them. Open it in JOSM (File,
Open), check it, and upload. Changes to objects an earlier run created in
the extract (ids from `LOCAL_ID_BASE`) are left out of the upload change,
with a warning, as OSM does not have them: upload each run's change, then
extract the layers again from fresh OSM data.

## Field tags

`field:status` (`open`, `closed`, `blocked`, `flooded`, `damaged`,
`destroyed`), `field:checked` (an ISO date), `field:note` and `field:team`
are the team's own: written into the edited extract, so the compile and the
team see them, and never into the upload change.

## Requests and reports

Python's `osm_tile_compiler.osm_edits(extract, edits, output, change_output=...,
upload_change_output=..., dry_run=...)` takes the same options.
`OsmEditsRequest`, as the worker and the C ABI take it:

```json
{
  "extract": "region.osm.pbf",
  "edits": ["team-a.gpkg", "team-b.gpkg"],
  "output": "region-edited.osm.pbf",
  "changeOutput": "edits.osc",
  "uploadChangeOutput": "upload.osc",
  "dryRun": false,
  "threads": 4
}
```

`extract` and `edits` are required, and `output` unless `dryRun`. The report
(`--json`):

```json
{
  "created": {"nodes": 9, "ways": 2, "relations": 0},
  "modified": {"nodes": 1, "ways": 4, "relations": 1},
  "deleted": {"nodes": 5, "ways": 1, "relations": 0},
  "skipped": [{"file": "team-a.gpkg", "layer": "polygons", "osmType": "relation",
               "osmId": 7385, "reason": "relation geometry edits are not applied; ..."}],
  "notes": [{"file": "team-a.gpkg", "layer": "points", "osmType": "node",
             "osmId": 4939779378, "reason": "the moved node is also a vertex of way 4224972, which moves with it"}],
  "conflicts": [{"osmType": "way", "osmId": 4098197, "files": ["team-a.gpkg", "team-b.gpkg"]}],
  "warnings": [],
  "uploadChanges": 12,
  "fieldOnly": 2,
  "output": "region-edited.osm.pbf",
  "changeOutput": "edits.osc",
  "uploadChangeOutput": "upload.osc",
  "dryRun": false,
  "seconds": 0.7
}
```

`osmType` and `osmId` are null for a new feature. The outputs are null on a
dry run and when not asked for. Progress stages are `read` (the edits
files), `scan` (the extract) and `write`.

## How it reads

The edits files are read with the bundled SQLite. The extract is read twice,
in parallel: once for each object's id, every node's position and the
versions in its metadata (decoded directly, as osm-pbf-ingest reads no
metadata), and once with osm-pbf-ingest's pass 2 for the tags of the nodes,
the ways and the relations the edits touch, the ways that use those nodes
and the relations they are members of. Only the features whose tags,
columns or geometry differ from `otc_original` are parsed; SQLite compares
the rest. On the Berlin extract (100 MB), on 4 cores shared with other
work, a 380 MiB GeoPackage of every highway (`--filter highway`) with 44 objects
edited takes 4.4 to 5.2 s, writing the edited extract and both change files,
and 3.9 s as a dry run; most of it is the two reads of the extract.
