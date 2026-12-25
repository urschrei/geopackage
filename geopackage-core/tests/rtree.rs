//! Property tests over the RTree packer: every tree it builds satisfies the
//! rules that SQLite's `rtreecheck()` applies, for any node size, fill factor
//! and set of envelopes.
//!
//! The `geopackage` crate's tests run `rtreecheck()` itself over packed
//! indexes, with the node sizes that SQLite chooses.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "clippy's allow-*-in-tests covers #[test] fns but not the free helper fns in an integration-test crate; a panic in these helpers is the intended failure mechanism"
)]

use geopackage_core::Error;
use geopackage_core::rtree::{self, NodeSink, NodeSize};
use hegel::generators;
use std::collections::BTreeMap;
use std::convert::Infallible;

/// The rows of the three shadow tables, in the order they were passed.
#[derive(Default)]
struct Tables {
    nodes: Vec<(i64, Vec<u8>)>,
    rowids: Vec<(i64, i64)>,
    parents: Vec<(i64, i64)>,
}

impl NodeSink for Tables {
    type Error = Infallible;

    fn node(&mut self, nodeno: i64, blob: &[u8]) -> Result<(), Infallible> {
        self.nodes.push((nodeno, blob.to_vec()));
        Ok(())
    }
    fn rowid(&mut self, rowid: i64, nodeno: i64) -> Result<(), Infallible> {
        self.rowids.push((rowid, nodeno));
        Ok(())
    }
    fn parent(&mut self, nodeno: i64, parentnode: i64) -> Result<(), Infallible> {
        self.parents.push((nodeno, parentnode));
        Ok(())
    }
}

/// Indexes the rows of a table by its primary key, which must be unique.
fn by_key<T>(rows: Vec<(i64, T)>) -> BTreeMap<i64, T> {
    let count = rows.len();
    let table: BTreeMap<i64, T> = rows.into_iter().collect();
    assert_eq!(table.len(), count, "a key was passed twice");
    table
}

/// The depth field of a node, and its cells as `(id, bounds)`.
fn decode(blob: &[u8]) -> (u16, Vec<(i64, [f32; 4])>) {
    let short = |at: usize| u16::from_be_bytes(blob[at..at + 2].try_into().unwrap());
    let cells = blob[4..]
        .as_chunks::<24>()
        .0
        .iter()
        .take(usize::from(short(2)))
        .map(|cell| {
            let coord = |n: usize| {
                let at = 8 + 4 * n;
                f32::from_be_bytes(cell[at..at + 4].try_into().unwrap())
            };
            (
                i64::from_be_bytes(cell[..8].try_into().unwrap()),
                [coord(0), coord(1), coord(2), coord(3)],
            )
        })
        .collect();
    (short(0), cells)
}

/// Draws any two values except NaN, in ascending order.
fn draw_range(tc: &hegel::TestCase) -> [f64; 2] {
    let value = || tc.draw(generators::floats::<f64>().allow_nan(false));
    let (a, b) = (value(), value());
    if a <= b { [a, b] } else { [b, a] }
}

#[hegel::test]
fn a_packed_tree_satisfies_rtreecheck(tc: hegel::TestCase) {
    let count = tc.draw(generators::integers::<i64>().min_value(0).max_value(60));
    let entries: Vec<(i64, [f64; 4])> = (0..count)
        .map(|index| {
            let ([min_x, max_x], [min_y, max_y]) = (draw_range(&tc), draw_range(&tc));
            // Not contiguous, so that a rowid and a node number are not confused.
            (index * 7 - 50, [min_x, max_x, min_y, max_y])
        })
        .collect();
    let bytes = tc.draw(generators::integers::<usize>().min_value(52).max_value(400));
    let fill_factor = tc.draw(generators::floats::<f64>());

    let mut tables = Tables::default();
    let Ok(()) = rtree::pack_into(
        &entries,
        NodeSize::new(bytes).unwrap(),
        fill_factor,
        &mut tables,
    );

    let envelopes = by_key(entries);
    let (nodes, rowids, parents) = (
        by_key(tables.nodes),
        by_key(tables.rowids),
        by_key(tables.parents),
    );
    let depth = decode(&nodes[&1]).0;
    let mut pending = vec![(1_i64, depth, None::<[f32; 4]>)];
    let (mut leaf_cells, mut child_cells) = (0, 0);
    while let Some((nodeno, height, within)) = pending.pop() {
        let blob = &nodes[&nodeno];
        assert_eq!(blob.len(), bytes);
        let (_, cells) = decode(blob);
        assert!(4 + 24 * usize::from(u16::from_be_bytes([blob[2], blob[3]])) <= bytes);
        // A parent's cell is exactly the bounds of the node it points at.
        if within.is_some() {
            assert_eq!(rtree::node_bounds(blob).unwrap(), within);
        }
        for (id, bounds) in cells {
            assert!(bounds[0] <= bounds[1] && bounds[2] <= bounds[3]);
            if height == 0 {
                leaf_cells += 1;
                assert_eq!(rowids[&id], nodeno);
                assert!(rtree::entry_covers(bounds.map(f64::from), envelopes[&id]));
            } else {
                child_cells += 1;
                assert_eq!(parents[&id], nodeno);
                pending.push((id, height - 1, Some(bounds)));
            }
        }
    }
    assert_eq!(leaf_cells, envelopes.len());
    assert_eq!(leaf_cells, rowids.len());
    assert_eq!(child_cells, parents.len());
    assert_eq!(child_cells + 1, nodes.len());
}

/// Any bytes can be read as a node, because the blob comes from a file. A blob
/// that does not hold every cell its header counts is an error, and a node with
/// no cells has no bounds.
#[hegel::test]
fn node_bounds_reads_any_bytes(tc: hegel::TestCase) {
    let mut blob = tc.draw(generators::binary().max_size(200));
    // Most arbitrary counts are larger than the blob, so also draw small ones.
    if blob.len() >= 4 && tc.draw(generators::booleans()) {
        let count = tc.draw(generators::integers::<u8>().max_value(9));
        blob[2..4].copy_from_slice(&[0, count]);
    }
    let count = (blob.len() >= 4).then(|| usize::from(u16::from_be_bytes([blob[2], blob[3]])));
    let needed = count.map_or(4, |count| 4 + 24 * count);
    match rtree::node_bounds(&blob) {
        Ok(bounds) => {
            assert!(needed <= blob.len());
            assert_eq!(bounds.is_none(), count == Some(0));
        }
        Err(Error::TruncatedNode { expected, actual }) => {
            assert_eq!((expected, actual), (needed, blob.len()));
            assert!(actual < expected);
        }
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[test]
fn a_node_size_has_room_for_two_cells_and_a_countable_number() {
    assert_eq!(NodeSize::new(1228).unwrap().bytes(), 1228);
    for bytes in [52, 1_572_844] {
        assert!(NodeSize::new(bytes).is_ok(), "{bytes}");
    }
    for bytes in [0, 28, 51, 1_572_845] {
        let Err(Error::InvalidNodeSize(found)) = NodeSize::new(bytes) else {
            panic!("{bytes} was not rejected as a node size");
        };
        assert_eq!(found, bytes);
    }
}
