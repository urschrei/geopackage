# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
While the version is below 1.0 the API may change in any release.

## [Unreleased]

### Added

- `geopackage_core::rtree` has the code that builds an RTree index from a set of
  envelopes, for use without SQLite: `pack_into` passes the rows of the three
  shadow tables to a `NodeSink`, and `node_bounds` and `entry_covers` read an
  index back. It was private to `geopackage`.

## [0.15.0] - 2026-12-23

### Changed

- **Breaking:** `rusqlite` is updated from 0.40 to 0.43. Its types are in the
  public API, in `GeoPackage::connection`, `GeoPackage::from_connection` and
  `Error::Sqlite` among others, so code that uses them requires `rusqlite`
  0.43 too.
- The `bundled` feature compiles SQLite 3.54.1. It compiled 3.53.2.
- `jiff` is updated to 1.0 and `sysinfo` to 0.40.
- The bulk index build stores the nearest 32-bit float on the outer side of
  each bound, as SQLite's RTree module does from 3.54.1. It used the rounding
  of earlier versions, which can be one step further out. Queries return the
  same rows, and `Layer::audit_spatial_index` accepts both.
- **Breaking:** `Error` has a new variant, `ColumnTypeViolation`.

### Added

- `Layer::write_all_wkb` writes rows whose geometry is ISO WKB, with the
  batching and the bulk index build of `Layer::write_all`.

### Fixed

- `Layer::arrow_schema` and the Arrow reads describe an SRS that is not an
  EPSG one with the WKT in the file. They gave its `srs_id` as an EPSG code,
  such as `EPSG:100000`, which readers cannot resolve. An EPSG SRS stored
  under another `srs_id` is identified by its EPSG code.
- Every write rejects a value that a read of its column could not return, with
  `Error::ColumnTypeViolation`: text that is not a number in an `INTEGER`
  column, or a number in a `DATE` column, for example. SQLite stored it, and
  each read of that row then failed. A value that SQLite converts to the
  declared type, such as the text `12` in an `INTEGER` column, is still
  accepted, and the layer's `ConversionOptions` apply as they do to a read. In
  the C API the status is `GPKG_STATUS_INVALID_ARGUMENT`.
- Displaying a `DateTime` whose `offset_minutes` is `i16::MIN` no longer
  overflows. In a build with overflow checks it panicked, which aborts a C
  caller.

## [0.14.5] - 2026-12-21

### Changed

- The QGIS plugin has its own releases, tagged `qgis-plugin-vX.Y.Z`, and its
  own changelog, [`qgis-plugin/CHANGELOG.md`](qgis-plugin/CHANGELOG.md). A
  crate release no longer includes a plugin zip, and a plugin release no
  longer needs a crate release. This file records the plugin's changes up
  to 0.14.4.
- Writing a `DATETIME` takes less work. A value already in UTC is formatted
  without a conversion through the epoch, and the writer's range check no
  longer formats the value. The stored text is the same.
- A spatial index build and `ST_IsEmpty` read a geometry's body as far as its
  first finite coordinate, and no longer to its end. An index build still reads
  the whole body of a geometry with no envelope in its header. A geometry with
  a header envelope and a fault after that coordinate is therefore indexed,
  where the build failed before. `GeoPackage::validate` and `gpkg validate`
  read every body in full, and report it. The same applies to a write that
  fires the index's triggers.
- `Layer::read_arrow` uses threads on a layer from `Layer::with_columns` or
  `Layer::without_geometry`, on the same conditions as a read of every column.

### Fixed

- `Layer::read_arrow` inside an open transaction reads that transaction's
  data. It used threads there, and their connections saw neither the
  transaction's uncommitted changes nor its snapshot. It now reads on one
  thread while a transaction is open.
- `Layer::read_arrow` reads an attributes table on threads. Each worker opened
  the table as a feature layer, so the read failed with
  `Error::WrongDataType` wherever it used threads.
- `Layer::cursor_in` selects no feature for a box with a NaN edge, as
  `Layer::features_in` does. On a layer with no usable spatial index the
  cursor returned an error.
- `GeoPackage::create_tile_pyramid` accepts every valid pyramid whose grid
  doubles at each zoom level. It returned `Error::ZoomOtherNotEnabled` for
  some with inexact pixel sizes, such as a web mercator pyramid to zoom 19
  with sizes written to nine decimals, and with
  `TilePyramidBuilder::allow_zoom_other` it registered `gpkg_zoom_other` for
  them. `is_power_of_two_ladder` now allows twice the tolerance of
  Requirement 45, because each of the two levels it compares can differ by
  that tolerance.

## [0.14.4] - 2026-11-10

This release changes the QGIS plugin and its plugin repository. The crates'
code is the same as in 0.14.3.

### Changed

- The QGIS plugin's *Plugins → GeoPackage Toolkit* menu lists every
  Processing algorithm, in the toolbox's groups. It listed only the four in
  *Inspect and repair*, so the coverage algorithms and *Export layer to
  GeoPackage* were only in the toolbox. When the `geopackage_rs` module
  does not load, the menu has no entries: no algorithm is registered then.

### Fixed

- The QGIS plugin repository gave the plugin's `file_name` as the release
  asset's name, `gpkg_toolkit-0.14.3.zip`. QGIS takes a plugin's id from
  that name, up to its first dot, so it read the id as `gpkg_toolkit-0`. An
  install from the repository then failed with "Could not store plugin to
  the plugin directory", and an installed plugin was shown as available
  only locally. `file_name` is now `gpkg_toolkit.<version>.zip`, as
  plugins.qgis.org names it.

## [0.14.3] - 2026-11-09

This release publishes the QGIS plugin through a plugin repository and
documents it in the book. The crates' code is the same as in 0.14.2.

### Added

- `scripts/qgis_versions.py` reports QGIS 4 minor versions that the native
  provider has no build for, with the matrix entries each needs: the release
  tag, and the name and SHA-256 of OSGeo4W's `qgis-devel` archive. A monthly
  workflow, `qgis-versions.yml`, runs it and opens an issue for each.
- A QGIS plugin repository, `https://urschrei.github.io/geopackage/qgis/plugins.xml`,
  from which QGIS installs and updates the GeoPackage Toolkit plugin. The
  book's site serves it, and `scripts/plugins_xml.py` writes it from the
  newest release's plugin zip after each release.
- The book has a guide to installing the QGIS plugin and adding a layer
  through it, and a reference page for its algorithms and data provider.
- The plugin has a `LICENSE` file, with both licence texts beside it in the
  release zip, and an icon. Its `about` text names the compiled parts it
  holds and the platforms they are built for.

## [0.14.2] - 2026-11-09

This release changes the QGIS plugin's native provider and its release
builds. The crates' code is the same as in 0.14.1.

### Added

- The QGIS plugin ships the native provider for QGIS 4.0 on Windows. The
  Windows builds for QGIS 4.0 and 4.2 link the `qgis_core.lib` of OSGeo4W's
  `qgis-devel` package for the same release.

### Changed

- The QGIS native provider keeps reader threads for each layer. Each holds a
  read-only connection and the layer resolved on it, so a read no longer
  starts a thread or resolves the layer again, which the crate's `handles`
  benchmark puts at 37 to 51 µs, more than a small read itself.

## [0.14.1] - 2026-11-09

This release changes the QGIS plugin and the scripts that build it. The
crates' code is the same as in 0.14.0.

### Added

- `scripts/dev_qgis_plugin.py` builds `geopackage_rs` and the native provider
  into the repository's copy of the QGIS plugin, for a QGIS profile that
  links to it. The plugin's startup message names the provider library it
  loaded and the revision the script built each part from.

### Fixed

- On Linux and macOS, the QGIS plugin's module and native provider link the
  SQLite that QGIS has loaded, instead of a copy of their own. Two copies in
  one process do not see each other's locks, and closing a file in one
  releases the locks that the other holds on it. So the plugin could write to
  a file while QGIS, through GDAL, was writing to it. `scripts/host_sqlite.py`
  gives the settings for these builds and checks the result. The plugin's
  Linux module now needs glibc 2.28, as the native provider does.
- The QGIS plugin's version follows the workspace's: the 0.14.0 release
  attached its plugin as `gpkg_toolkit-0.13.0.zip`.
  `scripts/package_qgis_plugin.py` now refuses a plugin version that differs
  from the workspace's.

## [0.14.0] - 2026-11-09

### Added

- `curve::to_iso_wkb` returns a WKB body with every type code in ISO form, at
  every nesting depth: a code that gives Z or M by a high-bit flag becomes
  the ISO code for the same type and dimensions. Coordinates and byte order
  are copied unchanged.
- `Layer::repair_wkb_type_codes` rewrites each geometry whose type codes use
  the high-bit flags with ISO codes, keeping its coordinates and SRS id and
  adding a header envelope, in one transaction. It returns how many it
  rewrote, writes nothing when there is nothing to rewrite, and leaves a
  geometry it cannot read alone. The `NonIsoWkbTypeCode` finding now names
  it as the repair.
- `Layer::repair_datetimes` rewrites `DATETIME` text that only the lenient
  parser reads, such as `2017-08-01T00:00:00.0Z`, in the GeoPackage form
  `YYYY-MM-DDTHH:MM:SS.SSSZ`, when nothing is lost: a numeric UTC offset
  becomes `Z` for the same instant, and a value with a sub-millisecond part
  is left alone. `validate` reports such text as the new
  `NonStandardDateTime` warning, per table, naming that repair.
- `gpkg repair` also runs both repairs: on every feature layer and, for
  `DATETIME` text, on every attribute table, or on one named table. It
  reports how many values each rewrote.
- `geopackage-py`, Python bindings built with PyO3 as abi3 wheels for CPython
  3.9 and later, with SQLite vendored. They cover open and create, layer
  schemas, streaming feature reads by bounding box, `WHERE` clause and column
  projection (one reader thread and connection per read), batched inserts,
  updates and deletes with ISO WKB geometry, `validate`, spatial index audit
  and repair, the extension catalogue, SRS rows, and tiled gridded coverages
  with value lookups, per-tile statistics and the Requirement 21 check. The
  tests are pytest, run in CI on three OSes.
- `qgis-plugin/gpkg_toolkit`, a QGIS Processing plugin over `geopackage-py`
  with seven algorithms: validate, repair spatial indexes, list extensions,
  sample a coverage at points, coverage tile statistics, the Requirement 21
  check, and layer export. It supports QGIS 3.28 to 4.x. Its tests run
  headless in CI. `scripts/package_qgis_plugin.py` and the `qgis-plugin`
  workflow build one zip with the native module for each platform.
- The QGIS plugin registers a vector data provider, `geopackage_rs`, that
  reads and edits GeoPackage layers through `geopackage-py` in place of OGR,
  with OGR's URI form. Bounding-box requests use the RTree, subset strings
  are SQLite `WHERE` clauses, attribute subsets and no-geometry requests are
  column projections, and edit sessions add, delete and change features.
  Field changes are not offered, since the crate has no schema changes. Its
  tests compare it feature by feature with OGR on GDAL-written fixtures,
  commit an edit session and check the result with the crate and with OGR,
  render a map on worker threads, and save and reopen a project with a
  relative path.
- `geopackage-qgis`, a native build of that provider for QGIS 4: Rust over
  the crate's Arrow reads, behind a C++ shim that subclasses QGIS's provider
  classes through `cxx`. On 200,000 points it reads in a half to a third of
  OGR's time, where the Python provider takes three to four times OGR's. It
  edits as the Python provider does, each edit call in one transaction. The
  plugin loads it, under the same `geopackage_rs` key, when it ships a build
  for the running QGIS minor version, and otherwise falls back to the
  Python provider. On Linux and macOS a build needs QGIS's and Qt's headers
  only, taking their symbols from the QGIS it loads into, so it serves any
  patch release of its QGIS minor version. `scripts/qgis_headers.py` makes
  those headers from QGIS's source, for a QGIS without them, such as the
  macOS app. The provider tests run against both providers, the native one
  in a new CI job on Linux, macOS and Windows with QGIS 4.2 from
  conda-forge. The plugin zip carries native builds for QGIS 4.0 and 4.2 on
  Linux (x86_64 and aarch64, glibc 2.28 or later), macOS (universal2) and
  Windows (4.2 only).

- `geopackage_core::triggers::missing_triggers` returns the 1.4 suffixes of
  the trigger jobs that a set of trigger names leaves undone. Its result is
  empty for a complete set.

### Changed

- `curve::BodyScan` has a new public field, `flagged_type_code` (see
  Fixed). Code that builds a `BodyScan` with a struct literal must set it.

- `Layer::read_arrow_in` and `read_arrow_in_where` read a box that selects
  every row as `read_arrow` and `read_arrow_where` do, with their threads and
  aggregate path, instead of walking every RTree candidate. A box selects
  every row when it holds the bounds of the layer's spatial index, widened by
  one `f32` step, and every row has an index entry (no NULL or empty
  geometries). The widening is needed because the RTree module stores a
  subnormal coordinate as the nearest `f32`, which can be inside the true one;
  so a box exactly equal to the index bounds still filters. This is the
  request a map canvas makes when zoomed out to the whole layer. On the
  `scattered` group of the `filtered` benchmark, a box over all 200,000
  points takes 28 ms instead of 119 ms. A smaller box pays for one read of
  the RTree's root node, about 4 µs.

