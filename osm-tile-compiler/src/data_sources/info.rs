//! What a data file holds, read as a compile's data layer would read it:
//! the command line's `data-info`, and the Python bindings' `data_info`.

use super::{DataInput, PropertyValue};
use crate::CompileError;
use geo::BoundingRect;
use geo_types::Geometry;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What [`DataInput::info`] found: the features a compile would read, by
/// geometry kind, their extent and their attributes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct DataInfo {
    pub file: PathBuf,
    /// The format read, such as `geopackage`.
    pub format: &'static str,
    /// The coordinate system the coordinates were read in, such as
    /// `EPSG:2180`.
    pub crs: String,
    /// Features read.
    pub features: u64,
    /// Features skipped because they have no usable geometry.
    pub without_geometry: u64,
    /// Features by kind: `point`, `line` or `polygon` (multi-geometries
    /// count as their kind).
    pub geometries: BTreeMap<&'static str, u64>,
    /// `[west, south, east, north]` in WGS84, or `None` with no features.
    pub bounds: Option<[f64; 4]>,
    /// Each attribute's name, with how many features hold it as a
    /// `boolean`, `number` or `string`.
    pub attributes: BTreeMap<String, BTreeMap<&'static str, u64>>,
}

impl DataInput {
    /// Reads the whole file as a compile would, and summarizes it.
    pub fn info(&self) -> Result<DataInfo, CompileError> {
        let format = self.resolved_format()?;
        let mut bounds: Option<[f64; 4]> = None;
        let mut geometries: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut attributes: BTreeMap<String, BTreeMap<&'static str, u64>> = BTreeMap::new();
        let report = self.read(None, |feature| {
            if let Some(rect) = feature.geometry.bounding_rect() {
                let b = bounds.get_or_insert([f64::MAX, f64::MAX, f64::MIN, f64::MIN]);
                b[0] = b[0].min(rect.min().x);
                b[1] = b[1].min(rect.min().y);
                b[2] = b[2].max(rect.max().x);
                b[3] = b[3].max(rect.max().y);
            }
            let kind = match feature.geometry {
                Geometry::Point(_) | Geometry::MultiPoint(_) => "point",
                Geometry::LineString(_) | Geometry::MultiLineString(_) | Geometry::Line(_) => {
                    "line"
                }
                _ => "polygon",
            };
            *geometries.entry(kind).or_default() += 1;
            for (key, value) in feature.properties {
                let kind = match value {
                    PropertyValue::Bool(_) => "boolean",
                    PropertyValue::Int(_) | PropertyValue::Float(_) => "number",
                    PropertyValue::String(_) => "string",
                };
                *attributes.entry(key).or_default().entry(kind).or_default() += 1;
            }
            Ok(())
        })?;
        Ok(DataInfo {
            file: self.path.clone(),
            format: format.id(),
            crs: report.crs,
            features: report.features,
            without_geometry: report.without_geometry,
            geometries,
            bounds,
            attributes,
        })
    }
}
