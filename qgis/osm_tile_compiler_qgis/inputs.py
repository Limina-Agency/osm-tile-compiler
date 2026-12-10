# SPDX-License-Identifier: GPL-2.0-or-later
"""What a run will use, listed before it runs: the OSM extract, the area and
zooms, which of the schema's layers are written, which supplemental
datasets are read or left out, the project layers that become tile layers,
elevation rasters, edits, and the files written, with warnings for what
would surprise (an empty layer, a layer outside the area, a dataset left
out, tiles QGIS cannot draw).

A ``Summary`` is built from values the caller has already worked out (the
QGIS side lives in ``layer_inputs``), so this module needs no QGIS and is
tested with plain Python. ``Summary.html()`` fills the preview panels;
``Summary.text()`` goes to the Processing log at the start of a run.

Plain Python, no QGIS imports.
"""

import html
import os
import re
import time

from .backend import jobs

# --------------------------------------------------------------------------
# What the plugin knows about the schemas and datasets

#: The OpenMapTiles schema's layers, in the archive's order, with what each
#: holds.
OPENMAPTILES_LAYERS = (
    ("water", "seas, lakes and rivers as areas"),
    ("waterway", "rivers, streams and canals as lines"),
    ("landcover", "forest, grass, sand, ice, wetland"),
    ("landuse", "residential, industrial, farmland, cemeteries"),
    ("mountain_peak", "peaks, volcanoes, saddles"),
    ("park", "national parks and protected areas"),
    ("boundary", "country and region borders"),
    ("aeroway", "runways, taxiways and aprons"),
    ("transportation", "roads, railways, paths, ferries"),
    ("building", "building footprints with heights"),
    ("water_name", "names of seas, lakes and rivers"),
    ("transportation_name", "road names and route numbers"),
    ("place", "countries, cities, towns, villages"),
    ("housenumber", "house numbers"),
    ("poi", "shops, amenities, tourism, transit stops"),
    ("aerodrome_label", "airport names and codes"),
)

#: The opt-in search-and-rescue layer of the OpenMapTiles schema.
SAR_LAYER = ("sar", "search and rescue: shelters, water points, helipads, field status")

#: The Shortbread schema's layers (the bundled shortbread.yml), in order.
SHORTBREAD_LAYERS = (
    "ocean water_polygons water_polygons_labels water_lines water_lines_labels dam_lines dam_polygons "
    "pier_lines pier_polygons boundaries boundary_labels place_labels land sites buildings addresses streets "
    "street_polygons street_labels streets_polygons_labels street_labels_points bridges aerialways ferries "
    "public_transport pois"
).split()

#: Supplemental datasets: name, what the basemap takes from them, and what
#: is missing without them.
DATASET_INFO = {
    "water_polygons": (
        "Ocean polygons",
        "the sea in the water layer",
        "no sea: coasts are drawn as land",
    ),
    "natural_earth": (
        "Natural Earth",
        "land cover, borders and lakes at zooms 0 to 6",
        "zooms 0 to 6 show only what OSM has there",
    ),
    "lake_centerlines": (
        "Lake centerlines",
        "where lake names are placed",
        "lake names sit at the lake's centre point",
    ),
}

#: The datasets each built-in schema reads.
SCHEMA_DATASETS = {
    "openmaptiles": ("water_polygons", "natural_earth", "lake_centerlines"),
    "shortbread": ("water_polygons",),
}

# States of an item, how they are marked in text and in the panel.
INCLUDED = "included"
LEFT_OUT = "left_out"
DOWNLOAD = "download"
INFO = "info"
WARNING = "warning"

_MARKS = {INCLUDED: "✓", LEFT_OUT: "–", DOWNLOAD: "↓", INFO: "•", WARNING: "!"}
_COLOURS = {INCLUDED: "#2e7d32", LEFT_OUT: "#8a8a8a", DOWNLOAD: "#1565c0", INFO: "#555555", WARNING: "#c25e00"}


# --------------------------------------------------------------------------
# The summary


class Item:
    """One line: a label, a detail, and a state."""

    __slots__ = ("label", "detail", "state")

    def __init__(self, label, detail="", state=INFO):
        self.label = str(label)
        self.detail = str(detail or "")
        self.state = state

    def __repr__(self):
        return f"Item({self.label!r}, {self.detail!r}, {self.state!r})"


