#!/usr/bin/env python3
"""Digests of a PMTiles archive's tiles, for checking that a change to the
compiler leaves its output byte for byte as it was, and finding where it
doesn't.

    digest.py ARCHIVE [--json OUT.json] [--tiles OUT.tiles] [--jobs N]
    digest.py --compare A.json B.json [--tiles A.tiles B.tiles] [--limit N]

The first form reads every tile once and writes a JSON summary:

- `sha256`: the archive file's own hash.
- `tiles_sha256`: the uncompressed tiles in tile-id order, so two archives
  with the same tiles but another layout or tile compression still match.
- per zoom: addressed and distinct tiles, stored and uncompressed bytes, and
  a digest of the zoom's tiles.
- per zoom and layer (MVT only): the layer's tiles, bytes and digest, so a
  difference is narrowed down to the layers and zooms that hold it.

`--tiles` also writes each directory entry's tile id, run length and a
16-byte hash of its uncompressed tile, which `--compare` uses to list the
first tiles that differ (z/x/y).

Standard library only. Uncompressing and hashing run in `--jobs` processes
(default: every CPU); a continent's archive takes minutes.
"""
import argparse, gzip, hashlib, json, multiprocessing, os, struct, sys

HEADER_BYTES = 127
COMPRESSION = {0: "unknown", 1: "none", 2: "gzip", 3: "brotli", 4: "zstd"}
TILE_TYPE = {0: "unknown", 1: "mvt", 2: "png", 3: "jpeg", 4: "webp", 5: "avif", 6: "mlt"}


def varint(b, i):
    r = s = 0
    while True:
        c = b[i]
        i += 1
        r |= (c & 0x7F) << s
        s += 7
        if c < 0x80:
            return r, i


def uncompress(data, kind):
    if kind == 1:
        return data
    if kind == 2:
        return gzip.decompress(data)
    raise SystemExit(f"compression {COMPRESSION.get(kind, kind)} is not supported")


def directory(b):
    i = 0
    n, i = varint(b, i)
    ids, last = [], 0
    for _ in range(n):
        d, i = varint(b, i)
        last += d
        ids.append(last)
    runs = []
    for _ in range(n):
        v, i = varint(b, i)
        runs.append(v)
    lengths = []
    for _ in range(n):
        v, i = varint(b, i)
        lengths.append(v)
    offsets = []
    for k in range(n):
        v, i = varint(b, i)
        offsets.append(offsets[-1] + lengths[k - 1] if v == 0 and k > 0 else v - 1)
    return list(zip(ids, runs, lengths, offsets))


def header(f):
    f.seek(0)
    h = f.read(HEADER_BYTES)
    if h[:7] != b"PMTiles" or h[7] != 3:
        raise SystemExit("not a PMTiles v3 archive")
    fields = struct.unpack("<8Q", h[8:72])
    return {
        "root": (fields[0], fields[1]),
        "leaves": fields[4],
        "data": fields[6],
        "internal": h[97],
        "compression": h[98],
        "type": h[99],
    }


def entries(f, h):
    """Every tile entry (id, run length, length, offset), in id order."""
    out = []

    def walk(offset, length):
        f.seek(offset)
        for tile_id, run, size, off in directory(uncompress(f.read(length), h["internal"])):
            if run == 0:
                walk(h["leaves"] + off, size)
            else:
                out.append((tile_id, run, size, off))

    walk(*h["root"])
    return out


