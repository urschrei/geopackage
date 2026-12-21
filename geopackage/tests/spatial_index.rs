//! Spatial-index lifecycle: `Layer::create_spatial_index`,
//! `drop_spatial_index`, and `repair_spatial_index`.
//!
//! These exercise the write-side index management on top of the read-side
//! `has_spatial_index` / `features_in`: building an index over an
//! already-populated table, its `gpkg_extensions` registration, and the
//! legacy-trigger repair path.

#![expect(
    clippy::unwrap_used,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; the unwraps in these helpers are the intended failure mechanism"
)]

use geo_types::{Coord, Geometry, LineString, MultiPoint, Point, Polygon};
use geopackage::core::gpb::{Envelope, encode_header};
use geopackage::core::triggers::{self, TriggerGeneration};
use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{
    BoundingBox, BulkIndexOptions, BulkVerification, ColumnSpec, Error, Finding, GeoPackage,
    GeometrySpec, NewFeature, SpatialIndexStatus, TableSchemaBuilder, Value, ValueRef,
};
use hegel::generators;
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;

/// A GPB blob for an empty point (empty flag + NaN coordinates, no envelope):
/// the population guard must skip this exactly as the triggers' `ST_IsEmpty`
/// check does.
fn gpb_empty_point(srs_id: i32) -> Vec<u8> {
    let mut blob = encode_header(srs_id, &Envelope::None, true, false);
    blob.push(1);
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&f64::NAN.to_le_bytes());
    blob.extend_from_slice(&f64::NAN.to_le_bytes());
    blob
}

/// A GPB blob for an XY point with an XY envelope (little-endian WKB).
fn gpb_point(srs_id: i32, x: f64, y: f64) -> Vec<u8> {
    let mut blob = encode_header(srs_id, &Envelope::Xy([x, x, y, y]), false, false);
    blob.push(1);
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&x.to_le_bytes());
    blob.extend_from_slice(&y.to_le_bytes());
    blob
}

/// Add a `pts(fid, name, geom)` feature layer to `gpkg` and populate it with
/// the given `(fid, x, y)` points via the high-level writer. Coordinates are
/// chosen exact-in-`f32` by callers so the index (which stores `f32` bounds)
/// compares equal to the header envelope.
fn add_points_layer(gpkg: &GeoPackage, points: &[(i64, f64, f64)]) {
    let builder = TableSchemaBuilder::new("pts")
        .column(ColumnSpec::new("name", ColumnType::Text(None)))
        .geometry(GeometrySpec::new(GeometryType::Point, 4326))
        // This file tests the index lifecycle, so it builds the index itself
        // rather than taking the one `create_layer` now makes by default.
        .spatial_index(false);
    let layer = gpkg.create_layer(&builder).unwrap();
    let mut writer = layer.writer().unwrap();
    for &(fid, x, y) in points {
        writer
            .insert(Some(fid), &Point::new(x, y), &[ValueRef::Null])
            .unwrap();
    }
    writer.commit().unwrap();
}

/// Create an on-disk GeoPackage in a fresh tempdir, carrying the `pts` layer
/// from [`add_points_layer`].
fn gpkg_with_points(points: &[(i64, f64, f64)]) -> (tempfile::TempDir, GeoPackage) {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    add_points_layer(&gpkg, points);
    (dir, gpkg)
}

/// As [`gpkg_with_points`], but held entirely in SQLite's private per-connection
/// in-memory database (the `:memory:` filename) rather than in a file.
///
/// The property tests below build a whole GeoPackage (or two) per generated
/// case, and that cost is dominated by the container, not by the number of
/// points: measured per case, a fixture with 26 points costs the same as one
/// with none. On Windows CI, where creating a file, cycling a rollback journal
/// per transaction and syncing all cost orders of magnitude more than on
/// macOS/Linux, this reached roughly 3.8s per case and tripped hegel's
/// `TooSlow` health check, which requires 10 valid cases inside 30s. Dropping
/// the file removes that term on every platform, so the input space stays as
/// wide as it was rather than being trimmed to buy back time.
///
/// Nothing these properties assert depends on the container being a file: they
/// compare rtree table contents against a triggered build and against an `ST_*`
/// scan of the same database. The example-based tests in this file exercise the
/// same index-building code over real files.
fn in_memory_with_points(points: &[(i64, f64, f64)]) -> GeoPackage {
    let gpkg = GeoPackage::create(Path::new(":memory:")).unwrap();
    add_points_layer(&gpkg, points);
    gpkg
}

/// The rtree contents as `(id, minx, maxx, miny, maxy)`, ordered by id.
fn rtree_rows(conn: &Connection) -> Vec<(i64, f64, f64, f64, f64)> {
    let mut stmt = conn
        .prepare("SELECT id, minx, maxx, miny, maxy FROM rtree_pts_geom ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// The packed node blobs behind the rtree, as `(nodeno, data)` ordered by node.
///
/// Where [`rtree_rows`] compares what an index contains, this compares the tree
/// it is stored as: two indexes holding the same entries still differ here if
/// they were built by different means or in a different order.
fn rtree_nodes(conn: &Connection) -> Vec<(i64, Vec<u8>)> {
    let mut stmt = conn
        .prepare("SELECT nodeno, data FROM rtree_pts_geom_node ORDER BY nodeno")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A manual envelope scan of the user table via the registered `ST_*`
/// functions, with the same NULL/empty guard the population statement uses:
/// `(fid, minx, maxx, miny, maxy)` ordered by fid. This is the reference the
/// index contents must match.
fn envelope_scan(conn: &Connection) -> Vec<(i64, f64, f64, f64, f64)> {
    let mut stmt = conn
        .prepare(
            "SELECT fid, ST_MinX(geom), ST_MaxX(geom), ST_MinY(geom), ST_MaxY(geom) \
             FROM pts WHERE geom NOT NULL AND NOT ST_IsEmpty(geom) ORDER BY fid",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// The trigger names present for the `pts.geom` rtree, from `sqlite_master`.
fn trigger_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'pts'")
        .unwrap();
    let mut names: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    names.sort();
    names
}

fn generation(conn: &Connection) -> TriggerGeneration {
    triggers::classify_triggers(
        trigger_names(conn).iter().map(String::as_str),
        "pts",
        "geom",
    )
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .optional()
    .unwrap()
    .is_some()
}

#[test]
fn create_populates_index_matching_envelope_scan() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
    let layer = gpkg.layer("pts").unwrap();
    assert!(!layer.has_spatial_index().unwrap());

    layer.create_spatial_index().unwrap();

    let conn = gpkg.connection();
    // The index contents match a manual envelope scan of the source rows.
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    // The freshly built index is the 1.4 generation.
    assert!(layer.has_spatial_index().unwrap());
    assert_eq!(generation(conn), TriggerGeneration::V1_4);
}

#[test]
fn extension_row_matches_spec_strings() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    let (table_name, column_name, extension_name, definition, scope): (
        String,
        String,
        String,
        String,
        String,
    ) = gpkg
        .connection()
        .query_row(
            "SELECT table_name, column_name, extension_name, definition, scope \
             FROM gpkg_extensions WHERE extension_name = 'gpkg_rtree_index'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(table_name, "pts");
    assert_eq!(column_name, "geom");
    // Spec Annex F.3 requirements 75/76: extension_name and scope are
    // prescribed verbatim; definition is a permalink to the extension section.
    assert_eq!(extension_name, "gpkg_rtree_index");
    assert_eq!(scope, "write-only");
    assert_eq!(
        definition,
        "http://www.geopackage.org/spec140/#extension_rtree"
    );
    // The constants used to write the row are the same spec strings.
    assert_eq!(extension_name, triggers::EXTENSION_NAME);
    assert_eq!(definition, triggers::EXTENSION_DEFINITION);
    assert_eq!(scope, triggers::EXTENSION_SCOPE);
}

#[test]
fn create_skips_null_and_empty_geometries() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 10.0, 20.0)]);
    let conn = gpkg.connection();
    // A NULL geometry and a raw empty-point geometry, alongside the real point.
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (2, 'null', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (3, 'empty', ?1)",
        [gpb_empty_point(4326)],
    )
    .unwrap();

    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    // Only the non-empty, non-NULL geometry is indexed.
    let ids: Vec<i64> = rtree_rows(conn).into_iter().map(|r| r.0).collect();
    assert_eq!(ids, vec![1]);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