class Section:
    """A titled group of items, with an optional count in the title and a
    note under it."""

    __slots__ = ("title", "items", "note", "compact")

    def __init__(self, title, items=None, note="", compact=False):
        self.title = title
        self.items = list(items or [])
        self.note = note
        #: Compact sections list their included items on one line and the
        #: left-out ones on another (the schema's layers).
        self.compact = compact

    def add(self, label, detail="", state=INFO):
        self.items.append(Item(label, detail, state))
        return self

    def count(self, state):
        return sum(1 for item in self.items if item.state == state)


class Summary:
    """What a run will use, as sections and warnings."""

    def __init__(self, title):
        self.title = title
        self.sections = []
        self.warnings = []
        self.errors = []

    def section(self, title, note="", compact=False):
        section = Section(title, note=note, compact=compact)
        self.sections.append(section)
        return section

    def append(self, section):
        if section is not None:
            self.sections.append(section)
        return section

    def warn(self, text):
        if text and text not in self.warnings:
            self.warnings.append(text)

    def error(self, text):
        """Something that stops the run (the dialog would refuse it)."""
        if text and text not in self.errors:
            self.errors.append(text)

    def find(self, title):
        for section in self.sections:
            if section.title == title:
                return section
        return None

    # ------------------------------------------------------------------

    def text(self):
        lines = [self.title]
        for error in self.errors:
            lines.append(f"✗ {error}")
        for warning in self.warnings:
            lines.append(f"! {warning}")
        for section in self.sections:
            lines.append(f"{section.title}:")
            if section.compact:
                included = [item.label for item in section.items if item.state == INCLUDED]
                left_out = [item.label for item in section.items if item.state == LEFT_OUT]
                if included:
                    lines.append(f"  ✓ {', '.join(included)}")
                if left_out:
                    lines.append(f"  – left out: {', '.join(left_out)}")
                rest = [item for item in section.items if item.state not in (INCLUDED, LEFT_OUT)]
            else:
                rest = section.items
            for item in rest:
                detail = f": {item.detail}" if item.detail else ""
                lines.append(f"  {_MARKS.get(item.state, '•')} {item.label}{detail}")
            if section.note:
                lines.append(f"  ({section.note})")
        return "\n".join(lines)

    def html(self):
        parts = ['<div style="font-size:small">']
        for error in self.errors:
            parts.append(f'<p style="color:#b00020;margin:2px 0"><b>✗ {_e(error)}</b></p>')
        if self.warnings:
            parts.append('<p style="margin:4px 0 2px 0"><b>Check before running</b></p><table>')
            for warning in self.warnings:
                parts.append(_row(WARNING, _e(warning), raw=True))
            parts.append("</table>")
        for section in self.sections:
            parts.append(f'<p style="margin:6px 0 2px 0"><b>{_e(section.title)}</b></p>')
            parts.append('<table cellspacing="0" cellpadding="1">')
            if section.compact:
                included = [item for item in section.items if item.state == INCLUDED]
                left_out = [item for item in section.items if item.state == LEFT_OUT]
                if included:
                    names = ", ".join(_tip(item) for item in included)
                    parts.append(_row(INCLUDED, names, raw=True))
                if left_out:
                    names = ", ".join(_tip(item) for item in left_out)
                    parts.append(_row(LEFT_OUT, "left out: " + names, raw=True))
                rest = [item for item in section.items if item.state not in (INCLUDED, LEFT_OUT)]
            else:
                rest = section.items
            for item in rest:
                text = f"<b>{_e(item.label)}</b>" if item.state != LEFT_OUT else _e(item.label)
                if item.detail:
                    text += f" <span style='color:#555555'>{_e(item.detail)}</span>"
                parts.append(_row(item.state, text, raw=True))
            parts.append("</table>")
            if section.note:
                parts.append(f'<p style="margin:0 0 0 14px;color:#555555"><i>{_e(section.note)}</i></p>')
        parts.append("</div>")
        return "".join(parts)


def _e(text):
    return html.escape(str(text), quote=True)


def _tip(item):
    if item.detail:
        return f"<span title='{_e(item.detail)}'>{_e(item.label)}</span>"
    return _e(item.label)


def _row(state, text, raw=False):
    mark = _MARKS.get(state, "•")
    colour = _COLOURS.get(state, "#555555")
    body = text if raw else _e(text)
    return (
        f"<tr><td valign='top' style='color:{colour};padding-right:4px'><b>{mark}</b></td>"
        f"<td valign='top'>{body}</td></tr>"
    )


# --------------------------------------------------------------------------
# Formatting


