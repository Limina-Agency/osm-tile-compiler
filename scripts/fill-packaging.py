#!/usr/bin/env python3
"""Fills the packaging templates in packaging/ for a release.

    scripts/fill-packaging.py VERSION [--checksums DIR] [--date YYYY-MM-DD] [--out DIR]

VERSION is the release's version, with or without the leading `v`. The
SHA-256 of each release archive is read from the `<archive>.sha256` files the
release workflow attaches: from DIR when --checksums is given (for example
after `gh release download vVERSION --pattern '*.sha256' --dir DIR`),
otherwise downloaded from the GitHub release. The filled Homebrew formula
and winget manifests are written under --out [default:
target/packaging/VERSION], laid out as a tap and winget-pkgs expect them:

    homebrew/Formula/osm-tile-compiler.rb
    winget/manifests/l/LiminaAgency/OsmTileCompiler/VERSION/*.yaml

Standard library only.
"""

import argparse
import datetime
import pathlib
import re
import sys
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
TEMPLATES = ROOT / "packaging"
RELEASES = "https://github.com/Limina-Agency/osm-tile-compiler/releases/download"
# The release workflow's targets, and each one's archive extension.
TARGETS = {
    "x86_64-unknown-linux-gnu": "tar.gz",
    "aarch64-unknown-linux-gnu": "tar.gz",
    "aarch64-apple-darwin": "tar.gz",
    "x86_64-apple-darwin": "tar.gz",
    "x86_64-pc-windows-msvc": "zip",
}
WINGET_ID = "LiminaAgency.OsmTileCompiler"


def archive_name(version: str, target: str) -> str:
    return f"osm-tile-compiler-{version}-{target}.{TARGETS[target]}"


def read_checksum(text: str, name: str) -> str:
    """The hash in a `sha256sum` or `shasum -a 256` line for `name`."""
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].lstrip("*") == name:
            digest = parts[0].lower()
            if re.fullmatch(r"[0-9a-f]{64}", digest):
                return digest
    raise ValueError(f"no SHA-256 for {name} in {text!r}")


def checksums(version: str, directory: pathlib.Path | None) -> dict[str, str]:
    found = {}
    for target in TARGETS:
        name = archive_name(version, target)
        if directory is not None:
            text = (directory / f"{name}.sha256").read_text()
        else:
            url = f"{RELEASES}/v{version}/{name}.sha256"
            with urllib.request.urlopen(url, timeout=60) as response:
                text = response.read().decode()
        found[target] = read_checksum(text, name)
    return found


def fill(template: str, values: dict[str, str]) -> str:
    for key, value in values.items():
        template = template.replace(f"@{key}@", value)
    left = re.findall(r"@[A-Z0-9_]+@", template)
    if left:
        raise ValueError(f"unfilled placeholders: {sorted(set(left))}")
    return template


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("version")
    parser.add_argument("--checksums", type=pathlib.Path)
    parser.add_argument("--date", default=datetime.date.today().isoformat())
    parser.add_argument("--out", type=pathlib.Path)
    args = parser.parse_args()

    version = args.version.removeprefix("v")
    if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version):
        parser.error(f"not a version: {args.version}")
    datetime.date.fromisoformat(args.date)
    out = args.out or ROOT / "target" / "packaging" / version

    values = {"VERSION": version, "RELEASE_DATE": args.date}
    for target, digest in checksums(version, args.checksums).items():
        values["SHA256_" + target.upper().replace("-", "_")] = digest

    written = []
    formula = out / "homebrew" / "Formula" / "osm-tile-compiler.rb"
    formula.parent.mkdir(parents=True, exist_ok=True)
    formula.write_text(fill((TEMPLATES / "homebrew" / "osm-tile-compiler.rb").read_text(), values))
    written.append(formula)

    publisher, package = WINGET_ID.split(".", 1)
    manifests = out / "winget" / "manifests" / publisher[0].lower() / publisher / package / version
    manifests.mkdir(parents=True, exist_ok=True)
    for template in sorted((TEMPLATES / "winget").glob(f"{WINGET_ID}*.yaml")):
        target = manifests / template.name
        target.write_text(fill(template.read_text(), values))
        written.append(target)

    for path in written:
        print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
