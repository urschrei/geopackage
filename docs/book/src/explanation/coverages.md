# Tiled gridded coverages

A GeoPackage can store two kinds of tiled raster. One is a basemap: PNG or JPEG
tiles that a renderer draws. The other is a *tiled gridded coverage*: a grid of
measurements, usually elevation, stored tile by tile in the same pyramid
structure. The two look similar on disk, but their uses are different, so this
library keeps them separate.

## What the extension adds

Coverages are an extension to the core standard, published separately as
[OGC 17-066r2](https://docs.ogc.org/is/17-066r2/17-066r2.html) and registered
in a file as `gpkg_2d_gridded_coverage`. The extension adds three things to a
tile pyramid:

- a different `gpkg_contents.data_type`: `2d-gridded-coverage`, not `tiles`;
- `gpkg_2d_gridded_coverage_ancillary`, one row for each coverage, which
  states what the samples *mean*: integer or float, the scale and offset that
  convert a stored sample to a value, the value for "no data", and the unit of
  measure;
- `gpkg_2d_gridded_tile_ancillary`, one row for each **tile**, with the scale
  and offset of that tile and, optionally, its minimum, maximum, mean and
  standard deviation.

The payload of a tile is a TIFF or a 16-bit greyscale PNG, and the extension
constrains it closely: one sample per grid cell, 32-bit float or 8, 16 or
32-bit integer samples, no compression or LZW compression, one image per file,
and no internal tiles.

## Checking a payload

The georeferencing is in `gpkg_tile_matrix_set`. A TIFF payload is plain
TIFF, not GeoTIFF: a small profile of *baseline* TIFF in which each rule
concerns a tag.

`geopackage_core::coverage::coverage_tiff` checks seven tags in the first IFD.
`coverage_png` checks `IHDR`.

## The limits of a header check

[Requirement 21](#requirement-21) applies to samples, so checking it requires a
decoder. By default, the library checks only a payload's structure.

The decoder is behind the `coverage-samples` feature, which adds the `tiff` and
`png` crates. With it, the library checks [Requirement 21](#requirement-21),
looks up values at a position, and calculates per-tile statistics. [How to read
values from a coverage](../how-to/coverage-values.md) shows each of these. The
feature is off by default, for readers that only copy or serve tiles.

The decode is in `geopackage-core`, behind a feature of the same name that
`geopackage` turns on. A coverage's samples are its data, and the rules about
them ([Requirement 21](#requirement-21), the scale and offset, `data_null`,
`grid_cell_encoding`, what the statistics columns mean) are part of the format,
which is what the core crate implements.

Without the feature, supply the four per-tile statistics yourself:

```rust,no_run
# use geopackage::core::tiles::TileCoord;
# use geopackage::{GeoPackage, TileAncillary};
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let gpkg = GeoPackage::open("dem.gpkg")?;
# let coverage = gpkg.coverage("elevation")?;
# let payload: Vec<u8> = Vec::new();
let mut writer = coverage.writer()?;
writer.put_with_ancillary(
    TileCoord::new(0, 0, 0),
    &payload,
    // Values from the code that decoded the samples. Without them, the row has
    // nulls.
    &TileAncillary::defaults().with_statistics(0.5, 96.5, 48.53, 27.99),
)?;
writer.commit()?;
# Ok(()) }
```

## Requirement 21

The extension numbers its rules, and the library's errors, findings and
documentation cite them by number. Requirement 21 of [OGC
17-066r2](https://docs.ogc.org/is/17-066r2/17-066r2.html) is the only one about
a tile's samples:

> All pixels in a tile of coverage data *SHALL* be set with a valid component
> value … Special floating point values such as NaN and Inf SHALL NOT be used.

Only `float` coverages can break it. A cell with no data stores the coverage's
`data_null` value. Many raster tools use NaN instead, so check converted tiles.

What checks it:

- `Coverage::put_tile`, `CoverageWriter::put` and
  `CoverageWriter::put_with_ancillary` check the header. The samples are your
  responsibility.
- With the `coverage-samples` feature, `CoverageWriter::put_with_statistics`
  decodes the payload and rejects a tile with a NaN or infinite sample.
- With the feature, `GeoPackage::validate` decodes every coverage tile and
  reports such a tile as a breach of Requirement 21. It skips tiles larger than
  `OpenOptions::max_decoded_samples`.
- With the feature, `Coverage::check_samples` checks one decoded tile. [How to
  read values from a
  coverage](../how-to/coverage-values.md#check-a-coverages-samples) shows it.

## Why a coverage has a separate handle

`GeoPackage::tiles` rejects a coverage, and `GeoPackage::coverage` rejects a
basemap. There are three reasons.

**Every tile has a second row**, in `gpkg_2d_gridded_tile_ancillary`
(Requirement 10). `CoverageWriter` writes and deletes both rows together.

**The payload rules differ.** A tile pyramid stores PNG, JPEG or WebP. A
coverage stores TIFF or 16-bit PNG.

**The result of a read is different.** A basemap read gives bytes for a
decoder. A coverage read gives a *value*: the stored sample, converted by two
scale and offset pairs, and compared with the null:

```rust,no_run
# use geopackage::core::tiles::TileCoord;
# use geopackage::GeoPackage;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let gpkg = GeoPackage::open_read_only("dem.gpkg")?;
let coverage = gpkg.coverage("elevation")?;
let tile = coverage.tile_ancillary(TileCoord::new(0, 0, 0))?.unwrap();

// `sample` comes from a decode of the payload: your code's, or, with the
// `coverage-samples` feature, `Coverage::samples`.
let sample = 1234.0;
if coverage.is_null(sample) {
    println!("no data here");
} else {
    println!("{} {}", coverage.value(&tile, sample),
             coverage.ancillary().uom.as_deref().unwrap_or(""));
}
# Ok(()) }
```

Compare the null with the *stored* sample, before the scale and offset apply.

## Files from other writers

A coverage with an unknown `datatype` still opens, and `Coverage::datatype`
returns `None`. Reads accept Deflate payloads; writes reject them.

`GeoPackage::validate` reports the defects in a file, requirement by
requirement: ancillary rows that point to no tile, tiles without a row, a float
coverage that scales its samples, and a payload that contradicts the `datatype`
of its coverage. The last is an error: a reader that uses the ancillary row
gets incorrect values.

`validate` reads every geometry, `DATETIME` value and coverage payload.
