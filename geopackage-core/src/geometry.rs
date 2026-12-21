//! Lazy geometry wrapper over a GeoPackage Binary (GPB) blob.
//!
//! A [`GpbGeometry`] pairs a parsed GPB header (see [`crate::gpb`]) with the
//! ISO WKB body that follows it. The georust [`wkb`] crate reads the body:
//! [`GpbGeometry`] implements [`geo_traits::GeometryTrait`] by delegating to
//! [`wkb::reader::Wkb`], so you can traverse coordinates without materialising
//! an owned geometry. When the `geo-types` feature is enabled, you can convert
//! to `geo-types` with [`GpbGeometry::to_geo`].
//!
//! This wrapper and the envelope traversal below live in `geopackage-core`
//! rather than the container crate, which keeps the fuzz workspace free of the
//! SQLite dependency. The intended long-term home is an upstreamed `gpb`
//! feature in georust `wkb` itself.
//!
//! Parsing arbitrary bytes never panics. A malformed header, a truncated body,
//! or a geometry type the `wkb` crate cannot read all yield a
//! [`GeometryError`].

use crate::gpb::{self, GpbHeader};
use crate::types::{GeometryType, GeometryTypeSet};

use geo_traits::{
    CoordTrait, Dimensions, GeometryTrait, LineStringTrait, LineTrait, MultiLineStringTrait,
    MultiPointTrait, MultiPolygonTrait, PointTrait, PolygonTrait, RectTrait, TriangleTrait,
};
use geo_traits::{GeometryCollectionTrait, GeometryType as GtGeometryType};
use wkb::Endianness;
use wkb::reader::{
    GeometryCollection, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon, Wkb,
};
use wkb::writer::{WriteOptions, geometry_wkb_size, write_geometry};

/// A GeoPackage geometry: a parsed GPB header plus its ISO WKB body.
///
/// Construct one with [`GpbGeometry::parse`]. The wrapper borrows the source
/// blob. The underlying `wkb` reader makes a single validating pass on
/// construction, so coordinate access is constant-time, but not zero-copy.
#[derive(Debug, Clone)]
pub struct GpbGeometry<'a> {
    header: GpbHeader,
    body: &'a [u8],
    wkb: Wkb<'a>,
}

impl<'a> GpbGeometry<'a> {
    /// Parses a complete GPB blob: the header, then the ISO WKB body.
    ///
    /// Never panics on arbitrary input.
    ///
    /// # Errors
    ///
    /// [`GeometryError`] for a malformed header, a truncated or malformed
    /// body, or a geometry type the `wkb` crate cannot read.
    #[hotpath::measure(label = "GpbGeometry::parse")]
    pub fn parse(blob: &'a [u8]) -> Result<Self, GeometryError> {
        let (header, offset) = gpb::parse_header(blob)?;
        // `parse_header` guarantees `offset <= blob.len()`; `get` keeps this
        // panic-free, and an (impossible) out-of-range offset yields an empty
        // body that `Wkb::try_new` rejects as a typed error rather than a panic.
        let body = blob.get(offset..).unwrap_or_default();
        let wkb = Wkb::try_new(body)?;
        Ok(Self { header, body, wkb })
    }

    /// Returns the parsed GPB header.
    pub fn header(&self) -> &GpbHeader {
        &self.header
    }

    /// Returns the raw ISO WKB body slice (everything after the GPB header).
    ///
    /// The slice may include trailing bytes beyond the geometry. Use
    /// [`GpbGeometry::wkb`] and [`wkb::reader::Wkb::buf`] for the exact
    /// geometry extent.
    pub fn wkb_body(&self) -> &'a [u8] {
        self.body
    }

    /// Returns the parsed `wkb` reader for the body.
    pub fn wkb(&self) -> &Wkb<'a> {
        &self.wkb
    }

    /// Converts to an owned [`geo_types::Geometry`].
    ///
    /// Returns `None` for a geometry `geo-types` cannot represent (an empty
    /// point). Only the X and Y dimensions are kept; any Z or M values in the
    /// body are dropped.
    #[cfg(feature = "geo-types")]
    pub fn to_geo(&self) -> Option<geo_types::Geometry<f64>> {
        use geo_traits::to_geo::ToGeoGeometry;
        self.wkb.try_to_geometry()
    }

    /// Returns the XY bounding box `[min_x, max_x, min_y, max_y]` computed by
    /// walking the WKB body, or `None` when the geometry has no finite
    /// coordinate (an empty geometry).
    ///
    /// The `ST_*` SQL functions use [`blob_xy_envelope`] instead, which also
    /// reads the curve types. The walk here goes through the `geo-traits`
    /// interface, so it handles every geometry type the `wkb` crate can read,
    /// in either byte order and with any Z/M dimensions. Only X and Y bound
    /// the box; Z and M are ignored. Non-finite coordinates, such as the NaN
    /// empty-point convention or malformed values, do not contribute to the
    /// box.
    pub fn xy_envelope(&self) -> Option<[f64; 4]> {
        let mut bounds = XyBounds::new();
        visit_coords(&self.wkb, &mut |x, y, _| bounds.add(x, y));
        bounds.finish()
    }

    /// Returns `true` if this geometry is empty.
    ///
    /// A geometry is empty when the header's empty flag is set, or when the
    /// body has no finite coordinate. That covers an empty point (the all-NaN
    /// convention), an empty linestring/polygon/multi-geometry, and an empty
    /// geometry collection.
    pub fn is_empty(&self) -> bool {
        self.header.empty || self.xy_envelope().is_none()
    }

    /// Returns the geometry type of the WKB body, as a [`GeometryType`].
    ///
    /// This reflects what the `wkb` crate parsed, so it is one of the seven
    /// linear types, or [`GeometryType::Geometry`] for a type a later `wkb`
    /// release learns to read. To classify a body whose type the `wkb` crate
    /// cannot read (a curve type), read the raw discriminator with
    /// [`wkb_geometry_type`] instead.
    pub fn geometry_type(&self) -> GeometryType {
        use wkb::reader::GeometryType as WkbType;
        match self.wkb.geometry_type() {
            WkbType::Point => GeometryType::Point,
            WkbType::LineString => GeometryType::LineString,
            WkbType::Polygon => GeometryType::Polygon,
            WkbType::MultiPoint => GeometryType::MultiPoint,
            WkbType::MultiLineString => GeometryType::MultiLineString,
            WkbType::MultiPolygon => GeometryType::MultiPolygon,
            WkbType::GeometryCollection => GeometryType::GeometryCollection,
            // `wkb::reader::GeometryType` is `#[non_exhaustive]`; a future
            // variant would be a type `wkb` newly learned to read. Report it
            // as the `GEOMETRY` supertype until this mapping is extended.
            _ => GeometryType::Geometry,
        }
    }

    /// Returns `true` if this geometry's type satisfies a column `declared`
    /// as a given [`GeometryType`], per [`geometry_type_matches`].
    pub fn matches_declared(&self, declared: GeometryType) -> bool {
        geometry_type_matches(self.geometry_type(), declared)
    }
}

