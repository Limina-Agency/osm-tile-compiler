# SPDX-License-Identifier: GPL-2.0-or-later
"""The provider's algorithms, one per compiler job (or a short chain)."""

import json
import os
import shutil

from qgis.core import (
    Qgis,
    QgsProcessingException,
    QgsProcessingOutputFolder,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterFolderDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
)

from .. import inputs, settings
from ..backend import field_jobs, jobs
from ..layers import archive_tile_format
from .base import OtcAlgorithm, tr
from .preview_widget import add_preview_parameter

PBF_FILTER = "OSM PBF (*.osm.pbf *.pbf);;All files (*.*)"
ARCHIVE_FILTER = "PMTiles or MBTiles (*.pmtiles *.mbtiles)"
TILE_FORMATS = ("mvt", "mlt")
SCHEMAS = ("openmaptiles", "shortbread", "custom")
SOURCE_MODES = ("present", "fetch", "omit")


def _advanced(parameter):
    parameter.setFlags(parameter.flags() | Qgis.ProcessingParameterFlag.Advanced)
    return parameter


def _zoom(name, description, default, optional=False):
    parameter = QgsProcessingParameterNumber(
        name,
        description,
        Qgis.ProcessingNumberParameterType.Integer,
        defaultValue=default,
        optional=optional,
        minValue=0,
        maxValue=16,
    )
    return parameter


def _file(name, description, file_filter, optional=False, behavior=None):
    parameter = QgsProcessingParameterFile(
        name,
        description,
        behavior=behavior if behavior is not None else Qgis.ProcessingFileParameterBehavior.File,
        fileFilter=file_filter,
        optional=optional,
    )
    return parameter


def _polygon(name="POLYGON", description="Polygon layer limiting the area"):
    return QgsProcessingParameterFeatureSource(
        name, tr(description), [Qgis.ProcessingSourceType.VectorPolygon], optional=True
    )


def _optional_int(parameters, name, algorithm, context):
    if parameters.get(name) in (None, ""):
        return None
    return algorithm.parameterAsInt(parameters, name, context)


def _report_outputs(algorithm):
    algorithm.addParameter(
        QgsProcessingParameterFileDestination(
            "OUTPUT_HTML", tr("Report"), "HTML files (*.html)", optional=True, createByDefault=False
        )
    )


def _check_output_free(path):
    if path and os.path.exists(path):
        raise QgsProcessingException(
            tr("{path} exists already; the compiler does not overwrite files.").format(path=path)
        )


# ==========================================================================
# Basemaps


