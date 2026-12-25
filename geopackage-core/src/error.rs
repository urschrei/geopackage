//! The crate's error type: every failure the format primitives can report.

use crate::geometry::GeometryError;
use crate::gpb::GpbError;
use crate::tiles::TileError;

/// Errors produced by this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Invalid GeoPackage Binary blob.
    #[error(transparent)]
    Gpb(#[from] GpbError),
    /// A GeoPackage geometry that could not be parsed or read.
    #[error(transparent)]
    Geometry(#[from] GeometryError),
    /// A tile pyramid that does not satisfy the spec's consistency rules.
    #[error(transparent)]
    Tile(#[from] TileError),
    /// An SQL identifier that cannot be safely quoted.
    #[error("invalid SQL identifier: {0}")]
    InvalidIdentifier(String),
    /// A byte length that no RTree node can have.
    #[error("invalid RTree node size: {0} bytes")]
    InvalidNodeSize(usize),
    /// An RTree node shorter than its header, or than the cells its header
    /// counts.
    #[error("RTree node truncated: need {expected} bytes, have {actual}")]
    TruncatedNode {
        /// Bytes required by the header and its cell count.
        expected: usize,
        /// Bytes present.
        actual: usize,
    },
}
