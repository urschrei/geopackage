use geo_traits::GeometryTrait;

use crate::value::value_to_bind;
use crate::{Result, Value};

use super::feature_writer::FeatureWriter;

/// A new row for [`crate::Layer::write_all`]: an optional explicit feature id, an
/// optional geometry, and the value-column values in column order.
///
/// Construct one with [`NewFeature::new`] for a row with a geometry, or
/// [`NewFeature::attributes`] for a row without one. Set an explicit id with
/// [`NewFeature::with_fid`].
#[derive(Debug, Clone)]
pub struct NewFeature<G> {
    /// Explicit feature id, or `None` to let SQLite assign one.
    pub fid: Option<i64>,
    /// The geometry, or `None` for a NULL geometry / attribute row.
    pub geometry: Option<G>,
    /// The value-column values, in the layer's value-column order: every
    /// column except the geometry and the primary key.
    pub values: Vec<Value>,
}

impl<G> NewFeature<G> {
    /// Creates a feature with a geometry and its values (auto-assigned id).
    pub fn new(geometry: G, values: Vec<Value>) -> Self {
        Self {
            fid: None,
            geometry: Some(geometry),
            values,
        }
    }

    /// Creates a row with no geometry (a NULL geometry, or an attribute
    /// row).
    pub fn attributes(values: Vec<Value>) -> Self {
        Self {
            fid: None,
            geometry: None,
            values,
        }
    }

    /// Sets an explicit feature id.
    #[must_use]
    pub fn with_fid(mut self, fid: i64) -> Self {
        self.fid = Some(fid);
        self
    }
}

/// A row that [`crate::Layer::write_all`] and its bulk counterpart can write.
///
/// Implemented by [`NewFeature`], whose geometry is an object to be encoded, and
/// by the columnar write path, whose geometry is already ISO WKB and only needs
/// a header. Both paths share the batching, the bulk-index decision and the
/// transaction handling. This trait covers the one thing they do differently:
/// how a single row reaches the database.
pub(crate) trait WritableRow {
    /// Writes this row through `writer`, returning its assigned feature id and
    /// the XY envelope of its geometry, or `None` when it has no indexable
    /// geometry.
    fn write(self, writer: &mut FeatureWriter<'_>) -> Result<(i64, Option<[f64; 4]>)>;
}

/// A row whose geometry is ISO WKB, for [`crate::Layer::write_all_wkb`].
pub(super) struct WkbRow<W>(pub(super) NewFeature<W>);

impl<W: AsRef<[u8]>> WritableRow for WkbRow<W> {
    fn write(self, writer: &mut FeatureWriter<'_>) -> Result<(i64, Option<[f64; 4]>)> {
        let Self(NewFeature {
            fid,
            geometry,
            values,
        }) = self;
        match geometry {
            Some(wkb) => {
                let binds: Vec<_> = values.iter().map(value_to_bind).collect();
                writer.insert_wkb_bound(fid, wkb.as_ref(), &binds)
            }
            None => writer.insert_row_owned(fid, &values).map(|fid| (fid, None)),
        }
    }
}

impl<G: GeometryTrait<T = f64>> WritableRow for NewFeature<G> {
    fn write(self, writer: &mut FeatureWriter<'_>) -> Result<(i64, Option<[f64; 4]>)> {
        match &self.geometry {
            Some(geometry) => writer.insert_returning_envelope(self.fid, geometry, &self.values),
            None => writer
                .insert_row_owned(self.fid, &self.values)
                .map(|fid| (fid, None)),
        }
    }
}
