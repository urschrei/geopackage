//! Builds the contents of a SQLite RTree index's shadow tables, and reads the
//! bounds back.
//!
//! [`pack_into`] turns a set of envelopes into the rows of the three tables
//! behind an `rtree` virtual table: `%_node`, `%_rowid` and `%_parent`. It
//! passes each row to a [`NodeSink`], which the caller implements to store
//! them. The tables, triggers and names of a GeoPackage spatial index are in
//! [`crate::triggers`].
//!
//! SQLite's RTree module has no bulk-load entry point. It inserts one row at a
//! time, and each insert descends the tree and may split nodes. In a build that
//! filled a scratch RTree and copied the result, the inserts took 3.03 s of
//! 4.87 s for 1M points. This module bypasses the RTree module and writes the
//! node blobs itself, bottom-up, from a spatially sorted entry set.
//!
//! # Node format
//!
//! The format comes from the RTree module's own documentation and its
//! `rtreecheck` implementation (SQLite 3.51.3, `sqlite3.c`). Every node blob is
//! exactly `node_size` bytes:
//!
//! ```text
//! bytes 0..2    big-endian u16: tree depth, root node only (0 = root is a leaf);
//!               unused on other nodes
//! bytes 2..4    big-endian u16: number of cells in this node
//! bytes 4..     cells, each 8 + 2*2*4 = 24 bytes for a 2-D index:
//!                 big-endian i64  rowid (leaf) or child node number (internal)
//!                 big-endian f32  min_x, max_x, min_y, max_y
//! remainder     zero padding
//! ```
//!
//! The root is always node 1. `%_rowid` maps each leaf entry's rowid to the
//! node containing it, and `%_parent` maps each non-root node to its parent.
//!
//! # What `rtreecheck` requires
//!
//! The output passes every check that SQLite's `rtreecheck()` makes:
//!
//! - `4 + ncell * 24 <= node_size`
//! - `min <= max` on every dimension of every cell
//! - every cell's bounds lie within its parent cell's bounds
//! - there is a `%_rowid` row for each leaf cell and a `%_parent` row for each
//!   internal cell
//! - the row counts of those two tables equal the number of leaf and internal
//!   cells respectively
//!
//! It does **not** require any minimum node fill, so nodes can be packed full.
//!
//! # Example
//!
//! Pack two points and read the bounds of the index from its root node:
//!
//! ```
//! use geopackage_core::rtree::{self, NodeSink, NodeSize};
//! use std::convert::Infallible;
//!
//! /// Keeps the `%_node` rows, and drops the other two tables.
//! #[derive(Default)]
//! struct Nodes(Vec<(i64, Vec<u8>)>);
//!
//! impl NodeSink for Nodes {
//!     type Error = Infallible;
//!
//!     fn node(&mut self, nodeno: i64, blob: &[u8]) -> Result<(), Infallible> {
//!         self.0.push((nodeno, blob.to_vec()));
//!         Ok(())
//!     }
//!     fn rowid(&mut self, _: i64, _: i64) -> Result<(), Infallible> {
//!         Ok(())
//!     }
//!     fn parent(&mut self, _: i64, _: i64) -> Result<(), Infallible> {
//!         Ok(())
//!     }
//! }
//!
//! # fn main() -> Result<(), geopackage_core::Error> {
//! let entries = [(1, [0.0, 0.0, 5.0, 5.0]), (2, [3.0, 3.0, -1.0, -1.0])];
//! let mut nodes = Nodes::default();
//! let Ok(()) = rtree::pack_into(&entries, NodeSize::new(1228)?, 1.0, &mut nodes);
//!
//! // Both points fit in the root, which is node 1.
//! let [(1, root)] = nodes.0.as_slice() else {
//!     panic!("expected one node");
//! };
//! assert_eq!(rtree::node_bounds(root)?, Some([0.0, 3.0, -1.0, 5.0]));
//! # Ok(()) }
//! ```

use crate::Error;

/// Bytes per cell in a 2-D RTree: an 8-byte id plus four 4-byte coordinates.
const BYTES_PER_CELL: usize = 24;
/// Bytes of node header: the depth/unused field and the cell count.
const NODE_HEADER: usize = 4;

/// Rounding constants of the RTree module before SQLite 3.54.1, which
/// [`legacy_coord_down`] and [`legacy_coord_up`] use.
const RND_TOWARDS: f64 = 1.0 - 1.0 / 8_388_608.0;
const RND_AWAY: f64 = 1.0 + 1.0 / 8_388_608.0;

