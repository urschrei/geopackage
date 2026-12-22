//! The Arrow schema a layer derives from its table schema.

#![cfg(feature = "arrow")]
#![expect(
    clippy::unwrap_used,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; the unwraps in these helpers are the intended failure mechanism"
)]

use arrow_schema::{DataType, TimeUnit};
use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{ColumnSpec, GeoPackage, GeometrySpec, Srs, TableSchemaBuilder};

/// A feature layer carrying one column per spec type, plus a column whose
/// declared type is outside the vocabulary.
fn typed_layer() -> (tempfile::TempDir, GeoPackage) {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    let builder = TableSchemaBuilder::new("things")
        .column(ColumnSpec::new("flag", ColumnType::Boolean))
        .column(ColumnSpec::new("tiny", ColumnType::TinyInt))
        .column(ColumnSpec::new("small", ColumnType::SmallInt))
        .column(ColumnSpec::new("medium", ColumnType::MediumInt))
        .column(ColumnSpec::new("big", ColumnType::Integer))
        .column(ColumnSpec::new("ratio", ColumnType::Float))
        .column(ColumnSpec::new("precise", ColumnType::Double))
        .column(ColumnSpec::new("label", ColumnType::Text(Some(64))))
        .column(ColumnSpec::new("payload", ColumnType::Blob(None)))
        .column(ColumnSpec::new("born", ColumnType::Date))
        .column(ColumnSpec::new("seen", ColumnType::DateTime))
        .column(ColumnSpec::new("required", ColumnType::Text(None)).not_null())
        .geometry(GeometrySpec::new(GeometryType::Point, 4326));
    gpkg.create_layer(&builder).unwrap();
    // A declared type outside the spec vocabulary, which `create_layer` has no
    // way to express, so it is added directly.
    gpkg.connection()
        .execute_batch("ALTER TABLE things ADD COLUMN odd VARCHAR(20)")
        .unwrap();
    (dir, gpkg)
}

#[test]
fn attribute_types_map_as_documented() {
    let (_dir, gpkg) = typed_layer();
    let schema = gpkg.layer("things").unwrap().arrow_schema().unwrap();

    let ty = |name: &str| schema.field_with_name(name).unwrap().data_type().clone();

    assert_eq!(ty("flag"), DataType::Boolean);
    // Every declared integer width collapses to Int64, because SQLite does not
    // enforce the width and a narrower Arrow type could truncate.
    for name in ["tiny", "small", "medium", "big"] {
        assert_eq!(ty(name), DataType::Int64, "{name}");
    }
    for name in ["ratio", "precise"] {
        assert_eq!(ty(name), DataType::Float64, "{name}");
    }
    // The declared TEXT length is informative and is not carried into Arrow.
    assert_eq!(ty("label"), DataType::Utf8);
    assert_eq!(ty("payload"), DataType::Binary);
    assert_eq!(ty("born"), DataType::Date32);
    assert_eq!(
        ty("seen"),
        DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
    );
}

#[test]
fn out_of_vocabulary_types_fall_back_to_sqlite_affinity() {
    let (_dir, gpkg) = typed_layer();
    let schema = gpkg.layer("things").unwrap().arrow_schema().unwrap();
    // VARCHAR(20) is not in the spec vocabulary, so `ColumnType::parse` gives
    // None. SQLite gives it TEXT affinity, and so do we: refusing to read it
    // would make the Arrow path useless on files written by other tools.
    assert_eq!(
        schema.field_with_name("odd").unwrap().data_type(),
        &DataType::Utf8
    );
}

#[test]
fn geometry_column_carries_the_geoarrow_extension() {
    let (_dir, gpkg) = typed_layer();
    let schema = gpkg.layer("things").unwrap().arrow_schema().unwrap();
    let geom = schema.field_with_name("geom").unwrap();

    assert_eq!(geom.data_type(), &DataType::Binary);
    assert_eq!(
        geom.metadata()
            .get("ARROW:extension:name")
            .map(String::as_str),
        Some("geoarrow.wkb")
    );
    let crs = geom.metadata().get("ARROW:extension:metadata").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(crs).unwrap();
    // GeoArrow prefers a full definition over a bare authority code, so the
    // layer's srs_id reaches the metadata as PROJJSON.
    assert_eq!(parsed["crs_type"], "projjson");
    // The top-level id is the CRS itself. Asserting on it rather than on the
    // string containing "4326" matters: the nested coordinate system, datum
    // and ellipsoid carry EPSG codes of their own.
    assert_eq!(parsed["crs"]["id"]["authority"], "EPSG");
    assert_eq!(parsed["crs"]["id"]["code"], 4326);
    assert_eq!(parsed["crs"]["type"], "GeographicCRS");
}

