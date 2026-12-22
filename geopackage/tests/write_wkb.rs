//! `Layer::write_all_wkb`, on the row-by-row and the bulk index paths.

#![expect(
    clippy::unwrap_used,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; the unwraps in these helpers are the intended failure mechanism"
)]

use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{ColumnSpec, GeoPackage, GeometrySpec, NewFeature, TableSchemaBuilder, Value};

fn create() -> (tempfile::TempDir, GeoPackage) {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    gpkg.create_layer(
        &TableSchemaBuilder::new("pts")
            .column(ColumnSpec::new("n", ColumnType::Integer))
            .geometry(GeometrySpec::new(GeometryType::Point, 4326)),
    )
    .unwrap();
    (dir, gpkg)
}

fn wkb(x: f64, y: f64) -> Vec<u8> {
    let mut bytes = vec![1, 1, 0, 0, 0];
    bytes.extend(x.to_le_bytes());
    bytes.extend(y.to_le_bytes());
    bytes
}

/// `count` points on the diagonal. Every tenth row has no geometry.
fn rows(count: i32) -> impl Iterator<Item = NewFeature<Vec<u8>>> {
    (0..count).map(|i| {
        let values = vec![Value::Integer(i.into())];
        if i % 10 == 9 {
            NewFeature::attributes(values)
        } else {
            NewFeature::new(wkb(i.into(), i.into()), values)
        }
    })
}

#[test]
fn rows_and_index_agree_on_both_paths() {
    // Below and above the default bulk threshold of 10,000 rows. `filter`
    // removes the lower size hint, as a stream from another language has none.
    for count in [50, 12_000] {
        let (_dir, gpkg) = create();
        let layer = gpkg.layer("pts").unwrap();
        let fids = layer
            .write_all_wkb(rows(count).filter(|_| true), 0)
            .unwrap();
        assert_eq!(fids, (1..=i64::from(count)).collect::<Vec<_>>());
        assert_eq!(layer.count().unwrap(), u64::from(count.unsigned_abs()));

        let audit = layer.audit_spatial_index().unwrap();
        assert!(audit.is_consistent(), "{count} rows: {audit:?}");
        let last = f64::from(count - 2);
        let extent = layer.extent().unwrap().unwrap();
        assert_eq!((extent.min_x, extent.max_y), (0.0, last));
    }
}

#[test]
fn invalid_wkb_rolls_the_write_back() {
    for count in [50, 12_000] {
        let (_dir, gpkg) = create();
        let layer = gpkg.layer("pts").unwrap();
        let bad = NewFeature::new(vec![1, 2, 3], vec![Value::Null]);
        layer
            .write_all_wkb(rows(count).chain([bad]), 0)
            .unwrap_err();
        assert_eq!(layer.count().unwrap(), 0);
        layer.write_all_wkb(rows(10), 0).unwrap();
        assert!(layer.audit_spatial_index().unwrap().is_consistent());
    }
}
