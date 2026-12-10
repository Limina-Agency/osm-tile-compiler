# SPDX-License-Identifier: GPL-2.0-or-later
"""The input preview's summary, without QGIS."""

import os

import pytest

from osm_tile_compiler_qgis import inputs
from osm_tile_compiler_qgis.backend import jobs


def _states(section):
    return {item.label: item.state for item in section.items}


def test_assign_tile_layers_renames_dedupes_and_reads_zooms():
    assigned = jobs.assign_tile_layers(["My Stations", "my stations", "Parcels"], "my_stations=12-14; Parcels=13", 2, 9)
    assert assigned == [("my_stations", 12, 14), ("my_stations_2", 2, 9), ("parcels", 13, None)]
    with pytest.raises(ValueError):
        jobs.assign_tile_layers(["a"], "a=14-3")


def test_schema_section_marks_only_and_except_and_warns_on_unknown_names():
    layers = inputs.schema_layer_names("openmaptiles")
    summary = inputs.Summary("t")
    section = inputs.schema_section("openmaptiles", layers, exclude=["poi", "housenumber", "pois"], summary=summary)
    states = _states(section)
    assert states["poi"] == inputs.LEFT_OUT and states["housenumber"] == inputs.LEFT_OUT
    assert states["transportation"] == inputs.INCLUDED and "sar" not in states
    assert section.title.endswith("14 of 16")
    assert any("'pois' is not a layer" in warning for warning in summary.warnings)

    summary = inputs.Summary("t")
    section = inputs.schema_section("openmaptiles", layers, only=["water", "sar"], sar=True, summary=summary)
    assert [item.label for item in section.items if item.state == inputs.INCLUDED] == ["water", "sar"]
    assert not summary.warnings

    summary = inputs.Summary("t")
    inputs.schema_section("shortbread", inputs.schema_layer_names("shortbread"), only=["nothing"], summary=summary)
    assert any("None of the basemap's layers" in warning for warning in summary.warnings)


def test_custom_schema_layers_from_the_yaml_file(tmp_path):
    schema = tmp_path / "field.yml"
    schema.write_text(
        "schema_name: Field\n"
        "sources:\n  osm:\n    type: osm\n"
        "layers:\n"
        "# roads first\n"
        "- id: roads\n  features:\n  - source: osm\n    geometry: line\n"
        "    attributes:\n    - id: nested_not_a_layer\n"
        "- id: 'huts'\n  features: []\n"
        "args:\n  - id: after_the_list\n"
    )
    assert inputs.yaml_layer_ids(schema) == ["roads", "huts"]
    assert [name for name, _ in inputs.schema_layer_names(str(schema))] == ["roads", "huts"]


def test_custom_schema_layers_from_the_compiler_when_it_lists_them(tmp_path):
    schema = tmp_path / "c.yml"
    schema.write_text("layers:\n- id: from_file\n")

    class Cli:
        def command_output(self, args, timeout=0):
            assert args == ["schema", "layers", str(schema)]
            return "from_cli\nsecond\n"

    class Backend:
        cli = Cli()

    assert [name for name, _ in inputs.schema_layer_names(str(schema), Backend())] == ["from_cli", "second"]


def test_datasets_present_missing_downloaded_and_omitted(tmp_path):
    (tmp_path / jobs.DATASETS["natural_earth"]).write_bytes(b"x")
    summary = inputs.Summary("t")
    states = _states(inputs.datasets_section(str(tmp_path), "present", "openmaptiles", summary))
    assert states == {
        "Ocean polygons": inputs.LEFT_OUT,
        "Natural Earth": inputs.INCLUDED,
        "Lake centerlines": inputs.LEFT_OUT,
    }
    assert len(summary.warnings) == 1 and "Ocean polygons and Lake centerlines are not" in summary.warnings[0]

    summary = inputs.Summary("t")
    states = _states(inputs.datasets_section(str(tmp_path), "fetch", "openmaptiles", summary))
    assert states["Ocean polygons"] == inputs.DOWNLOAD and states["Natural Earth"] == inputs.INCLUDED
    assert not summary.warnings

    summary = inputs.Summary("t")
    states = _states(inputs.datasets_section(str(tmp_path), "omit", "openmaptiles", summary))
    assert set(states.values()) == {inputs.LEFT_OUT}
    assert any("coasts will be drawn as land" in warning for warning in summary.warnings)

    states = _states(inputs.datasets_section(str(tmp_path), "fetch", "shortbread"))
    assert states["Natural Earth"] == inputs.LEFT_OUT and states["Ocean polygons"] == inputs.DOWNLOAD


