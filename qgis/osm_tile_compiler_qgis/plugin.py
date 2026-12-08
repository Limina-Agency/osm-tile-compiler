# SPDX-License-Identifier: GPL-2.0-or-later
"""The plugin: the Processing provider, the dock panel and the locator
filter."""

import os

from qgis.core import QgsApplication
from qgis.PyQt.QtCore import Qt
from qgis.PyQt.QtGui import QIcon

try:
    from qgis.PyQt.QtGui import QAction  # Qt 6
except ImportError:  # Qt 5
    from qgis.PyQt.QtWidgets import QAction

from . import serving
from .processing_provider.provider import OsmTileCompilerProvider

ICON = os.path.join(os.path.dirname(os.path.abspath(__file__)), "icons", "icon.svg")


class OsmTileCompilerPlugin:
    def __init__(self, iface):
        self.iface = iface
        self.provider = None
        self.dock = None
        self.action = None
        self.locator_filter = None
        self.field_watcher = None

    def initProcessing(self):  # noqa: N802
        if self.provider is None:
            self.provider = OsmTileCompilerProvider()
            QgsApplication.processingRegistry().addProvider(self.provider)

    def initGui(self):  # noqa: N802
        self.initProcessing()
        if self.field_watcher is None:
            from qgis.core import QgsProject

            from .field_edit import FieldLayerWatcher

            # OSM layers to edit get their form and status style when added.
            self.field_watcher = FieldLayerWatcher(QgsProject.instance())
        if self.iface is None:
            return
        from .gui.dock import OsmTileCompilerDock
        from .locator import OsmSearchFilter

        self.dock = OsmTileCompilerDock(self.iface, self.iface.mainWindow())
        self.dock.hide()
        self.iface.addDockWidget(Qt.DockWidgetArea.RightDockWidgetArea, self.dock)
        self.action = QAction(QIcon(ICON), "OSM Tile Compiler", self.iface.mainWindow())
        self.action.setCheckable(True)
        self.action.toggled.connect(self.dock.setUserVisible)
        self.dock.visibilityChanged.connect(self.action.setChecked)
        self.iface.addPluginToMenu("OSM Tile Compiler", self.action)
        self.iface.addToolBarIcon(self.action)
        self.locator_filter = OsmSearchFilter(self.iface)
        self.iface.registerLocatorFilter(self.locator_filter)

    def unload(self):
        serving.shutdown()
        if self.field_watcher is not None:
            self.field_watcher.disconnect()
            self.field_watcher = None
        if self.locator_filter is not None and self.iface is not None:
            self.iface.deregisterLocatorFilter(self.locator_filter)
            self.locator_filter = None
        if self.action is not None:
            self.iface.removePluginMenu("OSM Tile Compiler", self.action)
            self.iface.removeToolBarIcon(self.action)
            self.action = None
        if self.dock is not None:
            self.dock.shutdown()
            self.iface.removeDockWidget(self.dock)
            self.dock.deleteLater()
            self.dock = None
        if self.provider is not None:
            QgsApplication.processingRegistry().removeProvider(self.provider)
            self.provider = None
