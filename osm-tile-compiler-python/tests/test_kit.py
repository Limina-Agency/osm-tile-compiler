"""kit and verify_kit: one area as one signed directory."""

import json
from pathlib import Path

import pytest

import osm_tile_compiler as otc

from conftest import MONACO


@pytest.fixture
def mirror(tmp_path) -> dict:
    """A glyph and sprite mirror holding only the first Latin range."""
    directory = tmp_path / "mirror"
    for font in ["Noto Sans Regular", "Noto Sans Bold", "Noto Sans Italic"]:
        (directory / font).mkdir(parents=True)
        (directory / font / "0-255.pbf").write_bytes(b"glyphs")
    (directory / "sprite.json").write_text("{}")
    (directory / "sprite.png").write_bytes(b"png")
    return {"glyphs": f"{directory}/{{fontstack}}/{{range}}.pbf", "sprite": str(directory / "sprite")}


def make_kit(tmp_path: Path, **options) -> dict:
    options.setdefault("omit_sources", ["all"])
    options.setdefault("threads", 2)
    return otc.kit(MONACO, tmp_path / "kit", tmp_path / "sources", tmp_path / "temp", **options)


def test_kit_writes_a_signed_directory(tmp_path, mirror):
    key = tmp_path / "team.key"
    otc.keygen(key)
    seen = []
    report = make_kit(
        tmp_path,
        name="Monaco",
        bounds=(7.40, 43.72, 7.43, 43.74),
        read="near_area",
        min_zoom=12,
        exclude_layers=["housenumber"],
        sign_key=key,
        progress=seen.append,
        **mirror,
    )
    kit = tmp_path / "kit"
    manifest = json.loads((kit / "manifest.json").read_text())
    assert report["manifest"]["name"] == manifest["name"] == "Monaco"
    assert manifest["basemap"] == {"path": "basemap.pmtiles", "minZoom": 12, "maxZoom": 14, "tileFormat": "mvt", "sar": True}
    assert manifest["bounds"]["east"] == 7.43
    assert {"style_pack", "manifest"} <= {p.stage for p in seen}
    assert otc.SearchIndex(kit / "basemap.pmtiles").search("monaco")
    assert (kit / "style" / "style.json").is_file()

    checked = otc.verify_kit(kit, trusted_keys=[tmp_path / "team.key.pub"])
    assert checked["trusted"] and checked["signedBy"] == [report["signedBy"]]
    (kit / "style" / "style.json").write_text("{}")
    with pytest.raises(otc.Failed, match="style/style.json"):
        otc.verify_kit(kit)


def test_kit_leaves_parts_out_and_checks_options(tmp_path, mirror):
    report = make_kit(tmp_path, sar=False, search_index=False, min_zoom=14, **mirror)
    assert report["manifest"]["basemap"]["sar"] is False
    assert not (tmp_path / "kit" / "basemap-search.idx").exists()
    with pytest.raises(otc.InvalidRequest, match="already exists"):
        make_kit(tmp_path, **mirror)
    with pytest.raises(otc.InvalidRequest, match="cannot be combined"):
        make_kit(tmp_path, layers=["water"], exclude_layers=["poi"])
    with pytest.raises(otc.InvalidRequest, match="not a kit"):
        otc.verify_kit(tmp_path)


def test_a_cancelled_kit_leaves_nothing(tmp_path, mirror):
    with pytest.raises(otc.Cancelled):
        make_kit(tmp_path, cancel=lambda: True, **mirror)
    assert sorted(p.name for p in tmp_path.iterdir()) == ["mirror"]
