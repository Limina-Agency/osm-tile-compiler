# SPDX-License-Identifier: GPL-2.0-or-later
"""Team packages: one folder with everything a field team needs offline.

``PackageBuilder`` runs the compiler jobs that make it, in this order:

1. ``fetch_extract`` (a Geofabrik region) and ``pbf_info`` (the extract's date)
2. ``osm_edits``: the team's edited OSM layers applied to the extract
3. ``compile_basemap``: ``basemap.pmtiles`` (OSM, the ``sar`` layer and the
   basemap's data layers)
4. ``compile_data_layers``: ``overlay.pmtiles`` (the overlay layers)
5. ``dem`` and ``contours``: ``terrain.pmtiles`` and ``contours.pmtiles``
6. ``write_style_pack`` and ``style``: ``style/`` for MapLibre apps, with
   relief and the layer styles
7. MBTiles copies and QML styles for QGIS and QField in ``qgis/``
8. ``manifest.json`` (and ``README.txt``)

Each group of outputs records a fingerprint of its inputs in the manifest;
a group whose inputs did not change since the last build is kept, so a
re-run after changing only the overlay rebuilds only ``overlay.pmtiles``,
the styles and the manifest. Everything is written to a staging folder and
moved into place when every step succeeded, so a failed or cancelled build
leaves the previous package as it was.

Plain Python, no QGIS imports: the Processing algorithm gathers the inputs
(project layers, areas) and runs this on its worker thread.
"""

import datetime
import hashlib
import json
import os
import shutil
import time

from .backend import jobs, pmtiles
from .backend.errors import BackendError

MANIFEST = "manifest.json"
MANIFEST_FORMAT = "osm-tile-compiler-team-package"
MANIFEST_VERSION = 1
STAGING = ".building"
BASEMAP = "basemap.pmtiles"
OVERLAY = "overlay.pmtiles"
TERRAIN = "terrain.pmtiles"
CONTOURS = "contours.pmtiles"
STYLE_DIR = "style"
QGIS_DIR = "qgis"
LAYER_STYLES = "layer-styles.yml"
AREA = "area.geojson"
README = "README.txt"
#: The style pack's glyph and sprite URLs, relative to its style.json.
PACK_GLYPHS = "fonts/{fontstack}/{range}.pbf"
PACK_SPRITE = "sprite"
#: The MapLibre style source that the overlay's layers are moved to.
OVERLAY_SOURCE = "overlay"
#: How the QGIS copies are made.
MBTILES_MODES = ("convert", "compile", "none")


class PackageError(BackendError):
    """A package input is missing or does not fit."""


def file_fingerprint(path):
    """What identifies a file's version without reading it."""
    try:
        stat = os.stat(path)
    except OSError:
        return [str(path), None, None]
    return [os.path.abspath(str(path)), stat.st_size, stat.st_mtime_ns]


def fingerprint(value):
    """A short hash of a JSON-able value."""
    text = json.dumps(value, sort_keys=True, ensure_ascii=False, default=str)
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:20]


def read_manifest(folder):
    path = os.path.join(str(folder), MANIFEST)
    try:
        with open(path, encoding="utf-8") as file:
            manifest = json.load(file)
    except (OSError, ValueError):
        return None
    if not isinstance(manifest, dict) or manifest.get("format") != MANIFEST_FORMAT:
        return None
    return manifest


def attach_overlay(style, overlay_url, overlay_layers, basemap_layers=()):
    """Moves the style's layers that draw an overlay tile layer to an
    ``overlay`` source for ``overlay_url``: the compiler styles every layer
    of the layer styles file against the archive it is given (the
    basemap). Returns the number of layers moved."""
    overlay_layers = set(overlay_layers) - set(basemap_layers)
    if not overlay_layers:
        return 0
    sources = style.setdefault("sources", {})
    sources[OVERLAY_SOURCE] = {"type": "vector", "url": overlay_url}
    moved = 0
    for layer in style.get("layers", []):
        if layer.get("source-layer") in overlay_layers and layer.get("source") != OVERLAY_SOURCE:
            layer["source"] = OVERLAY_SOURCE
            moved += 1
    return moved


