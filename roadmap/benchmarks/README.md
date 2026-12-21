# Benchmarks

geopackage at `main` 7d35def (after 0.14.4) against GDAL 3.13.3, on subsets
of three published datasets.

## Machine and software

- Fly.io Machine, `performance-8x`: 8 dedicated AMD EPYC vCPUs, 16 GB, Linux
  6.12, Ubuntu 24.04.
- geopackage release build, bundled SQLite 3.53.2.
- GDAL 3.13.3 from conda-forge, linking SQLite 3.54.0.
- The page cache is warm for every run.

## Datasets

Each subset is the first rows of an unindexed GeoPackage that `ogr2ogr`
wrote from the published data.

| | `buildings` | `rivers` | `admin` |
|---|---|---|---|
| source | Microsoft Building Footprints, California | HydroRIVERS v1.0, global | GADM 4.1, global |
| rows in the subset | 1,154,291 of 11,542,912 | 847,788 of 8,477,883 | 15,000 of 356,508 |
| geometry | Polygon | LineString | MultiPolygon |
| attribute columns | 4 | 16 | 54 |
| subset file | 236 MB | 212 MB | 251 MB |
| bytes per row | 205 | 250 | 16,756 |

## Results

Median of 5 runs, in milliseconds. The two sides ran in alternating order.
Figures vary between runs of the whole table: against a run of 3 on the same
machine a few minutes earlier, 53 of the 60 are within 10%, and the furthest
is this crate's `admin` write with an index, 695 ms here and 532 ms there.

| operation | `buildings`, geopackage | GDAL | `rivers`, geopackage | GDAL | `admin`, geopackage | GDAL |
|---|---|---|---|---|---|---|
| scalar read | 628 | 804 | 922 | 1,027 | 254 | 246 |
| Arrow read | 120 | 154 | 208 | 209 | 356 | 631 |
| Arrow read, one thread | 317 | 342 | 596 | 570 | 342 | 619 |
| Arrow read, geometry and one column | 95 | 143 | 103 | 138 | 283 | 533 |
| box query, no index | 207 | 176 | 201 | 182 | 96 | 98 |
| index build | 1,242 | 2,185 | 1,036 | 2,112 | 137 | 122 |
| box query, indexed | 10.2 | 15.2 | 49.1 | 61.3 | 2.5 | 5.5 |
| write | 1,936 | 2,579 | 2,140 | 2,430 | 512 | 797 |
| write, index built during the write | 2,811 | 3,791 | 2,673 | 3,259 | 695 | 810 |
| copy | 2,254 | 2,676 | 2,167 | 2,500 | 615 | 1,240 |

Peak resident memory, median of the same runs, in MiB:

| operation | `buildings`, geopackage | GDAL | `rivers`, geopackage | GDAL | `admin`, geopackage | GDAL |
|---|---|---|---|---|---|---|
| Arrow read | 58 | 144 | 75 | 135 | 240 | 407 |
| index build | 105 | 91 | 79 | 87 | 24 | 63 |
| write | 203 | 268 | 209 | 235 | 290 | 407 |
| copy | 13 | 93 | 17 | 95 | 130 | 244 |

What each side does:

- **Scalar read**: read every feature and build its geometry.
  [`Layer::cursor`] and `Geometry::to_geo`; `OGR_L_GetNextFeature`.
- **Arrow read**: consume every batch of the layer. [`Layer::read_arrow`];
  `OGR_L_GetArrowStream`. Both use up to 4 threads by default. The read of
  the geometry and one column uses [`Layer::with_columns`];
  `OGR_L_SetIgnoredFields`.
- **Box query**: read every feature in the box and build its geometry. The
  boxes are San Francisco (6,483 features), part of East Africa (27,907) and
  western Europe (101). [`Layer::cursor_in`] returns the features whose
  envelope intersects the box. The indexed query uses the index that the same
  side built.
- **Index build**: [`Layer::create_spatial_index`];
  `SELECT CreateSpatialIndex(...)`. The index adds 43, 31 and 0.6 MiB to the
  three files, and GDAL's adds 62, 55 and 0.8 MiB.
- **Write**: write the layer's Arrow batches, already in memory, to a new
  file in one transaction. [`Layer::write_arrow`]; `OGR_L_WriteArrowBatch`.
  Both sides write with `synchronous = OFF`.
- **Copy**: `gpkg copy` and
  `ogr2ogr -f GPKG -lco SPATIAL_INDEX=NO -preserve_fid -gt 10000`, which keep
  the fids, commit every 10,000 rows and build no index. Timed from outside
  the process. Neither syncs the output to disk.

[`Layer::cursor`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.cursor
[`Layer::read_arrow`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.read_arrow
[`Layer::with_columns`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.with_columns
[`Layer::cursor_in`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.cursor_in
[`Layer::create_spatial_index`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.create_spatial_index
[`Layer::write_arrow`]: https://docs.rs/geopackage/latest/geopackage/struct.Layer.html#method.write_arrow

## Reproducing

[`scripts/bench_fly.sh`](../../scripts/bench_fly.sh) creates the machine,
makes the subsets, and runs the benchmark at a local jj revision:

```sh
scripts/bench_fly.sh setup     # once: the app and the data volume
scripts/bench_fly.sh start
scripts/bench_fly.sh upload    # or `fetch`, to download the datasets
scripts/bench_fly.sh bench @ 5 # the working copy, 5 runs
scripts/bench_fly.sh stop
```

GDAL's results are kept on the volume, one file per GDAL version, so a run
with them cached measures this crate's side only and takes about 90 s.

To run it on another machine with GDAL installed:

```sh
scripts/bench_datasets.sh fetch ~/benchdata
scripts/bench_datasets.sh subset ~/benchdata ~/benchdata/subsets
scripts/bench_datasets.sh run ~/benchdata/subsets 3
```

[`scripts/bench_datasets.sh`](../../scripts/bench_datasets.sh) times the
library with `geopackage/examples/dataset_bench.rs` and
[`scripts/gdal_dataset_bench.c`](../../scripts/gdal_dataset_bench.c), and the
copy with `gpkg copy` and `ogr2ogr`. It uses the GDAL that `gdal-config`
names; set `GDAL_CONFIG` to use another.
