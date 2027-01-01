//! Native Rust port of the OpenMapTiles 3.16 profile pinned by Planetiler 0.10.2.
//! This profile is experimental: see the parity ledger before treating output
//! as interchangeable with Planetiler. No Java or external GIS process is used.
mod box_sweep;
mod float_repair;
mod ingest;
pub(crate) use ingest::{
    global_membership_keys, is_area_relation, profile_relation_tags_eligible,
    profile_route_relation, read_stage_relation, route_order,
};
pub(crate) use store::GENERATOR;
pub(crate) mod input_area;
mod interior_point;
mod java_hashmap;
mod jts_buffer;
mod jts_intersection;
mod labels;
mod land;
mod line_merge;
mod member_ways;
mod merge_cache;
mod nearby;
mod packed_feature;
mod pipeline;
mod polygon_validity;
pub(crate) mod profile;
mod record_codec;
mod render;
mod render_dump;
mod repair;
mod sar;
pub(crate) mod schema;
mod schema_merge;
mod selection;
mod simplify;
mod snap_round;
mod spill;
mod store;
mod supplements;
mod transport;
mod types;
mod water;

use crate::compile_area::{Region, TileCoverage};
use crate::control::{CompileStage, Control};
use crate::output::PartialArchive;
use crate::sources::SupplementalDataset;
use crate::{ArchiveCenter, CompileArea, CompileBounds, archive::ArchiveOptions};
pub use merge_cache::{MergeCacheOptions, MergeCacheStats, merge_cache_path};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::{sync::Arc, time::Instant};

pub use labels::LANGUAGES;
pub use sar::{LAYER as SAR_LAYER, SCHEMA_VERSION as SAR_SCHEMA_VERSION};
pub(crate) use selection::{resolve_languages, select_layers};

/// The OpenMapTiles schema version the archives follow, written as the
/// metadata's `version` as OpenMapTiles does.
pub const OMT_SCHEMA_VERSION: &str = "3.16.0";
/// The OpenMapTiles commit the profile ports, as pinned by Planetiler 0.10.2.
pub const PROFILE_REVISION: &str = "91516fdf477915b1a985015811049b9b96c7f87e";
/// The layers of the OpenMapTiles schema, in the order the archives hold
/// them.
pub const LAYERS: [&str; 16] = [
    "water",
    "waterway",
    "landcover",
    "landuse",
    "mountain_peak",
    "park",
    "boundary",
    "aeroway",
    "transportation",
    "building",
    "water_name",
    "transportation_name",
    "place",
    "housenumber",
    "poi",
    "aerodrome_label",
];

/// The compile [`crate::compile_basemap`] runs once the request's datasets
/// are in place and its area is read. All inputs are local. Supplemental
/// archives are the pinned Planetiler inputs.
#[derive(Debug, Clone)]
pub(crate) struct OpenMapTilesRequest {
    pub input_pbf: PathBuf,
    pub sources: PathBuf,
    pub output: PathBuf,
    pub temp_dir: PathBuf,
    /// The box to compile; one whose west is greater than its east crosses
    /// the antimeridian. Longitudes past ±180 are moved into range (see
    /// [`CompileBounds::normalized`]).
    pub bounds: CompileBounds,
    /// Limits the compile to the tiles this area covers, within `bounds`.
    pub area: Option<CompileArea>,
    /// Where viewers start [default: the middle of the area or bounds, at the
    /// highest zoom that shows all of it].
    pub center: Option<ArchiveCenter>,
    /// Metadata and tile compression of the archive.
    pub archive: ArchiveOptions,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub threads: usize,
    /// The layers to write, from [`LAYERS`] [default: all of them]. Each one
    /// is identical to the same layer of a full build; the archive's metadata
    /// lists only these. [`select_layers`] makes this list from either the
    /// layers to write or those to leave out.
    pub layers: Option<Vec<String>>,
    /// The `name:<lang>` attributes to write, as Planetiler's `--languages`
    /// takes them (see [`resolve_languages`]) [default: every language in
    /// [`LANGUAGES`]]. `name`, `name_en`, `name_de`, `name_int`, `name:latin`
    /// and `name:nonlatin` are written regardless.
    pub languages: Option<Vec<String>>,
    /// Supplemental datasets to compile without; `sources` need not hold
    /// them. The archive's metadata (`omitted_sources`) and the result list
    /// them, and [`SupplementalDataset::without_warning`] says what the map
    /// lacks.
    pub omit_sources: Vec<SupplementalDataset>,
    /// Reads only the OSM objects in and near the area (`bounds`, within
    /// `area`'s box), so a small area compiles from a large extract in
    /// seconds. The tiles at `max_zoom` keep the content a full read gives
    /// them; lower zooms show only what lies near the area.
    pub area_only: bool,
    /// The memory the tile sort may hold [default: half of what is available
    /// when rendering starts]; see [`crate::BasemapRequest::sort_memory`].
    pub sort_memory: Option<u64>,
    /// The memory plan's budget, to resize the sort's share once the extract
    /// is indexed; `None` keeps `sort_memory` throughout.
    pub memory_budget: Option<crate::resources::Budget>,
    /// The archive format to write.
    pub format: crate::OutputFormat,
    /// The merge cache to write and reuse.
    pub merge_cache: merge_cache::MergeCacheOptions,
    /// Layers of other vector data, written after the profile's layers.
    pub data_layers: Vec<crate::DataLayer>,
    /// The schema to compile with, or `None` for OpenMapTiles. `layers` are
    /// its layers then, and `languages` chooses among its `{lang}`
    /// attributes.
    pub schema: Option<Arc<schema::Schema>>,
    /// Where to write the features as GeoParquet, beside the archive. They
    /// are written to the export's `.part` directory; the caller moves it
    /// into place.
    pub features: Option<crate::features::FeatureExport>,
}
/// Whether a compile with these options is one the parity measurement covers
/// (docs/parity.md): Planetiler's default languages, every supplemental
/// dataset, a full read of the extract and zoom 14 at the top. A selection of
/// layers is covered, since each layer is the same as in a full build.
fn parity_verified(request: &OpenMapTilesRequest) -> bool {
    // Data layers of their own leave the profile's layers as they are; one
    // that adds to a profile layer changes it.
    let profile_layers_untouched = request
        .data_layers
        .iter()
        .all(|data| !LAYERS.contains(&data.layer.as_str()) && data.layer.as_str() != SAR_LAYER);
    profile_layers_untouched
        && request.schema.is_none()
        && request.languages.is_none()
        && request.omit_sources.is_empty()
        && !request.area_only
        && request.max_zoom == 14
}

