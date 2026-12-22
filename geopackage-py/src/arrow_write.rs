//! Arrow writes.
//!
//! The data can be any object with the Arrow PyCapsule interface. `pyo3-arrow`
//! imports it, which keeps the `unsafe` that takes over a capsule's contents
//! out of this crate.
//!
//! Batches are pulled while the connection's lock is held. A stream that runs
//! Python code, such as a generator, therefore cannot use the `GeoPackage`
//! that it is being written to: `PyGeoPackage` reports that as an error.

use std::sync::Arc;

use arrow_array::cast::AsArray;
use arrow_array::{Array, RecordBatch, RecordBatchReader};
use arrow_schema::{ArrowError, DataType, Field, Schema, SchemaRef};
use geopackage::core::types::ZmFlag;
use geopackage::{GeoPackage, GeometrySpec, Srs, TableSchemaBuilder};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3_arrow::input::AnyRecordBatch;
use serde_json::Value;

use crate::PyGpkgResult;
use crate::gpkg::{PyGeoPackage, parse_geometry_type};
use crate::layer::PyLayer;
use crate::transaction::in_transaction;

const EXTENSION_NAME: &str = "ARROW:extension:name";
const EXTENSION_METADATA: &str = "ARROW:extension:metadata";
const GEOARROW_WKB: &str = "geoarrow.wkb";

/// The CRS that a geometry field's metadata names.
#[derive(PartialEq, Eq)]
enum DataCrs {
    /// The metadata has no CRS.
    Missing,
    /// An EPSG code. OGC:CRS84 is EPSG:4326 here: they differ in axis order
    /// alone, and a GeoPackage stores x before y for both.
    Epsg(i32),
    /// A CRS without an EPSG code.
    Other,
}

/// The input to a write: its batches, and what its schema says about the
/// geometry.
struct Input {
    reader: Box<dyn RecordBatchReader + Send>,
    /// The name of the `geoarrow.wkb` field, if there is one.
    geometry: Option<String>,
    crs: DataCrs,
}

impl Input {
    fn new(data: AnyRecordBatch) -> PyGpkgResult<Self> {
        let reader = data.into_reader()?;
        let schema = reader.schema();
        let mut geometry: Option<&Field> = None;
        for field in schema.fields() {
            let Some(extension) = field.metadata().get(EXTENSION_NAME) else {
                continue;
            };
            if extension == GEOARROW_WKB {
                if let Some(first) = geometry {
                    return Err(PyValueError::new_err(format!(
                        "the data has two geometry columns, {:?} and {:?}, and a layer has one",
                        first.name(),
                        field.name()
                    )));
                }
                geometry = Some(field);
            } else if extension.starts_with("geoarrow.") {
                return Err(PyValueError::new_err(format!(
                    "column {:?} is {extension}: encode its geometries as WKB ({GEOARROW_WKB})",
                    field.name()
                )));
            }
        }
        let crs = geometry.map_or(DataCrs::Missing, crs_of);
        let geometry = geometry.map(|f| f.name().clone());
        Ok(Self {
            reader,
            geometry,
            crs,
        })
    }

    fn schema(&self) -> SchemaRef {
        self.reader.schema()
    }

    /// Gives the geometry field the name `column`, unless the data has a
    /// field of that name already.
    fn name_geometry(self, column: &str) -> Self {
        let schema = self.schema();
        let from = match &self.geometry {
            Some(name) if name != column && schema.field_with_name(column).is_err() => name.clone(),
            _ => return self,
        };
        let fields: Vec<Arc<Field>> = schema
            .fields()
            .iter()
            .map(|field| {
                if *field.name() == from {
                    Arc::new(field.as_ref().clone().with_name(column))
                } else {
                    Arc::clone(field)
                }
            })
            .collect();
        let schema = Arc::new(Schema::new_with_metadata(fields, schema.metadata().clone()));
        Self {
            reader: Box::new(Renamed {
                inner: self.reader,
                schema,
            }),
            geometry: Some(column.to_owned()),
            crs: self.crs,
        }
    }
}

/// A reader whose batches have a schema with other field names.
struct Renamed {
    inner: Box<dyn RecordBatchReader + Send>,
    schema: SchemaRef,
}

impl Iterator for Renamed {
    type Item = Result<RecordBatch, ArrowError>;

    fn next(&mut self) -> Option<Self::Item> {
        let batch = self.inner.next()?;
        Some(
            batch
                .and_then(|b| RecordBatch::try_new(Arc::clone(&self.schema), b.columns().to_vec())),
        )
    }
}

impl RecordBatchReader for Renamed {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }
}

/// The batches of a reader, with the dimensions of the geometries recorded as
/// they pass.
struct Measured<'a> {
    reader: Box<dyn RecordBatchReader + Send>,
    /// The name of the geometry column.
    geometry: &'a str,
    dimensions: &'a mut Dimensions,
}

impl Iterator for Measured<'_> {
    type Item = Result<RecordBatch, ArrowError>;

    fn next(&mut self) -> Option<Self::Item> {
        let batch = self.reader.next()?;
        if let Ok(batch) = &batch
            && let Some(column) = batch.column_by_name(self.geometry)
        {
            self.dimensions.record(column);
        }
        Some(batch)
    }
}

