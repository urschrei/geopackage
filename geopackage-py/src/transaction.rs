//! The transaction of a write whose rows come from Python.
//!
//! The source of the rows can be a read of the same file: `features` and
//! `read_arrow` read through a connection and a thread of their own. When
//! SQLite's page cache is full, it writes pages to the file early if no other
//! connection is reading, and keeps them in memory if one is. It waits for the
//! busy timeout before it decides. The reader cannot finish in that time,
//! because it waits for this write to take its rows. So the write waits for
//! locks when it starts and when it commits, and not between.

use std::time::Duration;

use geopackage::GeoPackage;
use rusqlite::{Transaction, TransactionBehavior};

/// Runs `write` in a transaction, which is committed if both results are `Ok`
/// and rolled back otherwise.
pub(crate) fn in_transaction<T, E>(
    gpkg: &GeoPackage,
    write: impl FnOnce() -> geopackage::Result<Result<T, E>>,
) -> geopackage::Result<Result<T, E>> {
    let connection = gpkg.connection();
    // Takes the write lock, so that no statement of `write` has to.
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let timeout: u32 = connection.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    connection.busy_timeout(Duration::ZERO)?;
    let written = write();
    connection.busy_timeout(Duration::from_millis(timeout.into()))?;
    let written = written?;
    if written.is_ok() {
        transaction.commit()?;
    }
    Ok(written)
}