class PackageInputs:
    """What a package is made of. Paths are strings; the data layer lists
    are ``dataLayers`` entries (see ``jobs.data_layer``); ``*_hash`` are
    fingerprints of the layers' contents, which the caller computes (it
    can read the project's layers)."""

    def __init__(self, folder, **values):
        self.folder = str(folder)
        self.name = values.pop("name", None) or os.path.basename(os.path.normpath(self.folder))
        self.extract = values.pop("extract", None)
        self.region = values.pop("region", None)
        self.bounds = values.pop("bounds", None)
        self.polygon = values.pop("polygon", None)
        self.basemap_layers = list(values.pop("basemap_layers", None) or [])
        self.basemap_layers_hash = values.pop("basemap_layers_hash", None)
        self.overlay_layers = list(values.pop("overlay_layers", None) or [])
        self.overlay_layers_hash = values.pop("overlay_layers_hash", None)
        self.edits = [str(path) for path in values.pop("edits", None) or []]
        self.dem_sources = list(values.pop("dem_sources", None) or [])
        self.blend_width = values.pop("blend_width", None)
        self.contours = bool(values.pop("contours", True))
        self.contour_interval = values.pop("contour_interval", None)
        self.terrain_3d = bool(values.pop("terrain_3d", False))
        self.dem_encoding = values.pop("dem_encoding", "terrarium")
        self.layer_styles = values.pop("layer_styles", None)
        self.sar = bool(values.pop("sar", True))
        self.min_zoom = values.pop("min_zoom", None)
        self.max_zoom = values.pop("max_zoom", None)
        self.languages = values.pop("languages", None)
        self.sources_dir = values.pop("sources_dir", None)
        self.omit_sources = values.pop("omit_sources", None)
        self.sources_policy = values.pop("sources_policy", None)
        self.temp_dir = values.pop("temp_dir", None)
        self.mbtiles = values.pop("mbtiles", "convert")
        self.readme = bool(values.pop("readme", True))
        self.overlay_only = bool(values.pop("overlay_only", False))
        self.style_languages = values.pop("style_languages", None)
        if values:
            raise TypeError(f"unknown package inputs: {', '.join(sorted(values))}")
        if self.mbtiles not in MBTILES_MODES:
            raise PackageError(f"MBTiles copies are one of {', '.join(MBTILES_MODES)}")

    def polygon_json(self):
        if not self.polygon:
            return None
        with open(self.polygon, encoding="utf-8") as file:
            return json.load(file)

    def fingerprints(self):
        """One fingerprint per group of outputs."""
        area = {"bounds": self.bounds, "polygon": self.polygon_json()}
        basemap = {
            "extract": file_fingerprint(self.extract) if self.extract else None,
            "region": self.region,
            "edits": [file_fingerprint(path) for path in self.edits],
            "area": area,
            "layers": [entry.get("layer") for entry in self.basemap_layers],
            "layersHash": self.basemap_layers_hash,
            "zooms": [self.min_zoom, self.max_zoom],
            "languages": self.languages,
            "sar": self.sar,
            "omit": self.omit_sources,
        }
        overlay = {
            "area": area,
            "layers": [
                [entry.get("layer"), entry.get("min_zoom"), entry.get("max_zoom")] for entry in self.overlay_layers
            ],
            "layersHash": self.overlay_layers_hash,
        }
        terrain = {
            "area": area,
            "sources": [dict(source, file=file_fingerprint(source["path"])) for source in self.dem_sources],
            "blend": self.blend_width,
            "contours": self.contours,
            "interval": self.contour_interval,
            "encoding": self.dem_encoding,
        }
        return {"basemap": fingerprint(basemap), "overlay": fingerprint(overlay), "terrain": fingerprint(terrain)}


