//! Layer handles ([`GeoPackage::layer`]/`attributes`/`layers`), the streaming
//! feature read path, and the `select` WHERE-clause passthrough.

#![expect(
    clippy::unwrap_used,
    clippy::unreachable,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; the panic-family patterns in these helpers are the intended failure mechanism"
)]

use geopackage::core::gpb::{Envelope, encode_header};
use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{
    BoundingBox, ColumnSpec, ContentsDataType, Error, GeoPackage, GeometrySpec, LayerKind,
    NewFeature, TableSchemaBuilder, Value, ValueRef,
};
use geopackage::{ConversionOptions, core::datetime::DateTime};

/// A GPB point blob with an XY envelope (little-endian WKB).
fn gpb_point(x: f64, y: f64) -> Vec<u8> {
    let mut blob = encode_header(4326, &Envelope::Xy([x, x, y, y]), false, false);
    blob.push(1);
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&x.to_le_bytes());
    blob.extend_from_slice(&y.to_le_bytes());
    blob
}

/// A GeoPackage with a feature table `roads` (fid, geom, name, lanes, built),
/// registered in `gpkg_contents` and `gpkg_geometry_columns`.
fn roads_gpkg() -> (tempfile::TempDir, GeoPackage) {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    gpkg.connection()
        .execute_batch(
            "CREATE TABLE roads (\
               fid INTEGER PRIMARY KEY, geom POINT, name TEXT, lanes INTEGER, built DATETIME);\
             INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id) \
               VALUES ('roads', 'features', 'Roads', 4326);\
             CREATE TABLE gpkg_geometry_columns (\
               table_name TEXT NOT NULL, column_name TEXT NOT NULL, \
               geometry_type_name TEXT NOT NULL, srs_id INTEGER NOT NULL, \
               z TINYINT NOT NULL, m TINYINT NOT NULL);\
             INSERT INTO gpkg_geometry_columns VALUES ('roads', 'geom', 'POINT', 4326, 0, 0);",
        )
        .unwrap();
    for (fid, x, y, name, lanes) in [
        (1i64, 0.0f64, 0.0f64, "a", 2i64),
        (2, 10.0, 20.0, "b", 4),
        (3, -5.0, 7.0, "c", 1),
    ] {
        gpkg.connection()
            .execute(
                "INSERT INTO roads (fid, geom, name, lanes) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![fid, gpb_point(x, y), name, lanes],
            )
            .unwrap();
    }
    (dir, gpkg)
}

#[test]
fn enumerate_and_open_feature_layer() {
    let (_dir, gpkg) = roads_gpkg();

    let layers = gpkg.layers().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].table_name(), "roads");
    assert_eq!(layers[0].kind(), LayerKind::Feature);
    assert_eq!(
        layers[0].geometry_column().unwrap().column_name,
        "geom".to_string()
    );
    assert_eq!(layers[0].primary_key_column(), Some("fid"));

    let layer = gpkg.layer("roads").unwrap();
    assert_eq!(layer.schema().columns.len(), 5);
}

#[test]
fn layer_lookup_errors_are_typed() {
    let (_dir, gpkg) = roads_gpkg();

    match gpkg.layer("ghost") {
        Err(Error::NoSuchLayer { table_name }) => assert_eq!(table_name, "ghost"),
        other => panic!("expected NoSuchLayer, got {other:?}"),
    }

    // 'roads' is a feature layer; asking for it as an attribute table is a
    // typed data-type error.
    match gpkg.attributes("roads") {
        Err(Error::WrongDataType {
            table_name,
            expected,
            found,
        }) => {
            assert_eq!(table_name, "roads");
            assert_eq!(expected, "attributes");
            assert_eq!(found, "features");
        }
        other => panic!("expected WrongDataType, got {other:?}"),
    }
}

