# SPDX-License-Identifier: GPL-2.0-or-later
"""Terrain tools: elevation rasters to raster-dem tiles, contour lines and
one merged GeoTIFF; and adding layers to an existing archive."""

import json
import os

from qgis.core import (
    Qgis,
    QgsProcessingException,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsProviderRegistry,
)

from .. import inputs
from ..backend import jobs
from ..layers import archive_tile_format
from .base import OtcAlgorithm, tr
from .preview_widget import add_preview_parameter

ENCODINGS = ("terrarium", "mapbox")
IMAGE_FORMATS = ("png", "webp")
RESAMPLINGS = ("bilinear", "nearest", "cubic")


def _advanced(parameter):
    parameter.setFlags(parameter.flags() | Qgis.ProcessingParameterFlag.Advanced)
    return parameter


def _zoom(name, description, default, optional=False, maximum=16):
    return QgsProcessingParameterNumber(
        name,
        description,
        Qgis.ProcessingNumberParameterType.Integer,
        defaultValue=default,
        optional=optional,
        minValue=0,
        maxValue=maximum,
    )


def _check_output_free(path):
    if path and os.path.exists(path):
        raise QgsProcessingException(
            tr("{path} exists already; the compiler does not overwrite files.").format(path=path)
        )


def raster_path(layer):
    """The file or URL the compiler reads for a raster layer: a GeoTIFF's
    path, or the https:// URL of a COG QGIS reads through /vsicurl/."""
    if layer.providerType() != "gdal":
        raise QgsProcessingException(
            tr("{name} is not a GeoTIFF (it comes from {provider}); save it as a GeoTIFF first").format(
                name=layer.name(), provider=layer.providerType()
            )
        )
    parts = QgsProviderRegistry.instance().decodeUri("gdal", layer.source())
    path = parts.get("path") or layer.source()
    if path.startswith("/vsicurl/"):
        return path[len("/vsicurl/") :]
    return path


def add_dem_parameters(algorithm, name="DEMS", optional=False, description=None):
    """The source parameters every terrain tool shares: the rasters in
    priority order, their vertical datums and the seam blend width."""
    algorithm.addParameter(
        QgsProcessingParameterMultipleLayers(
            name,
            description or tr("Elevation rasters (GeoTIFF/COG), highest priority first"),
            Qgis.ProcessingSourceType.Raster,
            optional=optional,
        )
    )
    algorithm.addParameter(
        QgsProcessingParameterBoolean(
            "ELLIPSOIDAL",
            tr("Heights are above the WGS84 ellipsoid (GNSS, some lidar), not above sea level"),
            defaultValue=False,
        )
    )
    algorithm.addParameter(
        _advanced(
            QgsProcessingParameterString(
                "VERTICAL_DATUMS",
                tr("Vertical datum per raster, in the same order (orthometric/ellipsoidal, comma separated)"),
                optional=True,
            )
        )
    )
    algorithm.addParameter(
        QgsProcessingParameterNumber(
            "BLEND",
            tr("Seam blend width where rasters meet (metres, 0: none)"),
            Qgis.ProcessingNumberParameterType.Double,
            defaultValue=0,
            minValue=0,
        )
    )


def dem_sources(algorithm, parameters, context, name="DEMS"):
    """The ``sources`` list for the rasters of parameter ``name`` (project
    layers or files, in the order given), or [] when none."""
    if parameters.get(name) in (None, "", []):
        return []
    layers = algorithm.parameterAsLayerList(parameters, name, context) or []
    paths = [raster_path(layer) for layer in layers]
    datums = jobs.split_list(algorithm.parameterAsString(parameters, "VERTICAL_DATUMS", context)) or []
    try:
        return jobs.raster_sources(
            paths, datums, ellipsoidal=algorithm.parameterAsBool(parameters, "ELLIPSOIDAL", context)
        )
    except ValueError as error:
        raise QgsProcessingException(str(error)) from error


