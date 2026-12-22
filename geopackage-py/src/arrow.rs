//! Arrow reads.
//!
//! A read runs on its own thread with its own read-only connection, as the
//! row reads in the `features` module do and for the same reason: the Rust
//! reader borrows its layer, and a Python object cannot. Record batches cross
//! to the consumer over a bounded channel, and to Python through the Arrow
//! PyCapsule interface, without a copy.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

use arrow_array::ffi_stream::FFI_ArrowArrayStream;
use arrow_array::{RecordBatch, RecordBatchReader};
use arrow_schema::ffi::FFI_ArrowSchema;
use arrow_schema::{ArrowError, SchemaRef};
use geopackage::GeoPackage;
use geopackage::arrow::ArrowReadOptions;
use pyo3::prelude::*;
use pyo3::types::PyCapsule;

use crate::features::{LayerQuery, stopped_early};
use crate::layer::{BboxTuple, PyLayer};
use crate::{GeoPackageError, IntoPyResult, PyGpkgResult};

/// Batches that can wait in the channel before the reader blocks.
const CHANNEL_DEPTH: usize = 2;

enum Message {
    Schema(SchemaRef),
    Batch(RecordBatch),
    Error(String),
    /// The read is complete. A channel that closes without this message
    /// belongs to a reader that stopped early.
    End,
}

/// Runs the read. Returns early, without error, when the receiver has gone.
fn read(
    query: &LayerQuery,
    batch_size: usize,
    threads: usize,
    tx: &SyncSender<Message>,
) -> Result<(), String> {
    let text = |e: geopackage::Error| e.to_string();
    let gpkg = GeoPackage::open_read_only_lenient(&query.path).map_err(text)?;
    // The crate reads a batch at a time. One transaction makes the batches one
    // view of the file, and keeps the read lock between them, so that a write
    // of these rows to the same file cannot lock the read out. The threads of
    // a parallel read have connections of their own, which this would not
    // cover, and the crate does not use them in a transaction.
    let one_thread = threads == 1 || query.bbox.is_some() || query.where_clause.is_some();
    let transaction = one_thread
        .then(|| gpkg.connection().unchecked_transaction())
        .transpose()
        .map_err(|e| e.to_string())?;
    let layer = query.layer(&gpkg).map_err(text)?;
    let params = query.params();
    let options = ArrowReadOptions::with_batch_size(batch_size).with_threads(threads);
    let batches = match (query.bbox, &query.where_clause) {
        (None, None) => layer.read_arrow(options),
        (Some(bbox), None) => layer.read_arrow_in(bbox, options),
        (None, Some(clause)) => layer.read_arrow_where(clause, &params, options),
        (Some(bbox), Some(clause)) => layer.read_arrow_in_where(bbox, clause, &params, options),
    }
    .map_err(text)?;
    if tx.send(Message::Schema(batches.schema())).is_err() {
        return Ok(());
    }
    for batch in batches {
        let batch = batch.map_err(|e| e.to_string())?;
        if tx.send(Message::Batch(batch)).is_err() {
            return Ok(());
        }
    }
    // Before the end is sent: the consumer can commit a write after it.
    drop(transaction);
    drop(tx.send(Message::End));
    Ok(())
}

/// The consumer's end of a read.
struct ChannelReader {
    schema: SchemaRef,
    /// `None` once the read is over.
    rx: Option<Receiver<Message>>,
}

impl Iterator for ChannelReader {
    type Item = Result<RecordBatch, ArrowError>;

    fn next(&mut self) -> Option<Self::Item> {
        let error = match self.rx.as_ref()?.recv() {
            Ok(Message::Batch(batch)) => return Some(Ok(batch)),
            Ok(Message::End) => None,
            Ok(Message::Error(text)) => Some(text),
            Ok(Message::Schema(_)) | Err(_) => Some(stopped_early()),
        };
        self.rx = None;
        error.map(|text| Err(ArrowError::ExternalError(text.into())))
    }
}

impl RecordBatchReader for ChannelReader {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }
}

/// A layer's rows as an Arrow stream, from `Layer.read_arrow`.
///
/// Implements the Arrow PyCapsule interface, so ``pyarrow.table``,
/// ``geopandas.GeoDataFrame.from_arrow`` and ``polars.from_arrow`` accept it.
/// A stream can be consumed once.
#[pyclass(name = "ArrowStream", module = "pygpkg", frozen)]
pub struct PyArrowStream {
    schema: SchemaRef,
    reader: Mutex<Option<ChannelReader>>,
}