/// How current the OSM data of a compile is, from the extract's header. The
/// archive's metadata carries it as `osm_data_timestamp`,
/// `osm_replication_sequence` and `osm_replication_url`; each is left out
/// when the header doesn't say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OsmDataInfo {
    /// The moment the data is current to, in seconds since the Unix epoch:
    /// the header's `osmosis_replication_timestamp`, which Geofabrik sets and
    /// `update` advances with every change file it applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replication_timestamp: Option<i64>,
    /// The replication sequence number the data is current to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replication_sequence_number: Option<i64>,
    /// The replication server whose diffs continue the data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replication_base_url: Option<String>,
}

impl OsmDataInfo {
    fn from_header(header: &osm_pbf_ingest::blob_index::PbfFileHeader) -> Self {
        Self {
            replication_timestamp: header.replication_timestamp,
            replication_sequence_number: header.replication_sequence_number,
            replication_base_url: header.replication_base_url.clone(),
        }
    }

    /// How current the extract at `pbf` is, from its header; empty where the
    /// header can't be read or doesn't say. For archives compiled beside the
    /// basemap, here or by other tools, so that every archive compiled from one
    /// extract names the same data ([`OsmDataInfo::with_metadata`]).
    pub fn of_extract(pbf: &std::path::Path) -> Self {
        osm_pbf_ingest::blob_index::PbfBlobIndex::scan(pbf)
            .map(|index| Self::from_header(index.header()))
            .unwrap_or_default()
    }

    /// The replication timestamp as an RFC 3339 UTC time, such as
    /// `2026-11-18T20:21:22Z`.
    pub fn timestamp_rfc3339(&self) -> Option<String> {
        self.replication_timestamp.map(rfc3339)
    }

    /// `osm_data_timestamp`, `osm_replication_sequence` and
    /// `osm_replication_url`, each only where known.
    pub(crate) fn fields(&self) -> Vec<(&'static str, serde_json::Value)> {
        let mut fields = Vec::new();
        if let Some(time) = self.timestamp_rfc3339() {
            fields.push(("osm_data_timestamp", serde_json::json!(time)));
        }
        if let Some(sequence) = self.replication_sequence_number {
            fields.push(("osm_replication_sequence", serde_json::json!(sequence)));
        }
        if let Some(url) = &self.replication_base_url {
            fields.push(("osm_replication_url", serde_json::json!(url)));
        }
        fields
    }

    /// An archive's metadata, the JSON object `base`, with `osm_data_timestamp`,
    /// `osm_replication_sequence` and `osm_replication_url` after its own where
    /// known; `base` as it is when none are.
    pub fn with_metadata(&self, base: &str) -> String {
        with_fields(base, &self.fields())
    }

    /// Adds `fields` to an archive's metadata.
    pub(crate) fn add_to(&self, metadata: &mut serde_json::Value) {
        for (key, value) in self.fields() {
            metadata[key] = value;
        }
    }
}

/// The JSON object `base` with `fields` after its own, its bytes kept as they
/// are when there are none: for metadata whose text is fixed.
pub(crate) fn with_fields(base: &str, fields: &[(&str, serde_json::Value)]) -> String {
    let Some(open) = base.trim_end().strip_suffix('}') else {
        return base.to_owned();
    };
    let mut text = open.to_owned();
    for (key, value) in fields {
        text.push(',');
        text.push_str(&serde_json::json!(key).to_string());
        text.push(':');
        text.push_str(&value.to_string());
    }
    text.push('}');
    text
}

/// Seconds since the Unix epoch as an RFC 3339 UTC time.
pub(crate) fn rfc3339(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    // Days to a civil date, after Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second_of_day / 3600,
        second_of_day / 60 % 60,
        second_of_day % 60
    )
}

/// What a compile wrote into the archive, and how long it took.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CompileResult {
    /// The schema and its version, such as `OpenMapTiles 3.16.0 (native
    /// experimental port)`.
    pub schema: String,
    /// The profile's source revision ([`PROFILE_REVISION`]).
    pub profile_revision: String,
    /// Whether this profile's output is verified against its reference
    /// compiler (Planetiler for OpenMapTiles): `true` for the compiles the
    /// parity measurement covers (`docs/parity.md`): Planetiler's default
    /// languages, every supplemental dataset, a full read of the extract and
    /// zoom 14 at the top.
    pub parity_verified: bool,
    /// Source features read: OSM objects and supplemental records.
    pub sources_processed: u64,
    /// Features the profile made from them.
    pub profile_features: u64,
    /// Tiles written.
    pub tiles: u64,
    pub supplement_seconds: f64,
    pub osm_seconds: f64,
    pub sort_encode_write_seconds: f64,
    pub total_seconds: f64,
    /// Problems that did not stop the compile, such as source geometries that
    /// could not be assembled.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Sizes of the tiles written, per zoom and layer, and the largest
    /// tiles. Tiles above `TileStats::warning_bytes` also produce a warning.
    #[serde(default)]
    pub tile_stats: crate::tile_stats::TileStats,
    /// The [ids](SupplementalDataset::id) of the supplemental datasets the
    /// compile was asked to leave out, as the archive's metadata lists them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted_sources: Vec<String>,
    /// What the merge cache did, when the compile used one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_cache: Option<MergeCacheStats>,
    /// How current the OSM data is, as the archive's metadata records it.
    #[serde(default)]
    pub osm_data: OsmDataInfo,
    /// What each of the request's data layers read, in the request's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_layers: Vec<crate::DataLayerReport>,
    /// The features written as GeoParquet, when the request asked for them
    /// (`BasemapRequest::features`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<crate::features::FeatureExportReport>,
}

/// The OpenMapTiles profile's state. Supplements fill it serially;
/// afterwards workers only read it and report what each OSM source adds as a
/// `Contribution`.
#[derive(Default)]
pub(crate) struct OmtProfile {
    water: water::State,
    labels: labels::State,
    transport: transport::State,
    /// Whether the opt-in `sar` layer is written; when it is not, its rules
    /// are not evaluated at all.
    sar: bool,
}

#[derive(Default)]
pub(crate) struct Contribution {
    water: water::Contribution,
    labels: labels::Contribution,
    transport: transport::Contribution,
}

impl profile::Contribution for Contribution {
    fn is_empty(&self) -> bool {
        self.water.is_empty() && self.labels.is_empty() && self.transport.is_empty()
    }
}

