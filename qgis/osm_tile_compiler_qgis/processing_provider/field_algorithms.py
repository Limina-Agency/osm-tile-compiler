# SPDX-License-Identifier: GPL-2.0-or-later
"""Field-team tools: setting the field status of OSM features, applying OSM
edits to the extract, job templates and statistical rings."""

import json
import os
from datetime import date

from qgis.core import (
    Qgis,
    QgsCoordinateTransform,
    QgsFeature,
    QgsFeatureSink,
    QgsField,
    QgsFields,
    QgsGeometry,
    QgsProcessingException,
    QgsProcessingOutputFile,
    QgsProcessingOutputNumber,
    QgsProcessingOutputVectorLayer,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsProcessingParameterVectorLayer,
    QgsProviderRegistry,
    QgsWkbTypes,
)
from qgis.PyQt.QtCore import QMetaType

from .. import field_edit, templates
from ..backend import field_jobs
from .base import OtcAlgorithm, tr

PBF_FILTER = "OSM PBF (*.osm.pbf *.pbf);;All files (*.*)"
OSC_FILTER = "OSM change (*.osc)"
#: How many problems the log lists before it says how many more.
MAX_LISTED = 50


def _advanced(parameter):
    parameter.setFlags(parameter.flags() | Qgis.ProcessingParameterFlag.Advanced)
    return parameter


class FieldAlgorithm(OtcAlgorithm):
    GROUP = "Field teams"
    GROUP_ID = "field"

    def shortHelpString(self):  # noqa: N802
        if self.KINDS:
            return super().shortHelpString()
        return tr(self.HELP)

    def supported(self):
        return True if not self.KINDS else super().supported()

    def canExecute(self):  # noqa: N802
        return (True, "") if not self.KINDS else super().canExecute()


class _MainThreadAlgorithm(FieldAlgorithm):
    """Changes project layers, so it runs on the main thread."""

    def flags(self):
        return super().flags() | Qgis.ProcessingAlgorithmFlag.NoThreading


# ==========================================================================
# Set field status


class SetFieldStatus(_MainThreadAlgorithm):
    NAME = "set_field_status"
    DISPLAY = "Set field status"
    HELP = (
        "Sets the field tags (field:status, field:checked, field:note, field:team) of the selected "
        "features of an OSM layer written by Extract OSM layers. The change goes into the layer's "
        "edit session, so you can undo it, and is kept when you save the layer's edits. Empty "
        "values leave a tag as it is; the date defaults to today. Field tags stay with the team: "
        "they go into the local extract, never into the change to upload."
    )

    STATUS_OPTIONS = ("(leave as it is)",) + field_jobs.FIELD_STATUSES

    def define(self):
        self.addParameter(
            QgsProcessingParameterVectorLayer(
                "INPUT", tr("OSM layer (its selected features)"), [Qgis.ProcessingSourceType.VectorAnyGeometry]
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                "STATUS", tr("Status (field:status)"), options=list(self.STATUS_OPTIONS), defaultValue=0
            )
        )
        self.addParameter(
            QgsProcessingParameterString(
                "CHECKED", tr("Checked on (field:checked, YYYY-MM-DD; empty: today)"), optional=True
            )
        )
        self.addParameter(QgsProcessingParameterString("NOTE", tr("Note (field:note)"), optional=True))
        self.addParameter(QgsProcessingParameterString("TEAM", tr("Team (field:team)"), optional=True))
        self.addOutput(QgsProcessingOutputNumber("COUNT", tr("Features changed")))
        self.addOutput(QgsProcessingOutputVectorLayer("OUTPUT", tr("Layer")))

    def checkParameterValues(self, parameters, context):  # noqa: N802
        ok, message = super().checkParameterValues(parameters, context)
        if not ok:
            return ok, message
        checked = self.parameterAsString(parameters, "CHECKED", context).strip()
        if checked:
            try:
                date.fromisoformat(checked)
            except ValueError:
                return False, tr("The date must be YYYY-MM-DD, as in 2026-06-30")
        return True, ""

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        layer = self.parameterAsVectorLayer(parameters, "INPUT", context)
        if layer is None:
            raise QgsProcessingException(tr("Choose an OSM layer"))
        has_columns = all(layer.fields().indexFromName(key) >= 0 for key in field_jobs.FIELD_KEYS)
        if not has_columns and not field_edit.is_field_layer(layer):
            raise QgsProcessingException(
                tr("{name} is not a layer written by Extract OSM layers and has no field tag columns").format(
                    name=layer.name()
                )
            )
        selected = list(layer.selectedFeatureIds())
        if not selected:
            raise QgsProcessingException(tr("Select the features to set first"))
        status_index = self.parameterAsEnum(parameters, "STATUS", context)
        status = None if status_index == 0 else self.STATUS_OPTIONS[status_index]
        checked = self.parameterAsString(parameters, "CHECKED", context).strip() or True
        note = self.parameterAsString(parameters, "NOTE", context).strip() or None
        team = self.parameterAsString(parameters, "TEAM", context).strip() or None
        try:
            count = field_edit.set_field_status(layer, selected, status=status, checked=checked, note=note, team=team)
        except ValueError as error:
            raise QgsProcessingException(str(error)) from error
        feedback.pushInfo(
            tr("Set the field tags of {count} feature(s) of {name}; save the layer's edits to keep them.").format(
                count=count, name=layer.name()
            )
        )
        report = {"layer": layer.name(), "changed": count, "status": status}
        return {"COUNT": count, "OUTPUT": layer.id(), "REPORT": json.dumps(report, ensure_ascii=False)}


