//! Python bindings for the `geopackage` crate.
//!
//! The native module is `pygpkg._pygpkg`; the `pygpkg`
//! package in `python/` re-exports it with type stubs. It covers what a QGIS
//! plugin needs (open and create, layer schemas, streaming feature reads,
//! batched writes, validation, spatial index maintenance, the extension
//! catalogue, SRS definitions and tiled gridded coverages with sample
//! decoding) and, for data frame libraries, Arrow streams. The `arrow` feature,
//! which the plugin's build omits, adds the streams.
//!
//! # Handles and lifetimes
//!
//! The Rust API borrows: a `Layer<'a>` borrows its `GeoPackage`, and a cursor
//! borrows its layer. Python objects cannot carry lifetimes, so the Python
//! `Layer` and `Coverage` hold a reference to their `GeoPackage` and a table
//! name, and resolve the Rust handle per call. The connection is behind a
//! mutex, so one `GeoPackage` object can be shared between threads, and
//! calls on it serialise.
//!
//! Feature reads are the exception, because a Python iterator outlives any
//! one call. Each read runs on its own thread with its own read-only
//! connection, as `gpkg copy` does, and sends rows in chunks; see the
//! `features` module, and `arrow` for the same with record batches.

use pyo3::prelude::*;

#[cfg(feature = "arrow")]
mod arrow;
#[cfg(feature = "arrow")]
mod arrow_write;
mod convert;
mod coverage;
mod ewkb;
mod features;
mod gpkg;
mod layer;
mod transaction;

pyo3::create_exception!(
    _pygpkg,
    GeoPackageError,
    pyo3::exceptions::PyException,
    "An error reported by the geopackage crate."
);

/// Converts a crate error into the Python exception.
pub(crate) fn to_py(error: impl std::fmt::Display) -> PyErr {
    GeoPackageError::new_err(error.to_string())
}

/// The result type of the binding code.
pub(crate) type PyGpkgResult<T> = Result<T, PyErr>;

/// Extension trait: `.py()` on a crate result maps its error to Python.
pub(crate) trait IntoPyResult<T> {
    fn py(self) -> PyGpkgResult<T>;
}

impl<T, E: std::fmt::Display> IntoPyResult<T> for Result<T, E> {
    fn py(self) -> PyGpkgResult<T> {
        self.map_err(to_py)
    }
}

#[pymodule]
fn _pygpkg(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("GeoPackageError", m.py().get_type::<GeoPackageError>())?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<gpkg::PyGeoPackage>()?;
    m.add_class::<gpkg::PySrs>()?;
    m.add_class::<gpkg::PyFinding>()?;
    m.add_class::<gpkg::PyExtension>()?;
    m.add_class::<layer::PyLayer>()?;
    m.add_class::<layer::PyField>()?;
    m.add_class::<layer::PyGeometryColumn>()?;
    m.add_class::<features::PyFeatureIterator>()?;
    #[cfg(feature = "arrow")]
    m.add_class::<arrow::PyArrowStream>()?;
    m.add_class::<coverage::PyCoverage>()?;
    m.add_class::<coverage::PyTileMatrix>()?;
    Ok(())
}
