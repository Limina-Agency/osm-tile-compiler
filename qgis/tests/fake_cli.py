# SPDX-License-Identifier: GPL-2.0-or-later
"""A stand-in for ``osm-tile-compiler`` that speaks its protocols, run by
the tests as ``sys.executable fake_cli.py ...``.

Environment:
  FAKE_OTC_LEGACY=1      behave as 0.6: no ``capabilities``, no envelope
  FAKE_OTC_KINDS=a,b     the job kinds ``capabilities`` lists [default: all]
  FAKE_OTC_BEHAVIOR      ok (default), slow (runs until cancelled), fail,
                         crash (exits without an event), garbage (noise lines)
  FAKE_OTC_RECORD=FILE   append each invocation (argv, envelope) as a JSON line
  FAKE_OTC_ARCHIVE=FILE  copy this archive to a compile's output
"""

import gzip
import json
import os
import re
import shutil
import signal
import sqlite3
import struct
import sys
import threading
import time
import zlib

ALL_KINDS = [
    "compile_basemap",
    "write_style_pack",
    "fetch_sources",
    "fetch_extract",
    "extract",
    "update",
    "diff",
    "apply",
    "inspect",
    "verify",
    "verify_delta",
    "capabilities",
    "osm_layers",
    "osm_tag_census",
    "pbf_info",
    "pbf_merge",
    "pbf_clip",
    "changed_area",
    "compile_data_layers",
    "style",
    "tile_size_grid",
    "osm_edits",
    "append_layers",
    "dem",
    "contours",
    "raster_mosaic",
]

LEGACY = os.environ.get("FAKE_OTC_LEGACY") == "1"
BEHAVIOR = os.environ.get("FAKE_OTC_BEHAVIOR", "ok")
STOP = threading.Event()


def record(entry):
    path = os.environ.get("FAKE_OTC_RECORD")
    if path:
        with open(path, "a", encoding="utf-8") as file:
            file.write(json.dumps(entry) + "\n")


def emit(event):
    event = dict(event)
    event.setdefault("protocolVersion", 1)
    sys.stdout.write(json.dumps(event) + "\n")
    sys.stdout.flush()


def watch_stdin():
    def run():
        try:
            while sys.stdin.buffer.read(1):
                pass
        except (OSError, ValueError):
            pass
        STOP.set()

    threading.Thread(target=run, daemon=True).start()


def on_term(signum, frame):
    STOP.set()


SQUARE = {
    "type": "FeatureCollection",
    "features": [
        {
            "type": "Feature",
            "properties": {"tiles": 4, "bytes": 1234, "z": 14},
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[7.41, 43.72], [7.44, 43.72], [7.44, 43.75], [7.41, 43.75], [7.41, 43.72]]],
            },
        }
    ],
}


def write_gpkg(path):
    try:
        from osgeo import ogr, osr
    except ImportError:
        with open(path, "wb") as file:
            file.write(b"not a geopackage")
        return
    driver = ogr.GetDriverByName("GPKG")
    source = driver.CreateDataSource(path)
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(4326)
    layer = source.CreateLayer("points", srs, ogr.wkbPoint)
    layer.CreateField(ogr.FieldDefn("name", ogr.OFTString))
    feature = ogr.Feature(layer.GetLayerDefn())
    feature.SetField("name", "Monaco")
    feature.SetGeometry(ogr.CreateGeometryFromWkt("POINT (7.42 43.73)"))
    layer.CreateFeature(feature)
    source = None


# ---------------------------------------------------------------- archives


def _rotate(n, x, y, rx, ry):
    if ry == 0:
        if rx == 1:
            x, y = n - 1 - x, n - 1 - y
        x, y = y, x
    return x, y


def tile_id(z, x, y):
    """The PMTiles (Hilbert) tile id of z/x/y."""
    n = 1 << z
    d = 0
    s = n // 2
    while s > 0:
        rx = 1 if x & s else 0
        ry = 1 if y & s else 0
        d += s * s * ((3 * rx) ^ ry)
        x, y = _rotate(n, x, y, rx, ry)
        s //= 2
    return ((1 << (2 * z)) - 1) // 3 + d


def _varint(value):
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def png(r, g, b, size=4):
    raw = b"".join(b"\x00" + bytes([r, g, b]) * size for _ in range(size))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