- The workspace requires `arrow-array` 60.1. `geopackage-ffi` uses
  `RecordBatchStreamReader`, the new name of `ffi_stream::ArrowArrayStreamReader`,
  which 60.1 deprecates and which CI's `-D warnings` rejects.

- `TileAncillary`'s `min`, `max`, `mean` and `std_dev` fields, and the
  writer and builder documentation, now give their units: values after the
  tile's and the coverage's scale and offset, not stored samples. The field
  documentation used to say "sample", which was the misreading the CLI made.

### Fixed

- The WKB scanner that computes envelopes rejected a type code that gives Z
  or M by a high-bit flag (`0x8000_0000`, `0x4000_0000`, as in OGC 99-402)
  instead of the ISO offset. Some writers put such codes in GeoPackage
  bodies; one Esri export has ISO `MULTIPOLYGON Z` containers whose polygons
  are `0x80000003`. GDAL reads them, and so did this crate's `wkb`-crate read
  path, but the scanner's rejection made `audit_spatial_index`, the index
  rebuild and `validate` fail on the whole file. The scanner now reads the
  Z and M flags and reports the first flagged code in the new
  `BodyScan::flagged_type_code`. It still rejects the EWKB SRID flag and a
  code with both a flag and an ISO offset. `encode_gpb_from_wkb` still
  refuses to write a flagged body, so the crate writes only ISO WKB.
- `GeoPackage::validate` stopped with an error at the first geometry it could
  not read, so one bad row hid every other finding in the file. It now reads
  the header and walks the body of every geometry once, and reports two new
  findings per layer: `UnreadableGeometry` (an error, with the count and the
  first reason), and `NonIsoWkbTypeCode` (a warning, with the count and the
  first code) for the high-bit flags above. A layer with an unreadable
  geometry is not audited, since the audit reads the same geometries. The
  extra pass makes `validate` read every geometry, where before only the
  index audit read the feature tables.

- `Layer::read_arrow_in` and `read_arrow_in_where` were slow on spatially
  scattered data, the usual case. They walked the RTree's candidates as runs
  of consecutive keys, with one query per run, and scattered rows make nearly
  every candidate its own run. A box selecting 1% of 200,000 scattered points
  issued about 2,000 queries and took 4.9 times as long as `features_in`. The
  candidates are now read a page at a time: a page whose ids fill at least
  half its key span is read as a range, as before, and a sparser one by its
  explicit ids, bound through rusqlite's `rarray`. On the new `scattered`
  group of the `filtered` benchmark, that box now takes 3.6 ms instead of
  17.6 ms (the row path takes 3.4 ms), and a 10% box takes 24 ms instead of
  73 ms. Clustered data is unaffected: its candidates were already ranges.
  Every connection the crate opens now registers `rarray`, which needs
  rusqlite's `array` feature.

- A spatial index that had lost some of its triggers was reported as
  `SpatialIndexStatus::Current` (or `Legacy`), because the status was decided
  from which trigger names were present, and any one of `update5`, `update6`
  or `update7` passed for the whole 1.4 set. `has_spatial_index` then
  answered `true`, so `features_in`, the Arrow bbox reads and the bulk-write
  decision used an index that writes were getting past: after dropping only
  the `insert` trigger, a bounding-box query missed every row inserted since.
  `repair_spatial_index` and `gpkg repair` did nothing to it, and `validate`
  was silent until the index had drifted. Such an index is now
  `SpatialIndexStatus::Stale`. Reads fall back to a full scan, `validate`
  reports `StaleSpatialIndex` straight away, and repair reinstalls the whole
  set and rebuilds the content. A missing trigger can also make writes fail:
  without `update2`, an emptied geometry keeps its entry, and a later update
  back to a non-empty geometry hits `update7`'s UNIQUE id.
  - `has_spatial_index`, `repair_spatial_index` and `rebuild_spatial_index`
    now decide from `spatial_index_status`, so they cannot disagree with it.
  - A large `write_all` into such a layer now takes the per-row path, as it
    already did for a stale index with no triggers. It used to take the bulk
    path, which reinstalled the whole trigger set as a side effect. Repair
    is never automatic, so the index stays stale until you repair it.
  - Completeness is by role, not exact name. A complete pre-1.4 set
    (`insert`, `update1` to `update4`, `delete`) is still `Legacy`, and so is
    a complete mixed set. Trigger bodies are not inspected. A trigger with the
    right name and the wrong body passes, and `audit_spatial_index` finds the
    drift it causes.
  - The book said a `Legacy` index is not used for queries. It is, as the API
    documentation says; the book now agrees.

- `gpkg coverage get` printed the wrong values for a tile's recorded range on
  any coverage with a scale or offset other than 1 and 0, such as GDAL's
  16-bit PNG coverages. It converted the recorded minimum and maximum by the
  tile's and the coverage's scale and offset, as if they were stored samples.
  They are values already: the extension calls them "natural, not scaled or
  offset", and GDAL and `put_with_statistics` record them that way. On GDAL's
  PNG fixture, whose recorded range is 0.5 to 96.5, the command printed 0.5007
  to 0.6414. It now prints the recorded range unconverted, in the coverage's
  `uom` when the coverage has one, followed by the recorded mean and standard
  deviation. Files were not affected.

## [0.13.0] - 2026-10-18

### Added

- `GeoPackage::validate` reports coverage tiles whose pixel size is not the
  one their zoom level declares as `Finding::CoverageTileSizeMismatch`, an
  error: GDAL refuses such a tile, as do this crate's sample reads. It reads
  only the header, so it does not need the `coverage-samples` feature.
- The `coverage-samples` feature, off by default, decodes the samples of
  tiled gridded coverage tiles with the `tiff` and `png` crates. The feature
  is on `geopackage-core`, which holds the decode, and `geopackage` forwards
  it. Image tiles are still never decoded.
  - In `geopackage-core::coverage`: `decode_samples` and `decode_payload`
    return a tile's `TileSamples`, whose `check_finite` checks Requirement
    21 and whose `statistics` calculates `SampleStatistics`. `SampleLookup`
    finds the `WeightedSample`s a position reads and combines their values,
    so a reader without SQLite can look up values too.
  - A small payload whose header declares a huge tile cannot make the
    decoder allocate for it. Where the zoom level is known, a tile whose size
    is not the level's is refused from its header before it is decoded, as
    GDAL does (`TileError::PayloadSizeMismatch`). Every decode
    also has a limit, `DEFAULT_MAX_DECODED_SAMPLES` (4096 by 4096) unless
    `OpenOptions::max_decoded_samples` or `decode_payload`'s argument sets
    another, over which it returns the new `TileError::PayloadTooLarge`.
  - `CoveragePayload::tile_payload`, to check a coverage payload's size with
    `TileMatrix::check_payload`.
  - `Coverage::decode` and `Coverage::samples` return a tile's stored
    samples as `TileSamples`. `samples` refuses a tile whose size is not its
    zoom level's.
  - `Coverage::value_at` returns the value at a position in the coverage's
    CRS, with `Interpolation::Nearest` or `Interpolation::Bilinear`, following
    its `grid_cell_encoding`. `Coverage::sampler` opens a `CoverageSampler`,
    which keeps decoded tiles across lookups.
  - `Coverage::statistics` calculates a tile's `SampleStatistics`, and
    `CoverageWriter::put_with_statistics` records them on write. Both match
    the statistics GDAL records: of values after the scale and offset,
    without `data_null`, with the population standard deviation.
  - `Coverage::check_samples` checks Requirement 21 (no NaN or infinite
    samples), and `put_with_statistics` enforces it.

### Changed

- With the `coverage-samples` feature, `GeoPackage::validate` decodes every
  coverage tile and reports a NaN or infinite sample as
  `Finding::CoveragePayloadNonConformant` with requirement 21, and data that
  does not decode with requirement 15 (TIFF) or 13 (PNG). A tile whose size
  is not its zoom level's, or that is over the decode limit, is not decoded,
  and its samples are not checked. Without the feature it does not change.
- `CoverageAncillary` and `TileAncillary` move to `geopackage-core::coverage`,
  and `geopackage` re-exports them under the same names. `CoverageAncillary`
  gains `new`, `datatype`, `value` and `is_null`. Both are
  `#[non_exhaustive]`, so code outside the crates builds them with `new` and
  field assignment rather than a struct literal.

### Fixed

- `geopackage-ffi` no longer exports the Rust methods of its handle types,
  other than `Container::gpkg`. Safe Rust could use them to drop a
  `Container` while a `LayerHandle` or `TilesHandle` still pointed into it.
  The C ABI does not change.

## [0.12.0] - 2026-10-16

### Added

- `Error::NanAncillaryValue`, for a NaN in a coverage's ancillary row or a
  tile's. SQLite stores NaN as NULL, so neither table can store one.
- `GeometryError::InteriorRingsWithoutExterior`, for a polygon with interior
  rings and an empty exterior ring.
- `DateTime::format_strict` returns the strict 1.4 text of an instant,
  normalised to UTC and floored to the millisecond.
- `Error::NoSuchRow`, for a `ROWID` a table does not have.
- `Finding::StaleSpatialIndex`, for a spatial index whose virtual table or
  whose triggers are missing. `Layer::repair_spatial_index` repairs it.
- `Error::NanEpoch`, for a NaN epoch in a spatial reference system row.

### Changed

- `features_in` selects no feature for a box with a NaN edge or with a
  minimum above its maximum. An inverted box used to select every envelope
  wide enough to span it, and on a layer without a spatial index a NaN edge
  was an SQLite error.
- `cursor_in` and `TileMatrixSet::tile_range` select the tile on each side of
  a shared tile edge that a box's west or north edge lies on, as the docs
  stated. Before, only a box's east and south edges did.
- `TileMatrixSet::tile_bounds` calculates each tile edge once, so adjacent
  tiles share their edges exactly and the outer edges are the extent's.
  `tile_at` returns the tile whose bounds contain the position.
- Creating a layer, attribute table, tile pyramid or coverage whose name
  begins `sqlite_`, in any case, is `Error::ReservedTablePrefix`. It used to
  be an SQLite error.
- `encode_gpb`, and with it `FeatureWriter` and `write_all`, rejects a
  geometry nested more than 32 levels deep (`GeometryError::NestingTooDeep`)
  and a polygon with interior rings but no exterior ring. The first could not
  be read by the `ST_*` functions or indexed; `wkb` 0.9.3 wrote the second
  with a ring count of zero, so its holes were lost on read.
- `create_coverage` and `CoverageWriter::put_with_ancillary` reject a NaN
  in the ancillary row. A NaN scale or offset was an SQLite error, and a NaN
  `data_null` or statistic read back as `None`.
- A `DATETIME` is written in the strict 1.4 form, normalised to UTC and
  floored to the millisecond, by `write_all`, `FeatureWriter` and
  `write_arrow`. A value with sub-millisecond digits or a UTC offset used to
  be written in a form the default strict read rejects. A value whose offset
  moves it outside years 0 to 9999 is `Error::InvalidDateTimeValue`.
- `write_arrow` checks each batch's column types against the layer's before
  writing its rows: a column takes the Arrow type a read gives it, a narrower
  or unsigned integer, `Float32`, `LargeUtf8`, `LargeBinary`, or a timestamp
  in any unit. It used to write any type into any column. Unsigned integers
  and second and nanosecond timestamps, which `from_arrow_schema` already
  mapped, are now written; a `UInt64` above `i64::MAX` is an error.
- The Arrow reads use the layer's `StorageStrictness`, as the row path does,
  and read a geometry cell that is not a BLOB as a null geometry instead of
  failing the batch.
- `read_arrow_in` and `read_arrow_in_where` select no row for a box with a
  NaN edge or inverted edges, as `features_in` does. `read_arrow_in` returns
  its rows in key order; its docs no longer say `features_in`'s order.
- `add_metadata_reference` checks that a column target's column
  (Requirement 98) and a row target's `ROWID` (Requirement 99) exist, and
  writes its timestamp in the strict form. A row in a view is not checked.
- `RelationName::is_conformant` judges the string a name writes: an
  `Extended` name with an empty author or name, or an author containing `_`,
  is not conformant, because it reads back as another name; `Other` holding a
  class name is. `add_relation` follows it. `MetadataScope::is_listed` also
  judges the written name.
- `Extension::support` judges the name a value writes: a `GeometryType` of a
  core type is `Unrecognised`, and `Other` holding a known name has that
  extension's support.
- `create_attributes_table`, coverage tile writes, `add_relation` and
  `add_mapping` return `Error::UnsupportedExtension` when an extension the
  crate does not know applies to the table, as the feature and tile writes
  already did. The `blocking_extension` docs list the writes that check.
- `add_relation` checks its mapping table's name as every other creation path
  does: an empty or NUL name is `InvalidIdentifier`, and a `gpkg_` or
  `sqlite_` prefix is `ReservedTablePrefix`.
- Once a file has the `definition_12_063` column, `add_srs` and
  `add_epsg_srs` give an EPSG row without WKT2 of its own the EPSG
  registry's WKT2, as adding the column already did for the rows present.
  The table no longer depends on the order of the calls: a WKT1 code added
  after a WKT2-only code used to get `undefined`.
- `add_srs` rejects a NaN epoch with `Error::NanEpoch`. It used to store
  NULL, which reads back as no epoch, and still add the WKT2 columns.
- `Error::UnknownEpsgCode` says the code is in neither the vendored
  definitions nor the EPSG registry. It used to name only the vendored
  subset.