def blend_width(algorithm, parameters, context):
    if parameters.get("BLEND") in (None, ""):
        return None
    return algorithm.parameterAsDouble(parameters, "BLEND", context) or None


class _TerrainAlgorithm(OtcAlgorithm):
    GROUP = "Terrain"
    GROUP_ID = "terrain"

    def prepareAlgorithm(self, parameters, context, feedback):  # noqa: N802
        # Project layers are read here, on the main thread.
        self._sources = dem_sources(self, parameters, context)
        if not self._sources:
            raise QgsProcessingException(tr("Choose at least one elevation raster"))
        return True


class DemToTerrain(_TerrainAlgorithm):
    NAME = "dem_to_terrain"
    DISPLAY = "DEM to terrain tiles"
    KINDS = ("dem",)
    HELP = (
        "Makes raster-dem elevation tiles (Terrarium or Mapbox Terrain-RGB) from elevation rasters, "
        "for hillshading and 3D terrain in MapLibre, and as an elevation layer in QGIS. Where rasters "
        "overlap, the first in the list wins; the seam blend width feathers the edge of a finer "
        "raster over a coarser one. Heights above the WGS84 ellipsoid are moved to sea level."
    )

    def define(self):
        add_dem_parameters(self)
        self.addParameter(
            QgsProcessingParameterEnum(
                "ENCODING", tr("Encoding"), options=["Terrarium", "Mapbox Terrain-RGB"], defaultValue=0
            )
        )
        self.addParameter(_zoom("MIN_ZOOM", tr("Lowest zoom"), 0, maximum=18))
        self.addParameter(_zoom("MAX_ZOOM", tr("Highest zoom (empty: from the rasters' resolution)"), None, True, 18))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area (empty: the rasters')"), optional=True))
        self.addParameter(
            _advanced(QgsProcessingParameterEnum("TILE_SIZE", tr("Tile size"), options=["512", "256"], defaultValue=0))
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterEnum(
                    "FORMAT", tr("Image format"), options=["PNG", "WebP (lossless)"], defaultValue=0
                )
            )
        )
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "OUTPUT", tr("Terrain tiles"), "PMTiles (*.pmtiles);;MBTiles (*.mbtiles)"
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    "LOAD_OUTPUT", tr("Show the terrain in the project (as elevation)"), defaultValue=True
                )
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        max_zoom = None
        if parameters.get("MAX_ZOOM") not in (None, ""):
            max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        request = jobs.dem_request(
            self._sources,
            output,
            encoding=ENCODINGS[self.parameterAsEnum(parameters, "ENCODING", context)],
            image_format=IMAGE_FORMATS[self.parameterAsEnum(parameters, "FORMAT", context)],
            tile_size=(512, 256)[self.parameterAsEnum(parameters, "TILE_SIZE", context)],
            min_zoom=self.parameterAsInt(parameters, "MIN_ZOOM", context),
            max_zoom=max_zoom,
            area_bounds=self.bounds(parameters, "EXTENT", context),
            blend_width=blend_width(self, parameters, context),
        )
        report = self.run_job("dem", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("terrain", output, os.path.splitext(os.path.basename(output))[0])
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class ContoursFromDem(_TerrainAlgorithm):
    NAME = "contours_from_dem"
    DISPLAY = "Contours from DEM"
    KINDS = ("contours",)
    HELP = (
        "Traces contour lines from elevation rasters into a vector tile archive (layer 'contour', "
        "lines with ele in metres and level 1 on major lines). Interval: auto (from 200:1000 m at "
        "zoom 8 to 10:50 m at zoom 13), a minor interval in metres, or MINOR:MAJOR such as 10:50."
    )

    def define(self):
        add_dem_parameters(self)
        self.addParameter(QgsProcessingParameterString("INTERVAL", tr("Interval"), defaultValue="auto"))
        self.addParameter(_zoom("MIN_ZOOM", tr("Lowest zoom"), 9))
        self.addParameter(_zoom("MAX_ZOOM", tr("Highest zoom"), 14))
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area (empty: the rasters')"), optional=True))
        self.addParameter(
            _advanced(QgsProcessingParameterString("LAYER", tr("Tile layer name"), defaultValue="contour"))
        )
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "OUTPUT", tr("Contour tiles"), "MBTiles (*.mbtiles);;PMTiles (*.pmtiles)"
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open the contours in the project"), defaultValue=True)
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        min_zoom = self.parameterAsInt(parameters, "MIN_ZOOM", context)
        max_zoom = self.parameterAsInt(parameters, "MAX_ZOOM", context)
        if min_zoom > max_zoom:
            raise QgsProcessingException(tr("The lowest zoom is above the highest"))
        request = jobs.contours_request(
            self._sources,
            output,
            interval=self.parameterAsString(parameters, "INTERVAL", context),
            min_zoom=min_zoom,
            max_zoom=max_zoom,
            layer=jobs.tile_layer_name(self.parameterAsString(parameters, "LAYER", context) or "contour"),
            area_bounds=self.bounds(parameters, "EXTENT", context),
            blend_width=blend_width(self, parameters, context),
        )
        report = self.run_job("contours", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion(
                "tiles" if output.lower().endswith(".mbtiles") else "pmtiles",
                output,
                os.path.splitext(os.path.basename(output))[0],
            )
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class MergeDems(_TerrainAlgorithm):
    NAME = "merge_dems"
    DISPLAY = "Merge DEMs"
    KINDS = ("raster_mosaic",)
    HELP = (
        "Merges elevation rasters into one Cloud Optimized GeoTIFF (one float32 band, empty where no "
        "raster has data), reprojected to one coordinate system. Where rasters overlap, the first in "
        "the list wins; the seam blend width feathers the edges. Heights above the WGS84 ellipsoid "
        "are moved to sea level, so every source ends up in the same vertical datum."
    )

    def define(self):
        add_dem_parameters(self)
        self.addParameter(
            QgsProcessingParameterString("CRS", tr("Coordinate system (EPSG code)"), defaultValue="EPSG:3857")
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    "RESOLUTION",
                    tr("Pixel size in the system's units (0: the finest raster's)"),
                    Qgis.ProcessingNumberParameterType.Double,
                    defaultValue=0,
                    minValue=0,
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterEnum("RESAMPLING", tr("Resampling"), options=list(RESAMPLINGS), defaultValue=0)
            )
        )
        self.addParameter(QgsProcessingParameterExtent("EXTENT", tr("Area (empty: the rasters')"), optional=True))
        self.addParameter(QgsProcessingParameterFileDestination("OUTPUT", tr("Merged DEM"), "GeoTIFF (*.tif)"))
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    "LOAD_OUTPUT", tr("Open the merged DEM in the project"), defaultValue=True
                )
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        _check_output_free(output)
        request = jobs.raster_mosaic_request(
            self._sources,
            output,
            crs=self.parameterAsString(parameters, "CRS", context).strip() or None,
            resolution=self.parameterAsDouble(parameters, "RESOLUTION", context) or None,
            area_bounds=self.bounds(parameters, "EXTENT", context),
            blend_width=blend_width(self, parameters, context),
            # bilinear is the compiler's default.
            resampling=(
                RESAMPLINGS[self.parameterAsEnum(parameters, "RESAMPLING", context)]
                if self.parameterAsEnum(parameters, "RESAMPLING", context)
                else None
            ),
        )
        report = self.run_job("raster_mosaic", request, feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion("raster", output, os.path.splitext(os.path.basename(output))[0])
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


class AppendLayers(OtcAlgorithm):
    NAME = "append_layers"
    DISPLAY = "Append layers to archive"
    GROUP = "Archives"
    GROUP_ID = "archives"
    KINDS = ("append_layers",)
    HELP = (
        "Adds project vector layers (each one tile layer) to an existing PMTiles or MBTiles archive, "
        "written as a new archive: the archive's tiles are kept and the layers' features added to "
        "them. Memory and database layers are saved to a GeoPackage first."
    )

    def define(self):
        self.addParameter(
            QgsProcessingParameterFile(
                "ARCHIVE",
                tr("Archive"),
                behavior=Qgis.ProcessingFileParameterBehavior.File,
                fileFilter="PMTiles or MBTiles (*.pmtiles *.mbtiles)",
            )
        )
        self.addParameter(
            QgsProcessingParameterMultipleLayers("LAYERS", tr("Vector layers to add"), Qgis.ProcessingSourceType.Vector)
        )
        add_preview_parameter(self)
        self.addParameter(
            _advanced(
                QgsProcessingParameterString("DATA_ZOOMS", tr("Zooms per layer (name=min-max; ...)"), optional=True)
            )
        )
        self.addParameter(
            QgsProcessingParameterFileDestination(
                "OUTPUT", tr("Archive with the layers"), "PMTiles (*.pmtiles);;MBTiles (*.mbtiles)"
            )
        )
        self.addParameter(
            _advanced(QgsProcessingParameterBoolean("LOAD_OUTPUT", tr("Open it in the project"), defaultValue=True))
        )

    def input_summary(self, parameters, context):
        from ..backend.pmtiles import archive_metadata, vector_layer_names

        summary = inputs.Summary(tr("What this run will use"))
        archive = self.parameterAsFile(parameters, "ARCHIVE", context)
        section = summary.section(tr("Archive read"))
        existing = []
        if not archive:
            section.add(tr("No archive chosen yet"), "", inputs.WARNING)
        elif not os.path.isfile(archive):
            section.add(os.path.basename(archive), tr("does not exist"), inputs.WARNING)
        else:
            info = archive_metadata(archive) or {}
            existing = vector_layer_names(archive)
            detail = [inputs.file_size(os.path.getsize(archive))]
            if info.get("min_zoom") is not None:
                detail.append(inputs.zoom_range(info.get("min_zoom"), info.get("max_zoom")))
            detail.append(tr("its tiles are kept"))
            section.add(os.path.basename(archive), "; ".join(detail) + f"; {archive}", inputs.INCLUDED)
            section.add(
                tr("Layers it has"),
                ", ".join(existing) if existing else tr("none listed in its metadata"),
            )
        added = summary.append(
            self.preview_layers(
                parameters, "LAYERS", "DATA_ZOOMS", context, summary, title=tr("Layers added"), reserved=existing
            )
        )
        if not added.count(inputs.INCLUDED) and not added.count(inputs.WARNING):
            summary.error(tr("Choose at least one vector layer"))
        output = self.preview_output(parameters, "OUTPUT", context)
        if output and archive and os.path.abspath(output) == os.path.abspath(archive):
            summary.error(tr("Write to a new archive, not over the one read"))
        tile_format = "mlt" if archive and archive_tile_format(archive) == "mlt" else "mvt"
        summary.section(tr("Written")).items.append(
            inputs.output_item(output, tile_format, self.parameterAsBool(parameters, "LOAD_OUTPUT", context), summary)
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
        archive = self.parameterAsFile(parameters, "ARCHIVE", context)
        output = self.parameterAsFileOutput(parameters, "OUTPUT", context)
        if os.path.abspath(output) == os.path.abspath(archive):
            raise QgsProcessingException(tr("Write to a new archive, not over the one read"))
        _check_output_free(output)
        report = self.run_job("append_layers", jobs.append_layers_request(archive, self._data_layers, output), feedback)
        if self.parameterAsBool(parameters, "LOAD_OUTPUT", context):
            self.load_on_completion(
                "tiles" if output.lower().endswith(".mbtiles") else "pmtiles",
                output,
                os.path.splitext(os.path.basename(output))[0],
            )
        return {"OUTPUT": output, "REPORT": json.dumps(report, ensure_ascii=False)}


TERRAIN_ALGORITHMS = (DemToTerrain, ContoursFromDem, MergeDems, AppendLayers)