class PackageBuilder:
    """Builds the package ``inputs`` describe with ``backend`` (anything
    with ``supports(kind)``, ``capabilities()``, ``run(kind, request,
    progress, cancelled)``).

    ``run_job(kind, request)`` runs one job and returns its result (the
    Processing algorithm passes one that reports progress and cancel);
    ``on_step(index, total, label)`` is told before each step; ``log(text)``
    gets notes; ``cancelled()`` stops the copies made here."""

    def __init__(self, backend, inputs, run_job=None, on_step=None, log=None, cancelled=None, progress=None):
        self.backend = backend
        self.inputs = inputs
        self.run_job = run_job or (lambda kind, request: backend.run(kind, request))
        self.on_step = on_step or (lambda index, total, label: None)
        self.log = log or (lambda text: None)
        self.cancelled = cancelled or (lambda: False)
        self.progress = progress or (lambda fraction: None)
        self.folder = inputs.folder
        self.staging = os.path.join(self.folder, STAGING)
        self.previous = read_manifest(self.folder)
        self.fingerprints = inputs.fingerprints()
        self.status = {}
        self.reports = {}
        self.extract = inputs.extract
        self._plan = None

    # ------------------------------------------------------------------
    # Paths

    def final(self, name):
        return os.path.join(self.folder, name)

    def staged(self, name):
        return os.path.join(self.staging, name)

    def current(self, name):
        """The staged file when this build wrote one, else the package's."""
        staged = self.staged(name)
        return staged if os.path.exists(staged) else self.final(name)

    # ------------------------------------------------------------------
    # What to build

    def _unchanged(self, group, *files):
        previous = (self.previous or {}).get("inputs") or {}
        return previous.get(group) == self.fingerprints[group] and all(os.path.exists(self.final(f)) for f in files)

    def decide(self):
        """Which groups of outputs this build makes (``built``), keeps
        (``kept``), leaves out or removes."""
        inputs = self.inputs
        if inputs.overlay_only:
            if self.previous is None or not os.path.exists(self.final(BASEMAP)):
                raise PackageError(
                    "'Overlay only' rebuilds the overlay of an existing package; "
                    f"{self.folder} has no package yet (no manifest.json or basemap.pmtiles)"
                )
            if not inputs.overlay_layers:
                raise PackageError("'Overlay only' needs overlay layers")
            if not self._unchanged("basemap", BASEMAP):
                self.log("Overlay only: the basemap's inputs changed but the basemap is kept as it is.")
        status = {}
        if inputs.overlay_only or self._unchanged("basemap", BASEMAP):
            status["basemap"] = "kept"
        else:
            if not inputs.extract and not inputs.region:
                raise PackageError("Give an OSM extract or a Geofabrik region")
            status["basemap"] = "built"
        if not inputs.overlay_layers:
            status["overlay"] = "none"
        elif not inputs.overlay_only and self._unchanged("overlay", OVERLAY):
            status["overlay"] = "kept"
        else:
            status["overlay"] = "built"
        terrain_files = [TERRAIN] + ([CONTOURS] if inputs.contours else [])
        if inputs.overlay_only:
            status["terrain"] = "kept" if os.path.exists(self.final(TERRAIN)) else "none"
        elif not inputs.dem_sources:
            status["terrain"] = "none"
        elif self._unchanged("terrain", *terrain_files):
            status["terrain"] = "kept"
        else:
            status["terrain"] = "built"
        self.status = status
        return status

    def plan(self):
        """The steps this build runs, in order, as ``(step, label)``."""
        if self._plan is not None:
            return self._plan
        status = self.decide()
        inputs = self.inputs
        steps = []
        if status["basemap"] == "built":
            if inputs.region and not inputs.extract:
                steps.append(("fetch_extract", f"Downloading the extract of {inputs.region}"))
            if self.backend.supports("pbf_info"):
                steps.append(("pbf_info", "Reading the extract's header"))
            if inputs.edits:
                steps.append(("osm_edits", "Applying the team's OSM edits"))
            steps.append(("compile_basemap", "Compiling the basemap"))
        if status["overlay"] == "built":
            steps.append(("compile_data_layers", "Compiling the overlay"))
        if status["terrain"] == "built":
            steps.append(("dem", "Making terrain tiles"))
            if inputs.contours:
                steps.append(("contours", "Tracing contour lines"))
        if status["basemap"] == "built" or not os.path.isdir(self.final(STYLE_DIR)):
            steps.append(("write_style_pack", "Writing the offline style pack"))
        steps.append(("style", "Writing the MapLibre style"))
        if inputs.mbtiles != "none":
            steps.append(("mbtiles", "Writing MBTiles copies for QGIS and QField"))
            steps.append(("qml", "Writing QGIS styles"))
        steps.append(("manifest", "Writing the manifest"))
        self._plan = steps
        return steps

    def check_kinds(self):
        """Raises ``PackageError`` naming the jobs the plan needs that the
        compiler does not offer."""
        needed = {
            "fetch_extract": ["fetch_extract"],
            "osm_edits": ["osm_edits"],
            "compile_basemap": ["compile_basemap"],
            "compile_data_layers": ["compile_data_layers"],
            "dem": ["dem"],
            "contours": ["contours"],
            "write_style_pack": ["write_style_pack"],
            "style": ["style"],
            "qml": ["style"],
        }
        missing = []
        for step, _label in self.plan():
            for kind in needed.get(step, []):
                if not self.backend.supports(kind) and kind not in missing:
                    missing.append(kind)
        if missing:
            version = self.backend.capabilities().version or "?"
            raise PackageError(
                f"The installed osm-tile-compiler {version} does not offer the job(s) {', '.join(missing)} "
                "this package needs; update the compiler or leave out what needs them."
            )

    # ------------------------------------------------------------------
    # Running

    def build(self):
        """Runs the plan; returns the manifest written."""
        started = time.monotonic()
        steps = self.plan()
        self.check_kinds()
        os.makedirs(self.folder, exist_ok=True)
        shutil.rmtree(self.staging, ignore_errors=True)
        os.makedirs(self.staging)
        try:
            for index, (step, label) in enumerate(steps):
                self.on_step(index, len(steps), label)
                if step == "manifest":
                    self._commit()
                    manifest = self._manifest(time.monotonic() - started)
                else:
                    getattr(self, "_step_" + step)()
        finally:
            shutil.rmtree(self.staging, ignore_errors=True)
        return manifest

    def _job(self, kind, request):
        result = self.run_job(kind, request)
        self.reports[kind] = result
        return result

    def _step_fetch_extract(self):
        directory = os.path.join(self.inputs.sources_dir or self.folder, "extracts")
        result = self._job("fetch_extract", {"directory": directory, "area": self.inputs.region})
        self.extract = result["path"]

    def _step_pbf_info(self):
        try:
            self.reports["pbf_info"] = self.run_job("pbf_info", jobs.pbf_info_request(self.extract))
        except BackendError as error:
            self.log(f"Could not read the extract's header: {error}")

    def _step_osm_edits(self):
        edited = os.path.join(self.staging, "work", "edited.osm.pbf")
        os.makedirs(os.path.dirname(edited), exist_ok=True)
        report = self._job("osm_edits", jobs.osm_edits_request(self.extract, self.inputs.edits, edited))
        for conflict in (report or {}).get("conflicts") or []:
            self.log(f"Conflicting edits of {conflict.get('osmType')} {conflict.get('osmId')}: {conflict.get('files')}")
        skipped = (report or {}).get("skipped") or []
        if skipped:
            self.log(f"{len(skipped)} edits were skipped; see the manifest")
        self.compile_input = edited

    def _basemap_request(self, output):
        inputs = self.inputs
        return jobs.compile_request(
            getattr(self, "compile_input", None) or self.extract,
            output,
            inputs.sources_dir or self.staging,
            inputs.temp_dir or self.staging,
            sources_policy=inputs.sources_policy,
            omit_sources=inputs.omit_sources,
            area_bounds=inputs.bounds,
            polygon=inputs.polygon,
            min_zoom=inputs.min_zoom,
            max_zoom=inputs.max_zoom,
            languages=inputs.languages,
            sar=inputs.sar,
            data_layers=inputs.basemap_layers or None,
            name=inputs.name,
        )

    def _step_compile_basemap(self):
        self._job("compile_basemap", self._basemap_request(self.staged(BASEMAP)))

    def _overlay_request(self, output):
        return jobs.compile_data_layers_request(
            self.inputs.overlay_layers,
            output,
            min_zoom=self.inputs.min_zoom,
            max_zoom=self.inputs.max_zoom,
            area_bounds=self.inputs.bounds,
            name=f"{self.inputs.name} overlay",
        )

    def _step_compile_data_layers(self):
        self._job("compile_data_layers", self._overlay_request(self.staged(OVERLAY)))

    def _dem_request(self, output):
        return jobs.dem_request(
            self.inputs.dem_sources,
            output,
            encoding=self.inputs.dem_encoding,
            area_bounds=self.inputs.bounds,
            blend_width=self.inputs.blend_width,
            name=f"{self.inputs.name} terrain",
        )

    def _contours_request(self, output):
        return jobs.contours_request(
            self.inputs.dem_sources,
            output,
            interval=self.inputs.contour_interval,
            area_bounds=self.inputs.bounds,
            blend_width=self.inputs.blend_width,
            name=f"{self.inputs.name} contours",
        )

    def _step_dem(self):
        self._job("dem", self._dem_request(self.staged(TERRAIN)))

    def _step_contours(self):
        self._job("contours", self._contours_request(self.staged(CONTOURS)))

    def _step_write_style_pack(self):
        self._job(
            "write_style_pack",
            jobs.style_pack_request(
                self.staged(STYLE_DIR),
                f"pmtiles://{BASEMAP}",
                archive_file=self.current(BASEMAP),
                languages=self.inputs.style_languages,
                sar=self.inputs.sar,
            ),
        )

    def has(self, group):
        return self.status.get(group) in ("built", "kept")

    def _layer_styles(self):
        """The package's layer styles file, copied into the staging folder;
        None when there is none."""
        if self.inputs.layer_styles:
            target = self.staged(LAYER_STYLES)
            if not os.path.exists(target):
                shutil.copyfile(self.inputs.layer_styles, target)
            return target
        return None

    def _relief(self):
        if not self.has("terrain"):
            return None
        contours = os.path.exists(self.current(CONTOURS))
        return jobs.relief(
            dem_url=f"pmtiles://{TERRAIN}",
            encoding=self.inputs.dem_encoding,
            terrain=self.inputs.terrain_3d,
            contours_url=f"pmtiles://{CONTOURS}" if contours else None,
        )

    def _step_style(self):
        style_dir = self.staged(STYLE_DIR)
        if not os.path.isdir(style_dir):
            # Keep the package's fonts and sprite; rewrite its style.json.
            shutil.copytree(self.final(STYLE_DIR), style_dir)
        output = os.path.join(style_dir, "style.json")
        self._job(
            "style",
            jobs.style_request(
                f"pmtiles://{BASEMAP}",
                output=output,
                glyphs=PACK_GLYPHS,
                sprite=PACK_SPRITE,
                sar=self.inputs.sar,
                relief=self._relief(),
                layer_styles=self._layer_styles(),
            ),
        )
        if self.has("overlay") and os.path.isfile(output):
            with open(output, encoding="utf-8") as file:
                style = json.load(file)
            basemap_names = [entry.get("layer") for entry in self.inputs.basemap_layers]
            overlay_names = [entry.get("layer") for entry in self.inputs.overlay_layers] or pmtiles.vector_layer_names(
                self.current(OVERLAY)
            )
            attach_overlay(style, f"pmtiles://{OVERLAY}", overlay_names, basemap_names)
            with open(output, "w", encoding="utf-8") as file:
                json.dump(style, file, ensure_ascii=False, indent=1)

    def _mbtiles_jobs(self):
        """``(archive, mbtiles, group, compile request maker)`` for each copy."""
        copies = [(BASEMAP, "basemap.mbtiles", "basemap", self._basemap_request)]
        if self.has("overlay"):
            copies.append((OVERLAY, "overlay.mbtiles", "overlay", self._overlay_request))
        if self.has("terrain") and os.path.exists(self.current(CONTOURS)):
            copies.append((CONTOURS, "contours.mbtiles", "terrain", self._contours_request))
        return copies

    def _step_mbtiles(self):
        os.makedirs(self.staged(QGIS_DIR), exist_ok=True)
        copies = self._mbtiles_jobs()
        for index, (archive, name, group, make_request) in enumerate(copies):
            relative = os.path.join(QGIS_DIR, name)
            if self.status.get(group) == "kept" and os.path.exists(self.final(relative)):
                continue
            target = self.staged(relative)
            if self.inputs.mbtiles == "compile" and self.status.get(group) == "built":
                kind = {"basemap": "compile_basemap", "overlay": "compile_data_layers", "terrain": "contours"}[group]
                request = make_request(target)
                if kind == "compile_basemap":
                    request["format"] = "mbtiles"
                self._job(kind, request)
            else:

                def progress(fraction, index=index):
                    self.progress((index + fraction) / len(copies))

                pmtiles.to_mbtiles(self.current(archive), target, progress=progress, cancelled=self.cancelled)

    def _step_qml(self):
        layer_styles = self._layer_styles()
        for archive, name, group, _maker in self._mbtiles_jobs():
            if group == "terrain":
                continue
            mbtiles = self.current(os.path.join(QGIS_DIR, name))
            output = self.staged(os.path.join(QGIS_DIR, os.path.splitext(name)[0] + ".qml"))
            os.makedirs(os.path.dirname(output), exist_ok=True)
            try:
                self._job(
                    "style",
                    jobs.style_request(
                        mbtiles,
                        output=output,
                        style_format="qml",
                        sar=self.inputs.sar if group == "basemap" else False,
                        layer_styles=layer_styles,
                    ),
                )
            except BackendError as error:
                self.log(f"No QGIS style for {name}: {error}")

    # ------------------------------------------------------------------
    # Committing

    def _stale(self):
        """Package files of groups this build leaves out."""
        stale = []
        if self.status.get("overlay") == "none":
            stale += [OVERLAY, os.path.join(QGIS_DIR, "overlay.mbtiles"), os.path.join(QGIS_DIR, "overlay.qml")]
        if self.status.get("terrain") == "none":
            stale += [TERRAIN, CONTOURS, os.path.join(QGIS_DIR, "contours.mbtiles")]
        if self.status.get("terrain") == "built" and not self.inputs.contours:
            stale += [CONTOURS, os.path.join(QGIS_DIR, "contours.mbtiles")]
        if not self.inputs.layer_styles:
            stale.append(LAYER_STYLES)
        if self.inputs.mbtiles == "none":
            stale.append(QGIS_DIR)
        if not self.inputs.readme:
            stale.append(README)
        return stale

    def _commit(self):
        """Moves what this build wrote into the package."""
        shutil.rmtree(os.path.join(self.staging, "work"), ignore_errors=True)
        if self.inputs.polygon:
            shutil.copyfile(self.inputs.polygon, self.staged(AREA))
        for name in self._stale():
            path = self.final(name)
            if os.path.isdir(path):
                shutil.rmtree(path)
            elif os.path.exists(path):
                os.remove(path)
        for root, _dirs, files in os.walk(self.staging):
            relative_root = os.path.relpath(root, self.staging)
            if relative_root == STYLE_DIR or relative_root.startswith(STYLE_DIR + os.sep):
                continue
            for name in files:
                source = os.path.join(root, name)
                target = os.path.join(self.folder, os.path.relpath(source, self.staging))
                os.makedirs(os.path.dirname(target), exist_ok=True)
                os.replace(source, target)
        style_dir = self.staged(STYLE_DIR)
        if os.path.isdir(style_dir):
            shutil.rmtree(self.final(STYLE_DIR), ignore_errors=True)
            os.replace(style_dir, self.final(STYLE_DIR))

    def _files(self):
        files = []
        for root, dirs, names in os.walk(self.folder):
            dirs[:] = sorted(d for d in dirs if d != STAGING and not (root == self.folder and d == "extracts"))
            for name in sorted(names):
                if root == self.folder and name in (MANIFEST,):
                    continue
                path = os.path.join(root, name)
                relative = os.path.relpath(path, self.folder).replace(os.sep, "/")
                if relative.startswith(STYLE_DIR + "/fonts/"):
                    continue
                files.append({"path": relative, "bytes": os.path.getsize(path)})
        fonts = os.path.join(self.folder, STYLE_DIR, "fonts")
        if os.path.isdir(fonts):
            size = sum(os.path.getsize(os.path.join(r, n)) for r, _d, ns in os.walk(fonts) for n in ns)
            files.append({"path": f"{STYLE_DIR}/fonts/", "bytes": size})
        return sorted(files, key=lambda entry: entry["path"])

    def _edits_summary(self):
        report = self.reports.get("osm_edits")
        if report is None:
            return (self.previous or {}).get("edits") if self.status.get("basemap") == "kept" else None
        return {
            "files": [os.path.basename(path) for path in self.inputs.edits],
            "created": report.get("created"),
            "modified": report.get("modified"),
            "deleted": report.get("deleted"),
            "skipped": len(report.get("skipped") or []),
            "conflicts": len(report.get("conflicts") or []),
        }

    def _extract_summary(self):
        if self.status.get("basemap") == "kept":
            return (self.previous or {}).get("extract")
        info = self.reports.get("pbf_info") or {}
        return {
            "file": os.path.basename(self.extract) if self.extract else None,
            "region": self.inputs.region,
            "osmDataTime": info.get("osm_data_time") or info.get("osmDataTime"),
            "replicationSequence": info.get("replicationSequenceNumber", info.get("replication_sequence_number")),
            "bytes": info.get("bytes"),
        }

    def _manifest(self, seconds):
        inputs = self.inputs
        caps = self.backend.capabilities()
        previous_inputs = (self.previous or {}).get("inputs") or {}
        recorded = {}
        for group in ("basemap", "overlay", "terrain"):
            state = self.status.get(group)
            if state == "built":
                recorded[group] = self.fingerprints[group]
            elif state == "kept":
                recorded[group] = previous_inputs.get(group, self.fingerprints[group])
        manifest = {
            "format": MANIFEST_FORMAT,
            "version": MANIFEST_VERSION,
            "name": inputs.name,
            "builtAt": datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0).isoformat(),
            "buildSeconds": round(seconds, 1),
            "compiler": caps.version if caps is not None else None,
            "area": {"bounds": inputs.bounds, "polygon": AREA if inputs.polygon else None},
            "extract": self._extract_summary(),
            "edits": self._edits_summary(),
            "layers": {
                "basemap": (
                    [entry.get("layer") for entry in inputs.basemap_layers]
                    if self.status.get("basemap") == "built"
                    else ((self.previous or {}).get("layers") or {}).get("basemap", [])
                ),
                "overlay": [entry.get("layer") for entry in inputs.overlay_layers],
            },
            "sar": inputs.sar,
            "terrain": (
                {
                    "encoding": inputs.dem_encoding,
                    "sources": len(inputs.dem_sources),
                    "contours": os.path.exists(self.final(CONTOURS)),
                }
                if self.has("terrain")
                else None
            ),
            "steps": dict(self.status),
            "inputs": recorded,
            "files": [],
        }
        if inputs.readme:
            listed = [entry for entry in self._files() if entry["path"] != README]
            with open(self.final(README), "w", encoding="utf-8") as file:
                file.write(readme_text(manifest, listed))
        manifest["files"] = self._files()
        with open(self.final(MANIFEST), "w", encoding="utf-8") as file:
            json.dump(manifest, file, ensure_ascii=False, indent=1)
        return manifest