- `geopackage-ffi`: an SQLite constraint failure, such as an insert with a
  feature id already in use, is `GPKG_STATUS_CONSTRAINT` instead of
  `GPKG_STATUS_IO`. A file that is not an SQLite database is
  `GPKG_STATUS_NOT_A_GEOPACKAGE` instead of `GPKG_STATUS_IO`, as an empty
  file or a plain SQLite database already was.
- `geopackage-ffi`: `FloatCoverageScaled`, `NanAncillaryValue`,
  `UnwritableCoveragePayload`, `NoCoverageAncillary` and
  `InteriorRingsWithoutExterior` have a status category instead of
  `GPKG_STATUS_OTHER`.
- A NaN written to a `REAL` column is stored as NULL and a negative zero as
  zero, as SQLite stores them; the write docs now say so.
- Dev-dependency `hegeltest` is now 0.49.11 in `geopackage` and
  `geopackage-core`, and new in `geopackage-ffi`; `hegel.toml` runs 2000
  cases per property test.

### Fixed

- A coverage put that failed after writing its tile left the tile without
  its ancillary row in the writer's transaction. Each put is now undone as a
  whole.
- `audit_spatial_index` reported an index as inconsistent where SQLite's
  RTree stores a coordinate beyond the `f32` range as an infinite bound, or a
  subnormal coordinate as the nearest `f32`. A rebuild could not fix it. The
  bulk index build fell back to the triggered build for the same data.
- `Date::from_days_since_epoch` panicked for a count beyond about 20,000
  years from 1970, instead of returning `OutOfRange`.
- `DateTime::micros_since_epoch` rounded an instant before 1970 with
  sub-microsecond digits up to the next microsecond, which at
  1969-12-31T23:59:59.9999995Z moved it into 1970.
- A GPB header's Z range included the Z of a coordinate whose X or Y is not
  finite, such as an empty point, which the XY range already left out.
- `gpb::body_offset` reported a 4 to 7 byte blob with a bad magic as
  `BadMagic`, where `parse_header` reports it as `Truncated`.
- `DateTime::micros_since_epoch` and `from_micros_since_epoch` failed for an
  instant after 9999-12-30T22:00Z, so an Arrow read of such a `DATETIME`
  failed.
- `tile_at` and `tile_range` could miss tiles where several tiles thinner
  than the coordinates' resolution share one rounded edge.
- `validate` failed with an error for a `gpkg_contents` row of a feature
  table or a coverage whose table is absent, instead of reporting
  `MissingContentsTable`.
- `validate` failed with an error for a spatial index whose virtual table is
  absent, and reported nothing for one whose triggers are absent. It reports
  both as `StaleSpatialIndex`.
- `validate` reported no dangling metadata reference once every metadata
  record was deleted.
- Adding the WKT2 column filled in a row's WKT2 from its `srs_id`, not from
  its `organization_coordsys_id`. A row whose id is not its EPSG code got
  another CRS's definition, or none.
- `geopackage-ffi`: `gpkg_writer_insert`, `gpkg_writer_update` and
  `gpkg_writer_update_column` returned `GPKG_STATUS_INVALID_ARGUMENT` for a
  NULL or non-UTF-8 text value, while the error they filled in said
  `GPKG_STATUS_BAD_ARGUMENT`. `gpkg_layer_read_arrow_filtered` returned
  `GPKG_STATUS_BAD_ARGUMENT` for an invalid date parameter, while the error
  said `GPKG_STATUS_INVALID_ARGUMENT`. Each now returns the status its error
  reports.
- `geopackage-ffi`: the `gpkg_tiles_put` docs said an address outside the
  grid or a payload of the wrong size returns `GPKG_STATUS_OTHER`. They
  return `GPKG_STATUS_INVALID_ARGUMENT` and `GPKG_STATUS_CONSTRAINT`.

## [0.11.2] - 2026-10-15

### Added

- Each GitHub release has `gpkg` binaries for x86_64 and aarch64 Linux,
  x86_64 and aarch64 macOS, and x86_64 Windows, built with the workspace's
  SQLite compile flags. `cargo binstall geopackage-cli` installs them. A
  `cargo install` from crates.io does not get the flags unless
  `LIBSQLITE3_FLAGS` is set in the environment: without them, `gpkg copy` of
  the benchmark subsets takes 8 to 25 % longer.

### Changed

- The README, the crate documentation and the book install `gpkg` with
  `cargo binstall geopackage-cli`, and give the `LIBSQLITE3_FLAGS` setting
  for `cargo install`. `geopackage-cli` states the layout of its release
  archives in `[package.metadata.binstall]`.

## [0.11.1] - 2026-10-15

### Added

- `OpenOptions::mmap_size` reads the file through a memory map of up to the
  given size (`PRAGMA mmap_size`). It is off by default. A threaded
  `read_arrow` gives its worker connections the same size.
- The `ST_EnvIntersects(geom, minx, miny, maxx, maxy)` SQL function, with the
  name and arguments of GDAL's, is registered with the `ST_*` functions.

### Changed

- Builds from this repository compile the bundled SQLite without
  `SQLITE_ENABLE_MEMORY_MANAGEMENT` and with `SQLITE_DEFAULT_MEMSTATUS=0`,
  through `LIBSQLITE3_FLAGS` in `.cargo/config.toml`. With the first flag, all
  connections in a process shared one page cache behind one mutex, so the
  threads of a threaded `read_arrow` waited for each other. A 4-thread read of
  the rivers dataset takes 1.5 s instead of 1.76 s, and an 8-thread read 0.82 s
  instead of 1.23 s. The crate documentation of the `bundled` feature gives
  the same setting for dependants. A `cargo install` from crates.io does not
  read this file.
- `read_arrow` sizes the text, blob and geometry buffers of each batch from
  the bytes per row of the batch before it, instead of from a fixed estimate,
  so that a buffer does not grow and copy itself while the batch is filled. A
  read of the rivers dataset has 18,000 page faults instead of 129,000, and
  takes 5.1 s instead of 5.5 s on one thread and 1.39 s instead of 1.56 s on 4.
- `read_arrow` reads each row's geometry once, instead of once for the batch's
  byte ceiling and again to append it. When the key is one of the selected
  columns, the batch's last key comes from that column. A read of the
  buildings dataset executes 3.9 % fewer instructions, and of the rivers
  dataset 1.3 % fewer.
- `GeoPackage::open` and `open_read_only` open the connection with
  `SQLITE_OPEN_NO_MUTEX`, as `create` already did. SQLite no longer locks a
  mutex around each column read: a scalar read of the rivers dataset takes
  8.2 s instead of 10.2 s.
- Row reads select the columns in the order the table stores them. On a table
  that stores the geometry first, as GDAL does, SQLite no longer
  reads a row's last overflow page twice: a scalar read of the admin dataset
  takes 3.0 s instead of 3.4 s.
- A threaded `read_arrow` no longer needs a primary key without gaps, and no
  longer counts the rows first. Workers read windows of `batch_size`
  consecutive keys, so a batch has fewer rows where the key has gaps. A read
  of the buildings dataset takes 1.4 s instead of 2.8 s.
- `read_arrow` fills each batch with `SELECT agg(...) FROM t WHERE key
  BETWEEN a AND b` instead of wrapping a `LIMIT` query in a subquery, which
  SQLite copied every text and blob value out of. A single-threaded read of
  the rivers dataset takes 5.3 s instead of 7.4 s, and a threaded one 1.7 s
  instead of 2.2 s.
- A bounding-box query on a layer with no spatial index tests each row's
  envelope in SQL, with `ST_EnvIntersects`, so SQLite reads only the geometry
  of a row outside the box. `features_in_sql` returns the new query, which
  has four box parameters. A query of the rivers dataset takes 1.7 s instead
  of 3.2 s.
- `roadmap/benchmarks/README.md` replaces the dated benchmark write-ups. It
  compares the library and `gpkg copy` with GDAL 3.13.3.
- `scripts/bench_datasets.sh` measures over subsets of about 250 MB per
  dataset, which its `subset` mode makes, and times `gpkg copy` against
  `ogr2ogr` as one more operation. Peak memory comes from the timed runs.
  GDAL's results are kept in one file per GDAL version, so a run with them
  cached measures this crate's side only. `scripts/bench_fly.sh bench` builds
  a local jj revision.
- `scripts/bench_fly.sh quick <revA> <revB>` compares two local revisions in
  about a minute, by the instructions each operation executes on the
  benchmark subsets (`scripts/quick_ab.sh`).
- `scripts/bench_datasets.sh` times GDAL beside this crate for each operation,
  through the new `scripts/gdal_dataset_bench.c`. The `dataset_bench` write
  and index arms use `synchronous = OFF`, and its box query builds each
  geometry.

### Removed

- `scripts/compare_gdal_arrow.sh`, `scripts/compare_gdal_arrow_write.sh`,
  `scripts/compare_gdal_index.sh`, `scripts/compare_gdal_copy.sh`,
  `scripts/gdal_baseline.sh`, their C programs, the `arrow_bench` and
  `index_bench` examples, and `scripts/bench_fly.sh copy`.
  `scripts/bench_datasets.sh` replaces them.

## [0.11.0] - 2026-10-14

### Changed

- **Breaking:** `arrow-array` and `arrow-schema` are now version 60 (were
  59). Arrow types appear in the `arrow` feature's API, so callers must use
  Arrow 60 too.
- `geopackage-ffi` builds its exported Arrow stream itself, in the layout the
  Arrow specification defines, because Arrow 60 no longer lets a producer set
  the stream's callbacks. The C ABI is unchanged.
- Dev-dependency `hegeltest` is now 0.49, and the optional `hotpath`
  profiler is now 0.25.