# ==========================================================================
# Apply OSM edits


def _gpkg_path(layer):
    parts = QgsProviderRegistry.instance().decodeUri(layer.providerType(), layer.source())
    return parts.get("path") or layer.source().split("|", 1)[0]


class ApplyOsmEdits(FieldAlgorithm):
    NAME = "apply_osm_edits"
    DISPLAY = "Apply OSM edits"
    KINDS = ("osm_edits",)
    HELP = (
        "Applies the edits made in GeoPackages written by Extract OSM layers to the extract they "
        "came from: writes an edited .osm.pbf (field tags included) to compile basemaps from, and "
        "optionally the change as an .osc file, and a change to upload (field tags left out) to "
        "open in JOSM. A feature with an empty osm_id is new; a feature you deleted is deleted. "
        "Before it runs, the tool checks the layers: features without a geometry or with an "
        "invalid one, and layers without osm_type/osm_id columns are listed; it stops unless you "
        "tell it to apply anyway. Save the layers' edits first."
    )

    def define(self):
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "EDITS", tr("Edited OSM layers (or their GeoPackages)"), Qgis.ProcessingSourceType.Vector
            )
        )
        self.addParameter(
            QgsProcessingParameterFile(
                "EXTRACT",
                tr("OSM extract (empty: the one the layers were extracted from)"),
                behavior=Qgis.ProcessingFileParameterBehavior.File,
                fileFilter=PBF_FILTER,
                optional=True,
            )
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Edited extract"), "OSM PBF (*.osm.pbf)"))
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "CHANGE", tr("Change file (.osc, with field tags)"), OSC_FILTER, optional=True, createByDefault=False
            )
        )
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "UPLOAD_CHANGE",
                tr("Change to upload with JOSM (.osc, no field tags)"),
                OSC_FILTER,
                optional=True,
                createByDefault=False,
            )
        )
        self.addParameter(
            _advanced(QgsProcessingParameterBoolean("DRY_RUN", tr("Only report, write nothing"), defaultValue=False))
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    "APPLY_ANYWAY", tr("Apply even when the check finds problems"), defaultValue=False
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterFileDestination(
                    "OUTPUT_HTML", tr("Report"), "HTML (*.html)", optional=True, createByDefault=False
                )
            )
        )

    def prepareAlgorithm(self, parameters, context, feedback):  # noqa: N802
        # Project layers are read here, on the main thread.
        layers = self.parameterAsLayerList(parameters, "EDITS", context) or []
        paths = []
        for layer in layers:
            path = _gpkg_path(layer)
            if path and path not in paths:
                paths.append(path)
        if not paths:
            raise QgsProcessingException(tr("Choose the edited OSM layers"))
        not_osm = [path for path in paths if not field_jobs.has_source_table(path)]
        if not_osm:
            raise QgsProcessingException(
                tr("Not written by Extract OSM layers (no otc_source table): {paths}").format(paths=", ".join(not_osm))
            )
        project = context.project()
        unsaved = []
        if project is not None:
            for layer in project.mapLayers().values():
                if getattr(layer, "isModified", None) and layer.isModified() and _gpkg_path(layer) in paths:
                    unsaved.append(layer.name())
        if unsaved:
            raise QgsProcessingException(
                tr("Save the edits of {layers} first: only saved edits are applied").format(layers=", ".join(unsaved))
            )
        self._paths = paths
        return True

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        paths = self._paths
        sources = {path: field_jobs.read_source(path) for path in paths}
        extract = self.parameterAsFile(parameters, "EXTRACT", context)
        if not extract:
            named = [source.get("extract") for source in sources.values() if source.get("extract")]
            if not named:
                raise QgsProcessingException(tr("The GeoPackages do not say which extract they came from; choose it"))
            extract = named[0]
            feedback.pushInfo(tr("Extract: {path}").format(path=extract))
        if not os.path.isfile(extract):
            raise QgsProcessingException(tr("The extract {path} does not exist").format(path=extract))
        changed = []
        for path, source in sources.items():
            for reason in field_jobs.extract_changes(source, extract):
                message = f"{os.path.basename(path)}: {reason}"
                changed.append(message)
                feedback.pushWarning(message)
        if changed:
            feedback.pushWarning(
                tr(
                    "The extract is not the one the layers were extracted from: features changed in OSM since may "
                    "show up as conflicts or be overwritten. Extract the layers again from the current extract "
                    "when in doubt."
                )
            )

        feedback.setProgressText(tr("Checking the edited layers"))
        problems = field_edit.check_edit_layers(paths, cancelled=feedback.isCanceled)
        if feedback.isCanceled():
            raise QgsProcessingException(tr("Cancelled"))
        for problem in problems[:MAX_LISTED]:
            feedback.pushWarning(field_edit.problem_text(problem))
        if len(problems) > MAX_LISTED:
            feedback.pushWarning(tr("... and {count} more").format(count=len(problems) - MAX_LISTED))
        if problems and not self.parameterAsBool(parameters, "APPLY_ANYWAY", context):
            raise QgsProcessingException(
                tr(
                    "The check found {count} problem(s) (listed above): fix them, or run again with "
                    "'Apply even when the check finds problems'."
                ).format(count=len(problems))
            )

        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        change = self.parameterAsFileOutput(parameters, "CHANGE", context) or None
        upload = self.parameterAsFileOutput(parameters, "UPLOAD_CHANGE", context) or None
        dry_run = self.parameterAsBool(parameters, "DRY_RUN", context)
        request = field_jobs.osm_edits_request(
            extract, paths, output, change_output=change, upload_change_output=upload, dry_run=dry_run
        )
        report = self.run_job("osm_edits", request, feedback)
        for line in field_jobs.edits_summary(report):
            feedback.pushInfo(line)
        if report.get("conflicts"):
            feedback.pushWarning(
                tr("{count} object(s) were edited in more than one file; see the conflicts above.").format(
                    count=len(report["conflicts"])
                )
            )
        full = dict(report)
        full["check"] = problems
        full["extractChanged"] = changed
        self.write_report(self.parameterAsFileOutput(parameters, "OUTPUT_HTML", context), tr("OSM edits"), full)
        results = {"OUTPUT": output, "REPORT": json.dumps(full, ensure_ascii=False)}
        if change:
            results["CHANGE"] = change
        if upload:
            results["UPLOAD_CHANGE"] = upload
        return results


