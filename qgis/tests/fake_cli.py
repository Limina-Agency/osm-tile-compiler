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

import json
import os
import shutil
import signal
import sys
import threading
import time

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


OSC = """<?xml version='1.0' encoding='UTF-8'?>
<osmChange version="0.6" generator="fake"><modify/></osmChange>
"""


def write_output(kind, request):
    output = request.get("output")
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
                            "tiles": [f"{shown}/tiles/{name}/{{z}}/{{x}}/{{y}}.mvt"],
                            "minzoom": 0,
                            "maxzoom": 14,
                        }
                    ).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)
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