impl profile::Profile for OmtProfile {
    type Contribution = Contribution;

    /// Evaluates a source serially, applying what it contributes at once.
    fn process(&mut self, source: &types::Source, features: &mut Vec<types::Feature>) {
        land::process(source, features);
        transport::process(source, features);
        self.water.process(source, features);
        self.labels.process(source, features);
        if self.sar {
            sar::process(source, features);
        }
    }

    /// Evaluates an OSM source; the layers append in the order land, transport,
    /// water, labels, then `sar` when it is written.
    fn evaluate(
        &self,
        source: &types::Source,
        features: &mut Vec<types::Feature>,
        contribution: &mut Contribution,
    ) {
        land::process(source, features);
        transport::evaluate(source, features, &mut contribution.transport);
        self.water
            .evaluate(source, features, &mut contribution.water);
        self.labels
            .evaluate(source, features, &mut contribution.labels);
        if self.sar {
            sar::process(source, features);
        }
    }

    /// Replays one source's contribution; call in source order.
    fn apply(&mut self, contribution: Contribution) {
        self.water.apply(contribution.water);
        self.labels.apply(contribution.labels);
        self.transport.apply(contribution.transport);
    }

    /// Features that need every OSM source: lakes, river members, transit
    /// stops, country borders.
    fn finish(&mut self, deferred: &mut Vec<types::Feature>) {
        self.water.finish(deferred);
        self.labels.finish(deferred);
        self.transport.finish(deferred);
    }
}

/// The middle of the bounds, or a point inside the area when the middle is
/// not, at the highest zoom that shows all of the bounds.
fn default_center(
    bounds: CompileBounds,
    area: Option<&CompileArea>,
    min_zoom: u8,
    max_zoom: u8,
) -> ArchiveCenter {
    let (mut longitude, mut latitude) = (bounds.center_longitude(), bounds.center_latitude());
    if let Some(area) = area
        && !area.contains(longitude, latitude)
        && let Some((x, y)) = area.interior_point()
        && bounds.contains(x, y)
    {
        (longitude, latitude) = (x, y);
    }
    ArchiveCenter {
        longitude,
        latitude,
        zoom: bounds.fit_zoom().clamp(min_zoom, max_zoom),
    }
}

/// Checks the request's settings without reading anything.
pub(crate) fn validate(request: &OpenMapTilesRequest) -> Result<(), String> {
    if request.min_zoom > request.max_zoom || request.max_zoom > crate::ZoomRange::LIMIT {
        return Err(format!(
            "OpenMapTiles port supports zooms 0 through {}",
            crate::ZoomRange::LIMIT
        ));
    }
    if request.threads == 0 {
        return Err("threads must be positive".into());
    }
    if request.archive.gzip_level > crate::tile_gzip::MAX_LEVEL {
        return Err(format!(
            "the gzip level must be 0 to 9, got {}",
            request.archive.gzip_level
        ));
    }
    match &request.schema {
        None => {
            selection::Selection::new(request.layers.as_deref(), request.languages.as_deref())?;
        }
        Some(schema) => {
            schema.languages_for(request.languages.as_deref())?;
            schema::LayerFilter::new(schema, request.layers.as_deref())?;
        }
    }
    check_data_layers(request, &Layers::new(request)?)?;
    check_bounds(request.bounds)?;
    if let Some(center) = request.center {
        check_center(
            center,
            crate::ZoomRange::new(request.min_zoom, request.max_zoom).map_err(|e| e.to_string())?,
        )?;
    }
    Ok(())
}

/// Checks the data layers: each on its own, and that one named like a
/// profile layer adds to a layer that is written. Two data layers may share
/// a name; their features then go into one layer.
fn check_data_layers(request: &OpenMapTilesRequest, layers: &Layers) -> Result<(), String> {
    let zoom =
        crate::ZoomRange::new(request.min_zoom, request.max_zoom).map_err(|e| e.to_string())?;
    for data in &request.data_layers {
        data.validate(zoom).map_err(|e| e.to_string())?;
        let name = data.layer.as_str();
        if layers.is_profile_layer(name) && !layers.names().contains(&name) {
            return Err(format!(
                "data layer {name} adds to the profile's {name} layer, which this compile does \
                 not write"
            ));
        }
    }
    Ok(())
}

/// The layers an archive declares: the profile's written, then the data
/// layers not among them, in the request's order.
fn declared_layers<'a>(
    mut layers: Vec<&'a str>,
    data_layers: &'a [crate::DataLayer],
) -> Vec<&'a str> {
    for data in data_layers {
        if !layers.contains(&data.layer.as_str()) {
            layers.push(data.layer.as_str());
        }
    }
    layers
}

/// The archive's attribution, with each data layer's credit after it.
fn attribution(request: &OpenMapTilesRequest) -> String {
    let mut credits = request
        .data_layers
        .iter()
        .filter_map(|d| d.attribution.as_deref())
        .filter(|credit| !credit.is_empty())
        .peekable();
    if credits.peek().is_none() {
        return request.archive.attribution.clone();
    }
    // A schema's own attribution stands in for the default, as the
    // metadata would give it, so the credits go after that.
    let mut attribution = match &request.schema {
        Some(schema) if request.archive.attribution == ArchiveOptions::default().attribution => {
            schema
                .attribution
                .clone()
                .unwrap_or_else(|| store::OSM_ATTRIBUTION.to_owned())
        }
        _ => request.archive.attribution.clone(),
    };
    for credit in credits {
        if !attribution.contains(credit) {
            if !attribution.is_empty() {
                attribution.push(' ');
            }
            attribution.push_str(credit);
        }
    }
    attribution
}

/// Checks that `bounds` are finite and, once normalized, a box Web Mercator
/// can tile.
pub(crate) fn check_bounds(bounds: CompileBounds) -> Result<(), String> {
    let b = bounds;
    if ![b.north, b.south, b.east, b.west]
        .iter()
        .all(|v| v.is_finite())
    {
        return Err("invalid Web Mercator bounds: not finite".into());
    }
    let b = b.normalized();
    if b.north <= b.south || b.east == b.west || b.north > 85.051129 || b.south < -85.051129 {
        return Err(format!(
            "invalid Web Mercator bounds {} {} {} {}: they need S < N within ±85.051129 and W \
             different from E (W > E crosses the antimeridian)",
            b.west, b.south, b.east, b.north
        ));
    }
    Ok(())
}