class CompileBasemap(OtcAlgorithm):
    NAME = "compile_basemap"
    DISPLAY = "Compile OSM basemap"
    KINDS = ("compile_basemap",)
    HELP = (
        "Compiles an OpenStreetMap extract (.osm.pbf, or a Geofabrik region by name) into an "
        "OpenMapTiles-schema vector basemap. MBTiles opens directly in QGIS and is the default; "
        "PMTiles is shown through a local tile server. Limit the area with an extent and/or a "
        "polygon layer, choose zooms, layers, languages and schema, and add project vector "
        "layers as extra tile layers (memory and database layers are saved to a GeoPackage "
        "first). Supplemental datasets (ocean polygons, Natural Earth, lake labels) are taken "
        "from the sources directory; missing ones are left out unless you ask to download them."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER, optional=True))
        self.addParameter(
            QgsProcessingParameterString("AREA", tr("…or Geofabrik region (name, id or ISO code)"), optional=True)
        )
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area to compile"), optional=True))
        self.addParameter(_polygon())
        self.addParameter(
            QgsProcessingParameterBoolean(
                "AREA_ONLY", tr("Read only the OSM data in and near the area (faster)"), defaultValue=False
            )
        )
        self.addParameter(_zoom("MIN_ZOOM", tr("Lowest zoom"), 0))
        self.addParameter(_zoom("MAX_ZOOM", tr("Highest zoom"), 14))
        self.addParameter(
            QgsProcessingParameterEnum(
                "TILE_FORMAT",
                tr("Tile encoding"),
                options=["MVT", "MLT (smaller; QGIS cannot draw it)"],
                defaultValue=0,
            )
        )
        self.addParameter(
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
        self.addParameter(
            _advanced(QgsProcessingParameterString("LAYERS", tr("Only these layers (comma separated)"), optional=True))
        )
        self.addParameter(
            _advanced(QgsProcessingParameterString("EXCLUDE_LAYERS", tr("Leave out these layers"), optional=True))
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
                    "SCHEMA",
                    tr("Tile schema"),
                    options=["OpenMapTiles", "Shortbread", tr("Custom YAML schema")],
                    defaultValue=0,
                )
            )
        )
        self.addParameter(
            _advanced(_file("SCHEMA_FILE", tr("Custom schema (YAML)"), "YAML (*.yml *.yaml)", optional=True))
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    "SAR", tr("Also write the search-and-rescue layer 'sar'"), defaultValue=False
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    "SEARCH_INDEX", tr("Also write a search index for the locator (PMTiles only)"), defaultValue=False
                )
            )
        )
        self.addParameter(_advanced(QgsProcessingParameterString("NAME", tr("Archive name"), optional=True)))
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "DATA_LAYERS",
                tr("Project vector layers to add as tile layers"),
                Qgis.ProcessingSourceType.Vector,
                optional=True,
            )
        )
        add_preview_parameter(self)
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "DATA_ZOOMS", tr("Zooms per data layer (name=min-max; ...)"), optional=True
                )
            )
        )
        self.addParameter(
            QgsProcessingParameterFileDestination("OUTPUT", tr("Basemap"), "MBTiles (*.mbtiles);;PMTiles (*.pmtiles)")
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the basemap in the project"), defaultValue=True)
            )
        )

    def checkParameterValues(self, parameters, context):  # noqa: N802
        ok, message = super().checkParameterValues(parameters, context)
        if not ok:
            return ok, message
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        if self.parameterAsBool(parameters, "SEARCH_INDEX", context) and output.lower().endswith(".mbtiles"):
            return False, tr("A search index needs a PMTiles basemap (.pmtiles)")
        if (
            not self.parameterAsFile(parameters, "INPUT", context)
            and not self.parameterAsString(parameters, "AREA", context).strip()
        ):
            return False, tr("Give an OSM extract or a Geofabrik region")
        return True, ""

    def input_summary(self, parameters, context):
        summary = inputs.Summary(tr("What this compile will use"))
        sources = settings.sources_dir()
        input_pbf = self.parameterAsFile(parameters, "INPUT", context)
        region = self.parameterAsString(parameters, "AREA", context).strip()
        summary.append(
            inputs.extract_section(input_pbf, None if input_pbf else region, os.path.join(sources, "extracts"))
        )
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            summary.error(tr("The lowest zoom is above the highest"))
        bounds, polygon, area = self.preview_area(parameters, context)
        summary.append(
            inputs.area_section(
                bounds,
                polygon,
                self.parameterAsBool(parameters, "AREA_ONLY", context),
                min_zoom=min_zoom,
                max_zoom=max_zoom,
            )
        )
        schema_choice = SCHEMAS[self.parameterAsEnum(parameters, "SCHEMA", context)]
        schema = schema_choice
        if schema_choice == "custom":
            schema = self.parameterAsFile(parameters, "SCHEMA_FILE", context) or None
            if not schema:
                summary.error(tr("Choose the custom schema's YAML file"))
        schema_layers = inputs.schema_layer_names(schema, self.preview_backend()) if schema else []
        section = summary.append(
            inputs.schema_section(
                schema,
                schema_layers,
                only=jobs.split_list(self.parameterAsString(parameters, "LAYERS", context)),
                exclude=jobs.split_list(self.parameterAsString(parameters, "EXCLUDE_LAYERS", context)),
                sar=self.parameterAsBool(parameters, "SAR", context) and schema_choice == "openmaptiles",
                summary=summary,
            )
        )
        languages = jobs.split_list(self.parameterAsString(parameters, "LANGUAGES", context))
        section.add(
            tr("Names"),
            (
                tr("name and name:{langs}").format(langs=", name:".join(languages))
                if languages
                else tr("name and every name:<language> tag")
            ),
        )
        mode = SOURCE_MODES[self.parameterAsEnum(parameters, "SOURCES", context)]
        summary.append(inputs.datasets_section(sources, mode, schema_choice, summary=summary))
        summary.append(
            self.preview_layers(
                parameters,
                "DATA_LAYERS",
                "DATA_ZOOMS",
                context,
                summary,
                area=area,
                reserved=[name for name, _ in schema_layers],
            )
        )
        written = summary.section(tr("Written"))
        output = self.preview_output(parameters, "OUTPUT", context)
        tile_format = TILE_FORMATS[self.parameterAsEnum(parameters, "TILE_FORMAT", context)]
        written.items.append(
            inputs.output_item(
                output, tile_format, self.parameterAsBool(parameters, "LOAD_OUTPUT", context), summary=summary
            )
        )
        if self.parameterAsBool(parameters, "SEARCH_INDEX", context):
            if output and output.lower().endswith(".mbtiles"):
                summary.error(tr("A search index needs a PMTiles basemap (.pmtiles)"))
            stem = os.path.splitext(output)[0] if output else tr("<basemap>")
            written.add(os.path.basename(stem) + "-search.idx", tr("search index for the locator"))
        return summary

    def prepareAlgorithm(self, parameters, context, feedback):  # noqa: N802
        # Project layers are read here, on the main thread.
        self.log_inputs(parameters, context, feedback)
        layers = self.parameterAsLayerList(parameters, "DATA_LAYERS", context) or []
        zooms = self.parameterAsString(parameters, "DATA_ZOOMS", context)
        self._data_layers = self.data_layers(layers, zooms, context, feedback) if layers else []
        return True

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        input_pbf = self.parameterAsFile(parameters, "INPUT", context)
        area_name = self.parameterAsString(parameters, "AREA", context).strip()
        if not input_pbf and not area_name:
            raise QgsProcessingException(tr("Give an OSM extract or a Geofabrik region"))
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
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
            if omit:
                feedback.pushInfo(
                    tr("Leaving out supplemental datasets not in {dir}: {ids}").format(dir=sources, ids=", ".join(omit))
                )
        schema_choice = SCHEMAS[self.parameterAsEnum(parameters, "SCHEMA", context)]
        schema = schema_choice
        if schema_choice == "custom":
            schema = self.parameterAsFile(parameters, "SCHEMA_FILE", context)
            if not schema:
                raise QgsProcessingException(tr("Choose the custom schema's YAML file"))
        tile_format = TILE_FORMATS[self.parameterAsEnum(parameters, "TILE_FORMAT", context)]
        caps = backend.capabilities()
        if tile_format not in caps.tile_formats:
            raise QgsProcessingException(
                tr("The installed compiler cannot write {format} tiles").format(format=tile_format)
            )
        if tile_format == "mlt":
            feedback.pushWarning(tr("QGIS cannot draw MLT tiles; the basemap is for MapLibre viewers."))
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            raise QgsProcessingException(tr("The lowest zoom is above the highest"))
        polygon = self.polygon_file(parameters, "POLYGON", context, feedback)
        area_bounds = self.bounds(parameters, "EXTENT", context)
        languages = self.parameterAsString(parameters, "LANGUAGES", context)
        request = jobs.compile_request(
            input_pbf or None,
            output,
            sources,
            settings.temp_dir(),
            tile_format=tile_format,
            sources_policy=policy,
            omit_sources=omit,
            area_bounds=area_bounds,
            polygon=polygon,
            area_only=self.parameterAsBool(parameters, "AREA_ONLY", context),
            min_zoom=min_zoom,
            max_zoom=max_zoom,
            layers=jobs.split_list(self.parameterAsString(parameters, "LAYERS", context)),
            exclude_layers=jobs.split_list(self.parameterAsString(parameters, "EXCLUDE_LAYERS", context)),
            languages=jobs.split_list(languages) if languages.strip() else None,
            schema=schema,
            sar=self.parameterAsBool(parameters, "SAR", context),
            search_index=self.parameterAsBool(parameters, "SEARCH_INDEX", context),
            data_layers=getattr(self, "_data_layers", None),
            name=self.parameterAsString(parameters, "NAME", context) or None,
        )
        if area_name and not input_pbf:
            if backend.supports("fetch_extract"):
                feedback.pushInfo(tr("Finding {area} in Geofabrik's index").format(area=area_name))
                fetched = self.run_job(
                    "fetch_extract", {"directory": os.path.join(sources, "extracts"), "area": area_name}, feedback
                )
                request["inputPbf"] = fetched["path"]
            elif backend.cli is not None and backend.cli.capabilities().legacy:
                request["geofabrikArea"] = area_name
                request["downloadDir"] = os.path.join(sources, "extracts")
                os.makedirs(request["downloadDir"], exist_ok=True)
            else:
                raise QgsProcessingException(
                    tr("The installed compiler cannot download Geofabrik extracts; give a .osm.pbf")
                )
        result = self.run_job("compile_basemap", request, feedback)
        feedback.pushInfo(tr("Wrote {path}").format(path=output))
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context) and tile_format == "mvt":
            name = self.parameterAsString(parameters, "NAME", context) or os.path.splitext(os.path.basename(output))[0]
            style = (
                self.style_for(output, feedback, sar=request.get("sar", False))
                if schema_choice == "openmaptiles"
                else None
            )
            self.load_on_completion("tiles" if output.lower().endswith(".mbtiles") else "pmtiles", output, name, style)
        return {"OUTPUT": output, "RESULT": json.dumps(result, ensure_ascii=False)}


