# PBF tools

Five commands work on `.osm.pbf` files themselves, for desktop GIS users
(the QGIS plugin runs them) and scripts that would otherwise need osmium:

| Command | Library | Job kind | Python | What it does |
| --- | --- | --- | --- | --- |
| `pbf-info` | `run_pbf_info` | `pbf_info` | `pbf_info` | the header and block layout, at once |
| `pbf-merge` | `run_pbf_merge` | `pbf_merge` | `pbf_merge` | several extracts as one sorted PBF |
| `pbf-clip` | `run_pbf_clip` | `pbf_clip` | `pbf_clip` | a box or polygon, optionally by tags, as a new PBF |
| `pbf-split` | `run_pbf_split` | `pbf_split` | `pbf_split` | an extract cut once into parts that small areas compile from |
| `changed-area` | `run_changed_area` | `changed_area` | `changed_area` | where change files change the map, as GeoJSON boxes and tiles |

Each library function takes a request that reads from the worker's JSON
(camelCase fields, unknown fields refused), reports progress as a stage, a
message and the stage's fraction, and returns a report that `--json` prints.
When the cancel callback returns true it stops with `CompileError::Cancelled`.
The Python functions take the same options as snake_case keywords, with a
box as `(west, south, east, north)` and `clip=False` for `noClip`.
A cancelled or failed run leaves no output: files are written under
`<OUTPUT>.partial` beside the output and moved into place when complete. An
existing output is refused unless `--overwrite` (`"overwrite": true`) is
given, and then is only replaced once the new file is complete.

## pbf-info

```sh
osm-tile-compiler pbf-info malopolskie.osm.pbf
osm-tile-compiler pbf-info malopolskie.osm.pbf --json
```

