#!/usr/bin/env bash
# The steps of the old-against-new comparison (.github/workflows/europe-old-vs-new.yml):
#
#   run.sh build-splitters | build-compilers | download | split-ab | split | compile-ab
#
# Both versions run on the same machine and the same input, one after the
# other, each starting with an empty page cache. measure.py records every run.
#
# Environment:
#   SRC      directory holding the checkouts old, new, ingest-old and ingest-new
#   DATA     work directory, on the volume whose space is measured
#   LOGS     where the measurements go
#   URL      the extract; URL.md5 holds its checksum
#   SHARDS   node-balanced shards
#   ORDER    compile-ab: which version compiles first, "old new" or "new old"
#   PGO_TRAIN  build-compilers: URLs of the extracts the new compiler's
#              profile-guided build trains on; empty builds it with --release
#   OMIT_SOURCES  supplemental datasets to leave out, or none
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

build_splitters() {
  (cd "$SRC/ingest-old" && cargo build --release --locked --example split_shards)
  cp "$SRC/ingest-old/target/release/examples/split_shards" "$bin/split-old"
  (cd "$SRC/ingest-new" && cargo build --release --locked --example split_shards --example index_pbf)
  cp "$SRC/ingest-new/target/release/examples/split_shards" "$bin/split-new"
  cp "$SRC/ingest-new/target/release/examples/index_pbf" "$bin/"
}