class DownloadDatasets(OtcAlgorithm):
    NAME = "download_datasets"
    DISPLAY = "Download supplemental datasets"
    KINDS = ("fetch_sources",)
    HELP = (
        "Downloads (or checks) the supplemental datasets a basemap uses beside OSM: ocean "
        "polygons (about 1 GB), Natural Earth and lake centerlines, into the sources "
        "directory. These are data files, checked against their recorded SHA-256."
    )

    def define(self):
        self.addParameter(
            QgsProcessingParameterEnum(
                "DATASETS",
                tr("Datasets"),
                options=list(jobs.DATASETS),
                allowMultiple=True,
                defaultValue=list(range(len(jobs.DATASETS))),
            )
        )
        self.addParameter(
            _file(
                "DIRECTORY",
                tr("Sources directory (empty: the plugin's)"),
                "",
                optional=True,
                behavior=Qgis.ProcessingFileParameterBehavior.Folder,
            )
        )
        self.addOutput(QgsProcessingOutputFolder("OUTPUT", tr("Sources directory")))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        directory = self.parameterAsFile(parameters, "DIRECTORY", context) or settings.sources_dir()
        chosen = self.parameterAsEnums(parameters, "DATASETS", context)
        datasets = [list(jobs.DATASETS)[index] for index in chosen] or list(jobs.DATASETS)
        self.run_job("fetch_sources", {"directory": directory, "datasets": datasets, "mode": "verify"}, feedback)
        return {"OUTPUT": directory}