/// Checks that `center` is a point Web Mercator shows, at a zoom written.
pub(crate) fn check_center(center: ArchiveCenter, zoom: crate::ZoomRange) -> Result<(), String> {
    if !(center.longitude.abs() <= 180.0 && center.latitude.abs() <= 85.051129)
        || !zoom.contains(center.zoom)
    {
        return Err(format!(
            "the center must be a longitude, a latitude within Web Mercator's and a zoom from \
             {} to {}",
            zoom.min(),
            zoom.max()
        ));
    }
    Ok(())
}

/// Compiles `request`. With `checkpoints`, the compile records the sort's
/// runs once every source is rendered, and takes them up again when an
/// earlier attempt recorded them, going straight to writing the tiles.
pub(crate) fn compile(
    request: &OpenMapTilesRequest,
    control: &Control,
    mut progress: impl FnMut(&str),
    checkpoints: Option<&crate::resume::Checkpoints>,
) -> Result<CompileResult, String> {
    validate(request)?;
    let layers = Layers::new(request)?.with_data_layers(&request.data_layers);
    let b = request.bounds.normalized();
    let bounds = match &request.area {
        Some(area) => b
            .intersection(area.bounds())
            .ok_or("the area lies outside the bounds")?,
        None => b,
    };
    let center = match request.center {
        Some(center) => center,
        None => default_center(
            bounds,
            request.area.as_ref(),
            request.min_zoom,
            request.max_zoom,
        ),
    };
    let region = Region::new(
        bounds,
        request
            .area
            .as_ref()
            .map(|area| Arc::new(TileCoverage::new(area, request.min_zoom, request.max_zoom))),
    );
    if request.output.exists() {
        return Err(format!(
            "refusing to replace existing archive {}",
            request.output.display()
        ));
    }
    std::fs::create_dir_all(&request.temp_dir).map_err(|e| e.to_string())?;
    if let Some(parent) = request.output.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let start = Instant::now();
    let mut warnings = Vec::new();
    // Opened first, so that an index that cannot be used fails at once.
    let mut cache = merge_cache::MergeCache::open(
        &request.merge_cache,
        &request.temp_dir,
        request.archive.gzip_level,
        request.archive.tile_format,
        &mut warnings,
    )?;
    let cache_warnings = warnings.len();
    let (store, rendered) = match checkpoints.and_then(|c| Some((c, c.rendered()?))) {
        Some((checkpoints, rendered)) => {
            let store =
                store::Store::resume(&request.temp_dir, &rendered.sort, checkpoints.clone())?;
            warnings.extend(rendered.warnings.iter().cloned());
            (store, rendered)
        }
        None => {
            let mut store = store::Store::new(&request.temp_dir)?;
            let mut rendered = match &layers {
                Layers::OpenMapTiles(selection) => render(
                    request,
                    control,
                    &mut progress,
                    OmtProfile {
                        sar: selection.has_layer(SAR_LAYER),
                        ..OmtProfile::default()
                    },
                    Arc::new(selection.clone()),
                    supplements::Read {
                        // The ocean polygons only make water features.
                        water_polygons: selection.has_layer("water")
                            && !request
                                .omit_sources
                                .contains(&SupplementalDataset::WaterPolygons),
                        natural_earth: !request
                            .omit_sources
                            .contains(&SupplementalDataset::NaturalEarth),
                        lake_centerlines: !request
                            .omit_sources
                            .contains(&SupplementalDataset::LakeCenterlines),
                    },
                    bounds,
                    region,
                    &mut store,
                    &mut warnings,
                )?,
                Layers::Schema(schema, filter) => render(
                    request,
                    control,
                    &mut progress,
                    schema::SchemaProfile::new(schema.clone(), request.max_zoom)
                        .with_languages(schema.languages_for(request.languages.as_deref())?),
                    Arc::new(filter.clone()),
                    supplements::Read {
                        water_polygons: schema.reads_water_polygons()
                            && !request
                                .omit_sources
                                .contains(&SupplementalDataset::WaterPolygons),
                        natural_earth: false,
                        lake_centerlines: false,
                    },
                    bounds,
                    region,
                    &mut store,
                    &mut warnings,
                )?,
            };
            if let Some(checkpoints) = checkpoints {
                rendered.sort = store.checkpoint(checkpoints.clone())?;
                rendered.warnings = warnings[cache_warnings..].to_vec();
                checkpoints.commit_rendered(rendered.clone())?;
            }
            (store, rendered)
        }
    };
    let crate::resume::Rendered {
        sources_processed,
        profile_features,
        supplement_seconds,
        osm_seconds,
        osm_data,
        data_layers,
        features,
        ..
    } = rendered;
    let finish_start = Instant::now();
    let message = format!("Sorting, encoding and writing {}", request.format.name());
    progress(&message);
    control.stage(CompileStage::WriteTiles, &message)?;
    // The archive is written beside the output and moved into place, so a
    // failed or interrupted compile never leaves a partial archive at the
    // output path, where it would block the next attempt.
    let partial = PartialArchive::create(&request.output, request.format)?;
    let omitted_sources = SupplementalDataset::ALL
        .into_iter()
        .filter(|dataset| request.omit_sources.contains(dataset))
        .filter(|dataset| layers.reads(*dataset))
        .map(SupplementalDataset::id)
        .collect::<Vec<_>>();
    let archive_options = ArchiveOptions {
        attribution: attribution(request),
        ..request.archive.clone()
    };
    let data_metadata = data_layers
        .iter()
        .map(|report| {
            serde_json::json!({
                "id": report.layer,
                "file": report.file,
                "format": report.format,
                "features": report.read.features,
            })
        })
        .collect::<Vec<_>>();
    let header = store::ArchiveHeader {
        bounds,
        center,
        options: &archive_options,
        min_zoom: request.min_zoom,
        max_zoom: request.max_zoom,
        layers: &declared_layers(layers.names(), &request.data_layers),
        schema: request.schema.as_deref(),
        omitted_sources: &omitted_sources,
        osm_data: &osm_data,
        data_layers: &data_metadata,
    };
    let tile_stats =
        store.finish_cached(&partial, &header, request.threads, control, cache.as_mut())?;
    control.check()?;
    partial.persist(&request.output)?;
    let merge_cache = match cache {
        Some(mut cache) => {
            let mut index_bytes = 0;
            if let Some(writer) = cache.writer.take() {
                // Written beside the archive, then moved over any index an
                // earlier archive of this name left.
                let path = merge_cache_path(&request.output);
                let mut partial = path.as_os_str().to_owned();
                partial.push(format!(".{}.partial", std::process::id()));
                let partial = PathBuf::from(partial);
                let written = writer
                    .finish(&partial, request.archive.gzip_level, &request.output)
                    .and_then(|bytes| {
                        let _ = std::fs::remove_file(&path);
                        std::fs::rename(&partial, &path)
                            .map(|()| bytes)
                            .map_err(|e| format!("Failed to write {}: {e}", path.display()))
                    });
                match written {
                    Ok(bytes) => index_bytes = bytes,
                    Err(error) => {
                        let _ = std::fs::remove_file(&partial);
                        warnings.push(format!("the merge cache was not written: {error}"));
                    }
                }
            }
            Some(cache.counters.stats(index_bytes))
        }
        None => None,
    };
    warnings.extend(tile_stats.warning());
    let (schema, profile_revision) = match &request.schema {
        None => (
            format!("OpenMapTiles {OMT_SCHEMA_VERSION} (native experimental port)"),
            PROFILE_REVISION.to_owned(),
        ),
        Some(schema) => (
            match &schema.version {
                Some(version) => format!("{} {version} (configured schema)", schema.name()),
                None => format!("{} (configured schema)", schema.name()),
            },
            schema.digest.clone(),
        ),
    };
    Ok(CompileResult {
        schema,
        profile_revision,
        parity_verified: parity_verified(request),
        sources_processed,
        profile_features,
        tiles: tile_stats.tiles(),
        supplement_seconds,
        osm_seconds,
        sort_encode_write_seconds: finish_start.elapsed().as_secs_f64(),
        total_seconds: start.elapsed().as_secs_f64(),
        warnings,
        tile_stats,
        omitted_sources: omitted_sources.into_iter().map(String::from).collect(),
        merge_cache,
        osm_data,
        data_layers,
        features,
    })
}

