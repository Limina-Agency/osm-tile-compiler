# Offline kits

`kit` writes everything the map of one area needs with no network into one
directory: the basemap with the search-and-rescue layer, its search index,
hillshade and contour lines, a style with its fonts and icons, and a manifest
that one signature covers.

```sh
osm-tile-compiler keygen team.key          # once; hand out team.key.pub
osm-tile-compiler kit --area malopolskie --polygon sector.geojson --area-only \
  --sources data/sources --dem copernicus-glo30 --sign team.key --output tatras

osm-tile-compiler verify-kit tatras --trusted-key team.key.pub
osm-tile-compiler serve tatras             # a preview in the browser
```

## What a kit holds

| Path | What it is |
|---|---|
| `manifest.json` | What the kit holds, and every other file's size and SHA-256 |
| `manifest.json.sig` | The signature, with `--sign` |
| `basemap.pmtiles` | The basemap, with the `sar` layer ([sar.md](sar.md)) |
| `basemap-search.idx` | Its names, for offline search ([search.md](search.md)) |
| `basemap-buildings.pmtiles` | Its building levels, with `--building-levels` |
| `terrain.pmtiles` | Elevation tiles, with `--dem` ([raster.md](raster.md)) |
| `contours.pmtiles` | Contour lines, with `--dem` |
| `style/` | An offline style pack: `style.json`, `fonts/`, the sprite and `LICENSE.md` |

The names, and the URLs in the style, are those of the QGIS plugin's team
packages ([qgis.md](qgis.md)), so an app that draws one draws the other. The
manifests differ.

The kit is built beside its place, as `<DIR>.part`, and renamed when it is
complete, so a stopped or failed `kit` leaves no half-written one. An existing
directory is never replaced. The same inputs and build give the same bytes.

## Options

`kit` takes `compile`'s options for the area, zooms, layers, languages, data
layers, change files and resources. It chooses the format (PMTiles) and the
schema (OpenMapTiles, which the style draws) itself. Its own options:

- `--dem <SOURCE>`: elevation, as [`dem`](raster.md) takes it: a GeoTIFF, a
  directory, a URL or a `.txt` list, with `,vertical=`, `,offset=` and
  `,priority=`. Repeat it for more sources. Without it the kit has no relief.
- `--dem copernicus-glo30`: the Copernicus GLO-30 model (30 m, worldwide),
  read from its [public bucket](https://registry.opendata.aws/copernicus-dem/)
  by range requests, only where the area is. Its credit goes into the archives
  and the style, which shows it in the map's corner, and its licence terms into
  `style/LICENSE.md`. It can stand under a finer local source:
  `--dem lidar.tif --dem copernicus-glo30`.
- `--blend <M>` fades the sources into each other; `--no-contours` keeps the
  hillshade only.
- `--no-sar` and `--no-search-index` leave those parts out.
- `--sign <FILE.key>` signs the kit. A kit can also be signed, or signed again
  by another key, later: `sign tatras/manifest.json --key other.key`.
- `--name` is the kit's name [default: the directory's].
- `--glyphs` and `--sprite` name a mirror for the fonts and icons, as for
  `style --offline`. With a mirror, a local extract, the datasets and local
  elevation, `kit` needs no network.
- `--base-url` is the URL the kit will have where it is used.

The style's URLs are relative: `pmtiles://basemap.pmtiles` to the kit, the
glyphs and sprite to `style/`. An app resolves them against the place it put
the kit. MapLibre Native wants absolute URLs, so for a fixed place give it,
for example `--base-url file:///sdcard/maps/tatras`.

## Checking a kit

`verify-kit` checks the signature over the manifest first, then every file
the manifest lists against its size and SHA-256. It exits with 1 when a file
is missing or changed, or the signature does not match. With `--trusted-key`
(repeatable), the kit must also be signed by one of those keys. An unsigned
kit passes without `--trusted-key`: its hashes find damage, not tampering.
Files the manifest does not list are named in a warning, as nothing vouches
for them.

## The manifest

```json
{
  "format": "osm-tile-compiler-kit",
  "version": 1,
  "generator": "osm-tile-compiler 0.8.0",
  "name": "tatras",
  "bounds": {"north": 49.35, "south": 49.15, "east": 20.25, "west": 19.7},
  "osmDataTimestamp": "2026-11-18T21:21:02Z",
  "omittedSources": [],
  "basemap": {"path": "basemap.pmtiles", "minZoom": 0, "maxZoom": 14, "tileFormat": "mvt", "sar": true},
  "searchIndex": "basemap-search.idx",
  "terrain": {"path": "terrain.pmtiles", "minZoom": 0, "maxZoom": 12, "encoding": "terrarium", "tileSize": 512},
  "contours": {"path": "contours.pmtiles", "minZoom": 9, "maxZoom": 14, "layer": "contour"},
  "style": {"path": "style/style.json"},
  "files": [{"path": "basemap-search.idx", "bytes": 81234, "sha256": "…"}]
}
```

A part the kit does not have is left out. Paths are relative to the kit, use
`/` and never leave it; a reader should refuse one that does, as
`KitManifest::read` does. There is no build time, which would make every
build differ. Readers ignore fields they don't know; `version` changes as
[formats.md](formats.md) says.

## From an app

- Rust: `KitRequest`, `run_kit` and `verify_kit`; `ServeRequest::add_kit`
  serves one.
- C ABI and worker: the jobs `kit` and `verify_kit` ([c-abi.md](c-abi.md)).
- Python: `kit` and `verify_kit`.

## Limits

- The style does not draw data layers (`--data`): add layers for them to
  `style.json` before signing, or in the app.
- An area too flat for a contour line has terrain without contours.
- Relief cannot cross the antimeridian.
- `serve` previews one kit at a time, as every kit's archives have the same
  names.
- A kit is updated by making a new one. `diff` and `apply` still work on its
  archives, but the manifest then no longer matches.