#[test]
fn attribute_layer_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("a.gpkg")).unwrap();
    gpkg.connection()
        .execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);\
             INSERT INTO gpkg_contents (table_name, data_type, srs_id) \
               VALUES ('notes', 'attributes', 0);\
             INSERT INTO notes (id, body) VALUES (1, 'hello'), (2, 'world');",
        )
        .unwrap();

    // Attribute layers are not feature layers, so `layers()` skips them.
    assert!(gpkg.layers().unwrap().is_empty());

    let layer = gpkg.attributes("notes").unwrap();
    assert_eq!(layer.kind(), LayerKind::Attributes);
    assert!(layer.geometry_column().is_none());

    let features: Vec<_> = layer.features().unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(features.len(), 2);
    assert!(features[0].geometry().unwrap().is_none());
    assert_eq!(features[0].value("body"), Some(ValueRef::Text("hello")));

    // A feature accessor on an attribute table is a typed error.
    match gpkg.layer("notes") {
        Err(Error::WrongDataType { found, .. }) => assert_eq!(found, "attributes"),
        other => panic!("expected WrongDataType, got {other:?}"),
    }
    // Contents still reports it as an attributes row.
    assert_eq!(
        gpkg.contents().unwrap()[0].data_type,
        ContentsDataType::Attributes
    );
}

#[test]
fn features_stream_values_and_geometry() {
    let (_dir, gpkg) = roads_gpkg();
    let layer = gpkg.layer("roads").unwrap();

    let features: Vec<_> = layer.features().unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(features.len(), 3);

    let first = &features[0];
    assert_eq!(first.fid(), 1);
    // By name.
    assert_eq!(first.value("name"), Some(ValueRef::Text("a")));
    assert_eq!(first.value("lanes"), Some(ValueRef::Integer(2)));
    // The primary key is the fid, not a value: it is reached through `fid()`
    // alone, and the value columns are the set the writer also takes.
    assert_eq!(first.value("fid"), None);
    // By index: name, lanes, built (geometry and primary key both excluded).
    assert_eq!(first.get(0), Some(ValueRef::Text("a")));
    assert_eq!(first.get(1), Some(ValueRef::Integer(2)));
    assert_eq!(first.columns(), &["name", "lanes", "built"]);
    assert!(first.value("no_such").is_none());

    // Geometry parses lazily from the owned blob.
    let geom = first.geometry().unwrap().unwrap();
    assert_eq!(
        geom.to_geo().unwrap(),
        geo_types::Geometry::Point(geo_types::Point::new(0.0, 0.0))
    );

    // A row whose geometry cell is NULL reads as no geometry.
    gpkg.connection()
        .execute(
            "INSERT INTO roads (fid, geom, name) VALUES (9, NULL, 'z')",
            [],
        )
        .unwrap();
    let features: Vec<_> = layer.features().unwrap().collect::<Result<_, _>>().unwrap();
    let null_geom = features.iter().find(|f| f.fid() == 9).unwrap();
    assert!(null_geom.geometry().unwrap().is_none());
    assert!(null_geom.geometry_bytes().is_none());
}

#[test]
fn per_row_error_does_not_stop_iteration() {
    let (_dir, gpkg) = roads_gpkg();
    // Store TEXT in the INTEGER-declared `lanes` column (SQLite permits it).
    gpkg.connection()
        .execute(
            "INSERT INTO roads (fid, geom, name, lanes) VALUES (4, ?1, 'd', 'not-a-number')",
            [gpb_point(1.0, 1.0)],
        )
        .unwrap();
    let layer = gpkg.layer("roads").unwrap();
    let results: Vec<_> = layer.features().unwrap().collect();
    assert_eq!(results.len(), 4);
    let errors = results.iter().filter(|r| r.is_err()).count();
    assert_eq!(errors, 1, "the bad row errors, the others still yield");
}

