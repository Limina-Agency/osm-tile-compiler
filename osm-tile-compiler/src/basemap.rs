//! One call that does a whole compile, for apps that run it in their own
//! process, and for this crate's command line and worker.

use crate::building_levels::{BuildingLevelsReport, building_levels_path, has_building_layer};
use crate::control::{self, CompileError, CompileProgress, CompileStage, Control, RemoveOnDrop};
use crate::omt::{self, CompileResult, OpenMapTilesRequest};
use crate::request::{Area, LayerSelection, ReadScope, ZoomRange};
use crate::resume::{Checkpoints, ResumePoint};
use crate::shards::ShardSet;
use crate::sources::{self, CachedInput, FetchEvent, FetchMode, SupplementalDataset};
use crate::split_extract::SplitExtract;
use crate::{ArchiveCenter, CompileBounds, OutputFormat, archive::ArchiveOptions};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What to do about the supplemental datasets the compile reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourcesPolicy {
    /// Use what `sources` holds, unchecked; fail if a dataset not omitted is
    /// missing.
    UsePresent,
    /// Download the datasets missing from `sources`; keep the others
    /// unchecked.
    FetchMissing,
    /// Check every dataset against its recorded hash and download any that
    /// is missing or changed. Checking reads the 1.5 GB again.
    FetchAndVerify,
}

