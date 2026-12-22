# How to read and write a GeoPackage from Python

The Python package, `pygpkg`, exchanges whole layers with data frame libraries
as Arrow streams, and reads and writes single rows as tuples. This guide shows
you how to do both, and how to validate and repair a file.

The examples use GeoPandas, PyArrow and Shapely, which `pygpkg` does not
install.

## Read a layer into GeoPandas

```python
import geopandas
from pygpkg import GeoPackage

with GeoPackage("roads.gpkg", read_only=True) as gpkg:
    roads = geopandas.GeoDataFrame.from_arrow(gpkg.layer("roads").read_arrow())
```

The data frame has the layer's CRS, and its primary key as a column. For a
table without geometry, pass the stream to `pyarrow.table`:

```python
import pyarrow

with GeoPackage("roads.gpkg", read_only=True) as gpkg:
    surveys = pyarrow.table(gpkg.attributes("surveys").read_arrow())
```

## Read part of a layer

`read_arrow` selects rows with `bbox` and `where`, and columns with `columns`:

```python
with GeoPackage("roads.gpkg", read_only=True) as gpkg:
    stream = gpkg.layer("roads").read_arrow(
        bbox=(-7.0, 53.0, -6.0, 54.0),
        where="lanes >= ?1",
        params=[2],
        columns=["name", "lanes"],
    )
    wide = geopandas.GeoDataFrame.from_arrow(stream)
```

- `bbox` is in the layer's SRS. It uses the spatial index if the layer has one,
  and a full scan if not.
- `where` goes to SQLite as written, so build it only from trusted input. Pass
  values in `params`, for the placeholders `?1` to `?N`.
- `geometry=False` omits the geometry column.

## Write a data frame

`GeoPackage.write_arrow` creates a layer and writes the rows in one
transaction:

```python
with GeoPackage.create("wide.gpkg") as gpkg:
    gpkg.write_arrow("roads", wide.to_arrow(index=False), geometry_type="LINESTRING")
```

`GeoPackage.create` makes a new file. To add a layer to an existing file, open it
with `GeoPackage(path)`.

The layer's SRS comes from the data frame's CRS. If the CRS has no EPSG code,
add it to the file with `add_srs`, and pass its `srs_id` to `write_arrow`.

To append to a layer that exists, use `Layer.write_arrow`, which matches the
columns by name:

```python
with GeoPackage("wide.gpkg") as gpkg:
    more = wide.drop(columns="fid")
    gpkg.layer("roads").write_arrow(more.to_arrow(index=False))
```

A column with the name of the primary key gives the feature ids. Without it,
SQLite assigns them.

## Read rows one at a time

`Layer.features` streams rows as `(fid, wkb, values)` tuples, and takes the same
`bbox`, `where`, `params` and `columns` as `read_arrow`:

```python
import shapely

with GeoPackage("roads.gpkg", read_only=True) as gpkg:
    layer = gpkg.layer("roads")
    for fid, wkb, values in layer.features(where="lanes = ?1", params=[1]):
        row = dict(zip(layer.field_names, values))
        print(fid, row["name"], shapely.from_wkb(wkb).length)
```

If you give `columns`, take the names from the iterator's `columns` attribute
instead of from `field_names`.

To read one row by its feature id, use `Layer.get`.

## Insert, update and delete rows

A new layer requires its SRS to be in the file:

```python
with GeoPackage.create("stops.gpkg") as gpkg:
    gpkg.add_epsg_srs(4326)
    stops = gpkg.create_layer(
        "stops",
        "POINT",
        4326,
        columns=[("name", "TEXT"), ("routes", "INTEGER")],
    )

    fids = stops.insert(
        [
            (None, shapely.Point(-6.26, 53.35).wkb, ["O'Connell Street", 12]),
            (None, shapely.Point(-6.25, 53.34).wkb, ["Dawson Street", 4]),
        ]
    )

    stops.update_attributes(fids[0], {"routes": 14})
    stops.update_geometry(fids[1], shapely.Point(-6.258, 53.341).wkb)
    stops.delete([fids[1]])
```

The values in a row follow `Layer.fields`, and each row requires all of them. A
feature id of `None` lets SQLite assign one.

`insert` takes any iterable, so a generator can supply rows as they are
written. The generator must not use the same `GeoPackage` object. An insert is
one transaction: if a row fails, none are written.

To commit during a long insert, pass `batch`. The batches before an error then
stay in the file.

## Validate and repair a file

```python
with GeoPackage("roads.gpkg", lenient=True) as gpkg:
    for finding in gpkg.validate():
        print(finding.severity, finding.message)
        if finding.code == "SpatialIndexOutOfStep":
            gpkg.layer(finding.table_name).rebuild_spatial_index()
        elif finding.code in ("LegacySpatialIndexTriggers", "StaleSpatialIndex"):
            gpkg.layer(finding.table_name).repair_spatial_index()
```

`lenient=True` opens files with defects that a strict open rejects, and
`open_warnings` returns the defects that it accepted. `finding.repair` is the
advice as text, or `None` if the fix requires the original writer or a decision
about the data.

[How to validate a GeoPackage and act on the findings](validate.md) describes
the severities.

## Use another SQLite library on the same file

`pygpkg` includes its own copy of SQLite, and two copies in one process do not
see each other's locks. Close the `GeoPackage` before you open the file for
writing with `sqlite3`, GDAL or a library that uses GDAL, such as Pyogrio, and
close that library's connection before you open the file with `pygpkg`.

## See also

- [Python reference](../python-reference.md): every class and method.
- [Transactions](../explanation/transactions.md)
- [Geometry storage: GPB, WKB, and curve types](../explanation/geometry.md)
