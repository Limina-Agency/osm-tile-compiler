# SPDX-License-Identifier: GPL-2.0-or-later
"""The backend without QGIS: envelopes, events, cancel, capabilities."""

import json
import os
import sys
import threading
import time

import pytest

from conftest import FAKE_CLI
from osm_tile_compiler_qgis.backend import (
    BackendConfig,
    CliBackend,
    CompilerNotFound,
    CompositeBackend,
    JobCancelled,
    JobError,
    UnsupportedKind,
    WheelBackend,
    jobs,
    select_backend,
)
from osm_tile_compiler_qgis.backend.errors import BackendError
from osm_tile_compiler_qgis.backend.protocol import (
    Capabilities,
    Progress,
    build_envelope,
    clean,
    parse_event,
    parse_version,
)

# ---------------------------------------------------------------- envelope


def test_envelope_shape_and_nulls_dropped():
    envelope = build_envelope(
        "osm_layers", {"input": "/a.pbf", "output": "/b.gpkg", "filters": None, "nested": {"x": None, "y": 1}}
    )
    assert envelope == {
        "abiVersion": 1,
        "kind": "osm_layers",
        "request": {"input": "/a.pbf", "output": "/b.gpkg", "nested": {"y": 1}},
    }


@pytest.mark.parametrize("kind", ["", "Compile", "rm -rf", None, "a-b"])
def test_envelope_rejects_bad_kinds(kind):
    with pytest.raises(ValueError):
        build_envelope(kind, {})


def test_envelope_rejects_non_dict_request():
    with pytest.raises(TypeError):
        build_envelope("inspect", ["x"])


def test_clean_keeps_falsy_values():
    assert clean({"a": 0, "b": False, "c": [], "d": None, "e": [None, {"f": None}]}) == {
        "a": 0,
        "b": False,
        "c": [],
        "e": [None, {}],
    }


def test_compile_request_matches_c_abi():
    request = jobs.compile_request(
        "/in.pbf",
        "/out.mbtiles",
        "/src",
        "/tmp",
        area_bounds=jobs.bounds(7.4, 43.7, 7.5, 43.8),
        polygon="/area.geojson",
        area_only=True,
        min_zoom=2,
        max_zoom=14,
        exclude_layers=["poi"],
        languages=["en"],
        tile_format="mlt",
        omit_sources=["water_polygons"],
        sar=True,
        threads=2,
        name="Monaco",
        data_layers=[jobs.data_layer("My Stations", "/s.gpkg", table="s", min_zoom=12)],
    )
    assert request == {
        "inputPbf": "/in.pbf",
        "output": "/out.mbtiles",
        "sources": "/src",
        "tempDir": "/tmp",
        "format": "mbtiles",
        "tileFormat": "mlt",
        "omitSources": ["water_polygons"],
        "area": {
            "bounds": {"west": 7.4, "south": 43.7, "east": 7.5, "north": 43.8},
            "polygon": "/area.geojson",
            "read": "near_area",
        },
        "zoom": {"min": 2, "max": 14},
        "layers": {"except": ["poi"]},
        "languages": ["en"],
        "sar": True,
        "threads": 2,
        "archive": {"name": "Monaco"},
        "dataLayers": [{"layer": "my_stations", "source": {"path": "/s.gpkg", "table": "s"}, "min_zoom": 12}],
    }
    assert jobs.compile_request("/a.pbf", "/b.pmtiles", "/s", "/t")["format"] == "pmtiles"


def test_layer_zooms_and_lists():
    assert jobs.parse_layer_zooms("stations=12-14; parcels=13\nroads=-10") == {
        "stations": (12, 14),
        "parcels": (13, None),
        "roads": (None, 10),
    }
    for bad in ("x", "x=15-3", "x=20", "x=a"):
        with pytest.raises(ValueError):
            jobs.parse_layer_zooms(bad)
    assert jobs.split_list(" en, pl ;de") == ["en", "pl", "de"]
    assert jobs.split_list("  ") is None
    assert jobs.split_filters("highway\namenity=shelter|hut,access!=private") == [
        "highway",
        "amenity=shelter|hut,access!=private",
    ]
    assert jobs.tile_layer_name("My Layer (2)") == "my_layer_2"
    assert jobs.tile_layer_name("2024") == "layer_2024"


