#!/usr/bin/env bash
# The steps of the Europe split comparison
# (.github/workflows/europe-split-index-consume.yml):
#
#   run.sh build | download | split | time
#
# split compares the versions; time only runs the branch with both options.
#
# Every version runs on the same machine and the same input, one after the
# other, each starting with an empty page cache. measure.py records every run.
#
# Environment:
#   SRC      directory holding the checkouts ingest-before27, ingest-main and
#            ingest-branch
#   DATA     work directory, on the volume whose space is measured
#   LOGS     where the measurements go
#   URL      the extract; URL.md5 holds its checksum
#   SHARDS   node-balanced shards
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=$DATA/bin
pbf=$DATA/extract.osm.pbf
mkdir -p "$bin" "$LOGS"

measure() { # NAME COMMAND...
  local name=$1
  shift
  sync
  echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null
  python3 "$here/measure.py" --name "$name" --out "$LOGS" --disk "$DATA" -- "$@" || {
    local status=$?
    tail -40 "$LOGS/$name.stderr"
    return $status
  }
}

report() { # TITLE NAME...
  local title=$1 files=()
  shift
  for name in "$@"; do files+=("$LOGS/$name.json"); done
  python3 "$here/report.py" "$title" "${files[@]}" | tee -a "$LOGS/report.md" "${GITHUB_STEP_SUMMARY:-/dev/null}"
}

build() {
  local version
  for version in before27 main branch; do
    (cd "$SRC/ingest-$version" && cargo build --release --locked --example split_shards --example index_pbf)
    cp "$SRC/ingest-$version/target/release/examples/split_shards" "$bin/split-$version"
  done
  cp "$SRC/ingest-main/target/release/examples/index_pbf" "$bin/"
}

# index_pbf writes the extract and its index as the bytes arrive. A pipe
# cannot resume, so a failed download starts over.
download() {
  local start attempt expected
  expected=$(curl -fsSL --retry 5 --retry-delay 30 "$URL.md5" | cut -d' ' -f1)
  for attempt in 1 2 3; do
    start=$(date +%s)
    if curl -fsSL --speed-limit 1000000 --speed-time 120 "$URL" |
      /usr/bin/time -v -o "$LOGS/index.time" "$bin/index_pbf" --stdin "$pbf" --index "$pbf.idx" --stride 8; then
      echo "download_and_index_seconds=$(($(date +%s) - start))" | tee -a "$LOGS/timings.txt"
      break
    fi
    [ "$attempt" -lt 3 ] || return 1
    sleep 30
  done
  grep -E "User time|System time|Maximum resident" "$LOGS/index.time"
  echo "$expected  $pbf" | md5sum -c -
  echo "$expected" > "$LOGS/extract.md5"
  ls -l "$DATA" | tee "$LOGS/extract.txt"
}

split_and_hash() { # NAME VERSION [OPTIONS...]
  local name=$1 version=$2
  shift 2
  rm -rf "$DATA/shards"
  mkdir -p "$DATA/shards"
  measure "$name" "$bin/split-$version" "$pbf" "$DATA/shards" --balanced "$SHARDS" --zlib 1 --index "$pbf.idx" "$@"
  (cd "$DATA/shards" && find . -name '*.osm.pbf' -print0 | xargs -0 -P 4 -n 1 sha256sum | sort -k 2) > "$LOGS/$name.sha256"
}

split() {
  local name runs=(before27 main branch branch-consume)
  split_and_hash before27 before27
  mv "$DATA/shards/shard-21.osm.pbf" "$DATA/before27-21.osm.pbf"
  split_and_hash main main
  mv "$DATA/shards/shard-21.osm.pbf" "$DATA/main-21.osm.pbf"
  # What pull request 27 changed in shard-21, object by object.
  ls -l "$DATA"/*-21.osm.pbf | tee "$LOGS/shard-21.txt"
  osmium diff --suppress-common --output-format opl --output "$LOGS/shard-21-diff.opl" \
    "$DATA/before27-21.osm.pbf" "$DATA/main-21.osm.pbf" || true
  cut -c1-2 "$LOGS/shard-21-diff.opl" | sort | uniq -c | tee -a "$LOGS/shard-21.txt"
  rm "$DATA"/*-21.osm.pbf
  split_and_hash branch branch
  split_and_hash branch-consume branch --consume-input
  report "Split" "${runs[@]}"
  for name in before27 branch branch-consume; do
    echo "$name: $(diff "$LOGS/main.sha256" "$LOGS/$name.sha256" | grep -c '^>' || true) of $(wc -l < "$LOGS/$name.sha256") files differ from main"
  done | tee "$LOGS/split-identity.txt" | tee -a "$LOGS/report.md" "${GITHUB_STEP_SUMMARY:-/dev/null}"
}

time_split() {
  split_and_hash branch-consume branch --consume-input
  report "Split" branch-consume
}

case "${1:-}" in
  build) build ;;
  download) download ;;
  split) split ;;
  time) time_split ;;
  *) sed -n '2,20p' "$0" >&2; exit 2 ;;
esac