#[test]
fn features_in_uses_vtab_with_identical_results() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 0.0, 0.0), (2, 50.0, 50.0), (3, 100.0, 100.0)]);
    let layer = gpkg.layer("pts").unwrap();
    let bbox = BoundingBox::new(40.0, 40.0, 60.0, 60.0);

    layer.create_spatial_index().unwrap();
    assert!(layer.has_spatial_index().unwrap());

    // The query plan uses the rtree virtual table.
    let plan = query_plan(gpkg.connection(), &layer.features_in_sql().unwrap());
    assert!(
        plan.contains("VIRTUAL TABLE INDEX"),
        "expected rtree vtab in plan, got: {plan}"
    );

    let indexed: Vec<i64> = layer
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(indexed, vec![2]);

    // Dropping the index changes the plan to a scan and yields identical rows.
    layer.drop_spatial_index().unwrap();
    assert!(!layer.has_spatial_index().unwrap());
    let scan_plan = query_plan(gpkg.connection(), &layer.features_in_sql().unwrap());
    assert!(
        !scan_plan.contains("VIRTUAL TABLE INDEX"),
        "expected a full scan after drop, got: {scan_plan}"
    );
    let scanned: Vec<i64> = layer
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(indexed, scanned);
}

/// The `EXPLAIN QUERY PLAN` detail lines for `sql`, joined. The rtree form
/// has four placeholders (the query box) and the full-scan form none; both
/// are bound with the right number of dummy values.
fn query_plan(conn: &Connection, sql: &str) -> String {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let params = vec![0.0f64; stmt.parameter_count()];
    let details: Vec<String> = stmt
        .query_map(rusqlite::params_from_iter(params.iter()), |r| {
            r.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    details.join("\n")
}

#[test]
fn upsert_through_new_index_maintains_rtree() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let conn = gpkg.connection();

    // An UPSERT that updates the existing row's geometry: the pre-1.4 update1
    // trigger corrupted this; the 1.4 update6/update7 pair handles it.
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (1, 'b', ?1) \
         ON CONFLICT (fid) DO UPDATE SET geom = excluded.geom, name = excluded.name",
        [gpb_point(4326, 9.0, 9.0)],
    )
    .unwrap();

    let rows = rtree_rows(conn);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, 1);
    assert!((rows[0].1 - 9.0).abs() < 1e-6);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

#[test]
fn drop_removes_triggers_vtab_and_extension_row() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0), (2, 2.0, 2.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let conn = gpkg.connection();
    assert!(table_exists(conn, "rtree_pts_geom"));
    assert!(!trigger_names(conn).is_empty());

    layer.drop_spatial_index().unwrap();

    // Triggers, the virtual table, and the extension row are gone.
    assert!(trigger_names(conn).is_empty());
    assert!(!table_exists(conn, "rtree_pts_geom"));
    let ext_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM gpkg_extensions WHERE extension_name = 'gpkg_rtree_index'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ext_rows, 0);
    // The gpkg_extensions table itself and the user table survive.
    assert!(table_exists(conn, "gpkg_extensions"));
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM pts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);

    // Drop is idempotent.
    layer.drop_spatial_index().unwrap();
    assert!(!table_exists(conn, "rtree_pts_geom"));
}

