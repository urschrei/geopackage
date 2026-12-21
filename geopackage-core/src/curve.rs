//! XY envelopes computed directly from ISO WKB bytes, curve types included.
//!
//! [`crate::geometry::write_envelope`] computes an envelope by traversing a
//! geometry with the georust `wkb` reader, which cannot read the non-linear
//! types (`CIRCULARSTRING`, `COMPOUNDCURVE`, `CURVEPOLYGON`, `MULTICURVE`,
//! `MULTISURFACE`). This module walks the WKB structure itself, so curve
//! geometries get an envelope without waiting on upstream support.
//!
//! # Why the control points are not enough
//!
//! A circular arc bulges away from the chord between its endpoints, and can
//! bulge past its middle control point too. The bounding box of the three
//! points that define an arc can therefore be smaller than the arc's own. An
//! envelope that is too small causes incorrect query results: the GPB header
//! envelope and the rtree entry are both derived from it, and a reader that
//! trusts either will silently drop features that do intersect the query
//! window.
//!
//! [`arc_envelope`] therefore computes the exact box. The arc lies on the
//! circle through its three points, so its extremes in x and y are either the
//! endpoints or the points of that circle furthest along each axis. The chord
//! between the endpoints decides which of those four candidates the arc
//! actually reaches. PostGIS takes the same approach in
//! `lw_arc_calculate_gbox_cartesian_2d`, and GDAL computes the same box from
//! swept angles in `OGRCircularString::ExtendEnvelopeWithCircular`.
//!
//! # Planar by definition
//!
//! An arc is a circle in the coordinate space of the layer's CRS, even when
//! that CRS is geographic: three lon/lat points define a circle in degree
//! space, not a small circle on the ellipsoid. PostGIS and GDAL both interpret
//! arcs this way, and the GeoPackage rtree indexes the same space, so this
//! module does no geodesic arithmetic.
//!
//! # Tightness
//!
//! The returned box is the minimum bounding box, with no outward margin. The
//! rtree path widens it anyway. Rtree columns are 32-bit floats, and
//! `packed.rs` rounds each bound outward when narrowing, so a stored cell
//! always contains the `f64` box. Annex F.3 of the spec also tells clients to
//! expand query windows to absorb that rounding.

use crate::geometry::{GeometryError, XyBounds, XyzBounds};
use crate::gpb;
use crate::types::{GeometryType, GeometryTypeSet};

use geo_traits::Dimensions;

/// Maximum nesting depth of geometry containers, so a hostile body cannot
/// drive the recursive walk into a stack overflow. No writer nests this deeply
/// in practice.
pub(crate) const MAX_DEPTH: u32 = 32;

/// Relative tolerance below which three points count as collinear.
///
/// It applies to the cross product, which is twice the triangle's signed area,
/// scaled by the square of the largest coordinate offset. Below this
/// tolerance, cancellation error dominates the circumcentre, and treating the
/// arc as its chord is the correct limit. As the points straighten, the radius
/// diverges and the bulge past the control points falls to zero, so the error
/// the tolerance admits shrinks with it.
const COLLINEAR_TOLERANCE: f64 = 1e-14;

/// Returns the XY envelope of an ISO WKB body as
/// `[min_x, max_x, min_y, max_y]`, or `None` when the body has no finite
/// coordinate.
///
/// Handles every GeoPackage geometry type from Annex G, linear and non-linear,
/// and any XY/XYZ/XYM/XYZM variant. Circular arcs contribute their true extent
/// rather than the extent of their control points. Nested geometries declare
/// their own byte order and are read accordingly.
///
/// Non-finite coordinates are skipped, so the NaN empty-point convention
/// yields `None` rather than a NaN-valued box, matching
/// [`crate::geometry::GpbGeometry::xy_envelope`].
///
/// The body is the WKB that follows a GPB header, not the whole blob. Use
/// [`crate::gpb::body_offset`] to find it.
///
/// # Errors
///
/// [`GeometryError`] if the body is truncated, declares a type code that is
/// not a GeoPackage geometry type or is one of the abstract supertypes,
/// declares an SRID in a type code (EWKB), or nests containers deeper than 32.
/// A type code that gives Z or M by a high-bit flag is read; see
/// [`BodyScan::flagged_type_code`].
pub fn xy_envelope(wkb_body: &[u8]) -> Result<Option<[f64; 4]>, GeometryError> {
    Ok(scan(wkb_body)?.xy_envelope)
}

/// The result of one walk of an ISO WKB body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyScan {
    /// The envelope to write into a GPB header, on the same rule
    /// [`crate::geometry::write_envelope`] follows: [`gpb::Envelope::Xyz`] when
    /// the body has a Z and a coordinate whose X, Y and Z are all finite,
    /// otherwise [`gpb::Envelope::Xy`], and [`gpb::Envelope::None`] when it is
    /// empty. An M never widens it.
    pub envelope: gpb::Envelope,
    /// The same bounds as `envelope` in the flat form the rtree uses, or
    /// `None` when the body is empty.
    pub xy_envelope: Option<[f64; 4]>,
    /// Whether the body has no finite coordinate.
    pub empty: bool,
    /// The dimensions the body's type code declares, for checking against the
    /// column's `z` and `m` constraints.
    pub dimensions: Dimensions,
    /// How many bytes of the input the geometry occupies. If you copy the body
    /// into a blob, copy only this many bytes so that trailing bytes beyond the
    /// geometry are left out.
    pub len: usize,
    /// The non-linear types the body contains, at every nesting depth and
    /// including the body's own.
    ///
    /// Each of these needs a `gpkg_geom_<TYPE>` row for the column the body is
    /// written to (Annex F.1 Requirement 67). A container's own type does not
    /// imply its members' types, so a `MULTICURVE` containing
    /// `CIRCULARSTRING`s needs a row for each. The caller must register them,
    /// because this function sees a body, not a table.
    pub extension_types: GeometryTypeSet,
    /// The first type code in the body, at any nesting depth, that gives Z or
    /// M by a high-bit flag (`0x8000_0000` for Z, `0x4000_0000` for M, as in
    /// OGC 99-402 and EWKB) and not by the ISO offset. `None` when every code
    /// is ISO.
    ///
    /// A GPB body must be ISO WKB. Some writers put flagged codes in it all
    /// the same, and GDAL reads them, so the scan reads them too and reports
    /// them here. A write path must reject a body that has one.
    pub flagged_type_code: Option<u32>,
}

/// Walks an ISO WKB body once, returning everything the read and write paths
/// need from it.
///
/// [`xy_envelope`] calls this and keeps only the bounds.
///
/// # Errors
///
/// As [`xy_envelope`].
pub fn scan(wkb_body: &[u8]) -> Result<BodyScan, GeometryError> {
    let mut cursor = Cursor::new(wkb_body);
    let mut bounds = XyzBounds::new();
    let mut extension_types = GeometryTypeSet::new();
    let mut flagged_type_code = None;
    let dimensions = read_geometry(
        &mut cursor,
        &mut bounds,
        &mut extension_types,
        &mut flagged_type_code,
        0,
    )?;
    let len = cursor.offset;

    let Some([min_x, max_x, min_y, max_y]) = bounds.xy_bounds() else {
        return Ok(BodyScan {
            envelope: gpb::Envelope::None,
            xy_envelope: None,
            empty: true,
            dimensions,
            len,
            extension_types,
            flagged_type_code,
        });
    };
    let envelope = match bounds.z_bounds() {
        Some((min_z, max_z)) => gpb::Envelope::Xyz([min_x, max_x, min_y, max_y, min_z, max_z]),
        None => gpb::Envelope::Xy([min_x, max_x, min_y, max_y]),
    };
    Ok(BodyScan {
        envelope,
        xy_envelope: Some([min_x, max_x, min_y, max_y]),
        empty: false,
        dimensions,
        len,
        extension_types,
        flagged_type_code,
    })
}