# Zoom z's first tile id: (4^z - 1) / 3.
ZOOM_START = [(4**z - 1) // 3 for z in range(33)]


def zoom_of(tile_id):
    z = 0
    while ZOOM_START[z + 1] <= tile_id:
        z += 1
    return z


def layers(tile):
    """An MVT tile's layers: (name, bytes of the whole layer field)."""
    out, i, n = [], 0, len(tile)
    while i < n:
        start = i
        key, i = varint(tile, i)
        wire = key & 7
        if wire == 2:
            size, i = varint(tile, i)
            body = tile[i : i + size]
            i += size
            if key >> 3 == 3:
                name, j, m = "", 0, len(body)
                while j < m:
                    k, j = varint(body, j)
                    if k & 7 == 2:
                        s, j = varint(body, j)
                        if k >> 3 == 1:
                            name = body[j : j + s].decode("utf-8", "replace")
                            break
                        j += s
                    elif k & 7 == 0:
                        _, j = varint(body, j)
                    elif k & 7 == 1:
                        j += 8
                    elif k & 7 == 5:
                        j += 4
                    else:
                        break
                out.append((name, tile[start:i]))
        elif wire == 0:
            _, i = varint(tile, i)
        elif wire == 1:
            i += 8
        elif wire == 5:
            i += 4
        else:
            raise ValueError("bad MVT tile")
    return out


_worker = {}


def _init(path, h):
    _worker["f"] = open(path, "rb")
    _worker["h"] = h


def _digest(batch):
    f, h = _worker["f"], _worker["h"]
    out = []
    for off, size in batch:
        f.seek(h["data"] + off)
        raw = uncompress(f.read(size), h["compression"])
        parts = []
        if h["type"] == 1:
            for name, body in layers(raw):
                parts.append((name, len(body), hashlib.blake2b(body, digest_size=16).digest()))
        out.append((off, len(raw), hashlib.blake2b(raw, digest_size=16).digest(), parts))
    return out


def digest(path, jobs, tiles_out):
    with open(path, "rb") as f:
        h = header(f)
        tile_entries = entries(f, h)
    sha = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 24):
            sha.update(chunk)
    distinct = {}
    for _, _, size, off in tile_entries:
        distinct.setdefault(off, size)
    order = sorted(distinct.items())
    batches = [order[i : i + 2000] for i in range(0, len(order), 2000)]
    # Per distinct tile: its uncompressed size, hash and layers.
    results = {}
    layer_names = []
    layer_index = {}
    with multiprocessing.Pool(jobs, initializer=_init, initargs=(path, h)) as pool:
        for batch in pool.imap(_digest, batches, chunksize=4):
            for off, raw_size, tile_hash, parts in batch:
                packed = []
                for name, size, d in parts:
                    if name not in layer_index:
                        layer_index[name] = len(layer_names)
                        layer_names.append(name)
                    packed.append((layer_index[name], size, d))
                results[off] = (raw_size, tile_hash, tuple(packed))
    tiles_sha = hashlib.sha256()
    zooms = {}
    zoom_layers = {}
    seen_at_zoom = {}
    tiles_file = open(tiles_out, "wb") if tiles_out else None
    for tile_id, run, size, off in tile_entries:
        raw_size, tile_hash, parts = results[off]
        if tiles_file:
            tiles_file.write(struct.pack("<QI", tile_id, run) + tile_hash)
        # A run may cross into the next zoom: count each zoom's share.
        first = tile_id
        while run > 0:
            z = zoom_of(first)
            share = min(run, ZOOM_START[z + 1] - first)
            record = struct.pack("<QI", first, share) + tile_hash
            tiles_sha.update(record)
            zoom = zooms.setdefault(
                z, {"tiles": 0, "distinct": 0, "stored_bytes": 0, "raw_bytes": 0, "_h": hashlib.sha256()}
            )
            zoom["tiles"] += share
            zoom["stored_bytes"] += size * share
            zoom["raw_bytes"] += raw_size * share
            zoom["_h"].update(record)
            if (z, off) not in seen_at_zoom:
                seen_at_zoom[(z, off)] = True
                zoom["distinct"] += 1
            for index, layer_size, d in parts:
                layer = zoom_layers.setdefault(
                    (z, index), {"tiles": 0, "raw_bytes": 0, "_h": hashlib.sha256()}
                )
                layer["tiles"] += share
                layer["raw_bytes"] += layer_size * share
                layer["_h"].update(struct.pack("<QI", first, share) + d)
            first += share
            run -= share
    if tiles_file:
        tiles_file.close()
    report = {
        "archive": os.path.basename(path),
        "sha256": sha.hexdigest(),
        "tile_type": TILE_TYPE.get(h["type"], h["type"]),
        "tile_compression": COMPRESSION.get(h["compression"], h["compression"]),
        "addressed_tiles": sum(run for _, run, _, _ in tile_entries),
        "distinct_tiles": len(distinct),
        "tiles_sha256": tiles_sha.hexdigest(),
        "zooms": {},
    }
    for z in sorted(zooms):
        zoom = zooms[z]
        entry = {k: v for k, v in zoom.items() if not k.startswith("_")}
        entry["sha256"] = zoom["_h"].hexdigest()
        entry["layers"] = {}
        for (lz, index), layer in sorted(zoom_layers.items(), key=lambda kv: layer_names[kv[0][1]]):
            if lz == z:
                entry["layers"][layer_names[index]] = {
                    "tiles": layer["tiles"],
                    "raw_bytes": layer["raw_bytes"],
                    "sha256": layer["_h"].hexdigest(),
                }
        report["zooms"][str(z)] = entry
    return report