def test_missing_datasets(tmp_path):
    assert jobs.missing_datasets(str(tmp_path)) == list(jobs.DATASETS)
    (tmp_path / "natural_earth_vector.sqlite.zip").write_bytes(b"x")
    assert "natural_earth" not in jobs.missing_datasets(str(tmp_path))


def test_legacy_compile_argv(tmp_path):
    request = jobs.compile_request(
        "/in.pbf",
        "/out.mbtiles",
        "/src",
        "/tmp",
        area_bounds=jobs.bounds(7.4, 43.7, 7.5, 43.8),
        min_zoom=0,
        max_zoom=12,
        omit_sources=list(jobs.DATASETS),
        layers=["water", "transportation"],
        data_layers=[jobs.data_layer("d", "/d.gpkg")],
    )
    argv = jobs.legacy_argv("compile_basemap", request, str(tmp_path))
    assert argv[:4] == ["compile", "/in.pbf", "--output", "/out.mbtiles"]
    assert ["--omit-sources", "all"] == argv[argv.index("--omit-sources") : argv.index("--omit-sources") + 2]
    assert "--sources" not in argv
    assert argv[argv.index("--bounds") + 1 : argv.index("--bounds") + 5] == ["7.4", "43.7", "7.5", "43.8"]
    assert argv[argv.index("--layers") + 1] == "water,transportation"
    assert json.loads((tmp_path / "data-layers.json").read_text())[0]["layer"] == "d"
    assert argv[-1] == "--json"
    area = jobs.legacy_argv("compile_basemap", dict(request, geofabrikArea="monaco", inputPbf=None), str(tmp_path))
    assert area[1:5] == ["--area", "monaco", "--download-dir", "/src"]
    with pytest.raises(UnsupportedKind):
        jobs.legacy_argv("osm_layers", {}, str(tmp_path))


# ------------------------------------------------------------------ events


def test_parse_progress_result_error():
    event = parse_event(
        '{"protocolVersion":1,"event":"progress","stage":"read_osm","message":"Reading","fraction":0.25,"overall":0.1}'
    )
    assert event.type == "progress"
    assert event.progress == Progress("read_osm", "Reading", 0.25, 0.1)
    assert event.progress.percent() == pytest.approx(10.0)
    event = parse_event(b'{"protocolVersion":1,"event":"result","kind":"pbf_info","result":{"nodes":3}}\n')
    assert event.type == "result" and event.result == {"nodes": 3}
    event = parse_event(
        '{"protocolVersion":1,"event":"error","errorKind":"out_of_space","message":"disk full","stage":"write_tiles"}',
        kind="compile_basemap",
    )
    assert isinstance(event.error, JobError)
    assert (event.error.error_kind, event.error.stage, event.error.kind) == (
        "out_of_space",
        "write_tiles",
        "compile_basemap",
    )
    named = parse_event('{"event":"error","errorKind":"download","kind":"fetch_sources","message":"offline"}')
    assert (named.error.error_kind, named.error.kind) == ("download", "fetch_sources")
    cancelled = parse_event('{"event":"error","errorKind":"cancelled","message":"stopped"}')
    assert isinstance(cancelled.error, JobCancelled)


def test_parse_legacy_events():
    # The 0.6 compile-only protocol: `percent` holding a fraction, `complete`.
    event = parse_event(
        '{"protocolVersion":1,"event":"progress","stage":"Downloading","percent":0.5,"message":"Downloading"}'
    )
    assert event.progress.fraction == 0.5
    assert parse_event('{"event":"progress","percent":50}').progress.fraction == 0.5
    complete = parse_event('{"protocolVersion":1,"event":"complete","tilesWritten":10}')
    assert complete.type == "complete" and complete.result == {"tilesWritten": 10}


@pytest.mark.parametrize(
    "line", ["", "   ", "Reading OSM", "{not json", "[1,2]", '{"no":"event"}', '{"event":"unknown"}']
)
def test_parse_ignores_noise(line):
    assert parse_event(line) is None


def test_parse_refuses_newer_protocol():
    with pytest.raises(BackendError):
        parse_event('{"protocolVersion":2,"event":"progress"}')