/// Returns the geometry at the start of a WKB body with every type code in
/// ISO form, at every nesting depth.
///
/// A code that gives Z or M by a high-bit flag (see
/// [`BodyScan::flagged_type_code`]) becomes the ISO code for the same type and
/// dimensions. Everything else is copied unchanged, coordinates and byte
/// order included, so the result is the same geometry. Trailing bytes beyond
/// the geometry are left out, as for [`BodyScan::len`].
///
/// # Errors
///
/// As [`xy_envelope`].
pub fn to_iso_wkb(wkb_body: &[u8]) -> Result<Vec<u8>, GeometryError> {
    let mut cursor = Cursor::new(wkb_body);
    let mut out = Vec::with_capacity(wkb_body.len());
    copy_as_iso(&mut cursor, &mut out, 0)?;
    Ok(out)
}

/// Copies one WKB geometry from `cursor` to `out`, writing its type code, and
/// those of its members, in ISO form.
fn copy_as_iso(
    cursor: &mut Cursor<'_>,
    out: &mut Vec<u8>,
    depth: u32,
) -> Result<(), GeometryError> {
    if depth > MAX_DEPTH {
        return Err(GeometryError::NestingTooDeep);
    }
    let little_endian = cursor.read_byte_order()?;
    let code = cursor.read_u32(little_endian)?;
    let (base, coord) = decode_type(code)?;
    let iso = base + 1000 * u32::from(coord.has_z) + 2000 * u32::from(coord.has_m);
    out.push(u8::from(little_endian));
    out.extend_from_slice(&if little_endian {
        iso.to_le_bytes()
    } else {
        iso.to_be_bytes()
    });
    // The same structure `read_geometry` walks.
    match base {
        1 => out.extend_from_slice(cursor.take_coord_words(1, coord)?.as_flattened()),
        2 | 8 => copy_coords(cursor, out, little_endian, coord)?,
        3 => {
            for _ in 0..copy_count(cursor, out, little_endian)? {
                copy_coords(cursor, out, little_endian, coord)?;
            }
        }
        4..=7 | 9..=12 => {
            for _ in 0..copy_count(cursor, out, little_endian)? {
                copy_as_iso(cursor, out, depth + 1)?;
            }
        }
        _ => return Err(GeometryError::AbstractWkbType(code)),
    }
    Ok(())
}

/// Copies a count from `cursor` to `out`, and returns it.
fn copy_count(
    cursor: &mut Cursor<'_>,
    out: &mut Vec<u8>,
    little_endian: bool,
) -> Result<u32, GeometryError> {
    let count = cursor.read_u32(little_endian)?;
    out.extend_from_slice(&if little_endian {
        count.to_le_bytes()
    } else {
        count.to_be_bytes()
    });
    Ok(count)
}

/// Copies a counted coordinate sequence from `cursor` to `out`.
fn copy_coords(
    cursor: &mut Cursor<'_>,
    out: &mut Vec<u8>,
    little_endian: bool,
    coord: CoordLayout,
) -> Result<(), GeometryError> {
    let count = copy_count(cursor, out, little_endian)?;
    out.extend_from_slice(cursor.take_coord_words(count, coord)?.as_flattened());
    Ok(())
}

/// Returns the XY envelope of the circular arc that runs from `p0` through
/// `p1` to `p2`, or `None` when no control point is finite.
///
/// The three points are `[x, y]` pairs in the layer's own coordinate space.
/// The box covers the whole arc, not just the three points. The module
/// documentation explains why that distinction matters.
///
/// If the endpoints coincide (`p0 == p2`), the segment closes the circle and
/// the box is the circle's. If the points are collinear or coincident, no
/// circle passes through them and the box is the box of the points.
pub fn arc_envelope(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> Option<[f64; 4]> {
    let mut bounds = XyBounds::new();
    for [x, y] in [p0, p1, p2] {
        bounds.add(x, y);
    }
    for [x, y] in arc_extremes(p0, p1, p2).into_iter().flatten() {
        bounds.add(x, y);
    }
    bounds.finish()
}

/// Returns the points of the arc's circle furthest along each axis that the
/// arc itself reaches, in the order left, right, bottom, top.
///
/// Each is `None` when the arc stops short of that axis extreme. All four are
/// `None` when no circle passes through the control points. The arc is then
/// the chord, and the control points bound it on their own.
///
/// These are kept separate from the control points so that the walker can add
/// each coordinate's Z to the bounds but leave these extremes without one. An
/// extreme is an XY property of the circle, and its Z would have to be
/// interpolated.
fn arc_extremes(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> [Option<[f64; 2]>; 4] {
    let [x0, y0] = p0;
    let [x2, y2] = p2;

    let Some(([cx, cy], radius)) = arc_centre(p0, p1, p2) else {
        return [None; 4];
    };
    let candidates = [
        [cx - radius, cy],
        [cx + radius, cy],
        [cx, cy - radius],
        [cx, cy + radius],
    ];

    #[expect(
        clippy::float_cmp,
        reason = "the closed-circle convention is written as an identical point, so exact equality is the encoding being tested, not an approximation of one"
    )]
    let closes_the_circle = x0 == x2 && y0 == y2;
    if closes_the_circle {
        // Matched endpoints close the circle, so the arc reaches all four.
        return candidates.map(Some);
    }

    // The chord p0-p2 cuts the circle into two arcs, and p1 marks which one this
    // is. An extreme belongs to the arc exactly when it falls on p1's side of
    // that chord. An extreme lying on the chord itself is p0 or p2, which the
    // control points already cover, so only a matching sign adds anything.
    let interior = chord_side(p0, p2, p1);
    candidates.map(|candidate| (chord_side(p0, p2, candidate) == interior).then_some(candidate))
}

