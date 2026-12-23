//! The writer accepts a value for a column exactly when a read of the column
//! can return it. SQLite is the reference: it stores the same value through
//! plain SQL, and converts it by the column's affinity.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; the unwraps and panics in these helpers are the intended failure mechanism"
)]

use geopackage::core::datetime::{Date, DateTime};
use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{
    ColumnSpec, ConversionOptions, Error, GeoPackage, GeometrySpec, NewFeature, TableSchemaBuilder,
    Value, ValueRef,
};
use hegel::generators;

const TYPES: [ColumnType; 12] = [
    ColumnType::Boolean,
    ColumnType::TinyInt,
    ColumnType::SmallInt,
    ColumnType::MediumInt,
    ColumnType::Integer,
    ColumnType::Float,
    ColumnType::Double,
    ColumnType::Text(None),
    ColumnType::Text(Some(2)),
    ColumnType::Blob(None),
    ColumnType::Date,
    ColumnType::DateTime,
];

/// Text at the edges of SQLite's conversion of text to a number, and of the
/// date parsers.
const TEXT: [&str; 34] = [
    "",
    " ",
    "x",
    "12",
    " 12 ",
    "\t12\n",
    "\u{b}12",
    "\u{a0}12",
    "+12",
    "-0",
    "- 1",
    "12x",
    "1_000",
    "1.5",
    "2.0",
    "2.",
    ".5",
    ".",
    "1e3",
    "1e-3",
    "1e",
    "1e+",
    "0x10",
    "nan",
    "inf",
    "Infinity",
    "9223372036854775807",
    "9223372036854775808",
    "-9223372036854775808",
    "1e999",
    "2020-01-01",
    "2020-01-01T02:03:04.000Z",
    "2020-01-01 02:03:04",
    "2020-13-01",
];

const REALS: [f64; 14] = [
    0.0,
    -0.0,
    1.0,
    1.5,
    2_251_799_813_685_248.0,
    9_007_199_254_740_992.0,
    // The largest float below 2^63, then 2^63 and -2^63.
    9_223_372_036_854_775_000.0,
    9_223_372_036_854_776_000.0,
    -9_223_372_036_854_776_000.0,
    1e300,
    5e-324,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
];

/// A file with an attribute table `t{i}` for each of [`TYPES`].
fn create() -> (tempfile::TempDir, GeoPackage) {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    for (i, column_type) in TYPES.iter().enumerate() {
        gpkg.create_attributes_table(
            &TableSchemaBuilder::new(format!("t{i}"))
                .column(ColumnSpec::new("v", column_type.clone())),
        )
        .unwrap();
    }
    (dir, gpkg)
}

/// What a read with the default options returns after plain SQL stores `value`, or `None` if
/// the read fails.
fn stored_by_sqlite(gpkg: &GeoPackage, table: &str, value: &Value) -> Option<Value> {
    use rusqlite::types::Value as Sql;
    let sql = match value.clone() {
        Value::Null => Sql::Null,
        Value::Boolean(b) => Sql::Integer(b.into()),
        Value::Integer(i) => Sql::Integer(i),
        Value::Float(f) => Sql::Real(f),
        Value::Text(s) => Sql::Text(s),
        Value::Blob(b) => Sql::Blob(b),
        Value::Date(d) => Sql::Text(d.to_string()),
        Value::DateTime(d) => Sql::Text(d.format_strict().unwrap()),
        other => panic!("unexpected {other:?}"),
    };
    let conn = gpkg.connection();
    conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
    conn.execute(&format!("INSERT INTO {table} (v) VALUES (?1)"), [sql])
        .unwrap();
    let read = read(gpkg, table);
    conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
    read.ok().and_then(|values| values.into_iter().next())
}

fn read(gpkg: &GeoPackage, table: &str) -> geopackage::Result<Vec<Value>> {
    gpkg.column_values(table, "v", ConversionOptions::default())
}

/// Checks each way to write `value` against [`stored_by_sqlite`], and leaves
/// the file as it was.
fn check(gpkg: &GeoPackage, index: usize, value: &Value) {
    // Rolled back when dropped. The writers join this transaction.
    let _transaction = gpkg.connection().unchecked_transaction().unwrap();
    let table = format!("t{index}");
    let declared = TYPES.get(index).unwrap();
    let expected = stored_by_sqlite(gpkg, &table, value);
    let layer = gpkg.attributes(&table).unwrap();
    let context = format!("{value:?} into {declared:?}");

    let row = || [NewFeature::<Vec<u8>>::attributes(vec![value.clone()])];
    let mut writer = layer.writer().unwrap();
    let inserted = writer.insert_row(None, &[ValueRef::from(value)]);
    let results = [
        inserted.map(drop),
        writer.commit(),
        layer.write_all_wkb(row(), 0).map(drop),
        {
            let mut writer = layer.writer().unwrap();
            let fid = writer.insert_row(None, &[ValueRef::Null]).unwrap();
            let updated = writer.update_row(fid, &[ValueRef::from(value)]).map(drop);
            writer.commit().unwrap();
            updated
        },
        {
            let mut writer = layer.writer().unwrap();
            let fid = writer.insert_row(None, &[ValueRef::Null]).unwrap();
            let updated = writer
                .update_column(fid, "v", ValueRef::from(value))
                .map(drop);
            writer.commit().unwrap();
            updated
        },
    ];
    let stored = read(gpkg, &table).unwrap_or_else(|e| panic!("{context}: unreadable: {e}"));
    let [insert, commit, rest @ ..] = results;
    commit.unwrap();
    for result in std::iter::once(insert).chain(rest) {
        match (&expected, result) {
            (Some(_), Ok(())) => {}
            (None, Err(Error::ColumnTypeViolation { column_name, .. })) => {
                assert_eq!(column_name, "v", "{context}");
            }
            (expected, result) => panic!("{context}: expected {expected:?}, got {result:?}"),
        }
    }
    match expected {
        Some(expected) => {
            assert_eq!(stored.len(), 4, "{context}");
            for value in stored {
                assert_eq!(format!("{value:?}"), format!("{expected:?}"), "{context}");
            }
        }
        // The two rows that the updates left as they were.
        None => assert_eq!(stored, [Value::Null, Value::Null], "{context}"),
    }
}