def test_capabilities_document():
    caps = Capabilities.from_json(
        '{"version":"0.6.0","protocolVersion":1,"abiVersion":1,"jobKinds":["osm_layers","inspect"],'
        '"tileFormats":["mvt","mlt"],"schemas":["openmaptiles","shortbread"],"outputFormats":["pmtiles","mbtiles"]}'
    )
    assert caps.supports("osm_layers") and not caps.supports("pbf_clip")
    assert caps.version_tuple() == (0, 6, 0)
    assert caps.supports_option("serve.mltAsMvt")
    with pytest.raises(BackendError):
        Capabilities.from_json("{}")
    assert parse_version("osm-tile-compiler 0.7.1-dev") == (0, 7, 1)
    assert Capabilities(legacy=True).supports_option("serve.mltAsMvt") is False
    assert Capabilities(raw={"options": ["style.qml"]}).supports_option("serve.mltAsMvt") is False


# ---------------------------------------------------------- fake compiler


def test_capabilities_from_fake(fake_backend, fake_env):
    backend = fake_backend()
    caps = backend.capabilities()
    assert not caps.legacy and caps.version == "0.7.0"
    assert caps.supports("tile_size_grid")
    backend.capabilities()
    assert len([entry for entry in fake_env() if entry["argv"][0] == "capabilities"]) == 1, "cached"


def test_capabilities_gating(fake_backend):
    backend = fake_backend(FAKE_OTC_KINDS="compile_basemap,inspect")
    assert backend.supports("inspect") and not backend.supports("osm_layers")
    with pytest.raises(UnsupportedKind) as raised:
        backend.run("osm_layers", {"input": "/a.pbf", "output": "/b.gpkg"})
    assert "osm_layers" in str(raised.value) and "0.7.0" in str(raised.value)