#: A Terrarium tile of 1234 m: R*256 + G + B/256 - 32768.
TERRARIUM_1234 = png(132, 210, 0)
#: Monaco's tiles.
TILES = [(0, 0, 0), (10, 533, 373), (12, 2132, 1493), (12, 2133, 1493)]


def write_pmtiles(path, tile_type, metadata, tiles):
    """A small PMTiles v3 archive: uncompressed directory and metadata;
    ``tile_type`` 1 (mvt, gzip tiles) or 2 (png)."""
    entries = sorted((tile_id(z, x, y), data) for z, x, y, data in tiles)
    data_section = b"".join(data for _, data in entries)
    directory = bytearray(_varint(len(entries)))
    last = 0
    for tid, _ in entries:
        directory += _varint(tid - last)
        last = tid
    directory += b"".join(_varint(1) for _ in entries)
    directory += b"".join(_varint(len(data)) for _, data in entries)
    offset = 0
    for _, data in entries:
        directory += _varint(offset + 1)
        offset += len(data)
    meta = json.dumps(metadata).encode()
    root_offset = 127
    meta_offset = root_offset + len(directory)
    data_offset = meta_offset + len(meta)
    zooms = [z for z, _, _, _ in tiles]
    header = struct.pack(
        "<7sB11Q6B4iB2i",
        b"PMTiles",
        3,
        root_offset,
        len(directory),
        meta_offset,
        len(meta),
        data_offset + len(data_section),
        0,
        data_offset,
        len(data_section),
        len(entries),
        len(entries),
        len(entries),
        1,
        1,
        2 if tile_type == 1 else 1,
        tile_type,
        min(zooms),
        max(zooms),
        int(7.40 * 1e7),
        int(43.72 * 1e7),
        int(7.44 * 1e7),
        int(43.75 * 1e7),
        12,
        int(7.42 * 1e7),
        int(43.73 * 1e7),
    )
    with open(path, "wb") as file:
        file.write(header + bytes(directory) + meta + data_section)


def write_mbtiles(path, tile_format, metadata, tiles):
    connection = sqlite3.connect(path)
    connection.executescript(
        "CREATE TABLE metadata (name TEXT, value TEXT);"
        "CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);"
    )
    rows = {
        "name": metadata.get("name", "fake"),
        "format": tile_format,
        "minzoom": "0",
        "maxzoom": "12",
        "bounds": "7.4,43.72,7.44,43.75",
        "center": "7.42,43.73,12",
    }
    if metadata.get("vector_layers"):
        rows["json"] = json.dumps({"vector_layers": metadata["vector_layers"]})
    connection.executemany("INSERT INTO metadata VALUES (?, ?)", list(rows.items()))
    connection.executemany(
        "INSERT INTO tiles VALUES (?, ?, ?, ?)", [(z, x, (1 << z) - 1 - y, data) for z, x, y, data in tiles]
    )