#[test]
fn every_kind_of_value_in_every_column_type() {
    let mut values = vec![
        Value::Null,
        Value::Boolean(true),
        Value::Boolean(false),
        Value::Blob(b"xyz".to_vec()),
        Value::Blob(b"12".to_vec()),
        Value::Date(Date::parse("2020-01-01").unwrap()),
        Value::DateTime(DateTime::parse_strict("2020-01-01T02:03:04.000Z").unwrap()),
    ];
    values.extend([0, 1, 5, 300, i64::MIN, i64::MAX].map(Value::Integer));
    values.extend(REALS.map(Value::Float));
    values.extend(TEXT.map(|text| Value::Text(text.to_owned())));
    let (_dir, gpkg) = create();
    for index in 0..TYPES.len() {
        for value in &values {
            check(&gpkg, index, value);
        }
    }
}

#[hegel::test]
fn numbers_and_text_agree_with_sqlite(tc: hegel::TestCase) {
    thread_local! {
        static FILE: (tempfile::TempDir, GeoPackage) = create();
    }
    FILE.with(|(_dir, gpkg)| {
        let index = tc.draw(
            generators::integers::<usize>()
                .min_value(0)
                .max_value(TYPES.len() - 1),
        );
        let value = if tc.draw(generators::booleans()) {
            Value::Float(tc.draw(generators::floats::<f64>()))
        } else {
            let length = tc.draw(generators::integers::<usize>().min_value(0).max_value(24));
            let alphabet: Vec<char> = "0123456789+-.eE \t".chars().collect();
            Value::Text(
                (0..length)
                    .map(|_| tc.draw(generators::sampled_from(alphabet.clone())))
                    .collect(),
            )
        };
        check(gpkg, index, &value);
    });
}

/// The options of the layer decide, as they do for a read.
#[test]
fn conversion_options_apply_to_writes() {
    let (_dir, gpkg) = create();
    let accepts = |column_type: &ColumnType, value: ValueRef<'_>, options| {
        let index = TYPES.iter().position(|t| t == column_type).unwrap();
        let layer = gpkg
            .attributes(&format!("t{index}"))
            .unwrap()
            .with_conversion_options(options);
        let mut writer = layer.writer().unwrap();
        writer.insert_row(None, &[value]).is_ok()
    };
    let (strict, lenient) = (ConversionOptions::strict(), ConversionOptions::lenient());
    let space = ValueRef::Text("2020-01-01 02:03:04");
    assert!(accepts(&ColumnType::DateTime, space, lenient));
    assert!(!accepts(&ColumnType::DateTime, space, strict));
    assert!(accepts(&ColumnType::Boolean, ValueRef::Integer(5), lenient));
    assert!(!accepts(&ColumnType::Boolean, ValueRef::Integer(5), strict));
    assert!(accepts(&ColumnType::Double, ValueRef::Integer(5), strict));
}

/// A rejected value leaves no row, with a geometry or without one.
#[test]
fn a_rejected_row_is_not_written() {
    let (_dir, gpkg) = create();
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts")
            .column(ColumnSpec::new("n", ColumnType::Integer))
            .geometry(GeometrySpec::new(GeometryType::Point, 4326)),
    )
    .unwrap();
    let layer = gpkg.layer("pts").unwrap();
    let mut wkb = vec![1, 1, 0, 0, 0];
    wkb.extend([0; 16]);
    let text = Value::Text("x".to_owned());
    let bad = || vec![Value::Integer(1), text.clone()].into_iter();
    let errors = [
        layer
            .write_all_wkb(bad().map(|v| NewFeature::new(wkb.clone(), vec![v])), 0)
            .unwrap_err(),
        layer
            .write_all(
                bad().map(|v| NewFeature::new(geo_types::Point::new(0.0, 0.0), vec![v])),
                0,
            )
            .unwrap_err(),
        layer
            .writer()
            .unwrap()
            .insert_wkb(None, &wkb, &[ValueRef::from(&text)])
            .unwrap_err(),
    ];
    for error in errors {
        assert_eq!(
            error.to_string(),
            "pts.n is declared Integer, which does not accept the text \"x\""
        );
    }
    let stored = gpkg
        .column_values("pts", "n", ConversionOptions::strict())
        .unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// A `DATETIME` that the strict form cannot express is rejected by
/// `write_all_wkb` too.
#[test]
fn write_all_wkb_checks_the_datetime_range() {
    let (_dir, gpkg) = create();
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts")
            .column(ColumnSpec::new("at", ColumnType::DateTime))
            .geometry(GeometrySpec::new(GeometryType::Point, 4326)),
    )
    .unwrap();
    let mut wkb = vec![1, 1, 0, 0, 0];
    wkb.extend([0; 16]);
    let before_year_zero = DateTime::parse_lenient("0000-01-01T00:00:00+01:00").unwrap();
    let row = NewFeature::new(wkb, vec![Value::DateTime(before_year_zero)]);
    match gpkg.layer("pts").unwrap().write_all_wkb([row], 0) {
        Err(Error::InvalidDateTimeValue { column, .. }) => assert_eq!(column, "at"),
        other => panic!("expected InvalidDateTimeValue, got {other:?}"),
    }
}