/// The layers a compile writes, and the schema they come from.
enum Layers {
    OpenMapTiles(selection::Selection),
    Schema(Arc<schema::Schema>, schema::LayerFilter),
}

impl Layers {
    fn new(request: &OpenMapTilesRequest) -> Result<Self, String> {
        Ok(match &request.schema {
            None => Self::OpenMapTiles(selection::Selection::new(
                request.layers.as_deref(),
                request.languages.as_deref(),
            )?),
            Some(schema) => Self::Schema(
                schema.clone(),
                schema::LayerFilter::new(schema, request.layers.as_deref())?,
            ),
        })
    }

    /// The same layers, also writing the data layers named like none of
    /// the profile's.
    fn with_data_layers(self, data_layers: &[crate::DataLayer]) -> Self {
        let names = data_layers.iter().map(|d| d.layer.as_str());
        match self {
            Self::OpenMapTiles(selection) => Self::OpenMapTiles(selection.with_data_layers(names)),
            Self::Schema(schema, filter) => {
                let filter = filter.with_data_layers(names);
                Self::Schema(schema, filter)
            }
        }
    }

    /// Whether `name` is one of the profile's layers, written or not.
    fn is_profile_layer(&self, name: &str) -> bool {
        match self {
            Self::OpenMapTiles(_) => LAYERS.contains(&name) || name == SAR_LAYER,
            Self::Schema(schema, _) => schema.layers().contains(&name),
        }
    }

    /// The profile's layers written, in the order the metadata lists them.
    fn names(&self) -> Vec<&str> {
        match self {
            Self::OpenMapTiles(selection) => selection.layers(),
            Self::Schema(schema, filter) => filter.layers(schema),
        }
    }

    /// Whether the schema reads `dataset` at all, so that leaving it out
    /// changes the map.
    fn reads(&self, dataset: SupplementalDataset) -> bool {
        match self {
            Self::OpenMapTiles(_) => true,
            Self::Schema(schema, _) => {
                dataset == SupplementalDataset::WaterPolygons && schema.reads_water_polygons()
            }
        }
    }
}

