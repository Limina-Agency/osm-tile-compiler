# SPDX-License-Identifier: GPL-2.0-or-later
import json
import os
import sys

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
QGIS_DIR = os.path.dirname(HERE)
REPO = os.path.dirname(QGIS_DIR)
FAKE_CLI = os.path.join(HERE, "fake_cli.py")
MONACO = os.path.join(REPO, "fixtures", "monaco.osm.pbf")

if QGIS_DIR not in sys.path:
    sys.path.insert(0, QGIS_DIR)


def real_cli():
    """The compiler the end-to-end tests run: $OTC_CLI, else a release build
    of this checkout ($CARGO_TARGET_DIR or target/)."""
    candidates = [os.environ.get("OTC_CLI")]
    for target in (os.environ.get("CARGO_TARGET_DIR"), "/home/user/targets/plugin", os.path.join(REPO, "target")):
        if target:
            candidates.append(os.path.join(target, "release", "osm-tile-compiler"))
    for candidate in candidates:
        if candidate and os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


@pytest.fixture
def fake_env(tmp_path, monkeypatch):
    """Environment for the fake compiler; returns a function reading what it
    recorded."""
    record = tmp_path / "record.jsonl"
    for name in ("FAKE_OTC_LEGACY", "FAKE_OTC_KINDS", "FAKE_OTC_BEHAVIOR", "FAKE_OTC_ARCHIVE"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("FAKE_OTC_RECORD", str(record))

    def recorded():
        if not record.exists():
            return []
        return [json.loads(line) for line in record.read_text().splitlines() if line.strip()]

    return recorded


@pytest.fixture
def fake_backend(fake_env, tmp_path):
    from osm_tile_compiler_qgis.backend import CliBackend

    def make(**env):
        for key, value in env.items():
            os.environ[key] = value
        return CliBackend(FAKE_CLI, command_prefix=[sys.executable], temp_dir=str(tmp_path))

    return make
