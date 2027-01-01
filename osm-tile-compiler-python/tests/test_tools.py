"""The functions around a compile: downloads, search, building levels,
styles, Martin config and the tile server."""

import http.server
import json
import threading
import urllib.request
from pathlib import Path

import pytest

import osm_tile_compiler as otc

from conftest import MONACO

FIXTURES = Path(__file__).resolve().parents[2] / "fixtures"


@pytest.fixture(scope="module")
def monaco_with_search(tmp_path_factory) -> Path:
    """A Monaco basemap with its search index beside it."""
    from conftest import compile_monaco

    directory = tmp_path_factory.mktemp("monaco-search")
    result = compile_monaco(directory, search_index=True)
    assert result["search_index"] is not None
    return Path(result["archive"])


class _Geofabrik:
    """Plays download.geofabrik.de on 127.0.0.1: the recorded index, and
    Monaco's extract."""

    def __init__(self) -> None:
        recorded = (FIXTURES / "geofabrik-index-v1-nogeom.json").read_text()
        pbf = MONACO.read_bytes()
        self.requests: list[str] = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802 (the stdlib's name)
                outer.requests.append(self.path)
                if self.path == "/index-v1-nogeom.json":
                    body = outer.index.encode()
                elif self.path == "/europe/monaco-latest.osm.pbf":
                    body = pbf
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.index = recorded.replace("https://download.geofabrik.de", self.base)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    @property
    def index_url(self) -> str:
        return f"{self.base}/index-v1-nogeom.json"

    def close(self) -> None:
        self.server.shutdown()


@pytest.fixture
def geofabrik():
    server = _Geofabrik()
    yield server
    server.close()


def test_fetch_extract_downloads_an_area_by_name(geofabrik, tmp_path):
    seen = []
    result = otc.fetch_extract(
        tmp_path, "Monaco", index_url=geofabrik.index_url, progress=seen.append
    )
    path = Path(result["path"])
    assert path == tmp_path / "monaco.osm.pbf"
    assert path.read_bytes() == MONACO.read_bytes()
    assert result["downloaded"] is True
    assert result["bytes"] == MONACO.stat().st_size
    assert result["extract"]["id"] == "monaco"
    assert all(p.stage == "fetch_extract" for p in seen)
    # A second call keeps the file.
    again = otc.fetch_extract(tmp_path, "monaco", index_url=geofabrik.index_url)
    assert again["downloaded"] is False
    assert geofabrik.requests.count("/europe/monaco-latest.osm.pbf") == 1


def test_fetch_extract_refuses_bad_requests(tmp_path):
    with pytest.raises(otc.InvalidRequest, match="area is empty"):
        otc.fetch_extract(tmp_path, " ")
    with pytest.raises(otc.InvalidRequest, match="http"):
        otc.fetch_extract(tmp_path, "monaco", index_url="/index.json")


def test_fetch_extract_can_be_cancelled(geofabrik, tmp_path):
    with pytest.raises(otc.Cancelled):
        otc.fetch_extract(tmp_path, "monaco", index_url=geofabrik.index_url, cancel=lambda: True)
    assert not (tmp_path / "monaco.osm.pbf").exists()


def test_fetch_sources_refuses_unknown_datasets_and_modes(tmp_path):
    with pytest.raises(otc.InvalidRequest, match="unknown supplemental dataset 'coastline'"):
        otc.fetch_sources(tmp_path, datasets=["coastline"])
    with pytest.raises(otc.InvalidRequest, match="empty"):
        otc.fetch_sources(tmp_path, datasets=[])
    with pytest.raises(otc.InvalidRequest, match="unknown mode"):
        otc.fetch_sources(tmp_path, mode="always")


def test_search_finds_names_in_the_index(monaco_with_search):
    index = otc.SearchIndex(monaco_with_search)
    assert len(index) > 0
    assert index.path.name == "monaco-search.idx"
    assert index.metadata
    hits = index.search("monte carl", limit=3)
    assert 0 < len(hits) <= 3
    assert any("Monte" in hit["name"] for hit in hits)
    hit = hits[0]
    assert -180 <= hit["longitude"] <= 180 and -90 <= hit["latitude"] <= 90
    assert hit["layer"]
    near = index.search("monte carlo", near=(7.42, 43.74), limit=1)
    assert near[0]["distance_m"] is not None
    assert index.search("monte carlo", layers=["nonexistent"]) == []


def test_search_index_needs_the_file_beside_an_archive(monaco):
    with pytest.raises(otc.InvalidRequest, match="write_search_index"):
        otc.SearchIndex(monaco)


def test_write_search_index_writes_beside_or_where_asked(monaco, tmp_path):
    output = tmp_path / "custom.idx"
    report = otc.write_search_index(monaco, output, threads=2)
    assert Path(report["path"]) == output
    assert report["records"] > 0
    assert output.stat().st_size == report["bytes"]
    assert len(otc.SearchIndex(output)) == report["records"]
    with pytest.raises(otc.InvalidRequest, match="refusing to replace"):
        otc.write_search_index(monaco, output)


def test_write_building_levels(monaco, tmp_path):
    output = tmp_path / "buildings.pmtiles"
    report = otc.write_building_levels(monaco, output, threads=2)
    assert Path(report["path"]) == output
    assert [level["zoom"] for level in report["levels"]] == [11, 12, 14]
    assert otc.inspect(output)["problem_count"] == 0


def test_style_is_the_maplibre_style_for_an_archive():
    style = json.loads(otc.style("https://example.com/monaco.pmtiles"))
    assert style["version"] == 8
    assert style["sources"]["openmaptiles"]["url"] == "pmtiles://https://example.com/monaco.pmtiles"
    mlt = json.loads(otc.style("monaco.pmtiles", tile_format="mlt", sar=True))
    assert mlt["sources"]["openmaptiles"]["encoding"] == "mlt"
    assert any(layer.get("source-layer") == "sar" for layer in mlt["layers"])
    with pytest.raises(otc.InvalidRequest, match="tile_format"):
        otc.style("monaco.pmtiles", tile_format="png")
    shortbread = json.loads(otc.style("monaco.pmtiles", schema="shortbread"))
    assert shortbread["sources"]["shortbread"]["url"] == "pmtiles://monaco.pmtiles"
    with pytest.raises(otc.InvalidRequest, match="schema"):
        otc.style("monaco.pmtiles", schema="mine")


def test_write_style_pack_from_a_local_mirror(monaco, tmp_path):
    # A mirror with one glyph range per font and the sprite; the rest are
    # reported missing, not fatal.
    mirror = tmp_path / "mirror"
    for font in ["Noto Sans Regular", "Noto Sans Bold", "Noto Sans Italic"]:
        (mirror / "fonts" / font).mkdir(parents=True)
        (mirror / "fonts" / font / "0-255.pbf").write_bytes(b"\x0a\x00")
    (mirror / "sprite.json").write_text("{}")
    (mirror / "sprite.png").write_bytes(b"\x89PNG")
    seen = []
    report = otc.write_style_pack(
        tmp_path / "pack",
        "monaco.pmtiles",
        glyphs=str(mirror / "fonts" / "{fontstack}" / "{range}.pbf"),
        sprite=str(mirror / "sprite"),
        progress=seen.append,
    )
    assert Path(report["style"]).exists()
    assert report["files"] > 0
    assert seen and all(p.stage == "style_pack" for p in seen)


def test_write_martin_config(monaco, tmp_path):
    report = otc.write_martin_config([monaco], tmp_path / "martin")
    assert Path(report["config"]).exists()
    assert [source["id"] for source in report["sources"]] == ["monaco"]


def test_tile_server_serves_tiles_style_and_map(monaco):
    with otc.TileServer([monaco]) as server:
        assert server.running
        assert server.url.startswith("http://127.0.0.1:")
        (archive,) = server.archives
        assert archive["name"] == "monaco"
        tilejson = json.load(urllib.request.urlopen(archive["tilejson"]))
        assert tilejson["tiles"]
        style = json.load(urllib.request.urlopen(archive["style"]))
        assert style["version"] == 8
        page = urllib.request.urlopen(archive["map"]).read().decode()
        assert "maplibre" in page.lower()
    assert not server.running
    with pytest.raises(otc.InvalidRequest, match="already started"):
        server.start()


def test_tile_server_refuses_what_it_cannot_serve(tmp_path):
    with pytest.raises(otc.InvalidRequest, match="at least one archive"):
        otc.TileServer([])
    with pytest.raises(otc.InvalidRequest):
        otc.TileServer([tmp_path / "missing.pmtiles"])