def tile_name(tile_id):
    z = zoom_of(tile_id)
    pos = tile_id - ZOOM_START[z]
    # Hilbert curve position to x/y, as PMTiles orders tiles.
    n = 1 << z
    x = y = 0
    s, t = 1, pos
    while s < n:
        rx = 1 & (t // 2)
        ry = 1 & (t ^ rx)
        if ry == 0:
            if rx == 1:
                x, y = s - 1 - x, s - 1 - y
            x, y = y, x
        x += s * rx
        y += s * ry
        t //= 4
        s *= 2
    return f"{z}/{x}/{y}"


def runs(path):
    """The (tile id, run length, hash) records of a --tiles file."""
    with open(path, "rb") as f:
        while rec := f.read(28):
            tile_id, run = struct.unpack("<QI", rec[:12])
            yield tile_id, run, rec[12:]


def differing_tiles(a_path, b_path):
    """Tile ids whose tiles differ, or that only one side has, in id order,
    with which: walks both files' runs side by side."""
    a, b = runs(a_path), runs(b_path)
    ra, rb = next(a, None), next(b, None)
    while ra or rb:
        if rb is None or (ra and ra[0] + ra[1] <= rb[0]):
            yield ra[0], ra[1], "only in A"
            ra = next(a, None)
        elif ra is None or rb[0] + rb[1] <= ra[0]:
            yield rb[0], rb[1], "only in B"
            rb = next(b, None)
        else:
            # The runs overlap: first whatever sticks out in front.
            if ra[0] < rb[0]:
                yield ra[0], rb[0] - ra[0], "only in A"
                ra = (rb[0], ra[1] - (rb[0] - ra[0]), ra[2])
            elif rb[0] < ra[0]:
                yield rb[0], ra[0] - rb[0], "only in B"
                rb = (ra[0], rb[1] - (ra[0] - rb[0]), rb[2])
            common = min(ra[1], rb[1])
            if ra[2] != rb[2]:
                yield ra[0], common, "differs"
            ra = (ra[0] + common, ra[1] - common, ra[2]) if ra[1] > common else next(a, None)
            rb = (rb[0] + common, rb[1] - common, rb[2]) if rb[1] > common else next(b, None)


def compare(a_path, b_path, tiles, limit):
    a, b = json.load(open(a_path)), json.load(open(b_path))
    same = a["tiles_sha256"] == b["tiles_sha256"]
    print(f"archive sha256: {'same' if a['sha256'] == b['sha256'] else 'DIFFERENT'}")
    print(f"tiles: {'same' if same else 'DIFFERENT'} "
          f"({a['addressed_tiles']} vs {b['addressed_tiles']} addressed, "
          f"{a['distinct_tiles']} vs {b['distinct_tiles']} distinct)")
    differing = 0
    for z in sorted(set(a["zooms"]) | set(b["zooms"]), key=int):
        za, zb = a["zooms"].get(z), b["zooms"].get(z)
        if za and zb and za["sha256"] == zb["sha256"]:
            continue
        differing += 1
        if not za or not zb:
            print(f"z{z}: only in {'B' if not za else 'A'}")
            continue
        print(f"z{z}: tiles {za['tiles']} vs {zb['tiles']}, raw bytes {za['raw_bytes']} vs {zb['raw_bytes']}")
        for name in sorted(set(za["layers"]) | set(zb["layers"])):
            la, lb = za["layers"].get(name), zb["layers"].get(name)
            if la and lb and la["sha256"] == lb["sha256"]:
                continue
            fmt = lambda l: f"{l['tiles']} tiles, {l['raw_bytes']} B" if l else "absent"
            print(f"    {name}: {fmt(la)} vs {fmt(lb)}")
    if tiles and not same:
        shown = total = 0
        for tile_id, count, state in differing_tiles(*tiles):
            for k in range(count):
                if shown < limit:
                    print(f"  {tile_name(tile_id + k)} {state}")
                    shown += 1
            total += count
        print(f"{total} tiles differ")
    return 0 if same else 1


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("archive", nargs="?")
    p.add_argument("--json")
    p.add_argument("--tiles", nargs="+")
    p.add_argument("--jobs", type=int, default=os.cpu_count())
    p.add_argument("--compare", nargs=2, metavar=("A", "B"))
    p.add_argument("--limit", type=int, default=20)
    args = p.parse_args()
    if args.compare:
        sys.exit(compare(*args.compare, args.tiles, args.limit))
    if not args.archive:
        p.error("an archive, or --compare A.json B.json")
    report = digest(args.archive, args.jobs, args.tiles[0] if args.tiles else None)
    text = json.dumps(report, indent=1)
    if args.json:
        open(args.json, "w").write(text + "\n")
    else:
        print(text)


if __name__ == "__main__":
    main()
