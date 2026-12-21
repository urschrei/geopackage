# Transactions

SQLite has no nested transactions. A `BEGIN` issued while one is already open
fails with "cannot start a transaction within a transaction".

A caller can open a transaction of their own, through `GeoPackage::connection`
in Rust or `gpkg_begin` in the C ABI, and then use the ordinary write API. So
every write path in this library checks whether a transaction is already open
before it begins one.

## Inheriting a transaction

If a transaction is open, a write path runs its statements inside it. The
statements still commit or roll back together, but the caller's `COMMIT` or
`ROLLBACK` decides when.

This applies to every write path, from a single `FeatureWriter` insert to a
bulk `write_all` and the extent recording described in
[The layer extent](extent.md).

## What inheritance changes for the caller

**`commit` leaves the transaction open** when it was inherited. It still does
everything else a commit does, including flushing the `gpkg_contents`
`last_change` and bounding box, but the caller issues the durable commit.

**Dropping a writer leaves its work staged** when the transaction was
inherited. The caller must discard it.

**Every `write_all` batch joins the caller's transaction**, whatever the
`batch_size`.

## When a lock is taken

`Layer::writer` opens a deferred transaction, and SQLite takes the lock at the
first write. Read-only errors, and waits for another connection's lock,
therefore appear at the first row.

## Reading and writing on one connection at once

A writer and a feature cursor share the connection, so a scan can drive its
own updates: read a row, recompute a column, write it back.

SQLite leaves the result of such a scan undefined. Its isolation documentation
says that a `SELECT` on one connection has no isolation from writes on that
same connection, and that an application "can UPDATE the current row or any prior
row, though doing so might cause that row to reappear in a subsequent
`sqlite3_step()`". The file stays intact, but the scan may miss or repeat rows.

In practice the scan is stable when all three of these are true:

- the cursor is a plain table scan;
- the written columns are outside the scan's index;
- the primary key stays unchanged.

Do not write a geometry during a bounding-box cursor. That cursor is driven by
a join against the RTree, and writing a geometry moves the row within that
index through the triggers, which can make the scan return rows it has already
returned. To recompute geometries, use two passes: collect the feature ids,
finish the scan, then write.

This is SQLite's documented behaviour for one connection. A second connection
avoids it, but has its own locking to manage.

## See also

- [How to copy features between files without decoding geometry](../how-to/copy-features.md)
  shows a long write committed in batches, and what changes when the caller
  owns the transaction.
- [`GeoPackage::connection`](https://docs.rs/geopackage/latest/geopackage/struct.GeoPackage.html#method.connection)
  returns the underlying connection, on which a caller can open a transaction.
