#!/usr/bin/env bash
# Reports, in Markdown on stdout, how the library's public API changed since
# a base revision and which version bump semver asks for. CI writes it into
# the job summary of every pull request.
#
#   scripts/semver-report.sh [BASE_REV]     # default: origin/main
#
# Exits 0 when the change needs no more than the version in Cargo.toml
# allows, 1 when it needs a larger bump (an API break: before 1.0, a new
# minor version), and 2 when the check itself fails. Needs cargo-semver-checks
# (`cargo install cargo-semver-checks --locked`).
set -uo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
export RUSTC_WRAPPER=

base=${1:-origin/main}
log=$(mktemp)
trap 'rm -f "$log"' EXIT

# cargo-semver-checks builds each side in a scratch project of its own under
# target/semver-checks, which the workspace's [patch] section does not reach:
# a crate built against an unreleased dependency's git branch would build
# against its last release there instead. Cargo also takes patches from the
# config files of the directory cargo runs in and those above it, so the
# workspace's patches are written to a config file there and the check runs
# from that directory. The base revision's patches go in too, under this
# revision's, so that a baseline built against a git branch that has since
# been released still builds: cargo applies each patch only where the
# version requirement matches.
patched=target/semver-checks
mkdir -p "$patched/.cargo"
base_manifest="$patched/base-Cargo.toml"
git show "$base:Cargo.toml" > "$base_manifest" 2>/dev/null || : > "$base_manifest"
python3 - Cargo.toml "$base_manifest" > "$patched/.cargo/config.toml" <<'PY'
import json, os, sys, tomllib

patch = {}
for path in reversed(sys.argv[1:]):
    with open(path, "rb") as manifest:
        for registry, crates in tomllib.load(manifest).get("patch", {}).items():
            patch.setdefault(registry, {}).update(crates)
root = os.path.dirname(os.path.abspath(sys.argv[1]))
for registry, crates in patch.items():
    print(f"[patch.{json.dumps(registry)}]")
    for name, spec in crates.items():
        if "path" in spec:
            spec = {**spec, "path": os.path.join(root, spec["path"])}
        fields = ", ".join(f"{key} = {json.dumps(value)}" for key, value in spec.items())
        print(f"{json.dumps(name)} = {{ {fields} }}")
PY

(cd "$patched" && cargo semver-checks check-release --manifest-path ../../Cargo.toml \
  --package osm-tile-compiler --baseline-rev "$base" --color never) > "$log" 2>&1
status=$?

summary=$(sed -n 's/^ *Summary //p' "$log" | tail -n 1)

echo "## Public API against \`$base\`"
echo
if [[ $status -eq 0 ]]; then
  echo "${summary:-No semver update required.}"
  result=0
elif grep -q '^--- failure' "$log"; then
  echo "**${summary:-The change breaks the public API.}**"
  echo
  echo "Before 1.0 a break needs a new minor version. Mark the commit as"
  echo "breaking (\`feat!:\`, \`fix!:\`) so the release notes say what changed."
  echo
  echo "| Check | What changed |"
  echo "|---|---|"
  sed -n 's/^--- failure \([^:]*\): \(.*\) ---$/| `\1` | \2 |/p' "$log"
  result=1
else
  echo "**cargo-semver-checks failed** (exit $status)."
  result=2
fi
echo
echo "<details><summary>cargo-semver-checks output</summary>"
echo
echo '```'
cat "$log"
echo '```'
echo
echo "</details>"
exit "$result"
