"""The scripts in examples/ run, on Monaco."""

import subprocess
import sys
from pathlib import Path

import pytest

from conftest import MONACO

EXAMPLES = Path(__file__).resolve().parents[1] / "examples"
MONACO_WEST = "7.40,43.72,7.425,43.76"


@pytest.mark.parametrize(
    "script, args",
    [
        ("basemap.py", [str(MONACO), "{out}", "--bounds", MONACO_WEST]),
        ("osm_to_geopackage.py", [str(MONACO), "{out}", "--bounds", MONACO_WEST]),
        ("own_data.py", ["{out}"]),
    ],
)
def test_example_runs(tmp_path, script, args):
    args = [arg.format(out=tmp_path / "out") for arg in args]
    run = subprocess.run(
        [sys.executable, str(EXAMPLES / script), *args],
        capture_output=True,
        text=True,
        timeout=600,
    )
    assert run.returncode == 0, run.stderr
    assert run.stdout.strip()
