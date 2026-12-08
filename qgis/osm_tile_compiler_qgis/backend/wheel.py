# SPDX-License-Identifier: GPL-2.0-or-later
"""The wheel backend: the ``osm_tile_compiler`` Python module (PyO3), when
it can be imported into QGIS's Python. It runs in QGIS's process and needs
no external tool.

Plain Python, no QGIS imports.
"""

import importlib

from .errors import BackendError, JobCancelled, JobError, UnsupportedKind
from .protocol import Capabilities, Progress, build_envelope


def load_module(name="osm_tile_compiler"):
    """The wheel's module, or None when it is not installed."""
    try:
        module = importlib.import_module(name)
    except ImportError:
        return None
    if not hasattr(module, "compile"):
        return None
    return module


def _box(value):
    if not value:
        return None
    return (value["west"], value["south"], value["east"], value["north"])


def _zooms(request):
    zoom = request.get("zoom") or {}
    return zoom.get("min"), zoom.get("max")


def _compile_args(request):
    area = request.get("area") or {}
    layers = request.get("layers") or {}
    archive = request.get("archive") or {}
    min_zoom, max_zoom = _zooms(request)
    center = request.get("center")
    schema = request.get("schema")
    if isinstance(schema, dict):
        raise JobError(
            "The wheel takes a schema file's path, not its text", kind="compile_basemap", error_kind="invalid_request"
        )
    options = {
        "extra_inputs": request.get("extraInputs"),
        "format": request.get("format"),
        "sources_policy": request.get("sourcesPolicy"),
        "omit_sources": request.get("omitSources"),
        "bounds": _box(area.get("bounds")),
        "polygon": area.get("polygon"),
        "read": area.get("read"),
        "center": (center["longitude"], center["latitude"], center["zoom"]) if center else None,
        "name": archive.get("name"),
        "description": archive.get("description"),
        "attribution": archive.get("attribution"),
        "gzip_level": archive.get("gzipLevel"),
        "min_zoom": min_zoom,
        "max_zoom": max_zoom,
        "threads": request.get("threads"),
        "layers": layers.get("only"),
        "exclude_layers": layers.get("except"),
        "languages": request.get("languages"),
        "building_levels": request.get("buildingLevels"),
        "search_index": request.get("searchIndex"),
        "tile_format": request.get("tileFormat"),
        "sar": request.get("sar"),
        "schema": schema,
        "data_layers": request.get("dataLayers"),
    }
    options = {key: value for key, value in options.items() if value is not None}
    positional = (request["inputPbf"], request["output"], request["sources"], request["tempDir"])
    return positional, options


