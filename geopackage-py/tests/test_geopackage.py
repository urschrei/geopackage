"""Tests for the pygpkg bindings, run against the built module."""

import datetime
import sqlite3
import struct
import threading
import time
import zlib

import pygpkg as g
import pytest


def point(x, y):
    return struct.pack("<BIdd", 1, 1, x, y)


def circular_string(*coords):
    """ISO WKB CIRCULARSTRING (type 8): a curve geo-traits cannot express."""
    body = b"".join(struct.pack("<dd", x, y) for x, y in coords)
    return struct.pack("<BII", 1, 8, len(coords)) + body


@pytest.fixture
def path(tmp_path):
    return tmp_path / "test.gpkg"


@pytest.fixture
def points(path):
    gpkg = g.GeoPackage.create(path)
    gpkg.add_epsg_srs(4326)
    layer = gpkg.create_layer(
        "pts",
        "POINT",
        4326,
        [("name", "TEXT"), ("n", "INTEGER"), ("x", "DOUBLE"), ("ok", "BOOLEAN")],
    )
    layer.insert(
        (None, point(i, i), [f"p{i}", i, i / 2, i % 2 == 0]) for i in range(100)
    )
    return gpkg


def test_create_and_read_back(points, path):
    layer = points.layer("pts")
    assert layer.kind == "features"
    assert layer.field_names == ["name", "n", "x", "ok"]
    assert layer.primary_key == "fid"
    geom = layer.geometry_column
    assert (geom.column_name, geom.geometry_type, geom.srs_id) == (
        "geom",
        "POINT",
        4326,
    )
    assert layer.count() == 100
    assert layer.extent() == (0.0, 0.0, 99.0, 99.0)
    assert points.layer_names() == ["pts"]
    rows = list(layer.features())
    assert len(rows) == 100
    fid, wkb, values = rows[3]
    assert wkb == point(3, 3)
    assert values == ["p3", 3, 1.5, False]
    assert isinstance(values[3], bool)


def test_a_second_handle_sees_committed_rows(points, path):
    with g.GeoPackage(path, read_only=True) as other:
        assert other.layer("pts").count() == 100


def test_bbox_where_and_projection(points):
    layer = points.layer("pts")
    assert [r[0] for r in layer.features(bbox=(10, 10, 12, 12))] == [11, 12, 13]
    filtered = layer.features(bbox=(0, 0, 50, 50), where="n % ?1 = 0", params=[10])
    assert [r[2][1] for r in filtered] == [0, 10, 20, 30, 40, 50]
    projected = layer.features(columns=["n", "name"], geometry=False)
    assert projected.columns == ["name", "n"]
    first = next(projected)
    assert first == (1, None, ["p0", 0])
    projected.close()
    assert list(projected) == []


def test_bbox_where_without_an_index_matches(points):
    layer = points.layer("pts")
    with_index = list(layer.features(bbox=(5, 5, 20, 20), where="n > ?1", params=[8]))
    layer.drop_spatial_index()
    assert layer.spatial_index_status() == "absent"
    without = list(layer.features(bbox=(5, 5, 20, 20), where="n > ?1", params=[8]))
    assert with_index == without
    assert len(without) == 12


def test_chunks(points):
    it = points.layer("pts").features(chunk_size=7)
    sizes = []
    while chunk := it.next_chunk():
        sizes.append(len(chunk))
    assert sum(sizes) == 100
    assert max(sizes) == 7