/// Install the GeoPackage 1.3.1 (pre-1.4) rtree trigger set for `pts.geom`,
/// verbatim from Annex F.3 of the 1.3.1 standard (with placeholders `<t>`=pts,
/// `<c>`=geom, `<i>`=fid substituted). The buggy `update1` and `update3`
/// triggers mark this as [`TriggerGeneration::PreV1_4`].
fn install_legacy_triggers(conn: &Connection) {
    conn.execute_batch(
        "CREATE TRIGGER \"rtree_pts_geom_insert\" AFTER INSERT ON \"pts\"
           WHEN (new.geom NOT NULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN
           INSERT OR REPLACE INTO rtree_pts_geom VALUES (
             NEW.fid,
             ST_MinX(NEW.geom), ST_MaxX(NEW.geom),
             ST_MinY(NEW.geom), ST_MaxY(NEW.geom)
           );
         END;
         CREATE TRIGGER \"rtree_pts_geom_update1\" AFTER UPDATE OF geom ON \"pts\"
           WHEN OLD.fid = NEW.fid AND
                (NEW.geom NOTNULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN
           INSERT OR REPLACE INTO rtree_pts_geom VALUES (
             NEW.fid,
             ST_MinX(NEW.geom), ST_MaxX(NEW.geom),
             ST_MinY(NEW.geom), ST_MaxY(NEW.geom)
           );
         END;
         CREATE TRIGGER \"rtree_pts_geom_update2\" AFTER UPDATE OF geom ON \"pts\"
           WHEN OLD.fid = NEW.fid AND
                (NEW.geom ISNULL OR ST_IsEmpty(NEW.geom))
         BEGIN
           DELETE FROM rtree_pts_geom WHERE id = OLD.fid;
         END;
         CREATE TRIGGER \"rtree_pts_geom_update3\" AFTER UPDATE ON \"pts\"
           WHEN OLD.fid != NEW.fid AND
                (NEW.geom NOTNULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN
           DELETE FROM rtree_pts_geom WHERE id = OLD.fid;
           INSERT OR REPLACE INTO rtree_pts_geom VALUES (
             NEW.fid,
             ST_MinX(NEW.geom), ST_MaxX(NEW.geom),
             ST_MinY(NEW.geom), ST_MaxY(NEW.geom)
           );
         END;
         CREATE TRIGGER \"rtree_pts_geom_update4\" AFTER UPDATE ON \"pts\"
           WHEN OLD.fid != NEW.fid AND
                (NEW.geom ISNULL OR ST_IsEmpty(NEW.geom))
         BEGIN
           DELETE FROM rtree_pts_geom WHERE id IN (OLD.fid, NEW.fid);
         END;
         CREATE TRIGGER \"rtree_pts_geom_delete\" AFTER DELETE ON \"pts\"
           WHEN old.geom NOT NULL
         BEGIN
           DELETE FROM rtree_pts_geom WHERE id = OLD.fid;
         END;",
    )
    .unwrap();
}

#[test]
fn repair_upgrades_legacy_triggers_to_v1_4() {
    // Rows exist before any triggers, so the legacy index below starts stale.
    let (_dir, gpkg) = gpkg_with_points(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
    let conn = gpkg.connection();

    // Hand-build a pre-1.4 index: the virtual table, the legacy trigger set,
    // and a deliberately wrong rtree row so the rebuild is observable.
    conn.execute_batch(&triggers::create_rtree_table_sql("pts", "geom").unwrap())
        .unwrap();
    install_legacy_triggers(conn);
    conn.execute(
        "INSERT INTO rtree_pts_geom VALUES (999, 1000.0, 1000.0, 1000.0, 1000.0)",
        [],
    )
    .unwrap();
    assert_eq!(generation(conn), TriggerGeneration::PreV1_4);

    let layer = gpkg.layer("pts").unwrap();
    layer.repair_spatial_index().unwrap();

    // The trigger set is now 1.4, and the index content matches the rows
    // (the bogus id 999 is gone, the real rows are present).
    assert_eq!(generation(conn), TriggerGeneration::V1_4);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    let ids: Vec<i64> = rtree_rows(conn).into_iter().map(|r| r.0).collect();
    assert_eq!(ids, vec![1, 2, 3]);
}

#[test]
fn repair_on_v1_4_is_a_noop() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 10.0, 20.0), (2, -5.0, 7.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let conn = gpkg.connection();

    let triggers_before = trigger_names(conn);
    let rtree_before = rtree_rows(conn);

    layer.repair_spatial_index().unwrap();

    assert_eq!(trigger_names(conn), triggers_before);
    assert_eq!(rtree_rows(conn), rtree_before);
    assert_eq!(generation(conn), TriggerGeneration::V1_4);
}

/// The 1.4 trigger suffixes, as `create_spatial_index` installs them.
const V1_4_TRIGGERS: [&str; 7] = [
    "insert", "update2", "update4", "update5", "update6", "update7", "delete",
];

fn bbox_fids(layer: &geopackage::Layer<'_>, bbox: BoundingBox) -> Vec<i64> {
    let mut fids: Vec<i64> = layer
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    fids.sort_unstable();
    fids
}

/// Losing any one trigger makes the index stale at once: it is not used for
/// queries, so writes the missing trigger lets past cannot produce wrong
/// rows, `validate` reports it before any write has drifted, and
/// `repair_spatial_index` reinstalls the whole set. Before the completeness
/// check, each of these classified as `Current` from the names that were
/// left, queries used the index, and repair was a no-op.
#[test]
fn an_index_missing_any_one_trigger_is_stale_and_repairable() {
    for missing in V1_4_TRIGGERS {
        let gpkg = in_memory_with_points(&[(1, 0.0, 0.0), (2, 50.0, 50.0)]);
        let layer = gpkg.layer("pts").unwrap();
        layer.create_spatial_index().unwrap();
        let conn = gpkg.connection();
        conn.execute_batch(&format!("DROP TRIGGER \"rtree_pts_geom_{missing}\""))
            .unwrap();

        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Stale,
            "without {missing}"
        );
        assert!(!layer.has_spatial_index().unwrap(), "without {missing}");
        let findings = gpkg.validate().unwrap();
        assert!(
            findings.iter().any(|f| matches!(
                f,
                geopackage::Finding::StaleSpatialIndex { table_name } if table_name == "pts"
            )),
            "without {missing}: {findings:?}"
        );

        // One write of each kind, so whichever trigger is missing, some write
        // reaches the table without reaching the index.
        conn.execute(
            "INSERT INTO pts (fid, name, geom) VALUES (3, 'c', ?1)",
            [gpb_point(4326, 52.0, 52.0)],
        )
        .unwrap();
        conn.execute(
            "UPDATE pts SET geom = ?1 WHERE fid = 1",
            [gpb_point(4326, 51.0, 49.0)],
        )
        .unwrap();
        conn.execute("UPDATE pts SET fid = 4 WHERE fid = 3", [])
            .unwrap();
        conn.execute(
            "UPDATE pts SET geom = ?1 WHERE fid = 4",
            [gpb_empty_point(4326)],
        )
        .unwrap();
        // Not followed by an empty-to-non-empty update of the same row: with
        // `update2` gone, the emptied row's entry is still in the tree, and
        // `update7`'s plain INSERT then fails on the UNIQUE id. A partial set
        // can make writes fail, not just drift.
        conn.execute(
            "INSERT INTO pts (fid, name, geom) VALUES (5, 'e', ?1)",
            [gpb_point(4326, 55.0, 55.0)],
        )
        .unwrap();
        conn.execute("DELETE FROM pts WHERE fid = 2", []).unwrap();

        let bbox = BoundingBox::new(40.0, 40.0, 60.0, 60.0);
        assert_eq!(bbox_fids(&layer, bbox), [1, 5], "scan without {missing}");

        layer.repair_spatial_index().unwrap();
        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Current,
            "after repairing {missing}"
        );
        let mut expected: Vec<String> = V1_4_TRIGGERS
            .iter()
            .map(|s| format!("rtree_pts_geom_{s}"))
            .collect();
        expected.sort();
        assert_eq!(trigger_names(conn), expected);
        assert_eq!(rtree_rows(conn), envelope_scan(conn));
        assert!(layer.audit_spatial_index().unwrap().is_consistent());
        assert!(layer.has_spatial_index().unwrap());
        assert_eq!(bbox_fids(&layer, bbox), [1, 5], "index after {missing}");
    }
}

/// A complete set with a stray legacy trigger is mixed, which is `Legacy`
/// and still used: every write is maintained, by both generations.
#[test]
fn a_complete_set_with_a_stray_legacy_trigger_is_legacy() {
    let gpkg = in_memory_with_points(&[(1, 0.0, 0.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    gpkg.connection()
        .execute_batch(
            "CREATE TRIGGER rtree_pts_geom_update1 AFTER UPDATE OF geom ON pts \
             BEGIN SELECT 1; END",
        )
        .unwrap();
    assert_eq!(
        layer.spatial_index_status().unwrap(),
        SpatialIndexStatus::Legacy
    );
    assert!(layer.has_spatial_index().unwrap());
}

/// Partial damage to both halves, a missing trigger and a missing virtual
/// table, is stale, and repair puts back both.
#[test]
fn a_partial_set_without_its_table_is_stale_and_repairable() {
    let gpkg = in_memory_with_points(&[(1, 0.0, 0.0), (2, 5.0, 5.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let conn = gpkg.connection();
    conn.execute_batch("DROP TRIGGER rtree_pts_geom_insert; DROP TABLE rtree_pts_geom;")
        .unwrap();
    assert_eq!(
        layer.spatial_index_status().unwrap(),
        SpatialIndexStatus::Stale
    );
    layer.repair_spatial_index().unwrap();
    assert_eq!(
        layer.spatial_index_status().unwrap(),
        SpatialIndexStatus::Current
    );
    assert!(table_exists(conn, "rtree_pts_geom"));
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

#[test]
fn repair_without_index_errors() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    let err = layer.repair_spatial_index().unwrap_err();
    assert!(
        matches!(err, geopackage::Error::NoSpatialIndex { .. }),
        "expected NoSpatialIndex, got {err:?}"
    );
}

#[test]
fn create_on_already_indexed_errors() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let err = layer.create_spatial_index().unwrap_err();
    assert!(
        matches!(err, geopackage::Error::SpatialIndexExists { .. }),
        "expected SpatialIndexExists, got {err:?}"
    );
}

#[test]
fn create_on_attribute_layer_errors() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
    let builder =
        TableSchemaBuilder::new("notes").column(ColumnSpec::new("body", ColumnType::Text(None)));
    let layer = gpkg.create_attributes_table(&builder).unwrap();
    let err = layer.create_spatial_index().unwrap_err();
    assert!(
        matches!(err, geopackage::Error::NoGeometryColumn { .. }),
        "expected NoGeometryColumn, got {err:?}"
    );
}

// --- property tests -----------------------------------------------------------
//
// The drawn geometries are points, line strings, polygons and multi-points,
// each sometimes empty, and NULL. Two coordinate generators feed them.
// `f32`-exact coordinates make the index's `f32` bounds equal the `ST_*`
// envelope, so those properties compare with `==`. Coordinates from the whole
// `f64` domain make the documented relation containment, and the bulk and
// triggered builds must still agree bit for bit, because the bulk build rounds
// each bound as the RTree module does.

/// Draws any finite `f32`, subnormals included, widened to `f64`.
///
/// The RTree stores 32-bit bounds (minima rounded down, maxima rounded up), so
/// only for `f32`-exact coordinates does the stored bound equal the `ST_*`
/// envelope exactly, which is what lets these property tests compare the index
/// to the scan with `==` rather than a containment tolerance.
fn draw_f32_coord(tc: &hegel::TestCase) -> f64 {
    f64::from(
        tc.draw(
            generators::floats::<f32>()
                .allow_nan(false)
                .allow_infinity(false),
        ),
    )
}

/// Draws any `f64`: NaN, the infinities, subnormals and magnitudes beyond the
/// `f32` range included.
fn draw_any_coord(tc: &hegel::TestCase) -> f64 {
    tc.draw(generators::floats::<f64>())
}

type DrawCoord = fn(&hegel::TestCase) -> f64;

/// Draws a geometry, or `None` for a NULL one. Line strings, polygon rings and
/// multi-points have up to five coordinates, and none is an empty geometry, as
/// is a point with NaN coordinates.
fn draw_geometry(tc: &hegel::TestCase, coord: DrawCoord) -> Option<Geometry<f64>> {
    let coords = |tc: &hegel::TestCase| -> Vec<Coord<f64>> {
        let count = tc.draw(generators::integers::<usize>().min_value(0).max_value(5));
        (0..count)
            .map(|_| Coord {
                x: coord(tc),
                y: coord(tc),
            })
            .collect()
    };
    let geometry: Geometry<f64> =
        match tc.draw(generators::integers::<u8>().min_value(0).max_value(5)) {
            0 => return None,
            1 => Point::new(coord(tc), coord(tc)).into(),
            2 => Point::new(f64::NAN, f64::NAN).into(),
            3 => LineString::new(coords(tc)).into(),
            4 => Polygon::new(LineString::new(coords(tc)), vec![]).into(),
            _ => MultiPoint::new(coords(tc).into_iter().map(Point::from).collect()).into(),
        };
    Some(geometry)
}

/// A GeoPackage in SQLite's in-memory database with a `pts(fid, name, geom)`
/// layer of any geometry type and no spatial index, holding `features`.
///
/// In memory for the reason [`in_memory_with_points`] gives.
fn in_memory_with_features(features: &[(i64, Option<Geometry<f64>>)]) -> GeoPackage {
    let gpkg = GeoPackage::create(Path::new(":memory:")).unwrap();
    let builder = TableSchemaBuilder::new("pts")
        .column(ColumnSpec::new("name", ColumnType::Text(None)))
        .geometry(GeometrySpec::new(GeometryType::Geometry, 4326))
        .spatial_index(false);
    let layer = gpkg.create_layer(&builder).unwrap();
    let mut writer = layer.writer().unwrap();
    for (fid, geometry) in features {
        match geometry {
            Some(geometry) => writer.insert(Some(*fid), geometry, &[ValueRef::Null]),
            None => writer.insert_row(Some(*fid), &[ValueRef::Null]),
        }
        .unwrap();
    }
    writer.commit().unwrap();
    gpkg
}

/// Draws up to `max` features with fids from 1, with geometries from `coord`.
fn draw_features(
    tc: &hegel::TestCase,
    coord: DrawCoord,
    max: usize,
) -> Vec<(i64, Option<Geometry<f64>>)> {
    let count = tc.draw(generators::integers::<usize>().min_value(0).max_value(max));
    (1..=(count as i64))
        .map(|fid| (fid, draw_geometry(tc, coord)))
        .collect()
}

/// A GPB blob of a drawn geometry, or NULL, for the SQL write operations.
fn gpb(geometry: Option<&Geometry<f64>>) -> Option<Vec<u8>> {
    geometry.map(|geometry| {
        geopackage::core::geometry::encode_gpb(geometry, 4326)
            .unwrap()
            .0
    })
}

/// Applies one drawn write to `pts`, through the writer or through SQL, over
/// a small fid space so that writes often meet existing rows.
///
/// A write that SQLite rejects as a constraint violation, such as an insert or
/// a change of fid onto a fid that is in use, is part of the domain: the index
/// must still match the table afterwards. Any other error fails the test.
fn apply_drawn_write(tc: &hegel::TestCase, gpkg: &GeoPackage, coord: DrawCoord) {
    let layer = gpkg.layer("pts").unwrap();
    let conn = gpkg.connection();
    let fid = tc.draw(generators::integers::<i64>().min_value(1).max_value(8));
    let op = tc.draw(generators::integers::<u8>().min_value(0).max_value(8));
    tc.event(format!("write {op}"));
    let result: geopackage::Result<()> = match op {
        // An upsert through SQL: the case the pre-1.4 `update1` trigger
        // corrupted.
        0 => conn
            .execute(
                "INSERT INTO pts (fid, geom) VALUES (?1, ?2) \
                 ON CONFLICT(fid) DO UPDATE SET geom = excluded.geom",
                rusqlite::params![fid, gpb(draw_geometry(tc, coord).as_ref())],
            )
            .map(drop)
            .map_err(Error::from),
        // A geometry update through SQL.
        1 => conn
            .execute(
                "UPDATE pts SET geom = ?2 WHERE fid = ?1",
                rusqlite::params![fid, gpb(draw_geometry(tc, coord).as_ref())],
            )
            .map(drop)
            .map_err(Error::from),
        // A change of primary key, which the update triggers must follow.
        2 => {
            let to = tc.draw(generators::integers::<i64>().min_value(1).max_value(8));
            conn.execute("UPDATE pts SET fid = ?2 WHERE fid = ?1", [fid, to])
                .map(drop)
                .map_err(Error::from)
        }
        // An update of the other columns only, which leaves the geometry as
        // it was.
        3 => conn
            .execute("UPDATE pts SET name = 'x' WHERE fid = ?1", [fid])
            .map(drop)
            .map_err(Error::from),
        4 => conn
            .execute("DELETE FROM pts WHERE fid = ?1", [fid])
            .map(drop)
            .map_err(Error::from),
        // The writer, which encodes the geometry itself.
        5 => {
            let mut writer = layer.writer().unwrap();
            let inserted = match draw_geometry(tc, coord) {
                Some(geometry) => writer.insert(Some(fid), &geometry, &[ValueRef::Null]),
                None => writer.insert_row(Some(fid), &[ValueRef::Null]),
            };
            inserted.and_then(|_| writer.commit())
        }
        6 => {
            let mut writer = layer.writer().unwrap();
            match draw_geometry(tc, coord) {
                Some(geometry) => writer.update(fid, &geometry, &[ValueRef::Null]).unwrap(),
                None => writer.update_row(fid, &[ValueRef::Null]).unwrap(),
            };
            writer.commit()
        }
        7 => {
            let mut writer = layer.writer().unwrap();
            writer.delete(fid).unwrap();
            writer.commit()
        }
        _ => {
            let mut writer = layer.writer().unwrap();
            writer
                .update_columns(fid, &[("name", ValueRef::Text("y"))])
                .unwrap();
            writer.commit()
        }
    };
    if let Err(error) = result {
        let constraint = matches!(
            &error,
            Error::Sqlite(rusqlite::Error::SqliteFailure(failure, _))
                if failure.code == rusqlite::ErrorCode::ConstraintViolation
        );
        assert!(constraint, "write {op} at fid {fid} failed: {error:?}");
    }
}

/// Builds the index through a drawn path, the triggered build or the bulk
/// build.
fn create_index_by_a_drawn_path(tc: &hegel::TestCase, gpkg: &GeoPackage) {
    let options = if tc.draw(generators::booleans()) {
        BulkIndexOptions::always_bulk()
    } else {
        BulkIndexOptions::never_bulk()
    };
    gpkg.layer("pts")
        .unwrap()
        .create_spatial_index_with(options)
        .unwrap();
}

/// The RTree contents provably match a full-scan rebuild after an arbitrary
/// sequence of writes through the writer and through SQL, with the initial
/// index built through either the triggered or the bulk path, for
/// `f32`-exact coordinates.
///
/// The oracle is independent of the index: `envelope_scan` recomputes the
/// expected contents directly from the current table rows via the `ST_*`
/// functions with the same NULL/empty guard, so it can never agree with a buggy
/// trigger set by construction.
#[hegel::test]
fn rtree_tracks_full_scan_through_write_ops(tc: hegel::TestCase) {
    let gpkg = in_memory_with_features(&draw_features(&tc, draw_f32_coord, 10));
    create_index_by_a_drawn_path(&tc, &gpkg);
    let conn = gpkg.connection();
    assert_eq!(
        rtree_rows(conn),
        envelope_scan(conn),
        "index diverged from the scan right after the initial build"
    );

    // Checks the invariant after every step, so that a failing sequence
    // shrinks to the step that broke it.
    let n_ops = tc.draw(generators::integers::<usize>().min_value(0).max_value(40));
    for step in 0..n_ops {
        apply_drawn_write(&tc, &gpkg, draw_f32_coord);
        assert_eq!(
            rtree_rows(conn),
            envelope_scan(conn),
            "index diverged from the scan after op {step}"
        );
    }
}

/// Returns `true` if an index entry `(id, minx, maxx, miny, maxy)` covers a
/// scanned envelope of the same row, by the rule `SpatialIndexAudit::not_covering`
/// documents: each bound is on the outer side of the envelope's, except that a
/// value beyond the `f32` range may have an infinite bound on its own side, and
/// a value in the `f32` subnormal range may have a bound up to one `f32` step
/// inward.
fn entry_covers(entry: (i64, f64, f64, f64, f64), envelope: (i64, f64, f64, f64, f64)) -> bool {
    let f32_max = f64::from(f32::MAX);
    let subnormal = |value: f64| value.abs() < f64::from(f32::MIN_POSITIVE);
    let step = f64::from(f32::from_bits(1));
    let low = |stored: f64, value: f64| {
        stored <= value
            || (value > f32_max && stored == f64::INFINITY)
            || (subnormal(value) && stored - value <= step)
    };
    let high = |stored: f64, value: f64| {
        stored >= value
            || (value < -f32_max && stored == f64::NEG_INFINITY)
            || (subnormal(value) && value - stored <= step)
    };
    entry.0 == envelope.0
        && low(entry.1, envelope.1)
        && high(entry.2, envelope.2)
        && low(entry.3, envelope.3)
        && high(entry.4, envelope.4)
}

/// For coordinates from the whole `f64` domain, the index has one entry for
/// each row that the scan finds, and each entry covers that row's envelope:
/// the RTree rounds minima down and maxima up to `f32`.
#[hegel::test]
fn rtree_contains_every_envelope_through_write_ops(tc: hegel::TestCase) {
    let gpkg = in_memory_with_features(&draw_features(&tc, draw_any_coord, 10));
    create_index_by_a_drawn_path(&tc, &gpkg);
    let conn = gpkg.connection();

    let n_ops = tc.draw(generators::integers::<usize>().min_value(0).max_value(40));
    for step in 0..=n_ops {
        if step > 0 {
            apply_drawn_write(&tc, &gpkg, draw_any_coord);
        }
        let entries = rtree_rows(conn);
        let envelopes = envelope_scan(conn);
        assert_eq!(entries.len(), envelopes.len(), "after op {step}");
        for (entry, envelope) in entries.into_iter().zip(envelopes) {
            assert!(
                entry_covers(entry, envelope),
                "entry {entry:?} does not cover {envelope:?} after op {step}"
            );
        }
    }
}

/// `audit_spatial_index` reports an index that the triggers maintained as
/// consistent, after any sequence of writes over coordinates from the whole
/// `f64` domain, with the initial index from either build path.
#[hegel::test]
fn the_audit_accepts_a_maintained_index(tc: hegel::TestCase) {
    let gpkg = in_memory_with_features(&draw_features(&tc, draw_any_coord, 10));
    create_index_by_a_drawn_path(&tc, &gpkg);
    let n_ops = tc.draw(generators::integers::<usize>().min_value(0).max_value(20));
    for _ in 0..n_ops {
        apply_drawn_write(&tc, &gpkg, draw_any_coord);
    }
    let audit = gpkg.layer("pts").unwrap().audit_spatial_index().unwrap();
    assert!(audit.is_consistent(), "{audit:?}");
}

/// `audit_spatial_index` finds a drawn corruption of a correct index: a
/// deleted entry is missing, an entry for a row with no indexable geometry is
/// extra, and an entry moved off its geometry does not cover it.
#[hegel::test]
fn the_audit_finds_a_corrupted_entry(tc: hegel::TestCase) {
    let gpkg = in_memory_with_features(&draw_features(&tc, draw_f32_coord, 10));
    create_index_by_a_drawn_path(&tc, &gpkg);
    let conn = gpkg.connection();
    let entries = rtree_rows(conn);
    let corruption = tc.draw(generators::integers::<u8>().min_value(0).max_value(2));
    match corruption {
        0 | 2 => {
            tc.assume(!entries.is_empty());
            let (id, ..) = tc.draw(generators::sampled_from(entries));
            if corruption == 0 {
                conn.execute("DELETE FROM rtree_pts_geom WHERE id = ?1", [id])
                    .unwrap();
            } else {
                // Moves the entry to a box that excludes every finite
                // envelope point on the x axis, below the smallest `f32`.
                conn.execute(
                    "UPDATE rtree_pts_geom SET minx = -3.4e38, maxx = -3.4e38 WHERE id = ?1",
                    [id],
                )
                .unwrap();
                let envelope = envelope_scan(conn)
                    .into_iter()
                    .find(|row| row.0 == id)
                    .unwrap();
                tc.assume(envelope.1 > -3.4e38);
            }
        }
        _ => {
            let id = tc.draw(
                generators::integers::<i64>()
                    .min_value(1_000)
                    .max_value(2_000),
            );
            conn.execute("INSERT INTO rtree_pts_geom VALUES (?1, 0, 0, 0, 0)", [id])
                .unwrap();
        }
    }
    let audit = gpkg.layer("pts").unwrap().audit_spatial_index().unwrap();
    let found = match corruption {
        0 => audit.missing,
        1 => audit.extra,
        _ => audit.not_covering,
    };
    assert_eq!(found, 1, "corruption {corruption}: {audit:?}");
    assert!(!audit.is_consistent());
}

/// The index entries by the bits of each bound, so that two indexes compare
/// exactly, NaN and the sign of zero included.
fn rtree_bits(conn: &Connection) -> Vec<(i64, [u64; 4])> {
    rtree_rows(conn)
        .into_iter()
        .map(|(id, min_x, max_x, min_y, max_y)| {
            (id, [min_x, max_x, min_y, max_y].map(f64::to_bits))
        })
        .collect()
}

/// Asserts that a bulk-built index has the contents of a triggered one.
///
/// From SQLite 3.54.1 the RTree module stores the nearest outward `f32`, as the
/// bulk build does, and the two are equal bit for bit. Earlier versions scale
/// the value instead, which can give a bound on either side of the nearest
/// outward one, so there each bound is compared to within one `f32` step.
fn assert_same_index(bulk: &Connection, triggered: &Connection) {
    if rusqlite::version_number() >= 3_054_001 {
        assert_eq!(
            rtree_bits(bulk),
            rtree_bits(triggered),
            "bulk and triggered index contents differ"
        );
    } else {
        let (bulk, triggered) = (rtree_rows(bulk), rtree_rows(triggered));
        assert_eq!(bulk.len(), triggered.len(), "entry counts differ");
        let entry_pairs = bulk.into_iter().zip(triggered);
        for (bulk_entry, triggered_entry) in entry_pairs {
            assert!(
                within_one_step(bulk_entry, triggered_entry),
                "bulk entry {bulk_entry:?} and triggered entry {triggered_entry:?} differ by \
                 more than one step"
            );
        }
    }
}

/// Returns `true` if two index entries `(id, minx, maxx, miny, maxy)` have the
/// same id and each pair of bounds is at most one `f32` step apart.
fn within_one_step(a: (i64, f64, f64, f64, f64), b: (i64, f64, f64, f64, f64)) -> bool {
    let near = |a: f64, b: f64| {
        let (a, b) = (a as f32, b as f32);
        a.next_down() <= b && b <= a.next_up()
    };
    a.0 == b.0 && near(a.1, b.1) && near(a.2, b.2) && near(a.3, b.3) && near(a.4, b.4)
}

/// The bulk and triggered build paths produce the same index contents for an
/// arbitrary feature set, coordinates from the whole `f64` domain included.
#[hegel::test]
fn bulk_and_triggered_builds_agree(tc: hegel::TestCase) {
    // Above the 51-entry node capacity, so the generated trees span the
    // single-root-leaf case and multi-node cases with a real internal level.
    // At or below 51 the packed and triggered builders are structurally
    // indistinguishable, which made the earlier cap of 30 a much weaker claim
    // than it appeared.
    let features = if tc.draw(generators::booleans()) {
        draw_features(&tc, draw_any_coord, 140)
    } else {
        draw_features(&tc, draw_f32_coord, 140)
    };

    let triggered = in_memory_with_features(&features);
    triggered
        .layer("pts")
        .unwrap()
        .create_spatial_index_with(BulkIndexOptions::never_bulk())
        .unwrap();

    let bulk = in_memory_with_features(&features);
    bulk.layer("pts")
        .unwrap()
        .create_spatial_index_with(BulkIndexOptions::always_bulk())
        .unwrap();

    assert_same_index(bulk.connection(), triggered.connection());
}

/// The bulk `write_all` path reuses the envelopes computed while encoding each
/// geometry instead of re-deriving them with an `ST_*` scan. That reused set
/// must yield exactly the index a triggered build produces, for an arbitrary
/// feature set, coordinates from the whole `f64` domain included.
#[hegel::test]
fn write_all_bulk_envelopes_match_triggered_build(tc: hegel::TestCase) {
    // Above the 51-entry node capacity, as in `bulk_and_triggered_builds_agree`.
    let features = if tc.draw(generators::booleans()) {
        draw_features(&tc, draw_any_coord, 140)
    } else {
        draw_features(&tc, draw_f32_coord, 140)
    };

    // Reference: rows written first, then a triggered index built over them.
    let triggered = in_memory_with_features(&features);
    triggered
        .layer("pts")
        .unwrap()
        .create_spatial_index_with(BulkIndexOptions::never_bulk())
        .unwrap();

    // Under test: an empty indexed layer loaded with `write_all`, which takes
    // the bulk path and feeds it the encode-time envelopes.
    let gpkg = in_memory_with_features(&[]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    let rows: Vec<NewFeature<Geometry<f64>>> = features
        .iter()
        .map(|(fid, geometry)| {
            let row = match geometry {
                Some(geometry) => NewFeature::new(geometry.clone(), vec![Value::Null]),
                None => NewFeature::attributes(vec![Value::Null]),
            };
            row.with_fid(*fid)
        })
        .collect();
    layer
        .write_all_with(rows, 0, BulkIndexOptions::always_bulk())
        .unwrap();

    assert_same_index(gpkg.connection(), triggered.connection());
}
/// Rows already in the table before a bulk `write_all` mean the encode-time
/// envelopes do not account for every indexable row, so the build must fall
/// back to deriving the entry set by scanning. Pre-existing NULL-geometry rows
/// leave the index legitimately empty, which is what makes the bulk path
/// eligible in the first place.
#[test]
fn write_all_bulk_with_preexisting_rows_indexes_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("m.gpkg")).unwrap();
    let builder = TableSchemaBuilder::new("pts")
        .column(ColumnSpec::new("name", ColumnType::Text(None)))
        .geometry(GeometrySpec::new(GeometryType::Point, 4326))
        .spatial_index(false);
    let layer = gpkg.create_layer(&builder).unwrap();

    // Two NULL-geometry rows: indexable-row count stays zero.
    {
        let mut writer = layer.writer().unwrap();
        writer.insert_row(Some(1), &[ValueRef::Null]).unwrap();
        writer.insert_row(Some(2), &[ValueRef::Null]).unwrap();
        writer.commit().unwrap();
    }
    layer.create_spatial_index().unwrap();
    assert_eq!(rtree_rows(gpkg.connection()).len(), 0);

    let features = vec![
        NewFeature::new(Point::new(5.0, 6.0), vec![Value::Null]).with_fid(3),
        NewFeature::new(Point::new(7.0, 8.0), vec![Value::Null]).with_fid(4),
    ];
    layer
        .write_all_with(features, 0, BulkIndexOptions::always_bulk())
        .unwrap();

    let conn = gpkg.connection();
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    let ids: Vec<i64> = rtree_rows(conn).into_iter().map(|r| r.0).collect();
    assert_eq!(ids, vec![3, 4]);
}

/// The opt-in whole-database structural check still produces a correct index.
#[test]
fn bulk_build_with_full_database_check_is_correct() {
    let points: Vec<(i64, f64, f64)> = (1..=20).map(|i| (i, i as f64, -(i as f64))).collect();
    let (_dir, gpkg) = gpkg_with_points(&points);
    gpkg.layer("pts")
        .unwrap()
        .create_spatial_index_with(
            BulkIndexOptions::always_bulk().with_verification(BulkVerification::Database),
        )
        .unwrap();

    let conn = gpkg.connection();
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    assert_eq!(rtree_rows(conn).len(), 20);
}

#[test]
fn feature_writer_maintains_new_index() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0), (2, 2.0, 2.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    // Writes through FeatureWriter fire the installed triggers.
    {
        let mut writer = layer.writer().unwrap();
        writer
            .insert(Some(3), &Point::new(30.0, 40.0), &[ValueRef::Null])
            .unwrap();
        writer
            .update(1, &Point::new(-7.0, -8.0), &[ValueRef::Null])
            .unwrap();
        writer.delete(2).unwrap();
        writer.commit().unwrap();
    }

    let conn = gpkg.connection();
    // The index tracks the insert (3), the update (1 moved), and the delete (2).
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    let ids: Vec<i64> = rtree_rows(conn).into_iter().map(|r| r.0).collect();
    assert_eq!(ids, vec![1, 3]);

    // The writer also kept gpkg_contents tracking (bounding box grew to cover
    // the new/updated points).
    let (min_x, min_y, max_x, max_y): (f64, f64, f64, f64) = conn
        .query_row(
            "SELECT min_x, min_y, max_x, max_y FROM gpkg_contents WHERE table_name = 'pts'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert!(min_x <= -7.0 && min_y <= -8.0 && max_x >= 30.0 && max_y >= 40.0);

    // And the index still serves features_in.
    let hits: Vec<i64> = layer
        .features_in(BoundingBox::new(25.0, 35.0, 35.0, 45.0))
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    assert_eq!(hits, vec![3]);
}

/// A packed tree deep enough to have two internal levels must still match a
/// triggered build exactly, and satisfy SQLite's own structural check.
///
/// The property tests above top out at 140 entries, which is one internal level
/// (node capacity is 51). Three levels needs more than 51 * 51 entries, so this
/// case is deterministic rather than generated: it is the only coverage of the
/// packed builder's recursion beyond a single internal level, where the depth
/// field, the parent mappings and the root renumbering all have to line up.
#[test]
fn deep_packed_tree_matches_triggered_build() {
    // 3000 > 51 * 51, so the root has internal children which have leaf
    // children: depth 2.
    // Coordinates are multiples of 1/4 and 1/8 so they are exact in `f32`, which
    // is what lets the stored index bounds compare equal to the `ST_*` envelope
    // scan. The strides are coprime with the moduli, so the points spread over
    // the domain rather than collapsing onto a line.
    let points: Vec<(i64, f64, f64)> = (1..=3000)
        .map(|i| {
            let x = f64::from(u32::try_from((i * 7) % 1021).unwrap()) / 4.0;
            let y = f64::from(u32::try_from((i * 13) % 509).unwrap()) / 8.0;
            (i, x, y)
        })
        .collect();

    let triggered = in_memory_with_points(&points);
    triggered
        .layer("pts")
        .unwrap()
        .create_spatial_index_with(BulkIndexOptions::never_bulk())
        .unwrap();

    let packed = in_memory_with_points(&points);
    packed
        .layer("pts")
        .unwrap()
        .create_spatial_index_with(BulkIndexOptions::always_bulk())
        .unwrap();

    // The tree really is three levels deep: the root node stores its depth in
    // the first two bytes, big-endian, and depth 2 means root, internal, leaf.
    let root: Vec<u8> = packed
        .connection()
        .query_row(
            "SELECT data FROM rtree_pts_geom_node WHERE nodeno = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let depth = u16::from_be_bytes([root[0], root[1]]);
    assert_eq!(depth, 2, "expected a tree with two internal levels");

    // SQLite's own checker accepts the hand-written structure.
    let report: String = packed
        .connection()
        .query_row("SELECT rtreecheck('rtree_pts_geom')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(report, "ok", "rtreecheck rejected the packed tree");

    assert_eq!(
        rtree_rows(packed.connection()),
        rtree_rows(triggered.connection()),
        "deep packed index differs from the triggered build"
    );
    assert_eq!(
        rtree_rows(packed.connection()),
        envelope_scan(packed.connection()),
        "deep packed index does not match the scan"
    );

    // And it answers queries identically through the index.
    let bbox = BoundingBox::new(10.0, 5.0, 120.0, 40.0);
    let layer = packed.layer("pts").unwrap();
    let reference = triggered.layer("pts").unwrap();
    let mut got: Vec<i64> = layer
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    let mut want: Vec<i64> = reference
        .features_in(bbox)
        .unwrap()
        .map(|f| f.unwrap().fid())
        .collect();
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want, "deep packed index answers queries differently");
    assert!(!got.is_empty(), "the query box should match something");
}

/// A large `write_all` into an already-populated index rebuilds it in bulk
/// rather than letting the triggers append row by row, and the result still
/// matches a triggered build exactly.
///
/// Before this, `write_all` took the bulk path only into an empty index, so a
/// merge always paid the per-row triggered cost. Measured at 100k existing rows,
/// appending 10k triggered took 187ms against 149ms rebuilt, and the gap widens
/// with the size of the write.
#[test]
fn large_append_into_a_populated_index_rebuilds_it() {
    // Enough existing rows that the ratio rule is exercised rather than the
    // empty-index shortcut, and enough new rows to clear it.
    let existing: Vec<(i64, f64, f64)> = (1..=200).map(|i| (i, i as f64, -(i as f64))).collect();
    let gpkg = in_memory_with_points(&existing);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    assert_eq!(rtree_rows(gpkg.connection()).len(), 200);

    // 100 new rows against 200 existing is well over the 1-in-10 ratio.
    let new: Vec<NewFeature<Point<f64>>> = (201..=300)
        .map(|i| NewFeature::new(Point::new(i as f64, -(i as f64)), vec![Value::Null]).with_fid(i))
        .collect();
    layer
        .write_all_with(new, 0, BulkIndexOptions::with_threshold(1))
        .unwrap();

    let conn = gpkg.connection();
    assert_eq!(
        rtree_rows(conn).len(),
        300,
        "every row indexed after the merge"
    );
    assert_eq!(rtree_rows(conn), envelope_scan(conn));

    // Contents alone would look the same whichever path ran, so check the shape
    // too. A packed rebuild fills leaves to the 51-entry capacity, giving 6
    // leaves plus a root for 300 entries; letting the triggers append leaves
    // SQLite's half-filled split nodes, measured at 12 for the same rows.
    let nodes: i64 = conn
        .query_row("SELECT count(*) FROM rtree_pts_geom_node", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        nodes, 7,
        "expected a packed rebuild, not a triggered append"
    );

    assert_eq!(
        layer.spatial_index_status().unwrap(),
        geopackage::SpatialIndexStatus::Current,
        "the triggers must be back after a rebuild"
    );

    // A subsequent single write is still indexed, so the triggers really work.
    {
        let mut writer = layer.writer().unwrap();
        writer
            .insert(Some(301), &Point::new(301.0, -301.0), &[ValueRef::Null])
            .unwrap();
        writer.commit().unwrap();
    }
    assert_eq!(rtree_rows(conn).len(), 301);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

/// A small append into a populated index adds the new entries to that index
/// rather than rebuilding it, which for a handful of rows would cost far more
/// than it saves.
///
/// The bulk path still runs here, because the write cleared the threshold, but
/// the index work at the end of it is the work the triggers would have done: the
/// same statement, the same values, the same order. So the index must come out
/// identical, node for node, to the one produced by writing the same rows with
/// the bulk path disabled altogether.
#[test]
fn small_append_into_a_populated_index_appends_to_it() {
    let existing: Vec<(i64, f64, f64)> = (1..=200).map(|i| (i, i as f64, -(i as f64))).collect();
    // 5 new rows against 200 existing is under the ratio.
    let new = || -> Vec<NewFeature<Point<f64>>> {
        (201..=205)
            .map(|i| {
                NewFeature::new(Point::new(i as f64, -(i as f64)), vec![Value::Null]).with_fid(i)
            })
            .collect()
    };

    let gpkg = in_memory_with_points(&existing);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();
    layer
        .write_all_with(new(), 0, BulkIndexOptions::with_threshold(1))
        .unwrap();

    // The reference: the same rows written with the bulk path disabled, so the
    // triggers maintain the index row by row.
    let reference = in_memory_with_points(&existing);
    let ref_layer = reference.layer("pts").unwrap();
    ref_layer.create_spatial_index().unwrap();
    ref_layer
        .write_all_with(new(), 0, BulkIndexOptions::never_bulk())
        .unwrap();

    let conn = gpkg.connection();
    assert_eq!(rtree_rows(conn).len(), 205);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    assert_eq!(
        rtree_nodes(conn),
        rtree_nodes(reference.connection()),
        "the append built a different tree from the one the triggers build"
    );

    // And the triggers are back afterwards, so a later single write is indexed.
    {
        let mut writer = layer.writer().unwrap();
        writer
            .insert(Some(206), &Point::new(206.0, -206.0), &[ValueRef::Null])
            .unwrap();
        writer.commit().unwrap();
    }
    assert_eq!(rtree_rows(conn).len(), 206);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

/// Build an iterator of `count` point features that does not know its own
/// length: `size_hint` is `(0, None)`, as it is for most iterators that are not
/// backed by a collection.
fn unsized_points(count: i64) -> impl Iterator<Item = NewFeature<Point<f64>>> {
    let mut next = 0i64;
    std::iter::from_fn(move || {
        next += 1;
        (next <= count).then(|| {
            NewFeature::new(Point::new(next as f64, -(next as f64)), vec![Value::Null])
                .with_fid(next)
        })
    })
}

/// An iterator that does not advertise its length still reaches the bulk path.
///
/// `size_hint` reports a lower bound of 0 for such an iterator, so the size
/// condition could never be met from the hint alone and a write of any size fell
/// to the triggered path unless the caller passed `always_bulk`. The rows are
/// now buffered up to the threshold, which settles the question for an iterator
/// that cannot answer it.
#[test]
fn unsized_iterator_reaches_the_bulk_path() {
    let gpkg = in_memory_with_points(&[]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    let features = unsized_points(300);
    assert_eq!(
        features.size_hint(),
        (0, None),
        "the point of the test is an iterator with no usable hint"
    );
    layer
        .write_all_with(features, 0, BulkIndexOptions::with_threshold(100))
        .unwrap();

    let conn = gpkg.connection();
    assert_eq!(rtree_rows(conn).len(), 300, "every row indexed");
    assert_eq!(rtree_rows(conn), envelope_scan(conn));

    // Contents look the same whichever path ran, so check the shape. A packed
    // build fills leaves to the 51-entry capacity, giving 6 leaves plus a root
    // for 300 entries; the triggers leave SQLite's half-filled split nodes,
    // measured at 12 for the same rows.
    let nodes: i64 = conn
        .query_row("SELECT count(*) FROM rtree_pts_geom_node", [], |r| r.get(0))
        .unwrap();
    assert_eq!(nodes, 7, "expected the bulk path, not a triggered write");
}

/// An unsized iterator that ends before the threshold is written in full.
///
/// Deciding the path pulls rows out of the iterator, so this is the case where
/// buffered rows could be dropped or written twice: the exact count is known
/// only because the iterator ended, and every buffered row still has to reach
/// the triggered path in its original order.
#[test]
fn unsized_iterator_below_the_threshold_writes_every_row() {
    let gpkg = in_memory_with_points(&[]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    let fids = layer
        .write_all_with(unsized_points(50), 0, BulkIndexOptions::with_threshold(100))
        .unwrap();

    assert_eq!(fids, (1..=50).collect::<Vec<i64>>(), "ids in input order");
    let conn = gpkg.connection();
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM pts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 50, "every buffered row written exactly once");
    assert_eq!(rtree_rows(conn).len(), 50);
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

/// The bulk build must skip NULL and empty geometries exactly as the triggered
/// build does.
///
/// `create_skips_null_and_empty_geometries` covers this for the triggered path
/// only: it uses default options on a three-row table, which is far below the
/// bulk threshold. So the bulk path's own entry-set construction has never been
/// exercised against an empty or NULL geometry.
#[test]
fn bulk_build_skips_null_and_empty_geometries() {
    let gpkg = in_memory_with_points(&[(1, 10.0, 20.0), (4, -5.0, 7.0)]);
    let conn = gpkg.connection();
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (2, 'null', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (3, 'empty', ?1)",
        [gpb_empty_point(4326)],
    )
    .unwrap();

    let layer = gpkg.layer("pts").unwrap();
    layer
        .create_spatial_index_with(BulkIndexOptions::always_bulk())
        .unwrap();

    let ids: Vec<i64> = rtree_rows(conn).into_iter().map(|r| r.0).collect();
    assert_eq!(
        ids,
        vec![1, 4],
        "NULL and empty geometries must not be indexed"
    );
    assert_eq!(rtree_rows(conn), envelope_scan(conn));
}

/// A multi-point of (1, 2) and (3, 4) whose second point is cut short.
fn gpb_cut_multi_point(envelope: &Envelope) -> Vec<u8> {
    let mut blob = encode_header(4326, envelope, false, false);
    blob.push(1);
    blob.extend_from_slice(&4u32.to_le_bytes());
    blob.extend_from_slice(&2u32.to_le_bytes());
    for (x, y) in [(1.0f64, 2.0f64), (3.0, 4.0)] {
        blob.push(1);
        blob.extend_from_slice(&1u32.to_le_bytes());
        blob.extend_from_slice(&x.to_le_bytes());
        blob.extend_from_slice(&y.to_le_bytes());
    }
    blob.truncate(blob.len() - 4);
    blob
}

/// Both builds and the triggers index a geometry with a fault after its first
/// finite coordinate by its header envelope, and `validate` reports it. With
/// no header envelope the whole body is needed, so each of them fails.
#[test]
fn a_fault_after_the_first_coordinate_is_left_to_validate() {
    let with_envelope = gpb_cut_multi_point(&Envelope::Xy([1.0, 3.0, 2.0, 4.0]));
    let without = gpb_cut_multi_point(&Envelope::None);
    let insert = "INSERT INTO pts (fid, name, geom) VALUES (2, 'cut', ?1)";
    let expected = [(1, 10.0, 10.0, 20.0, 20.0), (2, 1.0, 3.0, 2.0, 4.0)];

    for options in [
        BulkIndexOptions::always_bulk(),
        BulkIndexOptions::never_bulk(),
    ] {
        let gpkg = in_memory_with_points(&[(1, 10.0, 20.0)]);
        gpkg.connection().execute(insert, [&with_envelope]).unwrap();
        let layer = gpkg.layer("pts").unwrap();
        layer.create_spatial_index_with(options).unwrap();
        assert_eq!(rtree_rows(gpkg.connection()), expected);
        let findings = gpkg.validate().unwrap();
        assert!(
            findings
                .iter()
                .any(|f| matches!(f, Finding::UnreadableGeometry { rows: 1, .. })),
            "{findings:?}"
        );

        let gpkg = in_memory_with_points(&[(1, 10.0, 20.0)]);
        gpkg.connection().execute(insert, [&without]).unwrap();
        let layer = gpkg.layer("pts").unwrap();
        layer.create_spatial_index_with(options).unwrap_err();
        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Absent
        );
    }

    let gpkg = in_memory_with_points(&[(1, 10.0, 20.0)]);
    gpkg.layer("pts").unwrap().create_spatial_index().unwrap();
    gpkg.connection().execute(insert, [&without]).unwrap_err();
    gpkg.connection().execute(insert, [&with_envelope]).unwrap();
    assert_eq!(rtree_rows(gpkg.connection()), expected);
}

/// A geometry whose GPB header has no envelope must still be indexed by the
/// bulk build, with bounds taken from the WKB body.
///
/// GDAL writes envelope-less point blobs, so this is the common shape of a
/// third-party file, and it is the case where the entry-set construction has to
/// fall back to a body traversal rather than reading the header.
#[test]
fn bulk_build_indexes_envelope_less_geometries() {
    let gpkg = in_memory_with_points(&[(1, 1.0, 1.0)]);
    let conn = gpkg.connection();
    // A point with a bare header: no envelope, so bounds come from the body.
    let mut blob = encode_header(4326, &Envelope::None, false, false);
    blob.push(1);
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&12.5f64.to_le_bytes());
    blob.extend_from_slice(&(-3.25f64).to_le_bytes());
    conn.execute(
        "INSERT INTO pts (fid, name, geom) VALUES (2, 'bare', ?1)",
        [blob],
    )
    .unwrap();

    let layer = gpkg.layer("pts").unwrap();
    layer
        .create_spatial_index_with(BulkIndexOptions::always_bulk())
        .unwrap();

    assert_eq!(rtree_rows(conn), envelope_scan(conn));
    let row = rtree_rows(conn)
        .into_iter()
        .find(|r| r.0 == 2)
        .expect("envelope-less geometry should be indexed");
    assert!((row.1 - 12.5).abs() < 1e-6 && (row.3 - (-3.25)).abs() < 1e-6);
}

/// A feature layer gets a spatial index without being asked (issue #26).
///
/// The default every other implementation has: GDAL's driver creates one unless
/// told otherwise. Without it `features_in` still answers correctly by falling
/// back to a full scan, so the absence is invisible until someone profiles.
#[test]
fn create_layer_builds_a_spatial_index_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("d.gpkg")).unwrap();
    let layer = gpkg
        .create_layer(
            &TableSchemaBuilder::new("pts").geometry(GeometrySpec::new(GeometryType::Point, 4326)),
        )
        .unwrap();

    assert!(layer.has_spatial_index().unwrap());
    assert_eq!(
        layer.spatial_index_status().unwrap(),
        geopackage::SpatialIndexStatus::Current,
        "the 1.4 trigger set is installed, not just the virtual table"
    );

    // Empty, which is what lets a later large write build it in one bulk pass.
    assert!(rtree_rows(gpkg.connection()).is_empty());

    // And it is maintained: a write through the triggers reaches the index.
    {
        let mut writer = layer.writer().unwrap();
        writer.insert(Some(1), &Point::new(1.0, 2.0), &[]).unwrap();
        writer.commit().unwrap();
    }
    assert_eq!(rtree_rows(gpkg.connection()).len(), 1);
}

/// The opt-out leaves the layer unindexed, and `create_spatial_index` still
/// works afterwards.
#[test]
fn the_spatial_index_can_be_declined() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("o.gpkg")).unwrap();
    let layer = gpkg
        .create_layer(
            &TableSchemaBuilder::new("pts")
                .geometry(GeometrySpec::new(GeometryType::Point, 4326))
                .spatial_index(false),
        )
        .unwrap();

    assert!(!layer.has_spatial_index().unwrap());
    assert_eq!(
        layer.spatial_index_status().unwrap(),
        geopackage::SpatialIndexStatus::Absent
    );
    layer.create_spatial_index().unwrap();
    assert!(layer.has_spatial_index().unwrap());
}

/// An attributes table has no geometry to index, so the default is simply not
/// applicable rather than an error.
#[test]
fn an_attributes_table_is_unaffected_by_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("a.gpkg")).unwrap();
    let layer = gpkg
        .create_attributes_table(
            &TableSchemaBuilder::new("notes")
                .column(ColumnSpec::new("body", ColumnType::Text(None))),
        )
        .unwrap();
    assert!(!layer.has_spatial_index().unwrap());
}

/// A layer whose index cannot be built leaves no table behind (issue #26).
///
/// The two were separate transactions until this was threaded, so a failure
/// between them left a feature table with no index, registered in
/// `gpkg_contents`, that the caller had to notice and clean up. Nothing in the
/// return value said so.
///
/// The failure is forced by squatting on the name the RTree virtual table will
/// want, which is reachable rather than contrived: it is what a file already
/// carrying a stale `rtree_pts_geom` from an interrupted build looks like.
#[test]
fn a_layer_whose_index_fails_leaves_no_table() {
    let dir = tempfile::tempdir().unwrap();
    let gpkg = GeoPackage::create(dir.path().join("f.gpkg")).unwrap();
    gpkg.connection()
        .execute_batch("CREATE TABLE rtree_pts_geom (squatter INTEGER)")
        .unwrap();

    let result = gpkg.create_layer(
        &TableSchemaBuilder::new("pts").geometry(GeometrySpec::new(GeometryType::Point, 4326)),
    );
    assert!(result.is_err(), "the index build should have failed");

    let conn = gpkg.connection();
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'pts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0, "the user table survived a failed create_layer");

    let contents: i64 = conn
        .query_row(
            "SELECT count(*) FROM gpkg_contents WHERE table_name = 'pts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(contents, 0, "a gpkg_contents row survived");

    // `gpkg_geometry_columns` is created on first use, so a complete rollback
    // takes the catalogue table itself with it. Accept either shape: absent, or
    // present with no row for this layer.
    let geometry_columns: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master \
             WHERE type = 'table' AND name = 'gpkg_geometry_columns'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if geometry_columns > 0 {
        let rows: i64 = conn
            .query_row(
                "SELECT count(*) FROM gpkg_geometry_columns WHERE table_name = 'pts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "a gpkg_geometry_columns row survived");
    }
}

/// An index can be structurally perfect and still be wrong.
/// [`Layer::spatial_index_status`] asks whether the virtual table and the
/// triggers are present, which is cheap and says nothing about the entries;
/// [`Layer::audit_spatial_index`] reads the geometries and compares.
#[test]
fn audit_finds_contents_that_structure_cannot() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0), (2, 2.0, 2.0), (3, 3.0, 3.0)]);
    let layer = gpkg.layer("pts").unwrap();
    layer.create_spatial_index().unwrap();

    let audit = layer.audit_spatial_index().unwrap();
    assert!(audit.is_consistent(), "{audit:?}");
    assert_eq!(audit.indexable, 3);
    assert_eq!(audit.entries, 3);

    // What another tool's interrupted write leaves behind: an entry gone, one
    // that covers nothing near its geometry, and one for a row that does not
    // exist. The structure is untouched throughout.
    let conn = gpkg.connection();
    conn.execute("DELETE FROM rtree_pts_geom WHERE id = 1", [])
        .unwrap();
    conn.execute(
        "UPDATE rtree_pts_geom SET minx = 900, maxx = 901, miny = 900, maxy = 901 WHERE id = 2",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO rtree_pts_geom VALUES (99, 0, 1, 0, 1)", [])
        .unwrap();

    assert_eq!(
        layer.spatial_index_status().unwrap(),
        SpatialIndexStatus::Current,
        "the structure should still look perfect"
    );
    let audit = layer.audit_spatial_index().unwrap();
    assert!(!audit.is_consistent());
    assert_eq!(audit.missing, 1);
    assert_eq!(audit.not_covering, 1);
    assert_eq!(audit.extra, 1);

    // The cheap repair declines, because structurally nothing is wrong.
    layer.repair_spatial_index().unwrap();
    assert!(
        !layer.audit_spatial_index().unwrap().is_consistent(),
        "repair should not have touched the contents"
    );

    // The rebuild is the operation that fixes contents.
    layer.rebuild_spatial_index().unwrap();
    let audit = layer.audit_spatial_index().unwrap();
    assert!(audit.is_consistent(), "{audit:?}");
    assert_eq!(audit.entries, 3);
    assert_eq!(
        rtree_rows(gpkg.connection()),
        envelope_scan(gpkg.connection())
    );
}

