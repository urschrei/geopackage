use std::collections::HashMap;
use std::sync::Arc;

use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use geopackage_core::types::ColumnType;

use crate::schema::{Column, GeometryColumn};
use crate::{Layer, Result, Srs};

/// The Arrow extension-name metadata key, from the Arrow columnar spec.
pub(crate) const EXTENSION_NAME_KEY: &str = "ARROW:extension:name";

/// The Arrow extension-metadata key, under which GeoArrow stores CRS and
/// related information as JSON.
pub(crate) const EXTENSION_METADATA_KEY: &str = "ARROW:extension:metadata";

/// The GeoArrow extension name for a WKB-encoded geometry column.
pub(crate) const GEOARROW_WKB: &str = "geoarrow.wkb";

/// The time unit `DATETIME` columns are represented in.
pub(crate) const DATETIME_UNIT: TimeUnit = TimeUnit::Microsecond;

impl Layer<'_> {
    /// Returns the Arrow schema that this layer's rows are read into.
    ///
    /// Fields appear in the table's column order, so the geometry column keeps
    /// its position in the table instead of being moved to one end. See the
    /// [module documentation](super) for the type mapping.
    ///
    /// A projection ([`Layer::with_columns`], [`Layer::without_geometry`])
    /// narrows this schema exactly as it narrows a row read. The primary key
    /// is always a field. A value column is a field if the projection names
    /// it, and the geometry is a field only if the projection includes it.
    /// Reads on this handle return batches with this schema.
    ///
    /// # Errors
    ///
    /// [`crate::Error`] if the table schema cannot be introspected.
    pub fn arrow_schema(&self) -> Result<SchemaRef> {
        let geometry = self.geometry_column();
        let crs = geometry.map_or_else(String::new, |g| {
            // A file opened leniently can lack a readable
            // `gpkg_spatial_ref_sys`. Its rows are still readable.
            let srs = self.gpkg().srs(g.srs_id).ok().flatten();
            crs_metadata(g.srs_id, srs.as_ref())
        });
        let fields: Vec<Field> = self
            .schema()
            .columns
            .iter()
            .filter(|column| self.arrow_reads_column(column, geometry))
            .map(|column| field_for(column, geometry, &crs))
            .collect();
        Ok(Arc::new(Schema::new(fields)))
    }

    /// Returns whether a read of this handle includes `column`. The primary
    /// key is always included, the geometry according to the projection, and a
    /// value column if the projection keeps it.
    fn arrow_reads_column(&self, column: &Column, geometry: Option<&GeometryColumn>) -> bool {
        if self.primary_key_column() == Some(column.name.as_str()) {
            return true;
        }
        if geometry.is_some_and(|g| g.column_name == column.name) {
            return self.reads_geometry();
        }
        self.read_value_columns()
            .iter()
            .any(|kept| kept.name == column.name)
    }
}

/// Returns the Arrow field for one table column. `crs` is the extension
/// metadata for the geometry column.
fn field_for(column: &Column, geometry: Option<&GeometryColumn>, crs: &str) -> Field {
    let is_geometry = geometry.is_some_and(|g| g.column_name == column.name);
    if is_geometry {
        return geometry_field(&column.name, column.not_null, crs);
    }
    // An `INTEGER PRIMARY KEY` is SQLite's rowid alias and can never be NULL,
    // whether or not the column declares an explicit NOT NULL.
    let nullable = !column.not_null && !column.is_primary_key();
    Field::new(&column.name, data_type_for(column), nullable)
}

/// Returns the Arrow data type for a non-geometry column.
pub(crate) fn data_type_for(column: &Column) -> DataType {
    let Some(declared) = &column.column_type else {
        return affinity_type(&column.declared_type);
    };
    match declared {
        ColumnType::Boolean => DataType::Boolean,
        ColumnType::TinyInt
        | ColumnType::SmallInt
        | ColumnType::MediumInt
        | ColumnType::Integer => DataType::Int64,
        ColumnType::Float | ColumnType::Double => DataType::Float64,
        ColumnType::Text(_) => DataType::Utf8,
        ColumnType::Blob(_) => DataType::Binary,
        ColumnType::Date => DataType::Date32,
        ColumnType::DateTime => DataType::Timestamp(DATETIME_UNIT, Some("UTC".into())),
        // A geometry type name on a column that is not *the* geometry column,
        // which a conformant file does not have. Its blob is surfaced as one.
        ColumnType::Geometry(_) => DataType::Binary,
        // `ColumnType` is `#[non_exhaustive]`: a type added to the spec later
        // is mapped by affinity rather than crashing.
        _ => affinity_type(&column.declared_type),
    }
}