impl<'a> GeometryTrait for GpbGeometry<'a> {
    type T = f64;
    type PointType<'b>
        = Point<'a>
    where
        Self: 'b;
    type LineStringType<'b>
        = LineString<'a>
    where
        Self: 'b;
    type PolygonType<'b>
        = Polygon<'a>
    where
        Self: 'b;
    type MultiPointType<'b>
        = MultiPoint<'a>
    where
        Self: 'b;
    type MultiLineStringType<'b>
        = MultiLineString<'a>
    where
        Self: 'b;
    type MultiPolygonType<'b>
        = MultiPolygon<'a>
    where
        Self: 'b;
    type GeometryCollectionType<'b>
        = GeometryCollection<'a>
    where
        Self: 'b;
    type RectType<'b>
        = geo_traits::UnimplementedRect<f64>
    where
        Self: 'b;
    type TriangleType<'b>
        = geo_traits::UnimplementedTriangle<f64>
    where
        Self: 'b;
    type LineType<'b>
        = geo_traits::UnimplementedLine<f64>
    where
        Self: 'b;

    fn dim(&self) -> Dimensions {
        self.wkb.dim()
    }

    fn as_type(
        &self,
    ) -> geo_traits::GeometryType<
        '_,
        Self::PointType<'_>,
        Self::LineStringType<'_>,
        Self::PolygonType<'_>,
        Self::MultiPointType<'_>,
        Self::MultiLineStringType<'_>,
        Self::MultiPolygonType<'_>,
        Self::GeometryCollectionType<'_>,
        Self::RectType<'_>,
        Self::TriangleType<'_>,
        Self::LineType<'_>,
    > {
        self.wkb.as_type()
    }
}

/// Errors from constructing or reading a [`GpbGeometry`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GeometryError {
    /// The GPB header could not be parsed.
    #[error(transparent)]
    Header(#[from] gpb::GpbError),
    /// The ISO WKB body could not be read. This covers structurally malformed
    /// bodies and the non-linear curve types (`CIRCULARSTRING`,
    /// `CURVEPOLYGON`, …) that the `wkb` crate does not yet support.
    ///
    /// Code that reads a body through the `wkb` reader, such as
    /// [`GpbGeometry`], returns this variant. [`encode_gpb_from_wkb`] reads
    /// bodies with [`crate::curve`] instead, and reports structural problems
    /// with that scanner's variants.
    #[error("WKB body is unreadable (unsupported curve type or malformed geometry)")]
    Body(#[from] wkb::error::WkbError),
    /// A body of a core type that contains a non-linear member, such as a
    /// `GEOMETRYCOLLECTION` containing a `CIRCULARSTRING`.
    ///
    /// The byte scanner can read such a body. Reading it back as a geometry
    /// goes through the `wkb` reader, which is chosen by the body's own type
    /// code and cannot read the member. Writing one would produce a blob that
    /// this crate's own read path cannot return, so the write path rejects it.
    #[error(
        "a {container} containing a {member} cannot be written: a non-linear geometry is writable only as a body's own type"
    )]
    NonLinearMember {
        /// The body's own type.
        container: GeometryType,
        /// The first non-linear type found inside it.
        member: GeometryType,
    },
    /// A polygon, at any depth, with interior rings and an empty exterior
    /// ring.
    ///
    /// The `wkb` writer (0.9) writes the ring count of such a polygon as zero
    /// and then writes the interior rings. A reader then returns an empty
    /// polygon, and the envelope, which includes the interior rings,
    /// contradicts the body. [`encode_gpb`] rejects the geometry rather than
    /// write that body.
    #[error("a polygon has interior rings but an empty exterior ring, which cannot be encoded")]
    InteriorRingsWithoutExterior,
    /// The WKB body was too short to contain the one-byte order marker and
    /// four-byte geometry type code.
    #[error("WKB body truncated: need at least 5 bytes for the geometry type code")]
    TruncatedWkb,
    /// The WKB geometry type code is not one of the GeoPackage geometry types
    /// (Annex G).
    #[error("unknown WKB geometry type code {0}")]
    UnknownWkbType(u32),
    /// The WKB body declares one of the abstract supertypes (`GEOMETRY`,
    /// `CURVE`, `SURFACE`), which cannot be instantiated and so cannot appear
    /// as a body.
    #[error("WKB geometry type code {0} is an abstract supertype and has no encoding")]
    AbstractWkbType(u32),
    /// The WKB body ended before a count, coordinate, or nested geometry its
    /// structure requires.
    #[error("WKB body truncated at byte {offset}")]
    TruncatedAt {
        /// Byte offset into the body at which the read ran out of bytes.
        offset: usize,
    },
    /// A WKB geometry opened with a byte-order marker that is neither 0 (big
    /// endian) nor 1 (little endian).
    #[error("invalid WKB byte order marker at byte {offset}")]
    InvalidByteOrder {
        /// Byte offset into the body of the offending marker.
        offset: usize,
    },
    /// Nested geometry containers exceeded the walk's depth limit of 32
    /// levels below the body's own geometry.
    ///
    /// [`encode_gpb`] returns it too, for a geometry nested deeper than the
    /// walk reads, because the `ST_*` functions and the spatial index could
    /// not read the blob it would write.
    #[error("WKB geometry nesting is too deep")]
    NestingTooDeep,
    /// The georust `wkb` writer could not encode the geometry, for example
    /// because it has a coordinate dimension the writer cannot serialise.
    #[error("failed to encode geometry to WKB")]
    EncodeWkb(#[source] wkb::error::WkbError),
}

/// Returns `true` if the WKB geometry type `actual` satisfies a column
/// declared as `declared`, per the GeoPackage instantiable-type rules.
///
/// The rules are deliberately narrow, with no general walk of the subtype
/// lattice. A value satisfies its column when one of the following holds:
///
/// - its type matches exactly;
/// - the column is declared `GEOMETRY`, the root supertype, which accepts any
///   geometry;
/// - the column is declared `GEOMETRYCOLLECTION`, which accepts only the
///   collection types (`GEOMETRYCOLLECTION`, `MULTIPOINT`, `MULTILINESTRING`,
///   `MULTIPOLYGON`, `MULTICURVE`, `MULTISURFACE`).
///
/// A `LINESTRING` does **not** satisfy a `MULTILINESTRING` column, because a
/// multi-geometry is a collection of its parts, not their supertype.
pub fn geometry_type_matches(actual: GeometryType, declared: GeometryType) -> bool {
    use GeometryType::*;
    if declared == Geometry || declared == actual {
        return true;
    }
    if declared == GeometryCollection {
        return matches!(
            actual,
            GeometryCollection
                | MultiPoint
                | MultiLineString
                | MultiPolygon
                | MultiCurve
                | MultiSurface
        );
    }
    false
}

