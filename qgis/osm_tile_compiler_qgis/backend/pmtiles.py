# SPDX-License-Identifier: GPL-2.0-or-later
"""Reading PMTiles v3 archives and copying them to MBTiles.

The compiler writes PMTiles; QGIS opens MBTiles directly and QField only
MBTiles. No compiler job converts one into the other, so the team package
copies its archives here: the tiles are copied as they are stored (gzip
vector tiles stay gzip, as MBTiles readers expect), which is a fraction of
the cost of compiling the archive a second time.

Plain Python, no QGIS imports.
"""

import gzip
import json
import os
import sqlite3
import struct

from .errors import BackendError, JobCancelled

HEADER_BYTES = 127
#: The header's compression codes.
COMPRESSION = {0: "unknown", 1: "none", 2: "gzip", 3: "brotli", 4: "zstd"}
#: The header's tile type codes, and the MBTiles ``format`` of each.
TILE_TYPES = {0: "unknown", 1: "mvt", 2: "png", 3: "jpg", 4: "webp", 5: "avif", 6: "mlt"}
MBTILES_FORMAT = {"mvt": "pbf", "png": "png", "jpg": "jpg", "webp": "webp", "avif": "avif", "mlt": "mlt"}


class Header:
    """A PMTiles v3 header."""

    FIELDS = (
        "root_offset",
        "root_length",
        "metadata_offset",
        "metadata_length",
        "leaf_offset",
        "leaf_length",
        "data_offset",
        "data_length",
        "addressed_tiles",
        "tile_entries",
        "tile_contents",
    )

    def __init__(self, data):
        if len(data) < HEADER_BYTES or not data.startswith(b"PMTiles"):
            raise BackendError("not a PMTiles archive")
        if data[7] != 3:
            raise BackendError(f"PMTiles version {data[7]} is not supported (only 3)")
        values = struct.unpack_from("<11Q", data, 8)
        for name, value in zip(self.FIELDS, values):
            setattr(self, name, value)
        (
            self.clustered,
            self.internal_compression,
            self.tile_compression,
            tile_type,
            self.min_zoom,
            self.max_zoom,
        ) = struct.unpack_from("<6B", data, 96)
        self.tile_type = TILE_TYPES.get(tile_type, "unknown")
        west, south, east, north = struct.unpack_from("<4i", data, 102)
        self.bounds = (west / 1e7, south / 1e7, east / 1e7, north / 1e7)
        self.center_zoom = data[118]
        lon, lat = struct.unpack_from("<2i", data, 119)
        self.center = (lon / 1e7, lat / 1e7)


def _decompress(data, compression):
    if compression in (0, 1):
        return data
    if compression == 2:
        return gzip.decompress(data)
    raise BackendError(f"PMTiles {COMPRESSION.get(compression, compression)} compression is not supported")


def _varints(data):
    position = 0
    length = len(data)
    while position < length:
        value = 0
        shift = 0
        while True:
            byte = data[position]
            position += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if not byte & 0x80:
                break
        yield value


def parse_directory(data):
    """A directory's entries as ``(tile_id, offset, length, run_length)``."""
    values = _varints(data)
    count = next(values, 0)
    tile_ids = []
    last = 0
    for _ in range(count):
        last += next(values)
        tile_ids.append(last)
    run_lengths = [next(values) for _ in range(count)]
    lengths = [next(values) for _ in range(count)]
    entries = []
    for index in range(count):
        raw = next(values)
        if raw == 0 and index > 0:
            offset = entries[index - 1][1] + entries[index - 1][2]
        else:
            offset = raw - 1
        entries.append((tile_ids[index], offset, lengths[index], run_lengths[index]))
    return entries


def _rotate(n, x, y, rx, ry):
    if ry == 0:
        if rx == 1:
            x = n - 1 - x
            y = n - 1 - y
        x, y = y, x
    return x, y


