# How to repair a file's spatial indexes

An index in a file you receive may be maintained by a pre-1.4 trigger set, or
may have lost some or all of its triggers. Bounding-box reads use a full scan
when an index has lost triggers. A complete pre-1.4 set is still used, but
corrupts the index under `UPSERT`. This guide shows you how to repair it.

The library rewrites a trigger set only when you ask.

## From the shell

To repair every affected layer in a file:

```console
$ gpkg repair places.gpkg
points: legacy trigger set index repaired to the 1.4 trigger set
```

To repair one named layer, add its name:

```console
$ gpkg repair places.gpkg points
```

If nothing needs repairing, the command says so and exits zero:

```console
$ gpkg repair places.gpkg
nothing to repair
```

`gpkg repair` leaves an unindexed layer unchanged. To build an index, see [How
to add a spatial index to an existing layer](add-spatial-index.md).

## From Rust

Open the file read-write and leniently: a strict open can fail on a legacy
`application_id`.

```rust,no_run
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use geopackage::{GeoPackage, SpatialIndexStatus};

let gpkg = GeoPackage::open_lenient("places.gpkg")?;

for layer in gpkg.layers()? {
    if layer.geometry_column().is_none() {
        continue;
    }
    match layer.spatial_index_status()? {
        SpatialIndexStatus::Legacy | SpatialIndexStatus::Stale => {
            layer.repair_spatial_index()?;
        }
        // Current needs nothing; Absent is a choice, not a defect.
        _ => {}
    }
}
# Ok(()) }
```

`repair_spatial_index` drops every RTree trigger on the table, installs the 1.4
set, and rebuilds the index content, in one transaction. It leaves a current
index unchanged, and fails with `Error::NoSpatialIndex` when there is no index
to repair.

## If the structure is right but the contents are in doubt

`spatial_index_status` checks the structure. To check the contents, audit the
index:

```rust,no_run
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# use geopackage::GeoPackage;
# let gpkg = GeoPackage::open_lenient("places.gpkg")?;
# let layer = gpkg.layer("points")?;
let audit = layer.audit_spatial_index()?;
if !audit.is_consistent() {
    eprintln!(
        "{} missing, {} extra, {} not covering",
        audit.missing, audit.extra, audit.not_covering
    );
    layer.rebuild_spatial_index()?;
}
# Ok(()) }
```

The audit reads every geometry and leaves the file unchanged. To fix what it
finds, call `rebuild_spatial_index`.

`gpkg validate` runs the same audit across the whole file. See
[How to validate a GeoPackage and act on the findings](validate.md).

## See also

- [The spatial index: structure, contents, and the bulk
  build](../explanation/spatial-index.md) explains when repair runs, and how a
  legacy trigger set corrupts an index.
- API reference:
  [`Layer::spatial_index_status`](https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.spatial_index_status),
  [`Layer::repair_spatial_index`](https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.repair_spatial_index),
  [`Layer::audit_spatial_index`](https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.audit_spatial_index),
  [`Layer::rebuild_spatial_index`](https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.rebuild_spatial_index),
  [`SpatialIndexAudit`](https://docs.rs/geopackage/latest/geopackage/struct.SpatialIndexAudit.html).
