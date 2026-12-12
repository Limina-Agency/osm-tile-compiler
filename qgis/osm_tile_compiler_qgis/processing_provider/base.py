# SPDX-License-Identifier: GPL-2.0-or-later
"""What every algorithm of the provider shares: running a job with progress
and cancel, the availability check, areas and polygons, loading outputs."""

import json
import os
import tempfile

from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsProcessing,
    QgsProcessingOutputLayerDefinition,
    QgsProcessingAlgorithm,
    QgsProcessingException,
    QgsProcessingOutputString,
    QgsProcessingUtils,
)
from qgis.PyQt.QtCore import QCoreApplication
from qgis.PyQt.QtGui import QIcon

from .. import settings
from ..backend import BackendError, CompilerNotFound, JobCancelled, JobError, jobs
from .. import inputs
from ..layers import fetch_style, report_html, vector_layers, vector_tile_layer

PLUGIN_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICON = os.path.join(PLUGIN_DIR, "icons", "icon.svg")
WGS84 = "EPSG:4326"
#: Vector formats the compiler reads, as Processing names them.
COMPATIBLE_FORMATS = ("gpkg", "geojson", "shp", "fgb", "parquet")

INSTALL_HELP = (
    "osm-tile-compiler is not installed. This plugin drives it as an external tool, "
    "which you install once: download the release for your system from "
    "https://github.com/Limina-Agency/osm-tile-compiler/releases (or run "
    "'cargo install osm-tile-compiler'), then put it on PATH or set its path under "
    "Settings > Options > Processing > Providers > OSM Tile Compiler. The plugin "
    "never downloads it."
)


def tr(text):
    return QCoreApplication.translate("OsmTileCompiler", text)


def availability(kinds):
    """``(True, "")`` when the compiler offers every kind, else ``(False,
    why)``."""
    try:
        backend = settings.get_backend()
    except CompilerNotFound:
        return False, tr(INSTALL_HELP)
    except BackendError as error:
        return False, str(error)
    missing = [kind for kind in kinds if not backend.supports(kind)]
    if missing:
        caps = backend.capabilities()
        version = caps.version or "?"
        return False, tr(
            "This tool needs the job '{kinds}', which the installed osm-tile-compiler {version} "
            "does not offer. Update the compiler to use it."
        ).format(kinds="', '".join(missing), version=version)
    return True, ""


