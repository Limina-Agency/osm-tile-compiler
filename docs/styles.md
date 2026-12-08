# Style blocks

A style block says how one tile layer is drawn: fills, lines, circles and
labels, with colours that may follow an attribute. The same blocks are
written in two places:

- the `style` key of a layer in a [YAML schema](schemas.md#style-blocks), for
  the layers the schema makes;
- a *layer styles file*, for data layers (`compile --data`, `data-tiles`) and
  overlays.

`style` turns them into MapLibre layers and into a QGIS style (QML), drawn
after the basemap's:

```sh
osm-tile-compiler style field.pmtiles --schema-file field.yml > style.json
osm-tile-compiler style field.mbtiles --format qml --schema-file field.yml \
  --layer-styles teams.yml --output field.qml
```

## A layer styles file

```yaml
layers:
  - id: segments              # the tile layer
    style:                    # one rule, or a list of rules drawn in order
      when: {status: [assigned, active]}
      minzoom: 10
      maxzoom: 24
      fill:   {color: "#ff000040", opacity: 0.25, outline: "#ff0000"}
      line:   {color: "#ff0000", width: 1.5, dash: [4, 2], opacity: 1}
      circle: {color: "#0000ff", radius: 5, stroke: "#ffffff", strokeWidth: 1, opacity: 1}
      label:  {text: "{name} {team}", size: 12, color: "#333333", halo: "#ffffff", minzoom: 13, placement: point}
  - id: teams
    style:
      - when: {kind: base}
        circle: {color: {steps: size, stops: [[0, "#90be6d"], [10, "#f94144"]]}, radius: 8}
      - label: {text: "Team {name}"}
```

The file has one key, `layers`, a list of entries with an `id` (the tile
layer) and a `style`. In a schema the `style` key sits on the layer itself.

## A rule

A `style` is a rule (a map) or a list of rules. Each rule may have:

| Key | Value |
| --- | --- |
| `when` | A map of attribute to a value or a list of values. A feature is drawn when every attribute's value is one of those listed. Values compare as text, so `status: 3` matches the number 3 and the text `"3"`. |
| `minzoom` | The first zoom drawn, 0 to 24. |
| `maxzoom` | The first zoom no longer drawn, 0 to 24, above `minzoom`, as MapLibre's `maxzoom`. |
| `fill` | Draws polygons. |
| `line` | Draws lines, and the outlines of polygons when the rule has no `fill`. |
| `circle` | Draws points. |
| `label` | Labels any feature. |

A rule draws at least one of `fill`, `line`, `circle` and `label`.

| Block | Keys |
| --- | --- |
| `fill` | `color` (required), `opacity` (0 to 1, default 1), `outline` (a colour, 1 pixel) |
| `line` | `color` (required), `width` (pixels, default 1), `dash` (dash and gap lengths in line widths, as MapLibre's `line-dasharray`), `opacity` |
| `circle` | `color` (required), `radius` (pixels, default 4), `stroke` (a colour), `strokeWidth` (pixels, default 1 with a stroke), `opacity` |
| `label` | `text` (required), `size` (pixels, default 12), `color` (default `#333333`), `halo` (default `#ffffff`), `minzoom`, `placement` (`point`, the default, or `line` to follow lines) |

A label's `text` names attributes in braces: `"{name} {team}"`. A missing
attribute is empty. `{{` and `}}` are literal braces. Labels go below the
layer's circles when the layer has any, and are centred otherwise.

## Colours

A colour is one of:

- `"#rrggbb"` or `"#rrggbbaa"` (alpha last; quote it in YAML, since `#`
  starts a comment);
- by category: `{match: ATTR, values: {a: "#..", b: "#.."}, else: "#.."}`.
  The attribute's value as text picks the colour, so write numeric categories
  as quoted keys (`"25": "#.."`). Without `else`, or with a transparent one,
  other values are not drawn;
- by range: `{steps: ATTR, stops: [[0, "#.."], [10, "#.."]]}`. A value takes
  the colour of the highest stop it reaches (value >= stop). The stops must
  rise. Values below the first stop, and features without the attribute
  (read as 0), take the first stop's colour.

Every key is checked. An unknown key, a malformed colour or a number out of
range is an error that names where it is, such as
`styles.yml: layers[0].style[1].line: unknown key 'colour'; the keys are color, width, dash, opacity`.

## What `style` writes

### MapLibre

Each rule becomes up to four layers, `fill`, `line`, `circle` and `symbol`,
named `<layer>-<rule>-<fill|line|circle|label>` (`styles-<layer>-...` for a
layer styles file), with a geometry-type filter (`["match",
["geometry-type"], ...]`) and the rule's `when` as `to-string` comparisons.
Category colours are `match` expressions and ranges `step` expressions over
`to-number`. A set of blocks draws its fills, lines and circles in order,
then its labels, so that no later fill covers a label. The schema's blocks
come after the basemap's layers, and the layer styles' after those.

### QGIS

QGIS vector tile layers have one kind of renderer, a list of styles each with
a layer, a geometry type, a filter and zooms. A colour by category becomes
one style per category (`segments 0 fill: active`), a colour by range one per
range (`notes 0 line: 0 to 3`), as QGIS's categorized and graduated renderers
list them, and `when` is each style's filter, as in a rule-based renderer.
Colours that vary besides it (an outline, a stroke, a label's colour or
halo) are data-defined. A line without a fill is also drawn on polygon
outlines; dashes are converted to pixels. Labels get a style per geometry
type: centred on points and polygons, horizontal over lines, or curved
along lines with `placement: line`. QGIS's `max-zoom` is the last zoom
drawn, one below `maxzoom`.

## The style request

The `style` job (`run_style`, `StyleRequest`) takes:

| Field | CLI | |
| --- | --- | --- |
| `customSchema` | `--schema-file FILE` | The archive's YAML schema. Its layers' blocks follow the basemap's. Without OpenMapTiles' `transportation` layer (or, for QML, Shortbread's `streets`), the archive is not a basemap and the style holds only the blocks. |
| `layerStyles` | `--layer-styles FILE` | A layer styles file, drawn after everything else. For a local archive whose metadata lists no basemap roads layer (an archive of data layers alone), the style holds only these. |
| `layerStylesArchive` | `--layer-styles-archive URL` | MapLibre only: the archive the layer styles' layers are in, when it is not `archive`, such as an overlay beside the basemap. Its layers get a source of their own, `layer-styles`. A QML styles one archive, so write the overlay's QML with the overlay as the archive. |

The report adds `basemap` (whether the basemap's styles are drawn) and
`blockStyles` (how many styles the blocks gave) to `styles`. The schema's
data files need not exist where the style is written. `--offline` style packs
do not take blocks yet.