/// A compile of one PBF extract into a basemap.
///
/// Make one with [`BasemapRequest::new`] and set the fields that differ from
/// its defaults; more fields may be added in later versions, each with a
/// default that keeps today's behaviour.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BasemapRequest {
    /// The `.osm.pbf` extract, read in place, or the directory of a split
    /// extract ([`crate::run_pbf_split`]). A split extract compiles an area
    /// (bounds or a polygon), reading only the parts near it, and gives the
    /// tiles that [`ReadScope::NearArea`] gives from the whole extract.
    pub input_pbf: PathBuf,
    /// More extracts to compile together with `input_pbf`, for an area that
    /// crosses an extract's edge (the Tatras lie in Poland and Slovakia)
    /// [default: none]. They are merged first into one file in the scratch
    /// directory (the `MergeExtracts` stage), which needs about as much
    /// scratch space as the extracts take; objects they share are read once,
    /// from the extract with the newest replication timestamp. Every extract
    /// must be sorted by type then id, as Geofabrik's are. Without
    /// [`Area::bounds`], the area is the box around every extract's header
    /// box; the archive's OSM data timestamp is the oldest extract's.
    pub extra_inputs: Vec<PathBuf>,
    /// The archive to write; it must not exist yet. Building levels and the
    /// search index, when asked for, go beside it ([`building_levels_path`],
    /// [`crate::search_index_path`]).
    pub output: PathBuf,
    /// The archive format [default: the one `output`'s extension names, see
    /// [`OutputFormat::from_path`]].
    pub format: Option<OutputFormat>,
    /// The directory of the supplemental datasets: downloads go there, and
    /// the first compile that reads one extracts it there too.
    pub sources: PathBuf,
    pub sources_policy: SourcesPolicy,
    /// Datasets to compile without: they are neither fetched nor read. The
    /// archive's metadata (`omitted_sources`) and the output list them; see
    /// [`SupplementalDataset::without_warning`] for what the map lacks.
    pub omit_sources: Vec<SupplementalDataset>,
    /// Scratch space. The compile works in a directory of its own inside it
    /// and removes that directory when it ends, however it ends.
    pub temp_dir: PathBuf,
    /// The part of the extract to compile, and how much of the extract to
    /// read for it [default: the whole extract, read in full].
    pub area: Area,
    /// Where viewers start [default: the middle of the area].
    pub center: Option<ArchiveCenter>,
    pub archive: ArchiveOptions,
    /// The zooms to write [default: 0 to 14].
    pub zoom: ZoomRange,
    /// The compile's threads. Its work runs on a rayon pool of this many
    /// threads; the PBF reader and the tile renderers start this many of
    /// their own as well, so up to about twice as many are busy at a time
    /// while the PBF is read.
    pub threads: usize,
    /// The layers to write [default: every OpenMapTiles layer].
    pub layers: LayerSelection,
    /// Whether to also write the opt-in search-and-rescue layer,
    /// [`SAR_LAYER`](crate::SAR_LAYER), into the archive [default: no]. Its
    /// schema is in `docs/sar.md`; the OpenMapTiles layers are the same with
    /// or without it. `layers` may still leave it out, and
    /// [`LayerSelection::Only`] naming it writes it too.
    pub sar: bool,
    /// The `name:<lang>` languages to write, as [`resolve_languages`] takes
    /// them [default: all of [`OMT_LANGUAGES`]]. `name`, `name_en`,
    /// `name_de`, `name_int`, `name:latin` and `name:nonlatin` are written
    /// regardless.
    ///
    /// [`resolve_languages`]: crate::resolve_languages
    /// [`OMT_LANGUAGES`]: crate::OMT_LANGUAGES
    pub languages: Option<Vec<String>>,
    /// Whether to write the building levels beside the archive (when it
    /// has buildings at zoom 14) [default: no]. They serve renderers that
    /// draw far buildings as boxes; see [`write_building_levels`].
    ///
    /// [`write_building_levels`]: crate::write_building_levels
    pub building_levels: bool,
    /// Whether to write a search index of the archive's names beside it, at
    /// [`search_index_path`] [default: no]. It finds places, POIs, streets,
    /// peaks, waters and `sar` features by name offline; see
    /// [`SearchIndex`](crate::SearchIndex).
    ///
    /// [`search_index_path`]: crate::search_index_path
    pub search_index: bool,
    /// The memory, in bytes, the tile sort may hold in its buffers before it
    /// writes them to scratch runs [default: half of what the machine has
    /// available when rendering starts]. The buffers start at 8 MiB per
    /// thread and grow only once a compile has written enough runs that
    /// merging them would take extra passes over the scratch disk; they
    /// never go below 8 MiB per thread. On Android, iOS and other systems
    /// whose available memory isn't read, the default keeps 8 MiB per
    /// thread; an app that compiles large extracts there can set this.
    pub sort_memory: Option<u64>,
    /// The memory, in bytes, the whole compile may use [default: what the
    /// machine has available when it starts, less a tenth or 512 MiB]. It is
    /// split as [`ResourcePlan`](crate::ResourcePlan) shows: what the read
    /// stage holds, the threads' scratch, the tile sort's buffers (unless
    /// `sort_memory` sets them) and the page cache left for the node store.
    /// The sort's share is worked out again once the extract is indexed, from
    /// the memory the compile then holds. Where the system doesn't say how
    /// much is available and this is unset, the sort keeps its fixed buffers.
    pub memory: Option<u64>,
    /// Whether to write a merge cache index beside the archive, and an
    /// earlier archive to reuse unchanged tile layers from [default:
    /// neither]. Experimental. Reuse makes a compile after an OSM update
    /// skip merging and encoding the tiles the update left alone; the
    /// archive is the same as without it.
    pub merge_cache: crate::MergeCacheOptions,
    /// Whether the compile can be resumed after it is interrupted [default:
    /// no]. A resumable compile works in a scratch directory named after its
    /// output ([`checkpoint_directory`]) and records there each stage it
    /// completes; when it is killed, crashes, fails or is cancelled, the
    /// directory stays, and the next resumable compile of the same request
    /// continues from the last stage recorded instead of starting over. The
    /// archive is the same, byte for byte, as an uninterrupted compile's.
    /// A checkpoint for a request that changed since, or for inputs that
    /// changed, is discarded with a warning. `threads` and `sort_memory` may
    /// differ between attempts. The directory is removed once the compile
    /// succeeds; [`discard_checkpoint`] removes one no longer wanted.
    ///
    /// The checkpoints are the merged extracts (with `extra_inputs`), the
    /// shards (with [`shards`](Self::shards)), the sorted tile features once every source is read (the end of
    /// [`CompileStage::ReadOsm`], so resuming then starts at
    /// [`CompileStage::WriteTiles`]), each pass of the sort's merge, the
    /// archive, and the building levels.
    pub resume: bool,
    /// Shard mode, for an extract too large to read whole in the memory at
    /// hand, such as a country's or a continent's [default: off]. The extract
    /// is split by place into shards in the scratch directory (the
    /// `SplitExtract` stage), which are then read one after the other, so that
    /// the read stage needs the memory of one of them. The archive is the
    /// same, byte for byte, as without it.
    ///
    /// The extract must be sorted by type then id, as Geofabrik's are. The
    /// shards take about as much scratch space as the extract; each is removed
    /// once it is read, unless the compile is [`resume`](Self::resume)able,
    /// which keeps them until all are. Not with a split extract or
    /// [`ReadScope::NearArea`], which read only what an area needs.
    /// [`ResourcePlan`](crate::ResourcePlan) says what it would take.
    pub shards: Option<crate::Shards>,
    /// The schema the tiles follow [default: OpenMapTiles]. With another
    /// schema, `layers` names that schema's layers; `sar`, `languages`, the
    /// building levels, the search index and the merge cache, which go by
    /// OpenMapTiles' layers, are refused; and only the supplemental datasets
    /// the schema reads are used. See `docs/schemas.md`.
    pub schema: crate::TileSchema,
    /// Layers of other vector data to compile with the basemap, each from a
    /// GeoJSON, CSV, Shapefile, GeoPackage, FlatGeobuf or GeoParquet file
    /// [default: none]. They are written after the profile's layers, in
    /// this order; see [`DataLayer`](crate::DataLayer). The archive's
    /// metadata lists them under `vector_layers` like the profile's, and
    /// under `data_layers` with the file each came from.
    pub data_layers: Vec<crate::DataLayer>,
    /// Also write the features the compile makes as GeoParquet, one file per
    /// layer, for GIS tools [default: none]. They are the features before
    /// any tile is cut: each OSM object (or supplemental record) once, in
    /// its full geometry, with the attributes the tiles give it and the
    /// zooms it is shown at. Not with [`resume`](Self::resume). Needs the
    /// `geoparquet` feature. See `docs/features.md`.
    pub features: Option<crate::features::FeatureExport>,
}

impl BasemapRequest {
    /// `input_pbf` and then `extra_inputs`.
    fn inputs(&self) -> Vec<&Path> {
        std::iter::once(self.input_pbf.as_path())
            .chain(self.extra_inputs.iter().map(PathBuf::as_path))
            .collect()
    }

