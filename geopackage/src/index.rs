//! Creating, checking and repairing the RTree spatial index on a [`Layer`].
//!
//! The methods are [`Layer::create_spatial_index`],
//! [`Layer::drop_spatial_index`], [`Layer::repair_spatial_index`],
//! [`Layer::audit_spatial_index`] and [`Layer::rebuild_spatial_index`].
//!
//! You can check an index in two ways, at different costs.
//! [`Layer::spatial_index_status`] checks structure: whether the virtual table
//! exists, and which generation of trigger set maintains it. It is cheap, and
//! it is what [`Layer::repair_spatial_index`] acts on, but it can't tell
//! whether the entries agree with the geometries.
//! [`Layer::audit_spatial_index`] checks that by reading every geometry in the
//! layer. [`Layer::rebuild_spatial_index`] fixes what the audit finds: it does
//! unconditionally what the repair does only when the structure is wrong.
//!
//! Of these, only the audit and the status check never write. The crate-level
//! documentation describes what each call does on a read-only connection.
//!
//! [`geopackage_core::triggers`] generates the normative SQL, reproduced
//! verbatim from spec Annex F.3: the `rtree_<table>_<column>` virtual table,
//! the GeoPackage 1.4 trigger set, and the population statement. This module
//! runs that SQL on the live connection and maintains the `gpkg_extensions`
//! registration row (spec Annex F.3, Requirements 75 and 76).
//!
//! A new index always gets the 1.4 trigger set (`update5`/`update6`/`update7`),
//! which is UPSERT-safe. Older generations are never repaired automatically.
//! [`Layer::repair_spatial_index`] is the only path that rewrites an existing
//! trigger set, and it runs only when you call it explicitly.
//!
//! That is a decision about indexes, not a rule that reading never writes. This
//! crate has no such rule: [`Layer::extent`] records an extent it had to
//! measure. The two differ in what they cost and in what happens without them.
//! Rebuilding an index reads every geometry in the layer and rewrites the tree,
//! which is too expensive to do as a side effect of checking it. A stale or
//! older-generation index is also not silently believed, because
//! [`Layer::has_spatial_index`] reports it as unusable and queries fall back to
//! a correct scan. Neither is true of an extent. Measuring one is comparatively
//! cheap, and every reader believes a wrong one indefinitely.
//!
//! An index is populated in one of two ways. Below the [`BulkIndexOptions`]
//! threshold, a single `INSERT INTO rtree SELECT` runs over the existing rows,
//! using the registered `ST_*` functions and skipping empty or NULL geometries
//! exactly as the triggers do. At or above the threshold, [`crate::bulk`]
//! builds the index directly: it accumulates the envelopes, builds the tree in
//! memory and writes the shadow tables. An opt-in check
//! ([`crate::BulkVerification`]) falls back automatically to the triggered path
//! if the result fails it.

use geopackage_core::ident::quote;
use geopackage_core::triggers::{self, TriggerGeneration};
use rusqlite::Connection;

use crate::bulk::{self, BuildPath, BulkIndexOptions, TestFault};
use crate::transaction::WriteTransaction;
use crate::{Error, GeometryColumn, Layer, Result, table_exists};

/// The health of a layer's RTree spatial index, from
/// [`Layer::spatial_index_status`].
///
/// The status depends on whether the `rtree_<table>_<column>` virtual table
/// exists, and on which generation of trigger set, if any, maintains it
/// ([`TriggerGeneration`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpatialIndexStatus {
    /// No spatial index: neither the virtual table nor any RTree trigger is
    /// present. Build one with [`Layer::create_spatial_index`].
    Absent,
    /// A complete, current index: the virtual table exists and has the whole
    /// GeoPackage 1.4 trigger set. [`Layer::features_in`] uses it.
    Current,
    /// An index maintained by a complete legacy (pre-1.4) or mixed trigger
    /// set. It is usable, but the pre-1.4 `update1` trigger corrupts the index under
    /// `UPSERT`. [`Layer::repair_spatial_index`] upgrades it to the 1.4 set.
    Legacy,
    /// A desynchronised index: the virtual table exists but some or all of
    /// its triggers are missing (or triggers exist with no table). A set
    /// missing even one trigger is stale: the writes it handled have been
    /// reaching the table and not the index, so the index cannot be trusted
    /// ([`missing_triggers`](crate::core::triggers::missing_triggers) names
    /// what is missing).
    ///
    /// A bulk [`Layer::write_all`] drops the triggers, inserts the rows,
    /// rebuilds the index and reinstalls the triggers in one transaction, so
    /// an interrupted call rolls back to the state before it. The state can come from a file another tool wrote,
    /// or from SQL run directly against the connection. It can also come from
    /// committing a transaction you opened after a bulk `write_all` inside it
    /// failed, because the failed call leaves its partial work staged there
    /// for you to discard.
    ///
    /// The index is **not** silently trusted. [`Layer::has_spatial_index`]
    /// reports `false` for it, so [`Layer::features_in`] falls back to a correct
    /// full scan. [`Layer::repair_spatial_index`] rebuilds it and reinstalls the
    /// 1.4 triggers.
    Stale,
}