def write_osm_layers(path, request):
    """A GeoPackage shaped like osm-layers' output: points and lines with
    osm_id, osm_type, the requested tag columns and the tags JSON, and the
    otc_source / otc_original tables."""
    import sqlite3

    from osgeo import ogr, osr

    tags = list(request.get("tags") or [])
    all_tags = request.get("allTags", not tags)
    driver = ogr.GetDriverByName("GPKG")
    source = driver.CreateDataSource(path)
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(4326)
    features = {
        "points": [("node", 101, {"amenity": "shelter", "name": "Hut"}, "POINT (7.42 43.73)")],
        "lines": [
            ("way", 201, {"highway": "track", "field:status": "open"}, "LINESTRING (7.42 43.73, 7.43 43.74)"),
            ("way", 202, {"highway": "path"}, "LINESTRING (7.43 43.74, 7.44 43.74)"),
        ],
    }
    originals = []
    for name, geometry_type in (("points", ogr.wkbPoint), ("lines", ogr.wkbLineString)):
        layer = source.CreateLayer(name, srs, geometry_type)
        layer.CreateField(ogr.FieldDefn("osm_id", ogr.OFTInteger64))
        layer.CreateField(ogr.FieldDefn("osm_type", ogr.OFTString))
        for key in tags:
            layer.CreateField(ogr.FieldDefn(key, ogr.OFTString))
        if all_tags:
            layer.CreateField(ogr.FieldDefn("tags", ogr.OFTString))
        for osm_type, osm_id, values, wkt in features[name]:
            feature = ogr.Feature(layer.GetLayerDefn())
            feature.SetField("osm_id", osm_id)
            feature.SetField("osm_type", osm_type)
            for key in tags:
                if key in values:
                    feature.SetField(key, values[key])
            if all_tags:
                feature.SetField("tags", json.dumps(values))
            geometry = ogr.CreateGeometryFromWkt(wkt)
            feature.SetGeometry(geometry)
            layer.CreateFeature(feature)
            originals.append((name, osm_type, osm_id, json.dumps(values), bytes(geometry.ExportToWkb())))
    source = None
    connection = sqlite3.connect(path)
    connection.execute("CREATE TABLE otc_source (key TEXT PRIMARY KEY, value TEXT)")
    stat = os.stat(request["input"])
    for key, value in (
        ("extract", request["input"]),
        ("extract_size", str(stat.st_size)),
        ("extract_mtime", str(stat.st_mtime)),
        ("filters", json.dumps(request.get("filters") or [])),
        ("tool_version", "0.7.0"),
    ):
        connection.execute("INSERT INTO otc_source VALUES (?, ?)", (key, value))
    connection.execute(
        "CREATE TABLE otc_original (layer TEXT, osm_type TEXT, osm_id INTEGER, tags TEXT, geom BLOB, node_refs TEXT)"
    )
    connection.executemany("INSERT INTO otc_original VALUES (?, ?, ?, ?, ?, NULL)", originals)
    connection.commit()
    connection.close()


def tile_layers(kind, request):
    names = [entry.get("layer") for entry in request.get("dataLayers") or []]
    if kind in ("compile_basemap", "append_layers", "extract"):
        names = ["water", "transportation"] + names
    if kind == "contours":
        names = [request.get("layer") or "contour"]
    return [{"id": name, "fields": {}} for name in names]


def write_archive(kind, request, output):
    if kind == "dem":
        metadata = {
            "name": "terrain",
            "format": "png",
            "encoding": request.get("encoding") or "terrarium",
            "tileSize": request.get("tileSize") or 512,
            "type": "baselayer",
        }
        tiles = [(z, x, y, TERRARIUM_1234) for z, x, y in TILES]
        tile_type, tile_format = 2, "png"
    else:
        metadata = {"name": request.get("name") or kind, "vector_layers": tile_layers(kind, request)}
        tiles = [(z, x, y, gzip.compress(b"fake tile")) for z, x, y in TILES]
        tile_type, tile_format = 1, "pbf"
    if output.endswith(".mbtiles"):
        write_mbtiles(output, tile_format, metadata, tiles)
    else:
        write_pmtiles(output, tile_type, metadata, tiles)


def write_style(request):
    """A style for the ``style`` job: QML, or MapLibre with a layer per
    layer styles entry and the relief's sources."""
    output = request["output"]
    if request.get("format") == "qml":
        with open(output, "w") as file:
            file.write(QML)
        return
    style = maplibre_style(request.get("archive", ""))
    if request.get("glyphs"):
        style["glyphs"] = request["glyphs"]
    if request.get("layerStyles"):
        with open(request["layerStyles"], encoding="utf-8") as file:
            for name in re.findall(r"^\s*-\s*id:\s*([A-Za-z0-9_]+)", file.read(), re.M):
                style["layers"].append(
                    {"id": f"{name}-line", "type": "line", "source": "openmaptiles", "source-layer": name}
                )
    relief = request.get("relief") or {}
    if relief.get("demUrl"):
        style["sources"]["terrain"] = {"type": "raster-dem", "url": relief["demUrl"], "encoding": relief["encoding"]}
    if relief.get("contoursUrl"):
        style["sources"]["contours"] = {"type": "vector", "url": relief["contoursUrl"]}
    with open(output, "w") as file:
        json.dump(style, file)


def write_tif(path):
    try:
        from osgeo import gdal, osr
    except ImportError:
        with open(path, "wb") as file:
            file.write(b"not a tif")
        return
    dataset = gdal.GetDriverByName("GTiff").Create(path, 4, 4, 1, gdal.GDT_Float32)
    dataset.SetGeoTransform((823000.0, 30.0, 0, 2440000.0, 0, -30.0))
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(3857)
    dataset.SetProjection(srs.ExportToWkt())
    dataset.GetRasterBand(1).Fill(1234.0)
    dataset = None