# ==========================================================================
# Job templates


class NewJobFromTemplate(_MainThreadAlgorithm):
    NAME = "new_job_from_template"
    DISPLAY = "New job from template"
    HELP = (
        "Creates a GeoPackage for a new job with a layer per kind of feature, each with a form "
        "(lists of values to pick from) and a style, adds the layers to the project in a group, "
        "and writes a layer styles file (-styles.yml) beside the GeoPackage, which the package "
        "step uses to draw the layers the same way on devices.<br>"
        "<b>SAR incident</b>: ipp, clues, hazards (points and lines), tracks, assignments (lines "
        "and areas), segments, statistical rings.<br>"
        "<b>Disaster response</b>: damage, sites, road status, access."
    )
    CHOICES = ("sar", "disaster")

    def define(self):
        self.addParameter(
            QgsProcessingParameterEnum(
                "TEMPLATE",
                tr("Template"),
                options=[tr(templates.TEMPLATES[key]["title"]) for key in self.CHOICES],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterString("NAME", tr("Job name (the layer group; empty: the template's)"), optional=True)
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Job GeoPackage"), "GeoPackage (*.gpkg)"))
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the layers in the project"), defaultValue=True)
            )
        )
        self.addOutput(QgsProcessingOutputFile("STYLES", tr("Layer styles file")))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        template = self.CHOICES[self.parameterAsEnum(parameters, "TEMPLATE", context)]
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        if not output.lower().endswith(".gpkg"):
            output += ".gpkg"
        try:
            layers, report = templates.create_job(template, output, context.transformContext())
        except (OSError, ValueError) as error:
            raise QgsProcessingException(str(error)) from error
        for warning in report["warnings"]:
            feedback.pushWarning(warning)
        feedback.pushInfo(tr("Layer styles: {path}").format(path=report["styles"]))
        name = self.parameterAsString(parameters, "NAME", context).strip() or tr(templates.TEMPLATES[template]["title"])
        project = context.project()
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context) and project is not None:
            templates.add_to_project(layers, name, project)
        return {"OUTPUT": output, "STYLES": report["styles"], "REPORT": json.dumps(report, ensure_ascii=False)}


