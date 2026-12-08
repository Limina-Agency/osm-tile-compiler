# SPDX-License-Identifier: GPL-2.0-or-later
"""The plugin's settings. They are the Processing provider's settings
(Settings > Options > Processing > Providers > OSM Tile Compiler), kept
under ``Processing/Configuration/`` in QgsSettings, so the dock panel, the
locator filter and the algorithms read the same values."""

import os
import tempfile

from qgis.core import QgsApplication, QgsSettings

from .backend import BackendConfig, select_backend
from .backend import clear_cache as _clear_backend_cache

PREFIX = "Processing/Configuration/"

COMPILER_PATH = "OTC_COMPILER_PATH"
BACKEND = "OTC_BACKEND"
THREADS = "OTC_THREADS"
TEMP_DIR = "OTC_TEMP_DIR"
SOURCES_DIR = "OTC_SOURCES_DIR"
SEARCH_INDEX = "OTC_SEARCH_INDEX"
HIDE_UNSUPPORTED = "OTC_HIDE_UNSUPPORTED"
SHARE_PORT = "OTC_SHARE_PORT"

BACKEND_MODES = ("auto", "cli", "wheel")

#: Tests set this to a ``BackendConfig`` to run a fake compiler.
CONFIG_OVERRIDE = None


def value(key, default=None):
    stored = QgsSettings().value(PREFIX + key, default)
    return default if stored is None else stored


def set_value(key, new_value):
    QgsSettings().setValue(PREFIX + key, new_value)
    _clear_backend_cache()


def text(key):
    stored = value(key, "")
    return str(stored).strip() if stored is not None else ""


def integer(key, default=0):
    try:
        return int(value(key, default) or default)
    except (TypeError, ValueError):
        return default


def boolean(key, default=False):
    stored = value(key, default)
    if isinstance(stored, str):
        return stored.strip().lower() in ("1", "true", "yes", "on")
    return bool(stored)


def backend_mode():
    stored = text(BACKEND)
    if stored.isdigit() and int(stored) < len(BACKEND_MODES):
        return BACKEND_MODES[int(stored)]
    return stored if stored in BACKEND_MODES else "auto"


def temp_dir():
    """Where jobs keep scratch files: the setting, else the system's."""
    configured = text(TEMP_DIR)
    if configured:
        os.makedirs(configured, exist_ok=True)
        return configured
    path = os.path.join(tempfile.gettempdir(), "osm-tile-compiler-qgis")
    os.makedirs(path, exist_ok=True)
    return path


def default_sources_dir():
    return os.path.join(QgsApplication.qgisSettingsDirPath(), "osm-tile-compiler", "sources")


def sources_dir():
    """Where the supplemental datasets and downloaded extracts are kept."""
    path = text(SOURCES_DIR) or default_sources_dir()
    os.makedirs(path, exist_ok=True)
    return path


def backend_config():
    if CONFIG_OVERRIDE is not None:
        return CONFIG_OVERRIDE
    return BackendConfig(
        compiler_path=text(COMPILER_PATH) or None,
        mode=backend_mode(),
        threads=integer(THREADS, 0),
        temp_dir=temp_dir(),
        sources_dir=text(SOURCES_DIR) or None,
    )


def get_backend(refresh=False):
    """The backend the settings ask for; raises ``CompilerNotFound``."""
    if refresh:
        _clear_backend_cache()
    return select_backend(backend_config())


def clear_cache():
    _clear_backend_cache()