class OtcAlgorithm(QgsProcessingAlgorithm):
    """Base class: subclasses set the class attributes and implement
    ``initAlgorithm`` and ``processAlgorithm``."""

    NAME = ""
    DISPLAY = ""
    GROUP = "Basemaps"
    GROUP_ID = "basemaps"
    KINDS = ()
    HELP = ""

    def __init__(self):
        super().__init__()
        self._to_load = []
        self._scratch = None

    def createInstance(self):  # noqa: N802
        return type(self)()

    def name(self):
        return self.NAME

    def displayName(self):  # noqa: N802
        return tr(self.DISPLAY)

    def group(self):
        return tr(self.GROUP)

    def groupId(self):  # noqa: N802
        return self.GROUP_ID

    def icon(self):
        return QIcon(ICON)

    def svgIconPath(self):  # noqa: N802
        return ICON

    def tr(self, text):
        return tr(text)

    def shortHelpString(self):  # noqa: N802
        text = tr(self.HELP)
        if self.KINDS:
            text += "<p><i>" + tr("Compiler job: ") + ", ".join(self.KINDS) + "</i></p>"
        ok, why = availability(self.KINDS)
        if not ok:
            text = f"<p><b>{tr('Not available')}:</b> {why}</p>" + text
        return text

    def initAlgorithm(self, config=None):  # noqa: N802
        self.define()
        names = {output.name() for output in self.outputDefinitions()}
        if "REPORT" not in names:
            self.addOutput(QgsProcessingOutputString("REPORT", tr("Report (JSON)")))
        if self.NAME == "compile_basemap" and "RESULT" not in names:
            self.addOutput(QgsProcessingOutputString("RESULT", tr("Compile result (JSON)")))

    def define(self):
        """Adds the parameters; subclasses implement it."""
        raise NotImplementedError

    def supported(self):
        return availability(self.KINDS)[0]

    def canExecute(self):  # noqa: N802
        return availability(self.KINDS)

    # ------------------------------------------------------------------

    def backend(self):
        try:
            return settings.get_backend()
        except BackendError as error:
            raise QgsProcessingException(str(error)) from error

    def scratch(self):
        """A scratch directory for this run (polygons, exported layers)."""
        if self._scratch is None:
            base = QgsProcessingUtils.tempFolder()
            self._scratch = tempfile.mkdtemp(prefix="otc-", dir=base)
        return self._scratch

    def run_job(self, kind, request, feedback):
        """Runs a job, reporting its progress to ``feedback`` and cancelling
        it when the user cancels; returns its result."""
        backend = self.backend()
        last = [None]

        def progress(event):
            if event.message and event.message != last[0]:
                last[0] = event.message
                feedback.setProgressText(event.message)
            percent = event.percent()
            if percent is not None:
                feedback.setProgress(percent)

        feedback.pushDebugInfo(f"{kind}: {json.dumps(request, ensure_ascii=False)}")
        try:
            return backend.run(kind, request, progress=progress, cancelled=feedback.isCanceled)
        except JobCancelled as error:
            raise QgsProcessingException(tr("Cancelled")) from error
        except JobError as error:
            where = f" ({error.stage})" if error.stage else ""
            raise QgsProcessingException(f"{error.message}{where}") from error
        except BackendError as error:
            raise QgsProcessingException(str(error)) from error

    # ------------------------------------------------------------------
    # Areas

    def bounds(self, parameters, name, context):
        """The extent parameter as a request box in degrees, or None."""
        if parameters.get(name) in (None, ""):
            return None
        rectangle = self.parameterAsExtent(parameters, name, context, QgsCoordinateReferenceSystem(WGS84))
        if rectangle is None or rectangle.isNull() or rectangle.isEmpty():
            return None
        return jobs.bounds(rectangle.xMinimum(), rectangle.yMinimum(), rectangle.xMaximum(), rectangle.yMaximum())

    def polygon_file(self, parameters, name, context, feedback):
        """The polygon features of a source parameter, written as a GeoJSON
        FeatureCollection in WGS84; None when it is not set."""
        if parameters.get(name) in (None, ""):
            return None
        source = self.parameterAsSource(parameters, name, context)
        if source is None:
            return None
        transform = QgsCoordinateTransform(
            source.sourceCrs(), QgsCoordinateReferenceSystem(WGS84), context.transformContext()
        )
        features = []
        for feature in source.getFeatures():
            if feedback.isCanceled():
                raise QgsProcessingException(tr("Cancelled"))
            geometry = feature.geometry()
            if geometry is None or geometry.isEmpty():
                continue
            geometry.transform(transform)
            features.append({"type": "Feature", "properties": {}, "geometry": json.loads(geometry.asJson(7))})
        if not features:
            raise QgsProcessingException(tr("The polygon layer has no polygons"))
        path = os.path.join(self.scratch(), f"{name.lower()}.geojson")
        with open(path, "w", encoding="utf-8") as file:
            json.dump({"type": "FeatureCollection", "features": features}, file)
        return path

    def data_layers(self, layers, zooms_text, context, feedback, default_min=None, default_max=None):
        """``dataLayers`` entries for project vector layers. Layers already in
        a format the compiler reads are passed by path; others (memory layers,
        databases, filtered layers) are saved to a GeoPackage first."""
        try:
            assigned = jobs.assign_tile_layers([layer.name() for layer in layers], zooms_text, default_min, default_max)
        except ValueError as error:
            raise QgsProcessingException(str(error)) from error
        entries = []
        for layer, (name, low, high) in zip(layers, assigned):
            path, table = QgsProcessingUtils.convertToCompatibleFormatAndLayerName(
                layer, False, name, list(COMPATIBLE_FORMATS), "gpkg", context, feedback
            )
            crs = layer.crs().authid() if layer.crs().isValid() else None
            if crs and not crs.upper().startswith("EPSG:"):
                crs = layer.crs().toWkt()
            entries.append(jobs.data_layer(name, path, table=table or None, crs=crs, min_zoom=low, max_zoom=high))
            feedback.pushInfo(tr("Data layer {name}: {path}").format(name=name, path=path))
        return entries

    # ------------------------------------------------------------------
    # What the run will use

    def input_summary(self, parameters, context):
        """What a run with ``parameters`` will use, as an ``inputs.Summary``,
        worked out without writing anything; None for tools without a
        preview. Runs on the main thread (it reads project layers)."""
        return None

    def preview_summary(self, parameters, context):
        """``input_summary``, with a failure shown in the summary instead of
        raised (a half-filled dialog must not break the preview)."""
        try:
            return self.input_summary(parameters, context)
        except Exception as error:  # noqa: BLE001 - shown to the user instead
            summary = inputs.Summary(tr("What this run will use"))
            summary.error(tr("Could not list the inputs: {error}").format(error=error))
            return summary

    def log_inputs(self, parameters, context, feedback):
        """Writes the summary at the top of the run's log, so the log (and
        the history) records what the run used."""
        summary = self.preview_summary(parameters, context)
        if summary is None:
            return None
        push = getattr(feedback, "pushFormattedMessage", None)
        if push is not None:
            push(summary.html(), summary.text())
        else:
            feedback.pushInfo(summary.text())
        return summary

    def preview_backend(self):
        try:
            return settings.get_backend()
        except BackendError:
            return None

    def preview_output(self, parameters, name, context):
        """The path a destination parameter names, or None while it is a
        temporary output (whose path is made when the run starts)."""
        value = parameters.get(name)
        if isinstance(value, QgsProcessingOutputLayerDefinition):
            value = value.sink.staticValue()
        if value in (None, "", QgsProcessing.TEMPORARY_OUTPUT):
            return None
        return self.parameterAsFileOutput(parameters, name, context) or None

    def preview_area(self, parameters, context, extent="EXTENT", polygon="POLYGON"):
        """``(bounds, polygon description, area)`` for the preview: the
        extent as a request box, the polygon layer as "name: N polygons",
        and the area as a WGS84 rectangle to count features in (the
        extent, else the polygons' extent), each None when not set."""
        bounds = self.bounds(parameters, extent, context) if extent else None
        description, area = None, None
        if polygon and parameters.get(polygon) not in (None, ""):
            source = self.parameterAsSource(parameters, polygon, context)
            if source is not None:
                total = source.featureCount()
                name = source.sourceName() or tr("polygon layer")
                description = f"{name}: " + (inputs.count(total, "polygon") if total >= 0 else tr("polygons"))
                if not bounds:
                    transform = QgsCoordinateTransform(
                        source.sourceCrs(), QgsCoordinateReferenceSystem(WGS84), context.transformContext()
                    )
                    try:
                        area = transform.transformBoundingBox(source.sourceExtent())
                    except Exception:  # noqa: BLE001 - QgsCsException: leave the area out
                        area = None
        if bounds:
            from qgis.core import QgsRectangle

            area = QgsRectangle(bounds["west"], bounds["south"], bounds["east"], bounds["north"])
        return bounds, description, area

    def preview_layers(self, parameters, name, zooms_name, context, summary, area=None, title=None, reserved=()):
        """The data layers section for a multiple-layers parameter."""
        from ..layer_inputs import describe_vector_layers

        layers = (self.parameterAsLayerList(parameters, name, context) or []) if parameters.get(name) else []
        zooms = self.parameterAsString(parameters, zooms_name, context) if zooms_name else None
        try:
            described = describe_vector_layers(layers, zooms, area=area, project=context.project())
        except ValueError as error:
            summary.error(str(error))
            described = []
        kwargs = {"title": title} if title else {}
        return inputs.data_layers_section(described, summary=summary, reserved=reserved, **kwargs)

    # ------------------------------------------------------------------
    # Outputs

    def load_on_completion(self, kind, path, name, style=None):
        """Loads ``path`` into the project after the run: ``kind`` is
        ``tiles`` (MBTiles), ``pmtiles`` (through a local server),
        ``terrain`` (a raster-dem archive as heights, through a local
        server), ``raster`` (a GeoTIFF) or ``vector`` (GeoPackage, GeoJSON)."""
        self._to_load.append((kind, path, name, style))

    def style_for(self, path, feedback, sar=False, tile_format=None):
        style = fetch_style(self.backend(), path, sar=sar, tile_format=tile_format)
        if style is None:
            feedback.pushWarning(tr("The compiler gave no style for this archive; QGIS's default style is used."))
        return style

    def write_report(self, path, title, report):
        if path:
            with open(path, "w", encoding="utf-8") as file:
                file.write(report_html(title, report))

    def postProcessAlgorithm(self, context, feedback):  # noqa: N802
        project = context.project()
        if project is None:
            return {}
        for kind, path, name, style in self._to_load:
            try:
                if kind == "tiles":
                    layer, warnings = vector_tile_layer(path, name, style)
                    layers = [layer] if layer.isValid() else []
                elif kind == "pmtiles":
                    from ..serving import manager

                    layer, warnings = manager().pmtiles_layer(path, name, style)
                    layers = [layer] if layer.isValid() else []
                elif kind == "terrain":
                    from ..serving import manager

                    layer, warnings = manager().terrain_layer(path, name)
                    layers = [layer] if layer.isValid() else []
                elif kind == "raster":
                    from qgis.core import QgsRasterLayer

                    layer, warnings = QgsRasterLayer(path, name, "gdal"), []
                    layers = [layer] if layer.isValid() else []
                else:
                    layers, warnings = vector_layers(path, name), []
            except (BackendError, OSError, ValueError, KeyError) as error:
                feedback.pushWarning(tr("Could not load {path}: {error}").format(path=path, error=error))
                continue
            if not layers:
                feedback.pushWarning(tr("Could not load {path}").format(path=path))
            for warning in warnings:
                feedback.pushInfo(warning)
            for layer in layers:
                project.addMapLayer(layer)
        self._to_load = []
        return {}