    /// The bytes of OSM data the compile reads: its inputs' sizes, or for a
    /// split extract what the area takes of it.
    pub(crate) fn input_bytes(&self) -> u64 {
        let area = if self.input_pbf.is_dir() {
            let polygon = self.area.polygon.as_ref().and_then(|p| p.load().ok());
            let bounds = self.area.bounds.map(CompileBounds::normalized);
            match (bounds, polygon.map(|polygon| polygon.bounds())) {
                (Some(bounds), Some(polygon)) => bounds.intersection(polygon),
                (bounds, polygon) => bounds.or(polygon),
            }
        } else {
            None
        }
        .map(|bounds| omt::input_area::InputArea::new(bounds, self.zoom.max()));
        self.inputs()
            .into_iter()
            .filter_map(|input| omt::input_bytes(input, area.as_ref()))
            .sum()
    }

    /// A full compile at zooms 0 to 14 on every core, with the supplemental
    /// datasets `sources` holds, and no building levels.
    pub fn new(
        input_pbf: impl Into<PathBuf>,
        output: impl Into<PathBuf>,
        sources: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            input_pbf: input_pbf.into(),
            extra_inputs: Vec::new(),
            output: output.into(),
            format: None,
            sources: sources.into(),
            sources_policy: SourcesPolicy::UsePresent,
            omit_sources: Vec::new(),
            temp_dir: temp_dir.into(),
            area: Area::default(),
            center: None,
            archive: ArchiveOptions::default(),
            zoom: ZoomRange::default(),
            threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            layers: LayerSelection::All,
            sar: false,
            languages: None,
            building_levels: false,
            search_index: false,
            sort_memory: None,
            memory: None,
            merge_cache: crate::MergeCacheOptions::default(),
            resume: false,
            shards: None,
            schema: crate::TileSchema::OpenMapTiles,
            data_layers: Vec::new(),
            features: None,
        }
    }

    /// The archive format the compile writes: `format`, or the one the
    /// output's extension names.
    pub fn output_format(&self) -> OutputFormat {
        self.format
            .unwrap_or_else(|| OutputFormat::from_path(&self.output))
    }

    /// The datasets the compile reads.
    pub fn used_sources(&self) -> Vec<SupplementalDataset> {
        let schema = self.schema.configured();
        SupplementalDataset::ALL
            .into_iter()
            .filter(|dataset| !self.omit_sources.contains(dataset))
            .filter(|dataset| match &schema {
                None => true,
                Some(schema) => {
                    *dataset == SupplementalDataset::WaterPolygons && schema.reads_water_polygons()
                }
            })
            .collect()
    }

    /// Checks everything about the request that needs no reading or
    /// network: the layers, languages, threads, gzip level, bounds, center
    /// and area, that building levels are asked for only with PMTiles, and
    /// that no output would be replaced.
    /// [`compile_basemap`] starts with the same checks, so this is for
    /// callers that want to refuse a request before starting it.
    pub fn validate(&self) -> Result<(), CompileError> {
        self.check().map(|_| ())
    }

    /// [`validate`](Self::validate), returning the layers as the profile
    /// takes them.
    fn check(&self) -> Result<Option<Vec<String>>, CompileError> {
        let invalid = CompileError::InvalidRequest;
        let layers = match self.schema.configured() {
            None => self.layers.names(self.sar).map_err(invalid)?,
            Some(schema) => self.check_schema(&schema)?,
        };
        if let Some(languages) = &self.languages {
            omt::resolve_languages(languages).map_err(invalid)?;
        }
        if self.threads == 0 {
            return Err(invalid("threads must be positive".into()));
        }
        if self.archive.gzip_level > crate::tile_gzip::MAX_LEVEL {
            return Err(invalid(format!(
                "the gzip level must be 0 to 9, got {}",
                self.archive.gzip_level
            )));
        }
        if let Some(bounds) = self.area.bounds {
            omt::check_bounds(bounds).map_err(invalid)?;
        }
        if let Some(center) = self.center {
            omt::check_center(center, self.zoom).map_err(invalid)?;
        }
        if self.building_levels && self.output_format() != OutputFormat::PmTiles {
            return Err(invalid(format!(
                "building levels are written beside PMTiles archives only, not {}",
                self.output_format().name()
            )));
        }
        if self.search_index && self.output_format() != OutputFormat::PmTiles {
            return Err(invalid(format!(
                "the search index is written beside PMTiles archives only, not {}",
                self.output_format().name()
            )));
        }
        let caching = self.merge_cache.write || self.merge_cache.reuse_from.is_some();
        if self.archive.tile_compression == crate::TileCompression::None {
            if self.output_format() != OutputFormat::PmTiles {
                return Err(invalid(format!(
                    "uncompressed tiles are written to PMTiles archives only, not {}",
                    self.output_format().name()
                )));
            }
            if caching {
                return Err(invalid(
                    "the merge cache needs gzipped tiles; leave the tile compression at gzip"
                        .into(),
                ));
            }
        }
        if caching && self.output_format() != OutputFormat::PmTiles {
            return Err(invalid(format!(
                "the merge cache works with PMTiles archives only, not {}",
                self.output_format().name()
            )));
        }
        for data in &self.data_layers {
            data.validate(self.zoom)?;
            let name = data.layer.as_str();
            let profile_layer = omt::LAYERS.contains(&name) || name == omt::SAR_LAYER;
            let written = match &layers {
                Some(layers) => layers.iter().any(|layer| layer == name),
                None => name != omt::SAR_LAYER,
            };
            if profile_layer && !written {
                return Err(invalid(format!(
                    "data layer {name} adds to the profile's {name} layer, which this compile \
                     does not write"
                )));
            }
        }
        if let Some(export) = &self.features {
            if !cfg!(feature = "geoparquet") {
                return Err(invalid(crate::features::WITHOUT_GEOPARQUET.into()));
            }
            if self.resume {
                return Err(invalid(
                    "a resumable compile writes no features: leave resume off".into(),
                ));
            }
            if export.directory.exists() {
                return Err(invalid(format!(
                    "refusing to replace existing {}",
                    export.directory.display()
                )));
            }
        }
        if self.area.read == ReadScope::NearArea && !self.area.is_limited() {
            return Err(invalid(
                "reading only near the area needs bounds or a polygon".into(),
            ));
        }
        if let Some(shards) = self.shards {
            shards.check().map_err(invalid)?;
            if self.area.read == ReadScope::NearArea || self.input_pbf.is_dir() {
                return Err(invalid(
                    "shards are for reading an extract whole, and this compile reads only what \
                     its area needs: leave the shards out"
                        .into(),
                ));
            }
        }
        let split = |input: &&Path| input.is_dir();
        if let Some(split) = self.inputs().into_iter().find(split) {
            SplitExtract::open(split).map_err(invalid)?;
            if !self.extra_inputs.is_empty() {
                return Err(invalid(format!(
                    "{} is a split extract, which cannot be compiled together with other \
                     extracts; merge them first and split the result",
                    split.display()
                )));
            }
            if !self.area.is_limited() {
                return Err(invalid(format!(
                    "{} is a split extract, for compiling areas: give bounds or a polygon, or \
                     compile the extract it was split from",
                    split.display()
                )));
            }
        }
        let levels = building_levels_path(&self.output);
        let search = crate::search_index_path(&self.output);
        let archives = [
            Some(&self.output),
            self.building_levels.then_some(&levels),
            self.search_index.then_some(&search),
        ];
        // A resumable compile may have put them there: it checks them
        // against its checkpoint.
        for archive in archives.into_iter().flatten().filter(|_| !self.resume) {
            if archive.exists() {
                return Err(invalid(format!(
                    "refusing to replace existing archive {}",
                    archive.display()
                )));
            }
        }
        if let Some(old) = &self.merge_cache.reuse_from {
            let index = crate::merge_cache_path(old);
            for file in [old, &index] {
                if !file.is_file() {
                    return Err(invalid(format!(
                        "the merge cache to reuse needs {}, which does not exist",
                        file.display()
                    )));
                }
            }
        }
        Ok(layers)
    }

    /// The checks a configured schema adds, returning its layers to write.
    fn check_schema(&self, schema: &crate::Schema) -> Result<Option<Vec<String>>, CompileError> {
        let name = schema.name();
        let refuse = |what: &str| {
            Err(CompileError::InvalidRequest(format!(
                "{what} go by OpenMapTiles' layers and do not apply to the {name} schema"
            )))
        };
        if self.sar {
            return refuse("the sar layer and its tags");
        }
        if self.languages.is_some() {
            return refuse("languages");
        }
        if self.building_levels {
            return refuse("building levels");
        }
        if self.search_index {
            return refuse("search indexes");
        }
        if self.merge_cache.write || self.merge_cache.reuse_from.is_some() {
            return refuse("merge caches");
        }
        schema.check_files().map_err(CompileError::InvalidRequest)?;
        let all = schema.layers();
        let known = |names: &[crate::LayerName]| {
            for layer in names {
                if !all.contains(&layer.as_str()) {
                    return Err(CompileError::InvalidRequest(format!(
                        "unknown layer '{}'; the {name} schema's layers are {}",
                        layer,
                        all.join(", ")
                    )));
                }
            }
            Ok(())
        };
        let layers = match &self.layers {
            LayerSelection::All => return Ok(None),
            LayerSelection::Only(names) => {
                known(names)?;
                all.iter()
                    .filter(|l| names.iter().any(|n| n.as_str() == **l))
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
            }
            LayerSelection::Except(names) => {
                known(names)?;
                all.iter()
                    .filter(|l| !names.iter().any(|n| n.as_str() == **l))
                    .map(|l| l.to_string())
                    .collect()
            }
        };
        if layers.is_empty() {
            return Err(CompileError::InvalidRequest(
                "no layer is left to write".into(),
            ));
        }
        Ok(Some(layers))
    }
}

