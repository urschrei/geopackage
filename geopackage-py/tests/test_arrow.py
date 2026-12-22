"""Arrow reads and writes, checked through pyarrow, and through geopandas and
pyogrio where they are installed."""

import json
import sqlite3
import struct
import time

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


def wkb_field(name, crs=None):
    metadata = {"ARROW:extension:name": "geoarrow.wkb"}
    if crs is not None:
        metadata["ARROW:extension:metadata"] = json.dumps({"crs": crs})
    return pa.field(name, pa.binary(), metadata=metadata)


def table_of(geometries, crs="EPSG:4326", name="geom", **columns):
    fields = [wkb_field(name, crs)]
    arrays = [pa.array(geometries, pa.binary())]
    for column, values in columns.items():
        arrays.append(pa.array(values))
        fields.append(pa.field(column, arrays[-1].type))
    return pa.table(arrays, schema=pa.schema(fields))


def point_z(x, y, z):
    return struct.pack("<BIddd", 1, 1001, x, y, z)


def point_m(x, y, m):
    return struct.pack("<BIddd", 1, 2001, x, y, m)


def point_zm(x, y, z, m):
    return struct.pack(">BIdddd", 0, 3001, x, y, z, m)


@pytest.fixture
def new(tmp_path):
    with g.GeoPackage.create(tmp_path / "new.gpkg") as gpkg:
        yield gpkg


def errors(gpkg):
    return [f.message for f in gpkg.validate() if f.severity == "error"]


def test_write_arrow_round_trip(layer, new):
    table = pa.table(layer.read_arrow())
    written = new.write_arrow("copy", table, geometry_type="POINT")
    assert pa.table(written.read_arrow()).equals(table)
    assert written.spatial_index_status() == "current"
    assert written.audit_spatial_index()["consistent"]
    assert written.extent() == (0, 0, 99, 99)
    assert new.srs(written.geometry_column.srs_id).authid == "EPSG:4326"
    assert errors(new) == []


def test_write_arrow_takes_a_stream_from_another_file(layer, new):
    assert new.write_arrow("copy", layer.read_arrow()).count() == 100


def test_write_arrow_builds_a_large_index(new):
    n = 25_000  # above the crate's threshold for a bulk index build
    written = new.write_arrow("big", table_of([point(i, i) for i in range(n)]))
    audit = written.audit_spatial_index()
    assert (audit["entries"], audit["consistent"]) == (n, True)
    assert len(written.write_arrow(table_of([point(-i, 0) for i in range(n)]))) == n
    assert written.audit_spatial_index()["consistent"]
    assert errors(new) == []


def test_write_arrow_without_a_geometry_makes_an_attribute_table(new):
    written = new.write_arrow("log", pa.table({"a": [1, 2], "b": ["x", None]}))
    assert written.kind == "attributes"
    assert list(written.features()) == [(1, None, [1, "x"]), (2, None, [2, None])]


@pytest.mark.parametrize(
    ("geometries", "z", "m"),
    [
        ([point(0, 0)], "prohibited", "prohibited"),
        ([point_z(0, 0, 0)], "mandatory", "prohibited"),
        ([point(0, 0), None, point_z(0, 0, 0)], "optional", "prohibited"),
        ([point_m(0, 0, 0)], "prohibited", "mandatory"),
        ([point_zm(0, 0, 0, 0)], "mandatory", "mandatory"),
        ([point_z(0, 0, 0), point_zm(0, 0, 0, 0)], "mandatory", "optional"),
    ],
)
def test_write_arrow_records_the_dimensions(new, geometries, z, m):
    column = new.write_arrow("pts", table_of(geometries)).geometry_column
    assert (column.z, column.m) == (z, m)
    assert errors(new) == []


@pytest.mark.parametrize(
    ("crs", "srs_id"),
    [
        (None, 0),
        ("EPSG:27700", 27700),
        ({"id": {"authority": "EPSG", "code": 3857}}, 3857),
        (json.dumps({"id": {"authority": "EPSG", "code": 3857}}), 3857),
        ({"id": {"authority": "OGC", "code": "CRS84"}}, 4326),
    ],
)
def test_write_arrow_takes_the_srs_from_the_data(new, crs, srs_id):
    written = new.write_arrow("pts", table_of([point(0, 0)], crs=crs))
    assert written.geometry_column.srs_id == srs_id


def test_write_arrow_wants_an_srs_for_a_crs_without_a_code(new):
    data = table_of([point(0, 0)], crs={"name": "local"})
    with pytest.raises(ValueError, match="srs_id"):
        new.write_arrow("pts", data)
    new.add_srs(100001, "local", "ours", 1, "undefined")
    written = new.write_arrow("pts", data, srs_id=100001)
    assert written.geometry_column.srs_id == 100001


def test_a_failed_write_leaves_the_file_as_it_was(new):
    def batches():
        yield table_of([point(0, 0)] * 30_000).to_batches()[0]
        raise RuntimeError("the source failed")

    data = pa.RecordBatchReader.from_batches(table_of([point(0, 0)]).schema, batches())
    srs = len(new.srs_list())
    with pytest.raises(g.GeoPackageError, match="the source failed"):
        new.write_arrow("pts", data)
    assert (new.layer_names(), len(new.srs_list())) == ([], srs)
    new.write_arrow("pts", table_of([point(0, 0)]))
    assert errors(new) == []