def file_size(size):
    """``1.2 GB``, ``340 MB``, ``12 KB``."""
    if size is None:
        return ""
    value = float(size)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if value < 1000 or unit == "TB":
            if unit == "B":
                return f"{int(value)} B"
            return f"{value:.1f} {unit}" if value < 10 else f"{value:.0f} {unit}"
        value /= 1000.0
    return f"{value:.0f} TB"


def count(value, noun, plural=None):
    """``1 feature``, ``1,204 features``."""
    plural = plural or noun + "s"
    return f"{value:,} {noun if value == 1 else plural}"


def zoom_range(low, high):
    if low is None and high is None:
        return ""
    if low == high:
        return f"zoom {low}"
    return f"zooms {low if low is not None else 0} to {high if high is not None else 14}"


def describe_bounds(box):
    """A request box as ``W 13.08, S 52.33, E 13.76, N 52.68`` with its size."""
    if not box:
        return ""
    west, south, east, north = box["west"], box["south"], box["east"], box["north"]
    return f"W {west:.4f}, S {south:.4f}, E {east:.4f}, N {north:.4f} ({_box_size(west, south, east, north)})"


def _box_size(west, south, east, north):
    import math

    middle = math.radians((south + north) / 2.0)
    width = abs(east - west) * 111.32 * math.cos(middle)
    height = abs(north - south) * 110.57
    if width < 1 and height < 1:
        return f"about {width * 1000:.0f} × {height * 1000:.0f} m"
    return f"about {width:,.0f} × {height:,.0f} km"


# --------------------------------------------------------------------------
# Sections


def extract_section(path=None, region=None, extract_dir=None, title="OSM data"):
    """Where the OSM data comes from: a file (with its size and date) or a
    Geofabrik region that is downloaded first."""
    section = Section(title)
    if path:
        if os.path.isfile(path):
            stat = os.stat(path)
            when = time.strftime("%Y-%m-%d", time.localtime(stat.st_mtime))
            section.add(os.path.basename(path), f"{file_size(stat.st_size)}, saved {when}; {path}", INCLUDED)
        else:
            section.add(os.path.basename(path), f"{path} does not exist", WARNING)
    elif region:
        where = f" into {extract_dir}" if extract_dir else ""
        section.add(
            f"Geofabrik region '{region}'",
            f"its latest extract is downloaded first{where} (kept for the next run)",
            DOWNLOAD,
        )
    else:
        section.add("No OSM extract or region chosen yet", "", WARNING)
    return section


def area_section(bounds=None, polygon=None, area_only=False, whole="the whole extract", min_zoom=None, max_zoom=None):
    """The area and zooms. ``polygon`` is a short description of the
    polygon layer (name and polygon count) or None."""
    section = Section("Area and zooms")
    if bounds:
        section.add("Extent", describe_bounds(bounds), INCLUDED)
    if polygon:
        section.add("Polygon", polygon, INCLUDED)
    if not bounds and not polygon:
        section.add("Area", whole, INFO)
    elif area_only:
        section.add(
            "Reads only the OSM data in and near the area",
            "faster; the lowest zooms show only what is near the area",
            INFO,
        )
    if min_zoom is not None or max_zoom is not None:
        low = 0 if min_zoom is None else min_zoom
        high = 14 if max_zoom is None else max_zoom
        section.add("Zooms", f"{low} to {high}" if low != high else str(low), INFO)
    return section


def schema_layer_names(schema, backend=None):
    """The tile layers of a schema (``openmaptiles``, ``shortbread`` or a
    YAML file's path), and their descriptions: ``[(name, description)]``.
    A YAML file's layers come from ``schema layers`` when the compiler has
    it, else from the file's ``- id:`` lines."""
    if not schema or schema == "openmaptiles":
        return list(OPENMAPTILES_LAYERS)
    if schema == "shortbread":
        return [(name, "") for name in SHORTBREAD_LAYERS]
    names = _cached_schema_layers(schema, backend)
    return [(name, "") for name in names]


_SCHEMA_CACHE = {}


def _cached_schema_layers(path, backend):
    try:
        stamp = os.stat(path).st_mtime_ns
    except OSError:
        return []
    key = (os.path.abspath(path), stamp)
    if key in _SCHEMA_CACHE:
        return _SCHEMA_CACHE[key]
    names = None
    cli = getattr(backend, "cli", None) if backend is not None else None
    if cli is not None and hasattr(cli, "command_output"):
        try:
            output = cli.command_output(["schema", "layers", path], timeout=20)
            names = [line.strip() for line in output.splitlines() if re.fullmatch(r"[A-Za-z0-9_:.-]+", line.strip())]
        except Exception:  # noqa: BLE001 - an older compiler or a broken schema: read the file instead
            names = None
    if not names:
        names = yaml_layer_ids(path)
    _SCHEMA_CACHE[key] = names
    return names


