# Releasing

1. Run `scripts/check.sh` and the Planetiler comparison in
   `benchmarks/compiler-parity/` on a quiet machine against the previous release.
2. Bump the workspace version and write the release's `CHANGELOG.md`
   section. Pull requests do not edit `CHANGELOG.md`; the section is
   drafted from the commits since the previous tag with
   [git-cliff](https://git-cliff.org) and `cliff.toml`:

   ```sh
   git cliff --unreleased --tag v<version> --prepend CHANGELOG.md
   ```

   Then edit the draft into the changelog's usual prose: what changed for
   users, measurements, and what code that uses the library needs to change.
   Commit it with the version bump.
3. Tag `v<version>` and push the tag. The release workflow refuses a tag that does
   not match the crate version, runs the CI checks, then builds the compiler
   binary for Linux (x86_64 and arm64), macOS (arm64 and x86_64) and Windows
   (x86_64) and attaches the archives and their SHA-256 checksums to the
   GitHub release. The binaries are built with the `dist` profile (fat
   LTO) and profile-guided optimization: `scripts/pgo.sh` compiles Berlin
   and Małopolskie (see "PGO training data" below) with the supplemental
   datasets, using an instrumented build, then builds again with the
   profiles; this adds about 10 minutes to each build. It signs the macOS
   and Windows binaries first when the signing secrets below are set, and
   also attaches the Python bindings' abi3 wheels for the same five targets
   (manylinux_2_28 on Linux, built with the `dist` profile but without PGO)
   and their source distribution, each with its SHA-256. When the
   repository variable `PYPI_PUBLISH` is `true`, its `pypi` job then
   publishes the wheels and the sdist to PyPI (see "PyPI" below).
4. Publish `osm-tile-compiler` to crates.io. Its `osm-pbf-ingest` dependency
   must be a crates.io release by then: drop any `[patch.crates-io]` entry
   in the workspace `Cargo.toml` that points at a git branch.
5. Fill the Homebrew formula and winget manifests in `packaging/` for the
   release, from the checksums it attached:

   ```sh
   scripts/fill-packaging.py <version>
   # or offline: gh release download v<version> --pattern '*.sha256' --dir sums
   #             scripts/fill-packaging.py <version> --checksums sums
   ```

   It writes `target/packaging/<version>/homebrew/Formula/osm-tile-compiler.rb`,
   for the tap, and `target/packaging/<version>/winget/manifests/...`, laid
   out for a pull request to `microsoft/winget-pkgs`.

## Signing secrets

Each signing step runs only when its secrets are set in the repository (or
the `release` environment's) Actions secrets; without them the binaries are
released unsigned, as before.

macOS (Developer ID signature with the hardened runtime, then notarization
with `notarytool`; a bare binary cannot be stapled, so Gatekeeper checks the
ticket online on first run):

| Secret | What it holds |
|---|---|
| `APPLE_CERTIFICATE_P12` | The Developer ID Application certificate and its private key, exported as `.p12` and base64-encoded |
| `APPLE_CERTIFICATE_PASSWORD` | The `.p12` file's password |
| `APPLE_SIGNING_IDENTITY` | The identity to sign with, such as `Developer ID Application: Example Ltd (TEAMID1234)` |
| `APPLE_NOTARY_APPLE_ID` | The Apple ID that submits for notarization |
| `APPLE_NOTARY_PASSWORD` | An app-specific password for that Apple ID |
| `APPLE_TEAM_ID` | The developer team's ID |

The macOS steps run when `APPLE_CERTIFICATE_P12` and `APPLE_NOTARY_APPLE_ID`
are set.

Windows (Authenticode with `signtool`, SHA-256 and an RFC 3161 timestamp):

| Secret | What it holds |
|---|---|
| `WINDOWS_CERTIFICATE_PFX` | The code-signing certificate and its private key as `.pfx`, base64-encoded |
| `WINDOWS_CERTIFICATE_PASSWORD` | The `.pfx` file's password |

The timestamp server is `http://timestamp.digicert.com` unless the
repository variable `WINDOWS_TIMESTAMP_URL` names another. A certificate
whose key lives in a hardware token or a cloud HSM cannot be exported as a
`.pfx`; that needs the provider's signing tool in place of this step.

Each archive carries `THIRD-PARTY-LICENSES`, the licenses of the crates
the binary includes, which the release workflow writes with cargo-about from
`about.toml` and `about.hbs`. A dependency under a license `about.toml` does
not accept fails the release build; check before tagging with
`cargo about generate --locked -m osm-tile-compiler/Cargo.toml about.hbs`.

## PGO training data

The binaries train on Geofabrik's Berlin and Małopolskie extracts of
2026-11-18, kept as the assets `berlin.osm.pbf` and `malopolskie.osm.pbf` of
this repository's `pgo-training-data-2026-11-18` release, a prerelease that
is never marked latest. Its tag does not start with `v`, so it starts no
release build. The release workflow downloads them with `gh release
download` and checks their SHA-256 against the values in `release.yml`.
They are not downloaded from Geofabrik, which refused GitHub runners'
connections on 2026-12-12, and a fixed copy trains every release on the
same data.

To train on newer extracts, download them, publish them under a new tag and
point `PGO_TRAIN_RELEASE` and the checksums in `release.yml` at them:

```sh
date=YYYY-MM-DD
curl -fLo berlin.osm.pbf https://download.geofabrik.de/europe/germany/berlin-latest.osm.pbf
curl -fLo malopolskie.osm.pbf https://download.geofabrik.de/europe/poland/malopolskie-latest.osm.pbf
gh release create "pgo-training-data-$date" --prerelease --latest=false \
  --title "PGO training data ($date)" \
  --notes "Geofabrik's Berlin and Małopolskie extracts of $date, which scripts/pgo.sh trains release builds on. © OpenStreetMap contributors, ODbL 1.0." \
  berlin.osm.pbf malopolskie.osm.pbf
sha256sum berlin.osm.pbf malopolskie.osm.pbf
```

## PyPI

The Python package `osm-tile-compiler` is published with PyPI's trusted
publishing, so no API token is stored. Once, before the first release that
goes to PyPI:

1. On PyPI, add a trusted publisher (a "pending publisher" while the project
   does not exist yet) for the project `osm-tile-compiler`: owner
   `Limina-Agency`, repository `osm-tile-compiler`, workflow `release.yml`,
   environment `pypi`.
2. In the repository's settings, create the `pypi` environment (requiring a
   reviewer there makes each upload wait for a click), and set the
   repository variable `PYPI_PUBLISH` to `true`.

Without the variable the `pypi` job is skipped and the wheels and sdist are
only attached to the GitHub release. PyPI refuses a version it already has,
so a release that failed after its upload is fixed with a new version, not
by re-running the job. Check the package before tagging with
`scripts/check-python.sh` (wheel and tests) and
`cd osm-tile-compiler-python && maturin sdist` (the sdist builds from the
workspace).

The wheels and the sdist carry `LICENSE`, `NOTICE` and, in `licenses/`, the
licenses of the derived code, the OSM Bright style and the crates the
extension includes, which the workflow gathers before building
(`cargo about generate --locked -m osm-tile-compiler-python/Cargo.toml about.hbs`).