#[test]
fn conversion_options_apply_to_features() {
    let (_dir, gpkg) = roads_gpkg();
    // A second-precision datetime: rejected under strict, accepted under lenient.
    gpkg.connection()
        .execute(
            "INSERT INTO roads (fid, geom, name, built) VALUES (5, ?1, 'e', '2026-07-24T12:34:56Z')",
            [gpb_point(2.0, 2.0)],
        )
        .unwrap();

    let strict = gpkg.layer("roads").unwrap();
    let row = strict
        .select("fid = ?1", &[ValueRef::Integer(5)])
        .unwrap()
        .next()
        .unwrap();
    assert!(matches!(row, Err(Error::InvalidDateTimeValue { .. })));

    let lenient = gpkg
        .layer("roads")
        .unwrap()
        .with_conversion_options(ConversionOptions::lenient());
    let row = lenient
        .select("fid = ?1", &[ValueRef::Integer(5)])
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        row.value("built"),
        Some(ValueRef::DateTime(
            DateTime::parse_lenient("2026-07-24T12:34:56Z").unwrap()
        ))
    );
}

#[test]
fn select_passthrough_binds_values() {
    let (_dir, gpkg) = roads_gpkg();
    let layer = gpkg.layer("roads").unwrap();

    let hits: Vec<_> = layer
        .select("lanes >= ?1", &[ValueRef::Integer(2)])
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut names: Vec<&str> = hits
        .iter()
        .map(|f| match f.value("name").unwrap() {
            ValueRef::Text(s) => s,
            _ => unreachable!(),
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["a", "b"]);

    // A text parameter binds too.
    let by_name: Vec<_> = layer
        .select("name = ?1", &[ValueRef::Text("c")])
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].fid(), 3);
}

/// A GPB blob with a little-endian WKB LINESTRING body, no envelope.
fn gpb_linestring(pts: &[(f64, f64)]) -> Vec<u8> {
    let mut blob = encode_header(4326, &Envelope::None, false, false);
    blob.push(1);
    blob.extend_from_slice(&2u32.to_le_bytes());
    blob.extend_from_slice(&(pts.len() as u32).to_le_bytes());
    for (x, y) in pts {
        blob.extend_from_slice(&x.to_le_bytes());
        blob.extend_from_slice(&y.to_le_bytes());
    }
    blob
}

#[test]
fn geometry_type_validation_is_opt_in() {
    // A column declared POINT holding one point and one linestring blob.
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    gpkg.connection()
        .execute_batch(
            "CREATE TABLE pins (fid INTEGER PRIMARY KEY, geom POINT);\
             CREATE TABLE gpkg_geometry_columns (\
               table_name TEXT NOT NULL, column_name TEXT NOT NULL, \
               geometry_type_name TEXT NOT NULL, srs_id INTEGER NOT NULL, \
               z TINYINT NOT NULL, m TINYINT NOT NULL);\
             INSERT INTO gpkg_contents (table_name, data_type, srs_id) \
               VALUES ('pins', 'features', 4326);\
             INSERT INTO gpkg_geometry_columns VALUES ('pins', 'geom', 'POINT', 4326, 0, 0);",
        )
        .unwrap();
    gpkg.connection()
        .execute("INSERT INTO pins VALUES (1, ?1)", [gpb_point(1.0, 2.0)])
        .unwrap();
    gpkg.connection()
        .execute(
            "INSERT INTO pins VALUES (2, ?1)",
            [gpb_linestring(&[(0.0, 0.0), (3.0, 4.0)])],
        )
        .unwrap();

    // Default: no validation, both rows read.
    let default_rows: Vec<i64> = gpkg
        .layer("pins")
        .unwrap()
        .features()
        .unwrap()
        .map(|r| r.unwrap().fid())
        .collect();
    assert_eq!(default_rows, vec![1, 2]);

    // Opt-in: the mismatching row surfaces as a typed per-row error and
    // iteration continues.
    let validated: Vec<_> = gpkg
        .layer("pins")
        .unwrap()
        .with_geometry_type_validation()
        .features()
        .unwrap()
        .collect();
    assert_eq!(validated.len(), 2);
    assert_eq!(validated[0].as_ref().unwrap().fid(), 1);
    match &validated[1] {
        Err(Error::GeometryTypeMismatch {
            table_name,
            column_name,
            declared,
            found,
        }) => {
            assert_eq!(table_name, "pins");
            assert_eq!(column_name, "geom");
            assert_eq!(declared.as_str(), "POINT");
            assert_eq!(found.as_str(), "LINESTRING");
        }
        other => panic!("expected GeometryTypeMismatch, got {other:?}"),
    }
}