/// What a compile wrote.
#[derive(Debug)]
#[non_exhaustive]
pub struct BasemapOutput {
    pub result: CompileResult,
    /// The archive: the request's `output`.
    pub archive: PathBuf,
    /// The archive's format.
    pub format: OutputFormat,
    /// The building levels and what they hold, if written.
    pub building_levels: Option<(PathBuf, BuildingLevelsReport)>,
    /// The search index and what it holds, if written.
    pub search_index: Option<(PathBuf, crate::SearchIndexReport)>,
    /// The area compiled.
    pub bounds: CompileBounds,
    /// Where each supplemental dataset read came from, when the request
    /// fetched or verified them; empty for [`SourcesPolicy::UsePresent`].
    pub supplemental_inputs: Vec<CachedInput>,
    /// The datasets left out, as the request asked.
    pub omitted_sources: Vec<SupplementalDataset>,
    /// For a resumed compile, the stage it continued from; an earlier,
    /// interrupted attempt did the stages before it.
    pub resumed_from: Option<CompileStage>,
    /// The schema the tiles follow.
    pub schema: crate::TileSchema,
}

/// The scratch directory where a resumable compile of `request` keeps its
/// checkpoints (see [`BasemapRequest::resume`]): `resume-<hash of the
/// output path>` inside its `temp_dir`.
pub fn checkpoint_directory(request: &BasemapRequest) -> PathBuf {
    crate::resume::checkpoint_directory(&request.temp_dir, &request.output)
}