/// Reads the supplemental datasets and the OSM extract and renders every
/// source into `store`'s sort, returning the counts and the OSM data's
/// currency. The sort checkpoint it returns is empty.
#[allow(clippy::too_many_arguments)]
fn render<P: profile::Profile>(
    request: &OpenMapTilesRequest,
    control: &Control,
    mut progress: impl FnMut(&str),
    mut profile: P,
    filter: Arc<dyn profile::FeatureFilter>,
    read: supplements::Read,
    bounds: CompileBounds,
    region: Region,
    store: &mut store::Store,
    warnings: &mut Vec<String>,
) -> Result<crate::resume::Rendered, String> {
    let start = Instant::now();
    let mut pipeline = pipeline::Pipeline::new(
        store,
        request.threads,
        pipeline::sort_budget(
            request.threads,
            request.sort_memory,
            shard_input_bytes().or_else(|| {
                input_bytes(
                    &request.input_pbf,
                    Some(&input_area::InputArea::new(bounds, request.max_zoom)),
                )
            }),
        ),
        region,
        (request.min_zoom, request.max_zoom),
        filter,
        control.flag(),
        request
            .features
            .as_ref()
            .map(|_| request.temp_dir.join("feature-spill")),
    )?;
    let mut sources_processed = 0;
    let mut profile_features = 0;
    // Supplement sources run here, in order, because they fill the state that
    // OSM sources read; their ordinals are plain counters, below every OSM
    // source's. Reuse the small output buffer across source callbacks.
    let mut features = Vec::with_capacity(8);
    let mut process = |source: types::Source| -> Result<(), String> {
        profile.process(&source, &mut features);
        profile_features += features.len() as u64;
        pipeline.push_source(sources_processed, &mut features)?;
        sources_processed += 1;
        Ok(())
    };
    let message = "Reading supplemental sources";
    progress(message);
    control.stage(CompileStage::ReadSources, message)?;
    let sources_stage = crate::stage_profile::Stage::start("read_sources");
    supplements::read_sources(
        &request.sources,
        &request.temp_dir,
        bounds,
        read,
        control,
        &mut process,
        warnings,
    )?;
    drop(sources_stage);
    let mut data_layers = Vec::with_capacity(request.data_layers.len());
    if !request.data_layers.is_empty() {
        let data_stage = crate::stage_profile::Stage::start("read_data_layers");
        for data in &request.data_layers {
            let message = format!(
                "Reading data layer {} from {}",
                data.layer,
                data.source.path.display()
            );
            progress(&message);
            control.stage(CompileStage::ReadSources, &message)?;
            let report = read_data_layer(
                data,
                bounds,
                (request.min_zoom, request.max_zoom),
                control,
                &mut |features| {
                    profile_features += features.len() as u64;
                    pipeline.push_source(sources_processed, features)?;
                    sources_processed += 1;
                    Ok(())
                },
            )?;
            if report.read.features == 0 {
                warnings.push(format!(
                    "data layer {} has no features within the compile's bounds ({} outside, {} \
                     without geometry)",
                    report.layer, report.read.outside_bounds, report.read.without_geometry
                ));
            }
            data_layers.push(report);
        }
        drop(data_stage);
    }
    let supplement_seconds = start.elapsed().as_secs_f64();
    control.stage(CompileStage::IndexOsm, "Indexing the OSM extract")?;
    let osm_start = Instant::now();
    // Workers assemble and evaluate OSM sources against the now read-only
    // profile, then everything they accumulated is replayed in source order.
    let profile = Arc::new(profile);
    // Experiment (spatial sharding): OTC_SHARDS="path|west,south,east,north;…"
    // reads each shard extract in turn into the same sort; each renders only
    // the objects anchored in its box. The contributions of every shard are
    // replayed together below, so the profile finishes once, globally.
    // A shard is `path|w,s,e,n`, or `path|poly:file.poly` for an extract
    // that owns its polygon less the polygons of the shards before it.
    let shards = std::env::var("OTC_SHARDS")
        .ok()
        .map(
            |spec| -> Result<Vec<(PathBuf, ingest::Ownership)>, String> {
                let mut earlier: Vec<Arc<ingest::AreaPoly>> = Vec::new();
                let rendered = Arc::default();
                let deferred = Arc::default();
                spec.split(';')
                    .filter(|s| !s.is_empty())
                    .map(|shard| {
                        let (path, area) = shard.split_once('|').ok_or("path|w,s,e,n")?;
                        let own = if let Some(poly) = area.strip_prefix("poly:") {
                            let polygon = Arc::new(ingest::AreaPoly::read_poly(poly.as_ref())?);
                            let own = ingest::Ownership {
                                west: 0.0,
                                south: 0.0,
                                east: 0.0,
                                north: 0.0,
                                polygon: Some(polygon.clone()),
                                earlier: earlier.clone(),
                                rendered: Arc::clone(&rendered),
                                deferred: Arc::clone(&deferred),
                            };
                            earlier.push(polygon);
                            own
                        } else {
                            let v = area
                                .split(',')
                                .map(|x| x.parse::<f64>().map_err(|e| e.to_string()))
                                .collect::<Result<Vec<_>, _>>()?;
                            ingest::Ownership {
                                west: v[0],
                                south: v[1],
                                east: v[2],
                                north: v[3],
                                polygon: None,
                                earlier: Vec::new(),
                                rendered: Arc::default(),
                                deferred: Arc::default(),
                            }
                        };
                        Ok((PathBuf::from(path), own))
                    })
                    .collect()
            },
        )
        .transpose()?;
    let split = crate::split_extract::SplitExtract::open(&request.input_pbf)?;
    if let Some(schema) = &request.schema
        && split.is_some()
        && !schema.reads_only_area_relations()
    {
        return Err(format!(
            "the {} schema reads relations other than multipolygons and boundaries, which a split \
             extract may hold incomplete; compile it from the extract itself",
            schema.name()
        ));
    }
    let osm_header = match shards {
        None if let Some(split) = &split => read_split(
            request,
            split,
            &input_area::InputArea::new(bounds, request.max_zoom),
            &mut pipeline,
            &profile,
            control,
            &mut progress,
            warnings,
        )?,
        None => ingest::read_osm(
            &request.input_pbf,
            &request.temp_dir,
            request.threads,
            &mut pipeline,
            &profile,
            control,
            request
                .area_only
                .then(|| input_area::InputArea::new(bounds, request.max_zoom)),
            request.memory_budget.as_ref(),
            None,
            None,
            &mut progress,
            warnings,
        )?,
        Some(shards) => {
            // OTC_GLOBAL_RELATIONS: the input's relations alone, such as
            // `osmium cat -t relation`, for the membership order.
            let global = std::env::var("OTC_GLOBAL_RELATIONS")
                .ok()
                .map(|path| ingest::global_membership_keys(path.as_ref(), &request.temp_dir))
                .transpose()?
                .map(|keys| ingest::GlobalOrder::Keys(Arc::new(keys)));
            let size = |path: &PathBuf| std::fs::metadata(path).map_or(0, |m| m.len());
            let total: u64 = shards.iter().map(|(path, _)| size(path)).sum();
            // OTC_SHARDS_DELETE=1: each shard is deleted once it has been
            // read, so that the shards' disk goes to the sort runs and the
            // archive instead (Europe: 35 GiB of shards). The input named on
            // the command line stays, even when it is a shard: the archive's
            // header is read from it, and a resumable compile's fingerprint
            // names it. A read stage cut short can't be run again, since the
            // shards before are gone; a checkpoint after it still resumes.
            let delete = std::env::var_os("OTC_SHARDS_DELETE").is_some_and(|v| v == "1");
            let input = std::fs::canonicalize(&request.input_pbf).ok();
            // The next shard's pass 1 runs while this shard's workers finish
            // its ways and render its relations (OTC_SHARDS_PIPELINE=0 turns
            // that off), and a thread reads the next shard into the page
            // cache while this one renders (OTC_SHARDS_PREFETCH=0). Neither
            // changes what is rendered: pass 1 reads only its own shard, and
            // the ordinals come from OSM IDs.
            let enabled = |name: &str| std::env::var_os(name).is_none_or(|v| v != "0");
            let pipelined = enabled("OTC_SHARDS_PIPELINE");
            let prefetch = enabled("OTC_SHARDS_PREFETCH");
            // Two node stores can exist at once, so each shard's goes in one
            // of two directories, in turn.
            let shard_temp = |number: usize| {
                if pipelined {
                    request.temp_dir.join(format!("shard-index-{}", number % 2))
                } else {
                    request.temp_dir.clone()
                }
            };
            // Stops a pass 1 ahead that is no longer wanted, after an error.
            let abandon = std::sync::atomic::AtomicBool::new(false);
            let abandoned = || abandon.load(std::sync::atomic::Ordering::Relaxed);
            let index = |number: usize, report: bool| -> Result<(ingest::Indexed, f64), String> {
                let start = Instant::now();
                let temp = shard_temp(number);
                std::fs::create_dir_all(&temp)
                    .map_err(|error| format!("could not create {}: {error}", temp.display()))?;
                let indexed = ingest::index_osm(
                    &shards[number].0,
                    &temp,
                    request.threads,
                    control,
                    None,
                    profile.relations(),
                    report,
                    &abandoned,
                )?;
                Ok((indexed, start.elapsed().as_secs_f64()))
            };
            let read = std::thread::scope(|scope| -> Result<(), String> {
                let mut ahead: Option<std::thread::ScopedJoinHandle<'_, _>> = None;
                let result = (|| -> Result<(), String> {
                    for (number, (path, own)) in shards.iter().enumerate() {
                        let shard_start = Instant::now();
                        // Each shard's pass 2 adds only its share of the input's.
                        let budget = request
                            .memory_budget
                            .map(|budget| budget.for_shard(size(path), total));
                        // Resets the peak resident size, so each shard reports its own.
                        let _ = std::fs::write("/proc/self/clear_refs", "5");
                        let (indexed, index_seconds) = match ahead.take() {
                            Some(handle) => handle
                                .join()
                                .map_err(|_| "the next shard's pass 1 panicked".to_string())??,
                            None => index(number, true)?,
                        };
                        let index_wait = shard_start.elapsed().as_secs_f64();
                        let next = shards.get(number + 1).map(|(next, _)| next);
                        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let prefetcher = next.filter(|_| prefetch).map(|next| {
                            let stop = Arc::clone(&stop);
                            scope.spawn(move || prefetch_file(next, &stop))
                        });
                        ingest::render_osm(
                            path,
                            indexed,
                            request.threads,
                            &mut pipeline,
                            &profile,
                            control,
                            None,
                            budget.as_ref(),
                            Some(ingest::Share::Shard(own.clone())),
                            global.clone(),
                            &mut progress,
                            &mut || {
                                if pipelined && next.is_some() {
                                    ahead = Some(scope.spawn(move || index(number + 1, false)));
                                }
                            },
                            warnings,
                        )?;
                        pipeline.sync()?;
                        // The next shard's pass 1 is reading it by now.
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                        let prefetched = prefetcher.and_then(|handle| handle.join().ok());
                        if delete
                            && std::fs::canonicalize(path).ok() != input
                            && let Err(error) = std::fs::remove_file(path)
                        {
                            warnings.push(format!(
                                "could not delete shard {}: {error}",
                                path.display()
                            ));
                        }
                        eprintln!(
                            "{}",
                            serde_json::json!({"shard": number, "path": path,
                                "seconds": shard_start.elapsed().as_secs_f64(),
                                "index_seconds": index_seconds,
                                "index_wait_seconds": index_wait,
                                "prefetched_bytes": prefetched,
                                "rss_hwm_kib": shard_hwm_kib()})
                        );
                    }
                    Ok(())
                })();
                if result.is_err() {
                    abandon.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                result
            });
            if pipelined {
                for number in 0..2 {
                    let _ = std::fs::remove_dir(shard_temp(number));
                }
            }
            read?;
            if let Some((_, own)) = shards.first()
                && own.polygon.is_some()
            {
                let rendered = own.rendered.lock().expect("rendered");
                let deferred = own.deferred.lock().expect("deferred");
                let nowhere = deferred.iter().filter(|id| !rendered.contains(id)).count();
                eprintln!(
                    "{}",
                    serde_json::json!({"area_relations_rendered": rendered.len(),
                        "held_incomplete": deferred.len(), "complete_nowhere": nowhere})
                );
            }
            osm_pbf_ingest::blob_index::PbfBlobIndex::scan(&request.input_pbf)
                .ok()
                .map(|index| index.header().clone())
        }
    };
    let mut profile = Arc::into_inner(profile).ok_or("Render workers still hold the profile")?;
    for (_, contribution) in pipeline.take_contributions() {
        profile.apply(contribution);
    }
    let osm_seconds = osm_start.elapsed().as_secs_f64();
    control.check()?;
    let drain_stage = crate::stage_profile::Stage::start("render_drain");
    let mut deferred = Vec::new();
    profile.finish(&mut deferred);
    profile_features += deferred.len() as u64;
    // The deferred features follow every source.
    pipeline.push_source(u64::MAX, &mut deferred)?;
    let totals = pipeline.finish(store)?;
    sources_processed += totals.sources;
    profile_features += totals.features;
    drop(pipeline);
    drop(drain_stage);
    let features = match &request.features {
        Some(export) => {
            progress("Writing the features as GeoParquet");
            Some(crate::features::write(export, totals.spills, &|| {
                control.check()
            })?)
        }
        None => None,
    };
    Ok(crate::resume::Rendered {
        sort: Default::default(),
        sources_processed,
        profile_features,
        supplement_seconds,
        osm_seconds,
        warnings: Vec::new(),
        osm_data: osm_header
            .as_ref()
            .map(OsmDataInfo::from_header)
            .unwrap_or_default(),
        data_layers,
        features,
    })
}

/// The bytes a compile reads of `input`: a file's size, or what an area takes
/// of a split extract, all of it when the area is not known. `None` when it
/// cannot be read.
pub(crate) fn input_bytes(
    input: &std::path::Path,
    area: Option<&input_area::InputArea>,
) -> Option<u64> {
    match crate::split_extract::SplitExtract::open(input).ok()? {
        Some(split) => Some(split.bytes(area)),
        None => Some(std::fs::metadata(input).ok()?.len()),
    }
}

/// Reads what `area` needs of a split extract: the parts that touch it, then
/// the objects that reach over one of them without a node there. Each object
/// is rendered from one of the files, with the ordinal its OSM ID gives it,
/// so the tiles are those of an area-only read of the whole extract.
#[allow(clippy::too_many_arguments)]
fn read_split<P: profile::Profile>(
    request: &OpenMapTilesRequest,
    split: &crate::split_extract::SplitExtract,
    area: &input_area::InputArea,
    pipeline: &mut pipeline::Pipeline<P>,
    profile: &Arc<P>,
    control: &Control,
    progress: &mut dyn FnMut(&str),
    warnings: &mut Vec<String>,
) -> Result<Option<osm_pbf_ingest::blob_index::PbfFileHeader>, String> {
    let order = ingest::GlobalOrder::Hits(Arc::new(split.route_order()?));
    let (mut files, boxes): (Vec<_>, Vec<_>) = split.parts(area).into_iter().unzip();
    files.push(split.wide());
    let boxes = Arc::new(boxes);
    let relations = Arc::default();
    let incomplete = Arc::new(std::sync::Mutex::new(ingest::Incomplete::default()));
    let size = |path: &PathBuf| std::fs::metadata(path).map_or(0, |m| m.len());
    let total = files.iter().map(size).sum::<u64>();
    let mut header = None;
    for (number, file) in files.iter().enumerate() {
        control.stage(
            CompileStage::IndexOsm,
            format!(
                "Indexing part {} of {} near the area",
                number + 1,
                files.len()
            ),
        )?;
        let own = ingest::PartOwnership {
            boxes: Arc::clone(&boxes),
            number,
            relations: Arc::clone(&relations),
            incomplete: Arc::clone(&incomplete),
        };
        let budget = request
            .memory_budget
            .map(|budget| budget.for_shard(size(file), total));
        let found = ingest::read_osm(
            file,
            &request.temp_dir,
            request.threads,
            pipeline,
            profile,
            control,
            Some(area.clone()),
            budget.as_ref(),
            Some(ingest::Share::Part(own)),
            Some(order.clone()),
            progress,
            warnings,
        )
        .map_err(|error| {
            if control.is_cancelled() {
                error
            } else {
                format!("{}: {error}", file.display())
            }
        })?;
        pipeline.sync()?;
        header = header.or(found);
    }
    let incomplete = *incomplete.lock().unwrap_or_else(|e| e.into_inner());
    warnings.extend(incomplete.warning());
    Ok(header)
}

/// Experiment (spatial sharding): the shards' bytes together, which the sort
/// spills in proportion to; the input named on the command line is then only
/// one shard (or an extract the shards came from).
fn shard_input_bytes() -> Option<u64> {
    let spec = std::env::var("OTC_SHARDS").ok()?;
    let total = spec
        .split(';')
        .filter_map(|shard| shard.split_once('|'))
        .filter_map(|(path, _)| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .sum::<u64>();
    (total > 0).then_some(total)
}

/// Experiment (spatial sharding): reads `path` into the page cache in 8 MiB
/// blocks until it ends or `stop` is set, so that the next shard's passes
/// find it there; returns the bytes read.
fn prefetch_file(path: &std::path::Path, stop: &std::sync::atomic::AtomicBool) -> u64 {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return 0;
    };
    let mut buffer = vec![0; 8 << 20];
    let mut read = 0;
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        match file.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(bytes) => read += bytes as u64,
        }
    }
    read
}