def tile_id_to_zxy(tile_id):
    """``(z, x, y)`` of a PMTiles (Hilbert) tile id."""
    accumulated = 0
    for z in range(32):
        count = 1 << (2 * z)
        if accumulated + count > tile_id:
            position = tile_id - accumulated
            n = 1 << z
            x = y = 0
            t = position
            s = 1
            while s < n:
                rx = 1 & (t // 2)
                ry = 1 & (t ^ rx)
                x, y = _rotate(s, x, y, rx, ry)
                x += s * rx
                y += s * ry
                t //= 4
                s *= 2
            return z, x, y
        accumulated += count
    raise BackendError(f"tile id {tile_id} is out of range")


def zxy_to_tile_id(z, x, y):
    """The PMTiles (Hilbert) tile id of ``(z, x, y)``."""
    accumulated = ((1 << (2 * z)) - 1) // 3
    n = 1 << z
    d = 0
    s = n // 2
    while s > 0:
        rx = 1 if x & s else 0
        ry = 1 if y & s else 0
        d += s * s * ((3 * rx) ^ ry)
        x, y = _rotate(n, x, y, rx, ry)
        s //= 2
    return accumulated + d


class PMTilesReader:
    """A local PMTiles v3 archive: ``header``, ``metadata()``, ``tiles()``."""

    def __init__(self, path):
        self.path = str(path)
        self.file = open(self.path, "rb")
        try:
            self.header = Header(self.file.read(HEADER_BYTES))
        except BackendError:
            self.file.close()
            raise

    def close(self):
        self.file.close()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def _read(self, offset, length):
        self.file.seek(offset)
        data = self.file.read(length)
        if len(data) != length:
            raise BackendError(f"{self.path} is truncated")
        return data

    def metadata(self):
        header = self.header
        if not header.metadata_length:
            return {}
        data = _decompress(self._read(header.metadata_offset, header.metadata_length), header.internal_compression)
        try:
            value = json.loads(data.decode("utf-8"))
        except ValueError as error:
            raise BackendError(f"{self.path}: unreadable metadata: {error}") from error
        return value if isinstance(value, dict) else {}

    def _directory(self, offset, length):
        return parse_directory(_decompress(self._read(offset, length), self.header.internal_compression))

    def entries(self):
        """Every tile entry, ``(tile_id, absolute_offset, length, run_length)``,
        leaf directories followed."""
        header = self.header
        stack = [iter(self._directory(header.root_offset, header.root_length))]
        while stack:
            entry = next(stack[-1], None)
            if entry is None:
                stack.pop()
                continue
            tile_id, offset, length, run_length = entry
            if run_length == 0:
                stack.append(iter(self._directory(header.leaf_offset + offset, length)))
            else:
                yield tile_id, header.data_offset + offset, length, run_length

    def tiles(self):
        """``(z, x, y, data)`` of every addressed tile, data as stored."""
        for tile_id, offset, length, run_length in self.entries():
            data = self._read(offset, length)
            for index in range(run_length):
                z, x, y = tile_id_to_zxy(tile_id + index)
                yield z, x, y, data


def archive_metadata(path):
    """What an archive says of itself: ``{"tile_type", "min_zoom",
    "max_zoom", "bounds", "metadata"}`` for PMTiles or MBTiles; None when it
    cannot be read."""
    path = str(path)
    try:
        if path.lower().endswith(".mbtiles"):
            connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
            try:
                rows = dict(connection.execute("SELECT name, value FROM metadata").fetchall())
            finally:
                connection.close()
            metadata = dict(rows)
            if "json" in rows:
                try:
                    metadata.update(json.loads(rows["json"]))
                except ValueError:
                    pass
            fmt = str(rows.get("format", "")).lower()
            tile_type = {"pbf": "mvt"}.get(fmt, fmt or "unknown")
            bounds = None
            if rows.get("bounds"):
                try:
                    bounds = tuple(float(value) for value in str(rows["bounds"]).split(","))
                except ValueError:
                    bounds = None
            return {
                "tile_type": tile_type,
                "min_zoom": int(rows["minzoom"]) if rows.get("minzoom") not in (None, "") else None,
                "max_zoom": int(rows["maxzoom"]) if rows.get("maxzoom") not in (None, "") else None,
                "bounds": bounds,
                "metadata": metadata,
            }
        with PMTilesReader(path) as reader:
            header = reader.header
            return {
                "tile_type": header.tile_type,
                "min_zoom": header.min_zoom,
                "max_zoom": header.max_zoom,
                "bounds": header.bounds,
                "metadata": reader.metadata(),
            }
    except (OSError, sqlite3.Error, BackendError, ValueError, KeyError):
        return None


def vector_layer_names(path):
    """The tile layers an archive's metadata lists."""
    info = archive_metadata(path)
    if not info:
        return []
    layers = info["metadata"].get("vector_layers") or []
    return [layer.get("id") for layer in layers if isinstance(layer, dict) and layer.get("id")]


def to_mbtiles(source, output, progress=None, cancelled=None, batch=2000):
    """Copies the PMTiles archive ``source`` to a new MBTiles file
    ``output`` (written beside it as ``.part`` and renamed when complete).
    ``progress(fraction)`` is called as tiles are copied; ``cancelled()``
    returning True stops it (``JobCancelled``, nothing left behind).
    Returns ``{"output", "tiles", "bytes"}``."""
    output = str(output)
    if os.path.exists(output):
        raise BackendError(f"{output} exists already")
    partial = output + ".part"
    if os.path.exists(partial):
        os.remove(partial)
    with PMTilesReader(source) as reader:
        header = reader.header
        if header.tile_compression not in (0, 1, 2):
            raise BackendError(
                f"{source}: tiles compressed with {COMPRESSION.get(header.tile_compression)} cannot go to MBTiles"
            )
        metadata = reader.metadata()
        connection = sqlite3.connect(partial)
        try:
            connection.executescript(
                "CREATE TABLE metadata (name TEXT, value TEXT);"
                "CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);"
            )
            rows = {
                "name": metadata.get("name") or os.path.splitext(os.path.basename(output))[0],
                "format": MBTILES_FORMAT.get(header.tile_type, header.tile_type),
                "bounds": ",".join(repr(value) for value in header.bounds),
                "center": f"{header.center[0]!r},{header.center[1]!r},{header.center_zoom}",
                "minzoom": str(header.min_zoom),
                "maxzoom": str(header.max_zoom),
                "type": metadata.get("type") or ("overlay" if header.tile_type in ("mvt", "mlt") else "baselayer"),
            }
            for key, value in metadata.items():
                if key not in rows and isinstance(value, (str, int, float)) and not isinstance(value, bool):
                    rows[key] = str(value)
            if metadata.get("vector_layers"):
                extra = {"vector_layers": metadata["vector_layers"]}
                if metadata.get("tilestats"):
                    extra["tilestats"] = metadata["tilestats"]
                rows["json"] = json.dumps(extra)
            connection.executemany("INSERT INTO metadata VALUES (?, ?)", list(rows.items()))
            total = max(int(header.addressed_tiles), 1)
            done = 0
            pending = []
            for z, x, y, data in reader.tiles():
                pending.append((z, x, (1 << z) - 1 - y, sqlite3.Binary(data)))
                if len(pending) >= batch:
                    if cancelled is not None and cancelled():
                        raise JobCancelled(kind="to_mbtiles")
                    connection.executemany("INSERT INTO tiles VALUES (?, ?, ?, ?)", pending)
                    done += len(pending)
                    pending = []
                    if progress is not None:
                        progress(min(done / total, 1.0))
            if pending:
                connection.executemany("INSERT INTO tiles VALUES (?, ?, ?, ?)", pending)
                done += len(pending)
            connection.execute("CREATE UNIQUE INDEX tile_index ON tiles (zoom_level, tile_column, tile_row)")
            connection.commit()
        except BaseException:
            connection.close()
            if os.path.exists(partial):
                os.remove(partial)
            raise
        connection.close()
    os.replace(partial, output)
    if progress is not None:
        progress(1.0)
    return {"output": output, "tiles": done, "bytes": os.path.getsize(output)}
