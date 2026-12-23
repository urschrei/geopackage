use geo_traits::{Dimensions, GeometryTrait};
use geopackage_core::datetime::DateTime;
use geopackage_core::extensions::{Extension, GEOM_TYPE_EXTENSION_DEFINITION};
use geopackage_core::geometry::encode_gpb;
use geopackage_core::geometry::encode_gpb_from_wkb;
use geopackage_core::ident::quote;
use geopackage_core::types::{ColumnType, GeometryTypeSet, ZmFlag};
use rusqlite::types::{ToSqlOutput, Value as SqlValue, ValueRef};
use rusqlite::{CachedStatement, Connection, Params, params_from_iter};

use crate::extensions;
use crate::transaction::WriteTransaction;
use crate::value::{describe, is_storable, value_ref_to_bind, value_to_bind};
use crate::{ConversionOptions, Error, Layer, Result, Value, ValueRef as CellRef};

use super::constraints::{AsCheckable, Checkable, ColumnConstraints};

/// A prepared-statement writer over one layer, owning a transaction.
///
/// Obtain one with [`crate::Layer::writer`]. Each `insert`/`update`/`delete`
/// stages into the writer's transaction through a statement the writer keeps.
/// [`Self::commit`] flushes catalogue metadata and commits. Dropping a writer
/// without committing rolls its transaction back. The `gpkg_contents` bounding
/// box is grown by a running fold over written geometry envelopes, and
/// `last_change` is refreshed on commit.
///
/// Committing and dropping work differently when the writer was opened inside
/// a transaction the caller had already begun. See [`Self::commit`].
///
/// # Column types
///
/// SQLite stores any value in any column. A writer accepts only a value that a
/// read of the layer, with its [`ConversionOptions`], returns: the text `12`
/// is accepted for an `INTEGER` column, because SQLite converts it, and the
/// text `x` is [`Error::ColumnTypeViolation`]. The length of `TEXT(n)` and
/// `BLOB(n)` and the range of the narrower integer types are not checked. A
/// column whose declared type is outside the spec's vocabulary accepts every
/// value.
///
/// # The bounding box
///
/// The fold is seeded from the recorded `gpkg_contents` box and grows with
/// each written geometry. Deletes do not shrink it, since an over-estimate is
/// spec-legal and shrinking would need a rescan. The fold is written back only
/// when it is guaranteed to cover the layer. A writer that started with no
/// usable recorded box over a table that already contained rows leaves the
/// extent alone. Recording a box that covers only its own writes would replace
/// an accurate "unknown" with one that excludes every pre-existing row.
/// [`crate::Layer::recompute_extent`] records the true extent on request.
///
/// # Writing while a cursor over the same layer is stepping
///
/// A writer and a [`crate::FeatureCursor`] share the connection, so a scan
/// can drive its own updates. SQLite promises no isolation between a `SELECT`
/// and writes on the same connection. In practice the scan is stable when the
/// cursor is a plain table scan ([`crate::Layer::cursor`]), the columns
/// written are not ones the scan's index reads, and the primary key is not
/// written. Avoid writing geometries during a [`crate::Layer::cursor_in`]
/// scan. The RTree drives that scan, and a geometry write moves rows within
/// it, which can make the scan return rows it has already returned. Recompute
/// geometries in two passes instead: collect the feature ids, finish the scan,
/// then write.
pub struct FeatureWriter<'conn> {
    /// Opened by [`crate::Layer::writer`], or inherited from the caller. Only
    /// the commit tells them apart. Every statement is issued against `conn`,
    /// which is the same connection either way.
    tx: WriteTransaction<'conn>,
    /// The connection the transaction runs on, for preparing the statement a
    /// partial update needs, whose shape is not known until it is called.
    conn: &'conn Connection,
    table_name: String,
    quoted_table: String,
    /// The primary-key expression: the quoted pk column, or `rowid`.
    pk_expr: String,
    /// The value columns, in value order. They exclude the geometry and the
    /// primary key.
    value_columns: Vec<ValueColumn>,
    geometry: Option<GeomTarget>,
    bbox: BboxFold,
    /// The four possible `INSERT` statements, by whether the row has an
    /// explicit feature id and whether it has a geometry.
    ///
    /// A layer's shape is fixed for a writer's lifetime, so every statement it
    /// can issue is composed and prepared once, here, rather than per row.
    /// Composing an `INSERT` costs a `Vec` of column names, a `String` per
    /// placeholder and two joins: around seventeen allocations for a
    /// fifteen-column table. Looking one up in the connection's statement cache
    /// costs one more. Prepared up front, a row costs neither.
    ///
    /// The statements come from the connection rather than from `tx`, so they
    /// borrow what the transaction borrows instead of the transaction itself.
    /// They still run inside it, because a SQLite transaction belongs to the
    /// connection, not to the statements prepared against it.
    insert_stmts: [CachedStatement<'conn>; 4],
    /// The two possible `UPDATE` statements, by whether the row has a
    /// geometry. A writer's update sets every value column, so there are only
    /// these two shapes.
    update_stmts: [CachedStatement<'conn>; 2],
    /// The `DELETE`, likewise fixed for the writer's lifetime.
    delete_stmt: CachedStatement<'conn>,
    /// The `gpkg_schema` constraints to check written values against, resolved
    /// once here. Empty unless the file was opened with enforcement turned on.
    constraints: ColumnConstraints<'conn>,
    /// The layer's conversion options. A value is accepted if a read with
    /// these options returns it.
    conversion: ConversionOptions,
    /// The value columns named by the most recent [`Self::update_columns`]
    /// call, in the order given, and the statement prepared for them.
    ///
    /// The caller chooses a partial update's shape, so it cannot be prepared
    /// up front like the others. Because the last one is kept, a loop that
    /// recomputes the same columns for every row prepares once. A caller
    /// alternating between two sets of columns re-prepares on each change.
    /// The starting state names no columns, which is still a valid statement
    /// (it assigns the primary key to itself), so the slot is never empty.
    partial_columns: Vec<String>,
    partial_stmt: CachedStatement<'conn>,
    /// Set by any insert, or by any update or delete that changed a row.
    /// Drives `last_change`.
    dirty: bool,
    /// A geometry was written (drives the bounding-box flush).
    bbox_dirty: bool,
    /// Whether the fold covers the whole layer, and so may be recorded. False
    /// when the writer started with no usable recorded box over a table that
    /// already contained rows, which makes the fold a lower bound rather than
    /// the extent.
    bbox_covers_layer: bool,
    /// The non-linear geometry types written through this writer, which the
    /// flush registers as `gpkg_geom_<TYPE>` rows.
    ///
    /// Only the WKB entry points can add to this, because a `GeometryTrait`
    /// has no non-linear representation. The types are accumulated rather
    /// than registered per row, so a write of a million curves issues one
    /// registration instead of a million lookups. They are registered at the
    /// flush, so a writer dropped without committing registers nothing,
    /// matching the rows it also did not write.
    geometry_types: GeometryTypeSet,
}

impl<'a> Layer<'a> {
    /// Begins a write transaction over this layer, returning a
    /// [`FeatureWriter`].
    ///
    /// The writer owns the transaction. Stage rows with its `insert`/`update`/
    /// `delete` methods, then call [`FeatureWriter::commit`]. Dropping the
    /// writer without committing rolls the transaction back.
    ///
    /// The exception is when a transaction is already open on the connection.
    /// The writer then joins that transaction, and committing and rolling back
    /// are up to whoever began it. [`FeatureWriter::commit`] describes what
    /// changes.
    pub fn writer(&self) -> Result<FeatureWriter<'a>> {
        self.gpkg().check_writable(self.table_name())?;
        let conn: &Connection = self.gpkg().connection();
        let tx = WriteTransaction::begin(conn)?;
        let existing = self.stored_extent()?;
        // An unusable recorded box over a table that already contains rows
        // makes the fold a lower bound: it can be grown and used, but not
        // recorded.
        let bbox_covers_layer = existing.is_some() || !self.has_rows()?;

        let pk_name = self.primary_key_column();
        let pk_expr = match pk_name {
            Some(pk) => quote(pk)?,
            None => "rowid".to_owned(),
        };
        // The same set the read path yields: the layer's value columns exclude
        // both the geometry and the primary key, which are written through
        // their own arguments.
        let value_columns = self
            .value_columns()
            .iter()
            .map(|c| {
                Ok(ValueColumn {
                    quoted: quote(&c.name)?,
                    name: c.name.clone(),
                    column_type: c.column_type.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let geometry = match self.geometry_column() {
            Some(g) => Some(GeomTarget {
                name: g.column_name.clone(),
                quoted_name: quote(&g.column_name)?,
                srs_id: g.srs_id,
                z: g.z,
                m: g.m,
            }),
            None => None,
        };
        let mut bbox = BboxFold::new();
        bbox.seed(existing.map(|b| [b.min_x, b.max_x, b.min_y, b.max_y]));
        let quoted_table = quote(self.table_name())?;

        // Compose every statement the writer can issue, then prepare them all,
        // before anything moves into the writer.
        let shape = Shape {
            table_name: self.table_name(),
            quoted_table: &quoted_table,
            pk_expr: &pk_expr,
            value_columns: &value_columns,
            geometry: geometry.as_ref(),
        };
        let insert_stmts = [
            conn.prepare_cached(&build_insert_sql(&shape, false, false))?,
            conn.prepare_cached(&build_insert_sql(&shape, true, false))?,
            conn.prepare_cached(&build_insert_sql(&shape, false, true))?,
            conn.prepare_cached(&build_insert_sql(&shape, true, true))?,
        ];
        let update_stmts = [
            conn.prepare_cached(&build_update_sql(&shape, false))?,
            conn.prepare_cached(&build_update_sql(&shape, true))?,
        ];
        let delete_stmt =
            conn.prepare_cached(&format!("DELETE FROM {quoted_table} WHERE {pk_expr} = ?1"))?;
        let partial_stmt = conn.prepare_cached(&build_partial_update_sql(&shape, &[])?)?;
        let constraints = ColumnConstraints::read(self, conn, &value_columns)?;

        Ok(FeatureWriter {
            tx,
            conn,
            table_name: self.table_name().to_owned(),
            quoted_table,
            pk_expr,
            value_columns,
            geometry,
            bbox,
            insert_stmts,
            update_stmts,
            delete_stmt,
            partial_columns: Vec::new(),
            partial_stmt,
            dirty: false,
            bbox_dirty: false,
            bbox_covers_layer,
            constraints,
            conversion: self.conversion_options(),
            geometry_types: GeometryTypeSet::new(),
        })
    }
}

impl<'conn> FeatureWriter<'conn> {
    /// Inserts a feature with a geometry, returning its feature id.
    ///
    /// Pass `None` as `fid` to let SQLite assign the id, which is returned, or
    /// `Some(id)` for an explicit id. `values` must have one entry per value
    /// column, in the layer's value-column order.
    ///
    /// Values are borrowed. A row read from one layer binds straight into
    /// another without its text and blob cells being copied, and a literal
    /// needs no allocation: write `ValueRef::Text("a")` rather than
    /// `Value::Text("a".to_owned())`. Convert an owned [`Value`] with
    /// `ValueRef::from`.
    ///
    /// # Errors
    ///
    /// - [`Error::NoGeometryColumn`] if the layer has no geometry column (use
    ///   [`Self::insert_row`]).
    /// - [`Error::ZmViolation`] if the geometry's `z`/`m` presence breaks the
    ///   column's constraint.
    /// - [`Error::ValueCountMismatch`] if `values` has the wrong length.
    /// - [`Error::ColumnTypeViolation`] if a column's declared type does not
    ///   accept its value.
    #[hotpath::measure(label = "FeatureWriter::insert")]
    pub fn insert<G: GeometryTrait<T = f64>>(
        &mut self,
        fid: Option<i64>,
        geometry: &G,
        values: &[CellRef<'_>],
    ) -> Result<i64> {
        self.check_constraints(values)?;
        self.insert_geometry_binds(
            fid,
            geometry,
            values.len(),
            values.iter().copied().map(value_ref_to_bind),
        )
        .map(|(assigned, _)| assigned)
    }

    /// Inserts a feature whose geometry is already ISO WKB, returning its
    /// feature id.
    ///
    /// [`Self::insert`] takes a geometry object, and the `geo-traits`
    /// interface can only describe the linear types. The non-linear types
    /// (`CIRCULARSTRING`, `COMPOUNDCURVE`, `CURVEPOLYGON`, `MULTICURVE`,
    /// `MULTISURFACE`) have no such representation, so you write them as WKB
    /// bytes. The bytes are read for the envelope that the header and the index
    /// both need, and to reject a body that is not ISO WKB.
    ///
    /// The bytes are copied into the blob, not re-serialised, so a body read
    /// from another GeoPackage passes through unchanged.
    ///
    /// # Errors
    ///
    /// As [`Self::insert`], plus [`Error::Core`] if the bytes are not a
    /// geometry that can be read: malformed, EWKB rather than ISO WKB, or one
    /// of the abstract supertypes, which have no encoding.
    #[hotpath::measure(label = "FeatureWriter::insert_wkb")]
    pub fn insert_wkb(
        &mut self,
        fid: Option<i64>,
        wkb: &[u8],
        values: &[CellRef<'_>],
    ) -> Result<i64> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let geom = self
            .geometry
            .as_ref()
            .ok_or_else(|| Error::NoGeometryColumn {
                table_name: self.table_name.clone(),
            })?;
        let encoded = encode_gpb_from_wkb(wkb, geom.srs_id).map_err(|e| Error::Core(e.into()))?;
        let has_z = matches!(encoded.dimensions, Dimensions::Xyz | Dimensions::Xyzm);
        let has_m = matches!(encoded.dimensions, Dimensions::Xym | Dimensions::Xyzm);
        self.check_zm("z", geom.z, has_z, &geom.name)?;
        self.check_zm("m", geom.m, has_m, &geom.name)?;

        let assigned = self.exec_insert(
            fid.is_some(),
            true,
            params_from_iter(
                fid.map(|id| ToSqlOutput::Borrowed(ValueRef::Integer(id)))
                    .into_iter()
                    .chain(values.iter().copied().map(value_ref_to_bind))
                    .chain(std::iter::once(ToSqlOutput::Owned(SqlValue::Blob(
                        encoded.blob,
                    )))),
            ),
            fid,
        )?;
        if let Some(envelope) = encoded.xy_envelope {
            self.bbox.add(envelope);
            self.bbox_dirty = true;
        }
        // After the row is in, so a rejected insert does not register a type
        // the table does not hold.
        self.geometry_types.extend(encoded.extension_types);
        self.dirty = true;
        Ok(assigned)
    }

    /// Like [`Self::insert`], but also returns the geometry's XY envelope
    /// (`[min_x, max_x, min_y, max_y]`, `None` for an empty geometry).
    ///
    /// The bulk write path uses the envelope to accumulate RTree entries
    /// without a second `ST_*` scan of the table.
    pub(crate) fn insert_returning_envelope<G: GeometryTrait<T = f64>>(
        &mut self,
        fid: Option<i64>,
        geometry: &G,
        values: &[Value],
    ) -> Result<(i64, Option<[f64; 4]>)> {
        self.check_constraints(values)?;
        self.insert_geometry_binds(
            fid,
            geometry,
            values.len(),
            values.iter().map(value_to_bind),
        )
    }

    /// The shared body of the geometry inserts. It takes its bindings as an
    /// iterator, so both an owned `&[Value]` and a borrowed `&[ValueRef]` reach
    /// it without being collected into a vector first.
    fn insert_geometry_binds<'v, G, I>(
        &mut self,
        fid: Option<i64>,
        geometry: &G,
        count: usize,
        binds: I,
    ) -> Result<(i64, Option<[f64; 4]>)>
    where
        G: GeometryTrait<T = f64>,
        I: Iterator<Item = ToSqlOutput<'v>>,
    {
        self.check_value_count(count)?;
        let (blob, xy) = self.encode_geometry(geometry)?;
        // Bound straight from the caller's values and the freshly encoded blob,
        // in one chained iterator: no vector of bindings per row, and no copy
        // of the row's text and blob cells.
        let assigned = self.exec_insert(
            fid.is_some(),
            true,
            params_from_iter(
                fid.map(|id| ToSqlOutput::Borrowed(ValueRef::Integer(id)))
                    .into_iter()
                    .chain(binds)
                    .chain(std::iter::once(ToSqlOutput::Owned(SqlValue::Blob(blob)))),
            ),
            fid,
        )?;
        if let Some(envelope) = xy {
            self.bbox.add(envelope);
            self.bbox_dirty = true;
        }
        self.dirty = true;
        Ok((assigned, xy))
    }

    /// Inserts a feature whose geometry is already ISO WKB.
    ///
    /// This is the counterpart of [`Self::insert_returning_envelope`] for
    /// [`crate::Layer::write_all_wkb`], which has [`Value`]s, and for the
    /// columnar path, which has bindings. An Arrow batch already stores every
    /// string and blob contiguously, so a binding that borrows from the batch
    /// costs nothing, whereas building a `Value` would allocate and copy per
    /// cell. Only `DATE` and `DATETIME` have to be owned, because they are
    /// formatted rather than copied.
    ///
    /// The WKB is parsed once, for the envelope that the header and the index
    /// both need, and to reject a body that is not ISO WKB.
    ///
    /// # Errors
    ///
    /// As [`Self::insert_returning_envelope`], plus [`Error::Core`] if the bytes
    /// are not a geometry the `wkb` reader accepts.
    #[hotpath::measure(label = "FeatureWriter::insert_wkb_bound")]
    pub(crate) fn insert_wkb_bound<V: AsCheckable>(
        &mut self,
        fid: Option<i64>,
        wkb: &[u8],
        values: &[V],
    ) -> Result<(i64, Option<[f64; 4]>)> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let geom = self
            .geometry
            .as_ref()
            .ok_or_else(|| Error::NoGeometryColumn {
                table_name: self.table_name.clone(),
            })?;
        let encoded = encode_gpb_from_wkb(wkb, geom.srs_id).map_err(|e| Error::Core(e.into()))?;
        let has_z = matches!(encoded.dimensions, Dimensions::Xyz | Dimensions::Xyzm);
        let has_m = matches!(encoded.dimensions, Dimensions::Xym | Dimensions::Xyzm);
        self.check_zm("z", geom.z, has_z, &geom.name)?;
        self.check_zm("m", geom.m, has_m, &geom.name)?;

        // The caller's bindings are bound by reference; only the fid and the
        // freshly built blob are owned, and the blob moves into its binding
        // rather than being borrowed from something that has to outlive the
        // statement.
        let assigned = self.exec_insert(
            fid.is_some(),
            true,
            params_from_iter(
                fid.map(|id| ToSqlOutput::Borrowed(ValueRef::Integer(id)))
                    .into_iter()
                    .chain(values.iter().map(AsCheckable::bind))
                    .chain(std::iter::once(ToSqlOutput::Owned(SqlValue::Blob(
                        encoded.blob,
                    )))),
            ),
            fid,
        )?;
        if let Some(envelope) = encoded.xy_envelope {
            self.bbox.add(envelope);
            self.bbox_dirty = true;
        }
        // As in `insert_wkb`: recorded once the row is in.
        self.geometry_types.extend(encoded.extension_types);
        self.dirty = true;
        Ok((assigned, encoded.xy_envelope))
    }

    /// Like [`Self::insert_wkb_bound`], for a row with no geometry.
    #[cfg(feature = "arrow")]
    #[hotpath::measure(label = "FeatureWriter::insert_row_bound")]
    pub(crate) fn insert_row_bound(
        &mut self,
        fid: Option<i64>,
        values: &[rusqlite::types::ToSqlOutput<'_>],
    ) -> Result<i64> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let assigned = self.exec_insert(
            fid.is_some(),
            false,
            params_from_iter(
                fid.map(|id| ToSqlOutput::Borrowed(ValueRef::Integer(id)))
                    .into_iter()
                    .chain(values.iter().map(borrow_bind)),
            ),
            fid,
        )?;
        self.dirty = true;
        Ok(assigned)
    }

    /// Inserts a row with no geometry (a NULL geometry on a feature table, or
    /// an attribute row), returning its feature id.
    ///
    /// # Errors
    ///
    /// - [`Error::ValueCountMismatch`] if `values` has the wrong length.
    /// - [`Error::ColumnTypeViolation`] if a column's declared type does not
    ///   accept its value.
    #[hotpath::measure(label = "FeatureWriter::insert_row")]
    pub fn insert_row(&mut self, fid: Option<i64>, values: &[CellRef<'_>]) -> Result<i64> {
        self.check_constraints(values)?;
        self.insert_row_binds(
            fid,
            values.len(),
            values.iter().copied().map(value_ref_to_bind),
        )
    }

    /// Like [`Self::insert_row`], for a caller with owned values.
    pub(crate) fn insert_row_owned(&mut self, fid: Option<i64>, values: &[Value]) -> Result<i64> {
        self.check_constraints(values)?;
        self.insert_row_binds(fid, values.len(), values.iter().map(value_to_bind))
    }

    /// The shared body of the geometryless inserts. As with
    /// [`Self::insert_geometry_binds`], the bindings arrive as an iterator so
    /// neither caller has to collect them first.
    fn insert_row_binds<'v, I>(&mut self, fid: Option<i64>, count: usize, binds: I) -> Result<i64>
    where
        I: Iterator<Item = ToSqlOutput<'v>>,
    {
        self.check_value_count(count)?;
        let assigned = self.exec_insert(
            fid.is_some(),
            false,
            params_from_iter(
                fid.map(|id| ToSqlOutput::Borrowed(ValueRef::Integer(id)))
                    .into_iter()
                    .chain(binds),
            ),
            fid,
        )?;
        self.dirty = true;
        Ok(assigned)
    }

    /// Updates the feature `fid`, setting its geometry and values. Returns
    /// whether a row matched.
    ///
    /// Writing a geometry while a cursor over the same layer is stepping is
    /// the one case the [`FeatureWriter`] notes say to avoid. On an indexed
    /// layer, it moves the row within the index the scan may be reading.
    ///
    /// # Errors
    ///
    /// As [`Self::insert`].
    pub fn update<G: GeometryTrait<T = f64>>(
        &mut self,
        fid: i64,
        geometry: &G,
        values: &[CellRef<'_>],
    ) -> Result<bool> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let (blob, xy) = self.encode_geometry(geometry)?;
        let matched = self.exec_update(
            true,
            params_from_iter(values.iter().copied().map(value_ref_to_bind).chain([
                ToSqlOutput::Owned(SqlValue::Blob(blob)),
                ToSqlOutput::Borrowed(ValueRef::Integer(fid)),
            ])),
        )?;
        if matched {
            if let Some(envelope) = xy {
                self.bbox.add(envelope);
                self.bbox_dirty = true;
            }
            self.dirty = true;
        }
        Ok(matched)
    }

    /// Like [`Self::update`], but takes the geometry as WKB rather than as a
    /// [`GeometryTrait`]. This is the counterpart of [`Self::insert_wkb`].
    ///
    /// The bytes are wrapped in a GPB header and stored as they arrive. A
    /// geometry this crate cannot represent as a `geo-types` value, especially
    /// a curve, therefore survives an update the way it survives an insert.
    /// This also suits moving geometry between files: there is no decode, no
    /// re-encode, and nothing lost in between.
    ///
    /// Returns whether a row matched.
    ///
    /// # Errors
    ///
    /// - [`Error::NoGeometryColumn`] if the layer has no geometry column (use
    ///   [`Self::update_row`]).
    /// - [`Error::ZmViolation`] if the geometry's `z`/`m` presence breaks the
    ///   column's constraint.
    /// - [`Error::ValueCountMismatch`] if `values` has the wrong length.
    /// - [`Error::ColumnTypeViolation`] if a column's declared type does not
    ///   accept its value.
    /// - [`Error::Core`] if the bytes are not WKB this crate can read far
    ///   enough to header.
    pub fn update_wkb(&mut self, fid: i64, wkb: &[u8], values: &[CellRef<'_>]) -> Result<bool> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let geom = self
            .geometry
            .as_ref()
            .ok_or_else(|| Error::NoGeometryColumn {
                table_name: self.table_name.clone(),
            })?;
        let encoded = encode_gpb_from_wkb(wkb, geom.srs_id).map_err(|e| Error::Core(e.into()))?;
        let has_z = matches!(encoded.dimensions, Dimensions::Xyz | Dimensions::Xyzm);
        let has_m = matches!(encoded.dimensions, Dimensions::Xym | Dimensions::Xyzm);
        self.check_zm("z", geom.z, has_z, &geom.name)?;
        self.check_zm("m", geom.m, has_m, &geom.name)?;

        let matched = self.exec_update(
            true,
            params_from_iter(values.iter().copied().map(value_ref_to_bind).chain([
                ToSqlOutput::Owned(SqlValue::Blob(encoded.blob)),
                ToSqlOutput::Borrowed(ValueRef::Integer(fid)),
            ])),
        )?;
        if matched {
            // As everywhere else, the fold only grows: an update that shrinks a
            // geometry leaves the recorded box an over-estimate, which the spec
            // permits and which shrinking would need a rescan to correct.
            if let Some(envelope) = encoded.xy_envelope {
                self.bbox.add(envelope);
                self.bbox_dirty = true;
            }
            // Only when a row matched: an update that changed nothing put no
            // new type in the table.
            self.geometry_types.extend(encoded.extension_types);
            self.dirty = true;
        }
        Ok(matched)
    }

    /// Updates the feature `fid`'s non-geometry values, leaving the geometry
    /// untouched. Returns whether a row matched.
    ///
    /// # Errors
    ///
    /// - [`Error::ValueCountMismatch`] if `values` has the wrong length.
    /// - [`Error::ColumnTypeViolation`] if a column's declared type does not
    ///   accept its value.
    pub fn update_row(&mut self, fid: i64, values: &[CellRef<'_>]) -> Result<bool> {
        self.check_value_count(values.len())?;
        self.check_constraints(values)?;
        let matched =
            self.exec_update(
                false,
                params_from_iter(values.iter().copied().map(value_ref_to_bind).chain(
                    std::iter::once(ToSqlOutput::Borrowed(ValueRef::Integer(fid))),
                )),
            )?;
        if matched {
            self.dirty = true;
        }
        Ok(matched)
    }

    /// Updates named value columns of the feature `fid`, leaving every other
    /// column, and the geometry, untouched. Returns whether a row matched.
    ///
    /// [`Self::update_row`] restates the whole row, so to recompute one column
    /// you have to supply the values of every other. This method takes only
    /// what changed. The statement is composed from the names given and kept
    /// until a call names a different set. A loop that recomputes the same
    /// columns for every row therefore prepares once, and then costs no
    /// allocation per row.
    ///
    /// The geometry and the primary key are not value columns. Write a geometry
    /// through [`Self::update`], which maintains the bounding-box fold. This
    /// method cannot.
    ///
    /// An empty `columns` reports whether the row exists and changes nothing.
    ///
    /// The example below drives the update from a scan of the same layer. That
    /// is sound for a plain [`crate::Layer::cursor`] writing non-indexed
    /// columns. The notes on [`FeatureWriter`] say where it stops being true.
    ///
    /// ```no_run
    /// # fn main() -> geopackage::Result<()> {
    /// # let gpkg = geopackage::GeoPackage::open("roads.gpkg")?;
    /// # let layer = gpkg.layer("roads")?;
    /// let mut cursor = layer.cursor()?;
    /// let mut writer = layer.writer()?;
    /// for feature in cursor.features()? {
    ///     let feature = feature?;
    ///     let length = feature.value("length").and_then(|v| v.as_f64()).unwrap_or(0.0);
    ///     writer.update_column(feature.fid(), "length_km", geopackage::ValueRef::Float(length / 1000.0))?;
    /// }
    /// writer.commit()?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// - [`Error::NoSuchColumn`] if a name is not one of the layer's value
    ///   columns.
    /// - [`Error::DuplicateUpdateColumn`] if a name is given twice. SQLite
    ///   accepts a repeated assignment and applies the last, which is more
    ///   likely to be a caller's mistake than an intention.
    /// - [`Error::ColumnTypeViolation`] if a column's declared type does not
    ///   accept its value.
    pub fn update_columns(&mut self, fid: i64, columns: &[(&str, CellRef<'_>)]) -> Result<bool> {
        self.check_named_constraints(columns)?;
        if !self.partial_matches(columns) {
            let sql = build_partial_update_sql(&self.shape(), columns)?;
            self.partial_stmt = self.conn.prepare_cached(&sql)?;
            self.partial_columns.clear();
            self.partial_columns
                .extend(columns.iter().map(|(name, _)| (*name).to_owned()));
        }
        let matched = self.partial_stmt.execute(params_from_iter(
            columns
                .iter()
                .map(|(_, value)| value_ref_to_bind(*value))
                .chain(std::iter::once(ToSqlOutput::Borrowed(ValueRef::Integer(
                    fid,
                )))),
        ))? > 0;
        if matched {
            self.dirty = true;
        }
        Ok(matched)
    }

    /// Like [`Self::update_columns`], for a single column.
    pub fn update_column(&mut self, fid: i64, column: &str, value: CellRef<'_>) -> Result<bool> {
        self.update_columns(fid, &[(column, value)])
    }

    /// Returns `true` if `columns` names exactly what the kept partial
    /// statement was prepared for, in the same order. Comparing the names
    /// instead of rebuilding the statement text keeps a repeated shape free.
    fn partial_matches(&self, columns: &[(&str, CellRef<'_>)]) -> bool {
        self.partial_columns.len() == columns.len()
            && self
                .partial_columns
                .iter()
                .zip(columns)
                .all(|(held, (name, _))| held.as_str() == *name)
    }

    /// The layer's shape, for composing a statement whose text is not fixed
    /// when the writer is built.
    fn shape(&self) -> Shape<'_> {
        Shape {
            table_name: &self.table_name,
            quoted_table: &self.quoted_table,
            pk_expr: &self.pk_expr,
            value_columns: &self.value_columns,
            geometry: self.geometry.as_ref(),
        }
    }

    /// Deletes the feature `fid`. Returns whether a row matched.
    ///
    /// The bounding box is not shrunk. That would need a rescan, and an
    /// over-estimate is spec-legal.
    pub fn delete(&mut self, fid: i64) -> Result<bool> {
        let matched = self.delete_stmt.execute([fid])? > 0;
        if matched {
            self.dirty = true;
        }
        Ok(matched)
    }

    /// Flushes `gpkg_contents` (`last_change`, and the bounding box when a
    /// geometry was written) and commits the transaction.
    ///
    /// # When the transaction was the caller's
    ///
    /// A writer opened while a transaction was already open on the connection
    /// joined that transaction rather than nesting inside it, because SQLite
    /// does not nest. This call then does everything above except the commit.
    /// The `gpkg_contents` flush is staged like every other statement, and
    /// success means the work is in the caller's transaction, not that it is
    /// durable. The caller issues the commit, or the rollback.
    ///
    /// Dropping such a writer without calling this therefore does not roll
    /// anything back. An error part-way through a sequence of writes leaves
    /// what preceded it staged, for the caller to discard.
    #[hotpath::measure(label = "FeatureWriter::commit")]
    pub fn commit(self) -> Result<()> {
        self.flush()?.commit()?;
        Ok(())
    }

    /// Returns the connection underlying this writer's transaction, so a
    /// caller can run additional statements inside the same transaction.
    ///
    /// The borrow is for `'conn`, not for the writer, because the connection
    /// outlives the writer and the bulk path needs it after [`Self::flush`]
    /// has consumed the writer.
    pub(crate) fn connection(&self) -> &'conn Connection {
        self.conn
    }

    /// Flushes the `gpkg_contents` metadata and returns the still-open
    /// transaction, leaving it to the caller to commit.
    ///
    /// The bulk `write_all` path uses this to keep the row inserts and the
    /// index rebuild in one transaction. Dropping the returned transaction
    /// without committing rolls the whole write back, exactly as dropping the
    /// writer would have, unless the transaction is the caller's.
    ///
    /// The two updates are issued against the connection, not the returned
    /// value. It is the same connection, and an inherited transaction has no
    /// handle of its own to issue them through.
    pub(crate) fn flush(self) -> Result<WriteTransaction<'conn>> {
        let Self {
            tx,
            conn,
            table_name,
            geometry,
            bbox,
            dirty,
            bbox_dirty,
            bbox_covers_layer,
            geometry_types,
            ..
        } = self;
        // Annex F.1 Requirement 67, for the types that were written rather than
        // the one the column declares. `create_layer` registers the declared
        // type, so what is new here is a container's members: a MULTICURVE
        // layer holding CIRCULARSTRINGs needs a row for those too, which is
        // what GDAL writes and what a reader checks the file against.
        if let Some(geom) = geometry.as_ref() {
            for ty in geometry_types.iter() {
                extensions::register_if_absent(
                    conn,
                    Some(&table_name),
                    Some(&geom.name),
                    &Extension::GeometryType(ty).name(),
                    GEOM_TYPE_EXTENSION_DEFINITION,
                    "read-write",
                )?;
            }
        }
        if dirty {
            conn.execute(
                "UPDATE gpkg_contents \
                 SET last_change = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                 WHERE table_name = ?1",
                [&table_name],
            )?;
        }
        if bbox_dirty
            && bbox_covers_layer
            && let Some([min_x, max_x, min_y, max_y]) = bbox.bounds()
        {
            conn.execute(
                "UPDATE gpkg_contents \
                 SET min_x = ?1, min_y = ?2, max_x = ?3, max_y = ?4 \
                 WHERE table_name = ?5",
                rusqlite::params![min_x, min_y, max_x, max_y, table_name],
            )?;
        }
        Ok(tx)
    }

    /// Validates the geometry's `z`/`m` against the column and encodes it to a
    /// GPB blob, returning the blob and its XY envelope (for the bbox fold).
    fn encode_geometry<G: GeometryTrait<T = f64>>(
        &self,
        geometry: &G,
    ) -> Result<(Vec<u8>, Option<[f64; 4]>)> {
        let geom = self
            .geometry
            .as_ref()
            .ok_or_else(|| Error::NoGeometryColumn {
                table_name: self.table_name.clone(),
            })?;
        let dim = geometry.dim();
        let has_z = matches!(dim, Dimensions::Xyz | Dimensions::Xyzm);
        let has_m = matches!(dim, Dimensions::Xym | Dimensions::Xyzm);
        self.check_zm("z", geom.z, has_z, &geom.name)?;
        self.check_zm("m", geom.m, has_m, &geom.name)?;
        encode_gpb(geometry, geom.srs_id).map_err(|e| Error::Core(e.into()))
    }

    /// Enforces a `z`/`m` presence constraint for a written geometry.
    fn check_zm(
        &self,
        dimension: &'static str,
        constraint: ZmFlag,
        present: bool,
        column: &str,
    ) -> Result<()> {
        let ok = match constraint {
            ZmFlag::Prohibited => !present,
            ZmFlag::Mandatory => present,
            ZmFlag::Optional => true,
            // `ZmFlag` is `#[non_exhaustive]`; a future constraint we do not
            // understand should not block a write.
            _ => true,
        };
        if ok {
            return Ok(());
        }
        Err(Error::ZmViolation {
            table_name: self.table_name.clone(),
            column: column.to_owned(),
            dimension,
            constraint,
            verb: if present { "has" } else { "lacks" },
        })
    }

    /// Rejects a value list whose length does not match the layer's value
    /// columns.
    fn check_value_count(&self, found: usize) -> Result<()> {
        if found == self.value_columns.len() {
            return Ok(());
        }
        let _ = found;
        Err(Error::ValueCountMismatch {
            table_name: self.table_name.clone(),
            expected: self.value_columns.len(),
            found,
        })
    }

    /// Checks a whole row's values, in value-column order, against the
    /// columns' declared types and the layer's `gpkg_schema` constraints.
    ///
    /// The constraints cost one branch for a file that did not ask for
    /// enforcement, or a layer no constraint covers.
    fn check_constraints<V: AsCheckable>(&mut self, values: &[V]) -> Result<()> {
        for (index, value) in values.iter().enumerate() {
            self.check_column_type(index, value)?;
        }
        if self.constraints.is_empty() {
            return Ok(());
        }
        for (index, value) in values.iter().enumerate() {
            if !self.constraints.satisfied(index, value.as_checkable())? {
                return Err(self.violation(index, value.as_checkable()));
            }
        }
        Ok(())
    }

    /// Like [`Self::check_constraints`], for a partial update naming its
    /// columns.
    fn check_named_constraints(&mut self, columns: &[(&str, CellRef<'_>)]) -> Result<()> {
        for (name, value) in columns {
            if let Some(index) = self.value_columns.iter().position(|c| c.name == *name) {
                self.check_column_type(index, value)?;
            }
        }
        if self.constraints.is_empty() {
            return Ok(());
        }
        for (name, value) in columns {
            let Some(index) = self
                .value_columns
                .iter()
                .position(|column| column.name == *name)
            else {
                continue;
            };
            if !self.constraints.satisfied(index, value.as_checkable())? {
                return Err(self.violation(index, value.as_checkable()));
            }
        }
        Ok(())
    }

    /// Rejects a value that a read of the column could not return
    /// ([`is_storable`]), and a `DATETIME` that the strict form cannot store:
    /// one whose offset moves its instant outside years 0 to 9999, or whose
    /// time of day is out of range.
    fn check_column_type<V: AsCheckable>(&self, index: usize, value: &V) -> Result<()> {
        let Some(value) = value.typed() else {
            return Ok(());
        };
        if let Some(column) = self.value_columns.get(index)
            && let Some(declared) = &column.column_type
            && !is_storable(value, declared, self.conversion)
        {
            return Err(Error::ColumnTypeViolation {
                table_name: self.table_name.clone(),
                column_name: column.name.clone(),
                declared: declared.clone(),
                value: describe(value),
            });
        }
        let CellRef::DateTime(datetime) = value else {
            return Ok(());
        };
        // The conditions `DateTime::format_strict` fails on, without building
        // the text: the bind formats the value.
        datetime
            .micros_since_epoch()
            .and_then(DateTime::from_micros_since_epoch)
            .map(drop)
            .map_err(|source| Error::InvalidDateTimeValue {
                column: self
                    .value_columns
                    .get(index)
                    .map_or_else(String::new, |column| column.name.clone()),
                text: datetime.to_string(),
                source,
            })
    }

    /// Builds the error for a value the constraint at `index` rejected.
    ///
    /// This is off the hot path, so it re-reads what it needs instead of
    /// having it threaded through the check.
    fn violation(&self, index: usize, value: Checkable<'_>) -> Error {
        let (constraint_name, constraint) = match self.constraints.at(index) {
            Some(constraint) => (constraint.name.clone(), constraint.kind.to_string()),
            None => (String::new(), String::new()),
        };
        Error::ColumnConstraintViolation {
            table_name: self.table_name.clone(),
            column_name: self
                .value_columns
                .get(index)
                .map_or_else(String::new, |column| column.name.clone()),
            constraint_name,
            constraint,
            value: match value {
                Checkable::Null => "NULL".to_owned(),
                Checkable::Integer(number) => number.to_string(),
                Checkable::Real(number) => number.to_string(),
                Checkable::Text(text) => format!("{text:?}"),
                Checkable::Unchecked => "(unchecked)".to_owned(),
            },
        }
    }

    /// Returns the prepared `INSERT` for this combination of explicit id and
    /// geometry.
    ///
    /// The statement is selected by matching rather than by indexing, so the
    /// four cases are exhaustive and there is no missing slot to invent an
    /// answer for.
    fn insert_stmt(&mut self, with_fid: bool, with_geometry: bool) -> &mut CachedStatement<'conn> {
        let [plain, fid_only, geom_only, both] = &mut self.insert_stmts;
        match (with_fid, with_geometry) {
            (false, false) => plain,
            (true, false) => fid_only,
            (false, true) => geom_only,
            (true, true) => both,
        }
    }

    /// Returns the prepared `UPDATE`, with or without the geometry
    /// assignment.
    fn update_stmt(&mut self, with_geometry: bool) -> &mut CachedStatement<'conn> {
        let [plain, with_geom] = &mut self.update_stmts;
        if with_geometry { with_geom } else { plain }
    }

    /// Runs one insert.
    ///
    /// Takes the bindings as [`Params`] rather than a slice, so callers can
    /// pass a chained iterator of borrowed bindings. A row is then written
    /// without first collecting its bindings into a vector, and without copying
    /// the text and blob cells out of the caller's values.
    fn exec_insert<P: Params>(
        &mut self,
        with_fid: bool,
        with_geometry: bool,
        binds: P,
        fid: Option<i64>,
    ) -> Result<i64> {
        self.insert_stmt(with_fid, with_geometry).execute(binds)?;
        Ok(fid.unwrap_or_else(|| self.conn.last_insert_rowid()))
    }

    fn exec_update<P: Params>(&mut self, with_geometry: bool, binds: P) -> Result<bool> {
        Ok(self.update_stmt(with_geometry).execute(binds)? > 0)
    }
}

/// The geometry column a [`FeatureWriter`] targets.
#[derive(Debug)]
struct GeomTarget {
    name: String,
    quoted_name: String,
    srs_id: i32,
    z: ZmFlag,
    m: ZmFlag,
}

/// A running union of written XY envelopes, seeded from the existing
/// `gpkg_contents` bounding box. Bounds are stored as
/// `[min_x, max_x, min_y, max_y]` (the shape
/// [`encode_gpb`](geopackage_core::geometry::encode_gpb) returns).
#[derive(Debug, Clone, Copy)]
struct BboxFold {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    seen: bool,
}

impl BboxFold {
    fn new() -> Self {
        Self {
            min_x: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            min_y: f64::INFINITY,
            max_y: f64::NEG_INFINITY,
            seen: false,
        }
    }

    fn seed(&mut self, existing: Option<[f64; 4]>) {
        if let Some([min_x, max_x, min_y, max_y]) = existing {
            self.min_x = min_x;
            self.max_x = max_x;
            self.min_y = min_y;
            self.max_y = max_y;
            self.seen = true;
        }
    }

    fn add(&mut self, [min_x, max_x, min_y, max_y]: [f64; 4]) {
        self.min_x = self.min_x.min(min_x);
        self.max_x = self.max_x.max(max_x);
        self.min_y = self.min_y.min(min_y);
        self.max_y = self.max_y.max(max_y);
        self.seen = true;
    }

    fn bounds(&self) -> Option<[f64; 4]> {
        self.seen
            .then_some([self.min_x, self.max_x, self.min_y, self.max_y])
    }
}

/// The pieces of a layer's shape that its statement text is composed from,
/// borrowed while [`crate::Layer::writer`] builds them and before they move
/// into the writer.
struct Shape<'s> {
    table_name: &'s str,
    quoted_table: &'s str,
    pk_expr: &'s str,
    value_columns: &'s [ValueColumn],
    geometry: Option<&'s GeomTarget>,
}

/// One value column of the layer being written: its name as declared, the
/// same name quoted for use in a statement, and its type.
pub(crate) struct ValueColumn {
    pub(crate) name: String,
    pub(crate) quoted: String,
    /// The declared type, or `None` if it is outside the spec vocabulary, in
    /// which case the column accepts every value.
    column_type: Option<ColumnType>,
}

/// Composes one of the four `INSERT` statements. Called once per writer.
fn build_insert_sql(shape: &Shape<'_>, with_fid: bool, with_geometry: bool) -> String {
    let mut columns: Vec<&str> = Vec::with_capacity(shape.value_columns.len() + 2);
    if with_fid {
        columns.push(shape.pk_expr);
    }
    for column in shape.value_columns {
        columns.push(&column.quoted);
    }
    if with_geometry && let Some(geom) = shape.geometry {
        columns.push(&geom.quoted_name);
    }
    if columns.is_empty() {
        return format!("INSERT INTO {} DEFAULT VALUES", shape.quoted_table);
    }
    let placeholders = (1..=columns.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {} ({}) VALUES ({placeholders})",
        shape.quoted_table,
        columns.join(", ")
    )
}

/// Composes one of the two `UPDATE ... WHERE <pk> = ?` statements. Called
/// once per writer.
fn build_update_sql(shape: &Shape<'_>, with_geometry: bool) -> String {
    let mut assignments: Vec<String> = Vec::with_capacity(shape.value_columns.len() + 1);
    let mut index = 1;
    for column in shape.value_columns {
        assignments.push(format!("{} = ?{index}", column.quoted));
        index += 1;
    }
    if with_geometry && let Some(geom) = shape.geometry {
        assignments.push(format!("{} = ?{index}", geom.quoted_name));
        index += 1;
    }
    if assignments.is_empty() {
        // Nothing to change (an attribute table with only a primary key): a
        // self-assignment keeps the statement valid and rows-affected
        // meaningful.
        assignments.push(format!("{pk} = {pk}", pk = shape.pk_expr));
    }
    format!(
        "UPDATE {} SET {} WHERE {} = ?{index}",
        shape.quoted_table,
        assignments.join(", "),
        shape.pk_expr
    )
}

/// Composes the `UPDATE` for a named subset of the value columns, assigning
/// them in the order given. Called only when [`FeatureWriter::update_columns`]
/// is called with a set of columns other than the one it last prepared.
fn build_partial_update_sql(shape: &Shape<'_>, columns: &[(&str, CellRef<'_>)]) -> Result<String> {
    let mut assignments: Vec<String> = Vec::with_capacity(columns.len());
    for (position, (name, _)) in columns.iter().enumerate() {
        if columns
            .iter()
            .take(position)
            .any(|(earlier, _)| earlier == name)
        {
            return Err(Error::DuplicateUpdateColumn {
                table_name: shape.table_name.to_owned(),
                column_name: (*name).to_owned(),
            });
        }
        let column = shape
            .value_columns
            .iter()
            .find(|candidate| candidate.name == *name)
            .ok_or_else(|| Error::NoSuchColumn {
                table_name: shape.table_name.to_owned(),
                column_name: (*name).to_owned(),
            })?;
        assignments.push(format!("{} = ?{}", column.quoted, position + 1));
    }
    // Before the self-assignment below, which takes no placeholder of its own.
    let fid_placeholder = assignments.len() + 1;
    if assignments.is_empty() {
        // As the whole-row form: nothing to change, but the statement stays
        // valid and rows-affected keeps its meaning.
        assignments.push(format!("{pk} = {pk}", pk = shape.pk_expr));
    }
    Ok(format!(
        "UPDATE {} SET {} WHERE {} = ?{fid_placeholder}",
        shape.quoted_table,
        assignments.join(", "),
        shape.pk_expr
    ))
}

/// Re-borrows a prepared binding so it can be chained with owned ones.
///
/// The columnar path hands over a slice of bindings it still owns. Cloning them
/// to build the statement's parameter list would copy every owned cell, which
/// is the copy those bindings exist to avoid. An owned binding is therefore
/// re-borrowed rather than duplicated.
pub(super) fn borrow_bind<'a>(bind: &'a ToSqlOutput<'_>) -> ToSqlOutput<'a> {
    match bind {
        ToSqlOutput::Borrowed(value) => ToSqlOutput::Borrowed(*value),
        ToSqlOutput::Owned(value) => ToSqlOutput::Borrowed(ValueRef::from(value)),
        // `ToSqlOutput` is non-exhaustive; nothing this crate builds reaches
        // here, and the remaining variants are all cheap to copy.
        other => other.clone(),
    }
}