# Each compiler is built as its own release workflow builds it: the old one
# with --release, the new one with the dist profile and PGO.
build_compilers() {
  export CARGO_TARGET_DIR=$DATA/target
  local host train=() url file raw box start
  host=$(rustc -vV | sed -n 's/^host: //p')
  mkdir -p "$DATA/sources"
  start=$(date +%s)
  (cd "$SRC/old" && cargo build --release --locked -p osm-tile-compiler)
  cp "$CARGO_TARGET_DIR/release/osm-tile-compiler" "$bin/compile-old"
  rm -rf "$CARGO_TARGET_DIR"
  echo "build_old_seconds=$(($(date +%s) - start))" | tee -a "$LOGS/timings.txt"
  start=$(date +%s)
  if [ -n "${PGO_TRAIN:-}" ]; then
    mkdir -p "$DATA/pgo-train"
    for url in $PGO_TRAIN; do
      file=$DATA/pgo-train/$(basename "$url")
      raw=$DATA/pgo-train/raw-$(basename "$url")
      curl -fsSL --retry 10 --retry-connrefused --retry-delay 30 -o "$raw" "$url"
      # openstreetmap.fr's extracts carry no box in their header, which a
      # compile without --bounds needs: osmium writes the data's.
      box=$(osmium fileinfo -e -g data.bbox "$raw" | tr -d '()')
      osmium extract -b "$box" -s simple --set-bounds -o "$file" "$raw"
      rm "$raw"
      train+=("$file")
    done
    (cd "$SRC/new" && TARGET=$host PGO_DIR=$DATA/pgo PGO_SOURCES=$DATA/sources scripts/pgo.sh "${train[@]}")
    cp "$CARGO_TARGET_DIR/$host/dist/osm-tile-compiler" "$bin/compile-new"
    rm -rf "$DATA/pgo" "$DATA/pgo-train"
  else
    (cd "$SRC/new" && cargo build --release --locked -p osm-tile-compiler)
    cp "$CARGO_TARGET_DIR/release/osm-tile-compiler" "$bin/compile-new"
  fi
  rm -rf "$CARGO_TARGET_DIR"
  echo "build_new_seconds=$(($(date +%s) - start))" | tee -a "$LOGS/timings.txt"
  "$bin/compile-old" --version
  "$bin/compile-new" --version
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

run_split() { # NAME VERSION [OPTIONS...]
  local name=$1 version=$2
  shift 2
  rm -rf "$DATA/shards"
  mkdir -p "$DATA/shards"
  measure "$name" "$bin/split-$version" "$pbf" "$DATA/shards" --balanced "$SHARDS" --zlib 1 "$@"
}

split_and_hash() { # NAME VERSION [OPTIONS...]
  run_split "$@"
  (cd "$DATA/shards" && find . -name '*.osm.pbf' -print0 | xargs -0 -P 4 -n 1 sha256sum | sort -k 2) > "$LOGS/$1.sha256"
}

# Old and new twice, in mirrored order so that drift on the machine evens
# out. The run that gives the input's disk back destroys it, so it is last.
split_ab() {
  local name
  split_and_hash split-old-1 old
  split_and_hash split-new-1 new --index "$pbf.idx"
  split_and_hash split-new-2 new --index "$pbf.idx"
  split_and_hash split-old-2 old
  split_and_hash split-new-consume new --consume-input
  report "Split" split-old-1 split-old-2 split-new-1 split-new-2 split-new-consume
  for name in split-old-2 split-new-1 split-new-2 split-new-consume; do
    echo "$name: $(diff "$LOGS/split-old-1.sha256" "$LOGS/$name.sha256" | grep -c '^>' || true) of $(wc -l < "$LOGS/$name.sha256") files differ from split-old-1"
  done | tee "$LOGS/split-identity.txt" | tee -a "$LOGS/report.md" "${GITHUB_STEP_SUMMARY:-/dev/null}"
}

split_once() {
  "$bin/compile-new" pbf-info "$pbf" --json | python3 -c "
import json, sys
print(*(f'{v:.5f}' for v in json.load(sys.stdin)['bounds']))" | tee "$LOGS/bounds.txt"
  run_split split-new new --index "$pbf.idx"
  rm "$pbf" "$pbf.idx"
  ls -l "$DATA/shards" > "$LOGS/shards.txt"
}

# The first compile keeps the shards for the second, which deletes each once
# read if it can (the old compiler cannot).
compile_ab() {
  local version omit=() first=${ORDER%% *}
  [ "${OMIT_SOURCES:-none}" != none ] && omit=(--omit-sources "$OMIT_SOURCES")
  OTC_SHARDS=$(cat "$DATA/shards/shards.spec")
  export OTC_SHARDS OTC_GLOBAL_RELATIONS=$DATA/shards/relations.osm.pbf
  for version in $ORDER; do
    if [ "$version" = "$first" ]; then unset OTC_SHARDS_DELETE; else export OTC_SHARDS_DELETE=1; fi
    mkdir -p "$DATA/tmp"
    # shellcheck disable=SC2046 # four numbers, four arguments
    measure "compile-$version" "$bin/compile-$version" compile "$DATA/shards/shard-00.osm.pbf" \
      --output "$DATA/$version.pmtiles" --temp-dir "$DATA/tmp" --sources "$DATA/sources" --fetch \
      "${omit[@]}" --threads 4 --bounds $(cat "$LOGS/bounds.txt") --json
    rm -rf "$DATA/tmp"
    ls -l "$DATA/$version.pmtiles" | tee "$LOGS/$version-archive.txt"
    python3 "$here/../identity/digest.py" "$DATA/$version.pmtiles" \
      --json "$LOGS/$version-digest.json" --tiles "$DATA/$version.tiles"
    rm "$DATA/$version.pmtiles"
  done
  report "Compile, $first first" compile-old compile-new
  {
    echo '```'
    python3 "$here/../identity/digest.py" --compare "$LOGS/old-digest.json" "$LOGS/new-digest.json" \
      --tiles "$DATA/old.tiles" "$DATA/new.tiles" --limit 50 || true
    echo '```'
  } | tee "$LOGS/tile-identity.txt" | tee -a "$LOGS/report.md" "${GITHUB_STEP_SUMMARY:-/dev/null}"
}

case "${1:-}" in
  build-splitters) build_splitters ;;
  build-compilers) build_compilers ;;
  download) download ;;
  split-ab) split_ab ;;
  split) split_once ;;
  compile-ab) compile_ab ;;
  *) sed -n '2,21p' "$0" >&2; exit 2 ;;
esac