Reads the header and walks the block framing without decompressing any data
block, so it is instant on a planet file. It reports the header's box, how
current the data is (`osmDataTimestamp` in seconds since 1970 and
`osmDataTime` as RFC 3339, the header's replication timestamp), the
replication sequence number and server (which `update --replication header`
continues from), the required and optional features, whether the file is
sorted by type then id, whether ways carry node locations, the writing
program and source, the number of data blocks and the file's size, and the
required features this compiler cannot read (a history file's
`HistoricalInformation`).

Request: `{"input": "malopolskie.osm.pbf"}`.

## pbf-merge

```sh
osm-tile-compiler pbf-merge malopolskie.osm.pbf slaskie.osm.pbf --output south.osm.pbf
```

Merges two or more extracts sorted by type then id (Geofabrik's and
osmium's are) into one sorted file, as `osmium merge` does, with
`osm_pbf_ingest::changes::merge_files`. An object several inputs hold is
written once, from the first input that holds it, so put the newest first.
Blocks whose id range no other input reaches are copied as they are; the
rest are decoded, merged and written again without object metadata. The
header's box covers every input's; its replication timestamp is the oldest
input's, and its sequence number and server are kept only when every input
names the same ones. Stages: `scan` (each input's blocks are read once, to
find their id ranges) and `merge`.

Request: `{"inputs": ["a.osm.pbf", "b.osm.pbf"], "output": "ab.osm.pbf",
"overwrite": false, "threads": 4}`; `overwrite` and `threads` may be left out.

## pbf-clip

```sh
# A 20 by 20 km box around Kraków
osm-tile-compiler pbf-clip malopolskie.osm.pbf --output krakow.osm.pbf --bounds 19.80 49.97 20.08 50.15
# Within a polygon (GeoJSON or .poly), roads and railways only
osm-tile-compiler pbf-clip malopolskie.osm.pbf --output tatras.osm.pbf --polygon tatras.geojson \
  --filter 'highway' --filter 'railway,!tunnel'
# Shelters in the whole file
osm-tile-compiler pbf-clip malopolskie.osm.pbf --output shelters.osm.pbf --filter 'amenity=shelter|hut'
```

Writes, sorted by type then id, the nodes inside the box or polygon, the ways
with a node inside it and the relations with such a member (and the
relations that have those as members), as `osmium extract --strategy
complete_ways` does. `--references` says what else to keep:

- `way-nodes` (the default): every node of every kept way, so that a way
  crossing the edge keeps its whole line;
- `multipolygons`: also every member way, with its nodes, of every kept
  `type=multipolygon` relation, so that areas stay closed, as osmium's
  `smart` strategy does (members the input lacks stay missing);
- `none`: only what lies inside, as osmium's `simple` strategy writes it.

`--filter` keeps only the objects whose tags match, as `osmium tags-filter`
does; the objects kept for references above need not match. One filter is an
AND of comma-separated terms; repeated filters are OR'ed:

| Term | Matches |
| --- | --- |
| `key` or `key=*` | the object has the key |
| `key=value` | the key has this value |
| `key=v1\|v2` | the key has one of the values |
| `key!=value`, `key!=v1\|v2` | the key is missing or has another value |
| `!key` | the object lacks the key |

Without `--bounds` or `--polygon`, a filter applies to the whole file. A
filter matches nodes, ways and relations alike: `highway` keeps the
`highway=crossing` nodes too.

The header's box is the clip's (a polygon's bounding box), or the input's
when only a filter is given; its replication timestamp, sequence number and
server are the input's, since the data is as current as it was, so
`update --replication header` still continues from the clip. The input is
read in up to five passes over only the blocks holding the object type each
needs, and a block whose objects are all kept is copied as it is; other
objects are written again without object metadata. Stages: `nodes`, `ways`,
`relations`, `member_ways` (with `multipolygons` only) and `write`, each with
the share of its blocks read. It uses `osm_pbf_ingest::extract`.

Cutting the 20 by 20 km box around Kraków above out of the Małopolskie
extract (204 MB; 3.3 million nodes, 547,418 ways and 8,066 relations kept)
takes 3.4 s on 4 threads; `osmium extract --strategy complete_ways` (1.16)
takes 5.8 s (best of three runs each) and writes the same objects, with the
same tags, coordinates, nodes and members. With `--references multipolygons`
the clip holds the objects `--strategy smart` writes. Merging the box's west
and east halves (cut with 1.4 km of overlap) with `pbf-merge` takes 1.8 s and
gives the same objects again. `--filter highway` over the whole extract takes
3.9 s, against 8.0 s for `osmium tags-filter nwr/highway`, which also keeps
the members of the 145 relations tagged `highway` (11,700 nodes and 800 ways
more).

`changed-area` with the 13 hourly planet diffs that follow the Małopolskie
extract (3.3 million changes, 4,852 kept) takes 11 s on 4 threads and writes
17,454 distinct boxes; its zoom-14 tile list (3,109 tiles) is the one
`update --changed-tiles` writes.

Request: `{"input": "in.osm.pbf", "output": "out.osm.pbf", "bounds": {"north":
50.15, "south": 49.97, "east": 20.08, "west": 19.80}, "filters": ["highway", "railway,!tunnel"],
"references": "way-nodes"}`; give `bounds` (an object, as in the C ABI's other requests) or
`polygon` (a path), or neither with `filters`; `references` is `none`,
`way-nodes` or `multipolygons`; `overwrite` and `threads` as for
`pbf-merge`.

## pbf-split

```sh
osm-tile-compiler pbf-split poland.osm.pbf --output poland-parts
osm-tile-compiler compile poland-parts --output krakow.pmtiles --sources sources/ \
  --bounds 19.90 50.04 19.98 50.08
```

Cuts an extract once into parts by place, so that small areas compile from
the parts they touch. An `--area-only` compile of the whole extract has to
read all of it, because its objects are sorted by ID, not by place.

`compile` takes the directory as its input PBF, with `--bounds` or
`--polygon`; so do the library, the worker request and the C ABI. It writes
the tiles that `--area-only` writes from the whole extract, at every zoom.
Without an area it is refused, and it cannot be combined with other extracts.
The other PBF tools read the extract itself, not the directory.

The parts, 1 to 64 (`--parts`, by default one for every 32 MiB of the
extract), hold about equal numbers of nodes and cover the world, so any box
can be asked for. Each holds what has a node in it, whole: its ways with all
their nodes, and its multipolygons and boundaries with all their member ways.
`wide.osm.pbf` holds the ways and areas that reach over a part without a
node in it, such as a lake around it, and is read for every area.
`route-order.bin` keeps the order in which roads list their routes, which
depends on the whole extract. A compiler that needs other files says so, and
asks for a new split.

The extract is only read, and must be sorted by type then id; one whose
header doesn't say that it is gets read once more to check. The directory
must not exist yet: to renew a split, write a new one and swap them. Stages:
`split`, and `wide` with the share of the parts read. A cancel during `split`
takes effect at its end.

Poland (2.45 GB) on 4 threads of a cloud VM: the split takes 99 s and 2.4 GiB
of memory once, and writes 64 parts, 2.1 GB together, with 699 objects
(4.5 MB) in the wide file. The box of central Kraków above then compiles in
2.3 s with 250 MiB of memory, where `--area-only` from the whole extract
takes 26.7 s and 2.1 GiB (medians of three runs, alternating). For seven
areas, 1,380 tiles in all, every tile was the same from the parts as from the
whole extract: Kraków, Warsaw, a lake in Mazury, Białowieża forest, the Gulf
of Gdańsk, and the borders in the Tatras and on the Oder lagoon.

Request: `{"input": "poland.osm.pbf", "output": "poland-parts", "parts": 64,
"threads": 4}`; `parts` and `threads` may be left out.

## changed-area

```sh
# Where 13 hours of planet diffs change the Małopolskie extract
osm-tile-compiler changed-area malopolskie.osm.pbf --changes 124335.osc.gz --changes 124336.osc.gz \
  --output changed.geojson --tiles changed-tiles.txt --zoom 14
# Or every diff the extract's own server published since it was cut
osm-tile-compiler changed-area malopolskie.osm.pbf --replication header --output changed.geojson
```

Reads change files (and with `--replication`, `--until`, `--max-diffs` a
replication server's diffs since the extract's header) and clips them to the
extract's header box (or `--bounds`; `--no-clip` keeps every change) exactly
as `update` does, then writes, without writing an updated PBF, where they
change the map: the box of every changed object before and after, of every
way whose node moved, of every multipolygon or boundary whose member
changed, and of the ways in two or more routes whose order a changed
relation can change (see `update --changed-tiles` in the README).

The GeoJSON is a FeatureCollection of polygons in WGS84, each distinct box
once, with `id`, and `point` or `line` set for a box with no area (a node,
or a straight way along a meridian or parallel), which is widened by 1e-7
degrees so that it is still a polygon. The change files do not say which
kind of change a box comes from once they are merged, so there is no such
property. `--tiles` also writes every tile the boxes reach at `--zoom`
(from `--min-zoom` when given), widened by a quarter of a tile and cut to
the clip, one `z/x/y` per line, as `update --changed-tiles` does. The report
counts the changes read and kept, the kept changes by kind, the boxes and the
box around them all. Stages: `scan`, `read_changes`, `changed_area`, `write`.

Request: `{"input": "malopolskie.osm.pbf", "changes": ["124335.osc.gz"],
"output": "changed.geojson", "tiles": "tiles.txt", "zoom": 14}`; also
`replication`, `until`, `maxDiffs`, `bounds`, `noClip`, `minZoom`,
`overwrite`, `threads`.