def test_value_round_trip(path):
    gpkg = g.GeoPackage.create(path)
    table = gpkg.create_layer(
        "t",
        None,
        columns=[
            ("b", "BLOB"),
            ("d", "DATE"),
            ("dt", "DATETIME"),
            ("t", "TEXT", True),
        ],
    )
    assert table.kind == "attributes"
    when = datetime.datetime(2024, 5, 6, 7, 8, 9, 123000, tzinfo=datetime.timezone.utc)
    local = datetime.datetime(
        2024,
        5,
        6,
        9,
        8,
        9,
        123000,
        tzinfo=datetime.timezone(datetime.timedelta(hours=2)),
    )
    fids = table.insert(
        [
            (None, None, [b"\x00\x01", datetime.date(2020, 2, 29), when, "x"]),
            (None, None, [bytearray(b"z"), None, local, "y"]),
            (10, None, [None, None, datetime.datetime(2001, 1, 1), "z"]),
        ]
    )
    assert fids == [1, 2, 10]
    assert gpkg.attribute_table_names() == ["t"]
    rows = list(gpkg.attributes("t").features())
    assert rows[0][2] == [b"\x00\x01", datetime.date(2020, 2, 29), when, "x"]
    # An aware datetime is stored in UTC.
    assert rows[1][2][2] == when
    assert rows[2][0] == 10
    with pytest.raises(TypeError):
        table.insert([(None, None, [object(), None, None, "q"])])
    with pytest.raises(g.GeoPackageError):
        table.insert([(None, None, [None, None, None, None])])  # NOT NULL


def test_reads_other_datetime_forms(path):
    """GDAL writes second precision, and one Esri export one digit."""
    with g.GeoPackage.create(path) as gpkg:
        table = gpkg.create_layer("t", columns=[("at", "DATETIME")])
        table.insert([(None, None, [None])] * 4)
    forms = [
        "2020-01-01T00:00:00Z",
        "2020-01-01 00:00:00",
        "2020-01-01T02:00:00+02:00",
        "2020-01-01T00:00:00.0Z",
    ]
    with sqlite3.connect(path) as db:
        db.executemany("UPDATE t SET at = ? WHERE fid = ?", zip(forms, (1, 2, 3, 4)))
    expected = datetime.datetime(2020, 1, 1, tzinfo=datetime.timezone.utc)
    with g.GeoPackage(path, read_only=True) as gpkg:
        table = gpkg.attributes("t")
        values = [values[0] for _, _, values in table.features()]
        assert values[0] == values[2] == values[3] == expected
        assert values[1] in (expected, expected.replace(tzinfo=None))
        assert table.get(1)[2] == [expected]


def test_update_and_delete(points):
    layer = points.layer("pts")
    assert layer.update_attributes(5, {"name": "five", "n": 555})
    assert layer.update_geometry(5, point(500, 500))
    fid, wkb, values = layer.get(5)
    assert wkb == point(500, 500)
    assert values[:2] == ["five", 555]
    assert not layer.update_attributes(5000, {"n": 1})
    assert layer.get(5000) is None
    assert [r[0] for r in layer.features(bbox=(499, 499, 501, 501))] == [5]
    assert layer.delete([1, 2, 3, 9999]) == 3
    assert layer.count() == 97


def test_curves_pass_through(path):
    gpkg = g.GeoPackage.create(path)
    gpkg.add_epsg_srs(4326)
    layer = gpkg.create_layer("arcs", "CIRCULARSTRING", 4326)
    wkb = circular_string((0, 0), (1, 1), (2, 0))
    layer.insert([(None, wkb, [])])
    ((fid, back, values),) = layer.features()
    assert back == wkb
    # The arc's apex is at y = 1, so the envelope is exact, not the chord's.
    assert [r[0] for r in layer.features(bbox=(0.9, 0.9, 1.1, 1.1))] == [1]


def test_missing_names_raise_key_error(points):
    with pytest.raises(KeyError):
        points.layer("nope")
    with pytest.raises(KeyError):
        points.coverage("nope")
    with pytest.raises(KeyError):
        points.layer("pts").features(columns=["nope"])


def test_closed_handle(points):
    layer = points.layer("pts")
    points.close()
    assert not points.is_open
    with pytest.raises(g.GeoPackageError, match="closed"):
        layer.count()
    points.close()  # idempotent