def test_data_layers_section_flags_problems_and_name_clashes():
    summary = inputs.Summary("t")
    layers = [
        {
            "name": "My Stations",
            "tile_layer": "my_stations",
            "geometry": "points",
            "features": 1204,
            "features_in_area": "12",
            "fields": [f"f{i}" for i in range(8)],
            "crs": "EPSG:4326",
            "read_as": "read from /x/stations.gpkg",
            "min_zoom": 12,
            "max_zoom": 14,
            "problems": [],
            "notes": ["all its features are used, not only the 3 selected"],
        },
        {
            "name": "water",
            "tile_layer": "water",
            "geometry": "polygons",
            "features": 0,
            "problems": ["it has no features"],
        },
    ]
    section = inputs.data_layers_section(layers, summary=summary, reserved=["water"])
    first, second = section.items
    assert first.state == inputs.INCLUDED
    assert "as 'my_stations'" in first.detail and "1,204 features" in first.detail and "12 in the area" in first.detail
    assert "zooms 12 to 14" in first.detail and "8 attributes: f0, f1, f2, f3, f4, f5 +2 more" in first.detail
    assert second.state == inputs.WARNING
    assert "water: it has no features." in summary.warnings
    assert any("'water' is already a layer of the archive" in warning for warning in summary.warnings)
    assert any("not only the 3 selected" in warning for warning in summary.warnings)
    assert section.title.endswith(": 2")

    empty = inputs.data_layers_section([])
    assert [item.state for item in empty.items] == [inputs.LEFT_OUT]


def test_outputs_warn_for_mlt_and_existing_files(tmp_path):
    summary = inputs.Summary("t")
    item = inputs.output_item(str(tmp_path / "a.pmtiles"), "mvt", summary=summary)
    assert "PMTiles" in item.detail and "local server" in item.detail and not summary.warnings
    item = inputs.output_item(str(tmp_path / "a.mbtiles"), "mlt", summary=summary)
    assert "QGIS cannot draw it" in item.detail and any("MLT" in warning for warning in summary.warnings)
    existing = tmp_path / "old.mbtiles"
    existing.write_bytes(b"")
    item = inputs.output_item(str(existing), summary=summary)
    assert item.state == inputs.WARNING and any("exists already" in warning for warning in summary.warnings)
    assert inputs.output_item(None).label == "Not chosen yet"


def test_extract_section_file_region_and_nothing(tmp_path):
    pbf = tmp_path / "x.osm.pbf"
    pbf.write_bytes(b"0" * 2500)
    item = inputs.extract_section(str(pbf)).items[0]
    assert item.state == inputs.INCLUDED and item.detail.startswith("2.5 KB, saved ")
    item = inputs.extract_section(None, "monaco", "/sources/extracts").items[0]
    assert item.state == inputs.DOWNLOAD and "downloaded first into /sources/extracts" in item.detail
    assert inputs.extract_section(str(tmp_path / "missing.pbf")).items[0].state == inputs.WARNING
    assert inputs.extract_section().items[0].state == inputs.WARNING


def test_area_section():
    box = jobs.bounds(13.08, 52.33, 13.76, 52.68)
    section = inputs.area_section(box, "area: 2 polygons", area_only=True, min_zoom=3, max_zoom=13)
    labels = [item.label for item in section.items]
    assert labels == ["Extent", "Polygon", "Reads only the OSM data in and near the area", "Zooms"]
    assert "about 46 × 39 km" in section.items[0].detail and section.items[-1].detail == "3 to 13"
    assert inputs.area_section(whole="the layers' extent").items[0].detail == "the layers' extent"


def test_summary_renders_text_and_escaped_html():
    summary = inputs.Summary("What <this> uses")
    summary.error("zooms <bad>")
    summary.warn("check & fix")
    summary.warn("check & fix")
    section = summary.section("Layers", note="a note", compact=True)
    section.add("water", "seas", inputs.INCLUDED)
    section.add("poi", "", inputs.LEFT_OUT)
    section.add("Names", "all", inputs.INFO)
    text = summary.text()
    assert text.splitlines()[:3] == ["What <this> uses", "✗ zooms <bad>", "! check & fix"]
    assert "  ✓ water" in text and "  – left out: poi" in text and "  • Names: all" in text and "(a note)" in text
    html = summary.html()
    assert "zooms &lt;bad&gt;" in html and "check &amp; fix" in html and html.count("check &amp; fix") == 1
    assert html.index("Check before running") < html.index("Layers")
    assert "left out: poi" in html


def test_file_sizes_and_counts():
    assert inputs.file_size(999) == "999 B"
    assert inputs.file_size(1500) == "1.5 KB"
    assert inputs.file_size(340_000_000) == "340 MB"
    assert inputs.count(1, "feature") == "1 feature" and inputs.count(1204, "feature") == "1,204 features"


def test_files_section_flags_missing_and_unsaved(tmp_path):
    saved = tmp_path / "roads.gpkg"
    saved.write_bytes(b"x")
    edited = tmp_path / "edited.gpkg"
    edited.write_bytes(b"x")
    summary = inputs.Summary("t")
    section = inputs.files_section(
        [str(saved), str(edited), str(tmp_path / "gone.gpkg")], "Edits", summary=summary, unsaved={str(edited)}
    )
    assert [item.state for item in section.items] == [inputs.INCLUDED, inputs.WARNING, inputs.WARNING]
    assert any("unsaved edits" in warning for warning in summary.warnings)
    assert os.path.basename(str(saved)) == section.items[0].label