class InspectArchive(OtcAlgorithm):
    NAME = "inspect_archive"
    DISPLAY = "Inspect archive"
    GROUP = "Archives"
    GROUP_ID = "archives"
    KINDS = ("inspect",)
    HELP = "Describes a PMTiles archive: header, metadata, tile sizes per zoom, and any problems."

    def define(self):
        self.addParameter(_file("INPUT", tr("Archive"), "PMTiles (*.pmtiles)"))
        _report_outputs(self)

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        archive = self.parameterAsFile(parameters, "INPUT", context)
        report = self.run_job(self.KINDS[0], {"archive": archive}, feedback)
        html = self.parameterAsFileOutput(parameters, "OUTPUT_HTML", context)
        self.write_report(html, self.DISPLAY, report)
        problems = report.get("problem_count")
        if problems:
            feedback.pushWarning(tr("{count} problems").format(count=problems))
        feedback.pushInfo(json.dumps(report, indent=1, ensure_ascii=False)[:4000])
        return {"REPORT": json.dumps(report, ensure_ascii=False), "OUTPUT_HTML": html}


class VerifyArchive(InspectArchive):
    NAME = "verify_archive"
    DISPLAY = "Verify archive"
    KINDS = ("verify",)
    HELP = "Checks a PMTiles archive's layout and every tile's encoding; fails if anything is wrong."