/// Removes the checkpoint an interrupted resumable compile of `request`
/// left, if any, and returns whether there was one. A checkpoint a running
/// compile holds is refused with [`CompileError::Failed`].
pub fn discard_checkpoint(request: &BasemapRequest) -> Result<bool, CompileError> {
    crate::resume::discard(&request.temp_dir, &request.output).map_err(|message| {
        CompileError::Failed {
            stage: None,
            message,
        }
    })
}

/// The manifest's `format`.
pub const MANIFEST_FORMAT: &str = "basemap-manifest";
/// The manifest's `formatVersion`. See `docs/formats.md` for when it changes.
pub const MANIFEST_VERSION: u32 = 1;

impl BasemapOutput {
    /// The manifest the desktop worker writes beside its output. `schema`
    /// and `version` are the tile schema's (`OpenMapTiles` and
    /// [`OMT_SCHEMA_VERSION`](crate::OMT_SCHEMA_VERSION) by default; a
    /// configured schema's version is `null` when it gives none);
    /// `formatVersion` is the manifest's own.
    /// `omittedSources` is there only when a dataset was left out.
    pub fn manifest(&self) -> serde_json::Value {
        let mut manifest = json!({
            "format": MANIFEST_FORMAT,
            "formatVersion": MANIFEST_VERSION,
            "schema": self.schema.name(),
            "version": match self.schema.configured() {
                None => Some(omt::OMT_SCHEMA_VERSION.to_owned()),
                Some(schema) => schema.version.clone(),
            },
            "result": self.result,
            "supplementalInputs": self.supplemental_inputs,
        });
        if !self.omitted_sources.is_empty() {
            manifest["omittedSources"] = json!(self.omitted_sources);
        }
        manifest
    }
}

/// Reads the PBF header's bounding box, normalized (a box crossing the
/// antimeridian has west above east).
pub fn pbf_bounds(input: &Path) -> Result<CompileBounds, CompileError> {
    read_pbf_bounds(input).map_err(CompileError::InvalidRequest)
}

fn read_pbf_bounds(input: &Path) -> Result<CompileBounds, String> {
    if let Some(split) = SplitExtract::open(input)? {
        return split.bounds();
    }
    let index = osm_pbf_ingest::blob_index::PbfBlobIndex::scan(input)
        .map_err(|e| format!("Failed to inspect {}: {e}", input.display()))?;
    let b = index.header().bounds.ok_or_else(|| {
        format!(
            "{} has no bounding box in its header; the compile needs one",
            input.display()
        )
    })?;
    Ok(CompileBounds::new(b.north, b.south, b.east, b.west).normalized())
}

/// Compiles `request.input_pbf` into a basemap: fetches the supplemental
/// datasets as the request says, compiles, and writes the building levels
/// and the search index beside the archive if the request asks for them.
///
/// `progress` and `should_cancel` are called on the calling thread, which
/// waits for the compile while the work runs on a rayon pool of
/// `request.threads` threads built for it. `progress` gets every stage as it
/// starts and then the stage's fraction at most every 200 ms; `should_cancel`
/// is asked every 50 ms and right after each progress report. Once it
/// returns true the compile stops within about a second in every stage
/// (downloads: see [`sources::fetch_sources`]) and returns
/// [`CompileError::Cancelled`].
///
/// A cancelled or failed compile leaves neither the archive nor the building
/// levels, and removes its scratch directory. Downloads already complete,
/// and extracted datasets, stay in `sources` for the next compile.
///
/// The library prints nothing, never exits the process, and installs no
/// allocator; paths are used as given, so pass absolute ones.
///
/// That clean-up relies on unwinding: a panic in the compile is caught and
/// returned as [`CompileError::Failed`]. In a build with `panic = "abort"`,
/// common in mobile release profiles, a panic ends the app instead. Its
/// scratch directory (`<temp_dir>/compile-<pid>-<n>`) then stays until the
/// app clears `temp_dir`, for example at launch, before starting a compile;
/// the next compile to the same output removes the abandoned partial archive.
pub fn compile_basemap(
    request: &BasemapRequest,
    progress: impl FnMut(&CompileProgress),
    should_cancel: impl Fn() -> bool,
) -> Result<BasemapOutput, CompileError> {
    // Everything that needs no reading or network is checked first.
    let layers = request.check()?;
    control::run(
        request.threads,
        request.building_levels,
        progress,
        should_cancel,
        |control| compile(request, layers, control),
    )
}

