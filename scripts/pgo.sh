#!/usr/bin/env bash
# Builds the compiler binary with profile-guided optimization (PGO), on top
# of the dist profile (Cargo.toml: fat LTO, one codegen unit):
#
#   scripts/pgo.sh TRAIN.osm.pbf...
#
# 1. builds an instrumented binary (-Cprofile-generate),
# 2. compiles each training extract with it, which writes the profiles,
# 3. merges them with llvm-profdata, from rustup's llvm-tools component
#    (added if missing), whose LLVM matches rustc's,
# 4. builds the dist binary again with -Cprofile-use.
#
# The binary lands where `cargo build --profile dist --target <TARGET>` puts
# it: target/<TARGET>/dist/osm-tile-compiler. The release trains on Berlin
# and Małopolskie (Geofabrik's extracts, kept as release assets: RELEASING.md,
# "PGO training data"): a city, and a region of mountains, forests,
# villages and one large city. Code the training compiles never reach is
# optimized for size, so the extracts should run the stages real compiles
# do; that the profile carries over to other areas was checked on Poland
# and Germany in 16 shards, which no training compile reads.
#
# Environment:
#   TARGET       target triple [default: the host's]
#   PGO_DIR      work directory: the instrumented build, the profiles and
#                the training archives [default: target/pgo]
#   PGO_SOURCES  supplemental datasets directory for the training compiles,
#                downloaded into it when missing (compile --fetch); unset,
#                they compile with --omit-sources all
#   PGO_THREADS  worker threads per training compile [default: all cores]
set -euo pipefail

if [ $# -eq 0 ]; then
  echo "usage: scripts/pgo.sh TRAIN.osm.pbf..." >&2
  exit 2
fi

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

# rustc on Windows reads C:/... paths, not Git Bash's /c/...
native() {
  if command -v cygpath > /dev/null; then cygpath -m "$1"; else printf '%s\n' "$1"; fi
}

host=$(rustc -vV | sed -n 's/^host: //p')
target=${TARGET:-$host}
work=$(native "$(mkdir -p "${PGO_DIR:-target/pgo}" && cd "${PGO_DIR:-target/pgo}" && pwd)")
profiles=$work/profiles
rm -rf "$profiles" "$work/train"
mkdir -p "$profiles" "$work/train"

exe=
case "$target" in *windows*) exe=.exe ;; esac

sysroot=$(rustc --print sysroot)
command -v cygpath > /dev/null && sysroot=$(cygpath -u "$sysroot")
profdata="$sysroot/lib/rustlib/$host/bin/llvm-profdata$exe"
if [ ! -x "$profdata" ]; then
  rustup component add llvm-tools
fi

# --target keeps RUSTFLAGS off the build scripts and proc macros, which
# would otherwise write profiles of their own while the build runs.
echo "== instrumented build ($target)" >&2
RUSTFLAGS="${RUSTFLAGS:-} -Cprofile-generate=$profiles" CARGO_TARGET_DIR="$work/target" \
  cargo build --profile dist --locked --target "$target" -p osm-tile-compiler
instrumented="$work/target/$target/dist/osm-tile-compiler$exe"

sources=(--omit-sources all)
if [ -n "${PGO_SOURCES:-}" ]; then
  mkdir -p "$PGO_SOURCES"
  sources=(--sources "$PGO_SOURCES" --fetch)
fi
threads=()
[ -n "${PGO_THREADS:-}" ] && threads=(--threads "$PGO_THREADS")

for pbf in "$@"; do
  name=$(basename "$pbf" .osm.pbf)
  echo "== training: $name" >&2
  start=$(date +%s)
  LLVM_PROFILE_FILE="$profiles/%m_%p.profraw" "$instrumented" compile "$pbf" \
    --output "$work/train/$name.pmtiles" "${sources[@]}" "${threads[@]}" > /dev/null
  echo "   $(($(date +%s) - start)) s" >&2
  rm -f "$work/train/$name.pmtiles"
done

"$profdata" merge -o "$work/merged.profdata" "$profiles"
echo "== optimized build ($target)" >&2
RUSTFLAGS="${RUSTFLAGS:-} -Cprofile-use=$work/merged.profdata" \
  cargo build --profile dist --locked --target "$target" -p osm-tile-compiler
echo "target/$target/dist/osm-tile-compiler$exe"