class CutArea(OtcAlgorithm):
    NAME = "cut_area"
    DISPLAY = "Cut area from PMTiles"
    GROUP = "Archives"
    GROUP_ID = "archives"
    KINDS = ("extract",)
    HELP = (
        "Cuts the tiles within an extent, a polygon and zooms out of a PMTiles archive (a file or "
        "an https:// URL read by range requests) into a new one, byte for byte."
    )

    def define(self):
        self.addParameter(QgsProcessingParameterString("INPUT", tr("PMTiles archive (path or URL)")))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area"), optional=True))
        self.addParameter(_polygon())
        self.addParameter(_zoom("MIN_ZOOM", tr("Lowest zoom"), None, optional=True))
        self.addParameter(_zoom("MAX_ZOOM", tr("Highest zoom"), None, optional=True))
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Cut archive"), "PMTiles (*.pmtiles)"))
        self.addParameter(
            _advanced(QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Show it in the project"), defaultValue=False))
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        source = self.parameterAsString(parameters, "INPUT", context).strip()
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        request = jobs.extract_request(
            source,
            output,
            area_bounds=self.bounds(parameters, "EXTENT", context),
            polygon=self.polygon_file(parameters, "POLYGON", context, feedback),
            min_zoom=_optional_int(parameters, "MIN_ZOOM", self, context),
            max_zoom=_optional_int(parameters, "MAX_ZOOM", self, context),
        )
        report = self.run_job("extract", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("pmtiles", output, os.path.splitext(os.path.basename(output))[0])
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class ExportForDevices(OtcAlgorithm):
    NAME = "export_for_devices"
    DISPLAY = "Export for devices"
    GROUP = "Archives"
    GROUP_ID = "archives"
    KINDS = ("write_style_pack",)
    HELP = (
        "Writes a folder to copy to a phone or tablet: the PMTiles archive (cut to an extent "
        "when one is given) and an offline style pack (style.json, the fonts its labels need, "
        "the sprite and LICENSE.md), so a MapLibre app shows the map with no network."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("PMTiles archive"), "PMTiles (*.pmtiles)"))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Cut to this area first"), optional=True))
        self.addParameter(
            QgsProcessingParameterString(
                "LANGUAGES", tr("Also fonts for these languages (comma separated)"), optional=True
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "ARCHIVE_URL", tr("Archive URL in the style (empty: pmtiles://<file name>)"), optional=True
                )
            )
        )
        self.addParameter(
            _advanced(QgsProcessingParameterBoolean("SAR", tr("Draw the 'sar' layer"), defaultValue=False))
        )
        self.addParameter(QgsProcessingParameterFolderDestination("OUTPUT", tr("Folder for the device")))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        archive = self.parameterAsFile(parameters, "INPUT", context)
        folder = self.parameterAsString(parameters, "OUTPUT", context)
        os.makedirs(folder, exist_ok=True)
        target = os.path.join(folder, os.path.basename(archive))
        _check_output_free(target)
        area = self.bounds(parameters, "EXTENT", context)
        if area:
            self.run_job("extract", jobs.extract_request(archive, target, area_bounds=area), feedback)
        else:
            feedback.setProgressText(tr("Copying the archive"))
            shutil.copyfile(archive, target)
        url = (
            self.parameterAsString(parameters, "ARCHIVE_URL", context).strip()
            or f"pmtiles://{os.path.basename(target)}"
        )
        style_dir = os.path.join(folder, "style")
        _check_output_free(style_dir)
        report = self.run_job(
            "write_style_pack",
            jobs.style_pack_request(
                style_dir,
                url,
                archive_file=target,
                languages=jobs.split_list(self.parameterAsString(parameters, "LANGUAGES", context)),
                sar=self.parameterAsBool(parameters, "SAR", context),
                tile_format=archive_tile_format(target),
            ),
            feedback,
        )
        return {"OUTPUT": folder, "REPORT": json.dumps(report, ensure_ascii=False)}


class TileSizeGrid(OtcAlgorithm):
    NAME = "tile_size_grid"
    DISPLAY = "Tile size grid"
    GROUP = "Archives"
    GROUP_ID = "archives"
    KINDS = ("tile_size_grid",)
    HELP = "Writes each tile of an archive as a polygon with its size, to find the heavy places."

    def define(self):
        self.addParameter(_file("INPUT", tr("Archive"), ARCHIVE_FILTER))
        self.addParameter(_zoom("ZOOM", tr("Zoom (empty: the highest)"), None, optional=True))
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Tile grid"), "GeoJSON (*.geojson)"))
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the grid in the project"), defaultValue=True)
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        archive = self.parameterAsFile(parameters, "INPUT", context)
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        report = self.run_job(
            "tile_size_grid",
            jobs.tile_size_grid_request(archive, output, _optional_int(parameters, "ZOOM", self, context)),
            feedback,
        )
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("vector", output, tr("Tile sizes"))
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class DataLayersToTiles(OtcAlgorithm):
    NAME = "data_layers_to_tiles"
    DISPLAY = "Data layers to vector tiles"
    KINDS = ("compile_data_layers",)
    HELP = (
        "Writes project vector layers (each one tile layer) to a vector tile archive without an "
        "OSM basemap. Memory and database layers are saved to a GeoPackage first."
    )

    def define(self):
        self.addParameter(
            QgsProcessingParameterMultipleLayers("LAYERS", tr("Vector layers"), Qgis.ProcessingSourceType.Vector)
        )
        self.addParameter(_zoom("MIN_ZOOM", tr("Lowest zoom"), 0))
        self.addParameter(_zoom("MAX_ZOOM", tr("Highest zoom"), 14))
        self.addParameter(
            _advanced(
                QgsProcessingParameterString("DATA_ZOOMS", tr("Zooms per layer (name=min-max; ...)"), optional=True)
            )
        )
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area (empty: the layers')"), optional=True))
        self.addParameter(
            QgsProcessingParameterEnum("TILE_FORMAT", tr("Tile encoding"), options=["MVT", "MLT"], defaultValue=0)
        )
        add_preview_parameter(self)
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "OUTPUT", tr("Vector tiles"), "MBTiles (*.mbtiles);;PMTiles (*.pmtiles)"
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the tiles in the project"), defaultValue=True)
            )
        )

    def input_summary(self, parameters, context):
        summary = inputs.Summary(tr("What these vector tiles will hold"))
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            summary.error(tr("The lowest zoom is above the highest"))
        bounds, _polygon, area = self.preview_area(parameters, context, polygon=None)
        summary.append(
            inputs.area_section(bounds, whole=tr("the layers' extent"), min_zoom=min_zoom, max_zoom=max_zoom)
        )
        section = summary.append(
            self.preview_layers(parameters, "LAYERS", "DATA_ZOOMS", context, summary, area=area, title=tr("Layers"))
        )
        if not section.count(inputs.INCLUDED) and not section.count(inputs.WARNING):
            summary.error(tr("Choose at least one vector layer"))
        written = summary.section(tr("Written"))
        written.items.append(
            inputs.output_item(
                self.preview_output(parameters, "OUTPUT", context),
                TILE_FORMATS[self.parameterAsEnum(parameters, "TILE_FORMAT", context)],
                self.parameterAsBool(parameters, "LOAD_OUTPUT", context),
                summary=summary,
            )
        )
        return summary

    def prepareAlgorithm(self, parameters, context, feedback):  # noqa: N802
        self.log_inputs(parameters, context, feedback)
        layers = self.parameterAsLayerList(parameters, "LAYERS", context) or []
        if not layers:
            raise QgsProcessingException(tr("Choose at least one vector layer"))
        zooms = self.parameterAsString(parameters, "DATA_ZOOMS", context)
        self._data_layers = self.data_layers(layers, zooms, context, feedback)
        return True

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        tile_format = TILE_FORMATS[self.parameterAsEnum(parameters, "TILE_FORMAT", context)]
        request = jobs.compile_data_layers_request(
            self._data_layers,
            output,
            min_zoom=self.parameterAsInt(parameters, "MIN_ZOOM", context),
            max_zoom=self.parameterAsInt(parameters, "MAX_ZOOM", context),
            tile_format=tile_format,
            area_bounds=self.bounds(parameters, "EXTENT", context),
        )
        report = self.run_job("compile_data_layers", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context) and tile_format == "mvt":
            self.load_on_completion(
                "tiles" if output.lower().endswith(".mbtiles") else "pmtiles",
                output,
                os.path.splitext(os.path.basename(output))[0],
            )
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