def damage(path, *statements):
    con = sqlite3.connect(path)
    for statement in statements:
        con.execute(statement)
    con.commit()
    con.close()


def test_validate_and_rebuild_an_out_of_step_index(points, path):
    points.close()
    damage(path, "DELETE FROM rtree_pts_geom WHERE id <= 5")

    with g.GeoPackage(path, lenient=True) as gpkg:
        layer = gpkg.layer("pts")
        audit = layer.audit_spatial_index()
        assert audit["missing"] == 5 and not audit["consistent"]
        findings = [f for f in gpkg.validate() if f.table_name == "pts"]
        assert [f.code for f in findings] == ["SpatialIndexOutOfStep"]
        assert findings[0].severity == "error"
        assert "rebuild_spatial_index" in findings[0].repair
        layer.rebuild_spatial_index()
        assert layer.audit_spatial_index()["consistent"]
        assert not [f for f in gpkg.validate() if f.severity == "error"]
        assert gpkg.integrity_check() == ["ok"]


def test_repair_an_index_missing_its_triggers(points, path):
    points.close()
    con = sqlite3.connect(path)
    triggers = [
        name
        for (name,) in con.execute(
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'rtree_pts_geom_%'"
        )
    ]
    con.close()
    damage(path, *(f'DROP TRIGGER "{t}"' for t in triggers))

    with g.GeoPackage(path, lenient=True) as gpkg:
        layer = gpkg.layer("pts")
        assert layer.spatial_index_status() == "stale"
        # A stale index is not trusted for reads, which stay correct.
        assert not layer.has_spatial_index()
        assert len(list(layer.features(bbox=(0, 0, 4, 4)))) == 5
        layer.repair_spatial_index()
        assert layer.spatial_index_status() == "current"


# A pre-1.4 trigger beside the 1.4 set: a complete mixed set, which is legacy.
LEGACY_TRIGGER = "CREATE TRIGGER rtree_pts_geom_update1 AFTER UPDATE OF geom ON pts BEGIN SELECT 1; END"


def test_repair_a_legacy_trigger_set(points, path):
    points.close()
    damage(path, LEGACY_TRIGGER)

    with g.GeoPackage(path) as gpkg:
        layer = gpkg.layer("pts")
        assert layer.spatial_index_status() == "legacy"
        findings = [f for f in gpkg.validate() if f.table_name == "pts"]
        assert [f.code for f in findings] == ["LegacySpatialIndexTriggers"]
        layer.repair_spatial_index()
        assert layer.spatial_index_status() == "current"


def test_repair_flagged_wkb_and_non_standard_datetimes(path):
    gpkg = g.GeoPackage.create(path)
    gpkg.add_epsg_srs(4326)
    gpkg.create_layer("pts", "POINT", 4326, [("at", "DATETIME")], z="mandatory")
    gpkg.close()
    # POINT Z (1 2 3) with Z given by the high-bit flag, in a GPB blob with no
    # envelope, and a datetime with one fractional digit.
    body = struct.pack("<BIddd", 1, 0x8000_0001, 1.0, 2.0, 3.0)
    blob = b"GP\x00\x01" + struct.pack("<i", 4326) + body
    con = sqlite3.connect(path)
    con.execute("DROP TRIGGER rtree_pts_geom_insert")
    con.execute(
        "INSERT INTO pts (geom, at) VALUES (?, '2017-08-01T00:00:00.0Z')", (blob,)
    )
    con.commit()
    con.close()

    with g.GeoPackage(path) as gpkg:
        codes = sorted(f.code for f in gpkg.validate() if f.table_name == "pts")
        assert codes == [
            "NonIsoWkbTypeCode",
            "NonStandardDateTime",
            "StaleSpatialIndex",
        ]
        layer = gpkg.layer("pts")
        assert layer.repair_wkb_type_codes() == 1
        assert layer.repair_datetimes() == 1
        layer.repair_spatial_index()
        assert gpkg.validate() == []
        ((_, wkb, values),) = layer.features()
        assert wkb == struct.pack("<BIddd", 1, 1001, 1.0, 2.0, 3.0)
        assert values == [datetime.datetime(2017, 8, 1, tzinfo=datetime.timezone.utc)]


