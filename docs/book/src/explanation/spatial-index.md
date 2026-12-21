# The spatial index: structure, contents, and the bulk build

A GeoPackage indexes a feature layer with an SQLite RTree virtual table named
`rtree_<table>_<column>`. A set of triggers, written out in Annex F.3 of the
spec, keeps it in step with the rows.

## Structure and contents

The first check is structural: does the virtual table exist, and which
generation of trigger set maintains it? The SQLite catalogue answers this, and
repair acts on the answer.

The second check is about contents: does the index describe exactly the rows
it should, and cover each one? Answering it means reading every geometry in
the layer and comparing. It reports the indexable rows, the entries, the rows
with no entry, the entries whose row is gone, and the entries that fail to
cover their geometry's true envelope.

An index can pass the first check and fail the second, for example if rows were
written while the triggers were absent. Repair fixes the structure of a Legacy
or Stale index and rebuilds its contents. Rebuild always rebuilds the contents.

A file can arrive in one of four structural states:

- **Absent**: neither the virtual table nor any trigger is there.
- **Current**: the virtual table exists with the complete GeoPackage 1.4
  trigger set.
- **Legacy**: a complete pre-1.4 or mixed trigger set.
- **Stale**: the two halves disagree: a virtual table with none or only some of
  its triggers, or triggers but no table.

A trigger set is complete when every kind of write has a trigger that keeps the
index in step: insert, delete, and each kind of update. The check is by role,
so a complete pre-1.4 set counts. A set that has lost any trigger is Stale.

The pre-1.4 `update1` trigger corrupts the index under `UPSERT`. That is why
1.4 renamed the fixed triggers, and why the repaired state can be detected by
name. QGIS tracked the same failure in
[QGIS#36935](https://github.com/qgis/QGIS/issues/36935). A mixed set, with
triggers from more than one generation, is the worst case. You get one when two
tools have edited a file in turn.

Queries on a Stale index use a full scan and return the correct rows. A Legacy
index is used, because a complete pre-1.4 set keeps the index in step except
under `UPSERT`; repair it before writing to the file with `UPSERT`.

## When repair runs

Repair runs only on request, because it reads every geometry and rewrites the
tree.

## Populating an index

Once the virtual table and the triggers exist, the index has to be filled from
the rows already in the table. There are two ways to do it.

Below a threshold, currently 10,000 candidate rows, population is a single
`INSERT INTO rtree SELECT` over the existing rows. It uses the registered
`ST_*` functions and skips empty and NULL geometries exactly as the triggers
do.

At or above that threshold, the library uses the bulk build.

## The bulk build

SQLite's RTree module inserts one row at a time, so every insert descends the
tree and may split nodes. Populating an index one row at a time pays that cost
for every row. GDAL reached the same conclusion in
[gdal#7614](https://github.com/OSGeo/gdal/issues/7614).

Building in an `ATTACH`ed scratch database has the same cost, and `ATTACH`
requires autocommit.

So the library builds the tree directly. It lays out the `rtree_%_node`,
`_rowid` and `_parent` contents in memory from the accumulated entry set, and
writes them as ordinary rows. This works because the GeoPackage RTree is
always `rtree(id, minx, maxx, miny, maxy)`, two-dimensional with no auxiliary
columns. The three shadow tables therefore have a fixed shape whatever the
index is named.

The build runs in one transaction, so the rows and the index commit together.
If a write fails inside a transaction you opened, roll it back: committing it
leaves a stale index.

The entry set comes either from a scan of the table, which parses each geometry
once in Rust, or, when the caller can account for every indexable row, from the
envelopes computed while encoding the geometries. Because of that second
source, building the index during a write costs between 20% and 47% less than
building it afterwards. It is also why creating a layer leaves an empty index
in place for the first bulk write to fill.

## The verification gate, and its cost

SQLite's RTree on-disk format is undocumented, so the library can check the
result.

The check has three levels. The first reads the index back and requires exactly
the accumulated `(fid, envelope)` set, by row count and by a per-row
containment check. The second adds `rtreecheck` on the index, and the third
adds a whole-database `PRAGMA integrity_check`. Any anomaly discards the built
index and falls back to the triggered population.

The cost is substantial. Profiled over one million points, the second level is
about 45% of the build: roughly 745 ms of a 1593 ms build. The time is split
about evenly between the contents check, which reads every entry back out of
the index, and `rtreecheck`, which walks the whole tree. GDAL's builder runs no
equivalent check. With that check on, this library is level with GDAL.

Verification is opt-in. Turn it on for files that matter, or to bisect a
suspected index problem.

## Node fill

By default the bulk build packs each RTree node full. This gives the smallest
tree, the shallowest descent and the best queries, and suits a bulk load.

A full node splits on the first append. Appends after a bulk load go through
the triggers, which is the per-row path the bulk build exists to avoid. The
default therefore favours the load and the queries. A lower fill factor suits a
freshly built index that you are about to append to heavily.

## See also

- [How to add a spatial index to an existing layer](../how-to/add-spatial-index.md)
- [How to repair a file's spatial indexes](../how-to/repair-spatial-indexes.md)