fn compile(
    request: &BasemapRequest,
    layers: Option<Vec<String>>,
    control: &Control,
) -> Result<BasemapOutput, String> {
    let bounds = match request.area.bounds {
        Some(bounds) => bounds,
        None if request.extra_inputs.is_empty() => read_pbf_bounds(&request.input_pbf)?,
        None => union_bounds(&request.inputs())?,
    };
    let area = request
        .area
        .polygon
        .as_ref()
        .map(|polygon| polygon.load().map_err(|e| e.to_string()))
        .transpose()?;
    let mut compile_request = OpenMapTilesRequest {
        input_pbf: request.input_pbf.clone(),
        sources: request.sources.clone(),
        output: request.output.clone(),
        temp_dir: PathBuf::new(),
        bounds,
        area,
        center: request.center,
        archive: request.archive.clone(),
        min_zoom: request.zoom.min(),
        max_zoom: request.zoom.max(),
        threads: request.threads,
        layers,
        languages: request.languages.clone(),
        omit_sources: request.omit_sources.clone(),
        area_only: request.area.read == ReadScope::NearArea || request.input_pbf.is_dir(),
        sort_memory: request.sort_memory,
        memory_budget: None,
        shards: None,
        format: request.output_format(),
        merge_cache: request.merge_cache.clone(),
        schema: request.schema.configured(),
        data_layers: request.data_layers.clone(),
        features: request.features.clone(),
    };
    omt::validate(&compile_request)?;
    let used = request.used_sources();
    let supplemental_inputs = fetch(request, &used, control)?;
    let missing = used
        .iter()
        .filter(|dataset| !dataset.is_present(&request.sources))
        .map(|dataset| dataset.file_name())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "{} is missing supplemental datasets: {}",
            request.sources.display(),
            missing.join(", ")
        ));
    }
    let levels_path = request
        .building_levels
        .then(|| building_levels_path(&request.output));
    let mut discarded = false;
    let (mut scratch, checkpoints) = if request.resume {
        let fingerprint = crate::resume::fingerprint(request, &compile_request, &used);
        let (checkpoints, was_discarded) =
            Checkpoints::open(&request.temp_dir, &request.output, fingerprint)?;
        discarded = was_discarded;
        let scratch = Scratch {
            path: checkpoints.directory().to_path_buf(),
            parent: checkpoints
                .made_temp_dir()
                .then(|| request.temp_dir.clone()),
            resumable: true,
        };
        (scratch, Some(checkpoints))
    } else {
        (Scratch::create(&request.temp_dir)?, None)
    };
    let resumed = checkpoints
        .as_ref()
        .and_then(|c| c.resume_point(&request.output, levels_path.as_deref()));
    if request.resume {
        // `check` left these to the checkpoint.
        let archive_done = matches!(
            resumed,
            Some(ResumePoint::BuildingLevels | ResumePoint::Done)
        );
        let levels_done = resumed == Some(ResumePoint::Done);
        // The search index is written again on every attempt.
        let search_path = crate::search_index_path(&request.output);
        let existing = [
            (!archive_done).then_some(request.output.as_path()),
            levels_path.as_deref().filter(|_| !levels_done),
            request.search_index.then_some(search_path.as_path()),
        ];
        if let Some(path) = existing.into_iter().flatten().find(|path| path.exists()) {
            return Err(format!(
                "refusing to replace existing archive {}",
                path.display()
            ));
        }
    }
    compile_request.temp_dir = scratch.path.clone();
    let mut shard_count = None;
    if matches!(resumed, None | Some(ResumePoint::ReadSources)) {
        compile_request.shards = checkpoints.as_ref().and_then(Checkpoints::shards);
        let plan = crate::ResourcePlan::for_request(request, Some(request.threads));
        // Shards already there have taken most of the space they need.
        if compile_request.shards.is_none() {
            if let Some(error) = plan.disk_error() {
                return Err(error);
            }
            shard_count = plan.shard_count();
        }
        if compile_request.sort_memory.is_none() {
            compile_request.sort_memory = plan.sort;
        }
        compile_request.memory_budget = plan.budget(request.input_bytes());
    }
    if !request.extra_inputs.is_empty()
        && matches!(resumed, None | Some(ResumePoint::ReadSources))
        && compile_request.shards.is_none()
    {
        compile_request.input_pbf = match checkpoints.as_ref().and_then(Checkpoints::merged_extract)
        {
            Some(merged) => merged,
            None => {
                let merged = merge_extracts(&request.inputs(), &scratch.path, control)?;
                if let Some(checkpoints) = &checkpoints {
                    checkpoints.commit_merged_extract(&merged)?;
                }
                merged
            }
        };
    }
    // A schema's own files are read before the OSM extract, so that one
    // that cannot be read fails the compile at once.
    let mut file_reads = Vec::new();
    if let Some(schema) = &compile_request.schema
        && schema.reads_files()
        && matches!(resumed, None | Some(ResumePoint::ReadSources))
    {
        let bounds = crate::omt::schema::files::read_bounds(
            compile_request.bounds.normalized(),
            compile_request.max_zoom,
        );
        file_reads = schema
            .load_files(Some(bounds), &|| control.is_cancelled())
            .map_err(|e| match control.check() {
                Err(cancelled) => cancelled,
                Ok(()) => e,
            })?;
        control.check()?;
    }
    if let Some(count) = shard_count {
        let shards = ShardSet::split(&compile_request.input_pbf, count, &scratch.path, control)?;
        match &checkpoints {
            Some(checkpoints) => checkpoints.commit_shards(&shards)?,
            None if !request.extra_inputs.is_empty() => {
                // The merged extract, in the scratch directory.
                let _ = std::fs::remove_file(&compile_request.input_pbf);
            }
            None => {}
        }
        compile_request.shards = Some(shards);
    }
    if let Some(shards) = &mut compile_request.shards {
        shards.keep = request.resume;
    }
    // The archive is moved into place only when complete; it and the
    // levels are removed again if a later step fails or is cancelled,
    // unless a checkpoint keeps them for the next attempt.
    let archive_guard = (!request.resume).then(|| RemoveOnDrop::file(request.output.clone()));
    // The features are written beside their directory and moved into place
    // with the other outputs, at the end.
    let features_guard = request
        .features
        .as_ref()
        .map(|export| RemoveOnDrop::directory(export.partial()));
    let previous = checkpoints
        .as_ref()
        .and_then(|c| c.archive_result(&request.output));
    let mut result = match previous {
        Some(result) => result,
        None => match omt::compile(&compile_request, control, |_| {}, checkpoints.as_ref()) {
            Ok(result) => {
                if let Some(checkpoints) = &checkpoints
                    && let Err(error) = checkpoints.commit_archive(&request.output, &result)
                {
                    // Unrecorded, it would block the next attempt.
                    let _ = std::fs::remove_file(&request.output);
                    return Err(error);
                }
                result
            }
            Err(error) => {
                // The archive was never put in place: nothing to remove.
                if let Some(guard) = archive_guard {
                    guard.keep();
                }
                return Err(error);
            }
        },
    };
    for read in file_reads.iter().filter(|read| read.features == 0) {
        result.warnings.push(format!(
            "schema source {} ({} in {}) has no features within the compile's bounds",
            read.source,
            read.layer,
            read.file.display()
        ));
    }
    if discarded {
        result.warnings.push(format!(
            "discarded the checkpoint in {}: it was left by a compile of another request or of \
             inputs that changed since",
            scratch.path.display()
        ));
    }
    let mut building_levels = None;
    let mut levels_guard = None;
    if let Some(path) = levels_path
        && has_building_layer(&request.output)?
    {
        control.stage(CompileStage::BuildingLevels, "Writing building levels")?;
        let report = match checkpoints.as_ref().and_then(|c| c.levels_report(&path)) {
            Some(report) => report,
            None => {
                let report = crate::building_levels::write_levels(
                    &request.output,
                    &path,
                    request.threads,
                    control,
                )?;
                match &checkpoints {
                    Some(checkpoints) => checkpoints.commit_levels(&path, &report)?,
                    None => levels_guard = Some(RemoveOnDrop::file(path.clone())),
                }
                report
            }
        };
        building_levels = Some((path, report));
    }
    let mut search_index = None;
    let mut search_guard = None;
    if request.search_index {
        control.stage(CompileStage::SearchIndex, "Writing the search index")?;
        let path = crate::search_index_path(&request.output);
        let report = crate::search::write_index(&request.output, &path, request.threads, control)?;
        search_guard = Some(RemoveOnDrop::file(path.clone()));
        search_index = Some((path, report));
    }
    control.check()?;
    if let Some(export) = &request.features {
        crate::features::persist(export)?;
    }
    if let Some(guard) = features_guard {
        guard.keep();
    }
    if let Some(checkpoints) = checkpoints {
        checkpoints.finish();
        scratch.resumable = false;
    }
    drop(scratch);
    if let Some(guard) = archive_guard {
        guard.keep();
    }
    if let Some(guard) = levels_guard {
        guard.keep();
    }
    if let Some(guard) = search_guard {
        guard.keep();
    }
    Ok(BasemapOutput {
        archive: request.output.clone(),
        format: request.output_format(),
        building_levels,
        search_index,
        bounds,
        supplemental_inputs,
        omitted_sources: SupplementalDataset::ALL
            .into_iter()
            .filter(|dataset| request.omit_sources.contains(dataset))
            .filter(|dataset| result.omitted_sources.iter().any(|id| id == dataset.id()))
            .collect(),
        resumed_from: resumed.map(ResumePoint::stage),
        schema: request.schema.clone(),
        result,
    })
}