/// The streaming cursor returns exactly what the materialising read does, for
/// all three query shapes. If these ever diverge, one of them is wrong.
#[test]
fn cursor_matches_the_materialising_read() {
    let (_dir, gpkg) = roads_gpkg();
    let layer = gpkg.layer("roads").unwrap();

    let materialised: Vec<(i64, Option<Vec<u8>>)> = layer
        .features()
        .unwrap()
        .map(|f| {
            let f = f.unwrap();
            (f.fid(), f.geometry_bytes().map(<[u8]>::to_vec))
        })
        .collect();

    let mut cursor = layer.cursor().unwrap();
    let streamed: Vec<(i64, Option<Vec<u8>>)> = cursor
        .features()
        .unwrap()
        .map(|f| {
            let f = f.unwrap();
            (f.fid(), f.geometry_bytes().map(<[u8]>::to_vec))
        })
        .collect();
    assert_eq!(streamed, materialised, "full scan");
    assert!(!streamed.is_empty(), "fixture should have rows");

    // Bounding box, which also exercises the per-row filter on the stream.
    let bbox = BoundingBox::new(-10.0, -10.0, 10.0, 10.0);
    let want: Vec<i64> = layer
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    let mut cursor = layer.cursor_in(bbox).unwrap();
    let got: Vec<i64> = cursor
        .features()
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(got, want, "bounding box");

    // WHERE passthrough.
    let want: Vec<i64> = layer
        .select("fid > 1", &[])
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    let mut cursor = layer.cursor_select("fid > 1", &[]).unwrap();
    let got: Vec<i64> = cursor
        .features()
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(got, want, "where clause");
}

/// A box with a NaN edge or with a minimum above its maximum selects no
/// feature, and no error, on either path, with an index or without one.
#[test]
fn a_box_that_contains_no_point_selects_nothing_on_either_path() {
    let gpkg = GeoPackage::create(":memory:").unwrap();
    let layer = gpkg
        .create_layer(
            &TableSchemaBuilder::new("pts").geometry(GeometrySpec::new(GeometryType::Point, 4326)),
        )
        .unwrap();
    let mut writer = layer.writer().unwrap();
    writer
        .insert(None, &geo_types::Point::new(1.0, 1.0), &[])
        .unwrap();
    writer.commit().unwrap();

    let check = |context: &str| {
        for bbox in [
            BoundingBox::new(f64::NAN, 0.0, 2.0, 2.0),
            BoundingBox::new(2.0, 0.0, 0.0, 2.0),
        ] {
            let read: Vec<_> = layer.features_in(bbox).unwrap().collect();
            assert!(read.is_empty(), "features_in, {context}: {read:?}");
            let mut cursor = layer.cursor_in(bbox).unwrap();
            let read: Vec<_> = cursor.features().unwrap().collect();
            assert!(read.is_empty(), "cursor_in, {context}: {read:?}");
        }
    };
    check("indexed");
    layer.drop_spatial_index().unwrap();
    check("not indexed");
}

/// A cursor can be iterated more than once: each `features()` call re-runs the
/// query from the start.
#[test]
fn cursor_can_be_iterated_twice() {
    let (_dir, gpkg) = roads_gpkg();
    let layer = gpkg.layer("roads").unwrap();
    let mut cursor = layer.cursor().unwrap();

    let first: Vec<i64> = cursor
        .features()
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    let second: Vec<i64> = cursor
        .features()
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(first, second);
    assert!(!first.is_empty());
}