/// Where a packed tree's rows are sent as it is built.
///
/// The tree is streamed rather than returned, so peak memory does not include
/// a copy of every node blob and every rowid mapping on top of the entry set.
/// At 10M rows those two together are several hundred megabytes.
pub trait NodeSink {
    /// The error returned when a row cannot be stored. It ends the build.
    type Error;

    /// One `%_node` row: the node number and its blob.
    fn node(&mut self, nodeno: i64, blob: &[u8]) -> Result<(), Self::Error>;
    /// One `%_rowid` row: an indexed row's id and the leaf containing it.
    fn rowid(&mut self, rowid: i64, nodeno: i64) -> Result<(), Self::Error>;
    /// One `%_parent` row: a non-root node and its parent.
    fn parent(&mut self, nodeno: i64, parentnode: i64) -> Result<(), Self::Error>;
}

/// The byte length of every node blob in one RTree.
///
/// SQLite derives it from the page size when it creates an index, and reads it
/// from the length of the root node when it opens one. Take it from the root
/// node of the index to be filled, `length(data)` of node 1, so that the two
/// cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeSize(usize);

impl NodeSize {
    /// The smallest node that can form a tree: a header and two cells. With one
    /// cell to a node, each level has as many nodes as the level below, and
    /// there is no root.
    const MIN: usize = NODE_HEADER + 2 * BYTES_PER_CELL;
    /// The largest number of cells that the header's 16-bit count can state.
    const MAX: usize = NODE_HEADER + u16::MAX as usize * BYTES_PER_CELL;

    /// Creates a node size from a length in bytes.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidNodeSize`] for a length below 52 bytes, which has no
    /// room for two cells, or above 1,572,844, whose cells the node header
    /// cannot count.
    pub fn new(bytes: usize) -> Result<Self, Error> {
        if (Self::MIN..=Self::MAX).contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(Error::InvalidNodeSize(bytes))
        }
    }

    /// Returns the length in bytes.
    #[must_use]
    pub fn bytes(self) -> usize {
        self.0
    }

    /// Returns the number of cells that fit in a node, at least 2.
    fn capacity(self) -> usize {
        (self.0 - NODE_HEADER) / BYTES_PER_CELL
    }
}