/// Which Z and M dimensions the written geometries have.
#[derive(Default)]
struct Dimensions {
    z: Occurrence,
    m: Occurrence,
}

impl Dimensions {
    fn record(&mut self, column: &dyn Array) {
        match column.data_type() {
            DataType::Binary => {
                for wkb in column.as_binary::<i32>().iter().flatten() {
                    self.record_wkb(wkb);
                }
            }
            DataType::LargeBinary => {
                for wkb in column.as_binary::<i64>().iter().flatten() {
                    self.record_wkb(wkb);
                }
            }
            // The write rejects any other type for a geometry.
            _ => {}
        }
    }

    /// Reads the type code of ISO WKB, whose thousands digit is 1 for Z, 2
    /// for M and 3 for both. The write itself rejects malformed WKB.
    fn record_wkb(&mut self, wkb: &[u8]) {
        let Some((&order, rest)) = wkb.split_first() else {
            return;
        };
        let Some(code) = rest.first_chunk::<4>() else {
            return;
        };
        let code = if order == 0 {
            u32::from_be_bytes(*code)
        } else {
            u32::from_le_bytes(*code)
        };
        let (has_z, has_m) = match code / 1000 {
            1 => (true, false),
            2 => (false, true),
            3 => (true, true),
            _ => (false, false),
        };
        self.z.record(has_z);
        self.m.record(has_m);
    }
}

/// Whether geometries with a dimension, and geometries without it, occur.
#[derive(Default)]
struct Occurrence {
    with: bool,
    without: bool,
}

impl Occurrence {
    fn record(&mut self, has_dimension: bool) {
        if has_dimension {
            self.with = true;
        } else {
            self.without = true;
        }
    }

    /// The narrowest flag that permits all the geometries.
    fn flag(&self) -> ZmFlag {
        match (self.with, self.without) {
            (false, _) => ZmFlag::Prohibited,
            (true, false) => ZmFlag::Mandatory,
            (true, true) => ZmFlag::Optional,
        }
    }
}

/// Reads the CRS from a field's GeoArrow metadata.
fn crs_of(field: &Field) -> DataCrs {
    field
        .metadata()
        .get(EXTENSION_METADATA)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|metadata| metadata.get("crs").map(crs_from_json))
        .unwrap_or(DataCrs::Missing)
}

/// Reads a `crs` value: PROJJSON with an `id`, an `AUTHORITY:CODE` string, or
/// PROJJSON encoded as a string, which GeoPandas 1.0 writes.
fn crs_from_json(crs: &Value) -> DataCrs {
    let (authority, code) = match crs {
        Value::Null => return DataCrs::Missing,
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(projjson @ Value::Object(_)) => return crs_from_json(&projjson),
            Ok(_) | Err(_) => match text.split_once(':') {
                Some((authority, code)) => (authority.to_owned(), code.to_owned()),
                None => return DataCrs::Other,
            },
        },
        projjson => {
            let id = |key: &str| projjson.get("id").and_then(|id| id.get(key));
            let authority = id("authority").and_then(Value::as_str);
            // PROJJSON permits a code as a number or as a string.
            let code = id("code").map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_owned));
            match (authority, code) {
                (Some(authority), Some(code)) => (authority.to_owned(), code),
                _ => return DataCrs::Other,
            }
        }
    };
    if authority.eq_ignore_ascii_case("EPSG") {
        code.parse().map_or(DataCrs::Other, DataCrs::Epsg)
    } else if authority.eq_ignore_ascii_case("OGC") && code.eq_ignore_ascii_case("CRS84") {
        DataCrs::Epsg(4326)
    } else {
        DataCrs::Other
    }
}

/// The file's `srs_id` for an EPSG code, whose definition is added if the file
/// has none.
fn epsg_srs_id(gpkg: &GeoPackage, code: i32) -> geopackage::Result<i32> {
    if let Some(srs) = gpkg.srs_list()?.iter().find(|s| is_epsg(s, code)) {
        return Ok(srs.srs_id);
    }
    if gpkg.add_epsg_srs(code)? {
        Ok(code)
    } else {
        // Another SRS has the code as its `srs_id`.
        Err(geopackage::Error::UnknownEpsgCode { code })
    }
}

/// Whether `srs` is the EPSG definition `code`.
fn is_epsg(srs: &Srs, code: i32) -> bool {
    srs.organization.eq_ignore_ascii_case("EPSG") && srs.organization_coordsys_id == code
}