/// Returns the XY bounds `[min_x, max_x, min_y, max_y]` of a GPB blob, or
/// `None` when the geometry is empty.
///
/// Reads the header envelope in constant time when one is present, and
/// traverses the body otherwise. `ST_MinX` and its three siblings use this.
///
/// # Errors
///
/// [`GeometryError`] if the header or the body cannot be read.
pub fn blob_xy_envelope(blob: &[u8]) -> Result<Option<[f64; 4]>, GeometryError> {
    let (header, _) = gpb::parse_header(blob)?;
    if let Some((min_x, max_x, min_y, max_y)) = header.envelope.xy_bounds() {
        return Ok(Some([min_x, max_x, min_y, max_y]));
    }
    body_xy_bounds(blob)
}

/// Returns `true` if a GPB blob's geometry is empty.
///
/// Checks the header's empty flag first, and reads the body only when the flag
/// is not set, as far as its first finite coordinate. A geometry with no finite
/// coordinate is empty whatever the flag says. `ST_IsEmpty` uses this.
///
/// This does not check that the rest of the body can be read. Use
/// [`crate::curve::scan`] for that.
///
/// # Errors
///
/// [`GeometryError`] if the header cannot be read, or the body cannot be read
/// as far as its first finite coordinate.
pub fn blob_is_empty(blob: &[u8]) -> Result<bool, GeometryError> {
    let (header, _) = gpb::parse_header(blob)?;
    if header.empty {
        return Ok(true);
    }
    Ok(!body_has_finite_coord(blob)?)
}

/// Returns the XY bounds of a GPB blob and whether it is empty, reading the
/// body at most once.
///
/// The bulk index build needs both values, and they must agree with what the
/// `ST_IsEmpty`-guarded triggers would have indexed: the results, errors
/// included, are those of [`blob_is_empty`] and then [`blob_xy_envelope`].
/// With a header envelope, the body is read as far as its first finite
/// coordinate, which shows that the geometry is not empty. Without one, the
/// whole body is read for the bounds.
///
/// # Errors
///
/// [`GeometryError`] if the header cannot be read, or the body cannot be read
/// as far as this function reads it.
#[hotpath::measure(label = "geometry::blob_envelope_and_empty")]
pub fn blob_envelope_and_empty(blob: &[u8]) -> Result<(Option<[f64; 4]>, bool), GeometryError> {
    let (header, _) = gpb::parse_header(blob)?;
    if header.empty {
        return Ok((None, true));
    }
    let bounds = match header.envelope.xy_bounds() {
        Some((min_x, max_x, min_y, max_y)) => {
            body_has_finite_coord(blob)?.then_some([min_x, max_x, min_y, max_y])
        }
        None => body_xy_bounds(blob)?,
    };
    Ok((bounds, bounds.is_none()))
}

/// Returns `true` if a GPB blob's body has a finite coordinate, reading no
/// further than the first.
fn body_has_finite_coord(blob: &[u8]) -> Result<bool, GeometryError> {
    let (_, offset) = gpb::parse_header(blob)?;
    // `parse_header` guarantees `offset <= blob.len()`.
    crate::curve::has_finite_coord(blob.get(offset..).unwrap_or_default())
}

/// Traverses a GPB blob's body for its XY bounds, non-linear types included.
///
/// [`crate::curve`] walks every body. It reads all the Annex G types directly
/// from the WKB bytes and is the faster reader over coordinate runs. As a
/// result, a core-typed container holding a non-linear member still yields its
/// bounds here, so you can index a file that another tool wrote that way. This
/// crate's writer refuses such a container, and the `wkb`-reader read path
/// cannot return it.
fn body_xy_bounds(blob: &[u8]) -> Result<Option<[f64; 4]>, GeometryError> {
    let (_, offset) = gpb::parse_header(blob)?;
    // `parse_header` guarantees `offset <= blob.len()`.
    let body = blob.get(offset..).unwrap_or_default();
    crate::curve::xy_envelope(body)
}

/// Reads the geometry type discriminator from the start of an ISO WKB body,
/// without reading coordinates.
///
/// Unlike [`GpbGeometry::geometry_type`], this works on curve types the `wkb`
/// crate cannot fully read. A declared-type validator needs this, because it
/// must detect a `CURVEPOLYGON` body in a column declared `POLYGON`.
/// GeoPackage bodies are ISO WKB. This function also handles an extended-WKB
/// (EWKB) type flag defensively, but a GPB blob is not expected to have one.
#[hotpath::measure(label = "geometry::wkb_geometry_type")]
pub fn wkb_geometry_type(wkb_body: &[u8]) -> Result<GeometryType, GeometryError> {
    // Byte-order marker plus the four-byte type code; a shorter body is
    // truncated. `..` ignores any coordinate bytes that follow.
    let &[order, c0, c1, c2, c3, ..] = wkb_body else {
        return Err(GeometryError::TruncatedWkb);
    };
    let little_endian = match order {
        0 => false,
        1 => true,
        _ => return Err(GeometryError::TruncatedWkb),
    };
    let bytes = [c0, c1, c2, c3];
    let code = if little_endian {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    };
    // ISO WKB encodes the dimension as a +1000/+2000/+3000 offset on the base
    // type; EWKB instead sets high bit flags and keeps the base type low.
    let base = if code & 0xE000_0000 != 0 {
        code & 0x0000_00FF
    } else {
        code % 1000
    };
    GeometryType::from_wkb_base(base).ok_or(GeometryError::UnknownWkbType(code))
}

/// Returns the GPB envelope to write for a geometry, and whether the geometry
/// is empty.
///
/// This crate's writer always emits an envelope, so readers and the `ST_*`
/// functions get the bounds without traversing the WKB body.
///
/// The envelope is [`Envelope::Xyz`] when the geometry has a Z dimension and a
/// coordinate whose X, Y and Z are all finite, even for a single point, and
/// [`Envelope::Xy`] otherwise. The Z range covers those coordinates only. An M dimension never
/// widens the envelope, because readers and the rtree use only X and Y bounds,
/// plus Z for 3D. A geometry with no finite coordinate is *empty*. For one,
/// the function returns [`Envelope::None`] and `true`, so the encoder omits
/// the envelope and sets the header empty flag.
///
/// [`Envelope::Xy`]: crate::gpb::Envelope::Xy
/// [`Envelope::Xyz`]: crate::gpb::Envelope::Xyz
/// [`Envelope::None`]: crate::gpb::Envelope::None
pub fn write_envelope<G: GeometryTrait<T = f64>>(geom: &G) -> (gpb::Envelope, bool) {
    let mut bounds = XyzBounds::new();
    visit_coords(geom, &mut |x, y, z| bounds.add(x, y, z));
    let Some([min_x, max_x, min_y, max_y]) = bounds.xy_bounds() else {
        return (gpb::Envelope::None, true);
    };
    match bounds.z_bounds() {
        Some((min_z, max_z)) => (
            gpb::Envelope::Xyz([min_x, max_x, min_y, max_y, min_z, max_z]),
            false,
        ),
        None => (gpb::Envelope::Xy([min_x, max_x, min_y, max_y]), false),
    }
}