/// Builds an RTree over `entries` (`(rowid, [min_x, max_x, min_y, max_y])` in
/// `f64`) and streams it into `sink`.
///
/// Each rowid must be unique, and each envelope must have `min <= max` on both
/// axes. The bounds are rounded outward to `f32`, so a stored box contains the
/// envelope it was given.
///
/// `fill_factor` is the fraction of each node's capacity to use, in `(0, 1]`.
/// Packing full gives the smallest tree and the best queries, but leaves no room
/// for later inserts, which then split immediately. Lower it when the index will
/// be appended to after the bulk load. A value outside the range is clamped to
/// it, NaN packs full, and a node always has room for two cells.
///
/// An empty entry set still produces the root node, which the RTree module
/// requires to exist: a leaf at depth 0 with no cells.
///
/// # Errors
///
/// The first error `sink` returns. The rows passed to it before that are not a
/// complete tree.
pub fn pack_into<S: NodeSink>(
    entries: &[(i64, [f64; 4])],
    node_size: NodeSize,
    fill_factor: f64,
    sink: &mut S,
) -> Result<(), S::Error> {
    let capacity = node_size.capacity();
    // Entries per node: the requested fraction of capacity, but never more than
    // the format allows and never fewer than 2.
    //
    // The lower bound is load-bearing, not defensive tidying. With a fanout of 1
    // each level above the leaves is the same size as the one below it, so the
    // tree has no top and [`level_sizes`] cannot terminate. A fill factor of 0,
    // or a negative one, reduces to 0 here without it.
    let per_node = {
        let requested = if fill_factor.is_nan() {
            1.0
        } else {
            fill_factor.clamp(f64::MIN_POSITIVE, 1.0)
        };
        let scaled = (capacity as f64) * requested;
        #[expect(
            clippy::cast_sign_loss,
            reason = "`requested` is positive and at most 1, so `scaled` lies in [0, capacity] and rounds to a non-negative value"
        )]
        let rounded = scaled.round() as usize;
        rounded.clamp(2, capacity)
    };

    let mut blob = Vec::with_capacity(node_size.bytes());

    if entries.is_empty() {
        encode_node_into(&mut blob, 0, &[], node_size);
        return sink.node(1, &blob);
    }

    // Round each envelope outward to f32, so that a stored box never excludes a
    // geometry it must contain.
    //
    // The cells go straight into the keyed vector that will be sorted, with the
    // extent accumulated in the same pass and the Hilbert keys filled in after.
    // Building a separate cell vector first and draining it into this one costs
    // a second allocation the size of the whole entry set.
    let mut keyed: Vec<(u32, Cell)> = Vec::with_capacity(entries.len());
    let mut extent = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for &(id, [min_x, max_x, min_y, max_y]) in entries {
        let cell = Cell {
            id,
            bounds: [
                coord_down(min_x),
                coord_up(max_x),
                coord_down(min_y),
                coord_up(max_y),
            ],
        };
        let (cx, cy) = cell.centre();
        extent = [
            extent[0].min(cx),
            extent[1].max(cx),
            extent[2].min(cy),
            extent[3].max(cy),
        ];
        keyed.push((0, cell));
    }

    // Group the entries into leaf-sized, spatially compact sets by sorting on
    // the Hilbert index of each centre. Lee and Lee's OMT partitioning was
    // measured against this and is not better here: on uniformly spread data it
    // builds ~15% slower (it sorts at every level rather than once) with
    // slightly worse queries, and on clustered data the two are within noise.
    for (key, cell) in &mut keyed {
        let (cx, cy) = cell.centre();
        *key = hilbert(cx, cy, &extent);
    }
    keyed.sort_unstable_by_key(|(key, _)| *key);

    // Node numbers are fixed before anything is written. The root must be node
    // 1; everything else is numbered from 2 upward, leaves first, then each
    // level above. Knowing them up front is what allows streaming: a node can
    // be written as soon as it is built, because its parent's number is already
    // known.
    let levels = level_sizes(keyed.len(), per_node);
    let depth = u16::try_from(levels.len().saturating_sub(1)).unwrap_or(u16::MAX);
    // First node number used by each level.
    let mut level_base = Vec::with_capacity(levels.len());
    let mut next = 2_i64;
    for (index, count) in levels.iter().enumerate() {
        if index + 1 == levels.len() {
            // The top level is the single root node.
            level_base.push(1_i64);
        } else {
            level_base.push(next);
            next += i64::try_from(*count).unwrap_or(i64::MAX);
        }
    }

    // Level 0: the leaves, from the sorted entries.
    let base = level_base.first().copied().unwrap_or(1);
    let mut level: Vec<Cell> = Vec::with_capacity(levels.first().copied().unwrap_or(1));
    // Reused across leaves: `encode_node_into` wants the cells without their
    // sort keys, and one node's worth is at most `per_node` of them.
    let mut cells: Vec<Cell> = Vec::with_capacity(per_node);
    let leaves = (base..).zip(keyed.chunks(per_node));
    for (nodeno, chunk) in leaves {
        cells.clear();
        cells.extend(chunk.iter().map(|(_, cell)| *cell));
        let mut bounds = cells.first().map_or([0.0; 4], |first| first.bounds);
        for cell in &cells {
            bounds = Cell::union(&bounds, &cell.bounds);
            sink.rowid(cell.id, nodeno)?;
        }
        encode_node_into(&mut blob, depth, &cells, node_size);
        sink.node(nodeno, &blob)?;
        level.push(Cell { id: nodeno, bounds });
    }

    // Internal levels, bottom-up. Each node's cells point at the level below,
    // whose numbers are already assigned, so `%_parent` can be written here.
    let internal_levels = (1_u16..).zip(levels.iter().zip(&level_base).skip(1));
    for (height, (&count, &base)) in internal_levels {
        let mut parents: Vec<Cell> = Vec::with_capacity(count);
        let nodes = (base..).zip(level.chunks(per_node));
        for (nodeno, chunk) in nodes {
            let mut bounds = chunk.first().map_or([0.0; 4], |first| first.bounds);
            for cell in chunk {
                bounds = Cell::union(&bounds, &cell.bounds);
                sink.parent(cell.id, nodeno)?;
            }
            encode_node_into(&mut blob, height, chunk, node_size);
            sink.node(nodeno, &blob)?;
            parents.push(Cell { id: nodeno, bounds });
        }
        level = parents;
    }

    Ok(())
}

/// Returns the number of nodes at each level, leaves first, for `entries`
/// entries at `per_node` entries per node.
///
/// The last entry is always 1: the root. With these sizes, node numbers can be
/// assigned before anything is built, so the tree can stream out instead of
/// being assembled in memory and renumbered at the end.
///
/// `per_node` is forced to at least 2. A fanout of 1 never reduces the level
/// size (`n.div_ceil(1) == n`), so the loop below would not terminate and would
/// grow `levels` until the process ran out of memory.
fn level_sizes(entries: usize, per_node: usize) -> Vec<usize> {
    let fanout = per_node.max(2);
    let mut levels = Vec::new();
    let mut count = entries.div_ceil(fanout).max(1);
    levels.push(count);
    while count > 1 {
        count = count.div_ceil(fanout);
        levels.push(count);
    }
    levels
}

