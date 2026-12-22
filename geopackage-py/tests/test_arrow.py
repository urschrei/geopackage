"""Arrow reads, checked through pyarrow, and through geopandas and
pyogrio where they are installed."""

import json
import sqlite3
import struct

import pygpkg as g
import pytest

pa = pytest.importorskip("pyarrow")
if not hasattr(g, "ArrowStream"):
    pytest.skip("built without the arrow feature", allow_module_level=True)


def point(x, y):
    return struct.pack("<BIdd", 1, 1, x, y)


@pytest.fixture
def path(tmp_path):
    """100 points on the diagonal, in EPSG:4326, with a spatial index."""
    path = tmp_path / "points.gpkg"
    with g.GeoPackage.create(path) as gpkg:
        gpkg.add_epsg_srs(4326)
        layer = gpkg.create_layer(
            "pts",
            "POINT",
            4326,
            [("name", "TEXT"), ("n", "INTEGER"), ("at", "DATETIME")],
        )
        layer.insert((None, point(i, i), [f"p{i}", i, None]) for i in range(100))
    return path


@pytest.fixture
def layer(path):
    with g.GeoPackage(path, read_only=True) as gpkg:
        yield gpkg.layer("pts")


def test_read_arrow_has_the_rows_that_features_has(layer):
    table = pa.table(layer.read_arrow())
    assert table.column_names == ["fid", "name", "n", "at", "geom"]
    rows = zip(*(table[c].to_pylist() for c in ("fid", "geom", "name", "n", "at")))
    assert [(fid, wkb, list(v)) for fid, wkb, *v in rows] == list(layer.features())


def test_read_arrow_describes_the_geometry(layer):
    field = pa.schema(layer.read_arrow()).field("geom")
    metadata = field.metadata or {}
    assert metadata[b"ARROW:extension:name"] == b"geoarrow.wkb"
    crs = json.loads(metadata[b"ARROW:extension:metadata"])["crs"]
    assert crs["id"] == {"authority": "EPSG", "code": 4326}


@pytest.mark.parametrize(
    "select",
    [
        {"bbox": (10, 10, 20, 20)},
        {"where": "n >= ?1", "params": [90]},
        {"bbox": (10, 10, 20, 20), "where": "n > ?1", "params": [15]},
        {"columns": ["n"]},
        {"columns": ["n"], "geometry": False},
        {"geometry": False},
    ],
)
def test_read_arrow_selects_as_features_does(layer, select):
    table = pa.table(layer.read_arrow(**select))
    rows = layer.features(**select)
    names = rows.columns
    rows = sorted(rows)
    assert table["fid"].to_pylist() == [fid for fid, _, _ in rows]
    assert [n for n in table.column_names if n not in ("fid", "geom")] == names
    for i, name in enumerate(names):
        assert table[name].to_pylist() == [values[i] for _, _, values in rows]
    assert ("geom" in table.column_names) == select.get("geometry", True)


def test_read_arrow_batch_size(layer):
    reader = pa.RecordBatchReader.from_stream(
        layer.read_arrow(batch_size=30, threads=1)
    )
    assert [batch.num_rows for batch in reader] == [30, 30, 30, 10]


def test_read_arrow_checks_its_arguments(layer):
    with pytest.raises(KeyError, match="nope"):
        layer.read_arrow(columns=["nope"])


def test_a_stream_is_consumed_once(layer):
    stream = layer.read_arrow()
    pa.schema(stream)
    assert pa.table(stream).num_rows == 100
    with pytest.raises(g.GeoPackageError, match="consumed"):
        pa.table(stream)


def test_an_error_part_way_reaches_the_consumer(path):
    # An attribute table, which has no index triggers for sqlite3 to run.
    with g.GeoPackage(path) as gpkg:
        table = gpkg.create_layer("log", columns=[("at", "DATETIME")])
        table.insert((None, None, [None]) for _ in range(100))
    with sqlite3.connect(path) as db:
        db.execute("UPDATE log SET at = 'not a date' WHERE fid = 95")
    with g.GeoPackage(path, read_only=True) as gpkg:
        reader = pa.RecordBatchReader.from_stream(
            gpkg.attributes("log").read_arrow(batch_size=10, threads=1)
        )
        assert reader.read_next_batch().num_rows == 10
        with pytest.raises(Exception, match="not a date"):
            reader.read_all()


def test_an_unread_stream_releases_the_file(path):
    with g.GeoPackage(path) as gpkg:
        layer = gpkg.layer("pts")
        stream = layer.read_arrow(batch_size=1, threads=1)
        del stream
        layer.insert([(None, point(1, 1), ["new", 1, None])])
        assert layer.count() == 101


def test_read_arrow_makes_a_geodataframe(layer):
    geopandas = pytest.importorskip("geopandas")
    frame = geopandas.GeoDataFrame.from_arrow(layer.read_arrow())
    assert frame.crs.to_epsg() == 4326
    assert frame.geometry.name == "geom"
    assert frame.geometry.x.tolist() == [float(i) for i in range(100)]