class DrawStatisticalRings(_MainThreadAlgorithm):
    NAME = "draw_statistical_rings"
    DISPLAY = "Draw statistical rings"
    HELP = (
        "Draws search rings around an initial planning point (IPP) from the distances within which "
        "25, 50, 75 and 95% of lost persons of the subject's category were found, in kilometres. "
        "Enter the numbers from the statistics you use; the plugin has none built in. The first "
        "ring is a disc, each next one the band out to its distance. With a rings layer (the "
        "rings layer of a SAR job), the rings are also added to it, in its edit session."
    )
    PERCENTS = (25, 50, 75, 95)

    def define(self):
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                "IPP", tr("Initial planning point (the first point is used)"), [Qgis.ProcessingSourceType.VectorPoint]
            )
        )
        for percent in self.PERCENTS:
            self.addParameter(
                QgsProcessingParameterNumber(
                    f"D{percent}",
                    tr("{percent}% distance (km)").format(percent=percent),
                    Qgis.ProcessingNumberParameterType.Double,
                    minValue=0.0,
                )
            )
        self.addParameter(
            QgsProcessingParameterVectorLayer(
                "RINGS_LAYER",
                tr("Also add the rings to this layer (with a 'percent' column)"),
                [Qgis.ProcessingSourceType.VectorPolygon],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink("OUTPUT", tr("Rings"), Qgis.ProcessingSourceType.VectorPolygon)
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        source = self.parameterAsSource(parameters, "IPP", context)
        if source is None:
            raise QgsProcessingException(tr("Choose the layer with the initial planning point"))
        point = None
        count = 0
        for feature in source.getFeatures():
            geometry = feature.geometry()
            if geometry is None or geometry.isEmpty():
                continue
            count += 1
            if point is None:
                point = geometry.centroid().asPoint()
        if point is None:
            raise QgsProcessingException(tr("The layer has no point"))
        if count > 1:
            feedback.pushWarning(
                tr("The layer has {count} points; the rings are drawn around the first").format(count=count)
            )
        distances = [(percent, self.parameterAsDouble(parameters, f"D{percent}", context)) for percent in self.PERCENTS]
        try:
            rings = templates.ring_polygons(point, distances, source.sourceCrs(), context.transformContext())
        except ValueError as error:
            raise QgsProcessingException(str(error)) from error

        fields = QgsFields()
        fields.append(QgsField("percent", QMetaType.Type.Int))
        fields.append(QgsField("distance_km", QMetaType.Type.Double))
        sink, dest = self.parameterAsSink(
            parameters, "OUTPUT", context, fields, Qgis.WkbType.Polygon, source.sourceCrs()
        )
        if sink is None:
            raise QgsProcessingException(self.invalidSinkError(parameters, "OUTPUT"))
        for (percent, geometry), (_, km) in zip(rings, distances):
            feature = QgsFeature(fields)
            feature.setGeometry(geometry)
            feature.setAttributes([percent, km])
            sink.addFeature(feature, QgsFeatureSink.Flag.FastInsert)

        target = self.parameterAsVectorLayer(parameters, "RINGS_LAYER", context)
        added = 0
        if target is not None:
            added = self._add_to_layer(target, rings, source.sourceCrs(), context)
            feedback.pushInfo(
                tr("Added {count} rings to {name}; save its edits to keep them.").format(
                    count=added, name=target.name()
                )
            )
        report = {"rings": [{"percent": p, "distanceKm": km} for p, km in distances], "addedTo": added}
        return {"OUTPUT": dest, "REPORT": json.dumps(report)}

    @staticmethod
    def _add_to_layer(layer, rings, crs, context):
        index = layer.fields().indexFromName("percent")
        if index < 0:
            raise QgsProcessingException(tr("{name} has no 'percent' column").format(name=layer.name()))
        transform = QgsCoordinateTransform(crs, layer.crs(), context.transformContext())
        if not layer.isEditable() and not layer.startEditing():
            raise QgsProcessingException(tr("{name} cannot be edited").format(name=layer.name()))
        layer.beginEditCommand("Statistical rings")
        features = []
        for percent, geometry in rings:
            copy = QgsGeometry(geometry)
            copy.transform(transform)
            if QgsWkbTypes.isMultiType(layer.wkbType()):
                copy.convertToMultiType()
            feature = QgsFeature(layer.fields())
            feature.setGeometry(copy)
            feature.setAttribute(index, percent)
            features.append(feature)
        ok = layer.addFeatures(features)
        layer.endEditCommand()
        if not ok:
            raise QgsProcessingException(tr("Could not add the rings to {name}").format(name=layer.name()))
        return len(features)


FIELD_ALGORITHMS = (SetFieldStatus, ApplyOsmEdits, NewJobFromTemplate, DrawStatisticalRings)