def yaml_layer_ids(path):
    """The ``id`` of each entry of a schema file's top-level ``layers:``
    list, read without a YAML parser."""
    try:
        with open(path, encoding="utf-8") as file:
            text = file.read()
    except (OSError, UnicodeDecodeError):
        return []
    names, inside, indent = [], False, None
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if re.match(r"^layers\s*:\s*$", line):
            inside = True
            continue
        if inside:
            if re.match(r"^[A-Za-z_]", line):
                break
            match = re.match(r"^(\s*)-\s+id\s*:\s*['\"]?([A-Za-z0-9_:.-]+)", line)
            if match and (indent is None or len(match.group(1)) == indent):
                indent = len(match.group(1))
                names.append(match.group(2))
    return names


def schema_section(schema, layers, only=None, exclude=None, sar=False, summary=None, title=None):
    """Which of the schema's layers the basemap will have. ``layers`` is
    ``schema_layer_names``'s list. Names in ``only``/``exclude`` that are not
    layers of the schema are warned about on ``summary``."""
    label = {"openmaptiles": "OpenMapTiles", "shortbread": "Shortbread", None: "OpenMapTiles"}.get(
        schema, os.path.basename(str(schema))
    )
    known = [name for name, _ in layers]
    only = [name for name in (only or []) if name]
    exclude = [name for name in (exclude or []) if name]
    section = Section(title or f"Basemap layers ({label} schema)", compact=True)
    for name, description in layers:
        if only:
            state = INCLUDED if name in only else LEFT_OUT
        else:
            state = LEFT_OUT if name in exclude else INCLUDED
        section.add(name, description, state)
    if schema in (None, "openmaptiles"):
        name, description = SAR_LAYER
        if sar:
            section.add(name, description, INCLUDED if not only or name in only else LEFT_OUT)
        known.append(name)
    unknown = [name for name in only + exclude if name not in known]
    if summary is not None:
        for name in unknown:
            summary.warn(f"'{name}' is not a layer of the {label} schema; it is ignored or refused.")
        if known and only and not any(item.state == INCLUDED for item in section.items):
            summary.warn("None of the basemap's layers is selected.")
    if not layers:
        section.add("The schema's layers could not be read", "the compiler checks the schema when it runs", WARNING)
    included = section.count(INCLUDED)
    section.title += f": {included} of {len(section.items)}"
    return section


def datasets_section(sources_dir, mode, schema=None, summary=None):
    """The supplemental datasets: read from ``sources_dir``, downloaded
    first, or left out. ``mode`` is ``present``, ``fetch`` or ``omit``."""
    section = Section("Supplemental datasets")
    used = SCHEMA_DATASETS.get(schema or "openmaptiles")
    missing = set(jobs.missing_datasets(sources_dir))
    left_out = []
    for dataset in jobs.DATASETS:
        name, gives, without = DATASET_INFO[dataset]
        if used is not None and dataset not in used:
            section.add(name, "not read by this schema", LEFT_OUT)
            continue
        if mode == "omit":
            section.add(name, f"left out: {without}", LEFT_OUT)
            if dataset == "water_polygons" and summary is not None:
                summary.warn("The ocean polygons are left out: coasts will be drawn as land.")
        elif dataset in missing and mode == "fetch":
            section.add(name, f"downloaded first: {gives}", DOWNLOAD)
        elif dataset in missing:
            section.add(name, f"left out, not downloaded yet: {without}", LEFT_OUT)
            left_out.append(name)
        else:
            section.add(name, gives, INCLUDED)
    if left_out and summary is not None:
        names = left_out[0] if len(left_out) == 1 else ", ".join(left_out[:-1]) + " and " + left_out[-1]
        verb = "is" if len(left_out) == 1 else "are"
        summary.warn(
            f"{names} {verb} not in the sources directory and will be left out. "
            "Choose to download missing datasets, or run Download supplemental datasets first."
        )
    notes = [f"Sources directory: {sources_dir}"]
    if used is None:
        notes.append("a custom schema reads those of these its sources name")
    section.note = "; ".join(notes)
    return section


