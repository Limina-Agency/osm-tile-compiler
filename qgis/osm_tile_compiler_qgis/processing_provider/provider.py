# SPDX-License-Identifier: GPL-2.0-or-later
"""The "OSM Tile Compiler" Processing provider and its settings."""

from qgis.core import QgsProcessingProvider
from qgis.PyQt.QtGui import QIcon

from .. import settings
from ..backend import BackendError
from .algorithms import ALGORITHMS
from .base import ICON, tr
from .field_algorithms import FIELD_ALGORITHMS
from .package_algorithms import PACKAGE_ALGORITHMS

ALGORITHMS = ALGORITHMS + PACKAGE_ALGORITHMS

try:
    from processing.core.ProcessingConfig import ProcessingConfig, Setting
except ImportError:  # Processing is off: the defaults apply
    ProcessingConfig = None
    Setting = None


class OsmTileCompilerProvider(QgsProcessingProvider):
    def id(self):
        return "osmtilecompiler"

    def name(self):
        return "OSM Tile Compiler"

    def longName(self):  # noqa: N802
        try:
            return f"OSM Tile Compiler ({settings.get_backend().describe()})"
        except BackendError:
            return "OSM Tile Compiler (compiler not installed)"

    def icon(self):
        return QIcon(ICON)

    def svgIconPath(self):  # noqa: N802
        return ICON

    def versionInfo(self):  # noqa: N802
        try:
            return settings.get_backend().capabilities().version
        except BackendError:
            return ""

    def load(self):
        if ProcessingConfig is not None:
            ProcessingConfig.settingIcons[self.name()] = self.icon()
            group = self.name()
            for setting in (
                Setting(
                    group,
                    settings.COMPILER_PATH,
                    tr("osm-tile-compiler executable (empty: find it on PATH)"),
                    "",
                    valuetype=Setting.FILE,
                ),
                Setting(
                    group,
                    settings.BACKEND,
                    tr("Backend"),
                    "auto",
                    valuetype=Setting.SELECTION,
                    options=list(settings.BACKEND_MODES),
                ),
                Setting(group, settings.THREADS, tr("Threads (0: all cores)"), 0),
                Setting(
                    group,
                    settings.TEMP_DIR,
                    tr("Scratch directory (empty: the system's)"),
                    "",
                    valuetype=Setting.FOLDER,
                ),
                Setting(
                    group,
                    settings.SOURCES_DIR,
                    tr("Supplemental datasets and extracts directory"),
                    settings.default_sources_dir(),
                    valuetype=Setting.FOLDER,
                ),
                Setting(
                    group,
                    settings.SEARCH_INDEX,
                    tr("Search index for the locator (empty: those beside open basemaps)"),
                    "",
                    valuetype=Setting.FILE,
                ),
                Setting(
                    group, settings.HIDE_UNSUPPORTED, tr("Hide tools the installed compiler does not offer"), False
                ),
                Setting(group, settings.SHARE_PORT, tr("Port for sharing to phones"), 8080),
            ):
                ProcessingConfig.addSetting(setting)
            ProcessingConfig.readSettings()
        self.refreshAlgorithms()
        return True

    def unload(self):
        if ProcessingConfig is not None:
            for key in (
                settings.COMPILER_PATH,
                settings.BACKEND,
                settings.THREADS,
                settings.TEMP_DIR,
                settings.SOURCES_DIR,
                settings.SEARCH_INDEX,
                settings.HIDE_UNSUPPORTED,
                settings.SHARE_PORT,
            ):
                ProcessingConfig.removeSetting(key)

    def refreshAlgorithms(self):  # noqa: N802
        # Settings may have changed: look for the compiler again.
        settings.clear_cache()
        super().refreshAlgorithms()

    def loadAlgorithms(self):  # noqa: N802
        hide = settings.boolean(settings.HIDE_UNSUPPORTED, False)
        for cls in ALGORITHMS + FIELD_ALGORITHMS:
            algorithm = cls()
            if hide and not algorithm.supported():
                continue
            self.addAlgorithm(algorithm)
