//! `pbf-info`: what a PBF's header and block framing say, without
//! decompressing any data block.

use crate::CompileError;
use osm_pbf_ingest::blob_index::PbfBlobIndex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PbfInfoRequest {
    pub input: PathBuf,
}

/// A PBF's header and block layout.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PbfInfoReport {
    pub input: PathBuf,
    /// The file's size.
    pub bytes: u64,
    /// Data blocks.
    pub blobs: usize,
    /// The box the header declares, west, south, east, north in degrees.
    pub bounds: Option<[f64; 4]>,
    /// How current the data is (the header's replication timestamp), in
    /// seconds since 1970 and as an RFC 3339 time.
    pub osm_data_timestamp: Option<i64>,
    pub osm_data_time: Option<String>,
    pub replication_sequence_number: Option<i64>,
    /// The replication server whose diffs continue the file.
    pub replication_base_url: Option<String>,
    pub required_features: Vec<String>,
    pub optional_features: Vec<String>,
    pub writing_program: Option<String>,
    pub source: Option<String>,
    /// The header declares `Sort.Type_then_ID`.
    pub sorted_by_type_then_id: bool,
    /// The header declares `LocationsOnWays`.
    pub locations_on_ways: bool,
    /// Required features this compiler cannot read (`HistoricalInformation`
    /// for a history file); empty when it reads the file.
    pub unsupported_features: Vec<String>,
}

/// Reads `request.input`'s header and blob framing; instant on any size of
/// file. It reports one progress message and does not check for a cancel.
pub fn run_pbf_info(
    request: &PbfInfoRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    _cancelled: &dyn Fn() -> bool,
) -> Result<PbfInfoReport, CompileError> {
    progress("pbf_info", "Reading the header", None);
    let index = PbfBlobIndex::scan(&request.input)
        .map_err(|e| CompileError::InvalidRequest(format!("{}: {e}", request.input.display())))?;
    let header = index.header();
    Ok(PbfInfoReport {
        input: request.input.clone(),
        bytes: index.file_len(),
        blobs: index.len(),
        bounds: header
            .bounds
            .map(|bounds| [bounds.west, bounds.south, bounds.east, bounds.north]),
        osm_data_timestamp: header.replication_timestamp,
        osm_data_time: header.replication_timestamp.map(crate::omt::rfc3339),
        replication_sequence_number: header.replication_sequence_number,
        replication_base_url: header.replication_base_url.clone(),
        required_features: header.required_features.clone(),
        optional_features: header.optional_features.clone(),
        writing_program: header.writing_program.clone(),
        source: header.source.clone(),
        sorted_by_type_then_id: header.sorted_type_then_id(),
        locations_on_ways: header.locations_on_ways(),
        unsupported_features: header
            .unsupported_required_features()
            .into_iter()
            .map(String::from)
            .collect(),
    })
}