OSC = """<?xml version='1.0' encoding='UTF-8'?>
<osmChange version="0.6" generator="fake"><modify/></osmChange>
"""


def write_output(kind, request):
    output = request.get("output")
    if kind == "style":
        if output:
            write_style(request)
        return
    if kind == "raster_mosaic":
        write_tif(output)
        return
    if kind == "osm_edits":
        if request.get("dryRun"):
            return
        with open(output, "wb") as file:
            file.write(b"fake osm_edits")
        for key in ("changeOutput", "uploadChangeOutput"):
            if request.get(key):
                with open(request[key], "w", encoding="utf-8") as file:
                    file.write(OSC)
        return
    if kind == "osm_layers" and output and output.endswith(".gpkg"):
        try:
            write_osm_layers(output, request)
            return
        except ImportError:
            pass
    if kind == "write_style_pack":
        os.makedirs(request["directory"])
        with open(os.path.join(request["directory"], "style.json"), "w") as file:
            json.dump(maplibre_style(request.get("archiveUrl", "")), file)
        return
    if kind == "fetch_sources":
        os.makedirs(request["directory"], exist_ok=True)
        return
    if kind == "fetch_extract":
        os.makedirs(request["directory"], exist_ok=True)
        with open(os.path.join(request["directory"], "fake.osm.pbf"), "wb") as file:
            file.write(b"pbf")
        return
    if not output:
        return
    if output.endswith(".gpkg"):
        write_gpkg(output)
    elif output.endswith(".geojson") or output.endswith(".json"):
        with open(output, "w") as file:
            json.dump(SQUARE, file)
    elif os.environ.get("FAKE_OTC_ARCHIVE") and kind in ("compile_basemap", "compile_data_layers", "extract"):
        shutil.copyfile(os.environ["FAKE_OTC_ARCHIVE"], output)
    elif output.endswith((".pmtiles", ".mbtiles")) and kind in (
        "compile_basemap",
        "compile_data_layers",
        "append_layers",
        "dem",
        "contours",
    ):
        write_archive(kind, request, output)
    else:
        with open(output, "wb") as file:
            file.write(b"fake " + kind.encode())


def result_for(kind, request):
    result = {"fake": True, "kind": kind}
    if kind == "pbf_info":
        result.update({"bounds": [7.40, 43.72, 7.44, 43.75], "nodes": 30000, "ways": 4000, "relations": 200})
    elif kind == "osm_tag_census":
        result.update({"keys": [{"key": "highway", "count": 1200, "values": [{"value": "residential", "count": 300}]}]})
    elif kind == "fetch_extract":
        result.update({"path": os.path.join(request["directory"], "fake.osm.pbf"), "bytes": 3, "downloaded": True})
    elif kind == "osm_edits":
        result.update(
            {
                "created": {"nodes": 1, "ways": 0, "relations": 0},
                "modified": {"nodes": 0, "ways": 2, "relations": 0},
                "deleted": {"nodes": 0, "ways": 1, "relations": 0},
                "skipped": [
                    {"file": request["edits"][0], "layer": "lines", "osmType": "way", "osmId": 9, "reason": "fake"}
                ],
                "conflicts": [{"osmType": "way", "osmId": 201, "files": list(request["edits"])}],
                "changeOutput": request.get("changeOutput"),
                "uploadChangeOutput": request.get("uploadChangeOutput"),
            }
        )
        if request.get("dryRun"):
            result.pop("output", None)
            return result
    elif kind in ("inspect", "verify"):
        result.update({"tile_type": "mvt", "problem_count": 0, "problems": []})
    if request.get("output"):
        result["output"] = request["output"]
    return result


