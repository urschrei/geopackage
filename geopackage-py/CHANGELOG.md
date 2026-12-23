# Changelog

All notable changes to the Python package are documented in this file. Its
releases are tagged `python-vX.Y.Z`, and its version is independent of the
crates' version.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.15.1] - 2026-12-23

### Fixed

- `Layer.insert` and `update_attributes` raise `GeoPackageError` for a value
  that the column's declared type does not accept, such as `"x"` or `1.5` in an
  `INTEGER` column. They stored it, and each read of that row then failed.

## [0.15.0] - 2026-12-23

The first release on PyPI, as `pygpkg`. Before it, the module was built only
for the QGIS plugin, as `geopackage_rs`.

### Added

- `Layer.read_arrow` reads a layer as an Arrow stream, and
  `GeoPackage.write_arrow` and `Layer.write_arrow` write Arrow data, for
  GeoPandas, PyArrow and other libraries with the Arrow PyCapsule interface.
- The type stubs have docstrings, which editors show. The book has a Python
  guide and a reference.
- `Layer.insert`, `update_attributes`, `update_geometry` and query parameters
  accept NumPy scalars, and `pandas.NA` and `NaT` as `NULL`.
- `Layer.insert` and `Layer.update_geometry` accept extended WKB, which
  Shapely writes by default for 3D geometries.

### Changed

- `Layer.insert` writes all of its rows in one transaction, and builds the
  spatial index of a large insert in bulk. It committed every 10,000 rows, and
  updated the index for each row. Give `batch` to commit every `batch` rows.
- The iterable given to `Layer.insert` must not use the same `GeoPackage`
  object, which raises `GeoPackageError`.
- `DATETIME` text in the common ISO 8601 forms, such as GDAL and GeoPandas
  write, is read by default. It required `lenient=True`.

### Fixed

- A large `Layer.insert` whose rows come from a layer of the same file no
  longer stalls: it waited for the lock timeout each time SQLite's page cache
  was full.
- `GeoPackage.is_open` releases the GIL while it waits for another thread's
  call. The two threads could wait for each other.
- `Layer.features` raises `GeoPackageError` if its reader thread stops before
  the last row. The iteration ended without an error, as if the layer had no
  more rows.

[Unreleased]: https://github.com/urschrei/geopackage/compare/python-v0.15.1...HEAD
[0.15.1]: https://github.com/urschrei/geopackage/compare/python-v0.15.0...python-v0.15.1
[0.15.0]: https://github.com/urschrei/geopackage/releases/tag/python-v0.15.0
