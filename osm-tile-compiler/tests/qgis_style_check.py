# SPDX-License-Identifier: Apache-2.0
"""Loads a QML style onto an archive's vector tile layer in a headless QGIS
and renders it: every filter, label and data-defined expression must parse
and the render must report no error. Used by tests/schemas.rs.

    QT_QPA_PLATFORM=offscreen python3 qgis_style_check.py ARCHIVE STYLE.qml OUT.png W S E N
"""

import os
import sys

from qgis.core import (
    QgsApplication,
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsExpression,
    QgsMapRendererParallelJob,
    QgsMapSettings,
    QgsProject,
    QgsRectangle,
    QgsVectorTileLayer,
)
from qgis.PyQt.QtCore import QSize
from qgis.PyQt.QtGui import QColor


def check_expression(where, text):
    if text and QgsExpression(text).hasParserError():
        raise SystemExit(f"{where}: {QgsExpression(text).parserErrorString()}: {text}")


def main():
    archive, style, out = sys.argv[1:4]
    west, south, east, north = map(float, sys.argv[4:8])
    app = QgsApplication([], False)
    app.initQgis()
    kind = "mbtiles" if archive.endswith(".mbtiles") else "pmtiles"
    layer = QgsVectorTileLayer(f"type={kind}&url={os.path.abspath(archive)}", "archive")
    if not layer.isValid():
        raise SystemExit(f"{archive}: not a valid vector tile layer")
    message, ok = layer.loadNamedStyle(os.path.abspath(style))
    if not ok:
        raise SystemExit(f"{style}: {message}")
    styles = layer.renderer().styles()
    labels = layer.labeling().styles() if layer.labeling() else []
    for item in styles:
        if item.symbol() is None:
            raise SystemExit(f"{item.styleName()}: no symbol")
        check_expression(item.styleName(), item.filterExpression())
        for symbol_layer in item.symbol().symbolLayers():
            properties = symbol_layer.dataDefinedProperties()
            for key in properties.propertyKeys():
                check_expression(item.styleName(), properties.property(key).expressionString())
    for item in labels:
        settings = item.labelSettings()
        check_expression(item.styleName(), item.filterExpression())
        check_expression(item.styleName(), settings.fieldName)
        properties = settings.dataDefinedProperties()
        for key in properties.propertyKeys():
            check_expression(item.styleName(), properties.property(key).expressionString())
    map_settings = QgsMapSettings()
    map_settings.setLayers([layer])
    mercator = QgsCoordinateReferenceSystem("EPSG:3857")
    map_settings.setDestinationCrs(mercator)
    transform = QgsCoordinateTransform(
        QgsCoordinateReferenceSystem("EPSG:4326"), mercator, QgsProject.instance()
    )
    map_settings.setExtent(transform.transformBoundingBox(QgsRectangle(west, south, east, north)))
    map_settings.setOutputSize(QSize(1400, 950))
    map_settings.setBackgroundColor(QColor("#f4f1ea"))
    job = QgsMapRendererParallelJob(map_settings)
    job.start()
    job.waitForFinished()
    errors = [error.message for error in job.errors()]
    if errors:
        raise SystemExit(f"render errors: {errors}")
    if not job.renderedImage().save(out):
        raise SystemExit(f"could not write {out}")
    print(f"{len(styles)} renderer styles, {len(labels)} label styles, rendered to {out}")
    app.exitQgis()


main()