/// Returns the Hilbert index of a point on a 16-bit-per-axis grid over
/// `extent`, used to order entries so that nodes packed from consecutive
/// entries are spatially compact.
///
/// `extent` is the bounding box of the whole entry set rather than a fixed
/// domain, so this works for projected coordinate systems as well as degrees.
//
// `pack_into` is generic, so it is compiled in the crate that calls it. Without
// `#[inline]`, this and the other per-entry functions are calls into this
// crate, which adds 2.5 to 4% to the instructions of an index build.
#[inline]
fn hilbert(x: f64, y: f64, extent: &[f64; 4]) -> u32 {
    const SIDE: u32 = 1 << 16;
    let norm = |v: f64, lo: f64, hi: f64| -> u32 {
        // A degenerate extent (all centres equal on this axis) or a non-finite
        // coordinate collapses to 0: order is then arbitrary but consistent.
        if !v.is_finite() || hi <= lo {
            return 0;
        }
        // `t` is clamped into [0, 1], so the scaled value is non-negative and
        // at most SIDE - 1.
        let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
        let scaled = t * f64::from(SIDE - 1);
        #[expect(
            clippy::cast_sign_loss,
            reason = "t is clamped to [0, 1], so scaled lies in [0, SIDE - 1] and is never negative"
        )]
        let index = scaled as u32;
        index.min(SIDE - 1)
    };
    let mut hx = norm(x, extent[0], extent[1]);
    let mut hy = norm(y, extent[2], extent[3]);

    let mut d: u32 = 0;
    let mut s: u32 = SIDE / 2;
    while s > 0 {
        let rx = u32::from((hx & s) > 0);
        let ry = u32::from((hy & s) > 0);
        d = d.wrapping_add(s.wrapping_mul(s).wrapping_mul((3 * rx) ^ ry));
        // Rotate the quadrant so the curve stays continuous.
        if ry == 0 {
            if rx == 1 {
                hx = s.wrapping_sub(1).wrapping_sub(hx);
                hy = s.wrapping_sub(1).wrapping_sub(hy);
            }
            std::mem::swap(&mut hx, &mut hy);
        }
        s /= 2;
    }
    d
}

/// One cell: an id (rowid for a leaf, child node number for an internal node)
/// and its `f32` bounds in the node-blob's coordinate order.
#[derive(Debug, Clone, Copy)]
struct Cell {
    id: i64,
    /// `[min_x, max_x, min_y, max_y]`, the order the RTree stores them in.
    bounds: [f32; 4],
}

impl Cell {
    /// Returns the union of two cells' bounds. Both inputs are already `f32`,
    /// so the union is exact and needs no further rounding.
    #[inline]
    fn union(bounds: &[f32; 4], other: &[f32; 4]) -> [f32; 4] {
        [
            bounds[0].min(other[0]),
            bounds[1].max(other[1]),
            bounds[2].min(other[2]),
            bounds[3].max(other[3]),
        ]
    }

    /// Returns the centre of this cell, used for the spatial sort.
    #[inline]
    fn centre(&self) -> (f64, f64) {
        (
            (f64::from(self.bounds[0]) + f64::from(self.bounds[1])) / 2.0,
            (f64::from(self.bounds[2]) + f64::from(self.bounds[3])) / 2.0,
        )
    }
}

/// Returns the union of a node's cell bounds as `[min_x, max_x, min_y,
/// max_y]`, or `None` for a node with no cells.
///
/// Applied to the root node (`nodeno = 1`), this is the bounds of the whole
/// index without reading it: every entry lies within its leaf cell, every
/// cell within its parent's, and the root's cells within their union. The
/// blob can be from any RTree with two dimensions, packed or not.
///
/// # Errors
///
/// [`Error::TruncatedNode`] for a blob too short to hold a node header, or the
/// cells that its header counts.
pub fn node_bounds(blob: &[u8]) -> Result<Option<[f32; 4]>, Error> {
    let truncated = |expected| Error::TruncatedNode {
        expected,
        actual: blob.len(),
    };
    let Some(([_, _, count @ ..], cells)) = blob.split_first_chunk::<NODE_HEADER>() else {
        return Err(truncated(NODE_HEADER));
    };
    let length = usize::from(u16::from_be_bytes(*count)) * BYTES_PER_CELL;
    let cells = cells
        .get(..length)
        .ok_or_else(|| truncated(NODE_HEADER + length))?;
    Ok(cells
        .as_chunks()
        .0
        .iter()
        .map(decode_bounds)
        .reduce(|union, bounds| Cell::union(&union, &bounds)))
}

