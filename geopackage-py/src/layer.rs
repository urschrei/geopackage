//! The `Layer` class: a feature layer or attribute table, by name.

use geopackage::core::gpb;
use geopackage::{
    BoundingBox, ConversionOptions, GeoPackage, GeometryColumn, Layer, NewFeature,
    SpatialIndexStatus, Value, ValueRef,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyIterator, PyTuple};

use crate::PyGpkgResult;
use crate::convert::{py_to_value, py_to_values};
use crate::ewkb::{IsoWkb, to_iso};
use crate::features::{LayerQuery, PyFeatureIterator};
use crate::gpkg::{
    PyExtension, PyGeoPackage, conversion_options, epsg_code, lookup_error, zm_name,
};
use crate::transaction::in_transaction;

/// A value column: every column except the primary key and the geometry.
#[pyclass(name = "Field", module = "pygpkg", frozen, get_all)]
#[derive(Clone)]
pub struct PyField {
    /// The column name.
    pub(crate) name: String,
    /// The declared type, as the table's DDL spells it, such as ``"TEXT"``
    /// or ``"DOUBLE"``.
    pub(crate) declared_type: String,
    /// The GeoPackage type it parses to, upper case, or ``None`` for a type
    /// outside the spec's vocabulary.
    pub(crate) column_type: Option<String>,
    /// Whether the column is declared ``NOT NULL``.
    pub(crate) not_null: bool,
    /// The SQL text of the column's ``DEFAULT``, or ``None``.
    pub(crate) default_value: Option<String>,
}

#[pymethods]
impl PyField {
    fn __repr__(&self) -> String {
        format!("Field({:?}, {:?})", self.name, self.declared_type)
    }
}

/// A row of ``gpkg_geometry_columns``.
#[pyclass(name = "GeometryColumn", module = "pygpkg", frozen, get_all)]
#[derive(Clone)]
pub struct PyGeometryColumn {
    /// The geometry column's name.
    pub(crate) column_name: String,
    /// Upper case, such as ``"MULTIPOLYGON"``.
    pub(crate) geometry_type: String,
    /// The ``srs_id`` of the geometries, for `GeoPackage.srs`.
    pub(crate) srs_id: i32,
    /// Whether geometries have Z values: ``"prohibited"``, ``"mandatory"`` or
    /// ``"optional"``.
    pub(crate) z: String,
    /// As :attr:`z`, for M values.
    pub(crate) m: String,
}

#[pymethods]
impl PyGeometryColumn {
    fn __repr__(&self) -> String {
        format!(
            "GeometryColumn({:?}, {}, srs_id={})",
            self.column_name, self.geometry_type, self.srs_id
        )
    }
}

/// A feature layer or attribute table of a `GeoPackage`.
///
/// The schema is read once, when the object is made; a column added to the
/// table afterwards is not seen until the layer is looked up again.
#[pyclass(name = "Layer", module = "pygpkg", frozen)]
pub struct PyLayer {
    pub(crate) gpkg: Py<PyGeoPackage>,
    name: String,
    kind: LayerKind,
    fields: Vec<PyField>,
    pub(crate) geometry: Option<GeometryColumn>,
    primary_key: Option<String>,
}

/// The kind of table that a `Layer` names.
#[derive(Clone, Copy)]
pub(crate) enum LayerKind {
    Features,
    Attributes,
}

impl LayerKind {
    /// Opens the Rust handle for the table `name` of `gpkg`, converting values
    /// by `conversion`.
    pub(crate) fn open<'g>(
        self,
        gpkg: &'g GeoPackage,
        name: &str,
        conversion: ConversionOptions,
    ) -> geopackage::Result<Layer<'g>> {
        let layer = match self {
            Self::Features => gpkg.layer(name)?,
            Self::Attributes => gpkg.attributes(name)?,
        };
        Ok(layer.with_conversion_options(conversion))
    }
}