#[test]
fn undefined_srs_carries_no_crs() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("u.gpkg")).unwrap();
    // srs_id 0 is the spec's undefined-geographic value, so there is no CRS to
    // name and the metadata must not invent one.
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts").geometry(GeometrySpec::new(GeometryType::Point, 0)),
    )
    .unwrap();
    let schema = gpkg.layer("pts").unwrap().arrow_schema().unwrap();
    let geom = schema.field_with_name("geom").unwrap();
    assert_eq!(
        geom.metadata()
            .get("ARROW:extension:metadata")
            .map(String::as_str),
        Some("{}")
    );
}

#[test]
fn nullability_follows_the_table() {
    let (_dir, gpkg) = typed_layer();
    let schema = gpkg.layer("things").unwrap().arrow_schema().unwrap();
    let nullable = |name: &str| schema.field_with_name(name).unwrap().is_nullable();

    // An INTEGER PRIMARY KEY is SQLite's rowid alias and cannot hold NULL,
    // whether or not the column was declared NOT NULL.
    assert!(!nullable("fid"), "the primary key cannot be null");
    assert!(!nullable("required"), "a NOT NULL column is not nullable");
    assert!(nullable("label"), "an unconstrained column is nullable");
    assert!(nullable("geom"), "an unconstrained geometry is nullable");
}

#[test]
fn field_order_matches_the_table() {
    let (_dir, gpkg) = typed_layer();
    let layer = gpkg.layer("things").unwrap();
    let schema = layer.arrow_schema().unwrap();

    let arrow: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    let table: Vec<&str> = layer
        .schema()
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        arrow, table,
        "the geometry column stays where the table puts it"
    );
}

/// The CRS metadata of a layer whose SRS is `srs`.
fn crs_metadata_for(srs: &Srs) -> serde_json::Value {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("c.gpkg")).unwrap();
    assert!(gpkg.add_srs(srs).unwrap());
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts")
            .geometry(GeometrySpec::new(GeometryType::Point, srs.srs_id)),
    )
    .unwrap();
    let schema = gpkg.layer("pts").unwrap().arrow_schema().unwrap();
    let field = schema.field_with_name("geom").unwrap();
    serde_json::from_str(&field.metadata()["ARROW:extension:metadata"]).unwrap()
}

fn custom_srs() -> Srs {
    Srs {
        name: "site grid".to_owned(),
        srs_id: 100_000,
        organization: "NONE".to_owned(),
        organization_coordsys_id: 1,
        definition: r#"LOCAL_CS["site grid",UNIT["metre",1]]"#.to_owned(),
        description: None,
        definition_wkt2: None,
        epoch: None,
    }
}

#[test]
fn a_custom_srs_is_described_by_its_wkt() {
    let mut srs = custom_srs();
    assert_eq!(
        crs_metadata_for(&srs),
        serde_json::json!({ "crs": srs.definition })
    );

    let wkt2 = r#"ENGCRS["site grid",EDATUM["site"],CS[Cartesian,2],AXIS["x",east],AXIS["y",north],LENGTHUNIT["metre",1]]"#;
    srs.definition_wkt2 = Some(wkt2.to_owned());
    assert_eq!(
        crs_metadata_for(&srs),
        serde_json::json!({ "crs": wkt2, "crs_type": "wkt2:2019" })
    );
}

#[test]
fn a_custom_srs_without_a_definition_names_no_crs() {
    let mut srs = custom_srs();
    srs.definition = "undefined".to_owned();
    assert_eq!(crs_metadata_for(&srs), serde_json::json!({}));
}

#[test]
fn an_epsg_srs_is_identified_by_its_code_and_not_its_srs_id() {
    let mut srs = custom_srs();
    srs.organization = "epsg".to_owned();
    srs.organization_coordsys_id = 27700;
    let metadata = crs_metadata_for(&srs);
    assert_eq!(metadata["crs_type"], "projjson");
    assert_eq!(metadata["crs"]["id"]["code"], 27700);
}