impl SpatialIndexStatus {
    /// Returns the status as a short phrase, for reporting a layer's index.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Current => "current",
            Self::Legacy => "legacy trigger set",
            Self::Stale => "stale",
        }
    }
}

impl std::fmt::Display for SpatialIndexStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The result of [`Layer::audit_spatial_index`]: how the index's contents
/// compare with the geometries they are supposed to describe.
///
/// [`SpatialIndexStatus`] is a cheap check of structure: whether the virtual
/// table and the right triggers are present. An audit checks whether the
/// entries actually agree with the data, which structure can't tell you. An
/// index can be [`SpatialIndexStatus::Current`] and still be wrong, in a file
/// where rows were written while the triggers were absent, or that another
/// tool populated incompletely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SpatialIndexAudit {
    /// Rows that ought to be indexed: geometry present and not empty. This is
    /// the same rule the triggers and the bulk build apply.
    pub indexable: usize,
    /// Entries in the RTree.
    pub entries: usize,
    /// Indexable rows with no entry. A bounding-box query misses these.
    pub missing: usize,
    /// Entries whose row is gone, or whose geometry is now NULL or empty.
    /// These make a query return a feature id it then cannot read.
    pub extra: usize,
    /// Entries that do not cover their geometry's true envelope. A query can
    /// miss these rows too. The RTree's `f32` storage does not explain them,
    /// because it rounds outward and so can only make an entry too large,
    /// with two exceptions that this count accepts. SQLite before 3.54.1
    /// can store a coordinate beyond the `f32` range as an infinite bound on its
    /// own side, and a coordinate in the `f32` subnormal range as the nearest
    /// `f32`, which can be inward by less than one `f32` step.
    pub not_covering: usize,
}

impl SpatialIndexAudit {
    /// Returns `true` if the index describes exactly the rows it should,
    /// covering each.
    ///
    /// If this is false, a bounding-box query can return the wrong answer.
    /// [`Layer::rebuild_spatial_index`] fixes the index.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.missing == 0 && self.extra == 0 && self.not_covering == 0
    }
}