def _size(count):
    for unit in ("B", "KB", "MB", "GB"):
        if count < 1024 or unit == "GB":
            return f"{count:.0f} {unit}" if unit == "B" else f"{count:.1f} {unit}"
        count /= 1024.0
    return f"{count} B"


def readme_text(manifest, files):
    """A short README for the team."""
    lines = [
        f"Map package: {manifest['name']}",
        f"Built {manifest['builtAt']}"
        + (
            f" from OSM data of {manifest['extract']['osmDataTime']}"
            if (manifest.get("extract") or {}).get("osmDataTime")
            else ""
        ),
        "",
        "Files",
    ]
    for entry in files:
        lines.append(f"  {entry['path']:<32} {_size(entry['bytes'])}")
    lines += [
        "",
        "Phones and tablets (MapLibre apps): copy the folder, open style/style.json; it loads",
        "basemap.pmtiles"
        + (", overlay.pmtiles" if manifest["layers"]["overlay"] else "")
        + (" and the terrain archives" if manifest.get("terrain") else "")
        + " beside it.",
        "To serve it to phones on a network: osm-tile-compiler serve *.pmtiles --style-pack style",
        "",
        "QGIS and QField: open the .mbtiles files in qgis/ and load the .qml style of the same",
        "name (Layer Properties > Style > Load Style). QField: copy the qgis/ folder to the device.",
    ]
    if manifest.get("edits"):
        edits = manifest["edits"]

        def total(counts):
            return sum((counts or {}).values()) if isinstance(counts, dict) else 0

        lines += [
            "",
            f"Team edits applied: {total(edits.get('created'))} created, {total(edits.get('modified'))} modified, "
            f"{total(edits.get('deleted'))} deleted.",
        ]
    lines += ["", "field:* tags (status, checks, notes) are the team's own and never uploaded to OSM.", ""]
    return "\n".join(lines)
