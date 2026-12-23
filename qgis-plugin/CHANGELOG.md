# Changelog

All notable changes to the GeoPackage Toolkit QGIS plugin are documented in
this file. The plugin's releases are tagged `qgis-plugin-vX.Y.Z`, and its
version is independent of the crates' version. For the plugin's changes up
to 0.14.4, which were released with the crates, see the repository's
[`CHANGELOG.md`](../CHANGELOG.md).

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
`scripts/package_qgis_plugin.py` copies a release's section into the
`changelog` field of the zip's `metadata.txt`, which QGIS's plugin manager
shows.

## [Unreleased]

## [0.15.3] - 2026-12-23

This release is built with the library changes in the crates' 0.15.0.

### Fixed

- The data provider refuses to save a value that the column's declared type
  does not accept, such as text that is not a number in an `INTEGER` column,
  and reports the error. It stored the value, and each read of that feature
  then failed.

## [0.15.2] - 2026-12-23

### Changed

- The plugin's Python module is named `pygpkg`. It was `geopackage_rs`. The
  data provider is still `geopackage_rs`, so saved projects open as before.

### Fixed

- The plugin loads its own copy of the native module when the module is also
  installed in QGIS's Python. On Linux and macOS, an installed copy with a
  SQLite of its own could write to a file that QGIS was writing to.

## [0.15.1] - 2026-12-21

This release is built with the library changes in the crates' 0.14.5.

### Changed

- The native data provider reads a large layer on several threads when QGIS
  asks for only some of its fields, or for no geometry. It did so only for a
  read of every field.
- *Repair spatial indexes* reads less of each geometry when it builds an
  index. It can therefore index a geometry whose data is damaged after its
  first coordinate. *Validate GeoPackage* reports that geometry.
- Writing `DATETIME` values takes less work. The stored text is the same.

### Fixed

- The native data provider reads large attribute tables. A read of every row
  and field failed with an error on a table whose ids span more than about
  131,000.

## [0.15.0] - 2026-11-10

### Changed

- The plugin has its own releases, separate from the crates'. Its version
  continues from 0.14.4.
- The Processing provider's name gives the plugin's version, such as
  *GeoPackage Toolkit 0.15.0*.
- The menu entries, algorithm help, parameter labels and messages are
  rewritten for QGIS users. *Check coverage samples (Requirement 21)* is now
  *Find NaN and infinite values in coverages*; its identifier,
  `checkcoveragesamples`, is unchanged. *Add GeoPackage layer (geopackage
  crate)* is now *Add GeoPackage layer with this plugin*. The data
  provider's description is *GeoPackage (GeoPackage Toolkit)*. In the report
  of *Repair spatial indexes*, the `action` for a replaced trigger set is
  `rebuilt with 1.4 triggers`.
- The data provider says why it cannot open a source that names no layer:
  the file has no layers or tables, or it has more than one and the source
  must add `|layername=<name>`.

[Unreleased]: https://github.com/urschrei/geopackage/compare/qgis-plugin-v0.15.3...HEAD
[0.15.3]: https://github.com/urschrei/geopackage/compare/qgis-plugin-v0.15.2...qgis-plugin-v0.15.3
[0.15.2]: https://github.com/urschrei/geopackage/compare/qgis-plugin-v0.15.1...qgis-plugin-v0.15.2
[0.15.1]: https://github.com/urschrei/geopackage/compare/qgis-plugin-v0.15.0...qgis-plugin-v0.15.1
[0.15.0]: https://github.com/urschrei/geopackage/compare/v0.14.4...qgis-plugin-v0.15.0