#[pymethods]
impl PyGeoPackage {
    /// Creates a layer from Arrow data and writes its rows, in one
    /// transaction: after an error the file is as it was.
    ///
    /// `data` is any object with the Arrow PyCapsule interface, such as a
    /// ``pyarrow.Table``, ``GeoDataFrame.to_arrow()`` or a stream from
    /// :meth:`Layer.read_arrow`. A column with the ``geoarrow.wkb`` extension
    /// type is the geometry. Data without one makes an attribute table. A
    /// column with the name of the primary key gives the feature ids.
    ///
    /// The SRS comes from the geometry column's CRS where that has an EPSG
    /// code, and is added to the file. For any other CRS, add it with
    /// :meth:`add_srs` and give its `srs_id`. Data with no CRS gets ``srs_id``
    /// 0, undefined.
    ///
    /// `geometry_type` is the layer's declared type, such as ``"POLYGON"``.
    /// The default, ``"GEOMETRY"``, accepts all types. The layer's Z and M
    /// flags follow the data.
    ///
    /// `data` is read during the write, so a stream that runs Python code must
    /// not call this `GeoPackage`.
    ///
    /// To copy from a layer of the same file, give :meth:`Layer.read_arrow`
    /// ``threads=1``. The write locks out the connections that a read with more
    /// threads opens later, which is an error.
    #[pyo3(signature = (
        name, data, *, geometry_type = "GEOMETRY", srs_id = None,
        spatial_index = true, primary_key = None,
    ))]
    fn write_arrow(
        slf: &Bound<'_, Self>,
        name: String,
        data: AnyRecordBatch,
        geometry_type: &str,
        srs_id: Option<i32>,
        spatial_index: bool,
        primary_key: Option<String>,
    ) -> PyGpkgResult<PyLayer> {
        let geometry_type = parse_geometry_type(geometry_type)?;
        let input = Input::new(data)?;
        if srs_id.is_none() && input.crs == DataCrs::Other {
            return Err(PyValueError::new_err(
                "the data's CRS has no EPSG code: add it with add_srs, and give its srs_id",
            ));
        }
        let is_attributes = input.geometry.is_none();
        let table = name.clone();
        slf.get().with(slf.py(), move |g| {
            in_transaction::<_, PyErr>(g, || {
                let mut builder =
                    TableSchemaBuilder::new(table.clone()).spatial_index(spatial_index);
                if let Some(key) = primary_key {
                    builder = builder.primary_key(key);
                }
                let Input {
                    reader,
                    geometry,
                    crs,
                } = input;
                builder = builder.from_arrow_schema(&reader.schema())?;
                let Some(column) = geometry else {
                    let layer = g.create_attributes_table(&builder)?;
                    layer.write_arrow(reader, 0)?;
                    return Ok(Ok(()));
                };
                let srs_id = match (srs_id, crs) {
                    (Some(id), _) => id,
                    (None, DataCrs::Epsg(code)) => epsg_srs_id(g, code)?,
                    (None, DataCrs::Missing | DataCrs::Other) => 0,
                };
                // The flags are not known until the rows are written.
                builder = builder.geometry(
                    GeometrySpec::new(geometry_type, srs_id)
                        .column_name(column.clone())
                        .z(ZmFlag::Optional)
                        .m(ZmFlag::Optional),
                );
                let layer = g.create_layer(&builder)?;
                let mut dimensions = Dimensions::default();
                let batches = Measured {
                    reader,
                    geometry: &column,
                    dimensions: &mut dimensions,
                };
                layer.write_arrow(batches, 0)?;
                let Dimensions { z, m } = dimensions;
                g.connection().execute(
                    "UPDATE gpkg_geometry_columns SET z = ?1, m = ?2 WHERE table_name = ?3",
                    (z.flag().code(), m.flag().code(), &table),
                )?;
                Ok(Ok(()))
            })
        })??;
        PyLayer::resolve(slf, &name, is_attributes)
    }
}

#[pymethods]
impl PyLayer {
    /// Appends the rows of `data`, in one transaction, and returns their
    /// feature ids.
    ///
    /// `data` is any object with the Arrow PyCapsule interface, as for
    /// :meth:`GeoPackage.write_arrow`. Its columns are matched to the layer's
    /// by name, and each must be one that the layer has. A ``geoarrow.wkb``
    /// column can have any name. A column that the data lacks is NULL. A
    /// column with the name of the primary key gives the feature ids.
    ///
    /// Raises ``ValueError`` if the data's CRS and the layer's have different
    /// EPSG codes.
    fn write_arrow(&self, py: Python<'_>, data: AnyRecordBatch) -> PyGpkgResult<Vec<i64>> {
        let mut input = Input::new(data)?;
        if let Some(geometry) = &self.geometry {
            let srs_id = geometry.srs_id;
            let srs = self.gpkg.get().with(py, |g| g.srs(srs_id))?;
            if let (DataCrs::Epsg(code), Some(srs)) = (&input.crs, srs)
                && srs.organization.eq_ignore_ascii_case("EPSG")
                && !is_epsg(&srs, *code)
            {
                return Err(PyValueError::new_err(format!(
                    "the data's CRS is EPSG:{code}, and the layer's is EPSG:{}",
                    srs.organization_coordsys_id
                )));
            }
            input = input.name_geometry(&geometry.column_name);
        }
        self.with_gpkg(py, move |g, layer| {
            in_transaction(g, || layer.write_arrow(input.reader, 0).map(Ok))
        })?
    }
}