/// Returns the centre and radius of the circle through the three points, or
/// `None` when they are collinear, coincident, or not all finite.
///
/// Matched endpoints follow the closed-circle convention and are not a
/// degenerate case. `p0` and `p1` are then the ends of a diameter. This case
/// is handled before the collinearity test, because two coincident points are
/// collinear with anything and the circumcentre formula has nothing to work
/// with. The test is exact equality, not a tolerance. A writer closing an arc
/// emits the identical point, and no epsilon is meaningful in both degrees and
/// metres. Endpoints that are merely close take the general path, which still
/// handles a near-complete circle correctly.
fn arc_centre(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> Option<([f64; 2], f64)> {
    let [x0, y0] = p0;
    let [x1, y1] = p1;
    let [x2, y2] = p2;

    #[expect(
        clippy::float_cmp,
        reason = "the closed-circle convention is written as an identical point, so exact equality is the encoding being tested, not an approximation of one"
    )]
    let closes_the_circle = x0 == x2 && y0 == y2;
    if closes_the_circle {
        let centre = [x0 + (x1 - x0) / 2.0, y0 + (y1 - y0) / 2.0];
        let radius = (x1 - x0).hypot(y1 - y0) / 2.0;
        let [centre_x, centre_y] = centre;
        if !centre_x.is_finite() || !centre_y.is_finite() || !radius.is_finite() {
            return None;
        }
        return Some((centre, radius));
    }

    // Translate so p1 is the origin. The products below then combine coordinate
    // differences rather than the coordinates themselves, which keeps the
    // cancellation bounded for the large eastings and northings a projected CRS
    // produces.
    let (ax, ay) = (x0 - x1, y0 - y1);
    let (cx, cy) = (x2 - x1, y2 - y1);

    let cross = ax * cy - ay * cx;
    let scale = ax.abs().max(ay.abs()).max(cx.abs()).max(cy.abs());
    // A non-finite coordinate poisons the cross product, so the finiteness test
    // covers those inputs as well as an overflow in the product itself.
    if !cross.is_finite() || cross.abs() <= COLLINEAR_TOLERANCE * scale * scale {
        return None;
    }

    let a2 = ax * ax + ay * ay;
    let c2 = cx * cx + cy * cy;
    let denominator = 2.0 * cross;
    let ox = (cy * a2 - ay * c2) / denominator;
    let oy = (ax * c2 - cx * a2) / denominator;
    let radius = ox.hypot(oy);
    if !ox.is_finite() || !oy.is_finite() || !radius.is_finite() {
        return None;
    }

    Some(([x1 + ox, y1 + oy], radius))
}

/// Returns which side of the line through `a` and `b` the point `q` falls
/// on: `1`, `-1`, or `0` when it is on the line or a coordinate is not
/// finite.
fn chord_side(a: [f64; 2], b: [f64; 2], q: [f64; 2]) -> i8 {
    let [ax, ay] = a;
    let [bx, by] = b;
    let [qx, qy] = q;
    let cross = (bx - ax) * (qy - ay) - (by - ay) * (qx - ax);
    if cross > 0.0 {
        1
    } else if cross < 0.0 {
        -1
    } else {
        0
    }
}

/// Reads one WKB geometry, adding every coordinate in it to `bounds`.
///
/// Records the first type code that gives its dimensions by a high-bit flag in
/// `flagged_type_code`.
fn read_geometry(
    cursor: &mut Cursor<'_>,
    bounds: &mut XyzBounds,
    extension_types: &mut GeometryTypeSet,
    flagged_type_code: &mut Option<u32>,
    depth: u32,
) -> Result<Dimensions, GeometryError> {
    if depth > MAX_DEPTH {
        return Err(GeometryError::NestingTooDeep);
    }

    let little_endian = cursor.read_byte_order()?;
    let code = cursor.read_u32(little_endian)?;
    let (base, coord) = decode_type(code)?;
    if code & DIMENSION_FLAGS != 0 {
        flagged_type_code.get_or_insert(code);
    }

    // Recorded at every depth, so a container reports the types of its members
    // as well as its own. A body that turns out to be malformed is rejected
    // below and the set goes with it.
    if let Some(ty) = GeometryType::from_wkb_base(base).filter(|ty| ty.is_extension()) {
        extension_types.insert(ty);
    }

    match base {
        // Point: one coordinate, with no count in front of it.
        1 => {
            let ([x, y], z) = cursor.read_coord(little_endian, coord)?;
            bounds.add(x, y, z);
        }
        // LineString: a bare coordinate sequence.
        2 => read_coords(cursor, little_endian, coord, bounds)?,
        // Polygon: rings are bare coordinate sequences, unlike CurvePolygon's.
        3 => {
            let rings = cursor.read_u32(little_endian)?;
            for _ in 0..rings {
                read_coords(cursor, little_endian, coord, bounds)?;
            }
        }
        // CircularString: a coordinate sequence read as overlapping arc triples
        // (0,1,2), (2,3,4) and so on.
        8 => read_circular_string(cursor, little_endian, coord, bounds)?,
        // MultiPoint, MultiLineString, MultiPolygon, GeometryCollection,
        // CompoundCurve, CurvePolygon, MultiCurve, MultiSurface: a count
        // followed by that many complete WKB geometries, each with its own
        // byte order and type code.
        4..=7 | 9..=12 => {
            let count = cursor.read_u32(little_endian)?;
            for _ in 0..count {
                // A child's own dimensions do not override the container's.
                read_geometry(
                    cursor,
                    bounds,
                    extension_types,
                    flagged_type_code,
                    depth + 1,
                )?;
            }
        }
        // Geometry, Curve and Surface are abstract supertypes: a conformant
        // writer never emits one as a body.
        _ => return Err(GeometryError::AbstractWkbType(code)),
    }

    Ok(coord.dimensions)
}

/// Returns `true` if an ISO WKB body has a coordinate whose X and Y are both
/// finite, reading no further than the first one.
///
/// Agrees with [`scan`] on every body that `scan` reads: the result is the
/// negation of [`BodyScan::empty`]. It also accepts some bodies that `scan`
/// rejects, because it does not see a fault after the first finite coordinate.
/// The coordinate sequence that holds that coordinate must be complete.
///
/// # Errors
///
/// As [`xy_envelope`], for a fault before the first finite coordinate.
pub(crate) fn has_finite_coord(wkb_body: &[u8]) -> Result<bool, GeometryError> {
    find_finite_coord(&mut Cursor::new(wkb_body), 0)
}

