//! The compile request of the worker protocol (`--request <request.json>`),
//! which `compile --request` also reads. `docs/formats.md` says when its
//! fields change. The worker also takes a jobs envelope
//! (`osm_tile_compiler::jobs`), told apart by its `abiVersion`.
use osm_tile_compiler::{
    BasemapRequest, LayerSelection, ReadScope, SourcesPolicy, SupplementalDataset,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompilerProcessRequest {
    input_pbf_path: PathBuf,
    /// More extracts to merge with `inputPbfPath` [default: none].
    #[serde(default)]
    extra_input_pbf_paths: Vec<PathBuf>,
    sources_dir: PathBuf,
    output_pmtiles_path: PathBuf,
    temp_dir: PathBuf,
    manifest_path: PathBuf,
    /// A GeoJSON or Osmosis `.poly` file limiting the compile to its area.
    #[serde(default)]
    polygon_path: Option<PathBuf>,
    /// Read only the OSM data in and near the polygon [default: no].
    #[serde(default)]
    area_only: bool,
    /// Layers to write [default: all]; not together with `excludeLayers`.
    #[serde(default)]
    layers: Option<Vec<String>>,
    /// Layers to leave out.
    #[serde(default)]
    exclude_layers: Option<Vec<String>>,
    /// `name:<lang>` languages to write, as `--languages` takes them
    /// [default: all the schema lists].
    #[serde(default)]
    languages: Option<Vec<String>>,
    /// Supplemental datasets to compile without, by id (`water_polygons`,
    /// `natural_earth`, `lake_centerlines`); they are not downloaded.
    #[serde(default)]
    omit_sources: Vec<String>,
    /// Whether to write the building levels beside the archive
    /// [default: no].
    #[serde(default)]
    building_levels: bool,
    /// Whether to also write the search-and-rescue layer `sar`
    /// [default: no].
    #[serde(default)]
    sar: bool,
    /// Whether the compile keeps checkpoints when interrupted and continues
    /// from them on the next request for the same output [default: no].
    #[serde(default)]
    resume: bool,
    /// The pieces to read the extract in, `"auto"` or 2 to 64, as `--shards`
    /// takes them [default: the extract is read whole].
    #[serde(default)]
    shards: Option<osm_tile_compiler::Shards>,
    /// The tiles' encoding, `mvt` or `mlt` [default: mvt].
    #[serde(default)]
    tile_format: osm_tile_compiler::TileFormat,
    /// The tile schema: `openmaptiles`, `shortbread` or a YAML file's path
    /// [default: openmaptiles].
    #[serde(default)]
    schema: Option<String>,
    /// How each tile is compressed, `gzip` or `none` [default: gzip].
    #[serde(default)]
    tile_compression: osm_tile_compiler::TileCompression,
    /// Layers of other vector data (`BasemapRequest::data_layers`), with
    /// snake_case or camelCase keys [default: none].
    #[serde(default)]
    data_layers: Vec<osm_tile_compiler::DataLayer>,
}

/// Reads the request at `path`: the compile it asks for, and where to write
/// its manifest. Every failure is the request's.
pub fn read(path: &Path) -> Result<(BasemapRequest, PathBuf), String> {
    parse(&read_bytes(path)?, path)
}

/// Reads the request file at `path`, either shape.
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path)
        .map_err(|error| format!("Failed to read compiler request {path:?}: {error}"))
}

/// Whether `bytes` hold a jobs envelope, `{"abiVersion": 1, "kind": ...,
/// "request": {...}}`, rather than a compile request: an object with an
/// `abiVersion`, which a compile request never has.
pub fn is_envelope(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .is_ok_and(|value| value.get("abiVersion").is_some())
}

/// Parses the compile request in `bytes`, read from `path`.
pub fn parse(bytes: &[u8], path: &Path) -> Result<(BasemapRequest, PathBuf), String> {
    let request: CompilerProcessRequest = serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid compiler request {path:?}: {error}"))?;
    let omit_sources = request
        .omit_sources
        .iter()
        .map(|id| {
            SupplementalDataset::from_id(id)
                .ok_or_else(|| format!("unknown supplemental dataset '{id}'"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut compile = BasemapRequest::new(
        request.input_pbf_path,
        request.output_pmtiles_path,
        request.sources_dir,
        request.temp_dir,
    );
    compile.extra_inputs = request.extra_input_pbf_paths;
    compile.sources_policy = SourcesPolicy::FetchAndVerify;
    compile.omit_sources = omit_sources;
    // `areaOnly` without a polygon reads the whole extract, as before.
    let read = if request.area_only && request.polygon_path.is_some() {
        ReadScope::NearArea
    } else {
        ReadScope::WholeExtract
    };
    compile.area.polygon = request.polygon_path.map(Into::into);
    compile.area.read = read;
    compile.layers = match (request.layers, request.exclude_layers) {
        (Some(_), Some(_)) => {
            return Err("give either the layers to write or those to leave out, not both".into());
        }
        (Some(only), None) => LayerSelection::only(only),
        (None, Some(except)) => LayerSelection::except(except),
        (None, None) => LayerSelection::All,
    };
    compile.languages = request.languages;
    compile.building_levels = request.building_levels;
    compile.sar = request.sar;
    compile.resume = request.resume;
    compile.shards = request.shards;
    compile.archive.tile_format = request.tile_format;
    if let Some(name) = request.schema {
        compile.schema = osm_tile_compiler::TileSchema::from_name_or_path(&name)?;
    }
    compile.archive.tile_compression = request.tile_compression;
    compile.data_layers = request.data_layers;
    Ok((compile, request.manifest_path))
}