/// Encodes a GPB blob from a body that is already ISO WKB, without
/// re-serialising it.
///
/// [`encode_gpb`] serialises a geometry object through the `wkb` writer. If
/// you already have ISO WKB bytes, as a GeoArrow column does, you don't need
/// that step. The GPB body *is* ISO WKB, so this function copies the bytes
/// after the header. It is the write-side counterpart of reading a geometry
/// column as WKB by skipping the header.
///
/// The function still parses the bytes, for two reasons. First, it must
/// compute the envelope for the header, which always includes one, and for
/// the spatial index, which needs a coordinate traversal either way. Second,
/// parsing rejects a body that is not ISO WKB, such as PostGIS EWKB. Without
/// the parse, such a body would be copied verbatim into a file that claims to
/// be conformant.
///
/// Only the geometry's own extent is copied, not any trailing bytes beyond
/// it.
///
/// Returns the blob, its XY envelope as [`encode_gpb`] does, and the body's
/// dimensions, so you can check them against the column's `z`/`m`
/// constraints without a second parse.
///
/// [`crate::curve::scan`] parses every body and reads all the Annex G types.
/// For a non-linear body, the header sets the extended flag, per Annex F.1
/// Requirement 68. Writing one still needs the matching `gpkg_geom_<TYPE>` row
/// in `gpkg_extensions`. You must register it yourself, because this function
/// sees a body, not a table.
///
/// # Errors
///
/// [`GeometryError`] if `wkb_body` is not a body [`crate::curve::scan`]
/// accepts, has a type code with a high-bit Z or M flag
/// ([`GeometryError::UnknownWkbType`]), or is a core-typed container holding a
/// non-linear member ([`GeometryError::NonLinearMember`]).
#[hotpath::measure(label = "geometry::encode_gpb_from_wkb")]
pub fn encode_gpb_from_wkb(wkb_body: &[u8], srs_id: i32) -> Result<EncodedGpb, GeometryError> {
    let own_type = wkb_geometry_type(wkb_body)?;
    let scan = crate::curve::scan(wkb_body)?;
    // The scan reads a type code with a high-bit Z or M flag, but a GPB body
    // must be ISO WKB, so a body with one is not copied into a blob.
    if let Some(code) = scan.flagged_type_code {
        return Err(GeometryError::UnknownWkbType(code));
    }
    let extended = own_type.is_extension();
    // The scanner reads a core-typed container with non-linear members, but
    // the `wkb`-reader read path cannot, so writing one is refused rather
    // than producing a blob this crate cannot read back.
    if !extended && let Some(member) = scan.extension_types.iter().next() {
        return Err(GeometryError::NonLinearMember {
            container: own_type,
            member,
        });
    }
    let body = wkb_body.get(..scan.len).unwrap_or(wkb_body);
    // Sized for header and body together, so the blob is one allocation per
    // row rather than an exactly-sized header that the body then grows.
    let mut blob = Vec::with_capacity(gpb::header_len(&scan.envelope) + body.len());
    gpb::encode_header_into(&mut blob, srs_id, &scan.envelope, scan.empty, extended);
    blob.extend_from_slice(body);
    Ok(EncodedGpb {
        blob,
        xy_envelope: scan.xy_envelope,
        dimensions: scan.dimensions,
        extension_types: scan.extension_types,
    })
}

/// The result of [`encode_gpb_from_wkb`].
#[derive(Debug, Clone, PartialEq)]
pub struct EncodedGpb {
    /// The complete GPB blob: header followed by the ISO WKB body.
    pub blob: Vec<u8>,
    /// The geometry's XY envelope, or `None` when it is empty.
    pub xy_envelope: Option<[f64; 4]>,
    /// The dimensions the WKB body declares, for checking against the column.
    pub dimensions: Dimensions,
    /// The non-linear types the body contains, at every nesting depth. Each
    /// one needs a `gpkg_geom_<TYPE>` row for the column it is written to.
    ///
    /// Empty for a body containing only core types. A container's members are
    /// not implied by its own type, so extension registration must use this
    /// set rather than the column's declared type.
    pub extension_types: GeometryTypeSet,
}

/// Encodes a geometry as a complete GeoPackage Binary (GPB) blob.
///
/// The blob is an always-little-endian header ([`gpb::encode_header`]) with an
/// envelope per [`write_envelope`], followed by the little-endian ISO WKB body
/// that the georust `wkb` crate writes.
///
/// `srs_id` is the geometry column's spatial reference system, and is written
/// into the header. Returns the blob and its XY envelope
/// `[min_x, max_x, min_y, max_y]`, or `None` for an empty geometry, so you can
/// fold the envelope into a running bounding box without traversing the
/// geometry again.
///
/// # Errors
///
/// [`GeometryError::NestingTooDeep`] for a geometry nested more than 32
/// levels deep, [`GeometryError::InteriorRingsWithoutExterior`] for a
/// polygon, at any depth, with interior rings and an empty exterior ring, and
/// [`GeometryError::EncodeWkb`] if the `wkb` writer cannot serialise the
/// geometry.
#[hotpath::measure(label = "geometry::encode_gpb")]
pub fn encode_gpb<G: GeometryTrait<T = f64>>(
    geom: &G,
    srs_id: i32,
) -> Result<(Vec<u8>, Option<[f64; 4]>), GeometryError> {
    if nested_deeper_than_the_scan_reads(geom, 0) {
        return Err(GeometryError::NestingTooDeep);
    }
    if has_interior_rings_without_exterior(geom) {
        return Err(GeometryError::InteriorRingsWithoutExterior);
    }
    let (envelope, empty) = write_envelope(geom);
    let xy = envelope
        .xy_bounds()
        .map(|(min_x, max_x, min_y, max_y)| [min_x, max_x, min_y, max_y]);
    // As `encode_gpb_from_wkb`: the body's encoded length is known before it is
    // written, so header and body share one allocation.
    let mut blob = Vec::with_capacity(gpb::header_len(&envelope) + geometry_wkb_size(geom));
    gpb::encode_header_into(&mut blob, srs_id, &envelope, empty, false);
    let options = WriteOptions {
        endianness: Endianness::LittleEndian,
    };
    write_geometry(&mut blob, geom, &options).map_err(GeometryError::EncodeWkb)?;
    Ok((blob, xy))
}

