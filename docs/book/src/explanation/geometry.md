# Geometry storage: GPB, WKB, and curve types

A GeoPackage stores each geometry as a blob in an ordinary SQLite column, in an
encoding the spec calls GeoPackage Binary, or GPB. A GPB blob is a small header
followed by a body in ISO Well-Known Binary (WKB). This layout, and WKB's
support for curves, determine how the library reads and writes geometry.

## The blob

The header is eight bytes: the magic `GP`, a version byte, a flags byte, and a
32-bit `srs_id`. The flags byte records the byte order of the header and
envelope, an envelope indicator, an empty-geometry flag, and an extended-GPB
flag. After the header comes an optional envelope of four, six or eight
doubles depending on the indicator, and after that the WKB body, which
declares its own byte order and includes its own type code.

The envelope is optional in the format, but this library always writes one: XY,
or XYZ when the geometry has a Z. It does this for write throughput. The spec's
RTree triggers call the `ST_MinX` family of functions four times per row. These
functions can answer from a header envelope in constant time, and otherwise
have to traverse the WKB body. The envelope adds 32 bytes per row (48 with Z)
and saves a traversal on every insert.

Points get an envelope too. For blobs that lack one, the library computes the
bounds from the WKB body.

## Reading without materialising

A geometry read from a row is a lazy wrapper, which pairs the parsed header
with the WKB body that follows it. The body is read through the georust `wkb`
crate, and the wrapper implements `geo_traits::GeometryTrait` by delegating to
it.

Algorithms written against `geo_traits` read coordinates directly from the
stored bytes. The write path accepts any `impl GeometryTrait<T = f64>`.
Conversion to `geo-types` is a default feature, and happens on request.

Two things allocate: each row's blob, copied out of SQLite, and the new blob
the writer serialises.

Parsing arbitrary bytes never panics. A malformed header, a truncated body, or
a type the reader cannot handle all produce a typed error.

## Bytes in, bytes out

You can also pass WKB bytes to the writer. They are copied unchanged, under a
new header.

## What the traits cannot represent

The GeoPackage geometry vocabulary in Annex G includes five non-linear types:
`CIRCULARSTRING`, `COMPOUNDCURVE`, `CURVEPOLYGON`, `MULTICURVE` and
`MULTISURFACE`. Their defining feature is the circular arc, which is given by
three points. The first and last are the arc's ends, and the middle one fixes
the circle the arc lies on.

`geo-traits` and `geo-types` represent only sequences of coordinates.
Approximating an arc as a linestring loses information.

The library handles non-linear types as bytes. You can write, index and query
them, and read back the stored WKB. Requesting a geometry object fails. To move
geometry between files, use the byte path, which preserves curves.

## Why an arc's envelope has to be exact

Indexing and querying a curve by extent requires an envelope, and that envelope
must be computed from the arc itself.

A circular arc bulges away from the chord joining its endpoints, and may bulge
past its middle control point too. The bounding box of the three control points
can therefore be strictly smaller than the arc's own. If the envelope is too
small, readers silently drop features that intersect the query window.

The exact box can be computed in closed form. The arc lies on a circle through
the three points, so its extremes in x and y are either the endpoints or the
points of that circle furthest along each axis. The chord between the
endpoints decides which of those four points the arc reaches.

A degenerate case explains why the arithmetic uses a tolerance. As the three
points approach collinearity, cancellation error dominates the circumcentre and
the radius diverges. In that limit the arc is treated as its chord. As the
points straighten, the bulge past them falls to zero, so the error the
tolerance admits shrinks with it.

## Arcs are planar by definition

An arc is a circle in the coordinate space of the layer's CRS, including when
that CRS is geographic. Three longitude and latitude points define a circle in
degree space.

The RTree indexes the same degree space, so envelopes use planar arithmetic.

## Tight envelopes, and where slack is added

The computed box is the minimum bounding box. Slack is added later, in the
index, where it can be reasoned about. RTree columns are 32-bit floats, so each
bound is rounded outward when it is narrowed. A stored cell therefore contains
the `f64` box it was derived from, with two exceptions in an index written by
SQLite before 3.54.1. A coordinate beyond the `f32` range becomes an infinite bound on its
own side, so a point at y = 1e39 has a cell from +inf to +inf. A coordinate in
the `f32` subnormal range becomes the nearest `f32`, which can be inward by
less than one `f32` step. `features_in` widens its query box by one `f32` step
outward, so it still selects both. Annex F.3 of the spec also tells clients to
expand query windows to absorb exactly that rounding.

## Two envelope walkers

There are two envelope computations. Linear types go through the `wkb` reader.
Curves are walked byte by byte, for every Annex G type and every XY, XYZ, XYM
and XYZM variant.

The curve walker skips non-finite coordinates, caps nesting at 32 containers
and allocates nothing, so hostile bodies fail immediately.

A core type with a non-linear member, such as a `GEOMETRYCOLLECTION` containing
a `CIRCULARSTRING`, produces a distinct error.

## See also

- [How to copy features between files without decoding geometry](../how-to/copy-features.md)
