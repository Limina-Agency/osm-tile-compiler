#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Builds the plugin zip for plugins.qgis.org or our own plugin repository:
``osm_tile_compiler_qgis/`` without caches, tests or development files, and
checks it holds nothing the upload scanner rejects (binaries, scripts).

    python3 qgis/build_plugin.py [--output DIR]

Prints the zip's path.
"""

import argparse
import configparser
import os
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = "osm_tile_compiler_qgis"
SOURCE = os.path.join(HERE, PACKAGE)

SKIPPED_DIRS = {"__pycache__", "tests", "test", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".git"}
SKIPPED_SUFFIXES = (".pyc", ".pyo", ".orig", ".rej", ".swp", "~")
SKIPPED_NAMES = {".DS_Store", "Thumbs.db", ".gitignore"}
#: What the plugins.qgis.org scanner flags as suspicious.
REFUSED_SUFFIXES = (".exe", ".dll", ".so", ".dylib", ".sh", ".bat", ".cmd", ".ps1", ".bin", ".whl", ".pyd")


def metadata():
    parser = configparser.ConfigParser()
    parser.read(os.path.join(SOURCE, "metadata.txt"), encoding="utf-8")
    return parser["general"]


def files():
    for root, dirs, names in os.walk(SOURCE):
        dirs[:] = sorted(name for name in dirs if name not in SKIPPED_DIRS)
        for name in sorted(names):
            if name in SKIPPED_NAMES or name.endswith(SKIPPED_SUFFIXES):
                continue
            path = os.path.join(root, name)
            if name.lower().endswith(REFUSED_SUFFIXES):
                raise SystemExit(f"refusing to package {path}: the plugin ships no binaries or scripts")
            yield path


def build(output_dir):
    general = metadata()
    for key in ("name", "qgisMinimumVersion", "description", "about", "version", "author", "email", "repository"):
        if not general.get(key):
            raise SystemExit(f"metadata.txt lacks {key}")
    if "supportsQt6" in general:
        raise SystemExit("metadata.txt must not carry supportsQt6 (qgisMaximumVersion says it)")
    os.makedirs(output_dir, exist_ok=True)
    target = os.path.join(output_dir, f"{PACKAGE}-{general['version']}.zip")
    with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in files():
            archive.write(path, os.path.join(PACKAGE, os.path.relpath(path, SOURCE)))
    return target


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--output", default=os.path.join(HERE, "dist"), help="directory for the zip [default: qgis/dist]"
    )
    args = parser.parse_args(argv)
    print(build(args.output))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