- The workspace requires `wkb` 0.9.3. Its reader bounds the memory it reserves
  for a geometry's members by the bytes left in the blob, and stops at 128
  levels of nested collections. A malformed geometry no longer causes a
  multi-gigabyte allocation or a stack overflow, so the warning against
  reading untrusted files is removed ([#3]).
- `gpkg copy` writes its output with `synchronous = OFF`, as GDAL does for a
  new GeoPackage, and does not sync the file when it completes. It no longer
  waits for a sync at each commit. Run `sync` after the command if the output
  must be on disk when it returns.
- `gpkg copy` reads each layer on a second thread while it writes on the
  first, and holds a bounded number of rows in memory between them.

### Fixed

- `gpkg copy` copies attribute tables. It omitted them without a report,
  although its documentation said that it copied them.
- `gpkg` no longer panics when its output pipe closes, as in
  `gpkg info f | head`. It stops without a message and exits with status
  141, the status a shell reports for a process that SIGPIPE stops.

## [0.10.2] - 2026-10-14

### Changed

- `geopackage-ffi`: the C threading rule is stricter. A `gpkg_t` and every
  handle taken from it must be used from one thread at a time, freeing
  included, and may move between threads only together. 0.10.1 let each handle
  move between threads on its own. That rule allowed data races: every handle
  shares its container's SQLite connection, which is not thread-safe, and
  freeing a handle updates a non-atomic count on the container. The code did
  not change. C code that uses a layer, writer, tile cursor or Arrow stream on
  one thread while its container or another handle from the same container is
  in use on a second thread must change. A `gpkg_findings_t` holds no
  reference to its container and is exempt.
- Rewrote the module and item documentation of all four crates and the C
  header comments to be shorter and plainer, and rewrote the book's
  introduction for a reader new to GeoPackage.
- `geopackage-ffi`: a tiled gridded coverage tile that breaks the coverage
  profile now reports `GPKG_STATUS_CONSTRAINT` instead of `GPKG_STATUS_OTHER`.

### Fixed

- Corrected documentation, in the crates, the C header and the book, that
  disagreed with the code.

## [0.10.1] - 2026-10-13

### Changed

- Rewrote the README and the crate-level documentation of all four crates
  to be shorter and plainer. Configuration defaults and the C API's handle
  rules are now tables.
- The `geopackage` crate documentation now covers tiled gridded coverages,
  validation, metadata and related tables, and the README lists the
  `gpkg coverage` subcommand.

## [0.10.0] - 2026-09-21

### Added

- **Tiled gridded coverages** (OGC 17-066r2, `gpkg_2d_gridded_coverage`):
  elevation and other measured grids, read, written and validated. A coverage
  is its own handle rather than a kind of tile pyramid, because the spec gives
  it its own `gpkg_contents.data_type` and every one of its tiles needs an
  ancillary row: `GeoPackage::coverage`, `GeoPackage::coverages` and
  `GeoPackage::create_coverage` return `Coverage`, and `GeoPackage::tiles`
  rejects one. `CoverageBuilder` declares what the samples mean;
  `CoverageWriter` keeps the tile and its `gpkg_2d_gridded_tile_ancillary` row
  consistent, in both directions, because the normative table definition has no
  `ON DELETE CASCADE`. `Coverage::value` and `Coverage::is_null` apply the
  extension's scale, offset and null to a sample decoded elsewhere.
- `geopackage_core::coverage`: the extension's payload profile, checked from
  the header and without an image codec. `coverage_tiff` answers the TIFF
  encoding requirements (15 to 20) by walking the first IFD, `coverage_png`
  answers Requirement 13's PNG form from `IHDR`, and
  `CoverageDatatype::check_payload` is the rule that ties a payload to the
  `datatype` its coverage declares (Requirements 13 and 14). No sample is
  decoded, so the crate does not check Requirement 21 (every pixel valid, no
  NaN, no Inf), and the documentation says so.
- `GeoPackage::validate` checks coverages: the ancillary rows (Requirements 1,
  7, 9, 10, 11 and 12) and every payload, against both the encoding profile and
  the coverage's own `datatype`. Six `Finding` variants contain the results; a
  profile violation is a warning, a payload contradicting the `datatype` is an
  error. This is the first check whose work scales with the size of the file,
  which is documented on the method.
- `gpkg coverage info` and `gpkg coverage get`, a separate command from
  `gpkg tiles` for the same reason the handle is separate. `gpkg info` lists
  coverages, and `gpkg tiles get` now names a TIFF payload's sample type and
  compression.
- `ContentsDataType::Coverage`, replacing the `Other("2d-gridded-coverage")`
  the catalogue used to report for these tables.

### Changed

- `TileMatrixSet::tile_at` returns `None` for a tile matrix declaring no
  columns or no rows, where it panicked. Requirements 47 and 48 forbid that
  grid and `validate` rejects it, but `TileMatrix` is constructible directly
  and one read from a file written elsewhere has not been validated, so
  the panic was reachable through a public method on ordinary input. Found by
  the `tile_payload` fuzz target. `TileMatrixSet::tile_range` inherits the
  change.
- `geopackage_core::tiles::probe` reads a TIFF's dimensions through the new
  coverage walker rather than through `imagesize`, so the one header has one
  reader. Error text for a malformed TIFF changes; no contract does.
- `Extension::GriddedCoverage` reports `ExtensionSupport::Implemented` rather
  than `Known`, and cites 17-066r2.

## [0.9.1] - 2026-08-15

### Changed

- The scalar read path stops allocating per row once its buffer capacities
  settle: a dropped `Feature` returns its byte buffer and slot vector to a
  small thread-local pool, and the next row read on that thread reuses
  them. A scan that drops each feature before reading the next runs about
  7% faster on attribute-heavy layers, and per-row allocator traffic
  disappears entirely. `Feature` now implements `Drop`; its API is
  otherwise unchanged.
- The README benchmark tables are re-measured on a rented dedicated-CPU
  machine (Fly.io `performance-8x`), so the published environment is
  reproducible on demand. The absolute figures are larger than the
  retired workstation numbers because the rented cores are slower;
  an interleaved A/B confirmed the change of figures is the host, not a
  regression. Method and raw numbers are in
  `roadmap/benchmarks/2026-08-15-fly-baseline.md`.

### Added

- Opt-in profiling with [hotpath](https://hotpath.rs) behind new `hotpath`
  and `hotpath-alloc` features on `geopackage` and `geopackage-core`,
  instrumenting the GPB codec, the scalar read and write paths, and the
  Arrow read and write paths. Both features are off by default; when off,
  every macro expands to a noop and no third-party dependencies are
  compiled. The `bulk_load` and `dataset_bench` examples print the timing
  report on exit when built with `--features hotpath`.
- `scripts/bench_fly.sh`: provision a dedicated-CPU Fly.io machine and a
  persistent dataset volume, run the dataset benchmarks on it, and run
  interleaved A/B comparisons for regression questions.

## [0.9.0] - 2026-08-10

### Changed

- The WKB byte scanner reads coordinate sequences as whole regions with
  loops specialised per byte order and stride, and folds long sequences
  with a branch-free min/max the compiler can vectorise (short ones keep
  the branchy fold, which wins below the vectorisation threshold). Scanner
  throughput rises 2.5x on small-feature data and up to 9x on long
  coordinate runs. Both envelope paths now use it for
  every Annex G type: `encode_gpb_from_wkb` (the GeoArrow write path) and
  the traversal fallback behind the `ST_MinX` family and the bulk index
  build previously read linear bodies through the `wkb` crate's reader,
  which the scanner now outpaces by 1.5x to 3.5x.
- Two behavioural consequences of that unification. A structurally
  malformed linear body given to `encode_gpb_from_wkb` reports the
  scanner's `GeometryError` variants (`TruncatedAt`, `UnknownWkbType`, and
  so on) instead of `GeometryError::Body`. And the `ST_*` fallback now
  computes bounds for a core-typed container holding a non-linear member
  (for example a `GEOMETRYCOLLECTION` containing a `CIRCULARSTRING`), so
  files other tools wrote that way can be indexed; writing such a body is
  still refused with `GeometryError::NonLinearMember`, since the feature
  read path cannot return it.

### Added

- An `envelope` benchmark isolating envelope computation from SQLite,
  comparing the byte scanner against the `wkb`-reader visitor path over
  local benchmark data when present and synthetic bodies otherwise.

## [0.8.0] - 2026-08-06

### Added

- **[The book](https://urschrei.github.io/geopackage/)**, an mdBook guide
  structured on Diataxis lines: a tutorial, how-to guides for common tasks,
  and the design reasoning behind the library's choices. Its Rust code blocks
  are compiled against the workspace in CI, so the examples cannot drift from
  the API. The API reference remains on docs.rs.

### Changed

- **Breaking: the `geopackage` and `geopackage-ffi` default builds now link
  the system SQLite** instead of compiling the vendored amalgamation. The new
  `bundled` feature restores the previous behaviour and remains the only
  option on Windows, which has no system SQLite. `geopackage-cli` keeps
  `bundled` as its default, so `cargo install geopackage-cli` works on any
  host with a C compiler; pass `--no-default-features` for a system-linked
  build. The system library must have been compiled with
  `SQLITE_ENABLE_RTREE`; every open now checks this and reports the new
  `Error::RtreeUnavailable` (FFI status: `Unsupported`) instead of failing
  later with SQLite's "no such module: rtree". On Linux the SQLite
  development package is required (`libsqlite3-dev` on Debian/Ubuntu).
- Two divergences of Apple's hardened system SQLite are absorbed, so the
  system-linked build behaves identically on macOS: defensive mode is lifted,
  scoped to the bulk index build's direct shadow-table writes, and the
  `-wal`/`-shm` sidecars that persist-WAL leaves behind are removed after the
  close path's journal reset.
- CI covers both linkings: the existing three-OS matrix builds with
  `--all-features` (which now includes `bundled`), and a new Linux and macOS
  leg tests the system-linked default.

## [0.7.1] - 2026-08-02

### Changed

- **Documentation restyled across all four crates** on the model of the
  georust `geo` and `geo-types` crates: verb-led first sentences, plain
  wording in place of the container metaphor ("holds", "carries") and the
  refusal register, crate roots presenting the API surface as categorised
  catalogues, doctests on `geopackage-core`'s pure functions, and missing
  `# Errors` sections filled in. Module docs keep design rationale and
  measurements in compressed form. The C header is regenerated from the
  restyled FFI docs; its diff is comments only.
- **Error message wording follows the same style**: a column now "contains"
  an incompatible value rather than "holds" one, and the `ZmViolation`
  message says a geometry "has" a dimension rather than "carries" it. Codes
  and error types are unchanged.
- Milestone markers (M0 to M5, acceptance-criterion references) are removed
  from all non-markdown files; the roadmap documents remain the record.
- The `geopackage` crate docs now signpost the `gpkg` command-line tool up
  front, and `gpkg index` and `gpkg info` gained long `--help` text
  (creation steps and the already-indexed failure; the lenient read-only
  open).

### Fixed

- The `OpenOptions` builder documentation and its example were attached to
  `DEFAULT_BUSY_TIMEOUT`, and the constant's documentation to the struct;
  each is now on the right item.
- A dangling `value_to_sql` documentation link now points at
  `value_ref_to_sql`.

## [0.7.0] - 2026-08-02

### Added

- **`geopackage-ffi`: three new worked C programs**, each compiled against
  the committed header and run in CI beside the existing two, so they cannot
  drift from the ABI: `inspect.c` (the fail-fast pattern: warnings,
  enumeration, the extensions catalogue with support levels, validation),
  `query.c` (the interactive-read pattern: a projected open, the CRS
  resolved to a definition, and the filtered read's three shapes), and
  `tilepipe.c` (a pyramid created from nothing, filled, and copied through
  the lending cursor). The crate docs open with the five-program map.

- **`Layer::read_arrow_where` and `Layer::read_arrow_in_where`: filtered
  columnar reads.** The columnar counterparts of `select`, alone and composed
  with a bounding box, with `select`'s contract: the clause is raw SQL trusted
  from the caller, its placeholders are `?1` to `?N`, and parameters bind in
  slice order. The pagination and rtree bounds the read adds around the
  clause are numbered after `N`, so a clause written for `select` works
  unchanged. The clause runs inside SQLite, so the plain variant needs no
  client-side re-test; the composed variant keeps the bbox re-test and its
  page-advance accounting. Both decline the aggregate and threaded paths, as
  the bbox read does. Reading a single row is `fid = ?1`.

- **The Arrow reads honour a column projection.** `Layer::with_columns` and
  `without_geometry` narrowed only the row path; `arrow_schema()` and every
  Arrow read now narrow the same way: the primary key always, value columns
  as named, the geometry only when projected in. A bbox read on a handle
  whose projection excludes the geometry still re-tests each candidate
  exactly, through a hidden trailing column that reaches no batch. The
  threaded path declines on a projected layer, since its workers rebuild the
  layer by name and would read every column.

- **`geopackage-ffi`: the extensions catalogue.** `gpkg_extensions_count`
  and `gpkg_extension_at` walk the `gpkg_extensions` rows with the support
  level this library claims for each, which is what lets a C consumer fail
  fast instead of meeting an `UnsupportedExtension` refusal mid-write.

- **`geopackage-ffi`: pyramids can be created.** `gpkg_tiles_create` declares
  a pyramid over any extent and SRS with a zoom ladder (inclusive range,
  optional base grid and tile size, zeros taking the 1 by 1, 256-pixel
  defaults); `gpkg_tiles_create_web_mercator` fixes the extent and grid to
  the quad every XYZ basemap uses. Both return an ordinary pyramid handle,
  ready to fill. Until now a C consumer could only fill pyramids that
  already existed.

- **`geopackage-ffi`: a stored-tile cursor.** `gpkg_tiles_cursor`, `_at` and
  `_in` open a `gpkg_tile_cursor_t` that walks what a pyramid stores rather
  than probing the declared grid, O(stored) against O(grid) on a sparse
  pyramid. `gpkg_tile_cursor_next` lends each payload, valid until the next
  call, so nothing is allocated or copied per tile; the cursor counts
  against the container like an Arrow stream, and outlives the tiles handle
  it came from.

- **`geopackage-ffi`: `gpkg_validate`.** The library's file checks from C:
  an owned `gpkg_findings_t` holding the findings most severe first, walked
  with `gpkg_findings_count` and `gpkg_finding_at` (severity, description,
  repair advice where repair exists). The handle borrows nothing, so it does
  not block `gpkg_close` and outlives the container harmlessly.

- **`geopackage-ffi`: `gpkg_srs`.** The spatial reference system behind the
  id `gpkg_layer_srs_id` reports: name, organization and code, the WKT
  definition, the WKT2 definition where the CRS WKT extension supplies one,
  and the coordinate epoch (NaN when absent). Every out-parameter may be
  NULL to skip it, and a failure writes none of them.

- **`geopackage-ffi`: projected opens.** `gpkg_layer_open_with_columns` and
  `gpkg_attributes_open_with_columns` open a handle that reads only the named
  columns, on `Layer::with_columns`'s terms: the feature id always, the
  geometry only if named, an unknown name refused at the open. The Arrow
  stream narrows to match, and a bounding-box read on a handle whose
  projection excludes the geometry still re-tests candidates exactly.

- **`geopackage-ffi`: `gpkg_layer_read_arrow_filtered`.** The general form of
  the Arrow readers: a bounding box (NULL or four doubles), a SQL `WHERE`
  clause (NULL or `select`'s raw-SQL contract, placeholders `?1` to `?N`
  bound from an array of the writer's `gpkg_value_t`), or both together.
  Reading one row by feature id is the clause `fid = ?1`. This closes the
  sense-check's largest gap (F1): attribute filters, subset strings and
  by-FID access over C are all this one entry point.

- **`geopackage-ffi`: tile pyramids can be enumerated.**
  `gpkg_tiles_names_count` and `gpkg_tiles_name_at` walk a file's pyramids by
  table name, mirroring the layer pair, so a C consumer no longer has to know
  a pyramid's name before opening it.

### Changed

- **The filtered columnar reads scan the spatial index once.** The bbox
  variants (`read_arrow_in`, `read_arrow_in_where`, and the C
  `gpkg_layer_read_arrow_filtered`) used to re-evaluate an RTree subquery on
  every page; the index is now scanned once when the read is opened and its
  candidates walked as key ranges, which removes most of the filtered read's
  overhead: at full selectivity it now runs at parity with the unfiltered
  sequential read (previously three times slower), and 19% to 47% faster at
  lower selectivities. See
  `roadmap/benchmarks/2026-08-02-threaded-filtered-read.md`. Behaviour
  consequence, now documented: the candidate set is fixed at open, so a row
  inserted while batches are still being pulled is not returned.

### Fixed

- **`geopackage-ffi` crate docs told C consumers things that stopped being
  true.** The claim that nothing in the ABI updates or deletes a feature
  (false since the row writer landed), the claim that validation is not
  exposed, a destructor list and handle-lifetime section missing the tile
  cursor and writer, a module map missing `extensions` and `validate`, and,
  caught by compiling `query.c`, doc examples using `GPKG_VALUE_TEXT` and
  friends where the header's constants are `GPKG_VALUE_KIND_*`.

## [0.6.0] - 2026-07-29

### Added

- **Tile pyramids (M4).** A GeoPackage's second data type, alongside features
  and attributes. `GeoPackage::create_tile_pyramid` writes one from a
  `TilePyramidBuilder`, `GeoPackage::tiles` opens one and
  `GeoPackage::tile_pyramids` enumerates them; `TilePyramid` reads and writes
  tiles by address.

  Payloads stay opaque: this crate stores, indexes and validates tiles and
  decodes none of them, so it depends on no image codec and cannot produce
  pixels. What it does read is each payload's header, through the new
  `imagesize` dependency, which is how a tile of the wrong pixel size or in a
  format the table may not hold is rejected on write rather than stored.

  Reading: `get_tile` returns an owned payload, `get_tile_into` fills a buffer
  the caller reuses, and `cursor`/`cursor_at`/`cursor_in` stream tiles in matrix
  order through a lending cursor that hands out the bytes without copying them.
  There is deliberately no materialising iterator: one zoom level of a real
  pyramid is more payload than a `Vec` of them should hold. A bounding box
  becomes one range query over the table's uniqueness index rather than a loop
  of lookups.

  Writing: `put_tile`, `delete_tile`, a `TileWriter` owning its transaction, and
  a batched `write_all` taking anything that is `AsRef<[u8]>`, so a tile read
  from one pyramid reaches another's statement without a copy on either side.
  Every write is checked against the pyramid it lands in: the zoom level has to
  be declared, the column and row have to fall inside that level's grid, and the
  payload has to be a PNG or JPEG, or a WebP, which registers `gpkg_webp` as it
  lands.
- **`geopackage_core::tiles`**: the tile matrix model (`TileMatrixSet`,
  `TileMatrix`, `TileCoord`), the spec's consistency rules (Requirements 45 to
  53, checked on write and available as `TilePyramid::validate` for a file from
  elsewhere), the coordinate conventions, and the payload probe. Rows count from
  the top of the extent downwards, as WMTS and XYZ do and TMS does not;
  `TileMatrix::flip_row` converts between the two senses. GeoPackage tile
  indices are relative to a pyramid's own extent rather than to a global grid,
  so `TileMatrixSet::xyz_to_tile` checks that the pyramid is the standard web
  mercator quad and returns `NotAnXyzGrid` rather than addressing the wrong
  tile.
- **`TileMatrixSet::ladder`** builds the spec's default power-of-two zoom ladder
  over an extent, deriving pixel sizes from it so Requirement 45 holds by
  construction, with the web mercator quad as one option
  (`TileMatrixSet::web_mercator_quad`) rather than the only one. A ladder that
  does not double needs the `gpkg_zoom_other` extension, which
  `TilePyramidBuilder::allow_zoom_other` opts into: the omission is an error
  rather than a silent registration.
- **The extension catalogue is readable.** `GeoPackage::extensions` returns
  every `gpkg_extensions` row, `GeoPackage::table_extensions`,
  `Layer::extensions` and `TilePyramid::extensions` return the rows for one
  table. Until now the table could only be written, never read, so a caller had
  no way to ask what a file it had been handed actually declares.

  Each row has an `ExtensionScope` (Requirement 64) and identifies as an
  `Extension`: the Annex F names, the two extensions the SWG removed on
  2016-08-15, and `gdal_aspatial`, with the historical spellings folded in, so
  `gpkg_elevation_tiles`, `2d_gridded_coverage` and `gpkg_2d_gridded_coverage`
  are one extension and `related_tables` and `gpkg_related_tables` are another.
  `ExtensionSupport` then says what this workspace does with it: reads and
  writes it, knows what it is and leaves it alone, tolerates it as removed from
  the standard, or does not recognise it at all. Every extension row in every
  committed fixture and in the fetched corpus is checked to classify, and the
  test fails on an unrecognised name rather than skipping it.
- **Writing to a table carrying an unidentified extension is refused**, with
  `Error::UnsupportedExtension` naming it. Requirement 64 makes every
  extension one a writer has to understand, so an extension we cannot name may
  constrain the rows, triggers or encodings of the table it covers, and
  writing beside it could produce a file its own producer can no longer read.
  This is the "fail fast" that clause 2.3.2 gives the catalogue as its purpose.
  Until now such a write went ahead silently.

  The refusal covers feature and tile writes, index builds, repairs and drops,
  and the creation of a table where the file itself declares such an extension.
  Reads are never refused: a `write-only` extension is one Requirement 64 says
  a reader may ignore, and refusing to read a file helps nobody.
  `GeoPackage::blocking_extension` and `TilePyramid::blocking_extension`
  answer the question directly, `open_lenient` reports
  `OpenWarning::UnsupportedExtension`, and
  `OpenOptions::allow_unsupported_extension_writes` turns the refusal off for
  a caller who knows the extension is harmless. Extensions this crate can
  name, implemented or not, never trigger it.
- **`Srs` includes the `gpkg_crs_wkt` extension's columns**: `definition_wkt2`
  (`definition_12_063`) and `epoch`, both `Option`. The extension could be
  written, by `add_epsg_srs` for a code with no WKT1 form, but not read: a file
  carrying a WKT2 definition read back as though it had none. `srs` and
  `srs_list` now select the columns where the file has them, and the spec's
  `undefined` reads back as `None` rather than as a definition.

  `add_srs` accepts both, adding the columns and registering the extension if
  the file lacks them, so a caller can supply a WKT2 definition for a CRS the
  EPSG registry does not describe. Design decision D3 says users may supply
  arbitrary definitions; until now that was true of WKT1 only.
- **The `gpkg_schema` extension**: column descriptions and value constraints.
  `GeoPackage::data_columns` returns a table's `gpkg_data_columns` rows,
  `column_constraint` and `column_constraints` return the constraints those
  rows point at, assembled from the rows sharing a name, since an `enum`
  occupies one row per member while a `range` or `glob` occupies one.
  `set_data_column` and `add_column_constraint` write them, creating both
  tables and registering the extension on first use.

  A column's description is attached to `Column::data_column`, so a caller
  reading a layer's schema sees the aliases and constraint names without a
  second lookup. Two pieces of leniency for files written elsewhere: the
  GeoPackage 1.0 spelling of the inclusivity columns (`minIsInclusive`) is read
  where a file uses it, and a constraint the spec's own rules rule out is an
  error when something asks what it allows rather than when the file is opened.

  `OpenOptions::enforce_column_constraints` checks written values against the
  constraints their columns declare, refusing a row that violates one. It is
  off by default because the format makes these constraints advisory, so a
  conforming file may hold values its own constraints forbid. It covers every
  write path, the columnar one included, and costs about 31% on a 200,000-row
  write with two constrained columns
  ([benchmark](https://github.com/urschrei/geopackage/blob/v0.11.0/roadmap/benchmarks/2026-07-27-constraint-enforcement.md)).

  The `glob` form is evaluated by SQLite, through a `SELECT ?1 GLOB ?2`
  prepared once per writer. Its pattern language has no definition beyond what
  SQLite does with it, and this crate bundles SQLite, so the engine holding the
  file is the authority on what its own constraints mean; a number also gets
  SQLite's text coercion rather than an approximation of it. It is the faster
  of the two as well, by 22% per call against a hand-rolled matcher.

- **Non-linear geometry types (Annex F.1).** `CIRCULARSTRING`,
  `COMPOUNDCURVE`, `CURVEPOLYGON`, `MULTICURVE` and `MULTISURFACE` can now be
  written, indexed and queried by extent. `create_layer` accepts one and
  registers its `gpkg_geom_<TYPE>` row; the new
  `FeatureWriter::insert_wkb` writes a body as bytes, since `geo-traits` has no
  representation for a curve to pass through `insert`.

  The new `geopackage_core::curve` computes envelopes by walking the WKB
  structure itself rather than through the georust `wkb` reader, which cannot
  parse these types. This is what removes the previous limitation ([#5]): the
  blocker was never the index, it was having no envelope to put in it.

  Arc extents are exact. A circular arc bulges away from the chord between its
  endpoints and can bulge past its middle control point, so the box of the
  three points defining it is not its bounding box. `curve::arc_envelope`
  computes the true one, by the chord-side test PostGIS uses in
  `lw_arc_calculate_gbox_cartesian_2d`. A too-small envelope would be a silent
  correctness bug rather than a tuning matter: both the GPB header envelope and
  the rtree entry derive from it, and a reader trusting either would drop
  features it should return.

  Reading a curve back as a geometry object is still not possible: `geo-traits`
  cannot describe an arc, so `Feature::geometry` errors and
  `Feature::geometry_bytes` is how one is read. That is an upstream question,
  not a local one.

  `Error::ExtensionGeometryUnsupported` is removed, since nothing raises it.
- **`geopackage-cli`**, a `gpkg` binary over the library. `gpkg info` summarises
  a file: version, layers, schemas, spatial reference systems, index state, tile
  pyramids and registered extensions with the support level this workspace has
  for each. `gpkg validate` prints what `GeoPackage::validate` found, most
  severe first, with the repair advice each finding includes, and exits non-zero
  when a finding is an error, meaning a reader can get a wrong answer from the
  file; `--strict` promotes warnings too, so the command is usable as a gate in
  a script. `gpkg index` and `gpkg repair` build and put right spatial indexes,
  the first refusing where an index is present but broken rather than quietly
  repairing it, the second leaving an absent index absent. `gpkg tiles info` and
  `gpkg tiles get` describe a pyramid and write one tile's stored bytes out.
  `gpkg copy` copies feature and attribute layers into a new file.

  `copy` copies layers only, not tiles and not the extension tables, and names
  what it left behind rather than passing over it in silence. Geometry crosses
  as WKB rather than through `geo-types`, so the non-linear curve types survive
  a copy byte for byte instead of being lost to an encoding that cannot describe
  an arc.
- **`Layer::read_arrow_in`**, the columnar counterpart of `Layer::features_in`,
  returning the same rows as Arrow record batches. Single-threaded: the threaded
  reader assigns key windows to workers on the assumption that a window's span
  implies its row count, and a spatial filter voids that, since matching rows
  scatter through the key space.

  Candidates from the index are re-tested against their true `f64` envelope
  before being returned, because the index stores `f32` envelopes and is queried
  with outward-widened bounds, so its candidates are a superset. Without that a
  filtered columnar read would return rows `features_in` does not.
- **`geopackage-ffi`**, a C ABI over the library, built as a `cdylib` and
  `staticlib` and packaged with cargo-c, so `cargo cinstall` produces a
  versioned soname, a header and a pkg-config file. Opaque `gpkg_t`,
  `gpkg_layer_t` and `gpkg_tiles_t` handles; UTF-8 strings in both directions;
  failures through a `gpkg_error_t` out-parameter carrying a category code and
  a message. The data plane is the Arrow C Data Interface in both directions,
  including the bounding-box read, and a layer can be created from an Arrow
  schema, so a C consumer can copy a layer with no schema-description API of its
  own.

  Two rules a caller has to know. Handles belong to one thread, because
  `rusqlite::Connection` is `Send` and not `Sync`. And closing a container is
  refused while any handle taken from it is still alive, which is what makes the
  design sound rather than a matter of caller discipline.

  This is the only crate in the workspace containing `unsafe`; every other crate
  sets `unsafe_code = "forbid"`. It is checked by AddressSanitizer, by miri over
  the parts miri can reach, by a committed header that CI regenerates and diffs,
  and by two C programs compiled and run in CI.
- **`Layer::count`**, a `SELECT COUNT(*)` rather than counting by iterating,
  which materialises every feature.
- **`GeoPackage::open_read_only_lenient`**, read-only and tolerant at once. The
  files most worth inspecting are the ones something is wrong with, and
  inspecting one should not need write access to it.
- **`Display` for `Finding`, `Severity`, `GpkgVersion`, `OpenWarning`,
  `SpatialIndexStatus`, `LayerKind`, `ExtensionSupport` and `ExtensionScope`**,
  so a consumer printing one does not have to match on it. Each also gains an
  `as_str` where the rendering is a fixed word.
- **Row-at-a-time writes in the C ABI**: `gpkg_layer_writer` returns a
  `gpkg_writer_t` with `gpkg_writer_insert`, `gpkg_writer_update`,
  `gpkg_writer_update_column` and `gpkg_writer_delete`, finished by
  `gpkg_writer_commit` or discarded by `gpkg_writer_free`. Until now features
  crossed only as Arrow, which appends, so a C consumer could load a file but
  never edit one.

  Values cross as `gpkg_value_t`, a tag and a union mirroring `ValueRef`, with
  text and binary borrowed from the caller for the duration of the call. Dates
  cross as `gpkg_date_t` and `gpkg_datetime_t` rather than as text, so that an
  impossible date is refused at the boundary rather than binding as text and
  skipping the check the crate makes before writing one. Geometry crosses as
  WKB and is stored as it arrives, so a curve survives a write.

  A feature id is passed as a pointer, NULL to have one assigned, because every
  `int64_t` is a legal id and no sentinel would do.
- **`FeatureWriter::update_wkb`**, the counterpart of `insert_wkb`. `update`
  takes a `GeometryTrait`, which a curve has no representation for, so
  replacing a circular string previously meant deleting the row and inserting
  it again. This is also what the C ABI's update is built on.
- **`gpkg_begin`, `gpkg_commit` and `gpkg_rollback` in the C ABI**, with
  `gpkg_in_transaction` to ask the state without provoking an error. These were
  withheld until now because a C consumer who began a transaction and then wrote
  anything got "cannot start a transaction within a transaction" from the write.
  Each refuses the state it cannot honour, a second begin or an unbalanced
  commit or rollback, with `GPKG_STATUS_INVALID_ARGUMENT` and a message saying
  which.

### Changed

- **Every write path joins a transaction the caller has already begun**, rather
  than failing. SQLite does not nest transactions, so a caller who opened one on
  `GeoPackage::connection()` and then used the ordinary API previously got
  "cannot start a transaction within a transaction". `Layer::extent` has always
  inherited instead; every write path now does, which is what makes the C
  transaction calls above possible.

  Three consequences for a caller who does open one, and none at all for a
  caller who does not:

  - **`FeatureWriter::commit` and `TileWriter::commit` stage rather than
    commit.** They still flush `gpkg_contents` (`last_change`, and the bounding
    box when a geometry was written), and still report success, but the durable
    commit is the caller's to issue.
  - **Dropping a writer without committing rolls nothing back**, so an error
    part-way through leaves what preceded it staged for the caller to discard.
  - **`Layer::write_all`'s `batch_size` stops bounding transactions**, because
    every batch belongs to the caller's. An error part-way then leaves every row
    staged rather than some of them committed, which is the same all-or-nothing
    a `batch_size` of `0` gives.

  `GeoPackage::create` is the one write path that still opens its transaction
  outright, since it opens its own connection and no caller can hold a
  transaction on it.

- **A core-typed container holding a non-linear member says so**, rather than
  reporting a malformed geometry. A `GEOMETRYCOLLECTION` carrying a
  `CIRCULARSTRING` cannot be written: which reader a body takes is decided from
  its own type code, so a core-typed container reaches the `wkb` reader, which
  cannot read the member. The body is well formed, and the message used to say
  it was not. `GeometryError::NonLinearMember` now names both types. A body
  that is genuinely malformed still reports as one.

- **Writing a container geometry registers its member types**, not only the
  type its column declares. A `MULTICURVE` column holding `CIRCULARSTRING`s
  needs a `gpkg_geom_CIRCULARSTRING` row as well as a `gpkg_geom_MULTICURVE`
  one (Annex F.1 Requirement 67), and a member type is visible only in the
  bytes: `create_layer` is told the column's type and nothing else. GDAL writes
  both rows, and until now this crate wrote one, so a file it produced
  under-declared what it contained.

  The walk that computes a curve's envelope now records the non-linear types it
  passes at every nesting depth, so a `MULTISURFACE` holding a `CURVEPOLYGON`
  whose ring is a `CIRCULARSTRING` registers all three. `FeatureWriter`
  accumulates them across the rows it writes and registers what is missing when
  it flushes, so a large write costs one registration pass rather than one
  lookup per row, and a writer dropped without committing registers nothing.
  Only `insert_wkb` and `update_wkb` can contribute: a `GeometryTrait` has no
  non-linear representation to offer.

- **Tile, geometry and Arrow failures reach C as a category rather than as
  `GPKG_STATUS_OTHER`.** `Error::Tile`, `Error::Core` and `Error::Arrow` each
  carry an error enum of their own, and the status mapping stopped at the
  outermost variant, so everything underneath arrived uncategorised: a tile
  written off its grid, a malformed geometry, a bad GPB header, a stream that
  failed part-way. The classification now follows the wrapping down to the
  variant that says what happened, and every variant of `geopackage::Error` is
  now classified. The messages are unchanged.

  For tiles: an address outside the grid, bytes that are not a readable image
  and an unusable zoom range are `GPKG_STATUS_INVALID_ARGUMENT`; a pyramid that
  breaks one of the spec's consistency rules, and a payload whose dimensions are
  not the ones its zoom level declares, are `GPKG_STATUS_CONSTRAINT`; an XYZ
  conversion asked for on a grid that is not the web mercator quad is
  `GPKG_STATUS_UNSUPPORTED`.

  For geometries: a body that cannot be read as ISO WKB, a GPB blob that is
  truncated or has the wrong magic, and an identifier that cannot be quoted
  are `GPKG_STATUS_INVALID_ARGUMENT`; a GPB version this library does not
  implement, and a well-formed body this library cannot write, are
  `GPKG_STATUS_UNSUPPORTED`. The distinction that matters is the last one: a
  `GEOMETRYCOLLECTION` holding a `CIRCULARSTRING` is refused for what it is
  rather than for anything wrong with its bytes, and reporting that as an
  invalid argument would send a caller looking for a fault that is not there.

  For Arrow: a schema that does not fit, a value that will not convert and a
  batch that does not survive the C Data Interface are
  `GPKG_STATUS_INVALID_ARGUMENT`. An `ArrowError` wrapping one of this library's
  own errors, which is how one survives a stream boundary, is classified by the
  error inside it, so piping a stream from this library into
  `gpkg_layer_write_arrow` does not flatten a category that was already known.
  `ArrowError` is not `#[non_exhaustive]`, so the match names only the variants
  these paths produce and leaves the rest to `GPKG_STATUS_OTHER` rather than
  breaking on an `arrow-rs` bump.

- **`gpkg_close`'s refusal names every kind of handle that can hold it open.**
  It counted layers, tile pyramids, writers and Arrow streams alike but said
  "layer handle(s)" and named only `gpkg_layer_free`, which left a caller
  holding a pyramid looking for a layer they had already freed. Message only.

- **`gpkg_zoom_other` and `gpkg_webp` are Annex F.6 and F.7**, not F.4 and
  F.5, which is what their constants' documentation claimed. Annex F numbers
  the extensions in the order the annex includes them, and the two removed in
  2016 still occupy their places in that sequence. Documentation only.

- **`gpkg_extensions` rows are written in one place**
  (`geopackage::extensions`), rather than by each extension's own module.
  Behaviour is unchanged.

## [0.5.0] - 2026-07-26

### Added

- **Column projection: `Layer::with_columns` and `Layer::without_geometry`.**
  A read used to fetch every column and copy the geometry into every row
  whether or not anything looked at it, which on a geometry-heavy layer is
  most of the cost of an attribute scan: 5,000 rows carrying 1,000-vertex
  linestrings, reading one integer, went from 15.7 ms to 4.2 ms, against a
  3.8 ms floor for the same query in raw SQL with no `Feature` built at all.
  Columns come back in the table's order however they are named, so this
  selects rather than reorders; the feature id is always present; and an
  unknown name is rejected by `with_columns` rather than quietly selecting
  nothing.

  A projection is a read concern. `Layer::writer` on a projected handle still
  writes the layer's whole column list, so a partial row cannot be inserted by
  accident, and a bounding-box query still reads each candidate's geometry to
  filter exactly, it simply does not carry it into the feature.
- **`Feature::has_column` and `Feature::has_geometry_column`**, and
  **`Error::GeometryNotProjected`**. `Feature::value` already distinguished a
  NULL cell (`Some(ValueRef::Null)`) from an absent one (`None`), but
  `Feature::geometry` could not tell a NULL geometry from one a projection
  dropped, since both would be `Ok(None)`. The projected case is now an error
  instead. A layer with no geometry column at all is unaffected: nothing was
  projected away there, so it answers `Ok(None)` as it always has.

## [0.4.0] - 2026-07-26

### Changed

- **Every connection this crate opens gets a five second busy timeout.** None
  was set before, so SQLite's default of zero applied and any lock another
  connection held turned an ordinary write into an immediate `SQLITE_BUSY`. For
  a format whose concurrency story is one writer and many readers, that made
  every write path fail on the first attempt against a cooperating process.
  Set through the new `OpenOptions::busy_timeout`, defaulting to
  `DEFAULT_BUSY_TIMEOUT`, and applied to read-only connections too, since a
  reader can meet a writer's lock under a rollback journal. A caller-supplied
  connection keeps whatever it has unless it asks, on the same principle that
  leaves its journal mode alone. This is the whole of the crate's retry policy,
  deliberately: SQLite bypasses the wait entirely for a read-to-write upgrade
  deadlock and for a stale WAL snapshot, so a retry loop above it would only
  spin before failing anyway.
- **`FeatureWriter` no longer records a bounding box it cannot vouch for.** A
  GeoPackage may carry a NULL `gpkg_contents` extent, which is spec-legal and
  which GDAL itself writes in some paths. Opening such a layer and inserting one
  feature used to record a box covering only that feature, excluding every row
  already there: an honest "unknown" replaced by a confidently wrong value, and
  a wrong extent is the worst of the three states, because GDAL and QGIS both
  return a well-ordered box verbatim and never recompute it. The test is not
  whether the recorded box is absent but whether the table already contains
  rows: absent over an empty table means the fold is the whole content and is
  exact, absent over a populated one means it is only a lower bound. An inverted
  box now reads as absent, as GDAL reads it, rather than being grown from.
- **`Layer::extent` records what it had to measure**, so reading the extent of a
  file whose recorded bounds are unusable changes that file's contents and
  modification time. This mirrors GDAL, whose `GetExtent` persists through
  `SaveExtent` on any dataset open for update, and it means a file improves by
  being read rather than staying wrong for every later reader. Nothing is
  written when the recorded box is usable, nor on a read-only connection, nor
  when there is nothing to measure and the bounds are already NULL. Open
  read-only, or read `GeoPackage::contents`, for the recorded values without
  measuring or writing anything.

### Added

- **`Layer::extent` and `Layer::recompute_extent`.** The first returns the
  recorded `gpkg_contents` bounds when they are usable and otherwise measures
  the geometries; the second measures unconditionally and records the result,
  the equivalent of GDAL's `RECOMPUTE EXTENT ON`. A layer with nothing to
  measure has its bounds set to NULL rather than to anything invented, which is
  what makes a reader compute the extent for itself. Both measure the
  geometries exactly rather than taking the RTree's outward-rounded word for
  what the layer contains.
- **`FeatureWriter::update_columns` and `update_column`**, which update named
  value columns and leave the rest of the row, and the geometry, untouched.
  `update_row` sets every value column, so a caller recomputing one had to
  restate the others. Modelled on GDAL's `OGRLayer::UpdateFeature` (RFC 93);
  the statement is held and keyed on the column names, so a loop recomputing
  the same column prepares once. Naming a column twice is
  `Error::DuplicateUpdateColumn` rather than SQLite's silent last-wins.
- **`Layer::audit_spatial_index`, `SpatialIndexAudit` and
  `Layer::rebuild_spatial_index`.** `spatial_index_status` derives everything
  from structure, whether the virtual table and the right triggers exist, and
  `repair_spatial_index` inherited that blind spot: it returned without reading
  a row whenever the structure was current. An index populated partially, not at
  all, or holding entries for since-deleted rows could therefore be neither
  detected nor fixed. The audit reads the geometries and reports how many rows
  should be indexed against how many entries are missing, extra, or present but
  not covering their geometry; the rebuild does unconditionally what the repair
  does only when the structure is wrong.
- **`OpenOptions::busy_timeout` and `DEFAULT_BUSY_TIMEOUT`**; see above.
- **`Error::ExtentPersist`**, when a measured extent could not be recorded for a
  reason other than another connection holding a lock. It includes the
  measurement, so the answer is not lost with the failure. Lock contention does
  not produce it: a concurrent writer means the measurement describes a layer
  changing underneath it, so the file keeps what it had and the measurement is
  returned.
- **A "What writes, and when" table in the crate documentation**, tabulating
  every call by whether it writes to the file and what it does on a read-only
  connection, with the failure causes beneath it. Three calls do not divide
  cleanly into reads and writes and the names do not say so: `Layer::extent`
  records what it had to measure, `repair_spatial_index` writes only when there
  is something to repair, and `Layer::writer` opens without writing at all,
  because `BEGIN DEFERRED` takes no lock, so its first failure lands on the
  first row. Pinned by tests.
- **`scripts/run_gdal_validator.sh`**, running `gdal driver gpkg validate`
  (GDAL 3.13+) or the `osgeo_utils.samples.validate_gpkg` script it wraps. It
  is the only one of the three validators this repo uses that checks the
  `gpkg_contents.last_change` format. Note the false positive documented in its
  header: the empty-geometry check reads the GPB empty flag from the wrong bit
  and rejects any layer holding an empty geometry, including files GDAL itself
  writes.

### Performance

Allocation counts are exact, from a counting global allocator over a 2,000-row
fixture.

- **Insert, update and delete cost no allocation a row**, at any column count.
  The writer built its `UPDATE` and `DELETE` statement text on every call, which
  scaled with the layer's width at 10 allocations a row on three value columns
  and 30 on twelve, and then looked the statement up in the connection's cache
  for one more. It now keeps every statement it can issue, prepared once at
  construction from the connection rather than from its transaction, so it stays
  a plain struct rather than a self-referential one.
- **A scan that recomputes one column costs 2 allocations a row**, down from 12,
  the remainder being the owned `Feature` on the read side.

## [0.3.0] - 2026-07-26

### Changed

- **A layer's value columns no longer include the primary key.** The read path
  counted the key among a row's values while the write path excluded it, so the
  two sides of the API disagreed about what a row's values were: feeding a
  feature's values straight into a writer for an identically-shaped layer
  compiled and then failed at run time with `ValueCountMismatch`, and the caller
  had to know to strip the key by name. The key is reached through
  `Feature::fid`, as it always was, and GDAL draws the same line between a
  feature id and its fields. `Feature::value("fid")` is now `None`,
  `Feature::get` indices shift by one on a layer with a named primary key, and
  `Feature::columns` no longer lists it. As a side effect every query stopped
  selecting the key twice.
- **`Feature` hands out `ValueRef<'_>` rather than `&Value`.** A feature used to
  be a `Vec<Value>` plus a `String` or `Vec<u8>` for every text and blob cell:
  seven allocations a row on a thirteen-column layer with four text columns and
  a blob. Its geometry and every variable-length cell now sit end to end in one
  buffer with a range recorded per value, which is two allocations a row
  whatever the row's width, so there is no longer a `Value` inside a feature to
  lend out. `Feature::value`, `get`, `values` and `iter` return the new borrowed
  type; `values` returns an iterator rather than a slice. `ValueRef::to_value`,
  or `Value::from`, gives an owned value where one is needed.
- **The write path takes borrowed values.** `FeatureWriter::insert`,
  `insert_row`, `update` and `update_row`, and `Layer::select` and
  `cursor_select`, take `&[ValueRef<'_>]`. Nothing in the implementation needed
  ownership: bindings were already made by reference out of the `Value` they
  were given, so the owned signature only forced callers to build values they
  then handed straight over. A row read from one layer now binds into another
  without its text and blob cells being copied, and a literal parameter needs no
  allocation. `NewFeature` keeps `Vec<Value>`, because `write_all` consumes an
  iterator whose items must outlive any single call, which is the rule the API
  now follows: borrowed where a value need not outlive the call, owned where it
  must.

### Added

- **`ValueRef<'a>`**, the borrowed counterpart of `Value`, with `to_value`,
  `is_null`, and an accessor per variant (`as_str`, `as_blob`, `as_bool`,
  `as_i64`, `as_f64`, `as_date`, `as_datetime`). None of them converts between
  variants: what a cell reads as is driven by its column's declared type, not by
  its contents, so an `INTEGER` column holding `0` reads as `Integer` and stays
  that way under `as_bool`. `From` converts in both directions, and a `ValueRef`
  compares directly against a `Value`.
- **`gpb::header_len` and `gpb::encode_header_into`** in `geopackage-core`, so a
  caller can size a blob for a GPB header and its WKB body together and append
  both into one allocation. `encode_header` is unchanged.

### Performance

Allocation counts below are exact, from a counting global allocator over a
200,000-row fixture of thirteen attribute columns. Wall-clock effects on these
paths are mostly smaller than the run-to-run spread of the machine they were
measured on, so they are not quoted here; see
`roadmap/benchmarks/2026-07-25-real-datasets.md` for the dataset timings and
their caveats.

- **The materialising read is 40 allocations a row lighter.** `Layer::execute`
  rebuilt its per-row context inside the row loop, cloning the table name, the
  geometry column and the whole column list for every feature returned: 40
  allocations a row against 8 for the same work through `cursor`. It is built
  once per query, as the cursor path already did.
- **A feature is two allocations rather than seven** on that fixture, from the
  buffer described above, and one fewer again after `DATE` and `DATETIME` cells
  stopped being copied into a `String` only to be parsed and dropped.
- **The bulk index build no longer duplicates its entry set.** The gate built a
  `HashMap` of every `(fid, envelope)` pair to remove entries as it scanned;
  it now sorts and binary-searches the vector it already owns. The packer
  collected leaf cells and then drained them into a second keyed vector, and
  allocated a blob per node and a cell vector per leaf; those are one pass and
  two reused buffers. Transient bytes over 200,000 rows fall from 52 MB to
  25 MB, and peak resident memory over 11.5M rows from about 1246 MB to about
  1148 MB, medians of three runs each.
- **The write paths bind by reference.** Every insert and update deep-copied
  each text and blob cell before handing it to SQLite; each also collected a
  bindings vector per row, and the columnar path collected a second one. The
  scalar write is 4.08 allocations a row before and 2.04 after, the columnar
  7.08 and 5.04. Each GPB blob is now sized for its header and body together
  rather than being grown once per geometry, which removes a reallocation a row.

### Fixed

- **`Feature::geometry_bytes` and the value accessors no longer disagree with
  the writer about the primary key**, as described under Changed. The
  round-trip is now covered by a test.
- **The bulk index gate rejects an index whose stored bounds exclude the
  geometry they index.** The existing fault test deleted a row, which the row
  count caught before any bounds were compared, so the comparison itself was
  never exercised.

## [0.2.0] - 2026-07-25

### Added

- **A ceiling on the geometry bytes one Arrow batch may hold**
  (`ArrowReadOptions::max_batch_bytes`, with `DEFAULT_MAX_BATCH_BYTES` and
  `default_max_batch_bytes`). The geometry column is Arrow `Binary`, whose
  offsets are `i32`, so one batch cannot address more than 2 GB of WKB. At the
  default 65,536 rows that needs only 32 KB of geometry per feature, which large
  polygons exceed. A batch that would cross the ceiling is emitted short and the
  rows that did not fit begin the next one, on both the single-threaded and
  threaded paths. The default follows GDAL in taking `min(INT32_MAX, RAM / 4)`.
- **Columnar read and write through Apache Arrow, behind a new `arrow`
  feature.** `Layer::read_arrow` returns an `ArrowBatches`, which implements
  `RecordBatchReader`; `Layer::write_arrow` writes record batches back through
  the same batching, bulk-index decision and transaction handling as
  `write_all`. Attribute columns follow a documented type mapping, and the
  geometry column is WKB carrying the `geoarrow.wkb` extension name, which costs
  nothing because a GPB body already is ISO WKB.

  Reads are threaded by default: `min(4, available parallelism)` workers, each
  with its own read-only connection over a disjoint primary-key range, with
  batches still arriving in key order. 259.5ms at the default against 529.6ms
  pinned to one thread over the same file. The threaded path declines to the
  single-threaded one rather than failing when its conditions do not hold: an
  in-memory database, a primary key with gaps, or fewer than two batches of
  rows. `ArrowReadOptions` sets the rows per batch (`DEFAULT_BATCH_SIZE`,
  65,536) and the thread count, where `1` reads on the calling thread.

  Neither direction goes through `Feature` or `Value`. Arrays are built from the
  statement's column values inside a SQLite aggregate function, and a row being
  written binds straight out of the Arrow buffers. That is a constraint on the
  implementation rather than an optimisation of it: GDAL measured its generic
  Arrow path, which does materialise a row, as slower than the row API it wraps.

  `Layer::arrow_schema` and `TableSchemaBuilder::from_arrow_schema` are the two
  directions of the type mapping, so a layer can be copied into a new file
  without its schema being restated; `TableSchemaBuilder::primary_key_name` is
  public for the same reason. New error variants: `Error::Arrow`,
  `Error::ArrowValueMismatch` and `Error::UnsupportedArrowType`.

- **EPSG codes outside the vendored WKT1 subset now register.**
  `GeoPackage::add_epsg_srs` refused anything the vendored subset did not carry.
  It now falls back to the EPSG registry, and a code with no WKT1 form at all,
  such as the geographic 3D EPSG:4979, is written as WKT2 into the
  `definition_12_063` column of the `gpkg_crs_wkt_1_1` extension, with
  `definition` holding the literal `undefined`. That is what the spec and GDAL
  both do for these codes; GDAL reads such a layer back as geographic 3D and
  normalises the WKT2 to a string identical to its own.

  Adding the extension columns, backfilling WKT2 for rows already present and
  inserting the new row share one transaction, so a failure leaves the file as it
  was rather than half-carrying an extension. Only a code in neither the subset
  nor the registry is still `Error::UnknownEpsgCode` ([#23]).

- **`geopackage-core` primitives the columnar paths needed, useful on their
  own.** `gpb::body_offset` gives a blob's WKB body offset without decoding the
  envelope. `geometry::encode_gpb_from_wkb` and `EncodedGpb` put a GPB header in
  front of bytes that are already ISO WKB, rather than parsing a geometry and
  serialising it straight back out; the body is still parsed, because the
  envelope has to be computed and because parsing is what rejects a body that is
  not ISO WKB, such as PostGIS EWKB. `Date::days_since_epoch`,
  `DateTime::micros_since_epoch` and their inverses give callers the boundary
  conversion the `datetime` module docs recommend without their having to take a
  datetime crate ([#24]).

- **`StorageStrictness`, controlling the two `Value` conversion leniencies.** A
  `BOOLEAN` column holding an integer other than 0 or 1, and an integer reaching
  a `FLOAT`/`DOUBLE` column, are both readable as their declared type and both
  non-conformant. `ConversionOptions::storage` now decides which of those facts
  wins. `StorageStrictness::Lenient` is the default and behaves as before;
  `Strict` reports `Error::NonBooleanInteger` (a new variant) for the first and
  `Error::ValueTypeMismatch` for the second. `ConversionOptions::with_datetime`
  and `with_storage` set the two axes independently ([#1]).

### Changed

- **GeoArrow CRS metadata is PROJJSON**, which is the form that specification
  prefers; it says an authority code "should only be used as a last resort",
  because it leaves the reader to resolve the code against a registry it may not
  have. An `EPSG:<code>` string remains the fallback for a code the registry
  does not know.

  Reading it back is a JSON parse rather than a scan for the first code. A CRS
  object nests identifiers for its coordinate system, datum and ellipsoid, and
  in EPSG:4326 the first to appear is 6422, the ellipsoidal coordinate system;
  only the top-level identifier names the CRS. The reader therefore also accepts
  PROJJSON written by other producers, which the earlier substring match could
  not ([#23]).

- **Calendar arithmetic is deferred to [jiff](https://docs.rs/jiff).** `Date`
  validates against jiff's calendar instead of carrying its own
  `days_in_month`/`is_leap_year`, and the new epoch conversions replace four
  hand-rolled implementations that had accumulated in the columnar path. The
  0-9999 year bound stays, since it comes from the spec's four-digit text form
  rather than from the calendar.

  jiff is configured with no timezone database at all: a GeoPackage `DATETIME`
  is UTC by definition and this workspace transforms neither coordinates nor
  times, so none of the `tz-*` or `tzdb-*` features are wanted. Measured at
  about 1.2 KB on a release binary, because only the entry points used survive
  dead-code elimination. No jiff type appears in any signature, so a jiff major
  version is not a breaking change here, and which text forms are accepted on
  read and written back is unchanged ([#24]).

- **The scalar write path is faster.** `FeatureWriter` composed its `INSERT`
  statement on every call: for a fifteen-column table roughly seventeen
  allocations per row, to produce one of four fixed strings. The four are now
  built once per writer and indexed by whether the row has an explicit id and
  whether it has a geometry. 22.6% off an unindexed point write and 16.0% off a
  bulk one, measured at the same row count. This cost has been in the released
  write path since that path existed; it was found by asking what remained once
  the columnar-specific candidates were gone.

- **`create_layer` now builds a spatial index by default** ([#26]). Previously a
  feature layer came back unindexed and the caller asked for an index
  separately. Decline it with `TableSchemaBuilder::spatial_index(false)`.

  This changes the bytes a file gets: an indexed layer has the
  `rtree_<table>_<column>` virtual table, its shadow tables, the GeoPackage 1.4
  trigger set and a `gpkg_extensions` row. All of that is spec-legal and is what
  `ogr2ogr` produces, but it is a change rather than an improvement in disguise.

  The reasoning: every other implementation indexes by default, and without an
  index `Layer::features_in` still answers correctly by falling back to a full
  scan, so the absence is invisible until someone profiles it. Building it at
  layer-creation time also makes it empty, which is the state that lets a
  subsequent large `write_all` or `write_arrow` fill it in one bulk pass instead
  of row by row through the triggers, so the default arrangement is also the fast
  one.

  Attribute tables are unaffected, having no geometry column.

  The table and its index are created in one transaction, so a failure building
  the index leaves nothing behind rather than a registered feature table with no
  index for the caller to notice and clean up.

- **`ConversionOptions::strict()` is now strict on both axes**, so it is no
  longer the same value as `ConversionOptions::default()`. `default()` is
  unchanged in behaviour: strict `DATETIME` parsing with lenient value reading.
  A caller who wants only strict `DATETIME` parsing wants `default()`. `Layer`
  seeds itself from `default()`, so feature reads are unaffected ([#1]).

- **`write_all` reaches the bulk index path for streaming sources.** The size of
  a write was taken from `Iterator::size_hint`, whose lower bound is 0 for most
  iterators not backed by a collection, so such a write stayed on the per-row
  triggered path however large it turned out to be unless the caller passed
  `always_bulk`. Where the hint cannot settle the question, rows are now buffered
  up to `bulk_threshold` to settle it, which is bounded by the threshold and
  never by the length of the input. Sized sources are unaffected ([#17]).

- **A bulk `write_all` normalises the trigger set it reinstalls**, which it has
  always done but now does in more cases. The path drops whatever RTree triggers
  a file has and reinstalls the GeoPackage 1.4 set, so a file written against
  a pre-1.4 trigger generation comes out with 1.4 triggers. That was previously
  reachable only for a fresh bulk load into an empty index; it now also follows a
  large write into a populated index, or one from a source that does not
  advertise its length ([#17]).

- **The index is rebuilt or appended to, decided after the write.** A bulk
  `write_all` used to choose between rebuilding the index and leaving it to the
  triggers before writing a row, from that same lower bound. It now writes the
  rows first and chooses with both counts exact. A write too small to be worth a
  rebuild adds its entries to the existing index directly, running the statement
  the `_insert` trigger would have run over the envelopes computed during
  encoding, rather than falling back to per-row trigger maintenance. The
  resulting index is identical to a triggered write's ([#17]).

## [0.1.2] - 2026-07-24

Performance across all three index and read paths, plus a streaming read. No
API is removed or changed; the additions are `Layer::cursor`, `cursor_in`,
`cursor_select` and the `FeatureCursor` / `FeatureStream` types they return.

### Added

- **Streaming reads.** `Layer::cursor`, `Layer::cursor_in` and
  `Layer::cursor_select` return a `FeatureCursor` whose `features()` yields a
  `FeatureStream`, holding one row at a time instead of materialising the result
  set. Over 100k features this reads in 18.8ms against 29.5ms for the
  materialising methods, with peak memory bounded by a row rather than by the
  query.

  It is two calls rather than one because rusqlite's row cursor borrows its
  `Statement`, so an iterator owning both would be self-referential, which
  `#![forbid(unsafe_code)]` rules out without a helper crate. The cursor owns
  the statement and the stream borrows it, which is the shape rusqlite itself
  uses.

  `features`, `features_in` and `select` are unchanged and remain the right
  default for layers small enough that the result set is not a problem. Both
  paths build the same `Feature`s through the same code, so they never differ
  in results ([#4]).

### Changed

- **`create_spatial_index` is about 12% faster** (1504ms to 1330ms at 1M
  points). Its entry set was built by asking SQLite for `ST_IsEmpty` plus the
  four `ST_Min`/`ST_Max` functions per row: six user-function dispatches, each
  re-fetching the blob and re-parsing the GPB header. It now reads each blob
  once and computes the envelope in Rust, borrowing the blob rather than copying
  it. Emptiness is still decided exactly as `ST_IsEmpty` decides it and the
  bounds still come from the header envelope when present, so the accumulated
  set is identical rather than merely close ([#22], thanks to @sayrer).
- **A large `write_all` into an already-populated spatial index now rebuilds it
  in bulk** rather than letting the triggers append row by row. A rebuild costs
  roughly 1.5us per row of the whole table where a triggered append costs 18 to
  40us per new row, so the rebuild wins once the new rows are more than about a
  tenth of the existing ones, which is where the threshold now sits. Appending
  100k rows to a 1M-row indexed layer goes from 2938ms to 1783ms ([#17]).

### Fixed

- The bulk build path is now covered for NULL, empty and envelope-less
  geometries. The existing test for that behaviour used default options on a
  three-row table, which is far below the bulk threshold, so it only ever
  exercised the triggered path.

## [0.1.1] - 2026-07-24

A performance and durability release. No API is removed or changed: the only
public additions are `StructuralCheck`, `DEFAULT_FILL_FACTOR` and two builder
methods on `BulkIndexOptions`, so upgrading from 0.1.0 needs no code changes.

It also includes metadata fixes that 0.1.0 could not: that release's crates.io
and docs.rs pages point at a repository URL that does not exist, and show no
README, neither of which can be corrected in place.

### Added

- `StructuralCheck` and `BulkIndexOptions::with_structural_check`, choosing how
  thoroughly the bulk-build gate checks database structure: `RtreeOnly` (the new
  default, `rtreecheck()` over the index just built) or `FullDatabase`
  (additionally a whole-database `PRAGMA integrity_check`, which is what 0.1.0
  always did).
- `DEFAULT_FILL_FACTOR` and `BulkIndexOptions::with_fill_factor`, setting the
  fraction of each RTree node filled when packing. The default of 1.0 gives the
  smallest tree and the best queries; lower it when a freshly built index will
  be appended to heavily.
- Runnable examples: `inspect`, `bulk_load`, `bbox_query` and `repair_index`.

### Changed

- **Bulk spatial-index builds are about 3.5x faster.** A 1M-point indexed
  `write_all` goes from 7.31s to roughly 2.08s. Four changes got there, in
  decreasing order of effect: the RTree is now constructed directly and its
  shadow tables written, rather than every entry being inserted into a scratch
  index and copied ([#20]); `%_rowid` rows are inserted in feature-id order
  rather than tree order, since that table is keyed by feature id and inserting
  in Hilbert order paid a page split per row; the gate uses `rtreecheck()` on
  the new index instead of a whole-database `integrity_check` ([#16]); and
  `write_all` reuses the envelopes it computed while encoding instead of
  re-deriving them with an `ST_*` scan.
- Measured like for like, both implementations building an index over the same
  rows of the same file, this is level with GDAL: 8% slower on uniformly spread
  points and 9% faster on clustered points, while running a verification pass
  GDAL has no equivalent of and producing a tree a third smaller for the same
  query latency. Queries are unaffected or slightly faster than 0.1.0.
- **A bulk `write_all` is now atomic.** Dropping the RTree triggers, every row
  insert, the `gpkg_contents` flush, the index rebuild and reinstalling the
  triggers all commit together, so a crash or error part-way through leaves the
  file exactly as it was. In 0.1.0 the rows committed before the index was
  rebuilt, and a crash in between left a `Stale` index needing
  `repair_spatial_index()`. That split was forced by an `ATTACH`ed scratch
  database, which is now gone ([#15]).
- The bulk-build gate is a large share of a build: roughly 45%, about 745ms of a
  1593ms build at 1M points, split between checking the written index against
  the input and `rtreecheck`. It is why the build is level with GDAL rather than
  ahead of it. The check stays, because the RTree is written by hand into a
  format SQLite does not document as an interface; whether it should become
  optional is a question for 1.0.
- Peak memory during a bulk build is lower: the tree is streamed into the shadow
  tables as it is built rather than assembled whole in memory first.

### Fixed

- Both crates now render their README on crates.io. 0.1.0 showed none.
- The `repository` URL now points at the real repository rather than at
  `github.com/georust/geopackage`, which does not exist.
- The crate documentation now states the untrusted-input limitation ([#3]) that
  0.1.0 shipped with but did not mention: the `wkb` 0.9.2 reader pre-allocates
  from unbounded element counts, so a malformed geometry can drive a very large
  allocation. Still unfixed upstream, so it remains a known limitation here: do
  not parse GeoPackage files from untrusted sources.

## [0.1.0] - 2026-07-24

First release: the GeoPackage 1.4 read path (M1) and write path with
spec-correct spatial indexing (M2), across the `geopackage-core` and
`geopackage` crates.

### Added

- **Container.** Create and open with pragma and schema validation
  (`GeoPackage::create`, `open`, `open_read_only`, `from_connection`);
  `open_lenient` tolerates legacy and lightly malformed files, collecting typed
  `OpenWarning`s instead of failing. The `ST_*` SQL functions required by the
  spatial-index triggers are registered on every connection.
- **Read path.** Layer enumeration and typed `Layer` handles
  (`layers`, `layer`, `attributes`); `Layer::features` iterating owned
  `Feature`s with by-name and by-index value access and lazy geometry parsing;
  `Layer::features_in` bounding-box queries, RTree-accelerated where an index
  exists and property-tested identical to a full scan; `Layer::select` for a
  caller-supplied `WHERE` clause.
- **Write path.** `TableSchemaBuilder` with `create_layer` /
  `create_attributes_table` emitting user-table DDL and catalogue rows in one
  transaction; `Layer::writer` returning a transaction-owning `FeatureWriter`
  with `insert`/`update`/`delete` over any `impl GeometryTrait<T = f64>`;
  batched `Layer::write_all`; `gpkg_contents` `last_change` and bounding-box
  maintenance on commit; DATETIME serialisation in the strict 1.4 format.
- **Spatial index.** `create_spatial_index`, `drop_spatial_index`,
  `has_spatial_index` and `repair_spatial_index` over the GeoPackage 1.4
  trigger set (`update5`/`update6`/`update7`), with pre-1.4 and mixed
  generations detected and repairable rather than silently mixed. The bulk
  shadow-table build (`BulkIndexOptions`) accelerates fresh index construction,
  gated by a bijection/containment check plus `PRAGMA integrity_check` with an
  automatic fallback to the triggered path on any anomaly.
  `Layer::spatial_index_status` reports `Absent`/`Current`/`Legacy`/`Stale`, and
  `repair_spatial_index` recovers a `Stale` index left by a crash mid-bulk-build.
- **Durability.** `OpenOptions` with typed `JournalMode` and `Synchronous`
  enums; WAL is opt-in, and a handle that opted into it checkpoints and resets
  the file to `DELETE` on `close` and on drop, so a handed-over `.gpkg` has
  no `-wal`/`-shm` sidecars.
- **`geopackage-core`.** No-IO spec layer: GPB header codec, column and geometry
  type vocabulary, `DATE`/`DATETIME` parsing, normative DDL and
  `gpkg_spatial_ref_sys` seed rows, version-aware RTree trigger SQL,
  `application_id`/`user_version` handling, and SQL identifier quoting.

### Validation

- OGC `ets-gpkg12`: 40 passed, 71 not applicable, 1 failed. The failure's regex
  hard-codes the GeoPackage 1.2 `update1` trigger and rejects the correct 1.4
  set. No 1.3/1.4 ETS exists; the 1.4 trigger semantics are covered by a manual
  checklist.
- PDOK `geopackage-validator` 0.14.4: 21 checks, clean but for two advisory
  findings on deliberate choices (a mixed-SRS test file, an intentional Z layer).
- GDAL round-trip: geometry WKB bodies and every attribute value byte-identical
  after an `ogr2ogr` copy; `ogrinfo` reads all layers cleanly.
- Fixture corpus covering GDAL-written, QGIS-written and raw-SQLite files, plus
  property tests proving the RTree matches a full-scan rebuild after arbitrary
  write sequences on both build paths.

### Known limitations

- The `wkb` 0.9.2 reader pre-allocates from unbounded element counts, so a
  malformed geometry can drive a multi-gigabyte allocation; do not parse
  untrusted files with this release ([#3]).
- Bulk indexed writes are roughly 3-4x slower than an indexed `ogr2ogr` copy at
  1M rows ([#15], [#16]). The cost attributed here at release time was wrong:
  profiling afterwards put 4.61s of the 7.26s in the scratch RTree build, not in
  the gate's `integrity_check` (0.97s) or the `ST_*` envelope scan (0.26s). Much
  of this is addressed in 0.1.1; the remainder is [#20].
- Non-linear curve types cannot have envelopes computed and so cannot be
  inserted into an indexed table ([#5]).
- Feature iteration materialises the result set rather than streaming ([#4]).

[Unreleased]: https://github.com/urschrei/geopackage/compare/v0.15.0...HEAD
[0.15.0]: https://github.com/urschrei/geopackage/compare/v0.14.5...v0.15.0
[0.14.5]: https://github.com/urschrei/geopackage/compare/v0.14.4...v0.14.5
[0.14.4]: https://github.com/urschrei/geopackage/compare/v0.14.3...v0.14.4
[0.14.3]: https://github.com/urschrei/geopackage/compare/v0.14.2...v0.14.3
[0.14.2]: https://github.com/urschrei/geopackage/compare/v0.14.1...v0.14.2
[0.14.1]: https://github.com/urschrei/geopackage/compare/v0.14.0...v0.14.1
[0.14.0]: https://github.com/urschrei/geopackage/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/urschrei/geopackage/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/urschrei/geopackage/compare/v0.11.2...v0.12.0
[0.11.2]: https://github.com/urschrei/geopackage/compare/v0.11.1...v0.11.2
[0.11.1]: https://github.com/urschrei/geopackage/compare/v0.11.0...v0.11.1
[0.11.0]: https://github.com/urschrei/geopackage/compare/v0.10.2...v0.11.0
[0.10.2]: https://github.com/urschrei/geopackage/compare/v0.10.1...v0.10.2
[0.10.1]: https://github.com/urschrei/geopackage/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/urschrei/geopackage/compare/v0.9.1...v0.10.0
[0.9.1]: https://github.com/urschrei/geopackage/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/urschrei/geopackage/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/urschrei/geopackage/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/urschrei/geopackage/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/urschrei/geopackage/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/urschrei/geopackage/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/urschrei/geopackage/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/urschrei/geopackage/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/urschrei/geopackage/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/urschrei/geopackage/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/urschrei/geopackage/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/urschrei/geopackage/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/urschrei/geopackage/releases/tag/v0.1.0
[#1]: https://github.com/urschrei/geopackage/issues/1
[#26]: https://github.com/urschrei/geopackage/issues/26
[#3]: https://github.com/urschrei/geopackage/issues/3
[#4]: https://github.com/urschrei/geopackage/issues/4
[#5]: https://github.com/urschrei/geopackage/issues/5
[#15]: https://github.com/urschrei/geopackage/issues/15
[#16]: https://github.com/urschrei/geopackage/issues/16
[#17]: https://github.com/urschrei/geopackage/issues/17
[#20]: https://github.com/urschrei/geopackage/issues/20
[#22]: https://github.com/urschrei/geopackage/pull/22
[#23]: https://github.com/urschrei/geopackage/issues/23
[#24]: https://github.com/urschrei/geopackage/issues/24