def test_a_source_cannot_use_the_file_it_is_written_to(new):
    def batches():
        new.layer_names()
        yield table_of([point(0, 0)]).to_batches()[0]

    data = pa.RecordBatchReader.from_batches(table_of([point(0, 0)]).schema, batches())
    with pytest.raises(g.GeoPackageError, match="in use"):
        new.write_arrow("pts", data)
    assert new.layer_names() == []


def test_append_matches_columns_by_name(path):
    with g.GeoPackage(path) as gpkg:
        layer = gpkg.layer("pts")
        # Any name for the geometry; "name" and "at" are absent.
        fids = layer.write_arrow(
            table_of([point(5, 5), None], name="geometry", n=[7, 8])
        )
        assert fids == [101, 102]
        assert layer.get(101) == (101, point(5, 5), [None, 7, None])
        assert layer.get(102) == (102, None, [None, 8, None])


def test_append_rejects_what_does_not_fit(path):
    with g.GeoPackage(path) as gpkg:
        layer = gpkg.layer("pts")
        with pytest.raises(ValueError, match="EPSG:3857.*EPSG:4326"):
            layer.write_arrow(table_of([point(0, 0)], crs="EPSG:3857"))
        with pytest.raises(g.GeoPackageError, match="extra"):
            layer.write_arrow(table_of([point(0, 0)], extra=[1]))
        with pytest.raises(ValueError, match="__arrow_c_stream__"):
            layer.write_arrow([(None, point(0, 0), [])])
        assert layer.count() == 100


def test_two_geometry_columns_are_rejected(new):
    schema = pa.schema([wkb_field("a"), wkb_field("b")])
    data = pa.table([pa.array([point(0, 0)])] * 2, schema=schema)
    with pytest.raises(ValueError, match="two geometry columns"):
        new.write_arrow("pts", data)


@pytest.fixture
def frame():
    geopandas = pytest.importorskip("geopandas")
    pandas = pytest.importorskip("pandas")
    shapely = pytest.importorskip("shapely")
    return geopandas.GeoDataFrame(
        {
            "name": ["a", None, "c"],
            "n": [1, 2, 3],
            "x": [0.5, float("nan"), 2.5],
            "ok": [True, False, True],
            "at": pandas.to_datetime(["2020-01-01", None, "2020-01-03"], utc=True),
        },
        geometry=[shapely.Point(0, 0, 1), None, shapely.Point(2, 2, 3)],
        crs=4326,
    )


def test_a_geodataframe_round_trips(new, frame):
    written = new.write_arrow("frame", frame.to_arrow(), geometry_type="POINT")
    back = type(frame).from_arrow(written.read_arrow()).set_index("fid")
    assert back.crs == frame.crs
    assert back.geometry.to_wkb().tolist() == frame.geometry.to_wkb().tolist()
    for name in ("name", "n", "x", "ok", "at"):
        ours, theirs = back[name], frame[name].set_axis(back.index)
        assert (ours.eq(theirs) | (ours.isna() & theirs.isna())).all(), name
    assert errors(new) == []


def test_pyogrio_reads_what_write_arrow_wrote(new, frame):
    pyogrio = pytest.importorskip("pyogrio")
    new.write_arrow("frame", frame.to_arrow(), geometry_type="POINT")
    back = pyogrio.read_dataframe(new.path, layer="frame")
    assert back.crs == frame.crs
    assert back.geometry.to_wkb().tolist() == frame.geometry.to_wkb().tolist()
    assert back["n"].tolist() == [1, 2, 3]


def test_geoarrow_points_are_rejected_with_advice(new, frame):
    with pytest.raises(ValueError, match="WKB"):
        new.write_arrow("frame", frame.to_arrow(geometry_encoding="geoarrow"))


def test_write_arrow_can_read_from_the_same_file(new):
    """More rows than the reader's queue and SQLite's page cache have room for."""
    n = 40_000
    points = [point(i, i) for i in range(n)]
    source = new.write_arrow("a", table_of(points, s=["x" * 100] * n))
    empty = new.create_layer("c", "POINT", 4326, [("s", "TEXT")])
    started = time.monotonic()
    copy = new.write_arrow("b", source.read_arrow(threads=1, batch_size=500))
    assert copy.count() == n
    assert len(empty.write_arrow(source.read_arrow(threads=1, batch_size=500))) == n
    # Less than one busy timeout, which is 5 seconds.
    assert time.monotonic() - started < 5
    assert errors(new) == []


@pytest.mark.parametrize("version", ["WKT1_GDAL", "WKT2_2019"])
def test_a_custom_crs_reaches_geopandas(new, version):
    geopandas = pytest.importorskip("geopandas")
    pyproj = pytest.importorskip("pyproj")
    crs = pyproj.CRS.from_proj4("+proj=tmerc +lat_0=53 +lon_0=-7 +ellps=GRS80 +units=m")
    wkt = crs.to_wkt(version)
    text = {"definition": wkt} if version == "WKT1_GDAL" else {"definition_wkt2": wkt}
    new.add_srs(100000, "site grid", "NONE", 1, **{"definition": "undefined", **text})
    layer = new.create_layer("pts", "POINT", 100000)
    layer.insert([(None, point(1, 2), [])])
    frame = geopandas.GeoDataFrame.from_arrow(layer.read_arrow())
    assert frame.crs.equals(pyproj.CRS.from_wkt(wkt))