impl PyLayer {
    pub(crate) fn resolve(
        gpkg: &Bound<'_, PyGeoPackage>,
        name: &str,
        kind: LayerKind,
    ) -> PyGpkgResult<Self> {
        let conversion = conversion_options();
        let (fields, geometry, primary_key) = gpkg
            .get()
            .with(gpkg.py(), |g| {
                let layer = kind.open(g, name, conversion)?;
                let geometry = layer.geometry_column().cloned();
                let pk = layer.primary_key_column().map(str::to_owned);
                let fields = layer
                    .schema()
                    .columns
                    .iter()
                    .filter(|c| Some(&c.name) != geometry.as_ref().map(|g| &g.column_name))
                    .filter(|c| Some(c.name.as_str()) != pk.as_deref())
                    .map(|c| PyField {
                        name: c.name.clone(),
                        declared_type: c.declared_type.clone(),
                        column_type: c.column_type.as_ref().map(|t| t.ddl_name()),
                        not_null: c.not_null,
                        default_value: c.default_value.clone(),
                    })
                    .collect();
                Ok((fields, geometry, pk))
            })
            .or_else(|error| {
                // `with` has already turned the error into a Python one; look
                // the layer up again only to choose the exception type.
                let missing = gpkg
                    .get()
                    .with(gpkg.py(), |g| Ok(kind.open(g, name, conversion).err()))?;
                match missing {
                    Some(e) => Err(lookup_error("layer", name, e)),
                    None => Err(error),
                }
            })?;
        Ok(Self {
            gpkg: gpkg.clone().unbind(),
            name: name.to_owned(),
            kind,
            fields,
            geometry,
            primary_key,
        })
    }

    /// Runs `f` on the Rust handle, with the GIL released.
    pub(crate) fn with<R: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(Layer<'_>) -> geopackage::Result<R> + Send,
    ) -> PyGpkgResult<R> {
        self.with_gpkg(py, |_gpkg, layer| f(layer))
    }

    /// As [`Self::with`], for a closure that also uses the `GeoPackage`.
    pub(crate) fn with_gpkg<R: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&GeoPackage, Layer<'_>) -> geopackage::Result<R> + Send,
    ) -> PyGpkgResult<R> {
        let (name, kind) = (self.name.as_str(), self.kind);
        let conversion = conversion_options();
        self.gpkg
            .get()
            .with(py, |g| f(g, kind.open(g, name, conversion)?))
    }
}

/// A bounding box as Python gives it: ``(min_x, min_y, max_x, max_y)``.
pub(crate) type BboxTuple = (f64, f64, f64, f64);

impl PyLayer {
    fn srids(&self, py: Python<'_>) -> PyGpkgResult<Srids> {
        let srs_id = self.geometry.as_ref().map_or(0, |g| g.srs_id);
        let srs = self.gpkg.get().with(py, |g| g.srs(srs_id))?;
        Ok(Srids {
            srs_id,
            epsg: srs.as_ref().and_then(epsg_code),
        })
    }

    /// Writes up to `limit` of `rows` in one transaction. Returns their feature
    /// ids, and whether `rows` has ended.
    fn insert_transaction(
        &self,
        py: Python<'_>,
        rows: &Py<PyIterator>,
        srids: &Srids,
        limit: usize,
    ) -> PyGpkgResult<(Vec<i64>, bool)> {
        self.with_gpkg(py, |g, layer| {
            // The layer's own transaction becomes part of this one.
            in_transaction(g, || {
                let mut source = RowSource::new(rows, srids, limit);
                let fids = layer.write_all_wkb(source.by_ref(), 0)?;
                Ok(match source.error {
                    Some(error) => Err(error),
                    None => Ok((fids, source.exhausted)),
                })
            })
        })?
    }

    /// Checks the arguments that `features` and `read_arrow` share, and
    /// collects them for the reader thread.
    pub(crate) fn query(
        &self,
        bbox: Option<BboxTuple>,
        where_clause: Option<String>,
        params: Option<Bound<'_, PyAny>>,
        columns: Option<Vec<String>>,
        geometry: bool,
    ) -> PyGpkgResult<LayerQuery> {
        if bbox.is_some() && self.geometry.is_none() {
            return Err(PyValueError::new_err(format!(
                "{} has no geometry column to filter by",
                self.name
            )));
        }
        if let Some(missing) = columns
            .iter()
            .flatten()
            .find(|name| !self.fields.iter().any(|f| &f.name == *name))
        {
            return Err(crate::gpkg::no_such("column", missing));
        }
        Ok(LayerQuery {
            path: self.gpkg.get().path().clone(),
            table: self.name.clone(),
            kind: self.kind,
            bbox: bbox.map(|(a, b, c, d)| BoundingBox::new(a, b, c, d)),
            where_clause,
            params: params
                .map(|p| py_to_values(&p))
                .transpose()?
                .unwrap_or_default(),
            columns,
            geometry: geometry && self.geometry.is_some(),
            geometry_column: self.geometry.as_ref().map(|g| g.column_name.clone()),
            conversion: conversion_options(),
        })
    }
}