/// Returns the Arrow type for a declared type outside the spec vocabulary,
/// following SQLite's column-affinity rules.
///
/// The order of the tests is part of the rule, and is not alphabetical. `INT`
/// takes precedence over everything, and the `CHAR`/`CLOB`/`TEXT` family takes
/// precedence over `BLOB`.
///
/// SQLite's last two rules, REAL affinity (`REAL`, `FLOA`, `DOUB`) and the
/// NUMERIC fall-through, are one branch here because both map to `Float64`.
/// For REAL that is exact. NUMERIC is the only lossy case in this function.
/// SQLite may store an integer in such a column, and an integer beyond 2^53
/// doesn't survive the conversion. The alternative is to return the column as
/// text, which is lossless but unusable, so the loss is accepted and
/// documented here.
fn affinity_type(declared: &str) -> DataType {
    let declared = declared.to_ascii_uppercase();
    let has = |needle: &str| declared.contains(needle);
    if has("INT") {
        DataType::Int64
    } else if has("CHAR") || has("CLOB") || has("TEXT") {
        DataType::Utf8
    } else if has("BLOB") || declared.is_empty() {
        DataType::Binary
    } else {
        DataType::Float64
    }
}

/// Returns the geometry field: WKB bytes with the GeoArrow extension name, and
/// the CRS as extension metadata.
///
/// The bytes are the GPB blob's WKB body, so this encoding needs no geometry
/// parsing at all. That is why it is the one to start from.
fn geometry_field(name: &str, not_null: bool, crs: &str) -> Field {
    let mut metadata = HashMap::new();
    metadata.insert(EXTENSION_NAME_KEY.to_owned(), GEOARROW_WKB.to_owned());
    metadata.insert(EXTENSION_METADATA_KEY.to_owned(), crs.to_owned());
    Field::new(name, DataType::Binary, !not_null).with_metadata(metadata)
}

