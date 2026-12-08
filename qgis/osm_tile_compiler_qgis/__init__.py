# SPDX-License-Identifier: GPL-2.0-or-later
"""OSM Tile Compiler for QGIS.

The package imports nothing from QGIS at import time, so its ``backend``
runs (and is tested) outside QGIS too.
"""


def classFactory(iface):  # noqa: N802 (QGIS's name)
    from .plugin import OsmTileCompilerPlugin

    return OsmTileCompilerPlugin(iface)
