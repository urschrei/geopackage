# The layer extent

Every row of `gpkg_contents` has four bounding-box columns: `min_x`, `min_y`,
`max_x` and `max_y`. Much software reads them as the layer's extent, but the
standard calls them informative.

## What the spec says

The text is identical in every version from 1.2.0 to 1.4.0. The bounding box
"provides an informative bounding box of the content". Applications "may use
this bounding box as the extents of a default view". And "there are no
requirements that this bounding box be exact or represent the minimum bounding
box of the content". The columns are nullable.

The GeoPackage SWG considered adding a test that features fall inside the
recorded extent, and
[declined in 2018](https://github.com/opengeospatial/geopackage/issues/443),
because maintaining that invariant on every insert and delete is too
expensive to require of a writer.

A conformant file can therefore record an extent that is stale, too large or
too small.

## Queries ignore the recorded extent

`features_in` and `cursor_in` use the RTree index or a full scan, and test
every candidate against its exact `f64` envelope.

## When an extent is recorded

This library records an extent only when it covers the whole layer. Otherwise
it stays NULL.

The writer only grows the recorded box, so it is exact or larger than the data.
Deletes leave it unchanged.

When the stored extent is absent, NULL or inverted but the table already
contains rows, the writer leaves it unchanged. A box covering only the rows
this writer wrote would exclude every existing row.

A layer with no geometry to measure gets NULL.

A measurement is recorded only when the whole layer could be measured inside
one transaction. If another writer changes the layer first, the measurement is
returned but left unrecorded.

## Reading an extent can write one

`Layer::extent` records the extent it measures. If the stored extent is
unusable, calling it changes the file's contents and modification time.
Measured extents come from the geometries, so they are exact.

This is the only read operation in the library that writes. Later readers, in
this library or elsewhere, then find a usable extent without scanning.

A pipeline that checksums its inputs will see them change. To avoid the write,
open the file read-only, which still returns the measurement, or read
`GeoPackage::contents`, which reports the stored values.