/// Experiment: the peak resident set size since the last reset, in KiB.
fn shard_hwm_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
}

/// How many features of a data layer travel to the renderers together.
const DATA_BATCH: usize = 64;

/// Reads one data layer and hands its features to `push` in batches,
/// each batch as one source.
fn read_data_layer(
    data: &crate::DataLayer,
    bounds: CompileBounds,
    zooms: (u8, u8),
    control: &Control,
    push: &mut dyn FnMut(&mut Vec<types::Feature>) -> Result<(), String>,
) -> Result<crate::DataLayerReport, String> {
    let zoom = crate::ZoomRange::new(zooms.0, zooms.1).map_err(|e| e.to_string())?;
    let (min_zoom, max_zoom) = data.zoom_range(zoom);
    let layer = data.layer.as_str();
    let mut batch = Vec::with_capacity(DATA_BATCH);
    // Features are read in and near the bounds: the tiles at the layer's
    // highest zoom get every feature that reaches them; lower zooms, like a
    // compile that reads only near its area, show what lies near it. The
    // renderers clip what is read to the tiles, buffer included.
    let margin = 360.0 / f64::from(1u32 << max_zoom);
    let read_bounds = if bounds.wraps() || bounds.width() + 2.0 * margin >= 360.0 {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            180.0,
            -180.0,
        )
    } else {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            bounds.east + margin,
            bounds.west - margin,
        )
        .normalized()
    };
    let mut seen = 0u64;
    let read = data.source.read_inner(Some(read_bounds), &mut |feature| {
        seen += 1;
        if seen.is_multiple_of(4096) {
            control.check()?;
        }
        let source = types::Source {
            id: feature.id,
            osm_id: feature.id as i64,
            kind: types::SourceKind::Supplement,
            source_layer: layer.to_string().into(),
            tags: Default::default(),
            geometry: geo_types::Geometry::Point(geo_types::Point::new(0.0, 0.0)),
            relations: Vec::new(),
        };
        let mut tile_feature = types::Feature::new(
            &source,
            layer.to_string(),
            feature.geometry,
            min_zoom,
            max_zoom,
        );
        tile_feature.attrs = data
            .tile_attributes(feature.properties)
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect();
        batch.push(tile_feature);
        if batch.len() >= DATA_BATCH {
            push(&mut batch)?;
        }
        Ok(())
    })?;
    if !batch.is_empty() {
        push(&mut batch)?;
    }
    let format = data.source.resolved_format().map_err(|e| e.to_string())?;
    Ok(crate::DataLayerReport {
        layer: layer.to_string(),
        file: data
            .source
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        format: format.id().to_string(),
        read,
    })
}