impl PyArrowStream {
    pub(crate) fn start(
        py: Python<'_>,
        query: LayerQuery,
        batch_size: usize,
        threads: usize,
    ) -> PyGpkgResult<Self> {
        let (tx, rx) = sync_channel(CHANNEL_DEPTH);
        std::thread::Builder::new()
            .name(format!("gpkg-arrow-{}", query.table))
            .spawn(move || {
                if let Err(text) = read(&query, batch_size, threads, &tx) {
                    // The receiver may have gone; then nobody is waiting for
                    // the error either.
                    drop(tx.send(Message::Error(text)));
                }
            })
            .map(drop)
            .map_err(|e| GeoPackageError::new_err(format!("cannot start a reader: {e}")))?;
        // The first message is the schema, or the error that prevented it.
        let (first, rx) = py.detach(move || (rx.recv(), rx));
        let schema = match first {
            Ok(Message::Schema(schema)) => schema,
            Ok(Message::Error(text)) => return Err(GeoPackageError::new_err(text)),
            Ok(Message::Batch(_) | Message::End) | Err(_) => {
                return Err(GeoPackageError::new_err(stopped_early()));
            }
        };
        Ok(Self {
            schema: Arc::clone(&schema),
            reader: Mutex::new(Some(ChannelReader {
                schema,
                rx: Some(rx),
            })),
        })
    }
}

#[pymethods]
impl PyArrowStream {
    /// Exports the schema as an ``arrow_schema`` capsule. The stream can
    /// still be consumed afterwards.
    fn __arrow_c_schema__<'py>(&self, py: Python<'py>) -> PyGpkgResult<Bound<'py, PyCapsule>> {
        let schema = FFI_ArrowSchema::try_from(self.schema.as_ref()).py()?;
        PyCapsule::new_with_value(py, schema, c"arrow_schema")
    }

    /// Exports the rows as an ``arrow_array_stream`` capsule. The stream has
    /// the layer's own schema: `requested_schema` is not applied, as the
    /// interface permits.
    #[pyo3(signature = (requested_schema = None))]
    fn __arrow_c_stream__<'py>(
        &self,
        py: Python<'py>,
        requested_schema: Option<Bound<'py, PyAny>>,
    ) -> PyGpkgResult<Bound<'py, PyCapsule>> {
        drop(requested_schema);
        let reader = self
            .reader
            .lock()
            .map_err(|_poisoned| GeoPackageError::new_err("the stream's lock is poisoned"))?
            .take()
            .ok_or_else(|| {
                GeoPackageError::new_err(
                    "the stream has been consumed: call read_arrow again for another",
                )
            })?;
        PyCapsule::new_with_value(
            py,
            FFI_ArrowArrayStream::new(Box::new(reader)),
            c"arrow_array_stream",
        )
    }

    fn __repr__(&self) -> String {
        let names: Vec<&str> = self
            .schema
            .fields()
            .iter()
            .map(|f| f.name().as_str())
            .collect();
        format!("ArrowStream({})", names.join(", "))
    }
}

#[pymethods]
impl PyLayer {
    /// Reads the layer as a stream of Arrow record batches.
    ///
    /// The stream has the primary key, the geometry and the layer's fields,
    /// in table order. The geometry is WKB with the ``geoarrow.wkb``
    /// extension type and the CRS, which
    /// ``geopandas.GeoDataFrame.from_arrow`` reads. Pass the result to that,
    /// to ``pyarrow.table`` or to another consumer of the Arrow PyCapsule
    /// interface.
    ///
    /// `bbox`, `where`, `params`, `columns` and `geometry` select rows and
    /// columns as in :meth:`features`. Rows arrive in primary key order.
    ///
    /// `batch_size` is the most rows in one batch. `threads` is how many
    /// threads read at once: ``0`` chooses up to four, and a read with a
    /// filter uses one. The read has its own connection, so it sees committed
    /// data only. A read with one thread sees the file as it was when the read
    /// started. An error part way through is raised by the consumer.
    #[pyo3(signature = (
        bbox = None, r#where = None, params = None, columns = None, *,
        geometry = true, batch_size = 65_536, threads = 0,
    ))]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors a Python keyword signature"
    )]
    fn read_arrow(
        &self,
        py: Python<'_>,
        bbox: Option<BboxTuple>,
        r#where: Option<String>,
        params: Option<Bound<'_, PyAny>>,
        columns: Option<Vec<String>>,
        geometry: bool,
        batch_size: usize,
        threads: usize,
    ) -> PyGpkgResult<PyArrowStream> {
        let query = self.query(bbox, r#where, params, columns, geometry)?;
        PyArrowStream::start(py, query, batch_size, threads)
    }
}