/// Walks a geometry through the `geo-traits` interface, passing every
/// coordinate's `(x, y, z?)` to `visit`. Recurses into geometry collections.
/// The read-path envelope accumulates only X and Y and ignores the third
/// argument. The write-path envelope uses it.
/// Returns `true` if `geom`, at nesting `depth`, has a member deeper than
/// [`crate::curve::scan`] reads. Like the scan, it counts each member of a
/// collection or multi-geometry as one level deeper, and it stops descending
/// at the limit, so a deeply nested input cannot overflow the stack.
fn nested_deeper_than_the_scan_reads<G: GeometryTrait<T = f64>>(geom: &G, depth: u32) -> bool {
    if depth > crate::curve::MAX_DEPTH {
        return true;
    }
    let member_depth = depth + 1;
    let members_too_deep = |count: usize| count > 0 && member_depth > crate::curve::MAX_DEPTH;
    match geom.as_type() {
        GtGeometryType::MultiPoint(m) => members_too_deep(m.num_points()),
        GtGeometryType::MultiLineString(m) => members_too_deep(m.num_line_strings()),
        GtGeometryType::MultiPolygon(m) => members_too_deep(m.num_polygons()),
        GtGeometryType::GeometryCollection(collection) => collection
            .geometries()
            .any(|member| nested_deeper_than_the_scan_reads(&member, member_depth)),
        _ => false,
    }
}

/// Returns `true` if a polygon in `geom`, at any depth, has interior rings and
/// an empty exterior ring. See [`GeometryError::InteriorRingsWithoutExterior`].
fn has_interior_rings_without_exterior<G: GeometryTrait<T = f64>>(geom: &G) -> bool {
    fn polygon<P: PolygonTrait<T = f64>>(polygon: &P) -> bool {
        polygon.exterior().is_none() && polygon.num_interiors() > 0
    }
    match geom.as_type() {
        GtGeometryType::Polygon(p) => polygon(p),
        GtGeometryType::MultiPolygon(multi_polygon) => {
            multi_polygon.polygons().any(|p| polygon(&p))
        }
        GtGeometryType::GeometryCollection(collection) => collection
            .geometries()
            .any(|member| has_interior_rings_without_exterior(&member)),
        _ => false,
    }
}

/// Accumulator for an XY bounding box over visited coordinates.
///
/// Shared with [`crate::curve`], which walks WKB bytes directly rather than
/// through the `wkb` reader but must apply the same non-finite policy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct XyBounds {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    seen: bool,
}

impl XyBounds {
    pub(crate) fn new() -> Self {
        Self {
            min_x: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            min_y: f64::INFINITY,
            max_y: f64::NEG_INFINITY,
            seen: false,
        }
    }

    pub(crate) fn add(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
        self.seen = true;
    }

    /// [`Self::add`] without the skip branch.
    ///
    /// A non-finite pair is mapped to NaN. `min` and `max` ignore NaN by
    /// definition, returning the other operand, so the pair contributes
    /// nothing, exactly as with the early return.
    ///
    /// Straight-line code lets the compiler vectorise a fold over a long
    /// coordinate run. When the run is too short to vectorise, it costs a
    /// little more per coordinate than the branch. The scanner therefore
    /// chooses per sequence, and everything else uses [`Self::add`].
    pub(crate) fn add_branchless(&mut self, x: f64, y: f64) {
        let finite = x.is_finite() & y.is_finite();
        let x = if finite { x } else { f64::NAN };
        let y = if finite { y } else { f64::NAN };
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
        self.seen |= finite;
    }

    pub(crate) fn finish(self) -> Option<[f64; 4]> {
        self.seen
            .then_some([self.min_x, self.max_x, self.min_y, self.max_y])
    }
}

/// Accumulator for an XY bounding box plus, when present, a Z bounds range.
/// [`write_envelope`] uses it to build the envelope it always writes.
///
/// Shared with [`crate::curve`], which fills it by walking WKB bytes rather
/// than through the `wkb` reader.
#[derive(Debug, Clone, Copy)]
pub(crate) struct XyzBounds {
    xy: XyBounds,
    min_z: f64,
    max_z: f64,
    seen_z: bool,
}

impl XyzBounds {
    pub(crate) fn new() -> Self {
        Self {
            xy: XyBounds::new(),
            min_z: f64::INFINITY,
            max_z: f64::NEG_INFINITY,
            seen_z: false,
        }
    }

    /// Adds a coordinate. Its Z counts only when X, Y and Z are all finite,
    /// so a coordinate that the XY bounds skip, such as an empty point, adds
    /// no Z either.
    pub(crate) fn add(&mut self, x: f64, y: f64, z: Option<f64>) {
        self.xy.add(x, y);
        if let Some(z) = z
            && x.is_finite()
            && y.is_finite()
            && z.is_finite()
        {
            self.min_z = self.min_z.min(z);
            self.max_z = self.max_z.max(z);
            self.seen_z = true;
        }
    }

    /// [`Self::add`] built on [`XyBounds::add_branchless`], for the scanner's
    /// long-sequence fold. The `Some` test constant-folds away there, because
    /// the coordinate layout fixes whether `z` is present.
    pub(crate) fn add_branchless(&mut self, x: f64, y: f64, z: Option<f64>) {
        self.xy.add_branchless(x, y);
        if let Some(z) = z {
            let finite = x.is_finite() & y.is_finite() & z.is_finite();
            let z = if finite { z } else { f64::NAN };
            self.min_z = self.min_z.min(z);
            self.max_z = self.max_z.max(z);
            self.seen_z |= finite;
        }
    }

    /// Returns the XY bounds, or `None` when no finite XY coordinate was seen
    /// (an empty geometry).
    pub(crate) fn xy_bounds(&self) -> Option<[f64; 4]> {
        self.xy.finish()
    }

    /// Returns the Z range, when any coordinate had finite X, Y and Z.
    pub(crate) fn z_bounds(&self) -> Option<(f64, f64)> {
        self.seen_z.then_some((self.min_z, self.max_z))
    }
}

fn visit_coords<G: GeometryTrait<T = f64>>(
    geom: &G,
    visit: &mut impl FnMut(f64, f64, Option<f64>),
) {
    match geom.as_type() {
        GtGeometryType::Point(point) => visit_point(point, visit),
        GtGeometryType::LineString(line_string) => visit_line_string(line_string, visit),
        GtGeometryType::Polygon(polygon) => visit_polygon(polygon, visit),
        GtGeometryType::MultiPoint(multi_point) => {
            for point in multi_point.points() {
                visit_point(&point, visit);
            }
        }
        GtGeometryType::MultiLineString(multi_line_string) => {
            for line_string in multi_line_string.line_strings() {
                visit_line_string(&line_string, visit);
            }
        }
        GtGeometryType::MultiPolygon(multi_polygon) => {
            for polygon in multi_polygon.polygons() {
                visit_polygon(&polygon, visit);
            }
        }
        GtGeometryType::GeometryCollection(collection) => {
            for member in collection.geometries() {
                visit_coords(&member, visit);
            }
        }
        // The `wkb` reader never yields these, but the traversal is generic
        // over any `GeometryTrait`, so they are handled rather than ignored.
        GtGeometryType::Rect(rect) => {
            let (min, max) = (rect.min(), rect.max());
            let (min_x, min_y, min_z) = coord_xyz(&min);
            let (max_x, max_y, max_z) = coord_xyz(&max);
            visit(min_x, min_y, min_z);
            visit(max_x, max_y, max_z);
        }
        GtGeometryType::Triangle(triangle) => {
            for coord in triangle.coords() {
                let (x, y, z) = coord_xyz(&coord);
                visit(x, y, z);
            }
        }
        GtGeometryType::Line(line) => {
            for coord in line.coords() {
                let (x, y, z) = coord_xyz(&coord);
                visit(x, y, z);
            }
        }
    }
}