impl Layer<'_> {
    /// Classifies this layer's RTree spatial index (see
    /// [`SpatialIndexStatus`]).
    ///
    /// A layer with no geometry column is [`SpatialIndexStatus::Absent`]. If
    /// the result is [`SpatialIndexStatus::Stale`], call
    /// [`Self::repair_spatial_index`].
    pub fn spatial_index_status(&self) -> Result<SpatialIndexStatus> {
        let Some(geom) = self.geometry_column() else {
            return Ok(SpatialIndexStatus::Absent);
        };
        let conn = self.gpkg().connection();
        let rtree = triggers::rtree_table_name(self.table_name(), &geom.column_name);
        let rtree_exists = table_exists(conn, &rtree)?;
        let (generation, missing) = self.rtree_triggers(&geom.column_name)?;
        let complete = missing.is_empty();
        Ok(match (rtree_exists, generation) {
            (false, TriggerGeneration::None) => SpatialIndexStatus::Absent,
            (true, TriggerGeneration::V1_4) if complete => SpatialIndexStatus::Current,
            (true, TriggerGeneration::PreV1_4 | TriggerGeneration::Mixed) if complete => {
                SpatialIndexStatus::Legacy
            }
            // A virtual table with no triggers (an interrupted bulk build) or
            // only some (writes have been getting past it), or triggers with
            // no table: a desynchronised, repairable index.
            _ => SpatialIndexStatus::Stale,
        })
    }

    /// Builds an RTree spatial index over this feature layer's geometry
    /// column.
    ///
    /// Creates the `rtree_<table>_<column>` virtual table, installs the
    /// GeoPackage 1.4 trigger set (the UPSERT-safe generation), populates the
    /// index from the existing rows (skipping NULL and empty geometries), and
    /// registers the `gpkg_rtree_index` extension in `gpkg_extensions`
    /// (creating that table on first use). The whole operation is one
    /// transaction.
    ///
    /// A table below [`DEFAULT_BULK_THRESHOLD`](bulk::DEFAULT_BULK_THRESHOLD)
    /// rows is populated through the per-row triggered path: a single
    /// `INSERT INTO rtree SELECT` driven by the registered `ST_*` functions.
    /// At or above it, the bulk build is used. Use
    /// [`Self::create_spatial_index_with`] to override the threshold.
    ///
    /// The build does not check geometries. Where a geometry has an envelope in
    /// its header, its body is read only as far as the first finite coordinate,
    /// so a body with a fault after that point is indexed.
    /// [`GeoPackage::validate`](crate::GeoPackage::validate) reads every body
    /// in full and reports the ones that cannot be read.
    ///
    /// # Errors
    ///
    /// - An error if a geometry cannot be read as far as the build reads it.
    ///   No index is created.
    /// - [`Error::NoGeometryColumn`] on an attribute layer (or a feature table
    ///   with no `gpkg_geometry_columns` row).
    /// - [`Error::NoPrimaryKey`] if the table has no single-column primary key
    ///   (the index keys its rows on that column).
    /// - [`Error::SpatialIndexExists`] if the `rtree_<table>_<column>` virtual
    ///   table already exists.
    pub fn create_spatial_index(&self) -> Result<()> {
        self.create_spatial_index_with(BulkIndexOptions::default())
    }

    /// Builds the RTree spatial index with an explicit choice of build path.
    ///
    /// The same as [`Self::create_spatial_index`], but you pass a
    /// [`BulkIndexOptions`] that sets the threshold between the bulk and
    /// triggered builds. [`BulkIndexOptions::always_bulk`] and
    /// [`BulkIndexOptions::never_bulk`] force one path or the other.
    ///
    /// # Errors
    ///
    /// As [`Self::create_spatial_index`].
    pub fn create_spatial_index_with(&self, options: BulkIndexOptions) -> Result<()> {
        self.create_spatial_index_impl(options, bulk::no_fault)
            .map(|_| ())
    }

    /// The `create_spatial_index` core, returning which path built the index and
    /// taking a [`TestFault`] so that a test can force the bulk gate to fail.
    fn create_spatial_index_impl(
        &self,
        options: BulkIndexOptions,
        fault: TestFault,
    ) -> Result<BuildPath> {
        // Building an index reads every geometry and writes a shadow table
        // against them, so an extension we cannot identify over this table
        // blocks it for the same reason it blocks a row write.
        self.gpkg().check_writable(self.table_name())?;
        let geom = self.require_geometry_column()?;
        let pk = self.require_primary_key()?;
        let conn = self.gpkg().connection();
        let table = self.table_name();
        let column = &geom.column_name;
        let rtree = triggers::rtree_table_name(table, column);
        if table_exists(conn, &rtree)? {
            return Err(Error::SpatialIndexExists {
                table_name: table.to_owned(),
                column_name: column.clone(),
            });
        }

        if bulk::table_row_count(conn, table)? < options.bulk_threshold {
            let tx = WriteTransaction::begin(conn)?;
            create_index_in_transaction(conn, table, column, pk)?;
            tx.commit()?;
            return Ok(BuildPath::Triggered);
        }

        // Bulk path: `fill_index` creates the virtual table, copies the scratch
        // shadow tables (or falls back), then runs `after` in the same
        // transaction to install the triggers and the extension row atomically.
        // No precomputed entry set: the table is already populated, so the
        // envelopes must come from a scan.
        bulk::fill_index(
            conn,
            table,
            column,
            pk,
            &rtree,
            options,
            None,
            fault,
            |conn| {
                for sql in triggers::create_triggers_sql(table, column, pk)? {
                    conn.execute_batch(&sql)?;
                }
                register_extension_row(conn, table, column)?;
                Ok(())
            },
        )
    }

    /// Removes this layer's RTree spatial index: its triggers, the
    /// `rtree_<table>_<column>` virtual table (and its shadow tables), and the
    /// `gpkg_extensions` registration row. The `gpkg_extensions` table itself is
    /// left in place.
    ///
    /// This is idempotent: a layer with no index is left unchanged and the
    /// call returns `Ok`. It removes triggers of any generation, so it also
    /// cleans up a legacy or mixed set.
    ///
    /// # Errors
    ///
    /// [`Error::NoGeometryColumn`] on a layer with no geometry column.
    pub fn drop_spatial_index(&self) -> Result<()> {
        self.gpkg().check_writable(self.table_name())?;
        let geom = self.require_geometry_column()?;
        let conn = self.gpkg().connection();
        let rtree = triggers::rtree_table_name(self.table_name(), &geom.column_name);

        let tx = WriteTransaction::begin(conn)?;
        drop_all_rtree_triggers(conn, self.table_name(), &geom.column_name)?;
        conn.execute_batch(&format!("DROP TABLE IF EXISTS {}", quote(&rtree)?))?;
        crate::extensions::unregister(
            conn,
            self.table_name(),
            &geom.column_name,
            triggers::EXTENSION_NAME,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Repairs a legacy or desynchronised RTree spatial index: installs the
    /// GeoPackage 1.4 trigger set and rebuilds the index content.
    ///
    /// The pre-1.4 `update1` trigger corrupts an index under `UPSERT`. Version
    /// 1.4 renamed the fixed triggers, so the repaired state can be detected by
    /// name. This method is **never** called automatically. A rebuild is
    /// expensive, and this crate works around an index it does not trust
    /// rather than letting it give a wrong answer. [`Layer::extent`], by
    /// contrast, does record what it measures. Its documentation gives the
    /// reasons.
    ///
    /// Repairs every state except a healthy or an absent index (see
    /// [`SpatialIndexStatus`]):
    ///
    /// - [`SpatialIndexStatus::Current`]: already the whole 1.4 set with its
    ///   virtual table. This is a no-op.
    /// - [`SpatialIndexStatus::Legacy`]: a complete pre-1.4 or mixed trigger
    ///   set. Drops every RTree trigger, installs the 1.4 set and rebuilds the
    ///   content.
    /// - [`SpatialIndexStatus::Stale`]: a virtual table with some or all of its
    ///   triggers missing, or orphaned triggers with no table. Runs the same rebuild, which makes
    ///   the index consistent and 1.4-current again.
    /// - [`SpatialIndexStatus::Absent`]: there is nothing to repair, so this
    ///   returns [`Error::NoSpatialIndex`]. Use [`Self::create_spatial_index`].
    ///
    /// The `gpkg_extensions` registration row is left as it is, because a
    /// repair works on an index that was already created, and so already
    /// registered.
    ///
    /// # Errors
    ///
    /// - [`Error::NoGeometryColumn`] on a layer with no geometry column.
    /// - [`Error::NoPrimaryKey`] if the table has no single-column primary key.
    /// - [`Error::NoSpatialIndex`] if there is no index at all to repair.
    pub fn repair_spatial_index(&self) -> Result<()> {
        self.gpkg().check_writable(self.table_name())?;
        let geom = self.require_geometry_column()?;
        let pk = self.require_primary_key()?;
        // Decided from the status, so a repair and a read never disagree about
        // whether an index needs one.
        match self.spatial_index_status()? {
            SpatialIndexStatus::Current => Ok(()),
            SpatialIndexStatus::Absent => Err(Error::NoSpatialIndex {
                table_name: self.table_name().to_owned(),
                column_name: geom.column_name.clone(),
            }),
            // Everything else is repairable by rebuilding: a legacy or mixed
            // trigger set, a virtual table with none or only some of its
            // triggers, or orphaned triggers with no table.
            _ => self.rebuild_index_impl(geom, pk),
        }
    }

    /// Rebuilds the RTree spatial index from the geometries, whatever state
    /// it is in: drops every RTree trigger, installs the 1.4 set, empties the
    /// virtual table and repopulates it, in one transaction.
    ///
    /// [`Self::repair_spatial_index`] is the cheap operation. It only checks
    /// structure, so it does nothing when the virtual table and the whole 1.4
    /// trigger set are present, which says nothing about the entries. Use
    /// this method when an index's *contents* are in doubt.
    /// [`Self::audit_spatial_index`] checks them.
    ///
    /// Like the repair, it is never called automatically, for the same reason.
    /// It reads every geometry in the layer and rewrites the tree, which is too
    /// expensive to do unless you ask.
    ///
    /// # Errors
    ///
    /// As [`Self::repair_spatial_index`], including [`Error::NoSpatialIndex`]
    /// when there is no index to rebuild ([`Self::create_spatial_index`] builds
    /// one).
    pub fn rebuild_spatial_index(&self) -> Result<()> {
        let geom = self.require_geometry_column()?;
        let pk = self.require_primary_key()?;
        if self.spatial_index_status()? == SpatialIndexStatus::Absent {
            return Err(Error::NoSpatialIndex {
                table_name: self.table_name().to_owned(),
                column_name: geom.column_name.clone(),
            });
        }
        self.rebuild_index_impl(geom, pk)
    }

    /// The shared rebuild: 1.4 triggers, an empty virtual table, repopulated.
    fn rebuild_index_impl(&self, geom: &GeometryColumn, pk: &str) -> Result<()> {
        let conn = self.gpkg().connection();
        let rtree = triggers::rtree_table_name(self.table_name(), &geom.column_name);
        let tx = WriteTransaction::begin(conn)?;
        drop_all_rtree_triggers(conn, self.table_name(), &geom.column_name)?;
        for sql in triggers::create_triggers_sql(self.table_name(), &geom.column_name, pk)? {
            conn.execute_batch(&sql)?;
        }
        // Ensure the virtual table exists and is empty before repopulating: it
        // is normally present, but a stale/corrupt file may have lost it.
        if table_exists(conn, &rtree)? {
            conn.execute_batch(&format!("DELETE FROM {}", quote(&rtree)?))?;
        } else {
            conn.execute_batch(&triggers::create_rtree_table_sql(
                self.table_name(),
                &geom.column_name,
            )?)?;
        }
        conn.execute_batch(&triggers::populate_rtree_sql(
            self.table_name(),
            &geom.column_name,
            pk,
        )?)?;
        tx.commit()?;
        Ok(())
    }

    /// Compares the RTree's contents against the geometries they describe.
    ///
    /// [`Self::spatial_index_status`] checks whether the index is *there*.
    /// This method checks whether it is *right*, which structure can't tell
    /// you. A file may arrive with a structurally perfect index whose entries
    /// were never populated, were populated partially, or were left behind by
    /// rows since deleted.
    ///
    /// It reads every geometry in the layer, so it is expensive. Run it as a
    /// deliberate audit, not before each query. It writes nothing. If the
    /// result is not [`SpatialIndexAudit::is_consistent`], fix the index with
    /// [`Self::rebuild_spatial_index`].
    ///
    /// # Errors
    ///
    /// - [`Error::NoGeometryColumn`] on a layer with no geometry column.
    /// - [`Error::NoPrimaryKey`] if the table has no single-column primary key,
    ///   since the index is keyed on it.
    /// - [`Error::NoSpatialIndex`] if the virtual table is absent.
    pub fn audit_spatial_index(&self) -> Result<SpatialIndexAudit> {
        let geom = self.require_geometry_column()?;
        let pk = self.require_primary_key()?;
        let conn = self.gpkg().connection();
        let rtree = quote(&triggers::rtree_table_name(
            self.table_name(),
            &geom.column_name,
        ))?;
        if !table_exists(
            conn,
            &triggers::rtree_table_name(self.table_name(), &geom.column_name),
        )? {
            return Err(Error::NoSpatialIndex {
                table_name: self.table_name().to_owned(),
                column_name: geom.column_name.clone(),
            });
        }
        let table = quote(self.table_name())?;
        let column = quote(&geom.column_name)?;
        let key = quote(pk)?;

        // One pass over the indexable rows: how many there are, how many have
        // no entry, and how many have one that fails to cover them, by the
        // rule of `rtree::entry_covers`. That rule follows the RTree module's
        // own rounding, which SQL cannot express, so the rows come back here.
        let mut indexable = 0_usize;
        let mut missing = 0_usize;
        let mut not_covering = 0_usize;
        let mut stmt = conn.prepare(&format!(
            "SELECT r.id, r.minx, r.maxx, r.miny, r.maxy, \
             ST_MinX(f.{column}), ST_MaxX(f.{column}), ST_MinY(f.{column}), ST_MaxY(f.{column}) \
             FROM {table} f LEFT JOIN {rtree} r ON r.id = f.{key} \
             WHERE f.{column} IS NOT NULL AND NOT ST_IsEmpty(f.{column})"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            indexable += 1;
            if row.get::<_, Option<i64>>(0)?.is_none() {
                missing += 1;
                continue;
            }
            let stored: [f64; 4] = [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?];
            let envelope: [Option<f64>; 4] = [row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?];
            // A geometry with no finite coordinate has no envelope to cover.
            if let [Some(min_x), Some(max_x), Some(min_y), Some(max_y)] = envelope
                && !geopackage_core::rtree::entry_covers(stored, [min_x, max_x, min_y, max_y])
            {
                not_covering += 1;
            }
        }
        drop(rows);
        drop(stmt);

        let (entries, extra): (i64, i64) = conn.query_row(
            &format!(
                "SELECT count(*),                  sum(CASE WHEN NOT EXISTS (                    SELECT 1 FROM {table} f WHERE f.{key} = r.id                    AND f.{column} IS NOT NULL AND NOT ST_IsEmpty(f.{column})                  ) THEN 1 ELSE 0 END)                  FROM {rtree} r"
            ),
            [],
            |row| Ok((row.get(0)?, row.get::<_, Option<i64>>(1)?.unwrap_or(0))),
        )?;

        let count = |n: i64| usize::try_from(n).unwrap_or(0);
        Ok(SpatialIndexAudit {
            indexable,
            entries: count(entries),
            missing,
            extra: count(extra),
            not_covering,
        })
    }

    /// Returns this layer's geometry column, or [`Error::NoGeometryColumn`]
    /// when it has none (an attribute layer, or a feature table with no
    /// `gpkg_geometry_columns` row).
    pub(crate) fn require_geometry_column(&self) -> Result<&GeometryColumn> {
        self.geometry_column()
            .ok_or_else(|| Error::NoGeometryColumn {
                table_name: self.table_name().to_owned(),
            })
    }

    /// Returns this layer's single-column primary key, or
    /// [`Error::NoPrimaryKey`].
    pub(crate) fn require_primary_key(&self) -> Result<&str> {
        self.primary_key_column()
            .ok_or_else(|| Error::NoPrimaryKey {
                table_name: self.table_name().to_owned(),
            })
    }
}

/// Creates the RTree virtual table, installs the GeoPackage 1.4 trigger set,
/// populates it from the table's existing rows, and registers the extension.
///
/// Every statement runs on `conn`, which the caller must already have inside a
/// transaction, and nothing is committed here. Two callers need this. The
/// triggered branch of [`Layer::create_spatial_index`] opens its own
/// transaction. [`crate::GeoPackage::create_layer`] builds the layer and its
/// index in one transaction, so a failure cannot leave a table behind without
/// an index.
///
/// The population statement is a no-op on the fresh, empty table `create_layer`
/// hands it.
pub(crate) fn create_index_in_transaction(
    conn: &Connection,
    table: &str,
    column: &str,
    pk: &str,
) -> Result<()> {
    conn.execute_batch(&triggers::create_rtree_table_sql(table, column)?)?;
    for sql in triggers::create_triggers_sql(table, column, pk)? {
        conn.execute_batch(&sql)?;
    }
    conn.execute_batch(&triggers::populate_rtree_sql(table, column, pk)?)?;
    register_extension_row(conn, table, column)
}

/// Registers the `gpkg_rtree_index` extension for `table`/`column`, creating
/// `gpkg_extensions` on first use. The `extension_name`, `definition`, and
/// `scope` values are the spec-prescribed constants from
/// [`geopackage_core::triggers`] (Annex F.3, Requirements 75 and 76).
fn register_extension_row(conn: &Connection, table: &str, column: &str) -> Result<()> {
    crate::extensions::register(
        conn,
        Some(table),
        Some(column),
        triggers::EXTENSION_NAME,
        triggers::EXTENSION_DEFINITION,
        triggers::EXTENSION_SCOPE,
    )
}

/// Drops every RTree trigger for `table`/`column`, of any generation, by
/// name.
///
/// Triggers fire on the user table, so their `sqlite_master.tbl_name` is
/// `table`. The ones belonging to this index share the
/// `rtree_<table>_<column>_` name prefix, the same prefix rule
/// [`triggers::classify_triggers`] uses.
///
/// The bulk `write_all` path ([`crate::writer`]) also uses this. It drops the
/// triggers before a bulk insert so the index is not maintained per-row, then
/// reinstalls them after the bulk rebuild.
pub(crate) fn drop_all_rtree_triggers(conn: &Connection, table: &str, column: &str) -> Result<()> {
    let prefix = format!("{}_", triggers::rtree_table_name(table, column));
    let names: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?;
        stmt.query_map([table], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for name in names.iter().filter(|n| n.starts_with(&prefix)) {
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {}", quote(name)?))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GeoPackage, GeometrySpec, TableSchemaBuilder};
    use geo_types::Point;
    use geopackage_core::types::GeometryType;

    /// A GeoPackage with a `pts(fid, geom)` point layer populated via the
    /// writer. Coordinates are chosen exact-in-`f32` so the index bounds equal
    /// the `ST_*` envelope scan.
    fn populated(points: &[(i64, f64, f64)]) -> (tempfile::TempDir, GeoPackage) {
        let dir = tempfile::tempdir().unwrap();
        let gpkg = GeoPackage::create(dir.path().join("t.gpkg")).unwrap();
        let builder = TableSchemaBuilder::new("pts")
            .geometry(GeometrySpec::new(GeometryType::Point, 4326))
            // These tests drive the index lifecycle themselves.
            .spatial_index(false);
        let layer = gpkg.create_layer(&builder).unwrap();
        let mut writer = layer.writer().unwrap();
        for &(fid, x, y) in points {
            writer.insert(Some(fid), &Point::new(x, y), &[]).unwrap();
        }
        writer.commit().unwrap();
        (dir, gpkg)
    }

    /// Returns `true` if the rtree contents equal a manual `ST_*` envelope
    /// scan.
    fn rtree_matches_scan(gpkg: &GeoPackage) -> bool {
        let conn = gpkg.connection();
        let read = |sql: &str| -> Vec<(i64, f64, f64, f64, f64)> {
            let mut stmt = conn.prepare(sql).unwrap();
            stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        read("SELECT id, minx, maxx, miny, maxy FROM rtree_pts_geom ORDER BY id")
            == read(
                "SELECT fid, ST_MinX(geom), ST_MaxX(geom), ST_MinY(geom), ST_MaxY(geom) \
                 FROM pts WHERE geom NOT NULL AND NOT ST_IsEmpty(geom) ORDER BY fid",
            )
    }

    /// A [`TestFault`] that deletes a row from the written index, so it no longer
    /// matches the accumulated set and the gate must reject it.
    fn corrupt_written_index(conn: &Connection, rtree: &str) -> Result<()> {
        conn.execute_batch(&format!(
            "DELETE FROM {} WHERE id = (SELECT min(id) FROM {})",
            quote(rtree)?,
            quote(rtree)?
        ))?;
        Ok(())
    }

    /// A [`TestFault`] that shrinks one stored bound so it no longer contains
    /// the geometry it indexes, leaving the row count and the set of ids
    /// intact. The gate has to match the row to its accumulated entry and
    /// compare the bounds to catch this.
    fn shrink_one_stored_bound(conn: &Connection, rtree: &str) -> Result<()> {
        conn.execute_batch(&format!(
            // Moved rather than inverted: the rtree itself rejects `minx > maxx`,
            // so the box stays well formed and simply sits somewhere else.
            "UPDATE {} SET minx = 1e6, maxx = 1e6 WHERE id = (SELECT max(id) FROM {})",
            quote(rtree)?,
            quote(rtree)?
        ))?;
        Ok(())
    }

    #[test]
    fn bulk_path_builds_a_correct_index() {
        let (_dir, gpkg) = populated(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
        let layer = gpkg.layer("pts").unwrap();
        let path = layer
            .create_spatial_index_impl(BulkIndexOptions::always_bulk(), bulk::no_fault)
            .unwrap();
        assert_eq!(path, BuildPath::Bulk);
        assert!(layer.has_spatial_index().unwrap());
        assert!(rtree_matches_scan(&gpkg));
    }

    #[test]
    fn below_threshold_uses_the_triggered_path() {
        let (_dir, gpkg) = populated(&[(1, 1.0, 1.0)]);
        let layer = gpkg.layer("pts").unwrap();
        let path = layer
            .create_spatial_index_impl(BulkIndexOptions::never_bulk(), bulk::no_fault)
            .unwrap();
        assert_eq!(path, BuildPath::Triggered);
        assert!(rtree_matches_scan(&gpkg));
    }

    #[test]
    fn corrupt_scratch_falls_back_to_the_triggered_path() {
        let (_dir, gpkg) = populated(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
        let layer = gpkg.layer("pts").unwrap();
        let path = layer
            .create_spatial_index_impl(
                BulkIndexOptions::always_bulk()
                    .with_verification(crate::BulkVerification::Structure),
                corrupt_written_index,
            )
            .unwrap();
        // The gate rejected the corrupted index and rebuilt it through the
        // triggers. Verification is opt-in as of 0.6, so this asks for it:
        // without it there is nothing to fail and nothing to fall back from,
        // which `a_corrupt_index_is_kept_when_verification_is_off` pins.
        assert_eq!(path, BuildPath::TriggeredFallback);
        assert!(layer.has_spatial_index().unwrap());
        // The fallback still produced a correct index.
        assert!(rtree_matches_scan(&gpkg));
    }

    #[test]
    fn a_corrupt_index_is_kept_when_verification_is_off() {
        // The cost of the new default, stated as a test rather than only in the
        // documentation: with nothing read back there is nothing to fail, so a
        // corrupt build is kept and no fallback happens. This is what a caller
        // buys the 45% with, and why `BulkVerification` still reaches the old
        // behaviour.
        let (_dir, gpkg) = populated(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
        let layer = gpkg.layer("pts").unwrap();
        let path = layer
            .create_spatial_index_impl(BulkIndexOptions::always_bulk(), corrupt_written_index)
            .unwrap();
        assert_eq!(path, BuildPath::Bulk, "no gate, so no fallback");
        // And the damage is real, which is the point: the index no longer
        // agrees with the rows, and only an explicit audit would say so.
        assert!(!layer.audit_spatial_index().unwrap().is_consistent());
    }

    #[test]
    fn stored_bounds_that_exclude_their_geometry_fall_back() {
        let (_dir, gpkg) = populated(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
        let layer = gpkg.layer("pts").unwrap();
        let path = layer
            .create_spatial_index_impl(
                BulkIndexOptions::always_bulk()
                    .with_verification(crate::BulkVerification::Contents),
                shrink_one_stored_bound,
            )
            .unwrap();
        // Every id is still present and the count still matches, so only the
        // content check rejects this, by comparing each row's bounds against
        // the entry it indexes. `Contents` is therefore enough.
        assert_eq!(path, BuildPath::TriggeredFallback);
        assert!(rtree_matches_scan(&gpkg));
    }

    #[test]
    fn status_classifies_absent_and_current() {
        let (_dir, gpkg) = populated(&[(1, 1.0, 1.0)]);
        let layer = gpkg.layer("pts").unwrap();
        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Absent
        );
        layer.create_spatial_index().unwrap();
        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Current
        );
    }

    /// Dropping the triggers while leaving the virtual table produces a `Stale`
    /// index, a state a file written by another tool can arrive in. The rows
    /// are committed, and the rtree table is present but no longer
    /// maintained. The status detector must flag it `Stale`, the read gate must
    /// reject it, and `repair_spatial_index` must rebuild it to `Current`.
    #[test]
    fn stale_index_is_detected_and_repaired() {
        let (_dir, gpkg) = populated(&[(1, 10.0, 20.0), (2, -5.0, 7.0), (3, 100.0, 100.0)]);
        let layer = gpkg.layer("pts").unwrap();
        layer.create_spatial_index().unwrap();
        assert!(rtree_matches_scan(&gpkg));

        // Simulate the interrupted-bulk-build window: triggers gone, table kept.
        drop_all_rtree_triggers(gpkg.connection(), "pts", "geom").unwrap();

        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Stale
        );
        // The read path declines a stale index (falls back to a full scan)
        // rather than trusting desynced contents.
        assert!(!layer.has_spatial_index().unwrap());

        // repair rebuilds and reinstalls the 1.4 triggers.
        layer.repair_spatial_index().unwrap();
        assert_eq!(
            layer.spatial_index_status().unwrap(),
            SpatialIndexStatus::Current
        );
        assert!(layer.has_spatial_index().unwrap());
        assert!(rtree_matches_scan(&gpkg));
    }

    #[test]
    fn repair_absent_index_errors() {
        let (_dir, gpkg) = populated(&[(1, 1.0, 1.0)]);
        let layer = gpkg.layer("pts").unwrap();
        assert!(matches!(
            layer.repair_spatial_index(),
            Err(Error::NoSpatialIndex { .. })
        ));
    }
}
