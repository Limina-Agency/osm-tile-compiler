# SPDX-License-Identifier: GPL-2.0-or-later
"""The dialog shown when the compiler is missing. It explains how to
install it; the plugin never downloads or installs anything itself."""

from qgis.PyQt.QtCore import Qt
from qgis.PyQt.QtWidgets import QMessageBox

RELEASES_URL = "https://github.com/Limina-Agency/osm-tile-compiler/releases"

INSTALL_HTML = f"""
<p>This plugin drives <b>osm-tile-compiler</b>, a separate program you install once
(like WhiteboxTools or GRASS). It was not found.</p>
<ol>
<li>Download the build for your system from
<a href="{RELEASES_URL}">{RELEASES_URL}</a>, or install it with Rust:
<code>cargo install osm-tile-compiler</code>.</li>
<li>Put the <code>osm-tile-compiler</code> executable on your PATH, or set its path under
<i>Settings &gt; Options &gt; Processing &gt; Providers &gt; OSM Tile Compiler</i>.</li>
<li>Alternatively, install the <code>osm_tile_compiler</code> Python package into the Python
QGIS uses; the plugin uses it when it can import it.</li>
</ol>
<p>The plugin never downloads or installs programs.</p>
"""


def show_install_help(parent=None, iface=None, detail=None):
    box = QMessageBox(parent)
    box.setIcon(QMessageBox.Icon.Information)
    box.setWindowTitle("OSM Tile Compiler is not installed")
    box.setTextFormat(Qt.TextFormat.RichText)
    box.setText(INSTALL_HTML + (f"<p><small>{detail}</small></p>" if detail else ""))
    settings_button = None
    if iface is not None:
        settings_button = box.addButton("Open settings", QMessageBox.ButtonRole.ActionRole)
    box.addButton(QMessageBox.StandardButton.Close)
    box.exec()
    if settings_button is not None and box.clickedButton() is settings_button:
        open_settings(iface)


def open_settings(iface):
    iface.showOptionsDialog(iface.mainWindow(), currentPage="processingOptions")