def run_envelope(path):
    with open(path, encoding="utf-8") as file:
        envelope = json.load(file)
    record({"argv": sys.argv[1:], "envelope": envelope})
    if envelope.get("abiVersion") != 1:
        emit({"event": "error", "errorKind": "invalid_request", "message": "bad abiVersion"})
        return 1
    kind = envelope["kind"]
    request = envelope["request"]
    if BEHAVIOR == "crash":
        sys.stderr.write("thread 'main' panicked at fake crash\n")
        return 3
    if BEHAVIOR == "fail":
        emit({"event": "progress", "stage": "read_osm", "message": "Reading", "fraction": 0.1})
        emit({"event": "error", "errorKind": "failed", "message": "fake failure", "stage": "read_osm"})
        return 1
    if BEHAVIOR == "slow":
        count = 0
        while not STOP.is_set() and count < 600:
            emit({"event": "progress", "stage": "read_osm", "message": "Reading OSM", "fraction": min(count / 600, 1)})
            time.sleep(0.05)
            count += 1
        emit({"event": "error", "errorKind": "cancelled", "message": "The compile was cancelled", "stage": "read_osm"})
        return 130
    for index, stage in enumerate(("read_osm", "write_tiles", "finish")):
        if BEHAVIOR == "garbage":
            sys.stdout.write("not json\n{broken\n")
        emit(
            {
                "event": "progress",
                "stage": stage,
                "message": f"Stage {stage}",
                "fraction": 0.5,
                "overall": (index + 1) / 3,
            }
        )
    write_output(kind, request)
    emit({"event": "result", "kind": kind, "result": result_for(kind, request)})
    return 0


def maplibre_style(url):
    return {
        "version": 8,
        "sources": {"openmaptiles": {"type": "vector", "url": url}},
        "layers": [
            {"id": "background", "type": "background", "paint": {"background-color": "#f8f4f0"}},
            {
                "id": "water",
                "type": "fill",
                "source": "openmaptiles",
                "source-layer": "water",
                "paint": {"fill-color": "#a0c8f0"},
            },
            {
                "id": "road",
                "type": "line",
                "source": "openmaptiles",
                "source-layer": "transportation",
                "paint": {"line-color": "#ffffff", "line-width": 2},
            },
        ],
    }


QML = """<!DOCTYPE qgis PUBLIC 'http://mrcc.com/qgis.dtd' 'SYSTEM'>
<qgis version="3.40" styleCategories="Symbology">
</qgis>
"""


def option(args, name):
    if name in args:
        index = args.index(name)
        return args[index + 1] if index + 1 < len(args) else None
    return None


def serve(args):
    import http.server

    archives = []
    skip = False
    for index, arg in enumerate(args):
        if skip:
            skip = False
            continue
        if arg in ("--host", "--port", "--style-pack"):
            skip = True
            continue
        if arg.startswith("--"):
            continue
        archives.append(arg)
    if "--mlt-as-mvt" in args and LEGACY:
        sys.stderr.write("unknown serve option '--mlt-as-mvt'\n")
        return 2
    host = option(args, "--host") or "127.0.0.1"
    port = int(option(args, "--port") or 8080)
    names = [os.path.splitext(os.path.basename(path))[0] for path in archives]
    extensions = {}
    for name, path in zip(names, archives):
        try:
            with open(path, "rb") as file:
                header = file.read(127)
            extensions[name] = (
                "png" if len(header) == 127 and header.startswith(b"PMTiles") and header[99] == 2 else "mvt"
            )
        except OSError:
            extensions[name] = "mvt"

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            for name in names:
                if self.path == f"/tiles/{name}.json":
                    shown = f"http://127.0.0.1:{server.server_address[1]}"
                    body = json.dumps(
                        {
                            "tilejson": "3.0.0",
                            "tiles": [f"{shown}/tiles/{name}/{{z}}/{{x}}/{{y}}.{extensions[name]}"],
                            "minzoom": 0,
                            "maxzoom": 14,
                        }
                    ).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if self.path.startswith(f"/tiles/{name}/") and self.path.endswith(".png"):
                    tile = png(132, 210, 0, size=256)
                    self.send_response(200)
                    self.send_header("Content-Type", "image/png")
                    self.send_header("Content-Length", str(len(tile)))
                    self.end_headers()
                    self.wfile.write(tile)
                    return
            self.send_response(204)
            self.end_headers()

    server = http.server.ThreadingHTTPServer((host, port), Handler)
    shown_host = "127.0.0.1" if host == "0.0.0.0" else host
    actual = server.server_address[1]
    for name, path in zip(names, archives):
        sys.stderr.write(
            f"Serving {path} (pmtiles, zooms 0-14): style http://{shown_host}:{actual}/styles/{name}.json, "
            f"map http://{shown_host}:{actual}/maps/{name}\n"
        )
    if host == "0.0.0.0":
        sys.stderr.write(f"Other devices: http://192.168.1.20:{actual}/\n")
    sys.stderr.write(f"Listening on http://{shown_host}:{actual}/; press Ctrl-C to stop\n")
    sys.stderr.flush()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    watch_stdin()
    while not STOP.is_set():
        time.sleep(0.05)
    server.shutdown()
    return 130