/// NULL geometries are not indexable, so they are not missing entries, and an
/// entry that exists for one is an extra.
#[test]
fn audit_ignores_rows_the_triggers_would_ignore() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    let mut w = layer.writer().unwrap();
    w.insert_row(Some(2), &[ValueRef::Null]).unwrap();
    w.commit().unwrap();
    layer.create_spatial_index().unwrap();

    let audit = layer.audit_spatial_index().unwrap();
    assert!(audit.is_consistent(), "{audit:?}");
    assert_eq!(audit.indexable, 1, "the NULL geometry is not indexable");
    assert_eq!(audit.entries, 1);

    gpkg.connection()
        .execute("INSERT INTO rtree_pts_geom VALUES (2, 0, 1, 0, 1)", [])
        .unwrap();
    let audit = layer.audit_spatial_index().unwrap();
    assert_eq!(audit.extra, 1);
    assert!(!audit.is_consistent());
}

#[test]
fn audit_and_rebuild_need_an_index() {
    let (_dir, gpkg) = gpkg_with_points(&[(1, 1.0, 1.0)]);
    let layer = gpkg.layer("pts").unwrap();
    assert!(matches!(
        layer.audit_spatial_index(),
        Err(Error::NoSpatialIndex { .. })
    ));
    assert!(matches!(
        layer.rebuild_spatial_index(),
        Err(Error::NoSpatialIndex { .. })
    ));
}
