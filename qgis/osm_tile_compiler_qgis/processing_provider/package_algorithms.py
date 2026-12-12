# SPDX-License-Identifier: GPL-2.0-or-later
""" "Package for teams": one folder with the basemap, overlay, terrain,
styles and QGIS/QField copies a field team takes offline. The terrain and
archive tools live in ``terrain_algorithms``; both are registered from here."""

import hashlib
import json
import os

from qgis.core import (
    Qgis,
    QgsProcessingException,
    QgsProcessingMultiStepFeedback,
    QgsProcessingOutputFile,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterFile,
    QgsProcessingParameterFolderDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsProject,
    QgsVectorLayer,
)

from .. import inputs, package, settings
from ..backend import BackendError, JobCancelled, jobs
from .base import OtcAlgorithm, tr
from .preview_widget import add_preview_parameter
from .terrain_algorithms import TERRAIN_ALGORITHMS, add_dem_parameters, blend_width, dem_sources

PBF_FILTER = "OSM PBF (*.osm.pbf *.pbf);;All files (*.*)"
SOURCE_MODES = ("present", "fetch", "omit")


def _advanced(parameter):
    parameter.setFlags(parameter.flags() | Qgis.ProcessingParameterFlag.Advanced)
    return parameter


def layer_fingerprint(layer):
    """A hash of a vector layer's fields, features and geometries, so a
    re-run can tell whether the layer changed."""
    digest = hashlib.sha256()
    digest.update(layer.name().encode("utf-8"))
    digest.update(layer.crs().authid().encode("utf-8"))
    digest.update(",".join(field.name() for field in layer.fields()).encode("utf-8"))
    digest.update(layer.subsetString().encode("utf-8"))
    for feature in layer.getFeatures():
        digest.update(repr(feature.attributes()).encode("utf-8"))
        geometry = feature.geometry()
        if geometry is not None and not geometry.isNull():
            digest.update(bytes(geometry.asWkb()))
    return digest.hexdigest()[:20]


def convert_layer_styles(layers, names, path, feedback):
    """Writes the QGIS styles of ``layers`` as a layer styles file with the
    field-ux workstream's converter; False when it is not available."""
    try:
        from ..styles.convert import write_layer_styles
    except ImportError:
        feedback.pushWarning(
            tr("This version of the plugin cannot convert QGIS styles; the layers keep the default style.")
        )
        return False
    try:
        try:
            write_layer_styles(layers, path, names=names)
        except TypeError:
            write_layer_styles(layers, path)
    except Exception as error:  # noqa: BLE001 - the converter is another module's; report and go on
        feedback.pushWarning(tr("Could not convert the QGIS styles: {error}").format(error=error))
        return False
    return os.path.isfile(path)