def test_srs(points):
    srs = points.srs(4326)
    assert srs.authid == "EPSG:4326"
    assert "WGS" in srs.definition
    assert points.srs(12345) is None
    assert points.add_srs(
        100000, "local grid", "NONE", 100000, "undefined", description="test"
    )
    assert points.srs(100000).authid is None
    assert {s.srs_id for s in points.srs_list()} >= {4326, 100000, 0, -1}


def png16(width, height, samples):
    """A 16-bit greyscale PNG, the payload an integer coverage stores."""

    def chunk(kind, data):
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
        )

    raw = b"".join(
        b"\x00" + struct.pack(f">{width}H", *samples[r * width : (r + 1) * width])
        for r in range(height)
    )
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 16, 0, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


@pytest.fixture
def coverage(path):
    gpkg = g.GeoPackage.create(path)
    gpkg.add_epsg_srs(4326)
    cov = gpkg.create_coverage(
        "dem",
        4326,
        (0.0, 0.0, 8.0, 4.0),
        [(0, 2, 1, 4, 4)],
        scale=0.5,
        offset=100.0,
        data_null=65535,
        uom="m",
    )
    # Left tile: samples 0..15 row-major; right tile: all null but one.
    cov.put_tile(0, 0, 0, png16(4, 4, list(range(16))))
    right = [65535] * 16
    right[0] = 10
    cov.put_tile(0, 1, 0, png16(4, 4, right))
    return gpkg, cov


def test_coverage_metadata(coverage):
    gpkg, cov = coverage
    assert gpkg.coverage_names() == ["dem"]
    assert (cov.datatype, cov.scale, cov.offset, cov.data_null, cov.uom) == (
        "integer",
        0.5,
        100.0,
        65535.0,
        "m",
    )
    assert cov.extent == (0.0, 0.0, 8.0, 4.0)
    assert cov.zoom_levels == [0]
    assert cov.tile_count() == 2
    assert cov.tile_bounds(0, 1, 0) == (4.0, 0.0, 8.0, 4.0)
    cov.validate()


def test_coverage_values(coverage):
    _, cov = coverage
    # Cell centres of the left tile are at x = 0.5, 1.5, ...; row 0 is north.
    values = cov.values_at([(0.5, 3.5), (3.5, 0.5), (4.5, 3.5), (5.5, 3.5), (100, 100)])
    assert values == [100.0, 107.5, 105.0, None, None]
    width, height, samples = cov.samples(0, 0, 0)
    assert (width, height) == (4, 4)
    assert samples[:3] == [100.0, 100.5, 101.0]
    assert cov.samples(0, 1, 0)[2][1] is None
    assert cov.samples(0, 5, 5) is None
    bilinear = cov.values_at([(1.0, 3.5)], interpolation="bilinear")[0]
    assert bilinear == pytest.approx(100.25)


def test_coverage_statistics_and_requirement_21(coverage):
    _, cov = coverage
    stats = {(s["column"], s["row"]): s for s in cov.tile_statistics()}
    left = stats[(0, 0)]
    assert left["error"] is None
    assert left["calculated"]["count"] == 16
    assert left["calculated"]["min"] == 100.0
    assert left["calculated"]["max"] == 107.5
    # `put_tile(statistics=True)` recorded them.
    assert (left["min"], left["max"]) == (100.0, 107.5)
    assert stats[(1, 0)]["calculated"]["count"] == 1
    assert cov.check_samples() == []


def test_threads_can_share_a_handle(points):
    import concurrent.futures

    layer = points.layer("pts")
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        counts = list(pool.map(lambda _: layer.count(), range(20)))
    assert counts == [100] * 20