/// Reads the bounds of one encoded cell, which follow its 8-byte id.
fn decode_bounds(cell: &[u8; BYTES_PER_CELL]) -> [f32; 4] {
    let [_, _, _, _, _, _, _, _, coords @ ..] = cell;
    let mut bounds = [0.0; 4];
    for (bound, bytes) in bounds.iter_mut().zip(coords.as_chunks().0) {
        *bound = f32::from_be_bytes(*bytes);
    }
    bounds
}

/// Serialises one node into `blob`: the header followed by its cells,
/// zero-padded to `node_size`.
///
/// Writes into a caller-owned buffer so a build streams through one allocation
/// rather than one per node. The buffer is cleared on entry, so any previous
/// node's bytes are discarded.
fn encode_node_into(blob: &mut Vec<u8>, depth: u16, cells: &[Cell], node_size: NodeSize) {
    blob.clear();
    blob.reserve(node_size.bytes());
    blob.extend_from_slice(&depth.to_be_bytes());
    // The cell count fits u16: callers cap cells at (node_size - 4) / 24.
    let count = u16::try_from(cells.len()).unwrap_or(u16::MAX);
    blob.extend_from_slice(&count.to_be_bytes());
    for cell in cells {
        blob.extend_from_slice(&cell.id.to_be_bytes());
        for coord in &cell.bounds {
            blob.extend_from_slice(&coord.to_be_bytes());
        }
    }
    blob.resize(node_size.bytes(), 0);
}

/// Returns the largest `f32` that is not above `d`.
///
/// SQLite's RTree module stores this minimum bound from 3.54.1 on. See
/// [`legacy_coord_down`] for earlier versions.
#[inline]
fn coord_down(d: f64) -> f32 {
    let f = d as f32;
    if f64::from(f) > d { f.next_down() } else { f }
}

/// Returns the smallest `f32` that is not below `d`, the mirror of
/// [`coord_down`].
#[inline]
fn coord_up(d: f64) -> f32 {
    let f = d as f32;
    if f64::from(f) < d { f.next_up() } else { f }
}

/// Returns the minimum bound that the RTree module stores for `d` before
/// SQLite 3.54.1: `d as f32` if that is not above `d`, and otherwise `d`
/// scaled towards zero by one part in 2^23 and converted, which is up to two
/// `f32` steps below `d`.
///
/// For `d` above the `f32` range the result is +inf, and for `d` in the `f32`
/// subnormal range it can be the nearest `f32` above `d`, because the scaling
/// is smaller than a subnormal step. See [`entry_covers`].
fn legacy_coord_down(d: f64) -> f32 {
    let f = d as f32;
    if f64::from(f) > d {
        (d * if d < 0.0 { RND_AWAY } else { RND_TOWARDS }) as f32
    } else {
        f
    }
}

/// Returns the maximum bound that the RTree module stores for `d` before
/// SQLite 3.54.1, the mirror of [`legacy_coord_down`]. For `d` below the `f32`
/// range the result is -inf, and in the subnormal range it can be the nearest
/// `f32` below `d`.
fn legacy_coord_up(d: f64) -> f32 {
    let f = d as f32;
    if f64::from(f) < d {
        (d * if d < 0.0 { RND_TOWARDS } else { RND_AWAY }) as f32
    } else {
        f
    }
}