class PackageForTeams(OtcAlgorithm):
    NAME = "package_for_teams"
    DISPLAY = "Package for teams"
    GROUP = "Field teams"
    GROUP_ID = "field"
    KINDS = ("compile_basemap", "compile_data_layers", "style", "write_style_pack")
    HELP = (
        "Builds one folder a field team takes offline: <b>basemap.pmtiles</b> (OSM with the team's edits, "
        "the search-and-rescue layer and the basemap's data layers), <b>overlay.pmtiles</b> (layers that "
        "change often, such as sectors and assignments), <b>terrain.pmtiles</b> and <b>contours.pmtiles</b> "
        "from elevation rasters, a MapLibre style pack in <b>style/</b> with hillshade and the layer "
        "styles, MBTiles copies with QML styles in <b>qgis/</b> for QGIS and QField, "
        "<b>manifest.json</b> and a README. Each part records what it was made from: a re-run rebuilds only "
        "what changed, so changing only the overlay rebuilds only overlay.pmtiles and the styles "
        "(tick 'Overlay only' to force that). OSM edit GeoPackages are those 'Extract OSM layers' wrote, "
        "edited in QGIS: save the edits first."
    )

    def define(self):
        self.addParameter(QgsProcessingParameterString("NAME", tr("Job name"), optional=True))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area"), optional=True))
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                "POLYGON", tr("…or polygon layer of the area"), [Qgis.ProcessingSourceType.VectorPolygon], optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterFile(
                "INPUT",
                tr("OSM extract (.osm.pbf)"),
                behavior=Qgis.ProcessingFileParameterBehavior.File,
                fileFilter=PBF_FILTER,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterString("AREA", tr("…or Geofabrik region (name, id or ISO code)"), optional=True)
        )
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "EDITS",
                tr("OSM edit GeoPackages (from Extract OSM layers)"),
                Qgis.ProcessingSourceType.File,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "BASEMAP_LAYERS",
                tr("Project layers inside the basemap (change rarely)"),
                Qgis.ProcessingSourceType.Vector,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "OVERLAY_LAYERS",
                tr("Project layers for the overlay (change often)"),
                Qgis.ProcessingSourceType.Vector,
                optional=True,
            )
        )
        add_dem_parameters(self, optional=True, description=tr("Elevation rasters for terrain, highest priority first"))
        self.addParameter(
            QgsProcessingParameterBoolean("CONTOURS", tr("Contour lines from the elevation rasters"), defaultValue=True)
        )
        self.addParameter(
            _advanced(QgsProcessingParameterString("CONTOUR_INTERVAL", tr("Contour interval"), defaultValue="auto"))
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("TERRAIN_3D", tr("3D terrain in the MapLibre style"), defaultValue=False)
            )
        )
        self.addParameter(
            QgsProcessingParameterFile(
                "LAYER_STYLES",
                tr("Layer styles (YAML)"),
                behavior=Qgis.ProcessingFileParameterBehavior.File,
                fileFilter="YAML (*.yml *.yaml)",
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                "CONVERT_STYLES", tr("…or convert the layers' QGIS styles"), defaultValue=False
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean("SAR", tr("Search-and-rescue layer 'sar' in the basemap"), defaultValue=True)
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                "MBTILES",
                tr("Copies for QGIS and QField (MBTiles + QML)"),
                options=[
                    tr("Copy the PMTiles archives (fast)"),
                    tr("Compile them again (as long as the compile)"),
                    tr("None"),
                ],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean("README", tr("Write a README.txt for the team"), defaultValue=True)
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                "OVERLAY_ONLY",
                tr("Overlay only: keep the basemap and terrain, rebuild the overlay"),
                defaultValue=False,
            )
        )
        add_preview_parameter(self)
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    "MIN_ZOOM", tr("Lowest zoom"), Qgis.ProcessingNumberParameterType.Integer, 0, False, 0, 16
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    "MAX_ZOOM", tr("Highest zoom"), Qgis.ProcessingNumberParameterType.Integer, 14, False, 0, 16
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "DATA_ZOOMS", tr("Zooms per data layer (name=min-max; ...)"), optional=True
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "LANGUAGES", tr("name:<lang> languages (comma separated; empty: all)"), optional=True
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterEnum(
                    "SOURCES",
                    tr("Supplemental datasets"),
                    options=[
                        tr("Use those in the sources directory, leave out missing ones"),
                        tr("Download missing ones into the sources directory (about 1 GB once)"),
                        tr("Leave them all out (no ocean polygons)"),
                    ],
                    defaultValue=0,
                )
            )
        )
        self.addParameter(QgsProcessingParameterFolderDestination("OUTPUT", tr("Package folder")))
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the package in the project"), defaultValue=True)
            )
        )
        self.addOutput(QgsProcessingOutputFile("MANIFEST", tr("Manifest")))

    def checkParameterValues(self, parameters, context):  # noqa: N802
        ok, message = super().checkParameterValues(parameters, context)
        if not ok:
            return ok, message
        if parameters.get("EXTENT") in (None, "") and parameters.get("POLYGON") in (None, ""):
            return False, tr("Give the package's area: an extent or a polygon layer")
        overlay_only = self.parameterAsBool(parameters, "OVERLAY_ONLY", context)
        if (
            not overlay_only
            and not self.parameterAsFile(parameters, "INPUT", context)
            and not self.parameterAsString(parameters, "AREA", context).strip()
        ):
            return False, tr("Give an OSM extract or a Geofabrik region")
        return True, ""

    # ------------------------------------------------------------------

    def _check_saved(self, edits):
        """Refuses edit GeoPackages whose layers have unsaved edits in the
        project: the compiler reads the files."""
        wanted = {os.path.normcase(os.path.abspath(path)) for path in edits}
        for layer in QgsProject.instance().mapLayers().values():
            if not isinstance(layer, QgsVectorLayer) or not layer.isModified():
                continue
            path = layer.source().split("|", 1)[0]
            if os.path.normcase(os.path.abspath(path)) in wanted:
                raise QgsProcessingException(
                    tr("{layer} has unsaved edits; save them before packaging").format(layer=layer.name())
                )

    def _unsaved(self, paths):
        """Those of ``paths`` with unsaved edits in the project."""
        wanted = {os.path.normcase(os.path.abspath(path)): path for path in paths}
        found = set()
        for layer in QgsProject.instance().mapLayers().values():
            if isinstance(layer, QgsVectorLayer) and layer.isModified():
                path = os.path.normcase(os.path.abspath(layer.source().split("|", 1)[0]))
                if path in wanted:
                    found.add(wanted[path])
        return found

    def input_summary(self, parameters, context):
        from ..layer_inputs import describe_raster_layer

        summary = inputs.Summary(tr("What this package will use"))
        folder = self.preview_output(parameters, "OUTPUT", context)
        overlay_only = self.parameterAsBool(parameters, "OVERLAY_ONLY", context)
        sources = settings.sources_dir()
        extract = self.parameterAsFile(parameters, "INPUT", context)
        region = self.parameterAsString(parameters, "AREA", context).strip()
        manifest = package.read_manifest(folder) if folder else None
        if overlay_only:
            osm = summary.section(tr("OSM data"))
            if manifest:
                osm.add(tr("Basemap and terrain kept from the package in the folder"), "", inputs.INFO)
            else:
                osm.add(tr("Overlay only, but the folder has no package yet"), "", inputs.WARNING)
                summary.warn(tr("'Overlay only' keeps a basemap and terrain, but the folder has no package yet."))
        else:
            summary.append(
                inputs.extract_section(extract, None if extract else region, os.path.join(sources, "extracts"))
            )
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            summary.error(tr("The lowest zoom is above the highest"))
        bounds, polygon, area = self.preview_area(parameters, context)
        if not bounds and not polygon:
            summary.error(tr("Give the package's area: an extent or a polygon layer"))
        summary.append(inputs.area_section(bounds, polygon, min_zoom=min_zoom, max_zoom=max_zoom))
        sar = self.parameterAsBool(parameters, "SAR", context)
        if not overlay_only:
            schema_layers = inputs.schema_layer_names("openmaptiles")
            summary.append(inputs.schema_section("openmaptiles", schema_layers, sar=sar, summary=summary))
            mode = SOURCE_MODES[self.parameterAsEnum(parameters, "SOURCES", context)]
            summary.append(inputs.datasets_section(sources, mode, "openmaptiles", summary=summary))
            edits = self.parameterAsFileList(parameters, "EDITS", context) if parameters.get("EDITS") else []
            summary.append(
                inputs.files_section(
                    edits,
                    tr("OSM edits applied first"),
                    empty=tr("None: the extract as it is"),
                    summary=summary,
                    unsaved=self._unsaved(edits),
                )
            )
        reserved = [name for name, _ in inputs.OPENMAPTILES_LAYERS] + (["sar"] if sar else [])
        basemap = summary.append(
            self.preview_layers(
                parameters,
                "BASEMAP_LAYERS",
                "DATA_ZOOMS",
                context,
                summary,
                area=area,
                title=tr("Project layers in the basemap"),
                reserved=reserved,
            )
        )
        overlay = summary.append(
            self.preview_layers(
                parameters,
                "OVERLAY_LAYERS",
                "DATA_ZOOMS",
                context,
                summary,
                area=area,
                title=tr("Project layers in the overlay"),
            )
        )
        both = {item.label for item in basemap.items if item.state != inputs.LEFT_OUT} & {
            item.label for item in overlay.items if item.state != inputs.LEFT_OUT
        }
        if both:
            summary.error(
                tr("A layer cannot be in both the basemap and the overlay: {names}").format(
                    names=", ".join(sorted(both))
                )
            )
        rasters = []
        if parameters.get("DEMS") not in (None, "", []):
            datums = jobs.split_list(self.parameterAsString(parameters, "VERTICAL_DATUMS", context)) or []
            default = "ellipsoidal" if self.parameterAsBool(parameters, "ELLIPSOIDAL", context) else None
            for index, layer in enumerate(self.parameterAsLayerList(parameters, "DEMS", context) or []):
                rasters.append(describe_raster_layer(layer, datums[index] if index < len(datums) else default))
        contours = self.parameterAsBool(parameters, "CONTOURS", context)
        terrain = summary.append(
            inputs.rasters_section(rasters, tr("Elevation rasters, highest priority first"), summary)
        )
        if rasters and overlay_only:
            terrain.note = tr("Overlay only: the terrain in the folder is kept")
        styles = summary.section(tr("Layer styles"))
        layer_styles = self.parameterAsFile(parameters, "LAYER_STYLES", context)
        if layer_styles:
            styles.add(os.path.basename(layer_styles), layer_styles, inputs.INCLUDED)
        elif self.parameterAsBool(parameters, "CONVERT_STYLES", context):
            styles.add(tr("Converted from the layers' QGIS styles"), tr("what cannot be converted is logged"))
        else:
            styles.add(tr("Default styles"), tr("no layer styles file"), inputs.INFO)
        written = summary.section(tr("Written into {folder}").format(folder=folder) if folder else tr("Written"))
        if not folder:
            written.add(tr("Package folder not chosen yet"), tr("a temporary folder is used"), inputs.INFO)
        written.add(package.BASEMAP, tr("OSM for the area with the basemap's layers"))
        if overlay.count(inputs.INCLUDED) or overlay.count(inputs.WARNING):
            written.add(package.OVERLAY, tr("the overlay's layers"))
        if rasters:
            written.add(package.TERRAIN, tr("terrain tiles"))
            if contours:
                written.add(package.CONTOURS, tr("contour lines"))
        written.add(package.STYLE_DIR + "/", tr("offline MapLibre style pack"))
        mbtiles = package.MBTILES_MODES[self.parameterAsEnum(parameters, "MBTILES", context)]
        if mbtiles != "none":
            how = tr("copied from the PMTiles") if mbtiles == "convert" else tr("compiled again")
            written.add(package.QGIS_DIR + "/", tr("MBTiles and QML for QGIS and QField, {how}").format(how=how))
        if self.parameterAsBool(parameters, "README", context):
            written.add(package.README, "")
        written.add(package.MANIFEST, tr("what each part was made from"))
        if manifest:
            written.note = tr(
                "A package is in this folder already: parts whose inputs did not change are kept, the rest rebuilt."
            )
        return summary

    def prepareAlgorithm(self, parameters, context, feedback):  # noqa: N802
        # Project layers are read here, on the main thread.
        self.log_inputs(parameters, context, feedback)
        zooms = self.parameterAsString(parameters, "DATA_ZOOMS", context)
        basemap = self.parameterAsLayerList(parameters, "BASEMAP_LAYERS", context) or []
        overlay = self.parameterAsLayerList(parameters, "OVERLAY_LAYERS", context) or []
        self._basemap_layers = self.data_layers(basemap, zooms, context, feedback) if basemap else []
        self._overlay_layers = self.data_layers(overlay, zooms, context, feedback) if overlay else []
        clash = {entry["layer"] for entry in self._basemap_layers} & {entry["layer"] for entry in self._overlay_layers}
        if clash:
            raise QgsProcessingException(
                tr("A layer cannot be in both the basemap and the overlay: {names}").format(
                    names=", ".join(sorted(clash))
                )
            )
        self._basemap_hash = package.fingerprint([layer_fingerprint(layer) for layer in basemap]) if basemap else None
        self._overlay_hash = package.fingerprint([layer_fingerprint(layer) for layer in overlay]) if overlay else None
        edits = self.parameterAsFileList(parameters, "EDITS", context) if parameters.get("EDITS") else []
        self._check_saved(edits)
        self._edits = edits
        self._dem_sources = dem_sources(self, parameters, context)
        self._layer_styles = self.parameterAsFile(parameters, "LAYER_STYLES", context) or None
        if not self._layer_styles and self.parameterAsBool(parameters, "CONVERT_STYLES", context):
            path = os.path.join(self.scratch(), package.LAYER_STYLES)
            layers = list(basemap) + list(overlay)
            names = {
                layer.id(): entry["layer"] for layer, entry in zip(layers, self._basemap_layers + self._overlay_layers)
            }
            if layers and convert_layer_styles(layers, names, path, feedback):
                self._layer_styles = path
        return True

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        folder = self.parameterAsString(parameters, "OUTPUT", context)
        backend = self.backend()
        sources = settings.sources_dir()
        mode = SOURCE_MODES[self.parameterAsEnum(parameters, "SOURCES", context)]
        omit, policy = [], None
        if mode == "omit":
            omit = list(jobs.DATASETS)
        elif mode == "fetch":
            policy = "fetch_missing"
        else:
            omit = jobs.missing_datasets(sources)
        languages = self.parameterAsString(parameters, "LANGUAGES", context)
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            raise QgsProcessingException(tr("The lowest zoom is above the highest"))
        area_name = self.parameterAsString(parameters, "AREA", context).strip()
        extract = self.parameterAsFile(parameters, "INPUT", context) or None
        try:
            inputs = package.PackageInputs(
                folder,
                name=self.parameterAsString(parameters, "NAME", context).strip() or None,
                extract=extract,
                region=area_name if not extract and area_name else None,
                bounds=self.bounds(parameters, "EXTENT", context),
                polygon=self.polygon_file(parameters, "POLYGON", context, feedback),
                basemap_layers=self._basemap_layers,
                basemap_layers_hash=self._basemap_hash,
                overlay_layers=self._overlay_layers,
                overlay_layers_hash=self._overlay_hash,
                edits=self._edits,
                dem_sources=self._dem_sources,
                blend_width=blend_width(self, parameters, context),
                contours=self.parameterAsBool(parameters, "CONTOURS", context),
                contour_interval=self.parameterAsString(parameters, "CONTOUR_INTERVAL", context),
                terrain_3d=self.parameterAsBool(parameters, "TERRAIN_3D", context),
                layer_styles=self._layer_styles,
                sar=self.parameterAsBool(parameters, "SAR", context),
                min_zoom=min_zoom,
                max_zoom=max_zoom,
                languages=jobs.split_list(languages) if languages.strip() else None,
                sources_dir=sources,
                omit_sources=omit,
                sources_policy=policy,
                temp_dir=settings.temp_dir(),
                mbtiles=package.MBTILES_MODES[self.parameterAsEnum(parameters, "MBTILES", context)],
                readme=self.parameterAsBool(parameters, "README", context),
                overlay_only=self.parameterAsBool(parameters, "OVERLAY_ONLY", context),
            )
        except (BackendError, OSError, ValueError) as error:
            raise QgsProcessingException(str(error)) from error
        steps = [None]

        def on_step(index, total, label):
            if steps[0] is None:
                steps[0] = QgsProcessingMultiStepFeedback(total, feedback)
            steps[0].setCurrentStep(index)
            feedback.pushInfo(tr("Step {n} of {total}: {label}").format(n=index + 1, total=total, label=label))
            steps[0].setProgressText(label)

        def run_job(kind, request):
            return self.run_job(kind, request, steps[0] or feedback)

        def progress(fraction):
            (steps[0] or feedback).setProgress(fraction * 100.0)

        builder = package.PackageBuilder(
            backend,
            inputs,
            run_job=run_job,
            on_step=on_step,
            log=feedback.pushInfo,
            cancelled=feedback.isCanceled,
            progress=progress,
        )
        try:
            plan = builder.plan()
            feedback.pushInfo(tr("Basemap: {basemap}; overlay: {overlay}; terrain: {terrain}").format(**builder.status))
            feedback.pushDebugInfo("Steps: " + ", ".join(step for step, _label in plan))
            manifest = builder.build()
        except JobCancelled as error:
            raise QgsProcessingException(tr("Cancelled")) from error
        except (BackendError, OSError, ValueError) as error:
            raise QgsProcessingException(str(error)) from error
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self._load(folder, manifest)
        return {
            "OUTPUT": folder,
            "MANIFEST": os.path.join(folder, package.MANIFEST),
            "REPORT": json.dumps(manifest, ensure_ascii=False),
        }

    def _load(self, folder, manifest):
        name = manifest.get("name") or "package"
        if manifest.get("terrain"):
            self.load_on_completion("terrain", os.path.join(folder, package.TERRAIN), f"{name} terrain")
        for archive in ("basemap", "overlay"):
            mbtiles = os.path.join(folder, package.QGIS_DIR, f"{archive}.mbtiles")
            qml = os.path.join(folder, package.QGIS_DIR, f"{archive}.qml")
            style = None
            if os.path.isfile(qml):
                with open(qml, encoding="utf-8") as file:
                    style = {"qml": file.read()}
            if os.path.isfile(mbtiles):
                self.load_on_completion("tiles", mbtiles, f"{name} {archive}", style)
            elif os.path.isfile(os.path.join(folder, f"{archive}.pmtiles")):
                self.load_on_completion("pmtiles", os.path.join(folder, f"{archive}.pmtiles"), f"{name} {archive}")


PACKAGE_ALGORITHMS = (PackageForTeams,) + TERRAIN_ALGORITHMS