#[cfg(test)]
mod osm_data_tests {
    use super::*;

    #[test]
    fn replication_timestamps_print_as_rfc3339_utc() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        // Monaco's fixture header.
        assert_eq!(rfc3339(1_619_036_506), "2021-04-21T20:21:46Z");
        // A leap day and the last second of a year.
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_798_761_599), "2026-12-31T23:59:59Z");
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn metadata_records_the_osm_data_only_when_the_header_gives_it() {
        let bounds = CompileBounds::new(43.76, 43.72, 7.45, 7.40);
        let mut header = store::ArchiveHeader::for_test(bounds, 0, 14);
        let unknown = store::metadata_for_test(&header);
        assert_eq!(unknown["generator"], store::GENERATOR);
        for key in [
            "osm_data_timestamp",
            "osm_replication_sequence",
            "osm_replication_url",
        ] {
            assert!(unknown.get(key).is_none(), "{key} without a header");
        }
        let known = OsmDataInfo {
            replication_timestamp: Some(1_619_036_506),
            replication_sequence_number: Some(2947),
            replication_base_url: Some(
                "https://download.geofabrik.de/europe/monaco-updates".into(),
            ),
        };
        header.osm_data = &known;
        let metadata = store::metadata_for_test(&header);
        assert_eq!(metadata["osm_data_timestamp"], "2021-04-21T20:21:46Z");
        assert_eq!(metadata["osm_replication_sequence"], 2947);
        assert_eq!(
            metadata["osm_replication_url"],
            "https://download.geofabrik.de/europe/monaco-updates"
        );
    }
}