/// Returns `true` if a stored entry `[min_x, max_x, min_y, max_y]` covers an
/// envelope in the same order.
///
/// Each stored bound must be on the outer side of the envelope's, or be the
/// bound the RTree module itself stores for that value before SQLite 3.54.1.
/// Those versions round outward to `f32` with two exceptions: a value beyond
/// the `f32` range has an infinite bound on its own side, and a value in the
/// `f32` subnormal range has the nearest `f32`, which can be inward by less than
/// one `f32` step. A query that widens its box by one `f32` step outward still
/// selects both.
#[must_use]
pub fn entry_covers(stored: [f64; 4], envelope: [f64; 4]) -> bool {
    let low = |stored: f64, value: f64| stored <= value.max(f64::from(legacy_coord_down(value)));
    let high = |stored: f64, value: f64| stored >= value.min(f64::from(legacy_coord_up(value)));
    let [s_min_x, s_max_x, s_min_y, s_max_y] = stored;
    let [min_x, max_x, min_y, max_y] = envelope;
    low(s_min_x, min_x) && high(s_max_x, max_x) && low(s_min_y, min_y) && high(s_max_y, max_y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    /// A [`NodeSink`] that keeps everything, so tests can inspect the tree the
    /// streaming build would otherwise have written straight to SQLite.
    #[derive(Default)]
    struct Collected {
        nodes: Vec<(i64, Vec<u8>)>,
        rowid_map: Vec<(i64, i64)>,
        parent_map: Vec<(i64, i64)>,
    }

    impl NodeSink for Collected {
        type Error = Infallible;

        fn node(&mut self, nodeno: i64, blob: &[u8]) -> Result<(), Infallible> {
            self.nodes.push((nodeno, blob.to_vec()));
            Ok(())
        }
        fn rowid(&mut self, rowid: i64, nodeno: i64) -> Result<(), Infallible> {
            self.rowid_map.push((rowid, nodeno));
            Ok(())
        }
        fn parent(&mut self, nodeno: i64, parentnode: i64) -> Result<(), Infallible> {
            self.parent_map.push((nodeno, parentnode));
            Ok(())
        }
    }

    /// Packs into a [`Collected`] at full fill, the shape the tests assert
    /// on.
    fn pack(entries: &[(i64, [f64; 4])], node_size: usize) -> Collected {
        pack_with_fill(entries, node_size, 1.0)
    }

    fn pack_with_fill(
        entries: &[(i64, [f64; 4])],
        node_size: usize,
        fill_factor: f64,
    ) -> Collected {
        let mut collected = Collected::default();
        let node_size = NodeSize::new(node_size).unwrap();
        let Ok(()) = pack_into(entries, node_size, fill_factor, &mut collected);
        collected
    }

    /// Reads the cells back out of an encoded node. Panics if the header counts
    /// more cells than the blob holds.
    fn decode_cells(blob: &[u8]) -> Vec<Cell> {
        let count = usize::from(u16::from_be_bytes([blob[2], blob[3]]));
        blob[NODE_HEADER..].as_chunks().0[..count]
            .iter()
            .map(|cell| Cell {
                id: i64::from_be_bytes(*cell.first_chunk().unwrap()),
                bounds: decode_bounds(cell),
            })
            .collect()
    }

    #[test]
    fn node_bounds_is_the_union_of_a_nodes_cells() {
        let cells = [
            Cell {
                id: 1,
                bounds: [0.0, 1.0, 5.0, 6.0],
            },
            Cell {
                id: 2,
                bounds: [-3.5, -2.0, 7.0, 9.25],
            },
            Cell {
                id: 3,
                bounds: [2.0, 4.0, -1.0, 0.0],
            },
        ];
        let size = |bytes| NodeSize::new(bytes).unwrap();
        let mut blob = Vec::new();
        encode_node_into(&mut blob, 1, &cells, size(4 + 3 * BYTES_PER_CELL));
        assert_eq!(node_bounds(&blob).unwrap(), Some([-3.5, 4.0, -1.0, 9.25]));
        encode_node_into(&mut blob, 0, &[], size(64));
        assert_eq!(node_bounds(&blob).unwrap(), None);
        // A header claiming more cells than the blob holds is not trusted.
        let mut short = Vec::new();
        encode_node_into(&mut short, 0, &cells[..2], size(4 + 2 * BYTES_PER_CELL));
        short[3] = 3;
        for (blob, needed) in [(short.as_slice(), 76), (&[0, 0], 4)] {
            let Err(Error::TruncatedNode { expected, actual }) = node_bounds(blob) else {
                panic!("a truncated node was read");
            };
            assert_eq!((expected, actual), (needed, blob.len()));
        }
    }

    /// Every node blob is exactly `node_size` bytes, which the RTree module
    /// requires: it derives the node size from the root's length and rejects
    /// any node that differs.
    #[test]
    fn all_nodes_have_the_declared_size() {
        let entries: Vec<(i64, [f64; 4])> = (0..5000)
            .map(|i| {
                let f = f64::from(i);
                (i64::from(i), [f, f + 1.0, -f, -f + 1.0])
            })
            .collect();
        let packed = pack(&entries, 1228);
        assert!(packed.nodes.len() > 1, "expected a multi-level tree");
        for (_, blob) in &packed.nodes {
            assert_eq!(blob.len(), 1228);
        }
    }

    /// A fanout of 1 must not be reachable: each level would be the same size as
    /// the one below, so the level walk would never reach a root and would grow
    /// until the process ran out of memory. A fill factor of 0, a negative one,
    /// or NaN all reduce to 1 without the floor.
    #[test]
    fn level_sizes_terminates_for_a_degenerate_fanout() {
        for per_node in [0, 1, 2] {
            let levels = level_sizes(1000, per_node);
            assert_eq!(
                levels.last(),
                Some(&1),
                "level walk did not reach a root for per_node {per_node}"
            );
            assert!(
                levels.len() <= 64,
                "level walk produced {} levels for per_node {per_node}",
                levels.len()
            );
        }
    }

    /// The fill factor changes how many entries land in each node, and every
    /// node still respects the format's capacity.
    #[test]
    fn fill_factor_controls_node_occupancy() {
        let entries: Vec<(i64, [f64; 4])> = (0..1000)
            .map(|i| (i64::from(i), [f64::from(i), f64::from(i), 0.0, 0.0]))
            .collect();

        let full = pack(&entries, 1228);
        let half = pack_with_fill(&entries, 1228, 0.5);

        // Capacity is (1228 - 4) / 24 = 51, so half fills 26 (25.5 rounded).
        let leaf_counts = |c: &Collected| -> Vec<usize> {
            let mut counts: Vec<usize> = c
                .nodes
                .iter()
                .map(|(_, blob)| decode_cells(blob).len())
                .collect();
            counts.sort_unstable();
            counts
        };
        assert_eq!(
            leaf_counts(&full).last(),
            Some(&51),
            "full packs to capacity"
        );
        assert_eq!(leaf_counts(&half).last(), Some(&26), "half fills half");
        assert!(
            half.nodes.len() > full.nodes.len(),
            "a lower fill factor should need more nodes"
        );

        // Both index every entry exactly once.
        for packed in [&full, &half] {
            let mut ids: Vec<i64> = packed.rowid_map.iter().map(|&(id, _)| id).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), entries.len());
        }
    }

    /// A fill factor outside `(0, 1]` is clamped rather than producing an
    /// unusable tree: zero or negative would otherwise mean zero entries per
    /// node, and above one would overflow the node format.
    #[test]
    fn out_of_range_fill_factors_are_clamped() {
        let entries: Vec<(i64, [f64; 4])> = (0..200)
            .map(|i| (i64::from(i), [f64::from(i), f64::from(i), 0.0, 0.0]))
            .collect();

        for factor in [0.0, -1.0, 2.0, f64::NAN] {
            let collected = pack_with_fill(&entries, 1228, factor);
            for (_, blob) in &collected.nodes {
                let cells = decode_cells(blob).len();
                assert!(cells <= 51, "node over capacity with factor {factor}");
            }
            let mut ids: Vec<i64> = collected.rowid_map.iter().map(|&(id, _)| id).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(
                ids.len(),
                entries.len(),
                "entries lost with factor {factor}"
            );
        }
    }

    /// An empty index still has a root node: a leaf at depth 0 with no cells.
    #[test]
    fn empty_entry_set_still_has_a_root() {
        let packed = pack(&[], 1228);
        assert_eq!(packed.nodes.len(), 1);
        let (nodeno, blob) = packed.nodes.first().unwrap();
        assert_eq!(*nodeno, 1);
        assert_eq!(blob.len(), 1228);
        assert_eq!(u16::from_be_bytes([blob[0], blob[1]]), 0, "depth");
        assert_eq!(u16::from_be_bytes([blob[2], blob[3]]), 0, "cell count");
        assert!(packed.rowid_map.is_empty());
        assert!(packed.parent_map.is_empty());
    }

    /// A set small enough for one node produces a single root leaf, and every
    /// rowid maps to it.
    #[test]
    fn small_set_is_a_single_root_leaf() {
        let entries: Vec<(i64, [f64; 4])> = (1..=10)
            .map(|i| (i, [i as f64, i as f64, 0.0, 0.0]))
            .collect();
        let packed = pack(&entries, 1228);
        assert_eq!(packed.nodes.len(), 1);
        assert_eq!(packed.nodes.first().unwrap().0, 1);
        assert!(packed.parent_map.is_empty());
        assert_eq!(packed.rowid_map.len(), 10);
        assert!(packed.rowid_map.iter().all(|&(_, nodeno)| nodeno == 1));
    }

    /// The root is node 1 and no node claims it as a child.
    #[test]
    fn root_is_node_one() {
        let entries: Vec<(i64, [f64; 4])> = (0..20_000)
            .map(|i| (i64::from(i), [f64::from(i), f64::from(i), 0.0, 0.0]))
            .collect();
        let packed = pack(&entries, 1228);
        assert!(packed.nodes.iter().any(|(nodeno, _)| *nodeno == 1));
        assert!(
            packed.parent_map.iter().all(|&(child, _)| child != 1),
            "the root must not appear as a child"
        );
    }

    /// The bounds that SQLite stores before 3.54.1 for a value beyond the `f32`
    /// range and for a subnormal value cover it; a bound moved inward does not.
    #[test]
    fn entry_covers_accepts_what_the_module_stores() {
        let at = |value: f64| [value, value, value, value];
        let stored = |value: f64| {
            [
                f64::from(legacy_coord_down(value)),
                f64::from(legacy_coord_up(value)),
                f64::from(legacy_coord_down(value)),
                f64::from(legacy_coord_up(value)),
            ]
        };
        for value in [1e39, -1e39, 2.938_737_261_932_717e-39, 0.1, -7.25] {
            assert!(entry_covers(stored(value), at(value)), "{value}");
        }
        let beyond = f64::from(legacy_coord_down(1e39));
        assert!(
            beyond.is_infinite() && beyond.is_sign_positive(),
            "{beyond}"
        );
        let mut inward = stored(0.1);
        inward[0] = 0.2;
        assert!(!entry_covers(inward, at(0.1)));
    }

    /// The bounds are the closest `f32` values on each side, over the whole
    /// `f64` domain: subnormal values and values beyond the `f32` range too.
    #[test]
    fn coords_are_the_nearest_outward_f32() {
        for value in [
            0.0,
            0.1,
            -0.1,
            7.25,
            -7.25,
            1e39,
            -1e39,
            1e-50,
            -1e-50,
            2.938_737_261_932_717e-39,
        ] {
            let (down, up) = (coord_down(value), coord_up(value));
            assert!(
                f64::from(down) <= value && value <= f64::from(up),
                "{value}"
            );
            assert!(f64::from(down.next_up()) > value, "{value}");
            assert!(f64::from(up.next_down()) < value, "{value}");
        }
    }

    /// Minimum bounds round down and maxima round up, so a stored box contains
    /// the true `f64` envelope.
    #[test]
    fn bounds_are_rounded_outward() {
        // Values with no exact f32 representation.
        let lo = 0.1_f64;
        let hi = 0.300_000_000_000_000_04_f64;
        let entries = vec![(1_i64, [lo, hi, -hi, -lo])];
        let packed = pack(&entries, 1228);
        let cells = decode_cells(&packed.nodes.first().unwrap().1);
        let cell = cells.first().unwrap();
        assert!(f64::from(cell.bounds[0]) <= lo);
        assert!(f64::from(cell.bounds[1]) >= hi);
        assert!(f64::from(cell.bounds[2]) <= -hi);
        assert!(f64::from(cell.bounds[3]) >= -lo);
    }

    /// Every parent cell's bounds contain the bounds of the node it points at,
    /// which is the containment rule `rtreecheck` enforces.
    #[test]
    fn parent_bounds_contain_child_bounds() {
        let entries: Vec<(i64, [f64; 4])> = (0..30_000)
            .map(|i| {
                let x = f64::from(i % 173) * 1.7;
                let y = f64::from(i % 91) * -2.3;
                (i64::from(i), [x, x + 0.5, y, y + 0.5])
            })
            .collect();
        let packed = pack(&entries, 1228);

        let bounds_of: std::collections::HashMap<i64, [f32; 4]> = packed
            .nodes
            .iter()
            .map(|(nodeno, blob)| {
                let cells = decode_cells(blob);
                let mut bounds = cells.first().map_or([0.0; 4], |c| c.bounds);
                for cell in &cells {
                    bounds = Cell::union(&bounds, &cell.bounds);
                }
                (*nodeno, bounds)
            })
            .collect();

        for (nodeno, blob) in &packed.nodes {
            // Only internal nodes have cells pointing at other nodes.
            if packed.parent_map.iter().any(|&(child, _)| child == *nodeno) || *nodeno == 1 {
                for cell in decode_cells(blob) {
                    if let Some(child) = bounds_of.get(&cell.id)
                        && packed
                            .parent_map
                            .iter()
                            .any(|&(c, p)| c == cell.id && p == *nodeno)
                    {
                        assert!(cell.bounds[0] <= child[0], "min_x not contained");
                        assert!(cell.bounds[1] >= child[1], "max_x not contained");
                        assert!(cell.bounds[2] <= child[2], "min_y not contained");
                        assert!(cell.bounds[3] >= child[3], "max_y not contained");
                    }
                }
            }
        }
    }

    /// Every entry appears exactly once in `%_rowid`, and every non-root node
    /// exactly once in `%_parent`: the counts `rtreecheck` compares against.
    #[test]
    fn mappings_cover_every_entry_and_node() {
        let entries: Vec<(i64, [f64; 4])> = (0..12_345)
            .map(|i| (i64::from(i), [f64::from(i), f64::from(i), 0.0, 0.0]))
            .collect();
        let packed = pack(&entries, 1228);

        let mut ids: Vec<i64> = packed.rowid_map.iter().map(|&(id, _)| id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), entries.len(), "every rowid mapped exactly once");

        let mut children: Vec<i64> = packed.parent_map.iter().map(|&(c, _)| c).collect();
        children.sort_unstable();
        children.dedup();
        assert_eq!(
            children.len(),
            packed.nodes.len() - 1,
            "every non-root node has exactly one parent entry"
        );
    }
}