/// Merges `inputs` into one sorted PBF in `scratch`, in the `MergeExtracts`
/// stage, newest extract first so that its copy of a shared object wins.
fn merge_extracts(inputs: &[&Path], scratch: &Path, control: &Control) -> Result<PathBuf, String> {
    use osm_pbf_ingest::changes::{BaseIndex, MergeOptions, merge_files_with_progress};
    let message = format!("Merging {} extracts", inputs.len());
    control.stage(CompileStage::MergeExtracts, &message)?;
    let stage = crate::stage_profile::Stage::start("merge_extracts");
    let mut indexes = Vec::with_capacity(inputs.len());
    for input in inputs {
        control.check()?;
        indexes
            .push(BaseIndex::scan(input, false).map_err(|e| format!("{}: {e}", input.display()))?);
    }
    // Newest first; an extract without a timestamp counts as oldest. The
    // sort is stable, so ties keep the request's order.
    indexes.sort_by_key(|index| std::cmp::Reverse(index.header().replication_timestamp));
    let order: Vec<&BaseIndex> = indexes.iter().collect();
    let output = scratch.join(crate::resume::MERGED_EXTRACT);
    // One an interrupted attempt left unfinished.
    let _ = std::fs::remove_file(&output);
    let options = MergeOptions {
        writing_program: Some(omt::GENERATOR.to_string()),
    };
    merge_files_with_progress(&order, &output, &options, |done, total| {
        control.set_total(total as u64);
        control.set_done(done as u64);
        control.check()
    })?;
    drop(stage);
    Ok(output)
}

