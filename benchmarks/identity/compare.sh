#!/usr/bin/env bash
# Compiles one input with two compiler binaries and checks that the archives
# hold the same tiles; where they don't, names the zooms, layers and first
# tiles that differ.
#
#   compare.sh BASE_BIN HEAD_BIN OUT_DIR -- COMPILE_ARGS...
#
# COMPILE_ARGS are passed to `compile` as they are, without --output and
# --profile, which this sets: for example
#
#   compare.sh ./main ./branch /tmp/cmp -- berlin.osm.pbf --sources sources --threads 4
#
# Each binary's archive, stage profile, log and digests go in OUT_DIR as
# base.* and head.*. Exits 0 when the tiles match, 1 when they differ.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
base=$1 head=$2 out=$3
shift 3
[ "${1:-}" = "--" ] && shift
mkdir -p "$out"
for side in base head; do
  bin=${!side}
  rm -f "$out/$side.pmtiles"
  start=$(date +%s%N)
  "$bin" compile "$@" --output "$out/$side.pmtiles" --profile "$out/$side.profile.json" \
    > "$out/$side.log" 2>&1 || { echo "$side compile failed:"; tail -5 "$out/$side.log"; exit 2; }
  end=$(date +%s%N)
  ms=$(( (end - start) / 1000000 ))
  printf '%s: %d.%03d s\n' "$side" $((ms / 1000)) $((ms % 1000))
  python3 "$here/digest.py" "$out/$side.pmtiles" --json "$out/$side.digest.json" --tiles "$out/$side.tiles"
done
python3 "$here/digest.py" --compare "$out/base.digest.json" "$out/head.digest.json" \
  --tiles "$out/base.tiles" "$out/head.tiles"