fn visit_point(point: &impl PointTrait<T = f64>, visit: &mut impl FnMut(f64, f64, Option<f64>)) {
    if let Some(coord) = point.coord() {
        let (x, y, z) = coord_xyz(&coord);
        visit(x, y, z);
    }
}

fn visit_line_string(
    line_string: &impl LineStringTrait<T = f64>,
    visit: &mut impl FnMut(f64, f64, Option<f64>),
) {
    for coord in line_string.coords() {
        let (x, y, z) = coord_xyz(&coord);
        visit(x, y, z);
    }
}

fn visit_polygon(
    polygon: &impl PolygonTrait<T = f64>,
    visit: &mut impl FnMut(f64, f64, Option<f64>),
) {
    if let Some(exterior) = polygon.exterior() {
        visit_line_string(&exterior, visit);
    }
    for interior in polygon.interiors() {
        visit_line_string(&interior, visit);
    }
}

/// Reads a coordinate's X and Y and, when it has a Z dimension, its Z.
///
/// Only [`Dimensions::Xyz`] and [`Dimensions::Xyzm`] place Z at index 2;
/// [`Dimensions::Xym`] puts M there, so Z reads as `None` for it.
fn coord_xyz(coord: &impl CoordTrait<T = f64>) -> (f64, f64, Option<f64>) {
    let z = match coord.dim() {
        Dimensions::Xyz | Dimensions::Xyzm => coord.nth(2),
        _ => None,
    };
    (coord.x(), coord.y(), z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpb::{Envelope, encode_header};
    use geo_traits::GeometryType as GtType;

    /// The Z of a coordinate whose X or Y is not finite does not reach the Z
    /// range, as the coordinate does not reach the XY bounds.
    #[test]
    fn a_skipped_coordinate_adds_no_z() {
        let mut bounds = XyzBounds::new();
        bounds.add(1.0, 2.0, Some(3.0));
        bounds.add(f64::NAN, f64::NAN, Some(100.0));
        bounds.add(f64::INFINITY, 0.0, Some(-100.0));
        assert_eq!(bounds.z_bounds(), Some((3.0, 3.0)));
        let mut branchless = XyzBounds::new();
        branchless.add_branchless(1.0, 2.0, Some(3.0));
        branchless.add_branchless(f64::NAN, f64::NAN, Some(100.0));
        branchless.add_branchless(f64::INFINITY, 0.0, Some(-100.0));
        assert_eq!(branchless.z_bounds(), Some((3.0, 3.0)));
    }

    #[cfg(feature = "geo-types")]
    #[test]
    fn interior_rings_without_an_exterior_are_rejected() {
        use geo_types::{Geometry, GeometryCollection, LineString, MultiPolygon, Polygon, coord};
        let holed = Polygon::new(
            LineString::new(vec![]),
            vec![LineString::new(vec![coord! { x: 1.0, y: 2.0 }])],
        );
        let nested: [Geometry<f64>; 3] = [
            holed.clone().into(),
            MultiPolygon::new(vec![holed.clone()]).into(),
            Geometry::GeometryCollection(GeometryCollection::new_from(vec![holed.into()])),
        ];
        for geometry in nested {
            assert!(matches!(
                encode_gpb(&geometry, 0),
                Err(GeometryError::InteriorRingsWithoutExterior)
            ));
        }
        let empty: Geometry<f64> = Polygon::new(LineString::new(vec![]), vec![]).into();
        assert!(
            encode_gpb(&empty, 0).is_ok(),
            "an empty polygon has no holes"
        );
    }

    /// Build a GPB blob from a little-endian WKB body and no envelope.
    fn gpb(body: &[u8]) -> Vec<u8> {
        let mut blob = encode_header(4326, &Envelope::None, false, false);
        blob.extend_from_slice(body);
        blob
    }

    /// A little-endian WKB point body.
    fn wkb_point(x: f64, y: f64) -> Vec<u8> {
        let mut b = vec![1u8];
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
        b
    }

    #[test]
    fn parses_point_and_exposes_header_and_body() {
        let body = wkb_point(3.0, 4.0);
        let blob = gpb(&body);
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.header().srs_id, 4326);
        assert_eq!(g.wkb_body(), body.as_slice());
    }

    #[test]
    fn delegates_geometry_trait_to_wkb() {
        let blob = gpb(&wkb_point(3.0, 4.0));
        let g = GpbGeometry::parse(&blob).unwrap();
        match g.as_type() {
            GtType::Point(p) => {
                use geo_traits::{CoordTrait, PointTrait};
                let c = p.coord().unwrap();
                // Compare bits: the round trip through WKB must be exact.
                assert_eq!(c.x().to_bits(), 3.0_f64.to_bits());
                assert_eq!(c.y().to_bits(), 4.0_f64.to_bits());
            }
            _ => panic!("expected a point"),
        }
    }

    #[test]
    fn arbitrary_bytes_error_never_panic() {
        GpbGeometry::parse(b"").unwrap_err();
        GpbGeometry::parse(b"GP").unwrap_err();
        // Valid header, empty WKB body.
        GpbGeometry::parse(&gpb(&[])).unwrap_err();
        // Valid header, WKB byte-order marker only.
        GpbGeometry::parse(&gpb(&[1])).unwrap_err();
        // Valid header, truncated point coordinates.
        GpbGeometry::parse(&gpb(&wkb_point(1.0, 2.0)[..10])).unwrap_err();
    }

    /// A little-endian WKB header of type `code` and a member count.
    fn wkb_counted(code: u32, count: u32) -> Vec<u8> {
        let mut b = vec![1u8];
        b.extend_from_slice(&code.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b
    }

    #[test]
    fn huge_declared_counts_and_deep_nesting_error_without_allocating() {
        // `wkb` 0.9.2 reserved memory for each declared count before it read
        // a member, and recursed once for each nested collection. These bodies
        // aborted the process on an allocation failure or a stack overflow.
        for code in [3, 5, 6, 7] {
            GpbGeometry::parse(&gpb(&wkb_counted(code, u32::MAX))).unwrap_err();
        }
        let mut nested = Vec::new();
        for _ in 0..100_000 {
            nested.extend_from_slice(&wkb_counted(7, 1));
        }
        GpbGeometry::parse(&gpb(&nested)).unwrap_err();
    }

    #[test]
    #[cfg(feature = "geo-types")]
    fn to_geo_yields_geo_types() {
        let blob = gpb(&wkb_point(3.0, 4.0));
        let g = GpbGeometry::parse(&blob).unwrap();
        let geo = g.to_geo().unwrap();
        assert_eq!(
            geo,
            geo_types::Geometry::Point(geo_types::Point::new(3.0, 4.0))
        );
    }

    #[test]
    fn point_envelope_from_traversal() {
        let blob = gpb(&wkb_point(3.0, -4.0));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.xy_envelope(), Some([3.0, 3.0, -4.0, -4.0]));
        assert!(!g.is_empty());
    }

    #[test]
    fn empty_point_is_empty_no_envelope() {
        let blob = gpb(&wkb_point(f64::NAN, f64::NAN));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.xy_envelope(), None);
        assert!(g.is_empty());
    }

    #[test]
    fn header_empty_flag_reports_empty() {
        // Header empty flag set, but the body still contains a finite point.
        let mut blob = encode_header(4326, &Envelope::None, true, false);
        blob.extend_from_slice(&wkb_point(1.0, 2.0));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert!(g.is_empty());
    }

    #[cfg(feature = "geo-types")]
    fn wkb_body(geom: &geo_types::Geometry<f64>, little_endian: bool) -> Vec<u8> {
        use wkb::Endianness;
        use wkb::writer::{WriteOptions, write_geometry};
        let options = WriteOptions {
            endianness: if little_endian {
                Endianness::LittleEndian
            } else {
                Endianness::BigEndian
            },
        };
        let mut buf = Vec::new();
        write_geometry(&mut buf, geom, &options).unwrap();
        buf
    }

    /// Build several geometries with known XY bounds, write them (little- and
    /// big-endian), wrap them with that envelope in the header, and assert the
    /// traversal reproduces the header envelope.
    #[test]
    #[cfg(feature = "geo-types")]
    fn traversal_bounds_equal_header_envelope() {
        use geo_types::{
            Geometry, LineString, MultiLineString, MultiPolygon, Point, Polygon, coord,
        };

        let line: Geometry<f64> =
            LineString::from(vec![(0.0, 0.0), (10.0, -3.0), (4.0, 8.0)]).into();
        let polygon: Geometry<f64> = Polygon::new(
            LineString::from(vec![
                (0.0, 0.0),
                (6.0, 0.0),
                (6.0, 5.0),
                (0.0, 5.0),
                (0.0, 0.0),
            ]),
            vec![LineString::from(vec![
                (1.0, 1.0),
                (2.0, 1.0),
                (2.0, 2.0),
                (1.0, 1.0),
            ])],
        )
        .into();
        let multipolygon: Geometry<f64> = MultiPolygon::new(vec![
            Polygon::new(
                LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 0.0)]),
                vec![],
            ),
            Polygon::new(
                LineString::from(vec![(-5.0, -5.0), (-4.0, -5.0), (-4.0, -4.0), (-5.0, -5.0)]),
                vec![],
            ),
        ])
        .into();
        let multiline: Geometry<f64> = MultiLineString::new(vec![
            LineString::from(vec![(0.0, 0.0), (3.0, 3.0)]),
            LineString::from(vec![(-2.0, 7.0), (9.0, -1.0)]),
        ])
        .into();
        let point: Geometry<f64> = Point::from(coord! { x: 2.5, y: -6.0 }).into();

        let cases: [(Geometry<f64>, [f64; 4]); 5] = [
            (point, [2.5, 2.5, -6.0, -6.0]),
            (line, [0.0, 10.0, -3.0, 8.0]),
            (polygon, [0.0, 6.0, 0.0, 5.0]),
            (multipolygon, [-5.0, 1.0, -5.0, 1.0]),
            (multiline, [-2.0, 9.0, -1.0, 7.0]),
        ];

        for (geom, bounds) in cases {
            for little_endian in [true, false] {
                let mut blob = encode_header(4326, &Envelope::Xy(bounds), false, false);
                blob.extend_from_slice(&wkb_body(&geom, little_endian));
                let g = GpbGeometry::parse(&blob).unwrap();
                let (bx0, bx1, by0, by1) = g.header().envelope.xy_bounds().unwrap();
                assert_eq!(
                    g.xy_envelope(),
                    Some([bx0, bx1, by0, by1]),
                    "traversal must match header envelope (little_endian={little_endian})"
                );
                assert!(!g.is_empty());
            }
        }
    }

    #[test]
    #[cfg(feature = "geo-types")]
    fn geometry_collection_traversal() {
        use geo_types::{Geometry, GeometryCollection, LineString, Point};
        let members: Vec<Geometry<f64>> = vec![
            Geometry::Point(Point::new(1.0, 1.0)),
            Geometry::LineString(LineString::from(vec![(-3.0, 0.0), (4.0, 9.0)])),
        ];
        let gc = Geometry::GeometryCollection(GeometryCollection::new_from(members));
        let mut blob = encode_header(4326, &Envelope::None, false, false);
        blob.extend_from_slice(&wkb_body(&gc, true));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.xy_envelope(), Some([-3.0, 4.0, 0.0, 9.0]));
    }

    /// A hand-built big-endian WKB LineString body, no `geo-types` needed.
    #[test]
    fn big_endian_linestring_traversal() {
        let mut body = vec![0u8]; // big-endian
        body.extend_from_slice(&2u32.to_be_bytes()); // LineString
        body.extend_from_slice(&2u32.to_be_bytes()); // 2 points
        for (x, y) in [(1.0f64, 2.0f64), (5.0, -1.0)] {
            body.extend_from_slice(&x.to_be_bytes());
            body.extend_from_slice(&y.to_be_bytes());
        }
        let blob = gpb(&body);
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.xy_envelope(), Some([1.0, 5.0, -1.0, 2.0]));
    }

    #[test]
    fn declared_type_matching_rules() {
        use GeometryType::*;
        // Exact match.
        assert!(geometry_type_matches(Point, Point));
        assert!(geometry_type_matches(LineString, LineString));
        // GEOMETRY accepts anything.
        assert!(geometry_type_matches(Point, Geometry));
        assert!(geometry_type_matches(CircularString, Geometry));
        // GEOMETRYCOLLECTION accepts collections only.
        assert!(geometry_type_matches(MultiPoint, GeometryCollection));
        assert!(geometry_type_matches(MultiSurface, GeometryCollection));
        assert!(geometry_type_matches(
            GeometryCollection,
            GeometryCollection
        ));
        assert!(!geometry_type_matches(Point, GeometryCollection));
        // A LINESTRING does not satisfy a MULTILINESTRING column.
        assert!(!geometry_type_matches(LineString, MultiLineString));
        assert!(!geometry_type_matches(Point, LineString));
    }

    #[test]
    fn reads_wkb_type_code_including_curves() {
        // POINT (ISO type 1), little-endian.
        assert_eq!(
            wkb_geometry_type(&wkb_point(0.0, 0.0)).unwrap(),
            GeometryType::Point
        );
        // POINT ZM (ISO type 3001) still classifies as POINT.
        let mut point_zm = vec![1u8];
        point_zm.extend_from_slice(&3001u32.to_le_bytes());
        assert_eq!(wkb_geometry_type(&point_zm).unwrap(), GeometryType::Point);
        // CIRCULARSTRING (ISO type 8): the wkb reader cannot parse this, but
        // the raw type-code reader classifies it.
        let mut circular = vec![1u8];
        circular.extend_from_slice(&8u32.to_le_bytes());
        assert_eq!(
            wkb_geometry_type(&circular).unwrap(),
            GeometryType::CircularString
        );
        // Truncated and unknown-code inputs are typed errors, not panics.
        assert!(matches!(
            wkb_geometry_type(b"\x01\x00"),
            Err(GeometryError::TruncatedWkb)
        ));
        let mut unknown = vec![1u8];
        unknown.extend_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            wkb_geometry_type(&unknown),
            Err(GeometryError::UnknownWkbType(99))
        ));
    }

    #[test]
    fn matches_declared_on_parsed_geometry() {
        let blob = gpb(&wkb_point(1.0, 2.0));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.geometry_type(), GeometryType::Point);
        assert!(g.matches_declared(GeometryType::Point));
        assert!(g.matches_declared(GeometryType::Geometry));
        assert!(!g.matches_declared(GeometryType::LineString));
    }

    /// A little-endian ISO WKB `POINT Z` body (type code 1001).
    fn wkb_point_z(x: f64, y: f64, z: f64) -> Vec<u8> {
        let mut b = vec![1u8];
        b.extend_from_slice(&1001u32.to_le_bytes());
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
        b.extend_from_slice(&z.to_le_bytes());
        b
    }

    #[test]
    #[cfg(feature = "geo-types")]
    fn encode_gpb_xy_point_roundtrips() {
        let point = geo_types::Point::new(3.0, 4.0);
        let (blob, xy) = encode_gpb(&point, 4326).unwrap();
        assert_eq!(xy, Some([3.0, 3.0, 4.0, 4.0]));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.header().srs_id, 4326);
        assert_eq!(g.header().envelope, Envelope::Xy([3.0, 3.0, 4.0, 4.0]));
        assert!(!g.header().empty);
        assert_eq!(g.geometry_type(), GeometryType::Point);
    }

    #[test]
    #[cfg(feature = "geo-types")]
    fn encode_gpb_linestring_envelope() {
        let ls = geo_types::LineString::from(vec![(0.0, 0.0), (10.0, -3.0), (4.0, 8.0)]);
        let (blob, xy) = encode_gpb(&ls, 4326).unwrap();
        assert_eq!(xy, Some([0.0, 10.0, -3.0, 8.0]));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(g.header().envelope, Envelope::Xy([0.0, 10.0, -3.0, 8.0]));
        assert_eq!(g.geometry_type(), GeometryType::LineString);
    }

    #[test]
    fn encode_gpb_z_point_writes_xyz_envelope() {
        // A Z geometry (built as a GpbGeometry) re-encodes with an XYZ envelope
        // and an XYZ WKB body: the writer always emits an envelope, widened to
        // Z when the geometry has one.
        let src_blob = gpb(&wkb_point_z(1.0, 2.0, 9.0));
        let src = GpbGeometry::parse(&src_blob).unwrap();
        assert_eq!(src.dim(), Dimensions::Xyz);
        let (blob, xy) = encode_gpb(&src, 4326).unwrap();
        assert_eq!(xy, Some([1.0, 1.0, 2.0, 2.0]));
        let g = GpbGeometry::parse(&blob).unwrap();
        assert_eq!(
            g.header().envelope,
            Envelope::Xyz([1.0, 1.0, 2.0, 2.0, 9.0, 9.0])
        );
        assert_eq!(g.dim(), Dimensions::Xyz);
        assert_eq!(g.geometry_type(), GeometryType::Point);
    }

    #[test]
    fn write_envelope_empty_point_is_empty() {
        let blob = gpb(&wkb_point(f64::NAN, f64::NAN));
        let g = GpbGeometry::parse(&blob).unwrap();
        let (envelope, empty) = write_envelope(&g);
        assert_eq!(envelope, Envelope::None);
        assert!(empty);
        // Re-encoding preserves the empty flag and omits the envelope.
        let (reblob, xy) = encode_gpb(&g, 4326).unwrap();
        assert_eq!(xy, None);
        let re = GpbGeometry::parse(&reblob).unwrap();
        assert_eq!(re.header().envelope, Envelope::None);
        assert!(re.header().empty);
    }
}