/// Returns the GeoArrow extension metadata for a geometry column: a JSON
/// object whose `crs` defines the SRS. `srs` is the file's row for `srs_id`.
///
/// The definition is the first of these that is available:
///
/// 1. For an EPSG row, or an `srs_id` without a row, PROJJSON from the EPSG
///    registry. GeoArrow prefers PROJJSON to an authority code, which the
///    reader must resolve against a registry that it may not have.
/// 2. The row's WKT2 definition.
/// 3. The row's WKT1 definition. GeoArrow has no `crs_type` for WKT1, and
///    permits a string without one.
/// 4. For an EPSG code, `EPSG:<code>`.
///
/// There is no `crs` for a row without any of them, or for `srs_id` 0 and
/// -1, the spec's undefined values.
fn crs_metadata(srs_id: i32, srs: Option<&Srs>) -> String {
    if srs_id <= 0 {
        return "{}".to_owned();
    }
    let epsg = match srs {
        Some(srs) if srs.organization.eq_ignore_ascii_case("EPSG") => {
            Some(srs.organization_coordsys_id)
        }
        Some(_) => None,
        None => Some(srs_id),
    };
    if let Some(projjson) = epsg.and_then(|code| epsg_utils::epsg_to_projjson(code).ok()) {
        return format!(r#"{{"crs":{projjson},"crs_type":"projjson"}}"#);
    }
    if let Some(wkt2) = srs.and_then(|srs| srs.definition_wkt2.as_deref()) {
        return serde_json::json!({ "crs": wkt2, "crs_type": "wkt2:2019" }).to_string();
    }
    let wkt1 = srs.map(|srs| srs.definition.trim());
    match wkt1.filter(|wkt| !wkt.is_empty() && !wkt.eq_ignore_ascii_case("undefined")) {
        Some(wkt) => serde_json::json!({ "crs": wkt }).to_string(),
        None => epsg.map_or_else(
            || "{}".to_owned(),
            |code| format!(r#"{{"crs":"EPSG:{code}","crs_type":"authority_code"}}"#),
        ),
    }
}

/// Returns the numeric part of an `EPSG:<code>` authority code in GeoArrow CRS
/// metadata, if the metadata takes that form.
///
/// Handles both forms [`crs_metadata`] emits, and the same two forms from any
/// other producer: a PROJJSON object, or an `EPSG:<code>` authority string.
///
/// PROJJSON needs a real parse, not a scan for the first `"code"`. A CRS object
/// nests identifiers for its coordinate system, datum and ellipsoid, each with
/// its own EPSG code. In EPSG:4326 the first one to appear is 6422, the
/// ellipsoidal coordinate system. Only the top-level `id` identifies the CRS
/// itself. Anything else returns `None`, and the caller sets the SRS.
pub(crate) fn epsg_code(metadata: &str) -> Option<i32> {
    let value: serde_json::Value = serde_json::from_str(metadata).ok()?;
    let crs = value.get("crs")?;
    if let Some(id) = crs.get("id")
        && id
            .get("authority")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|a| a.eq_ignore_ascii_case("EPSG"))
    {
        return id.get("code")?.as_i64()?.try_into().ok();
    }
    let code = crs.as_str()?.strip_prefix("EPSG:")?;
    code.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epsg_code_reads_the_crs_id_not_a_nested_one() {
        // EPSG:4326's PROJJSON nests the ellipsoidal coordinate system's own
        // identifier, 6422, ahead of the CRS's. A scan for the first code
        // would return that.
        let metadata = crs_metadata(4326, None);
        assert!(
            metadata.contains(r#""code":6422"#),
            "the trap this guards against has moved, update the test: {metadata}"
        );
        assert_eq!(epsg_code(&metadata), Some(4326));
    }

    #[test]
    fn epsg_code_reads_the_authority_code_form() {
        // What we emit for a code the registry does not know, and a form other
        // producers use.
        assert_eq!(
            epsg_code(r#"{"crs":"EPSG:27700","crs_type":"authority_code"}"#),
            Some(27700)
        );
    }

    #[test]
    fn epsg_code_declines_what_it_cannot_identify() {
        assert_eq!(epsg_code("{}"), None);
        assert_eq!(epsg_code("not json"), None);
        // A CRS defined by some other authority is not an EPSG code.
        assert_eq!(
            epsg_code(r#"{"crs":{"id":{"authority":"ESRI","code":104305}}}"#),
            None
        );
    }

    #[test]
    fn a_layer_srs_round_trips_through_the_metadata() {
        for code in [4326, 27700, 32630, 4979] {
            assert_eq!(
                epsg_code(&crs_metadata(code, None)),
                Some(code),
                "code {code}"
            );
        }
    }

    #[test]
    fn affinity_follows_sqlite_rules() {
        // The examples SQLite's own documentation gives for each affinity.
        assert_eq!(affinity_type("VARCHAR(20)"), DataType::Utf8);
        assert_eq!(affinity_type("NVARCHAR(100)"), DataType::Utf8);
        assert_eq!(affinity_type("CLOB"), DataType::Utf8);
        assert_eq!(affinity_type("BIGINT"), DataType::Int64);
        assert_eq!(affinity_type("UNSIGNED BIG INT"), DataType::Int64);
        assert_eq!(affinity_type(""), DataType::Binary);
        assert_eq!(affinity_type("DOUBLE PRECISION"), DataType::Float64);
        assert_eq!(affinity_type("NUMERIC"), DataType::Float64);
        assert_eq!(affinity_type("DECIMAL(10,5)"), DataType::Float64);
    }

    #[test]
    fn int_wins_over_the_text_family() {
        // SQLite's rule 1 is tested before rule 2, so a type containing both
        // takes INTEGER affinity. `INT` inside `POINT` is the reason the read
        // path never routes a geometry column through here.
        assert_eq!(affinity_type("INTCHAR"), DataType::Int64);
    }

    #[test]
    fn char_family_wins_over_blob() {
        assert_eq!(affinity_type("TEXTBLOB"), DataType::Utf8);
    }
}