def test_run_envelope_job(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    seen = []
    output = tmp_path / "grid.geojson"
    result = backend.run("tile_size_grid", jobs.tile_size_grid_request("/a.pmtiles", output), progress=seen.append)
    assert result["kind"] == "tile_size_grid" and result["output"] == str(output)
    assert [event.stage for event in seen] == ["read_osm", "write_tiles", "finish"]
    assert seen[-1].percent() == pytest.approx(100.0)
    assert json.loads(output.read_text())["type"] == "FeatureCollection"
    envelope = [entry for entry in fake_env() if "envelope" in entry][0]
    assert envelope["argv"][:2] == ["--parent-stdin", "--request"]
    assert envelope["envelope"] == {
        "abiVersion": 1,
        "kind": "tile_size_grid",
        "request": {"archive": "/a.pmtiles", "output": str(output)},
    }
    assert not os.path.exists(envelope["argv"][2]), "the envelope's scratch directory is removed"


def test_threads_setting_goes_into_compile(fake_env, tmp_path):
    backend = CliBackend(FAKE_CLI, command_prefix=[sys.executable], threads=3)
    backend.run("compile_basemap", jobs.compile_request("/in.pbf", str(tmp_path / "o.mbtiles"), "/s", str(tmp_path)))
    request = [entry for entry in fake_env() if "envelope" in entry][0]["envelope"]["request"]
    assert request["threads"] == 3


def test_search_index_written_after_compile(fake_backend, fake_env, tmp_path):
    backend = fake_backend()
    output = str(tmp_path / "m.pmtiles")
    result = backend.run(
        "compile_basemap", jobs.compile_request("/in.pbf", output, "/s", str(tmp_path), search_index=True)
    )
    entries = fake_env()
    assert "searchIndex" not in [entry for entry in entries if "envelope" in entry][0]["envelope"]["request"]
    assert entries[-1]["argv"] == ["search-index", output, "--json"]
    assert result["searchIndex"]["argv"][0] == "search-index"


def test_noise_lines_are_ignored(fake_backend):
    backend = fake_backend(FAKE_OTC_BEHAVIOR="garbage")
    assert backend.run("pbf_info", {"input": "/a.pbf"})["nodes"] == 30000


def test_error_event_raises(fake_backend):
    backend = fake_backend(FAKE_OTC_BEHAVIOR="fail")
    with pytest.raises(JobError) as raised:
        backend.run("pbf_info", {"input": "/a.pbf"})
    assert raised.value.message == "fake failure"
    assert raised.value.stage == "read_osm" and raised.value.error_kind == "failed"
    assert not isinstance(raised.value, JobCancelled)


def test_crash_without_event_reports_stderr(fake_backend):
    backend = fake_backend(FAKE_OTC_BEHAVIOR="crash")
    with pytest.raises(JobError) as raised:
        backend.run("pbf_info", {"input": "/a.pbf"})
    assert "panicked" in raised.value.message


def test_cancel_closes_stdin(fake_backend):
    backend = fake_backend(FAKE_OTC_BEHAVIOR="slow")
    seen = []
    started = time.monotonic()
    with pytest.raises(JobCancelled):
        backend.run(
            "compile_basemap",
            {"inputPbf": "/a.pbf", "output": "/b.mbtiles", "sources": "/s", "tempDir": "/t"},
            progress=seen.append,
            cancelled=lambda: len(seen) >= 3,
        )
    assert time.monotonic() - started < 10
    assert len(seen) >= 3


def test_cancel_from_another_thread(fake_backend):
    backend = fake_backend(FAKE_OTC_BEHAVIOR="slow")
    flag = threading.Event()
    threading.Timer(0.5, flag.set).start()
    with pytest.raises(JobCancelled):
        backend.run("pbf_info", {"input": "/a.pbf"}, cancelled=flag.is_set)


def test_legacy_compiler(fake_backend, fake_env, tmp_path):
    backend = fake_backend(FAKE_OTC_LEGACY="1")
    caps = backend.capabilities()
    assert caps.legacy and caps.version == "0.6.0"
    assert caps.supports("compile_basemap") and not caps.supports("osm_layers")
    seen = []
    output = tmp_path / "monaco.mbtiles"
    result = backend.run(
        "compile_basemap",
        jobs.compile_request("/in.pbf", output, "/src", str(tmp_path), omit_sources=["all"]),
        progress=seen.append,
    )
    assert result["legacy"] is True
    assert result["argv"][:2] == ["compile", "/in.pbf"]
    assert output.exists()
    assert [event.message for event in seen] == ["Reading OSM 50%", "Writing tiles 100%"]
    assert seen[0].fraction == 0.5
    with pytest.raises(UnsupportedKind):
        backend.run("pbf_info", {"input": "/a.pbf"})


def test_legacy_cancel_terminates(fake_backend):
    backend = fake_backend(FAKE_OTC_LEGACY="1", FAKE_OTC_BEHAVIOR="slow")
    seen = []
    with pytest.raises(JobCancelled):
        backend.run("inspect", {"archive": "/a.pmtiles"}, progress=seen.append, cancelled=lambda: len(seen) >= 2)


def test_legacy_failure(fake_backend):
    backend = fake_backend(FAKE_OTC_LEGACY="1", FAKE_OTC_BEHAVIOR="fail")
    with pytest.raises(JobError) as raised:
        backend.run("verify", {"archive": "/a.pmtiles"})
    assert "fake failure" in raised.value.message


def test_style_qml_and_fallback(fake_backend):
    assert "<qgis" in fake_backend().style("/a.mbtiles", style_format="qml")
    legacy = fake_backend(FAKE_OTC_LEGACY="1")
    with pytest.raises(JobError):
        legacy.style("/a.mbtiles", style_format="qml")
    assert legacy.style("/a.mbtiles")["version"] == 8


def test_search(fake_backend, fake_env):
    backend = fake_backend()
    hits = backend.search("/a-search.idx", "monte carlo", near=(7.4, 43.7), limit=5)
    assert hits[0]["name"] == "Monte-Carlo"
    argv = [entry for entry in fake_env() if entry["argv"][0] == "search"][0]["argv"]
    assert argv == ["search", "/a-search.idx", "monte", "carlo", "--json", "--limit", "5", "--near", "7.4", "43.7"]
    assert backend.search("/a-search.idx", "nothing here") == []
    assert backend.search("/a-search.idx", "   ") == []


def test_serve_start_stop(fake_backend, tmp_path):
    import urllib.request

    archive = tmp_path / "monaco.pmtiles"
    archive.write_bytes(b"x")
    server = fake_backend().start_serve([archive], host="0.0.0.0", port=0)
    try:
        assert server.url.startswith("http://127.0.0.1:")
        assert server.lan_url.startswith("http://192.168.1.20:")
        # Local test server.
        with urllib.request.urlopen(server.url + "/tiles/monaco.json", timeout=5) as response:  # nosec B310
            tilejson = json.load(response)
        assert tilejson["tiles"][0].endswith("/tiles/monaco/{z}/{x}/{y}.mvt")
    finally:
        server.stop()
    assert not server.running()


def test_serve_failure_is_reported(fake_backend, tmp_path):
    with pytest.raises(BackendError):
        fake_backend(FAKE_OTC_LEGACY="1").start_serve([tmp_path / "a.pmtiles"], mlt_as_mvt=True)


# ---------------------------------------------------------- selection


def test_select_backend_with_fake(fake_env, tmp_path):
    config = BackendConfig(compiler_path=FAKE_CLI, command_prefix=[sys.executable], temp_dir=str(tmp_path))
    backend = select_backend(config, use_cache=False)
    assert isinstance(backend, CompositeBackend) and backend.cli is not None
    assert backend.supports("pbf_merge")


def test_select_backend_missing(monkeypatch, tmp_path):
    import osm_tile_compiler_qgis.backend as backend_module

    monkeypatch.setattr(backend_module, "load_module", lambda: None)
    with pytest.raises(CompilerNotFound):
        select_backend(BackendConfig(compiler_path=str(tmp_path / "nope")), use_cache=False)
    monkeypatch.setenv("PATH", str(tmp_path))
    monkeypatch.setenv("HOME", str(tmp_path))
    with pytest.raises(CompilerNotFound):
        select_backend(BackendConfig(), use_cache=False)


class FakeModule:
    """The wheel's surface, enough to check the mapping."""

    __version__ = "0.6.0"

    class Error(Exception):
        kind = "failed"
        stage = None

    class Cancelled(Error):
        kind = "cancelled"

    def __init__(self):
        self.calls = []

    def compile(self, input_pbf, output, sources, temp_dir, progress=None, cancel=None, **options):
        self.calls.append(("compile", (input_pbf, output, sources, temp_dir), options))

        class P:
            stage, message, fraction, overall = "read_osm", "Reading", 0.5, 0.2

        progress(P())
        if cancel():
            raise self.Cancelled("cancelled")
        return {"archive": output}

    def inspect(self, path):
        return {"archive": path, "problem_count": 0}


def test_wheel_backend_mapping():
    module = FakeModule()
    backend = WheelBackend(module, threads=2)
    caps = backend.capabilities()
    assert caps.supports("compile_basemap") and caps.supports("inspect") and not caps.supports("extract")
    seen = []
    request = jobs.compile_request(
        "/in.pbf",
        "/o.mbtiles",
        "/s",
        "/t",
        area_bounds=jobs.bounds(1, 2, 3, 4),
        max_zoom=12,
        exclude_layers=["poi"],
        omit_sources=["all"],
    )
    assert backend.run("compile_basemap", request, progress=seen.append) == {"archive": "/o.mbtiles"}
    name, positional, options = module.calls[0]
    assert positional == ("/in.pbf", "/o.mbtiles", "/s", "/t")
    assert options == {
        "format": "mbtiles",
        "omit_sources": ["all"],
        "bounds": (1, 2, 3, 4),
        "max_zoom": 12,
        "exclude_layers": ["poi"],
        "threads": 2,
    }
    assert seen == [Progress("read_osm", "Reading", 0.5, 0.2)]
    with pytest.raises(JobCancelled):
        backend.run("compile_basemap", request, cancelled=lambda: True)
    with pytest.raises(UnsupportedKind):
        backend.run("osm_layers", {})
    with pytest.raises(JobError):
        backend.run("compile_basemap", dict(request, inputPbf=None, geofabrikArea="monaco"))


def test_composite_routes_by_kind(fake_backend):
    cli = fake_backend(FAKE_OTC_KINDS="inspect")
    composite = CompositeBackend([cli, WheelBackend(FakeModule())])
    assert composite.backend_for("inspect") is cli
    assert isinstance(composite.backend_for("compile_basemap"), WheelBackend)
    assert composite.capabilities().supports("compile_basemap")
    with pytest.raises(UnsupportedKind):
        composite.backend_for("pbf_clip")
