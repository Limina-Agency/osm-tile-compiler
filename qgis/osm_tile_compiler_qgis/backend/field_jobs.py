# SPDX-License-Identifier: GPL-2.0-or-later
"""Requests and report helpers for the field-team jobs: applying OSM edits
made in GeoPackages written by ``osm-layers``.

Plain Python, no QGIS imports.
"""

import json
import os
import sqlite3
from datetime import datetime, timezone

#: The field-team job kinds, with a short description.
FIELD_KINDS = {
    "osm_edits": "Apply edits of OSM layers to an extract",
}

#: Operational tags of a field team: written into the local extract, never
#: into the upload change file.
FIELD_KEYS = ("field:status", "field:checked", "field:note", "field:team")

#: The values of ``field:status``.
FIELD_STATUSES = ("open", "closed", "blocked", "flooded", "damaged", "destroyed")

#: Tables ``osm-layers`` adds to a GeoPackage beside its layers.
SOURCE_TABLE = "otc_source"
ORIGINAL_TABLE = "otc_original"

#: Tables of a GeoPackage that are not layers to edit.
NOT_LAYERS = (SOURCE_TABLE, ORIGINAL_TABLE, "layer_styles")


def osm_edits_request(extract, edits, output, change_output=None, upload_change_output=None, dry_run=False):
    """``osm_edits``: the edits in ``edits`` (GeoPackages written by
    ``osm-layers`` from ``extract``, then edited) applied to ``extract`` as
    a new ``.osm.pbf`` at ``output``. ``change_output`` gets every change as
    an ``.osc`` (field tags included), ``upload_change_output`` the change
    to upload (no ``field:*`` tags) for JOSM. A dry run writes nothing and
    returns the report."""
    if not edits:
        raise ValueError("No edited GeoPackage")
    return {
        "extract": str(extract),
        "edits": [str(path) for path in edits],
        "output": str(output),
        "changeOutput": str(change_output) if change_output else None,
        "uploadChangeOutput": str(upload_change_output) if upload_change_output else None,
        "dryRun": True if dry_run else None,
    }


# --------------------------------------------------------------------------
# What an osm-layers GeoPackage says about itself


def _connect(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def has_source_table(path):
    """Whether ``path`` is a GeoPackage written by ``osm-layers`` with its
    ``otc_source`` table (so its layers can be edited and applied)."""
    path = str(path).split("|", 1)[0]
    if not path.lower().endswith(".gpkg") or not os.path.isfile(path):
        return False
    try:
        connection = _connect(path)
        try:
            row = connection.execute(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (SOURCE_TABLE,)
            ).fetchone()
        finally:
            connection.close()
    except sqlite3.Error:
        return False
    return row is not None


def read_source(path):
    """The ``otc_source`` table as a dict (values as text; ``filters`` as a
    list); empty when the file has none."""
    path = str(path).split("|", 1)[0]
    try:
        connection = _connect(path)
        try:
            rows = connection.execute("SELECT key, value FROM otc_source").fetchall()
        finally:
            connection.close()
    except sqlite3.Error:
        return {}
    source = {str(key): value for key, value in rows}
    if isinstance(source.get("filters"), str):
        try:
            source["filters"] = json.loads(source["filters"])
        except ValueError:
            pass
    return source


def original_geometries(path, layer):
    """``{(osm_type, osm_id): wkb}`` of a layer's features as written."""
    path = str(path).split("|", 1)[0]
    try:
        connection = _connect(path)
        try:
            rows = connection.execute(
                "SELECT osm_type, osm_id, geom FROM otc_original WHERE layer = ?", (layer,)
            ).fetchall()
        finally:
            connection.close()
    except sqlite3.Error:
        return {}
    return {(str(osm_type), int(osm_id)): bytes(geom) for osm_type, osm_id, geom in rows if geom is not None}


def _timestamp(value):
    """Seconds since the epoch from a number or an ISO 8601 time; None when
    it is neither."""
    if value is None:
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        pass
    text = str(value).strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        moment = datetime.fromisoformat(text)
    except ValueError:
        return None
    if moment.tzinfo is None:
        moment = moment.replace(tzinfo=timezone.utc)
    return moment.timestamp()


def extract_changes(source, extract=None):
    """Why the extract may differ from the one the layers were extracted
    from: a list of sentences, empty when it looks the same. ``source`` is
    ``read_source``'s dict; ``extract`` the path the edits are applied to
    (default: the one ``source`` names)."""
    reasons = []
    recorded = source.get("extract")
    extract = str(extract or recorded or "")
    if not extract:
        return ["The GeoPackage does not say which extract it came from."]
    if recorded and os.path.abspath(recorded) != os.path.abspath(extract):
        reasons.append(f"The layers were extracted from {recorded}, not {extract}.")
    if not os.path.isfile(extract):
        reasons.append(f"The extract {extract} does not exist.")
        return reasons
    stat = os.stat(extract)
    size = source.get("extract_size")
    if size not in (None, ""):
        try:
            if int(size) != stat.st_size:
                reasons.append(
                    f"The extract's size changed since the extraction ({int(size)} bytes then, {stat.st_size} now)."
                )
        except (TypeError, ValueError):
            pass
    then = _timestamp(source.get("extract_mtime"))
    if then is not None and abs(then - stat.st_mtime) > 2:
        reasons.append("The extract was modified after the layers were extracted.")
    return reasons


# --------------------------------------------------------------------------
# The report


def _count_text(counts):
    counts = counts or {}
    return ", ".join(f"{int(counts.get(kind, 0) or 0)} {kind}" for kind in ("nodes", "ways", "relations"))


def edits_summary(report):
    """The ``osm_edits`` report as lines of text for the log."""
    lines = []
    for title, key in (("Created", "created"), ("Modified", "modified"), ("Deleted", "deleted")):
        lines.append(f"{title}: {_count_text(report.get(key))}")
    skipped = report.get("skipped") or []
    if skipped:
        lines.append(f"Skipped {len(skipped)} feature(s):")
        for item in skipped:
            where = os.path.basename(str(item.get("file") or ""))
            what = f"{item.get('osmType') or 'new'} {item.get('osmId') if item.get('osmId') is not None else ''}"
            lines.append(f"  {where} {item.get('layer') or ''} {what.strip()}: {item.get('reason') or ''}".rstrip())
    conflicts = report.get("conflicts") or []
    if conflicts:
        lines.append(f"{len(conflicts)} conflict(s), the same object edited in several files:")
        for item in conflicts:
            files = ", ".join(os.path.basename(str(path)) for path in item.get("files") or [])
            lines.append(f"  {item.get('osmType')} {item.get('osmId')}: {files}")
    for title, key in (("Extract", "output"), ("Change file", "changeOutput"), ("Upload change", "uploadChangeOutput")):
        if report.get(key):
            lines.append(f"{title}: {report[key]}")
    return lines