#[test]
fn count_matches_iteration_without_materialising_it() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("c.gpkg")).unwrap();
    gpkg.add_epsg_srs(4326).unwrap();
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts")
            .column(ColumnSpec::new("name", ColumnType::Text(None)))
            .geometry(GeometrySpec::new(GeometryType::Point, 4326)),
    )
    .unwrap();

    let layer = gpkg.layer("pts").unwrap();
    assert_eq!(layer.count().unwrap(), 0);

    layer
        .write_all(
            (0..37)
                .map(|i| {
                    NewFeature::new(
                        geo_types::Point::new(f64::from(i), f64::from(i)),
                        vec![Value::Text("p".into())],
                    )
                })
                .collect::<Vec<_>>(),
            100,
        )
        .unwrap();

    assert_eq!(layer.count().unwrap(), 37);
    // The same answer the materialising path gives, which is what it replaces.
    assert_eq!(
        u64::try_from(layer.features().unwrap().len()).unwrap(),
        layer.count().unwrap()
    );
}

#[test]
fn reads_follow_storage_order_wherever_the_geometry_is() {
    // The geometry is stored between two value columns, so the select list
    // puts it between them too.
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    gpkg.connection()
        .execute_batch(
            "CREATE TABLE sites (fid INTEGER PRIMARY KEY, name TEXT, geom POINT, lanes INTEGER);\
             CREATE TABLE gpkg_geometry_columns (\
               table_name TEXT NOT NULL, column_name TEXT NOT NULL, \
               geometry_type_name TEXT NOT NULL, srs_id INTEGER NOT NULL, \
               z TINYINT NOT NULL, m TINYINT NOT NULL);\
             INSERT INTO gpkg_contents (table_name, data_type, srs_id) \
               VALUES ('sites', 'features', 4326);\
             INSERT INTO gpkg_geometry_columns VALUES ('sites', 'geom', 'POINT', 4326, 0, 0);",
        )
        .unwrap();
    for (fid, x, name, lanes) in [(1i64, 1.0f64, "a", 2i64), (2, 50.0, "b", 4)] {
        gpkg.connection()
            .execute(
                "INSERT INTO sites VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![fid, name, gpb_point(x, x), lanes],
            )
            .unwrap();
    }
    let layer = gpkg.layer("sites").unwrap();
    let check = |feature: &geopackage::Feature, name: &str, lanes: i64, x: f64| {
        assert_eq!(feature.value("name"), Some(ValueRef::Text(name)));
        assert_eq!(feature.value("lanes"), Some(ValueRef::Integer(lanes)));
        let point = feature.geometry().unwrap().unwrap().to_geo().unwrap();
        assert_eq!(point, geo_types::Point::new(x, x).into());
    };

    let all: Vec<_> = layer.features().unwrap().map(Result::unwrap).collect();
    check(&all[0], "a", 2, 1.0);
    check(&all[1], "b", 4, 50.0);

    let boxed: Vec<_> = layer
        .features_in(BoundingBox::new(0.0, 0.0, 2.0, 2.0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(boxed.len(), 1);
    check(&boxed[0], "a", 2, 1.0);

    // A projection that keeps only the column stored after the geometry.
    let projected = gpkg
        .layer("sites")
        .unwrap()
        .with_columns(&["lanes", "geom"])
        .unwrap();
    let row = projected.features().unwrap().next().unwrap().unwrap();
    assert_eq!(row.value("lanes"), Some(ValueRef::Integer(2)));
    assert_eq!(row.value("name"), None);
    assert!(row.geometry().unwrap().is_some());

    // Without the geometry, a box query still selects it to filter with.
    let bare = gpkg.layer("sites").unwrap().without_geometry();
    let rows: Vec<_> = bare
        .features_in(BoundingBox::new(40.0, 40.0, 60.0, 60.0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value("name"), Some(ValueRef::Text("b")));
    assert_eq!(rows[0].value("lanes"), Some(ValueRef::Integer(4)));
}