def data_layers_section(layers, title="Project layers added as tile layers", summary=None, reserved=()):
    """The project layers that become tile layers. ``layers`` are the dicts
    ``layer_inputs.describe_vector_layer`` makes; ``reserved`` are tile
    layer names already taken (the schema's)."""
    section = Section(f"{title}: {len(layers)}" if layers else title)
    if not layers:
        section.add("None", "", LEFT_OUT)
        return section
    taken = set(reserved)
    for info in layers:
        tile = info["tile_layer"]
        parts = []
        if tile != info["name"]:
            parts.append(f"as '{tile}'")
        parts.append(info.get("geometry") or "geometry")
        features = info.get("features")
        if features is not None and features >= 0:
            parts.append(count(features, "feature"))
        in_area = info.get("features_in_area")
        if in_area is not None:
            parts.append(f"{in_area} in the area")
        zooms = zoom_range(info.get("min_zoom"), info.get("max_zoom"))
        parts.append(zooms or "the run's zooms")
        fields = info.get("fields") or []
        if fields:
            shown = ", ".join(fields[:6]) + (f" +{len(fields) - 6} more" if len(fields) > 6 else "")
            parts.append(f"{count(len(fields), 'attribute')}: {shown}")
        else:
            parts.append("no attributes")
        if info.get("crs"):
            parts.append(info["crs"])
        parts.append(info.get("read_as") or "")
        state = INCLUDED
        problems = list(info.get("problems") or [])
        if tile in taken:
            problems.append(f"its tile layer name '{tile}' is already a layer of the archive")
        if problems:
            state = WARNING
            if summary is not None:
                for problem in problems:
                    summary.warn(f"{info['name']}: {problem}.")
        section.add(info["name"], "; ".join(part for part in parts if part), state)
        for note in info.get("notes") or []:
            if summary is not None:
                summary.warn(f"{info['name']}: {note}.")
        taken.add(tile)
    return section


def rasters_section(rasters, title="Elevation rasters", summary=None):
    """Elevation rasters in priority order: dicts with ``name``, ``path``,
    ``crs``, ``size``, ``resolution``, ``problems``."""
    section = Section(f"{title}: {len(rasters)}" if rasters else title)
    if not rasters:
        section.add("None", "no terrain or contours", LEFT_OUT)
        return section
    for index, info in enumerate(rasters, 1):
        parts = [f"priority {index}"]
        for key in ("size", "resolution", "crs", "datum"):
            if info.get(key):
                parts.append(str(info[key]))
        if info.get("path"):
            parts.append(info["path"])
        problems = info.get("problems") or []
        for problem in problems:
            if summary is not None:
                summary.warn(f"{info['name']}: {problem}.")
        section.add(info["name"], "; ".join(parts), WARNING if problems else INCLUDED)
    return section


def files_section(paths, title, empty="None", summary=None, unsaved=()):
    """Input files such as OSM edit GeoPackages."""
    section = Section(f"{title}: {len(paths)}" if paths else title)
    if not paths:
        section.add(empty, "", LEFT_OUT)
        return section
    unsaved = set(unsaved)
    for path in paths:
        if not os.path.isfile(path):
            section.add(os.path.basename(path), f"{path} does not exist", WARNING)
            if summary is not None:
                summary.warn(f"{path} does not exist.")
        elif path in unsaved:
            section.add(os.path.basename(path), "has unsaved edits in the project", WARNING)
            if summary is not None:
                summary.warn(
                    f"{os.path.basename(path)} has unsaved edits: save them first, the compiler reads the file."
                )
        else:
            section.add(os.path.basename(path), f"{file_size(os.path.getsize(path))}; {path}", INCLUDED)
    return section


def output_item(path, tile_format="mvt", load=True, summary=None):
    """An Item for a tile archive the run writes, with how QGIS will show
    it."""
    if not path:
        return Item("Not chosen yet", "a temporary file is used", INFO)
    lower = str(path).lower()
    kind = "MBTiles" if lower.endswith(".mbtiles") else ("PMTiles" if lower.endswith(".pmtiles") else "file")
    detail = [kind, "MLT tiles" if tile_format == "mlt" else "MVT tiles"]
    if tile_format == "mlt":
        detail.append("QGIS cannot draw it")
        if summary is not None:
            summary.warn("MLT tiles cannot be drawn in QGIS; keep MVT for a basemap you want to see here.")
    elif load:
        detail.append("opens in the project" if kind == "MBTiles" else "opens in the project through a local server")
    state = INFO
    if os.path.exists(path):
        detail.append("exists already: the compiler does not overwrite it")
        state = WARNING
        if summary is not None:
            summary.warn(f"{os.path.basename(path)} exists already; choose another file or delete it.")
    item = Item(os.path.basename(path), "; ".join(detail) + f"; {path}", state)
    return item