def test_a_finished_or_closed_read_stays_finished(points):
    layer = points.layer("pts")
    rows = layer.features(chunk_size=30)
    assert len(list(rows)) == 100
    assert (list(rows), rows.next_chunk()) == ([], [])

    rows = layer.features(chunk_size=30)
    next(rows)
    rows.close()
    assert (list(rows), rows.next_chunk()) == ([], [])


def test_an_error_part_way_through_a_read_is_raised_once(path):
    with g.GeoPackage.create(path) as gpkg:
        table = gpkg.create_layer("log", columns=[("at", "DATETIME")])
        table.insert((None, None, [None]) for _ in range(100))
    with sqlite3.connect(path) as db:
        db.execute("UPDATE log SET at = 'not a date' WHERE fid = 95")
    with g.GeoPackage(path, read_only=True) as gpkg:
        rows = gpkg.attributes("log").features(chunk_size=10)
        assert len([next(rows) for _ in range(90)]) == 90
        with pytest.raises(g.GeoPackageError, match="not a date"):
            next(rows)
        assert list(rows) == []


ALL_TYPES = [
    ("i", "INTEGER"),
    ("x", "DOUBLE"),
    ("ok", "BOOLEAN"),
    ("name", "TEXT"),
    ("day", "DATE"),
    ("at", "DATETIME"),
]


def test_numpy_and_pandas_values_are_stored_as_the_values_they_equal(path):
    np = pytest.importorskip("numpy")
    pd = pytest.importorskip("pandas")
    utc = datetime.timezone.utc
    day, at = (
        datetime.date(2020, 1, 2),
        datetime.datetime(2020, 1, 2, 3, 4, 5, 678000, utc),
    )
    plain = [7, 0.5, True, "a", day, at]
    text = "2020-01-02T03:04:05.678"
    rows = [
        [np.int64(7), np.float32(0.5), np.bool_(True), np.str_("a")]
        + [np.datetime64("2020-01-02"), np.datetime64(text, "ns")],
        [
            np.uint8(7),
            np.float64(0.5),
            np.True_,
            "a",
            day,
            pd.Timestamp(text, tz="UTC"),
        ],
        [np.int32(7), np.float16(0.5), True, "a", day, np.datetime64(text, "ms")],
        [pd.NA] * 6,
        [pd.NaT] * 6,
        [
            None,
            float("nan"),
            None,
            None,
            np.datetime64("NaT", "D"),
            np.datetime64("NaT", "ns"),
        ],
    ]
    with g.GeoPackage.create(path) as gpkg:
        table = gpkg.create_layer("t", columns=ALL_TYPES)
        fids = table.insert((np.int64(i), None, row) for i, row in enumerate(rows, 1))
        assert fids == [1, 2, 3, 4, 5, 6]
        stored = [values for _, _, values in table.features()]
        assert stored == [plain] * 3 + [[None] * 6] * 3
        found = table.features(where="i = ?1", params=[np.int64(7)])
        assert len(list(found)) == 3


def test_numpy_values_without_an_equal_are_rejected(path):
    np = pytest.importorskip("numpy")
    with g.GeoPackage.create(path) as gpkg:
        table = gpkg.create_layer("t", columns=[("x", "DOUBLE")])
        for value in (np.timedelta64(1, "s"), np.complex128(1), np.array([1.0])):
            with pytest.raises(TypeError):
                table.insert([(None, None, [value])])
        assert table.count() == 0


def ewkb_point_z(x, y, z, srid=None):
    if srid is None:
        return struct.pack("<BIddd", 1, 0x80000001, x, y, z)
    return struct.pack("<BIIddd", 1, 0xA0000001, srid, x, y, z)


