//! SQL functions required by the RTree spatial index triggers.
//!
//! The spec's rtree triggers call `ST_IsEmpty`, `ST_MinX`, `ST_MaxX`, `ST_MinY`
//! and `ST_MaxY`, which SQLite doesn't provide. This crate registers them on
//! every connection it opens, so writes to indexed tables work on any
//! GeoPackage, including files created by other tools.
//!
//! The envelope functions read from the GPB header when it has an envelope.
//! That is an O(1) read, and the rtree triggers call four of these functions
//! per row. When the header has no envelope, as with GDAL-written points and
//! other envelope-less blobs, the functions fall back to a full traversal of
//! the WKB body through [`geopackage_core::geometry::GpbGeometry`]. That
//! handles every geometry type the georust `wkb` crate can read, in all byte
//! orders and any Z/M variant.
//!
//! `ST_IsEmpty` returns 1 for a geometry with the header's empty flag or with
//! no finite coordinate, which covers the NaN empty-point convention and
//! geometries with zero coordinates. It reads the body as far as the first
//! finite coordinate, so it does not report a fault after that point.
//!
//! `ST_EnvIntersects(geom, minx, miny, maxx, maxy)` has the name and arguments
//! of GDAL's function. It returns 1 if the geometry's envelope intersects the
//! box, boundary included, and 0 for a NULL, empty or non-BLOB value. A
//! bounding-box query on a layer with no spatial index uses it, so that a row
//! outside the box is rejected before SQLite reads its other columns.
//!
//! The non-linear types (`CIRCULARSTRING`, `CURVEPOLYGON`, …) are read by
//! `geopackage_core::curve`, which walks the WKB bytes itself rather than going
//! through the `wkb` crate, so a curve geometry is indexed like any other. Only
//! the abstract `CURVE`/`SURFACE` codes, which can't be instantiated, and
//! structurally malformed bodies produce a typed SQL error.

use geopackage_core::geometry::{self, GeometryError};
use geopackage_core::gpb::GpbError;
use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;

/// Registers the GeoPackage SQL functions on `conn`, and rusqlite's `rarray`
/// table-valued function, which the Arrow bounding-box read binds a page's
/// candidate ids through.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    rusqlite::vtab::array::load_module(conn)?;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;

    conn.create_scalar_function("ST_IsEmpty", 1, flags, |ctx| {
        with_blob(ctx, |blob| Ok(Some(geometry::blob_is_empty(blob)?)))
    })?;

    // Each function selects one component of the `[min_x, max_x, min_y, max_y]`
    // bounds array by destructuring it, so there is no fallible indexing.
    type Select = fn([f64; 4]) -> f64;
    for (name, select) in [
        ("ST_MinX", (|[min_x, _, _, _]| min_x) as Select),
        ("ST_MaxX", |[_, max_x, _, _]| max_x),
        ("ST_MinY", |[_, _, min_y, _]| min_y),
        ("ST_MaxY", |[_, _, _, max_y]| max_y),
    ] {
        conn.create_scalar_function(name, 1, flags, move |ctx| {
            with_blob(ctx, |blob| {
                // An empty geometry has no spatial extent; report NaN (the
                // rtree triggers guard these calls with ST_IsEmpty, so a bound
                // is never indexed for one).
                match geometry::blob_xy_envelope(blob)? {
                    Some(bounds) => Ok(Some(select(bounds))),
                    None => Ok(Some(f64::NAN)),
                }
            })
        })?;
    }

    conn.create_scalar_function("ST_EnvIntersects", 5, flags, |ctx| {
        let ValueRef::Blob(blob) = ctx.get_raw(0) else {
            return Ok(false);
        };
        let bbox = crate::BoundingBox::new(ctx.get(1)?, ctx.get(2)?, ctx.get(3)?, ctx.get(4)?);
        match geometry::blob_xy_envelope(blob) {
            Ok(envelope) => Ok(envelope.is_some_and(|env| bbox.intersects_envelope(env))),
            Err(error) => Err(rusqlite::Error::UserFunctionError(Box::new(FnError::from(
                error,
            )))),
        }
    })?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum FnError {
    #[error("argument is not a BLOB")]
    NotABlob,
    #[error(transparent)]
    Gpb(#[from] GpbError),
    #[error(transparent)]
    Geometry(#[from] GeometryError),
}

fn with_blob<T: rusqlite::types::ToSql>(
    ctx: &Context<'_>,
    f: impl FnOnce(&[u8]) -> Result<Option<T>, FnError>,
) -> rusqlite::Result<Option<T>> {
    match ctx.get_raw(0) {
        ValueRef::Null => Ok(None),
        ValueRef::Blob(b) => f(b).map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e))),
        _ => Err(rusqlite::Error::UserFunctionError(Box::new(
            FnError::NotABlob,
        ))),
    }
}
