# pygpkg

Python bindings for the [`geopackage`](https://crates.io/crates/geopackage)
Rust crate: read, write, validate and repair OGC GeoPackage files. The
bindings are one abi3 wheel per platform for CPython 3.9 and later, with
SQLite vendored inside. This is the native half of the
[QGIS plugin](https://github.com/urschrei/geopackage/tree/main/qgis-plugin).

The same caveat applies as for the crate: this is a research preview, so
don't use it on data you can't lose.

```python
from pygpkg import GeoPackage

with GeoPackage("roads.gpkg", lenient=True) as gpkg:
    for finding in gpkg.validate():
        print(finding.severity, finding.message, finding.repair)

    roads = gpkg.layer("roads")
    print(roads.field_names, roads.geometry_column, roads.spatial_index_status())
    for fid, wkb, values in roads.features(bbox=(0, 0, 10, 10), where="lanes > ?1", params=[2]):
        ...

    dem = gpkg.coverage("dem")
    print(dem.values_at([(1.5, 52.1), (1.6, 52.2)], interpolation="bilinear"))
```

Geometry crosses the boundary as ISO WKB, so `shapely.from_wkb`,
`QgsGeometry.fromWkb` and `ogr.CreateGeometryFromWkb` all read it. Each
`features()` call streams from its own read-only connection on a background
thread, in chunks, with the GIL released while it waits.

The book has a
[guide](https://urschrei.github.io/geopackage/how-to/python.html) with more
examples, and a
[reference](https://urschrei.github.io/geopackage/python-reference.html) for
every class and method.

## Data frames

`Layer.read_arrow` and `GeoPackage.write_arrow` exchange whole layers as
[Arrow](https://arrow.apache.org/docs/format/CDataInterface/PyCapsuleInterface.html)
streams, with the CRS. With GeoPandas and PyArrow installed:

```python
import geopandas
from pygpkg import GeoPackage

with GeoPackage("roads.gpkg", read_only=True) as gpkg:
    roads = geopandas.GeoDataFrame.from_arrow(gpkg.layer("roads").read_arrow())

with GeoPackage.create("copy.gpkg") as gpkg:
    gpkg.write_arrow("roads", roads.to_arrow(), geometry_type="LINESTRING")
```

`read_arrow` takes the same `bbox`, `where` and `columns` as
`features`. `Layer.write_arrow` appends to a layer. Each write is one
transaction.

## Installation

In a project managed with [uv](https://docs.astral.sh/uv/):

```sh
uv add pygpkg
```

With pip:

```sh
pip install pygpkg
```

There are wheels for Linux (x86_64 and aarch64), macOS (arm64 and x86_64) and
Windows (x86_64). On other platforms, the package is built from source, which
requires Rust 1.95 or newer and a C compiler.

## Building and testing

```sh
uv venv
uv pip install maturin pytest
uv run --no-project maturin develop --uv -m geopackage-py/Cargo.toml
uv run --no-project pytest geopackage-py/tests
```

With pip, in an active virtual environment:

```sh
pip install maturin pytest
maturin develop -m geopackage-py/Cargo.toml
pytest geopackage-py/tests
```

`maturin build` makes a wheel. The vendored SQLite is the default
(`bundled`), because a host SQLite may lack RTree. The module exports only
`PyInit__pygpkg`, so its SQLite is private to it, and it is a second
copy in a process that also loads SQLite through Python's `sqlite3` or GDAL.
Two copies do not see each other's locks, and closing a file in one releases
the locks that the other holds on that file. So do not write to a file
through this module while the same process has it open through another
SQLite library.

The QGIS plugin's build links QGIS's SQLite instead, which QGIS, GDAL and
QGIS's Python share: `--no-default-features --auditwheel skip`, with the
settings that `scripts/host_sqlite.py` prints on macOS.
`--no-default-features` also omits `read_arrow` and `write_arrow` (the
`arrow` feature), which the plugin does not use.

After a change to a docstring or to the type stubs, install the module and run
`scripts/python_docs.py`. It copies the docstrings into the stubs, and writes
the book's Python reference.

## Not yet bound

Tile pyramid writes, metadata and related tables, and schema changes, which
the crate doesn't have yet.