def test_extended_wkb_is_stored_as_iso_wkb(path):
    iso = struct.pack("<BIddd", 1, 1001, 1, 2, 3)
    with g.GeoPackage.create(path) as gpkg:
        gpkg.add_epsg_srs(27700)
        layer = gpkg.create_layer("pts", "POINT", 27700, z="mandatory")
        for wkb in (
            ewkb_point_z(1, 2, 3),
            ewkb_point_z(1, 2, 3, 27700),
            ewkb_point_z(1, 2, 3, 0),
        ):
            (fid,) = layer.insert([(None, wkb, [])])
            assert layer.get(fid)[1] == iso
        assert layer.update_geometry(1, ewkb_point_z(4, 5, 6, 27700))
        assert layer.get(1)[1] == struct.pack("<BIddd", 1, 1001, 4, 5, 6)
        with pytest.raises(ValueError, match="4326.*27700"):
            layer.insert([(None, ewkb_point_z(1, 2, 3, 4326), [])])
        with pytest.raises(g.GeoPackageError):
            layer.insert([(None, ewkb_point_z(1, 2, 3)[:-1], [])])
        assert layer.count() == 3
        assert [f for f in gpkg.validate() if f.severity == "error"] == []


@pytest.mark.parametrize("byte_order", [0, 1])
def test_extended_wkb_of_every_shapely_type(path, byte_order):
    shapely = pytest.importorskip("shapely")
    texts = [
        "POINT Z (1 2 3)",
        "LINESTRING Z (1 2 3, 4 5 6)",
        "POLYGON Z ((0 0 1, 9 0 1, 9 9 1, 0 0 1), (3 1 1, 4 1 1, 4 2 1, 3 1 1))",
        "MULTIPOINT Z ((1 2 3), (4 5 6))",
        "MULTILINESTRING Z ((1 2 3, 4 5 6), (7 8 9, 1 1 1))",
        "MULTIPOLYGON Z (((0 0 1, 9 0 1, 9 9 1, 0 0 1)))",
        "GEOMETRYCOLLECTION Z (POINT Z (1 2 3), LINESTRING Z (1 2 3, 4 5 6))",
        "POINT (1 2)",
    ]
    shapes = [shapely.set_srid(shapely.from_wkt(text), 4326) for text in texts]

    def wkbs(**options):
        return [shapely.to_wkb(s, byte_order=byte_order, **options) for s in shapes]

    with g.GeoPackage.create(path) as gpkg:
        gpkg.add_epsg_srs(4326)
        layer = gpkg.create_layer("all", "GEOMETRY", 4326, z="optional")
        for flavour in (wkbs(), wkbs(include_srid=True)):
            fids = layer.insert((None, wkb, []) for wkb in flavour)
            assert [layer.get(fid)[1] for fid in fids] == wkbs(flavor="iso")


def rows_then_error(count):
    yield from ((None, point(i, i), [f"p{i}", i, None, None]) for i in range(count))
    raise RuntimeError("the source failed")


# Below and above the size at which the index is built in bulk.
@pytest.mark.parametrize("count", [50, 25_000])
def test_a_failed_insert_leaves_the_layer_as_it_was(points, count):
    layer = points.layer("pts")
    with pytest.raises(RuntimeError, match="the source failed"):
        layer.insert(rows_then_error(count))
    bad = [(None, point(1, 1), ["a", 1, None, None])] * count + [
        (None, b"bad", [None] * 4)
    ]
    with pytest.raises(g.GeoPackageError):
        layer.insert(bad)
    assert layer.count() == 100
    assert layer.spatial_index_status() == "current"
    assert layer.audit_spatial_index()["consistent"]


def test_insert_in_batches_keeps_those_before_an_error(points):
    layer = points.layer("pts")
    with pytest.raises(RuntimeError):
        layer.insert(rows_then_error(2_500), batch=1_000)
    assert layer.count() == 2_100
    fids = layer.insert(((None, point(i, i), [None] * 4) for i in range(30)), batch=10)
    assert fids == list(range(2_101, 2_131))
    assert layer.audit_spatial_index()["consistent"]