/// The box around the header boxes of `inputs`, which must not cross the
/// antimeridian.
fn union_bounds(inputs: &[&Path]) -> Result<CompileBounds, String> {
    let mut union: Option<CompileBounds> = None;
    for input in inputs {
        let b = read_pbf_bounds(input)?;
        if b.west > b.east {
            return Err(format!(
                "{}'s header box crosses the antimeridian; give the area's bounds",
                input.display()
            ));
        }
        union = Some(match union {
            None => b,
            Some(u) => CompileBounds::new(
                u.north.max(b.north),
                u.south.min(b.south),
                u.east.max(b.east),
                u.west.min(b.west),
            ),
        });
    }
    union.ok_or_else(|| "no input extracts".to_string())
}

/// Fetches the datasets as the request's policy says, in the
/// `FetchSources` stage.
fn fetch(
    request: &BasemapRequest,
    used: &[SupplementalDataset],
    control: &Control,
) -> Result<Vec<CachedInput>, String> {
    let mode = match request.sources_policy {
        SourcesPolicy::UsePresent => return Ok(Vec::new()),
        SourcesPolicy::FetchMissing => FetchMode::OnlyMissing,
        SourcesPolicy::FetchAndVerify => FetchMode::Verify,
    };
    if used.is_empty() {
        return Ok(Vec::new());
    }
    control.stage(CompileStage::FetchSources, "Checking supplemental datasets")?;
    // The fraction: bytes checked or received over the datasets' sizes,
    // each counted at its approximate size until its real one is known.
    let sizes = used
        .iter()
        .map(|dataset| AtomicU64::new(dataset.approximate_bytes()))
        .collect::<Vec<_>>();
    let finished = AtomicU64::new(0);
    let index = |dataset| used.iter().position(|d| *d == dataset).unwrap_or(0);
    let report = |dataset: SupplementalDataset, bytes: u64, total: Option<u64>| {
        let i = index(dataset);
        if let Some(total) = total.filter(|total| *total > 0) {
            sizes[i].store(total, Ordering::Relaxed);
        }
        let all = sizes
            .iter()
            .map(|size| size.load(Ordering::Relaxed))
            .sum::<u64>();
        control.set_total(all);
        control.set_done(finished.load(Ordering::Relaxed) + bytes);
    };
    let megabytes = |bytes: u64| bytes / 1_000_000;
    sources::fetch(
        &request.sources,
        used,
        mode,
        |event| match event {
            FetchEvent::Checking {
                dataset,
                bytes,
                total,
            } => {
                control.message(format!("Checking {}", dataset.file_name()));
                report(dataset, bytes, Some(total));
            }
            FetchEvent::Downloading { dataset, .. } => {
                control.message(format!("Downloading {}", dataset.file_name()));
                report(dataset, 0, None);
            }
            FetchEvent::Received {
                dataset,
                bytes,
                total,
            } => {
                control.message(match total {
                    Some(total) => format!(
                        "Downloading {} ({} of {} MB)",
                        dataset.file_name(),
                        megabytes(bytes),
                        megabytes(total)
                    ),
                    None => format!(
                        "Downloading {} ({} MB)",
                        dataset.file_name(),
                        megabytes(bytes)
                    ),
                });
                report(dataset, bytes, total);
            }
            FetchEvent::Ready { dataset, bytes, .. } => {
                sizes[index(dataset)].store(bytes, Ordering::Relaxed);
                finished.fetch_add(bytes, Ordering::Relaxed);
                report(dataset, 0, None);
            }
        },
        &|| control.is_cancelled(),
    )
}

/// The compile's own scratch directory inside the request's, removed with
/// everything in it when dropped. The request's directory is removed too
/// if the compile made it and it is empty.
struct Scratch {
    path: PathBuf,
    parent: Option<PathBuf>,
    /// A resumable compile's directory, which stays until it succeeds.
    resumable: bool,
}

impl Scratch {
    fn create(temp_dir: &Path) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let made_parent = !temp_dir.exists();
        std::fs::create_dir_all(temp_dir)
            .map_err(|e| format!("Failed to create {}: {e}", temp_dir.display()))?;
        loop {
            let path = temp_dir.join(format!(
                "compile-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        parent: made_parent.then(|| temp_dir.to_path_buf()),
                        resumable: false,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Failed to create {}: {e}", path.display())),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.resumable {
            return;
        }
        let _ = std::fs::remove_dir_all(&self.path);
        if let Some(parent) = &self.parent {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncompressed_tiles_go_to_pmtiles_without_the_merge_cache() {
        let request = |output: &str| {
            let mut request = BasemapRequest::new("in.osm.pbf", output, "sources", "tmp");
            request.archive.tile_format = crate::TileFormat::Mlt;
            request.archive.tile_compression = crate::TileCompression::None;
            request
        };
        assert!(request("out.pmtiles").validate().is_ok());
        let error = request("out.mbtiles").validate().unwrap_err().to_string();
        assert!(error.contains("PMTiles archives only"), "{error}");
        let mut cached = request("out.pmtiles");
        cached.merge_cache.write = true;
        let error = cached.validate().unwrap_err().to_string();
        assert!(error.contains("merge cache needs gzipped tiles"), "{error}");
    }
}