class WheelBackend:
    """Runs jobs with the ``osm_tile_compiler`` module."""

    name = "wheel"

    def __init__(self, module, threads=None):
        if module is None:
            raise BackendError("the osm_tile_compiler module is not installed")
        self.module = module
        self.threads = threads or None
        self._capabilities = None

    def __repr__(self):
        return f"WheelBackend({getattr(self.module, '__version__', '?')})"

    def describe(self):
        return f"osm-tile-compiler {self.capabilities().version} (Python module)"

    def capabilities(self, refresh=False):
        if self._capabilities is None or refresh:
            native = getattr(self.module, "capabilities", None)
            caps = None
            if callable(native):
                try:
                    caps = Capabilities.from_json(native())
                except (BackendError, ValueError, TypeError):
                    caps = None
            if caps is None:
                kinds = [kind for kind, function in self._functions().items() if hasattr(self.module, function)]
                caps = Capabilities(
                    version=str(getattr(self.module, "__version__", "")),
                    job_kinds=kinds,
                    tile_formats=("mvt", "mlt"),
                    schemas=("openmaptiles", "shortbread"),
                    output_formats=("pmtiles", "mbtiles"),
                    legacy=True,
                )
            self._capabilities = caps
        return self._capabilities

    def supports(self, kind):
        return self.capabilities().supports(kind)

    @staticmethod
    def _functions():
        return {
            "compile_basemap": "compile",
            "extract": "extract",
            "update": "update",
            "diff": "diff",
            "apply": "apply",
            "inspect": "inspect",
            "verify": "verify",
        }

    def run(self, kind, request, progress=None, cancelled=None):
        if not self.supports(kind):
            raise UnsupportedKind(kind, "Python module", self.capabilities().version)
        request = dict(request)
        if request.pop("geofabrikArea", None) and not request.get("inputPbf"):
            raise JobError(
                "The Python module cannot download Geofabrik extracts; give a .osm.pbf",
                kind=kind,
                error_kind="invalid_request",
            )
        request.pop("downloadDir", None)
        if self.threads and kind in ("compile_basemap", "update") and "threads" not in request:
            request["threads"] = int(self.threads)

        def report(native):
            if progress is not None:
                progress(
                    Progress(
                        stage=getattr(native, "stage", None),
                        message=getattr(native, "message", ""),
                        fraction=getattr(native, "fraction", None),
                        overall=getattr(native, "overall", None),
                    )
                )

        def stop():
            return bool(cancelled()) if cancelled is not None else False

        try:
            generic = getattr(self.module, "run_job", None)
            if callable(generic) and kind not in self._functions():
                return generic(build_envelope(kind, request), progress=report, cancel=stop)
            return self._call(kind, request, report, stop)
        except getattr(self.module, "Cancelled", ()) as error:
            raise JobCancelled(str(error) or "Cancelled", kind=kind) from error
        except getattr(self.module, "Error", ()) as error:
            raise JobError(
                str(error),
                kind=kind,
                error_kind=getattr(error, "kind", "failed"),
                stage=getattr(error, "stage", None),
            ) from error

    def _call(self, kind, request, report, stop):
        module = self.module
        if kind == "compile_basemap":
            positional, options = _compile_args(request)
            return module.compile(*positional, progress=report, cancel=stop, **options)
        if kind == "extract":
            min_zoom, max_zoom = _zooms(request)
            options = {
                "bounds": _box(request.get("bounds")),
                "polygon": request.get("polygon"),
                "min_zoom": min_zoom,
                "max_zoom": max_zoom,
            }
            options = {key: value for key, value in options.items() if value is not None}
            return module.extract(request["source"], request["output"], cancel=stop, **options)
        if kind == "update":
            clip = None
            if request.get("noClip"):
                clip = False
            elif request.get("bounds"):
                clip = _box(request["bounds"])
            options = {
                "change_files": request.get("changeFiles"),
                "replication": request.get("replication"),
                "until": request.get("until"),
                "max_diffs": request.get("maxDiffs"),
                "clip": clip,
                "threads": request.get("threads"),
            }
            options = {key: value for key, value in options.items() if value is not None}
            return module.update(request["input"], request["output"], progress=report, cancel=stop, **options)
        if kind == "diff":
            return module.diff(request["base"], request["target"], request["output"])
        if kind == "apply":
            return module.apply(request["base"], request["delta"], request["output"])
        if kind == "inspect":
            return module.inspect(request["archive"])
        if kind == "verify":
            return module.verify(request["archive"])
        raise UnsupportedKind(kind, "Python module")

    def search(self, index, query, near=None, limit=10):
        """Hits from the module's ``SearchIndex``, when it has one."""
        search_index = getattr(self.module, "SearchIndex", None)
        if search_index is None:
            raise UnsupportedKind("search", "Python module")
        opened = search_index(str(index))
        options = {"limit": int(limit)}
        if near is not None:
            options["near"] = (float(near[0]), float(near[1]))
        hits = opened.search(str(query), **options)
        return [_hit_dict(hit) for hit in hits]


def _hit_dict(hit):
    if isinstance(hit, dict):
        return hit
    names = ("name", "layer", "class", "subclass", "longitude", "latitude", "context", "distance_m", "ele", "reference")
    return {name: getattr(hit, name if name != "class" else "class_", getattr(hit, name, None)) for name in names}
