//! Conversion of extended WKB to ISO WKB.
//!
//! PostGIS's EWKB sets high bits of the type code for Z, M and an SRID, where
//! ISO WKB adds 1000, 2000 or 3000 for Z and M and has no SRID. Shapely
//! writes the extended form by default, and a GeoPackage stores ISO WKB.

const Z_FLAG: u32 = 0x8000_0000;
const M_FLAG: u32 = 0x4000_0000;
const SRID_FLAG: u32 = 0x2000_0000;
const FLAGS: u32 = Z_FLAG | M_FLAG | SRID_FLAG;

/// How deep collections can nest, which is the limit of the crate's reader.
const MAX_DEPTH: u32 = 32;

/// The result of a conversion.
#[derive(Debug)]
pub(crate) struct IsoWkb {
    pub(crate) wkb: Vec<u8>,
    /// The SRID of the outer geometry, if the input had one.
    pub(crate) srid: Option<u32>,
}

/// Converts `wkb` to ISO WKB. WKB without extended type codes is returned as
/// it is. So is WKB that this cannot follow, and the write reports its error.
pub(crate) fn to_iso(wkb: Vec<u8>) -> IsoWkb {
    if type_code(&wkb).is_some_and(|code| code & FLAGS != 0) {
        let mut out = Vec::with_capacity(wkb.len());
        let mut reader = Reader { rest: &wkb };
        if let Some(srid) = geometry(&mut reader, &mut out, 0)
            && reader.rest.is_empty()
        {
            return IsoWkb { wkb: out, srid };
        }
    }
    IsoWkb { wkb, srid: None }
}

/// The type code of the outer geometry, or `None` for WKB that ends before it
/// or has an unknown byte order.
pub(crate) fn type_code(wkb: &[u8]) -> Option<u32> {
    let mut reader = Reader { rest: wkb };
    let order = reader.order()?;
    reader.u32(order)
}

/// Copies one geometry, with ISO type codes, and returns its SRID. `None` for
/// malformed input.
fn geometry(reader: &mut Reader<'_>, out: &mut Vec<u8>, depth: u32) -> Option<Option<u32>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let order = reader.order()?;
    out.push(order.marker());
    let code = reader.u32(order)?;
    let srid = if code & SRID_FLAG == 0 {
        None
    } else {
        Some(reader.u32(order)?)
    };

    let type_code = code & !FLAGS;
    let (iso, base) = if code & (Z_FLAG | M_FLAG) == 0 {
        (type_code, type_code % 1000)
    } else if type_code < 1000 {
        let z = if code & Z_FLAG == 0 { 0 } else { 1000 };
        let m = if code & M_FLAG == 0 { 0 } else { 2000 };
        (type_code + z + m, type_code)
    } else {
        // Both forms of dimension in one code.
        return None;
    };
    let ordinates: usize = match iso / 1000 {
        0 => 2,
        1 | 2 => 3,
        3 => 4,
        _ => return None,
    };
    let put = |out: &mut Vec<u8>, value: u32| {
        out.extend(match order {
            ByteOrder::Big => value.to_be_bytes(),
            ByteOrder::Little => value.to_le_bytes(),
        });
    };
    put(out, iso);

    let points = |reader: &mut Reader<'_>, out: &mut Vec<u8>| -> Option<()> {
        let count = reader.u32(order)?;
        put(out, count);
        let bytes = usize::try_from(count).ok()?.checked_mul(ordinates * 8)?;
        out.extend(reader.take(bytes)?);
        Some(())
    };
    match base {
        // Point
        1 => out.extend(reader.take(ordinates * 8)?),
        // LineString, CircularString
        2 | 8 => points(reader, out)?,
        // Polygon, Triangle
        3 | 17 => {
            let rings = reader.u32(order)?;
            put(out, rings);
            for _ in 0..rings {
                points(reader, out)?;
            }
        }
        // The types made of other geometries: multi types, collections,
        // compound curves, curve polygons, polyhedral surfaces and TINs.
        4..=7 | 9..=12 | 15 | 16 => {
            let members = reader.u32(order)?;
            put(out, members);
            for _ in 0..members {
                geometry(reader, out, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(srid)
}

/// The byte order of one geometry in WKB.
#[derive(Clone, Copy)]
enum ByteOrder {
    Big,
    Little,
}

impl ByteOrder {
    /// The byte that WKB gives the order by.
    fn marker(self) -> u8 {
        match self {
            Self::Big => 0,
            Self::Little => 1,
        }
    }
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(count)?;
        self.rest = rest;
        Some(taken)
    }

    /// Reads a byte order marker.
    fn order(&mut self) -> Option<ByteOrder> {
        match self.take(1)? {
            [0] => Some(ByteOrder::Big),
            [1] => Some(ByteOrder::Little),
            _ => None,
        }
    }

    fn u32(&mut self, order: ByteOrder) -> Option<u32> {
        let bytes = *self.take(4)?.first_chunk::<4>()?;
        Some(match order {
            ByteOrder::Big => u32::from_be_bytes(bytes),
            ByteOrder::Little => u32::from_le_bytes(bytes),
        })
    }
}