def test_a_large_insert_keeps_order_and_indexes_every_row(points):
    layer = points.layer("pts")
    count = 25_000
    fids = layer.insert(
        (None, point(-i, 0), [str(i), i, None, None]) for i in range(count)
    )
    assert fids == list(range(101, 101 + count))
    assert layer.get(fids[-1])[2][1] == count - 1
    audit = layer.audit_spatial_index()
    assert (audit["entries"], audit["consistent"]) == (count + 100, True)
    assert [f for f in points.validate() if f.severity == "error"] == []


def test_insert_of_nothing(points):
    layer = points.layer("pts")
    assert layer.insert([]) == []
    assert layer.insert(iter([]), batch=5) == []
    assert layer.count() == 100


def test_an_insert_source_cannot_use_the_same_object(points):
    layer = points.layer("pts")
    with pytest.raises(g.GeoPackageError, match="in use"):
        layer.insert(
            (None, point(1, 1), ["a", layer.count(), None, None]) for _ in range(2)
        )
    assert layer.count() == 100


def test_insert_from_the_rows_of_the_same_layer(points):
    layer = points.layer("pts")
    layer.insert((None, wkb, values) for _, wkb, values in layer.features())
    assert layer.count() == 200


def test_other_threads_wait_for_an_insert(points):
    """`is_open` in one thread, while the source of another runs Python."""
    layer = points.layer("pts")
    started, results = threading.Event(), []

    def look():
        started.wait()
        results.append(points.is_open)

    def rows():
        for i in range(3_000):
            if i == 1_500:
                started.set()
                time.sleep(0.1)
            yield (None, point(i, i), [None] * 4)

    thread = threading.Thread(target=look, daemon=True)
    thread.start()
    layer.insert(rows())
    thread.join(timeout=10)
    assert results == [True]


def test_a_large_insert_can_read_from_the_same_file(points):
    """More rows than the reader's queue and SQLite's page cache have room for."""
    source = points.layer("pts")
    source.insert(
        (None, point(i, i), ["x" * 100, i, None, None]) for i in range(40_000)
    )
    copy = points.create_layer("copy", "POINT", 4326, [("name", "TEXT")])
    started = time.monotonic()
    copy.insert((None, wkb, v) for _, wkb, v in source.features(columns=["name"]))
    assert copy.count() == source.count()
    # Less than one busy timeout, which is 5 seconds.
    assert time.monotonic() - started < 5


def test_a_write_waits_for_another_connection_and_then_fails(points):
    # Two objects, and not the sqlite3 module: that is another copy of SQLite,
    # and two copies in one process do not see each other's locks.
    def rows():
        with g.GeoPackage(points.path) as other:
            started = time.monotonic()
            with pytest.raises(g.GeoPackageError, match="locked"):
                other.layer("pts").insert([(None, point(1, 1), [None] * 4)])
            assert time.monotonic() - started > 4
        yield (None, point(2, 2), [None] * 4)

    layer = points.layer("pts")
    layer.insert(rows())
    assert layer.count() == 101


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("name", b"x"),
        ("n", "x"),
        ("n", 1.5),
        ("n", datetime.date(2020, 1, 1)),
        ("x", "x"),
        ("ok", "x"),
    ],
)
def test_a_value_the_column_type_does_not_accept_is_an_error(points, field, value):
    layer = points.layer("pts")
    before = layer.get(1)
    values = [value if f.name == field else None for f in layer.fields]
    with pytest.raises(g.GeoPackageError, match=f"pts.{field} is declared"):
        layer.insert([(None, point(0, 0), values)])
    with pytest.raises(g.GeoPackageError, match=f"pts.{field} is declared"):
        layer.update_attributes(1, {field: value})
    assert layer.get(1) == before
    assert len(list(layer.features())) == 100


def test_numeric_text_is_converted(points):
    layer = points.layer("pts")
    assert layer.update_attributes(1, {"n": "12", "x": "1.5"})
    assert layer.get(1)[2][1:3] == [12, 1.5]
