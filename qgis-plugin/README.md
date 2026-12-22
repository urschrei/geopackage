# GeoPackage Toolkit for QGIS

A QGIS plugin built on the `geopackage` crate, through the
[`pygpkg`](../geopackage-py) bindings. It adds a vector data
provider, `geopackage_rs`, which reads and edits GeoPackage layers through
the crate instead of GDAL. It also adds Processing algorithms that validate
and repair files, and that read tiled gridded coverages.

It's experimental, as the crate is. Work on copies.

The user documentation is in the book:

- [How to install the QGIS plugin and add a layer through it](https://urschrei.github.io/geopackage/how-to/qgis-plugin.html)
- [QGIS plugin reference](https://urschrei.github.io/geopackage/qgis-plugin-reference.html):
  every algorithm's parameters and outputs, and how the provider serves
  QGIS's requests.

## Layout

| Path | Contents |
|---|---|
| `gpkg_toolkit/plugin.py` | Entry point: registers the provider, the Processing provider and the menu |
| `gpkg_toolkit/algorithms/` | The Processing algorithms |
| `gpkg_toolkit/data_provider.py` | The Python implementation of the `geopackage_rs` provider |
| `gpkg_toolkit/native.py` | Loads the `pygpkg` module from `ext-libs/<platform>/` |
| `gpkg_toolkit/native_provider.py` | Loads the native provider from `ext-libs/<platform>/qgis-<version>/` |
| `gpkg_toolkit/compat.py` | The enums that moved between QGIS 3 and 4 |
| `tests/` | Headless tests, run in CI under Ubuntu's QGIS 3.34 and conda-forge's QGIS 4.2 |

`ext-libs/` holds compiled parts, and the source tree has none. A release
zip has them for every platform, and `scripts/dev_qgis_plugin.py` builds
them for one.

## Speed

On 200,000 points the native provider reads in a half to a third
of OGR's time. The Python provider takes 3 to 4 times OGR's time for a full
scan, and about 3 times for a bounding-box read of 2,000 features. That cost
is building each `QgsFeature` in Python, not the crate: streaming the same
rows through the bindings alone takes about a quarter of the provider's time
(363 ms of 1,416 ms).

## Release

The plugin has its own releases, separate from the crates'. Its version is
`version=` in `gpkg_toolkit/metadata.txt`, its changes are in
[`CHANGELOG.md`](CHANGELOG.md), and its releases are tagged
`qgis-plugin-vX.Y.Z`. A plugin release is built from the tagged commit, so
it can include library changes that are not yet on crates.io.

1. Set `version=` in `metadata.txt`, and rename the changelog's
   `[Unreleased]` section to the version, with the date and a compare link.
2. Push the commit, then tag it `qgis-plugin-vX.Y.Z` and push the tag.
3. Publish a GitHub release for the tag, with `--latest=false`, so that the
   crates' newest release stays the repository's latest.

`.github/workflows/qgis-plugin.yml` then builds the module and the native
provider for each platform, packages them with
`scripts/package_qgis_plugin.py`, and attaches the zip and the wheels to the
release. The script refuses a tag that does not match `metadata.txt`, or a
version with no changelog section, and copies that section into the zip's
`metadata.txt`, where QGIS's plugin manager shows it. Then
`.github/workflows/book.yml` rebuilds the book's site, with the plugin
repository QGIS reads, `qgis/plugins.xml`, which `scripts/plugins_xml.py`
writes from the newest release that has a plugin zip. A crate release
(`vX.Y.Z`) does not build the plugin.

## Develop

```sh
# A Python that sees QGIS's bindings, with the native module built into it.
# The module links QGIS's SQLite (on macOS, with the settings that
# scripts/host_sqlite.py prints; on Windows, add `--features bundled`, and
# omit `--auditwheel skip`).
# `--python` names the Python that has QGIS's bindings.
uv venv --system-site-packages --python /usr/bin/python3
uv pip install maturin pytest
uv run --no-project maturin develop --uv -m geopackage-py/Cargo.toml --no-default-features

# Headless tests: every algorithm, through Processing, including a GDAL read
# of what the export wrote.
QT_QPA_PLATFORM=offscreen uv run --no-project python -m pytest qgis-plugin/tests

# A plugin zip for this platform.
uv run --no-project maturin build --release -m geopackage-py/Cargo.toml \
    --no-default-features --auditwheel skip -o dist
uv run --no-project scripts/package_qgis_plugin.py dist/*.whl
```

With pip in place of uv, make and activate the environment with
`python3 -m venv --system-site-packages .venv`, install with `pip install
maturin pytest`, and run each command without `uv run --no-project` and
`--uv`.

**One SQLite.** On Linux and macOS, the module and the native provider link
the SQLite that QGIS has loaded, which GDAL and QGIS's Python share. Two
copies of SQLite in one process do not see each other's locks: a copy of
their own would let the plugin write to a file while QGIS was writing to it.
`tests/test_one_sqlite.py` checks that a lock held through QGIS's SQLite
stops the plugin's writes. Windows keeps a lock for each file handle, so
there both keep their own SQLite.

To run it in the desktop app, symlink `qgis-plugin/gpkg_toolkit` into your
profile's `python/plugins` directory. With the `maturin develop` module
importable from QGIS's Python, `ext-libs/` isn't needed. Where it isn't, as
in QGIS.app on macOS, `scripts/dev_qgis_plugin.py` builds the module, and
the native provider for QGIS 4, into `ext-libs/`. Restart QGIS after each
build. `geopackage-qgis/README.md` has the steps.

## Next

- Schema edits in the provider (adding, deleting and renaming fields), once
  the crate has them.
- Coverage writing from a raster layer, once the crate has a TIFF encoder path
  exposed for float coverages.
- Native provider builds for each new QGIS minor version (see
  `geopackage-qgis/README.md`).