/// Walks the structure that [`read_geometry`] walks, and stops at the first
/// finite coordinate.
fn find_finite_coord(cursor: &mut Cursor<'_>, depth: u32) -> Result<bool, GeometryError> {
    if depth > MAX_DEPTH {
        return Err(GeometryError::NestingTooDeep);
    }
    let little_endian = cursor.read_byte_order()?;
    let code = cursor.read_u32(little_endian)?;
    let (base, coord) = decode_type(code)?;
    match base {
        1 => {
            let ([x, y], _) = cursor.read_coord(little_endian, coord)?;
            Ok(x.is_finite() && y.is_finite())
        }
        2 | 8 => sequence_has_finite(cursor, little_endian, coord),
        3 => {
            for _ in 0..cursor.read_u32(little_endian)? {
                if sequence_has_finite(cursor, little_endian, coord)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        4..=7 | 9..=12 => {
            for _ in 0..cursor.read_u32(little_endian)? {
                if find_finite_coord(cursor, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Err(GeometryError::AbstractWkbType(code)),
    }
}

/// Reads a counted coordinate sequence, and returns `true` if a coordinate in
/// it is finite.
fn sequence_has_finite(
    cursor: &mut Cursor<'_>,
    little_endian: bool,
    coord: CoordLayout,
) -> Result<bool, GeometryError> {
    let count = cursor.read_u32(little_endian)?;
    let words = cursor.take_coord_words(count, coord)?;
    Ok(any_finite(words, little_endian, coord))
}

/// Returns `true` if X and Y are both finite in any coordinate of `words`.
fn any_finite(words: &[[u8; 8]], little_endian: bool, coord: CoordLayout) -> bool {
    let read = if little_endian {
        f64::from_le_bytes
    } else {
        f64::from_be_bytes
    };
    words.chunks_exact(coord.stride).any(|chunk| match chunk {
        &[x, y, ..] => read(x).is_finite() && read(y).is_finite(),
        _ => false,
    })
}

/// Reads a counted coordinate sequence into `bounds`.
///
/// The whole sequence is taken from the cursor in one step, with one bounds
/// check per sequence rather than several per coordinate. A loop monomorphised
/// over the byte order then folds it, which keeps the endianness decision
/// outside the loop. This is the hottest loop in the scanner, and this
/// structure lets the compiler unroll it.
fn read_coords(
    cursor: &mut Cursor<'_>,
    little_endian: bool,
    coord: CoordLayout,
    bounds: &mut XyzBounds,
) -> Result<(), GeometryError> {
    let count = cursor.read_u32(little_endian)?;
    let words = cursor.take_coord_words(count, coord)?;
    if little_endian {
        add_coords::<true>(words, coord, bounds);
    } else {
        add_coords::<false>(words, coord, bounds);
    }
    Ok(())
}

/// Word count at or above which [`add_coords`] folds with
/// [`XyzBounds::add_branchless`] rather than [`XyzBounds::add`].
///
/// The compiler can vectorise the branch-free fold, but the vectorised loop
/// has a setup cost that a short run never amortises, so the branchy fold is
/// faster there. 32 words is 16 XY coordinates. Small-feature data (buildings,
/// river segments) sits well under that, and the shapes that gain from
/// vectorisation (large polygons, long lines) sit far over it, so the exact
/// value is not critical.
const BRANCHLESS_MIN_WORDS: usize = 32;

/// Folds a coordinate region into `bounds`, choosing the fold form by the
/// region's length (see [`BRANCHLESS_MIN_WORDS`]).
fn add_coords<const LITTLE_ENDIAN: bool>(
    words: &[[u8; 8]],
    coord: CoordLayout,
    bounds: &mut XyzBounds,
) {
    if words.len() >= BRANCHLESS_MIN_WORDS {
        fold_coords::<LITTLE_ENDIAN>(words, coord, bounds, XyzBounds::add_branchless);
    } else {
        fold_coords::<LITTLE_ENDIAN>(words, coord, bounds, XyzBounds::add);
    }
}

/// Folds a coordinate region into `bounds` through `add`.
///
/// There is one loop per coordinate layout, so each iterates over fixed-size
/// arrays with no per-coordinate checks. An M ordinate is skipped, and a Z is
/// kept when the layout has one.
fn fold_coords<const LITTLE_ENDIAN: bool>(
    words: &[[u8; 8]],
    coord: CoordLayout,
    bounds: &mut XyzBounds,
    add: impl Fn(&mut XyzBounds, f64, f64, Option<f64>),
) {
    match (coord.stride, coord.has_z) {
        (3, true) => {
            let (chunks, _) = words.as_chunks::<3>();
            for &[x, y, z] in chunks {
                add(
                    bounds,
                    read_word::<LITTLE_ENDIAN>(x),
                    read_word::<LITTLE_ENDIAN>(y),
                    Some(read_word::<LITTLE_ENDIAN>(z)),
                );
            }
        }
        (3, false) => {
            let (chunks, _) = words.as_chunks::<3>();
            for &[x, y, _m] in chunks {
                add(
                    bounds,
                    read_word::<LITTLE_ENDIAN>(x),
                    read_word::<LITTLE_ENDIAN>(y),
                    None,
                );
            }
        }
        (4, _) => {
            let (chunks, _) = words.as_chunks::<4>();
            for &[x, y, z, _m] in chunks {
                add(
                    bounds,
                    read_word::<LITTLE_ENDIAN>(x),
                    read_word::<LITTLE_ENDIAN>(y),
                    Some(read_word::<LITTLE_ENDIAN>(z)),
                );
            }
        }
        // [`decode_type`] constructs no other layout, so what remains is the
        // XY stride of 2.
        _ => {
            let (chunks, _) = words.as_chunks::<2>();
            for &[x, y] in chunks {
                add(
                    bounds,
                    read_word::<LITTLE_ENDIAN>(x),
                    read_word::<LITTLE_ENDIAN>(y),
                    None,
                );
            }
        }
    }
}

/// Decodes one 8-byte word as an `f64` of the monomorphised byte order.
fn read_word<const LITTLE_ENDIAN: bool>(word: [u8; 8]) -> f64 {
    if LITTLE_ENDIAN {
        f64::from_le_bytes(word)
    } else {
        f64::from_be_bytes(word)
    }
}

/// Reads a counted coordinate sequence as a chain of circular arcs, adding
/// both the points and the extent each arc sweeps.
///
/// A well-formed CircularString has an odd count of at least three. A malformed
/// one still contributes its points. With an even count, the trailing pair is
/// added without an arc rather than rejected. This keeps the envelope
/// conservative instead of failing the write.
fn read_circular_string(
    cursor: &mut Cursor<'_>,
    little_endian: bool,
    coord: CoordLayout,
    bounds: &mut XyzBounds,
) -> Result<(), GeometryError> {
    let count = cursor.read_u32(little_endian)?;
    let words = cursor.take_coord_words(count, coord)?;
    let mut start: Option<[f64; 2]> = None;
    let mut middle: Option<[f64; 2]> = None;

    for chunk in words.chunks_exact(coord.stride) {
        // Every layout has a stride of at least 2, so this always binds; the
        // `else` is an unreachable, panic-free fallback. Endianness stays a
        // per-word branch here: the arc arithmetic below dominates this path.
        let &[xw, yw, ref rest @ ..] = chunk else {
            continue;
        };
        let x = if little_endian {
            f64::from_le_bytes(xw)
        } else {
            f64::from_be_bytes(xw)
        };
        let y = if little_endian {
            f64::from_le_bytes(yw)
        } else {
            f64::from_be_bytes(yw)
        };
        let z = coord.has_z.then(|| rest.first()).flatten().map(|&zw| {
            if little_endian {
                f64::from_le_bytes(zw)
            } else {
                f64::from_be_bytes(zw)
            }
        });
        let point = [x, y];
        bounds.add(x, y, z);
        match (start, middle) {
            (None, _) => start = Some(point),
            (Some(_), None) => middle = Some(point),
            (Some(from), Some(via)) => {
                // The extremes are XY properties of the circle, so they carry
                // no Z of their own.
                for [ex, ey] in arc_extremes(from, via, point).into_iter().flatten() {
                    bounds.add(ex, ey, None);
                }
                // The arc that ends here is the next arc's start.
                start = Some(point);
                middle = None;
            }
        }
    }

    Ok(())
}

/// How many `f64`s a coordinate occupies, and whether the third is a Z.
///
/// XYM shares its width with XYZ but has no Z, so the two cannot be told
/// apart by width alone.
#[derive(Debug, Clone, Copy)]
struct CoordLayout {
    stride: usize,
    has_z: bool,
    has_m: bool,
    dimensions: Dimensions,
}

/// The high-bit flag for Z in an OGC 99-402 or EWKB type code.
const Z_FLAG: u32 = 0x8000_0000;
/// The high-bit flag for M in an OGC 99-402 or EWKB type code.
const M_FLAG: u32 = 0x4000_0000;
/// The EWKB flag for an SRID that follows the type code.
const SRID_FLAG: u32 = 0x2000_0000;
/// The flags that give a type code's dimensions.
const DIMENSION_FLAGS: u32 = Z_FLAG | M_FLAG;

/// Splits a WKB type code into its base type and its coordinate layout.
///
/// ISO WKB adds 1000 for Z, 2000 for M and 3000 for ZM. OGC 99-402 and EWKB
/// set [`Z_FLAG`] and [`M_FLAG`] instead, which this also reads (see
/// [`BodyScan::flagged_type_code`]). A code with [`SRID_FLAG`] is rejected:
/// an SRID follows it, and a GPB body has none. A code with both a flag and
/// an ISO offset is rejected, because its dimensions are ambiguous.
fn decode_type(code: u32) -> Result<(u32, CoordLayout), GeometryError> {
    if code & SRID_FLAG != 0 {
        return Err(GeometryError::UnknownWkbType(code));
    }
    let (has_z, has_m, base) = if code & DIMENSION_FLAGS != 0 {
        let rest = code & !DIMENSION_FLAGS;
        if rest >= 1000 {
            return Err(GeometryError::UnknownWkbType(code));
        }
        (code & Z_FLAG != 0, code & M_FLAG != 0, rest)
    } else {
        match code / 1000 {
            0 => (false, false, code % 1000),
            1 => (true, false, code % 1000),
            2 => (false, true, code % 1000),
            3 => (true, true, code % 1000),
            _ => return Err(GeometryError::UnknownWkbType(code)),
        }
    };
    let coord = match (has_z, has_m) {
        (false, false) => CoordLayout {
            stride: 2,
            has_z: false,
            has_m: false,
            dimensions: Dimensions::Xy,
        },
        (true, false) => CoordLayout {
            stride: 3,
            has_z: true,
            has_m: false,
            dimensions: Dimensions::Xyz,
        },
        (false, true) => CoordLayout {
            stride: 3,
            has_z: false,
            has_m: true,
            dimensions: Dimensions::Xym,
        },
        (true, true) => CoordLayout {
            stride: 4,
            has_z: true,
            has_m: true,
            dimensions: Dimensions::Xyzm,
        },
    };
    if base == 0 || base > 14 {
        return Err(GeometryError::UnknownWkbType(code));
    }
    Ok((base, coord))
}

/// A forward-only reader over a WKB body.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    /// Consumes the one-byte order marker that opens every WKB geometry.
    fn read_byte_order(&mut self) -> Result<bool, GeometryError> {
        let offset = self.offset;
        match self.take(1)? {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => Err(GeometryError::InvalidByteOrder { offset }),
        }
    }

    fn read_u32(&mut self, little_endian: bool) -> Result<u32, GeometryError> {
        let &[b0, b1, b2, b3] = self.take(4)? else {
            return Err(GeometryError::TruncatedAt {
                offset: self.offset,
            });
        };
        let bytes = [b0, b1, b2, b3];
        Ok(if little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn read_f64(&mut self, little_endian: bool) -> Result<f64, GeometryError> {
        let &[b0, b1, b2, b3, b4, b5, b6, b7] = self.take(8)? else {
            return Err(GeometryError::TruncatedAt {
                offset: self.offset,
            });
        };
        let bytes = [b0, b1, b2, b3, b4, b5, b6, b7];
        Ok(if little_endian {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        })
    }

    /// Takes the region holding `count` coordinates of the given layout,
    /// returning it as 8-byte words.
    ///
    /// One truncation check covers the whole sequence, and it reports the
    /// region's start rather than the first missing double. A hostile count
    /// that cannot fit in memory fails the same check, because no remaining
    /// slice can satisfy it.
    fn take_coord_words(
        &mut self,
        count: u32,
        coord: CoordLayout,
    ) -> Result<&'a [[u8; 8]], GeometryError> {
        let len = (count as usize)
            .checked_mul(coord.stride)
            .and_then(|words| words.checked_mul(8))
            .ok_or(GeometryError::TruncatedAt {
                offset: self.offset,
            })?;
        let (words, remainder) = self.take(len)?.as_chunks::<8>();
        // `len` is a multiple of 8 by construction.
        debug_assert!(remainder.is_empty());
        Ok(words)
    }

    /// Reads one coordinate, keeping X, Y and any Z, and skipping an M.
    fn read_coord(
        &mut self,
        little_endian: bool,
        coord: CoordLayout,
    ) -> Result<([f64; 2], Option<f64>), GeometryError> {
        let x = self.read_f64(little_endian)?;
        let y = self.read_f64(little_endian)?;
        let z = if coord.stride >= 3 {
            let third = self.read_f64(little_endian)?;
            coord.has_z.then_some(third)
        } else {
            None
        };
        // Anything left is an M ordinate, which never bounds the envelope.
        let skipped = coord.stride.saturating_sub(3).saturating_mul(8);
        self.take(skipped)?;
        Ok(([x, y], z))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], GeometryError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(GeometryError::TruncatedAt {
                offset: self.offset,
            })?;
        let slice = self
            .bytes
            .get(self.offset..end)
            .ok_or(GeometryError::TruncatedAt {
                offset: self.offset,
            })?;
        self.offset = end;
        Ok(slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::f64::consts::PI;

    /// Asserts that two envelopes agree to within `tolerance` on every bound.
    #[track_caller]
    fn assert_envelope(actual: Option<[f64; 4]>, expected: [f64; 4], tolerance: f64) {
        let Some(actual) = actual else {
            panic!("expected an envelope, got None");
        };
        let [amin_x, amax_x, amin_y, amax_y] = actual;
        let [emin_x, emax_x, emin_y, emax_y] = expected;
        for (got, want, name) in [
            (amin_x, emin_x, "min_x"),
            (amax_x, emax_x, "max_x"),
            (amin_y, emin_y, "min_y"),
            (amax_y, emax_y, "max_y"),
        ] {
            assert!(
                (got - want).abs() <= tolerance,
                "{name}: got {got}, want {want} (tolerance {tolerance})"
            );
        }
    }

    /// The point of the circle at angle `t`.
    fn on_circle(centre: [f64; 2], radius: f64, t: f64) -> [f64; 2] {
        let [cx, cy] = centre;
        [cx + radius * t.cos(), cy + radius * t.sin()]
    }

    /// The three control points of the arc that starts at `start` and sweeps
    /// through `sweep` radians, with the middle point at the halfway angle.
    fn arc_controls(
        centre: [f64; 2],
        radius: f64,
        start: f64,
        sweep: f64,
    ) -> ([f64; 2], [f64; 2], [f64; 2]) {
        (
            on_circle(centre, radius, start),
            on_circle(centre, radius, start + sweep / 2.0),
            on_circle(centre, radius, start + sweep),
        )
    }

    /// A little-endian WKB geometry: byte order, type code, then the payload.
    fn wkb(code: u32, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![1u8];
        bytes.extend_from_slice(&code.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A counted little-endian XY coordinate sequence.
    fn coords(points: &[[f64; 2]]) -> Vec<u8> {
        let count = u32::try_from(points.len()).expect("test point count fits in u32");
        let mut bytes = count.to_le_bytes().to_vec();
        for [x, y] in points {
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
        }
        bytes
    }

    /// A counted sequence of already-encoded child geometries.
    fn children(parts: &[Vec<u8>]) -> Vec<u8> {
        let count = u32::try_from(parts.len()).expect("test child count fits in u32");
        let mut bytes = count.to_le_bytes().to_vec();
        for part in parts {
            bytes.extend_from_slice(part);
        }
        bytes
    }

    // --- the arc primitive ---

    #[test]
    fn upper_semicircle_reaches_its_top() {
        // The control points alone would give a box of height 1 only because the
        // middle point happens to sit at the apex; the width comes from the ends.
        let envelope = arc_envelope([-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]);
        assert_envelope(envelope, [-1.0, 1.0, 0.0, 1.0], 1e-12);
    }

    #[test]
    fn arc_bulges_past_its_control_points() {
        // A 350 degree sweep starting at 20 degrees, so the arc passes every
        // axis extreme while no control point sits on one. This is the case the
        // control-point box gets wrong on all four sides at once.
        let (p0, p1, p2) = arc_controls([0.0, 0.0], 1.0, PI / 9.0, 35.0 * PI / 18.0);
        let control_box = {
            let mut bounds = XyBounds::new();
            for [x, y] in [p0, p1, p2] {
                bounds.add(x, y);
            }
            bounds.finish().expect("control points are finite")
        };
        let envelope = arc_envelope(p0, p1, p2).expect("arc has an envelope");

        let [cmin_x, cmax_x, cmin_y, cmax_y] = control_box;
        let [amin_x, amax_x, amin_y, amax_y] = envelope;
        assert!(
            amin_x < cmin_x && amax_x > cmax_x && amin_y < cmin_y && amax_y > cmax_y,
            "arc box {envelope:?} should be strictly wider than the control box {control_box:?}"
        );
    }

    #[test]
    fn shallow_arc_reaching_no_extreme_stays_tight() {
        // 10 to 50 degrees: the arc crosses no axis, so its box is its endpoints.
        let (p0, p1, p2) = arc_controls([0.0, 0.0], 1.0, PI / 18.0, 2.0 * PI / 9.0);
        let expected = [
            (50.0_f64).to_radians().cos(),
            (10.0_f64).to_radians().cos(),
            (10.0_f64).to_radians().sin(),
            (50.0_f64).to_radians().sin(),
        ];
        assert_envelope(arc_envelope(p0, p1, p2), expected, 1e-12);
    }

    #[test]
    fn matched_endpoints_give_the_whole_circle() {
        let envelope = arc_envelope([1.0, 0.0], [-1.0, 0.0], [1.0, 0.0]);
        assert_envelope(envelope, [-1.0, 1.0, -1.0, 1.0], 1e-12);
    }

    #[test]
    fn collinear_points_bound_the_chord() {
        let envelope = arc_envelope([0.0, 0.0], [1.0, 1.0], [2.0, 2.0]);
        assert_envelope(envelope, [0.0, 2.0, 0.0, 2.0], 0.0);
    }

    #[test]
    fn coincident_points_bound_themselves() {
        let envelope = arc_envelope([5.0, 5.0], [5.0, 5.0], [5.0, 5.0]);
        assert_envelope(envelope, [5.0, 5.0, 5.0, 5.0], 0.0);
    }

    #[test]
    fn a_flat_arc_gives_up_less_than_the_rtree_rounds_away() {
        // A flat enough arc loses its apex: `cy + radius` cancels once the
        // radius dwarfs the sagitta, and further out `arc_centre` calls the
        // triple collinear. Either way the box can stop short of the true top.
        //
        // Sweeping the radius and the middle point's position together finds
        // the worst of it. Coordinates stay at chord scale while the centre
        // goes far away, so the shortfall is measured against the numbers
        // actually stored. The bound below is measured, not derived.
        let chord = 1000.0_f64;
        let half_chord = chord / 2.0;
        let mut worst_relative = 0.0_f64;

        for exponent in 4..30 {
            let radius = 10.0_f64.powi(exponent) * chord;
            // Stable forms: `radius - (radius^2 - h^2).sqrt()` cancels away
            // entirely once the radius dominates the half chord.
            let sagitta = half_chord * half_chord
                / (radius + (radius * radius - half_chord * half_chord).sqrt());

            for step in 1..100 {
                // The middle control point anywhere along the arc, including
                // close to an endpoint where it bounds almost nothing.
                let x1 = half_chord * (f64::from(step) / 50.0 - 1.0);
                let y1 = sagitta - x1 * x1 / (radius + (radius * radius - x1 * x1).sqrt());

                let p0 = [-half_chord, 0.0];
                let p1 = [x1, y1];
                let p2 = [half_chord, 0.0];
                let [_, _, _, max_y] = arc_envelope(p0, p1, p2).expect("control points are finite");

                // The apex is the top of the circle, and lies between p0 and p2.
                worst_relative = worst_relative.max((sagitta - max_y).max(0.0) / chord);
            }
        }

        // An f32 rtree bound at this coordinate scale is looser than this, so
        // the index absorbs the shortfall before it can hide a feature.
        let f32_step = f64::from(f32::EPSILON) * half_chord / chord;
        assert!(
            worst_relative < f32_step,
            "worst shortfall {worst_relative} of the coordinate scale, \
             against an f32 step of {f32_step}"
        );
    }

    #[test]
    fn nearly_collinear_arc_does_not_blow_up() {
        // A sagitta of one millimetre over a two-metre chord: the circle has a
        // radius of about 500 m, so a mishandled extreme would inflate the box
        // by hundreds of metres.
        let envelope = arc_envelope([0.0, 0.0], [1.0, 0.001], [2.0, 0.0]);
        assert_envelope(envelope, [0.0, 2.0, 0.0, 0.001], 1e-9);
    }

    #[test]
    fn non_finite_control_points_give_no_envelope() {
        let envelope = arc_envelope(
            [f64::NAN, f64::NAN],
            [f64::NAN, f64::NAN],
            [f64::NAN, f64::NAN],
        );
        assert!(envelope.is_none());
    }

    #[test]
    fn envelope_contains_a_dense_sample_of_every_arc() {
        // Sweeps up to just short of a full turn, from a range of start angles,
        // on a circle offset far from the origin so the translation in
        // `arc_centre` is exercised rather than incidentally cancelling.
        let centre = [412_345.0, 5_678_901.0];
        let radius = 1_234.5;
        for start_step in 0..12 {
            for sweep_step in 1..24 {
                let start = f64::from(start_step) * PI / 6.0;
                let sweep = f64::from(sweep_step) * (2.0 * PI - 0.05) / 24.0;
                let (p0, p1, p2) = arc_controls(centre, radius, start, sweep);
                let [min_x, max_x, min_y, max_y] =
                    arc_envelope(p0, p1, p2).expect("arc has an envelope");

                for sample in 0..=4096 {
                    let t = start + sweep * f64::from(sample) / 4096.0;
                    let [x, y] = on_circle(centre, radius, t);
                    assert!(
                        x >= min_x - 1e-6
                            && x <= max_x + 1e-6
                            && y >= min_y - 1e-6
                            && y <= max_y + 1e-6,
                        "sample ({x}, {y}) outside {:?} for start {start} sweep {sweep}",
                        [min_x, max_x, min_y, max_y]
                    );
                }
            }
        }
    }

    #[test]
    fn envelope_is_no_larger_than_a_dense_sample_needs() {
        let centre = [-3.5, 47.25];
        let radius = 2.75;
        for start_step in 0..12 {
            for sweep_step in 1..24 {
                let start = f64::from(start_step) * PI / 6.0;
                let sweep = f64::from(sweep_step) * (2.0 * PI - 0.05) / 24.0;
                let (p0, p1, p2) = arc_controls(centre, radius, start, sweep);
                let envelope = arc_envelope(p0, p1, p2);

                let mut sampled = XyBounds::new();
                for sample in 0..=4096 {
                    let t = start + sweep * f64::from(sample) / 4096.0;
                    let [x, y] = on_circle(centre, radius, t);
                    sampled.add(x, y);
                }
                let expected = sampled.finish().expect("samples are finite");
                // The sample misses each extreme by at most radius * step^2 / 8.
                assert_envelope(envelope, expected, 1e-5);
            }
        }
    }

    // --- the WKB walk ---

    #[test]
    fn reads_a_circular_string() {
        let body = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 1.0, 0.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn reads_a_chain_of_arcs() {
        // Upper half of the unit circle, then upper half of the circle centred
        // on (3, 0): five points, two arcs sharing the point (1, 0).
        let body = wkb(
            8,
            &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0], [3.0, 2.0], [5.0, 0.0]]),
        );
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 5.0, 0.0, 2.0],
            1e-12,
        );
    }

    #[test]
    fn reads_a_compound_curve_of_line_and_arc() {
        let line = wkb(2, &coords(&[[-3.0, -1.0], [-1.0, 0.0]]));
        let arc = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        let body = wkb(9, &children(&[line, arc]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-3.0, 1.0, -1.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn reads_a_curve_polygon_whose_rings_are_full_geometries() {
        // A CurvePolygon ring has its own byte order and type code, unlike
        // a Polygon's bare linear rings.
        let ring = wkb(8, &coords(&[[1.0, 0.0], [-1.0, 0.0], [1.0, 0.0]]));
        let body = wkb(10, &children(&[ring]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 1.0, -1.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn reads_polygon_rings_as_bare_sequences() {
        let mut payload = 1u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&coords(&[[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 0.0]]));
        let body = wkb(3, &payload);
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [0.0, 4.0, 0.0, 3.0],
            0.0,
        );
    }

    #[test]
    fn reads_a_multisurface_of_curve_polygons() {
        let ring = wkb(8, &coords(&[[1.0, 0.0], [-1.0, 0.0], [1.0, 0.0]]));
        let curve_polygon = wkb(10, &children(&[ring]));
        let body = wkb(12, &children(&[curve_polygon]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 1.0, -1.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn reads_a_geometry_collection_holding_a_curve() {
        let point = wkb(1, &{
            let mut b = 9.0_f64.to_le_bytes().to_vec();
            b.extend_from_slice(&9.0_f64.to_le_bytes());
            b
        });
        let arc = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        let body = wkb(7, &children(&[point, arc]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 9.0, 0.0, 9.0],
            1e-12,
        );
    }

    #[test]
    fn reads_a_big_endian_child_inside_a_little_endian_parent() {
        let mut arc = vec![0u8];
        arc.extend_from_slice(&8u32.to_be_bytes());
        arc.extend_from_slice(&3u32.to_be_bytes());
        for [x, y] in [[-1.0_f64, 0.0_f64], [0.0, 1.0], [1.0, 0.0]] {
            arc.extend_from_slice(&x.to_be_bytes());
            arc.extend_from_slice(&y.to_be_bytes());
        }
        let body = wkb(11, &children(&[arc]));
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 1.0, 0.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn skips_z_and_m_without_letting_them_widen_the_box() {
        // CIRCULARSTRING ZM: four f64s per coordinate, only two of which count.
        let mut payload = 3u32.to_le_bytes().to_vec();
        for ([x, y], z, m) in [
            ([-1.0_f64, 0.0_f64], 100.0_f64, -100.0_f64),
            ([0.0, 1.0], 200.0, -200.0),
            ([1.0, 0.0], 300.0, -300.0),
        ] {
            payload.extend_from_slice(&x.to_le_bytes());
            payload.extend_from_slice(&y.to_le_bytes());
            payload.extend_from_slice(&z.to_le_bytes());
            payload.extend_from_slice(&m.to_le_bytes());
        }
        let body = wkb(3008, &payload);
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 1.0, 0.0, 1.0],
            1e-12,
        );
    }

    #[test]
    fn a_z_body_gets_an_xyz_envelope_and_an_m_body_does_not() {
        // CIRCULARSTRING Z and CIRCULARSTRING M have the same coordinate width,
        // so only the type code says whether the third ordinate bounds anything.
        let points = [
            ([-1.0_f64, 0.0_f64], 5.0_f64),
            ([0.0, 1.0], 9.0),
            ([1.0, 0.0], 7.0),
        ];
        let payload = |third_written: bool| {
            let mut bytes = 3u32.to_le_bytes().to_vec();
            for ([x, y], third) in points {
                bytes.extend_from_slice(&x.to_le_bytes());
                bytes.extend_from_slice(&y.to_le_bytes());
                if third_written {
                    bytes.extend_from_slice(&third.to_le_bytes());
                }
            }
            bytes
        };

        let z = scan(&wkb(1008, &payload(true))).expect("valid body");
        assert!(!z.empty);
        assert_eq!(z.dimensions, Dimensions::Xyz);
        assert_eq!(
            z.envelope,
            gpb::Envelope::Xyz([-1.0, 1.0, 0.0, 1.0, 5.0, 9.0])
        );

        let m = scan(&wkb(2008, &payload(true))).expect("valid body");
        assert!(!m.empty);
        assert_eq!(m.dimensions, Dimensions::Xym);
        assert_eq!(m.envelope, gpb::Envelope::Xy([-1.0, 1.0, 0.0, 1.0]));
    }

    #[test]
    fn an_empty_curve_body_is_reported_empty_by_the_write_path() {
        let scanned = scan(&wkb(8, &coords(&[]))).expect("valid body");
        assert_eq!(scanned.envelope, gpb::Envelope::None);
        assert_eq!(scanned.xy_envelope, None);
        assert!(scanned.empty);
    }

    #[test]
    fn a_scan_reports_the_geometry_extent_without_trailing_bytes() {
        let mut body = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        let extent = body.len();
        body.extend_from_slice(b"trailing rubbish");
        assert_eq!(scan(&body).expect("valid body").len, extent);
    }

    #[test]
    fn encoding_a_curve_body_sets_the_extended_flag_and_a_true_envelope() {
        use crate::geometry::encode_gpb_from_wkb;

        let body = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        let encoded = encode_gpb_from_wkb(&body, 4326).expect("valid curve body");

        let (header, offset) = gpb::parse_header(&encoded.blob).expect("valid header");
        assert!(header.extended, "Annex F.1 requires the extended flag");
        assert!(!header.empty);
        // The apex is the arc's, not the middle control point's, so the header
        // envelope is one a reader can trust.
        assert_eq!(
            header.envelope,
            gpb::Envelope::Xy([-1.0, 1.0, 0.0, 1.0]),
            "header envelope should bound the arc"
        );
        assert_eq!(encoded.xy_envelope, Some([-1.0, 1.0, 0.0, 1.0]));
        assert_eq!(encoded.dimensions, Dimensions::Xy);
        assert_eq!(
            encoded.blob.get(offset..),
            Some(body.as_slice()),
            "the body should be copied through unchanged"
        );
    }

    #[test]
    fn an_empty_point_has_no_envelope() {
        let mut payload = f64::NAN.to_le_bytes().to_vec();
        payload.extend_from_slice(&f64::NAN.to_le_bytes());
        let body = wkb(1, &payload);
        assert!(xy_envelope(&body).expect("valid body").is_none());
    }

    #[test]
    fn an_even_point_count_still_bounds_its_points() {
        // Malformed: a CircularString needs an odd count. The trailing point is
        // kept rather than the whole geometry rejected.
        let body = wkb(
            8,
            &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0], [7.0, 7.0]]),
        );
        assert_envelope(
            xy_envelope(&body).expect("valid body"),
            [-1.0, 7.0, 0.0, 7.0],
            1e-12,
        );
    }

    #[test]
    fn a_truncated_body_is_an_error() {
        let full = wkb(8, &coords(&[[-1.0, 0.0], [0.0, 1.0], [1.0, 0.0]]));
        let truncated = full
            .get(..full.len() - 8)
            .expect("body is longer than 8 bytes");
        assert!(matches!(
            xy_envelope(truncated),
            Err(GeometryError::TruncatedAt { .. })
        ));
    }

    #[test]
    fn a_count_larger_than_the_body_is_an_error() {
        let mut payload = u32::MAX.to_le_bytes().to_vec();
        payload.extend_from_slice(&0.0_f64.to_le_bytes());
        payload.extend_from_slice(&0.0_f64.to_le_bytes());
        let body = wkb(8, &payload);
        assert!(matches!(
            xy_envelope(&body),
            Err(GeometryError::TruncatedAt { .. })
        ));
    }

    #[test]
    fn an_abstract_supertype_is_rejected() {
        let body = wkb(13, &coords(&[[0.0, 0.0]]));
        assert!(matches!(
            xy_envelope(&body),
            Err(GeometryError::AbstractWkbType(13))
        ));
    }

    #[test]
    fn a_high_bit_z_flag_is_read_and_reported() {
        let mut z = 1.0_f64.to_le_bytes().to_vec();
        z.extend_from_slice(&2.0_f64.to_le_bytes());
        z.extend_from_slice(&9.0_f64.to_le_bytes());
        let body = wkb(Z_FLAG | 1, &z);
        let scan = scan(&body).unwrap();
        assert_eq!(scan.xy_envelope, Some([1.0, 1.0, 2.0, 2.0]));
        assert_eq!(scan.dimensions, Dimensions::Xyz);
        assert_eq!(scan.flagged_type_code, Some(Z_FLAG | 1));
        assert_eq!(scan.len, body.len());
    }

    #[test]
    fn a_flagged_member_of_an_iso_container_is_reported() {
        // An ISO MultiPolygonZ whose polygon gives its Z by the flag: the
        // layout one Esri writer produces.
        let mut ring = 4u32.to_le_bytes().to_vec();
        for [x, y] in [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [0.0, 0.0]] {
            for v in [x, y, 5.0_f64] {
                ring.extend_from_slice(&v.to_le_bytes());
            }
        }
        let mut polygon_payload = 1u32.to_le_bytes().to_vec();
        polygon_payload.extend_from_slice(&ring);
        let polygon = wkb(Z_FLAG | 3, &polygon_payload);
        let body = wkb(1006, &children(&[polygon]));
        let scan = scan(&body).unwrap();
        assert_eq!(scan.xy_envelope, Some([0.0, 3.0, 0.0, 2.0]));
        assert_eq!(scan.dimensions, Dimensions::Xyz);
        assert_eq!(scan.flagged_type_code, Some(Z_FLAG | 3));
        assert_eq!(scan.len, body.len());
    }

    #[test]
    fn an_iso_body_reports_no_flagged_code() {
        let body = wkb(1, &coords(&[[0.0, 0.0]]));
        assert_eq!(scan(&body).unwrap().flagged_type_code, None);
    }

    #[test]
    fn an_srid_flag_or_a_flag_with_an_iso_offset_is_rejected() {
        // An SRID would follow the code, and a flag beside an ISO offset gives
        // two answers for the dimensions.
        for code in [
            SRID_FLAG | 1,
            Z_FLAG | SRID_FLAG | 1,
            Z_FLAG | 1001,
            M_FLAG | 2001,
        ] {
            let body = wkb(code, &coords(&[[0.0, 0.0]]));
            assert!(
                matches!(xy_envelope(&body), Err(GeometryError::UnknownWkbType(c)) if c == code),
                "{code:#x}"
            );
        }
    }

    /// A polygon body: one ring of `points`, each with a Z of 5.
    fn polygon_z(code: u32, points: &[[f64; 2]], little_endian: bool) -> Vec<u8> {
        let word = |v: u32| {
            if little_endian {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut body = vec![u8::from(little_endian)];
        body.extend_from_slice(&word(code));
        body.extend_from_slice(&word(1));
        body.extend_from_slice(&word(u32::try_from(points.len()).unwrap()));
        for [x, y] in points {
            for v in [*x, *y, 5.0] {
                body.extend_from_slice(&if little_endian {
                    v.to_le_bytes()
                } else {
                    v.to_be_bytes()
                });
            }
        }
        body
    }

    const RING: [[f64; 2]; 4] = [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [0.0, 0.0]];

    #[test]
    fn to_iso_wkb_rewrites_flagged_codes_at_every_depth() {
        // A big-endian flagged member inside a little-endian ISO container.
        let flagged = polygon_z(Z_FLAG | 3, &RING, false);
        let body = wkb(1006, &children(&[flagged]));
        let iso = to_iso_wkb(&body).unwrap();
        let expected = wkb(1006, &children(&[polygon_z(1003, &RING, false)]));
        assert_eq!(iso, expected);
        let (before, after) = (scan(&body).unwrap(), scan(&iso).unwrap());
        assert_eq!(after.flagged_type_code, None);
        assert_eq!(after.envelope, before.envelope);
        assert_eq!(after.dimensions, before.dimensions);
    }

    #[test]
    fn to_iso_wkb_maps_each_flag_to_its_offset() {
        for (flags, offset, stride) in [
            (Z_FLAG, 1000, 3),
            (M_FLAG, 2000, 3),
            (Z_FLAG | M_FLAG, 3000, 4),
        ] {
            let payload = vec![0u8; 8 * stride];
            let iso = to_iso_wkb(&wkb(flags | 1, &payload)).unwrap();
            assert_eq!(iso, wkb(offset + 1, &payload), "{flags:#x}");
        }
    }

    #[test]
    fn to_iso_wkb_copies_an_iso_body_and_drops_trailing_bytes() {
        let body = wkb(1006, &children(&[polygon_z(1003, &RING, true)]));
        assert_eq!(to_iso_wkb(&body).unwrap(), body);
        let mut padded = body.clone();
        padded.extend_from_slice(&[0xAA; 7]);
        assert_eq!(to_iso_wkb(&padded).unwrap(), body);
    }

    #[test]
    fn to_iso_wkb_rejects_what_the_scan_rejects() {
        let srid = wkb(Z_FLAG | SRID_FLAG | 1, &[0u8; 28]);
        assert!(matches!(
            to_iso_wkb(&srid),
            Err(GeometryError::UnknownWkbType(_))
        ));
        let truncated = polygon_z(Z_FLAG | 3, &RING, true);
        to_iso_wkb(&truncated[..truncated.len() - 1]).unwrap_err();
    }

    #[test]
    fn an_invalid_byte_order_marker_is_an_error() {
        let mut body = vec![7u8];
        body.extend_from_slice(&8u32.to_le_bytes());
        assert!(matches!(
            xy_envelope(&body),
            Err(GeometryError::InvalidByteOrder { .. })
        ));
    }

    #[test]
    fn nesting_past_the_limit_is_an_error_not_a_stack_overflow() {
        let mut body = wkb(1, &{
            let mut b = 0.0_f64.to_le_bytes().to_vec();
            b.extend_from_slice(&0.0_f64.to_le_bytes());
            b
        });
        for _ in 0..(MAX_DEPTH + 2) {
            body = wkb(7, &children(&[body]));
        }
        assert!(matches!(
            xy_envelope(&body),
            Err(GeometryError::NestingTooDeep)
        ));
    }
}