#[cfg(test)]
mod encode_from_wkb_tests {
    use super::*;
    use geo_types::{Geometry, LineString, Point};

    /// For a body the re-serialising encoder wrote, the pass-through encoder
    /// must produce the same output. The pass-through encoder rests on this:
    /// the GPB body is ISO WKB, so copying it is not a shortcut with different
    /// semantics.
    #[test]
    fn agrees_with_encode_gpb() {
        let cases: Vec<Geometry<f64>> = vec![
            Geometry::Point(Point::new(1.5, -2.5)),
            Geometry::LineString(LineString::from(vec![(0.0, 0.0), (10.0, 5.0), (-3.0, 7.5)])),
        ];
        for geometry in cases {
            let (expected, expected_xy) = encode_gpb(&geometry, 4326).unwrap();
            // Take the body the round-trip encoder wrote, and feed it back.
            let (_, offset) = gpb::parse_header(&expected).unwrap();
            let actual = encode_gpb_from_wkb(&expected[offset..], 4326).unwrap();
            assert_eq!(actual.blob, expected, "blob differs");
            assert_eq!(actual.xy_envelope, expected_xy, "envelope differs");
        }
    }

    #[test]
    fn trailing_bytes_are_not_copied() {
        let (blob, _) = encode_gpb(&Point::new(3.0, 4.0), 4326).unwrap();
        let (_, offset) = gpb::parse_header(&blob).unwrap();
        let mut body = blob[offset..].to_vec();
        let clean = encode_gpb_from_wkb(&body, 4326).unwrap().blob;
        body.extend_from_slice(b"trailing rubbish");
        let padded = encode_gpb_from_wkb(&body, 4326).unwrap().blob;
        assert_eq!(clean, padded, "trailing bytes reached the blob");
    }

    #[test]
    fn a_body_that_is_not_wkb_is_rejected() {
        encode_gpb_from_wkb(&[], 4326).unwrap_err();
        encode_gpb_from_wkb(b"not wkb at all", 4326).unwrap_err();
        // A valid byte-order marker followed by an unknown geometry type.
        encode_gpb_from_wkb(&[1, 0xff, 0xff, 0, 0], 4326).unwrap_err();
    }

    #[test]
    fn a_body_with_a_high_bit_z_flag_is_not_written() {
        // POINT Z (1 2 3), with Z given by the flag and not the ISO offset.
        let mut body = vec![1u8];
        body.extend_from_slice(&0x8000_0001_u32.to_le_bytes());
        for v in [1.0_f64, 2.0, 3.0] {
            body.extend_from_slice(&v.to_le_bytes());
        }
        assert!(matches!(
            encode_gpb_from_wkb(&body, 4326),
            Err(GeometryError::UnknownWkbType(0x8000_0001))
        ));
    }
}