/// The SRIDs that extended WKB can have in a layer: 0, which is none, the
/// layer's `srs_id`, and the EPSG code of its SRS.
struct Srids {
    srs_id: i32,
    epsg: Option<i32>,
}

impl Srids {
    /// Converts a geometry to ISO WKB. Fails for an SRID that is not the
    /// layer's.
    fn iso_wkb(&self, wkb: Vec<u8>) -> PyGpkgResult<Vec<u8>> {
        let IsoWkb { wkb, srid } = to_iso(wkb);
        let Some(srid) = srid else {
            return Ok(wkb);
        };
        let is = |id: i32| i64::from(srid) == i64::from(id);
        if is(0) || is(self.srs_id) || self.epsg.is_some_and(is) {
            Ok(wkb)
        } else {
            Err(PyValueError::new_err(format!(
                "the geometry's SRID is {srid}, and the layer's srs_id is {}",
                self.srs_id
            )))
        }
    }
}

fn new_row(row: &Bound<'_, PyAny>, srids: &Srids) -> PyGpkgResult<NewFeature<Vec<u8>>> {
    let tuple = row
        .cast::<PyTuple>()
        .map_err(|_not_tuple| PyValueError::new_err("a row is a (fid, wkb, values) tuple"))?;
    if tuple.len() != 3 {
        return Err(PyValueError::new_err("a row is a (fid, wkb, values) tuple"));
    }
    let wkb: Option<Vec<u8>> = tuple.get_item(1)?.extract()?;
    Ok(NewFeature {
        fid: tuple.get_item(0)?.extract()?,
        geometry: wkb.map(|wkb| srids.iso_wkb(wkb)).transpose()?,
        values: py_to_values(&tuple.get_item(2)?)?,
    })
}

/// Rows that `insert` takes from Python each time it takes the GIL.
const ROWS_PER_PULL: usize = 1_000;

/// The rows of a Python iterator, for a write that runs without the GIL.
///
/// Iteration ends at the limit, at the end of the Python iterator, or at an
/// error, which the caller must look for in `error`.
struct RowSource<'a> {
    rows: &'a Py<PyIterator>,
    srids: &'a Srids,
    pulled: std::vec::IntoIter<NewFeature<Vec<u8>>>,
    /// How many rows can still be pulled.
    remaining: usize,
    /// Whether the Python iterator has ended.
    exhausted: bool,
    error: Option<PyErr>,
}

impl<'a> RowSource<'a> {
    fn new(rows: &'a Py<PyIterator>, srids: &'a Srids, limit: usize) -> Self {
        Self {
            rows,
            srids,
            pulled: Vec::new().into_iter(),
            remaining: limit,
            exhausted: false,
            error: None,
        }
    }

    fn pull(&mut self) {
        let count = self.remaining.min(ROWS_PER_PULL);
        let mut pulled = Vec::with_capacity(count);
        Python::attach(|py| {
            let mut rows = self.rows.bind(py).clone();
            while pulled.len() < count {
                match rows.next().map(|row| new_row(&row?, self.srids)) {
                    Some(Ok(row)) => pulled.push(row),
                    Some(Err(error)) => {
                        self.error = Some(error);
                        return;
                    }
                    None => {
                        self.exhausted = true;
                        return;
                    }
                }
            }
        });
        self.remaining -= pulled.len();
        self.pulled = pulled.into_iter();
    }
}

impl Iterator for RowSource<'_> {
    type Item = NewFeature<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(row) = self.pulled.next() {
            return Some(row);
        }
        if self.remaining == 0 || self.exhausted || self.error.is_some() {
            return None;
        }
        self.pull();
        self.pulled.next()
    }
}

/// Returns the word that `Layer.spatial_index_status` documents for a status.
/// `SpatialIndexStatus::as_str` gives a phrase for display ("legacy trigger
/// set"), which callers that compare the result do not expect.
fn status_name(status: SpatialIndexStatus) -> &'static str {
    match status {
        SpatialIndexStatus::Absent => "absent",
        SpatialIndexStatus::Current => "current",
        SpatialIndexStatus::Legacy => "legacy",
        SpatialIndexStatus::Stale => "stale",
        // `SpatialIndexStatus` is `#[non_exhaustive]`. A status that this
        // version does not know gets the crate's phrase, so that a caller
        // reports it and does not act on it.
        other => other.as_str(),
    }
}