def legacy_command(args):
    record({"argv": args})
    if BEHAVIOR == "slow":
        while not STOP.is_set():
            sys.stderr.write("Reading OSM 10%\n")
            sys.stderr.flush()
            time.sleep(0.05)
        sys.stderr.write("Stopped\n")
        return 130
    if BEHAVIOR == "fail":
        sys.stderr.write("error: fake failure\n")
        return 1
    sys.stderr.write("Reading OSM 50%\n\x1b[2KWriting tiles 100%\n")
    output = option(args, "--output")
    if output:
        kind = {"compile": "compile_basemap"}.get(args[0], args[0])
        write_output(kind, {"output": output})
    if args[0] == "style" and "--offline" in args:
        write_output("write_style_pack", {"directory": option(args, "--offline"), "archiveUrl": args[1]})
        return 0
    if "--json" in args:
        sys.stdout.write(json.dumps({"argv": args, "legacy": True}) + "\n")
    return 0


def main():
    signal.signal(signal.SIGTERM, on_term)
    args = sys.argv[1:]
    if not args:
        sys.stderr.write("usage\n")
        return 2
    if args[0] == "--version":
        print("osm-tile-compiler 0.6.0" if LEGACY else "osm-tile-compiler 0.7.0")
        return 0
    if args[0] == "capabilities":
        record({"argv": args})
        if LEGACY:
            sys.stderr.write("unknown command 'capabilities'\n")
            return 2
        kinds = os.environ.get("FAKE_OTC_KINDS")
        print(
            json.dumps(
                {
                    "version": "0.7.0",
                    "protocolVersion": 1,
                    "abiVersion": 1,
                    "jobKinds": kinds.split(",") if kinds else ALL_KINDS,
                    "tileFormats": ["mvt", "mlt"],
                    "schemas": ["openmaptiles", "shortbread"],
                    "outputFormats": ["pmtiles", "mbtiles"],
                }
            )
        )
        return 0
    if args[0] in ("--parent-stdin", "--request"):
        if args[0] == "--parent-stdin":
            watch_stdin()
            args = args[1:]
        if LEGACY:
            record({"argv": sys.argv[1:]})
            emit(
                {
                    "event": "error",
                    "errorKind": "invalid_request",
                    "message": "Invalid compiler request: unknown field abiVersion",
                }
            )
            return 1
        return run_envelope(args[1])
    if args[0] == "serve":
        return serve(args[1:])
    if args[0] == "style" and "--offline" not in args:
        record({"argv": args})
        if "--format" in args:
            if LEGACY:
                sys.stderr.write("unknown style option '--format'\n")
                return 2
            sys.stdout.write(QML)
            return 0
        sys.stdout.write(json.dumps(maplibre_style(args[1])))
        return 0
    if args[0] == "search":
        record({"argv": args})
        query = " ".join(
            arg for arg in args[2:] if not arg.startswith("--") and not arg.replace(".", "").lstrip("-").isdigit()
        )
        if "nothing" in query:
            sys.stderr.write(f"Nothing found for '{query}'\n")
            return 0
        print(
            json.dumps(
                [
                    {
                        "name": "Monte-Carlo",
                        "other_names": [],
                        "layer": "place",
                        "class": "suburb",
                        "subclass": "",
                        "longitude": 7.4246,
                        "latitude": 43.7384,
                        "context": "Monaco",
                        "distance_m": None,
                        "ele": None,
                        "reference": None,
                        "feature_id": 12,
                        "score": 3.5,
                    }
                ]
            )
        )
        return 0
    if LEGACY or args[0] in (
        "compile",
        "inspect",
        "verify",
        "extract",
        "update",
        "fetch-sources",
        "diff",
        "apply",
        "style",
        "search-index",
    ):
        return legacy_command(args)
    sys.stderr.write(f"unknown command '{args[0]}'\n")
    return 2


if __name__ == "__main__":
    code = main()
    sys.stdout.flush()
    sys.stderr.flush()
    # A daemon thread may be blocked reading stdin: leave without finalizing.
    os._exit(code)