# ==========================================================================
# OSM extracts


class _ExtractAlgorithm(OtcAlgorithm):
    GROUP = "OSM extracts"
    GROUP_ID = "extracts"


class ExtractOsmLayers(_ExtractAlgorithm):
    NAME = "extract_osm_layers"
    DISPLAY = "Extract OSM layers"
    KINDS = ("osm_layers",)
    HELP = (
        "Writes OSM features of an extract to a GeoPackage (or GeoJSON) as points, lines and "
        "polygons, and route relations as routes, with their tags. With a polygon layer, the "
        "extent is not used. Tag filters: one per line, each an AND of comma-separated terms "
        "(key, key=value, key=v1|v2, key!=value, !key, key=*); the lines are OR'ed. Example: "
        "<code>amenity=shelter|hut,access!=private</code>."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        self.addParameter(
            QgsProcessingParameterString("FILTERS", tr("Tag filters (one per line)"), multiLine=True, optional=True)
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                "GEOMETRY",
                tr("Geometry layers"),
                options=[tr("Points"), tr("Lines"), tr("Polygons")],
                allowMultiple=True,
                defaultValue=[0, 1, 2],
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "ROUTES", tr("Route relations to write (hiking, bicycle, bus, ...)"), optional=True
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    "TAGS",
                    tr("More tags as columns of their own (the field:* tags always are; all tags stay in 'tags')"),
                    optional=True,
                )
            )
        )
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area"), optional=True))
        self.addParameter(_polygon())
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "OUTPUT", tr("OSM layers"), "GeoPackage (*.gpkg);;GeoJSON (*.geojson)"
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the layers in the project"), defaultValue=True)
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        extra_tags = jobs.split_list(self.parameterAsString(parameters, "TAGS", context)) or []
        request = jobs.osm_layers_request(
            self.parameterAsFile(parameters, "INPUT", context),
            output,
            geometry=[
                ("point", "line", "polygon")[index] for index in self.parameterAsEnums(parameters, "GEOMETRY", context)
            ],
            filters=jobs.split_filters(self.parameterAsString(parameters, "FILTERS", context)),
            area_bounds=self.bounds(parameters, "EXTENT", context),
            polygon=self.polygon_file(parameters, "POLYGON", context, feedback),
            tags=list(field_jobs.FIELD_KEYS) + [key for key in extra_tags if key not in field_jobs.FIELD_KEYS],
            routes=jobs.split_list(self.parameterAsString(parameters, "ROUTES", context)),
        )
        # Field tags get columns of their own so edits land in them; every
        # other tag stays in the tags JSON.
        request["allTags"] = True
        report = self.run_job("osm_layers", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("vector", output, os.path.splitext(os.path.basename(output))[0])
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class OsmTagCensus(_ExtractAlgorithm):
    NAME = "osm_tag_census"
    DISPLAY = "OSM tag census"
    KINDS = ("osm_tag_census",)
    HELP = (
        "Counts how often each tag key occurs in an extract, with its commonest values, optionally "
        "within an area; or, for one key, every value it has."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        self.addParameter(QgsProcessingParameterString("KEY", tr("Only this key, with all its values"), optional=True))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area"), optional=True))
        self.addParameter(_polygon())
        self.addParameter(
            QgsProcessingParameterNumber(
                "TOP",
                tr("Commonest values listed per key"),
                Qgis.ProcessingNumberParameterType.Integer,
                defaultValue=20,
                minValue=1,
            )
        )
        _report_outputs(self)

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        request = jobs.osm_tag_census_request(
            self.parameterAsFile(parameters, "INPUT", context),
            key=self.parameterAsString(parameters, "KEY", context).strip() or None,
            area_bounds=self.bounds(parameters, "EXTENT", context),
            polygon=self.polygon_file(parameters, "POLYGON", context, feedback),
            top=self.parameterAsInt(parameters, "TOP", context),
        )
        report = self.run_job("osm_tag_census", request, feedback)
        html = self.parameterAsFileOutput(parameters, "OUTPUT_HTML", context)
        self.write_report(html, self.DISPLAY, report)
        feedback.pushInfo(json.dumps(report, indent=1, ensure_ascii=False)[:4000])
        return {"REPORT": json.dumps(report, ensure_ascii=False), "OUTPUT_HTML": html}


class ExtractInfo(_ExtractAlgorithm):
    NAME = "extract_info"
    DISPLAY = "Extract info"
    KINDS = ("pbf_info",)
    HELP = (
        "Describes an OSM extract: its header (box, replication state), and how many nodes, ways and "
        "relations it holds."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        _report_outputs(self)

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        report = self.run_job(
            "pbf_info", jobs.pbf_info_request(self.parameterAsFile(parameters, "INPUT", context)), feedback
        )
        html = self.parameterAsFileOutput(parameters, "OUTPUT_HTML", context)
        self.write_report(html, self.DISPLAY, report)
        feedback.pushInfo(json.dumps(report, indent=1, ensure_ascii=False)[:4000])
        return {"REPORT": json.dumps(report, ensure_ascii=False), "OUTPUT_HTML": html}


class UpdateExtract(_ExtractAlgorithm):
    NAME = "update_extract"
    DISPLAY = "Update extract"
    KINDS = ("update",)
    HELP = (
        "Experimental. Applies OSM change files (.osc, .osc.gz) and/or the diffs a replication "
        "server published since the extract, and writes the updated extract, without a database."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "CHANGES", tr("Change files (.osc, .osc.gz)"), Qgis.ProcessingSourceType.File, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                "REPLICATION",
                tr("Replication diffs"),
                options=[tr("None"), tr("The server the extract names (Geofabrik)"), "minute", "hour", "day"],
                defaultValue=1,
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    "MAX_DIFFS",
                    tr("Most diffs to download"),
                    Qgis.ProcessingNumberParameterType.Integer,
                    defaultValue=2000,
                    minValue=1,
                )
            )
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Updated extract"), "OSM PBF (*.osm.pbf)"))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        changes = self.parameterAsFileList(parameters, "CHANGES", context) if parameters.get("CHANGES") else []
        replication = [None, "header", "minute", "hour", "day"][
            self.parameterAsEnum(parameters, "REPLICATION", context)
        ]
        if not changes and not replication:
            raise QgsProcessingException(tr("Give change files or choose replication diffs"))
        request = jobs.update_request(
            self.parameterAsFile(parameters, "INPUT", context),
            output,
            change_files=changes,
            replication=replication,
            max_diffs=self.parameterAsInt(parameters, "MAX_DIFFS", context) if replication else None,
        )
        report = self.run_job("update", request, feedback)
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class WhatChanged(_ExtractAlgorithm):
    NAME = "what_changed"
    DISPLAY = "What changed"
    KINDS = ("changed_area",)
    HELP = "Writes where OSM change files reach in an extract, as boxes in GeoJSON: what a basemap update redraws."

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                "CHANGES", tr("Change files (.osc, .osc.gz)"), Qgis.ProcessingSourceType.File
            )
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Changed area"), "GeoJSON (*.geojson)"))
        self.addParameter(
            _advanced(QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open it in the project"), defaultValue=True))
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        changes = self.parameterAsFileList(parameters, "CHANGES", context)
        if not changes:
            raise QgsProcessingException(tr("Give at least one change file"))
        report = self.run_job(
            "changed_area",
            jobs.changed_area_request(self.parameterAsFile(parameters, "INPUT", context), changes, output),
            feedback,
        )
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("vector", output, tr("Changed area"))
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class MergeExtracts(_ExtractAlgorithm):
    NAME = "merge_extracts"
    DISPLAY = "Merge extracts"
    KINDS = ("pbf_merge",)
    HELP = "Merges OSM extracts (neighbouring regions, say) into one .osm.pbf; objects in several are kept once."

    def define(self):
        self.addParameter(
            QgsProcessingParameterMultipleLayers("INPUTS", tr("OSM extracts"), Qgis.ProcessingSourceType.File)
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Merged extract"), "OSM PBF (*.osm.pbf)"))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        inputs = self.parameterAsFileList(parameters, "INPUTS", context)
        if len(inputs) < 2:
            raise QgsProcessingException(tr("Give at least two extracts"))
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        report = self.run_job("pbf_merge", jobs.pbf_merge_request(inputs, output), feedback)
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class ClipExtract(_ExtractAlgorithm):
    NAME = "clip_extract"
    DISPLAY = "Clip extract to PBF"
    KINDS = ("pbf_clip",)
    HELP = (
        "Writes the part of an OSM extract within an extent or polygon (and, optionally, only "
        "objects matching tag filters) to a new .osm.pbf, ready to compile."
    )

    def define(self):
        self.addParameter(_file("INPUT", tr("OSM extract (.osm.pbf)"), PBF_FILTER))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area"), optional=True))
        self.addParameter(_polygon())
        self.addParameter(
            QgsProcessingParameterString("FILTERS", tr("Tag filters (one per line)"), multiLine=True, optional=True)
        )
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Clipped extract"), "OSM PBF (*.osm.pbf)"))

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        area = self.bounds(parameters, "EXTENT", context)
        polygon = self.polygon_file(parameters, "POLYGON", context, feedback)
        if not area and not polygon:
            raise QgsProcessingException(tr("Give an extent or a polygon layer"))
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        request = jobs.pbf_clip_request(
            self.parameterAsFile(parameters, "INPUT", context),
            output,
            area_bounds=area,
            polygon=polygon,
            filters=jobs.split_filters(self.parameterAsString(parameters, "FILTERS", context)),
        )
        report = self.run_job("pbf_clip", request, feedback)
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


ALGORITHMS = (
    CompileBasemap,
    DownloadDatasets,
    InspectArchive,
    VerifyArchive,
    CutArea,
    ExportForDevices,
    ExtractOsmLayers,
    OsmTagCensus,
    UpdateExtract,
    WhatChanged,
    MergeExtracts,
    ClipExtract,
    ExtractInfo,
    DataLayersToTiles,
    TileSizeGrid,
)