#[pymethods]
impl PyLayer {
    fn __repr__(&self) -> String {
        format!("Layer({:?})", self.name)
    }

    /// The table name.
    #[getter]
    fn name(&self) -> &str {
        &self.name
    }

    /// ``"features"`` or ``"attributes"``.
    #[getter]
    fn kind(&self) -> &'static str {
        if self.geometry.is_some() {
            "features"
        } else {
            "attributes"
        }
    }

    /// The value columns, in table order. Rows read from and written to the
    /// layer have their values in this order.
    #[getter]
    fn fields(&self) -> Vec<PyField> {
        self.fields.clone()
    }

    /// The names of :attr:`fields`.
    #[getter]
    fn field_names(&self) -> Vec<String> {
        self.fields.iter().map(|f| f.name.clone()).collect()
    }

    /// The integer primary key column, or ``None`` for a table that uses
    /// SQLite's ``rowid``.
    #[getter]
    fn primary_key(&self) -> Option<&str> {
        self.primary_key.as_deref()
    }

    /// The geometry column, or ``None`` for an attribute table.
    #[getter]
    fn geometry_column(&self) -> Option<PyGeometryColumn> {
        self.geometry.as_ref().map(|g| PyGeometryColumn {
            column_name: g.column_name.clone(),
            geometry_type: g.geometry_type.as_str().to_owned(),
            srs_id: g.srs_id,
            z: zm_name(g.z).to_owned(),
            m: zm_name(g.m).to_owned(),
        })
    }

    /// Returns the number of rows.
    fn count(&self, py: Python<'_>) -> PyGpkgResult<u64> {
        self.with(py, |l| l.count())
    }

    /// Returns the extent recorded in ``gpkg_contents``, as ``(min_x, min_y,
    /// max_x, max_y)``, or ``None``.
    fn extent(&self, py: Python<'_>) -> PyGpkgResult<Option<(f64, f64, f64, f64)>> {
        Ok(self
            .with(py, |l| l.extent())?
            .map(|b| (b.min_x, b.min_y, b.max_x, b.max_y)))
    }

    /// Measures the extent from the geometries, records it, and returns it.
    fn recompute_extent(&self, py: Python<'_>) -> PyGpkgResult<Option<(f64, f64, f64, f64)>> {
        Ok(self
            .with(py, |l| l.recompute_extent())?
            .map(|b| (b.min_x, b.min_y, b.max_x, b.max_y)))
    }

    /// Returns the state of the spatial index: ``"current"``, ``"legacy"``
    /// (pre-1.4 or mixed triggers), ``"stale"`` (the virtual table or a
    /// trigger is missing) or ``"absent"``.
    fn spatial_index_status(&self, py: Python<'_>) -> PyGpkgResult<String> {
        self.with(
            py,
            |l| Ok(status_name(l.spatial_index_status()?).to_owned()),
        )
    }

    /// Returns ``True`` if bounding-box reads use an RTree.
    fn has_spatial_index(&self, py: Python<'_>) -> PyGpkgResult<bool> {
        self.with(py, |l| l.has_spatial_index())
    }

    /// Builds an RTree index and the GeoPackage 1.4 triggers on a layer that
    /// has none.
    fn create_spatial_index(&self, py: Python<'_>) -> PyGpkgResult<()> {
        self.with(py, |l| l.create_spatial_index())
    }

    /// Replaces a legacy or stale index with a current one.
    fn repair_spatial_index(&self, py: Python<'_>) -> PyGpkgResult<()> {
        self.with(py, |l| l.repair_spatial_index())
    }

    /// Repopulates the index from the table.
    fn rebuild_spatial_index(&self, py: Python<'_>) -> PyGpkgResult<()> {
        self.with(py, |l| l.rebuild_spatial_index())
    }

    /// Rewrites each geometry whose WKB gives Z or M by a high-bit flag in a
    /// type code with ISO type codes. Returns how many it rewrote.
    fn repair_wkb_type_codes(&self, py: Python<'_>) -> PyGpkgResult<usize> {
        self.with(py, |l| l.repair_wkb_type_codes())
    }

    /// Rewrites ``DATETIME`` text that only the lenient parser reads in the
    /// GeoPackage form, when nothing is lost. Returns how many values it
    /// rewrote.
    fn repair_datetimes(&self, py: Python<'_>) -> PyGpkgResult<usize> {
        self.with(py, |l| l.repair_datetimes())
    }

    /// Drops the index, its triggers and its extension row.
    fn drop_spatial_index(&self, py: Python<'_>) -> PyGpkgResult<()> {
        self.with(py, |l| l.drop_spatial_index())
    }

    /// Compares the index with the table. Returns a dictionary with the keys
    /// ``indexable``, ``entries``, ``missing``, ``extra``, ``not_covering``
    /// and ``consistent``.
    fn audit_spatial_index<'py>(&self, py: Python<'py>) -> PyGpkgResult<Bound<'py, PyDict>> {
        let audit = self.with(py, |l| l.audit_spatial_index())?;
        let dict = PyDict::new(py);
        dict.set_item("indexable", audit.indexable)?;
        dict.set_item("entries", audit.entries)?;
        dict.set_item("missing", audit.missing)?;
        dict.set_item("extra", audit.extra)?;
        dict.set_item("not_covering", audit.not_covering)?;
        dict.set_item("consistent", audit.is_consistent())?;
        Ok(dict)
    }

    /// Returns the ``gpkg_extensions`` rows that name this table.
    fn extensions(&self, py: Python<'_>) -> PyGpkgResult<Vec<PyExtension>> {
        let rows = self.with(py, |l| l.extensions())?;
        Ok(rows.iter().map(PyExtension::from_row).collect())
    }

    /// Streams the layer's rows as ``(fid, wkb, values)`` tuples.
    ///
    /// `wkb` is ISO WKB bytes, or ``None`` for a row with no geometry, an
    /// attribute table, or ``geometry=False``. `values` follow
    /// :attr:`fields`, narrowed to `columns` when that is given; the
    /// iterator's ``columns`` attribute names them.
    ///
    /// `bbox` is ``(min_x, min_y, max_x, max_y)`` in the layer's SRS and uses
    /// the RTree when there is one. `where` is a raw SQL condition, trusted
    /// from the caller, with ``?1`` to ``?N`` bound from `params`. Both may be
    /// given together.
    ///
    /// The read runs on its own thread and connection, so it sees committed
    /// data only, and it overlaps with the caller's work on each chunk.
    #[pyo3(signature = (
        bbox = None, r#where = None, params = None, columns = None, *,
        geometry = true, chunk_size = 1000,
    ))]
    fn features(
        &self,
        bbox: Option<(f64, f64, f64, f64)>,
        r#where: Option<String>,
        params: Option<Bound<'_, PyAny>>,
        columns: Option<Vec<String>>,
        geometry: bool,
        chunk_size: usize,
    ) -> PyGpkgResult<PyFeatureIterator> {
        let query = self.query(bbox, r#where, params, columns, geometry)?;
        let selected = self
            .fields
            .iter()
            .filter(|f| query.columns.as_ref().is_none_or(|c| c.contains(&f.name)))
            .map(|f| f.name.clone())
            .collect();
        PyFeatureIterator::start(query, chunk_size.max(1), selected)
    }

    /// Returns the row with feature id `fid`, as a ``(fid, wkb, values)``
    /// tuple, or ``None``.
    fn get<'py>(&self, py: Python<'py>, fid: i64) -> PyGpkgResult<Option<Bound<'py, PyTuple>>> {
        let pk = self.primary_key.as_deref().unwrap_or("rowid");
        let clause = if pk == "rowid" {
            "rowid = ?1".to_owned()
        } else {
            format!("{} = ?1", crate::convert::quote_ident(pk))
        };
        let geometry = self.geometry.is_some();
        let row = self.with(py, |layer| {
            let layer = if geometry {
                layer
            } else {
                layer.without_geometry()
            };
            let mut found = layer.select(&clause, &[ValueRef::Integer(fid)])?;
            found
                .next()
                .transpose()?
                .map(|feature| {
                    let wkb = match feature.geometry_bytes() {
                        Some(blob) => {
                            let offset = gpb::body_offset(blob)
                                .map_err(|e| geopackage::Error::Core(e.into()))?;
                            Some(blob.get(offset..).unwrap_or_default().to_vec())
                        }
                        None => None,
                    };
                    let values: Vec<Value> = feature.values().map(|v| v.to_value()).collect();
                    Ok((feature.fid(), wkb, values))
                })
                .transpose()
        })?;
        row.map(|(fid, wkb, values): (i64, Option<Vec<u8>>, Vec<Value>)| {
            crate::features::row_tuple(py, fid, wkb.as_deref(), &values)
        })
        .transpose()
    }

    /// Inserts rows, each a ``(fid, wkb, values)`` tuple, and returns their
    /// feature ids.
    ///
    /// `fid` is ``None`` to let SQLite assign one. `wkb` is WKB or ``None``.
    /// Extended WKB, which Shapely and PostGIS write, is converted to ISO WKB;
    /// raises ``ValueError`` if its SRID is not the layer's. `values` follow
    /// :attr:`fields`, all of them, and can be NumPy scalars. Raises
    /// `GeoPackageError` if a field's declared type does not accept its value,
    /// such as text that is not a number in an ``INTEGER`` field.
    ///
    /// The insert is one transaction: after an error the layer is as it was.
    /// Give `batch` to commit every `batch` rows instead, and keep the batches
    /// before an error. Large inserts are slower with `batch`, because each
    /// one updates the spatial index.
    ///
    /// `rows` can be any iterable. It is read during the write, so an iterator
    /// must not call this layer or its `GeoPackage`.
    #[pyo3(signature = (rows, *, batch = None))]
    fn insert(
        &self,
        py: Python<'_>,
        rows: &Bound<'_, PyAny>,
        batch: Option<usize>,
    ) -> PyGpkgResult<Vec<i64>> {
        let srids = self.srids(py)?;
        let rows = rows.try_iter()?.unbind();
        let limit = batch.map_or(usize::MAX, |batch| batch.max(1));
        let mut fids = Vec::new();
        loop {
            let (written, exhausted) = self.insert_transaction(py, &rows, &srids, limit)?;
            fids.extend(written);
            if exhausted {
                return Ok(fids);
            }
        }
    }

    /// Sets the named columns of row `fid` from a ``{name: value}``
    /// dictionary. Returns ``False`` if there is no such row. Raises
    /// `GeoPackageError` for a value as :meth:`insert` does.
    fn update_attributes(
        &self,
        py: Python<'_>,
        fid: i64,
        values: &Bound<'_, PyDict>,
    ) -> PyGpkgResult<bool> {
        let mut updates = Vec::with_capacity(values.len());
        for (name, value) in values.iter() {
            updates.push((name.extract::<String>()?, py_to_value(&value)?));
        }
        self.with(py, |layer| {
            let refs: Vec<(&str, ValueRef<'_>)> = updates
                .iter()
                .map(|(n, v)| (n.as_str(), ValueRef::from(v)))
                .collect();
            let mut writer = layer.writer()?;
            let updated = writer.update_columns(fid, &refs)?;
            writer.commit()?;
            Ok(updated)
        })
    }

    /// Replaces the geometry of row `fid`, keeping its values. `wkb` is as for
    /// :meth:`insert`. Returns ``False`` if there is no such row.
    fn update_geometry(&self, py: Python<'_>, fid: i64, wkb: Vec<u8>) -> PyGpkgResult<bool> {
        if self.geometry.is_none() {
            return Err(PyValueError::new_err(format!(
                "{} has no geometry column",
                self.name
            )));
        }
        let wkb = self.srids(py)?.iso_wkb(wkb)?;
        let pk = self.primary_key.as_deref().unwrap_or("rowid").to_owned();
        let (name, kind) = (self.name.as_str(), self.kind);
        let conversion = conversion_options();
        self.gpkg.get().with(py, |g| {
            let layer = kind.open(g, name, conversion)?;
            let clause = format!("{} = ?1", crate::convert::quote_ident(&pk));
            let current = kind
                .open(g, name, conversion)?
                .without_geometry()
                .select(&clause, &[ValueRef::Integer(fid)])?
                .next()
                .transpose()?;
            let Some(current) = current else {
                return Ok(false);
            };
            let values: Vec<Value> = current.values().map(|v| v.to_value()).collect();
            let refs: Vec<ValueRef<'_>> = values.iter().map(ValueRef::from).collect();
            let mut writer = layer.writer()?;
            let updated = writer.update_wkb(fid, &wkb, &refs)?;
            writer.commit()?;
            Ok(updated)
        })
    }

    /// Deletes rows by feature id, in one transaction, and returns how many
    /// existed.
    fn delete(&self, py: Python<'_>, fids: Vec<i64>) -> PyGpkgResult<usize> {
        self.with(py, |layer| {
            let mut writer = layer.writer()?;
            let mut deleted = 0;
            for fid in &fids {
                if writer.delete(*fid)? {
                    deleted += 1;
                }
            }
            writer.commit()?;
            Ok(deleted)
        })
    }
}
