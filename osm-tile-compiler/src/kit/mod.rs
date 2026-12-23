//! Kits: one area as one folder with everything a map needs offline, which
//! one signature vouches for.
//!
//! ```text
//! manifest.json                      what the kit holds, with every file's SHA-256
//! manifest.json.sig                  the signature, when the kit is signed
//! basemap.pmtiles                    the basemap, with the `sar` layer
//! basemap-search.idx                 its names, for offline search
//! basemap-buildings.pmtiles          its building levels, when asked for
//! terrain.pmtiles, contours.pmtiles  relief, when elevation is given
//! style/                             an offline style pack that draws them
//! ```
//!
//! [`run_kit`] writes one, [`verify_kit`] checks one. The names and the
//! style's URLs are those of the QGIS plugin's team packages, so an app that
//! opens one opens the other. See `docs/kit.md`.

#[cfg(feature = "raster")]
mod glo30;

#[cfg(feature = "raster")]
pub use glo30::{COPERNICUS_GLO30, COPERNICUS_GLO30_ATTRIBUTION};

use crate::archive::{self, PublicKey, SecretKey};
use crate::control::RemoveOnDrop;
use crate::{
    BasemapOutput, BasemapRequest, CompileBounds, CompileError, CompileResult, OutputFormat,
    Relief, StylePackEvent, StylePackReport, StylePackRequest, building_levels_path,
    compile_basemap, search_index_path, write_style_pack,
};
#[cfg(feature = "raster")]
use crate::{ContoursReport, ContoursRequest, DemReport, DemRequest, RasterSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The kit manifest's `format`.
pub const KIT_FORMAT: &str = "osm-tile-compiler-kit";
/// The kit manifest's `version`. See `docs/formats.md` for when it changes.
pub const KIT_VERSION: u32 = 1;
/// The manifest's name inside a kit.
pub const KIT_MANIFEST: &str = "manifest.json";

const BASEMAP: &str = "basemap.pmtiles";
#[cfg(feature = "raster")]
const TERRAIN: &str = "terrain.pmtiles";
#[cfg(feature = "raster")]
const CONTOURS: &str = "contours.pmtiles";
const STYLE: &str = "style";

/// The stages a kit reports besides the compile's own
/// ([`CompileStage::id`](crate::CompileStage::id)).
#[cfg(feature = "raster")]
const STAGE_TERRAIN: &str = "terrain";
#[cfg(feature = "raster")]
const STAGE_CONTOURS: &str = "contours";
const STAGE_STYLE: &str = "style_pack";
const STAGE_MANIFEST: &str = "manifest";
const STAGE_VERIFY: &str = "verify_kit";

/// The most problems [`verify_kit`]'s error names.
const PROBLEMS_SHOWN: usize = 5;

/// What [`run_kit`] writes, and from what.
///
/// Make one with [`KitRequest::new`] and set the fields that differ from its
/// defaults.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct KitRequest {
    /// The kit's directory; it must not exist yet. It is built beside itself
    /// as `<NAME>.part` and renamed into place when complete.
    pub directory: PathBuf,
    /// The kit's name [default: the directory's].
    pub name: Option<String>,
    /// The basemap to compile, with the `sar` layer and the search index
    /// unless switched off. Its `output` and `format` are the kit's to
    /// choose. It must use the OpenMapTiles schema, which the kit's style
    /// draws, and not be resumable or use the merge cache or `features`.
    pub basemap: BasemapRequest,
    /// The elevation to make relief from [default: none].
    #[cfg(feature = "raster")]
    pub terrain: Option<KitTerrain>,
    /// Where to fetch the style's glyphs from
    /// ([`StylePackRequest::glyphs`]).
    pub glyphs: String,
    /// Where to fetch the style's sprite from
    /// ([`StylePackRequest::sprite`]).
    pub sprite: String,
    /// The URL the kit's directory will have where it is used, such as
    /// `file:///sdcard/maps/tatras`, put before every URL in the style
    /// [default: none, the URLs stay relative].
    pub base_url: Option<String>,
    /// The key to sign the kit with [default: none, unsigned].
    pub sign_with: Option<SecretKey>,
}

/// The elevation a kit's relief comes from.
#[cfg(feature = "raster")]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct KitTerrain {
    /// Elevation rasters, as [`DemRequest::sources`] takes them. The path
    /// [`COPERNICUS_GLO30`] stands for the tiles of that model over the
    /// area, read from its public bucket.
    pub sources: Vec<RasterSource>,
    /// Whether to trace contour lines too [default: yes].
    #[serde(default = "yes")]
    pub contours: bool,
    /// Metres over which a source fades into the ones below it
    /// ([`DemRequest::blend`]) [default: 0].
    #[serde(default)]
    pub blend: f64,
    /// The credit written into the relief's archives and the style [default: none, or
    /// [`COPERNICUS_GLO30_ATTRIBUTION`] when that model is a source].
    #[serde(default)]
    pub attribution: Option<String>,
}

#[cfg(feature = "raster")]
fn yes() -> bool {
    true
}

#[cfg(feature = "raster")]
impl KitTerrain {
    /// Hillshade and contour lines from `sources`.
    pub fn new(sources: Vec<RasterSource>) -> Self {
        Self {
            sources,
            contours: true,
            blend: 0.0,
            attribution: None,
        }
    }

    fn uses_copernicus(&self) -> bool {
        self.sources.iter().any(glo30::stands_for)
    }

    /// The credit to show.
    fn credit(&self) -> Option<String> {
        self.attribution.clone().or_else(|| {
            self.uses_copernicus()
                .then(|| COPERNICUS_GLO30_ATTRIBUTION.to_owned())
        })
    }

    /// What the kit's `LICENSE.md` says of the elevation.
    fn notice(&self) -> Option<String> {
        let liability = if self.uses_copernicus() {
            glo30::LIABILITY
        } else {
            ""
        };
        let credit = self.credit()?;
        Some(format!(
            "\n---\n\n# Elevation\n\nThe hillshade and contour lines: {credit}\n{liability}"
        ))
    }
}

impl KitRequest {
    /// A kit of the whole of `input_pbf` in `directory`: the basemap with
    /// the `sar` layer, its search index and the style pack, unsigned and
    /// without relief. `sources` and `temp_dir` are
    /// [`BasemapRequest::new`]'s.
    pub fn new(
        input_pbf: impl Into<PathBuf>,
        directory: impl Into<PathBuf>,
        sources: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
    ) -> Self {
        let directory = directory.into();
        let mut basemap =
            BasemapRequest::new(input_pbf, directory.join(BASEMAP), sources, temp_dir);
        basemap.sar = true;
        basemap.search_index = true;
        let style = StylePackRequest::new("", "");
        Self {
            directory,
            name: None,
            basemap,
            #[cfg(feature = "raster")]
            terrain: None,
            glyphs: style.glyphs,
            sprite: style.sprite,
            base_url: None,
            sign_with: None,
        }
    }

    /// Checks everything that needs no reading of the inputs or network.
    /// [`run_kit`] runs it first.
    pub fn validate(&self) -> Result<(), CompileError> {
        let invalid = |message: String| Err(CompileError::InvalidRequest(message));
        if self.directory.file_name().is_none() {
            return invalid(format!(
                "the kit directory '{}' has no name",
                self.directory.display()
            ));
        }
        let partial = kit_partial_path(&self.directory);
        for path in [&self.directory, &partial] {
            if path.symlink_metadata().is_ok() {
                return invalid(format!(
                    "{} already exists; choose a new directory or remove it",
                    path.display()
                ));
            }
        }
        if self.basemap.schema.configured().is_some() {
            return invalid(
                "a kit holds an OpenMapTiles basemap, which its style draws; compile other \
                 schemas on their own"
                    .into(),
            );
        }
        let cache = &self.basemap.merge_cache;
        for (given, what) in [
            (self.basemap.resume, "a resumable compile"),
            (cache.write || cache.reuse_from.is_some(), "the merge cache"),
            (self.basemap.features.is_some(), "a feature export"),
        ] {
            if given {
                return invalid(format!("a kit does not take {what}"));
            }
        }
        self.basemap_request(&self.directory).validate()?;
        self.style_request(&partial, false).validate()?;
        #[cfg(feature = "raster")]
        if let Some(terrain) = &self.terrain {
            if self.basemap.area.bounds.is_some_and(CompileBounds::wraps) {
                return invalid(
                    "relief cannot cross the antimeridian; leave the elevation out".into(),
                );
            }
            // Checked as if written beside the kit, whose directory is not
            // there yet.
            let output = self.directory.with_file_name(TERRAIN);
            let mut request = DemRequest::new(terrain.sources.clone(), output);
            request.blend = terrain.blend;
            request.validate()?;
        }
        Ok(())
    }

    fn name(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            let name = self.directory.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        })
    }

    /// The compile, written into `directory`.
    fn basemap_request(&self, directory: &Path) -> BasemapRequest {
        let mut request = self.basemap.clone();
        request.output = directory.join(BASEMAP);
        request.format = Some(OutputFormat::PmTiles);
        if request.archive.name == archive::ArchiveOptions::default().name {
            request.archive.name = self.name();
        }
        request
    }

    /// Whether the basemap gets the `sar` layer: `layers` may leave it out.
    fn has_sar(&self) -> bool {
        self.basemap
            .layers
            .names(self.basemap.sar)
            .ok()
            .flatten()
            .is_some_and(|layers| layers.iter().any(|layer| layer == crate::SAR_LAYER))
    }

    /// The style pack in the kit being built at `directory`, for an archive
    /// that is there when `compiled`.
    fn style_request(&self, directory: &Path, compiled: bool) -> StylePackRequest {
        let mut request = StylePackRequest::new(directory.join(STYLE), self.url(BASEMAP));
        request.archive_file = compiled.then(|| directory.join(BASEMAP));
        request.glyphs = self.glyphs.clone();
        request.sprite = self.sprite.clone();
        request.base_url = self.base_url.as_ref().map(|_| self.url(STYLE));
        request.sar = self.has_sar();
        request.tile_format = self.basemap.archive.tile_format;
        request
    }

    /// Where the style finds `file` of the kit.
    fn url(&self, file: &str) -> String {
        match &self.base_url {
            Some(base) => format!("{}/{file}", base.trim_end_matches('/')),
            None => file.to_owned(),
        }
    }
}

/// Where the kit for `directory` is built until it is complete:
/// `<NAME>.part` beside it.
#[doc(hidden)]
pub fn kit_partial_path(directory: &Path) -> PathBuf {
    let mut name = directory.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    directory.with_file_name(name)
}

/// A kit's `manifest.json`. Paths are relative to the kit, with `/`
/// between their parts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitManifest {
    /// [`KIT_FORMAT`].
    pub format: String,
    /// [`KIT_VERSION`].
    pub version: u32,
    /// What wrote it, `osm-tile-compiler <version>`.
    pub generator: String,
    pub name: String,
    /// The area compiled.
    pub bounds: CompileBounds,
    /// How current the OSM data is (RFC 3339, UTC), when the extract says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub osm_data_timestamp: Option<String>,
    /// The supplemental datasets the basemap was compiled without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted_sources: Vec<String>,
    pub basemap: KitBasemap,
    /// The search index's path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_index: Option<String>,
    /// The building levels' path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub building_levels: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain: Option<KitElevation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contours: Option<KitContours>,
    pub style: KitStyle,
    /// Every file of the kit but the manifest and its signature, by path.
    pub files: Vec<KitFile>,
}

/// The basemap a kit holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitBasemap {
    pub path: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// `mvt` or `mlt`.
    pub tile_format: String,
    /// Whether it has the `sar` layer.
    pub sar: bool,
}

/// The raster-dem archive a kit holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitElevation {
    pub path: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// `terrarium` or `mapbox`.
    pub encoding: String,
    pub tile_size: u32,
}

/// The contour lines a kit holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitContours {
    pub path: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// The vector layer's name.
    pub layer: String,
}

/// The style a kit holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitStyle {
    /// The MapLibre style's path.
    pub path: String,
    /// The URL put before the style's own, or none when they are relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// One file of a kit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct KitFile {
    pub path: String,
    pub bytes: u64,
    /// Its SHA-256, in hex.
    pub sha256: String,
}

impl KitManifest {
    /// Reads the manifest of the kit in `directory`, without checking the
    /// kit's files or signature ([`verify_kit`] does). Every path it names
    /// is one of its `files` and stays inside the kit.
    pub fn read(directory: &Path) -> Result<Self, CompileError> {
        let path = directory.join(KIT_MANIFEST);
        let text = fs::read(&path).map_err(|e| {
            CompileError::InvalidRequest(format!(
                "{} is not a kit: could not read {}: {e}",
                directory.display(),
                path.display()
            ))
        })?;
        Self::parse(&text)
            .map_err(|e| CompileError::InvalidRequest(format!("{}: {e}", path.display())))
    }

    fn parse(text: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Header {
            format: String,
            version: u32,
        }
        let header: Header =
            serde_json::from_slice(text).map_err(|e| format!("not a kit manifest: {e}"))?;
        if header.format != KIT_FORMAT {
            return Err(format!(
                "not a kit manifest: its format is '{}'",
                header.format
            ));
        }
        if header.version != KIT_VERSION {
            return Err(format!(
                "the kit's version is {}, and this build reads version {KIT_VERSION}",
                header.version
            ));
        }
        let manifest: Self =
            serde_json::from_slice(text).map_err(|e| format!("a malformed kit manifest: {e}"))?;
        let mut listed = BTreeSet::new();
        for file in &manifest.files {
            if !stays_inside(&file.path) {
                return Err(format!("the file path '{}' leaves the kit", file.path));
            }
            if !listed.insert(file.path.as_str()) {
                return Err(format!("'{}' is listed twice", file.path));
            }
        }
        for path in manifest.named_paths() {
            if !listed.contains(path) {
                return Err(format!("'{path}' is not among the kit's files"));
            }
        }
        Ok(manifest)
    }

    /// The paths of the kit's parts.
    fn named_paths(&self) -> impl Iterator<Item = &str> {
        [
            Some(self.basemap.path.as_str()),
            self.search_index.as_deref(),
            self.building_levels.as_deref(),
            self.terrain.as_ref().map(|t| t.path.as_str()),
            self.contours.as_ref().map(|c| c.path.as_str()),
            Some(self.style.path.as_str()),
        ]
        .into_iter()
        .flatten()
    }

    /// The archives a map draws, the basemap first.
    pub(crate) fn map_archives(&self) -> impl Iterator<Item = &str> {
        [
            Some(self.basemap.path.as_str()),
            self.terrain.as_ref().map(|t| t.path.as_str()),
            self.contours.as_ref().map(|c| c.path.as_str()),
        ]
        .into_iter()
        .flatten()
    }
}

/// Whether a manifest's path is a plain relative one on every system.
fn stays_inside(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && !path.split('/').any(str::is_empty)
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// What [`run_kit`] wrote.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitReport {
    pub directory: PathBuf,
    pub manifest: KitManifest,
    /// The size of every file, the manifest and its signature included.
    pub bytes: u64,
    /// The public key, in hex, the kit was signed with.
    pub signed_by: Option<String>,
    /// What the compile did.
    pub compile: CompileResult,
    /// What the search index holds.
    pub search_index: Option<crate::SearchIndexReport>,
    /// What the relief was made from. Its paths are where it was built.
    #[cfg(feature = "raster")]
    pub terrain: Option<DemReport>,
    /// None also where the area is too flat for a line.
    #[cfg(feature = "raster")]
    pub contours: Option<ContoursReport>,
    /// Glyph and sprite files the source did not have
    /// ([`StylePackReport::missing`]).
    pub missing: Vec<String>,
}

/// Writes a kit: makes the relief, compiles the basemap with its search
/// index, writes the style pack for them, lists every file with its SHA-256
/// in the manifest and signs that.
///
/// `progress` receives a stage's id, a message and the stage's fraction, on
/// the calling thread: `terrain`, `contours`, the compile's stages,
/// `style_pack` and `manifest`. A failed or cancelled kit leaves nothing
/// behind but the datasets it downloaded.
pub fn run_kit(
    request: &KitRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<KitReport, CompileError> {
    request.validate()?;
    let partial = kit_partial_path(&request.directory);
    // Read now, so that a bad area fails before any work.
    #[cfg(feature = "raster")]
    let relief_bounds = match &request.terrain {
        None => None,
        Some(_) => match crate::basemap::area_bounds(&request.basemap)? {
            bounds if bounds.wraps() => {
                return Err(CompileError::InvalidRequest(
                    "relief cannot cross the antimeridian; leave the elevation out".into(),
                ));
            }
            bounds => Some(bounds),
        },
    };
    fs::create_dir_all(&partial)
        .map_err(|e| CompileError::other(format!("Could not create {}: {e}", partial.display())))?;
    let guard = RemoveOnDrop::directory(partial.clone());

    #[cfg_attr(not(feature = "raster"), allow(unused_mut))]
    let mut relief = Relief::default();
    #[cfg(feature = "raster")]
    let (terrain, contours) = match (&request.terrain, relief_bounds) {
        (Some(terrain), Some(bounds)) => {
            let made = make_relief(request, terrain, bounds, &partial, progress, cancelled)?;
            relief.dem_url = Some(request.url(TERRAIN));
            relief.attribution = terrain.credit();
            relief.contours_url = made.1.is_some().then(|| request.url(CONTOURS));
            (Some(made.0), made.1)
        }
        _ => (None, None),
    };

    let basemap = compile_basemap(
        &request.basemap_request(&partial),
        |report| progress(report.stage.id(), &report.message, report.fraction),
        cancelled,
    )?;

    let mut style = request.style_request(&partial, true);
    style.relief = relief;
    let pack = write_style(&style, progress, cancelled)?;
    #[cfg(feature = "raster")]
    if let Some(notice) = request.terrain.as_ref().and_then(KitTerrain::notice) {
        append(&pack.directory.join("LICENSE.md"), &notice)?;
    }

    let manifest = KitManifest {
        format: KIT_FORMAT.into(),
        version: KIT_VERSION,
        generator: format!("osm-tile-compiler {}", env!("CARGO_PKG_VERSION")),
        name: request.name(),
        bounds: basemap.bounds,
        osm_data_timestamp: basemap.result.osm_data.timestamp_rfc3339(),
        omitted_sources: basemap.result.omitted_sources.clone(),
        basemap: KitBasemap {
            path: BASEMAP.into(),
            min_zoom: request.basemap.zoom.min(),
            max_zoom: request.basemap.zoom.max(),
            tile_format: request.basemap.archive.tile_format.id().into(),
            sar: request.has_sar(),
        },
        search_index: beside_basemap(&basemap.search_index, search_index_path),
        building_levels: beside_basemap(&basemap.building_levels, building_levels_path),
        #[cfg(feature = "raster")]
        terrain: terrain.as_ref().map(|dem| KitElevation {
            path: TERRAIN.into(),
            min_zoom: dem.min_zoom,
            max_zoom: dem.max_zoom,
            encoding: dem.encoding.clone(),
            tile_size: dem.tile_size as u32,
        }),
        #[cfg(not(feature = "raster"))]
        terrain: None,
        #[cfg(feature = "raster")]
        contours: contours.as_ref().map(|contours| KitContours {
            path: CONTOURS.into(),
            min_zoom: contours.min_zoom,
            max_zoom: contours.max_zoom,
            layer: contours.layer.clone(),
        }),
        #[cfg(not(feature = "raster"))]
        contours: None,
        style: KitStyle {
            path: format!("{STYLE}/style.json"),
            base_url: request.base_url.clone(),
        },
        files: hash_files(&partial, progress, cancelled)?,
    };
    let bytes = write_manifest(&manifest, &partial, request.sign_with.as_ref())?;

    fs::rename(&partial, &request.directory).map_err(|e| {
        CompileError::other(format!(
            "Could not move {} to {}: {e}",
            partial.display(),
            request.directory.display()
        ))
    })?;
    guard.keep();
    let BasemapOutput {
        result,
        search_index,
        ..
    } = basemap;
    Ok(KitReport {
        directory: request.directory.clone(),
        manifest,
        bytes,
        signed_by: request
            .sign_with
            .as_ref()
            .map(|key| key.public_key().to_hex()),
        compile: result,
        search_index: search_index.map(|(_, report)| report),
        #[cfg(feature = "raster")]
        terrain,
        #[cfg(feature = "raster")]
        contours,
        missing: pack.missing,
    })
}

/// The name of an output the compile wrote beside the basemap.
fn beside_basemap<T>(
    written: &Option<(PathBuf, T)>,
    path: impl Fn(&Path) -> PathBuf,
) -> Option<String> {
    let name = path(Path::new(BASEMAP));
    written
        .is_some()
        .then(|| name.to_string_lossy().into_owned())
}

/// Makes the relief's archives in `directory`: the elevation tiles and, unless
/// the area is too flat for one, the contour lines.
#[cfg(feature = "raster")]
fn make_relief(
    request: &KitRequest,
    terrain: &KitTerrain,
    bounds: CompileBounds,
    directory: &Path,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(DemReport, Option<ContoursReport>), CompileError> {
    progress(STAGE_TERRAIN, "Making the elevation tiles", None);
    let sources = if terrain.uses_copernicus() {
        glo30::expand(&terrain.sources, bounds)?
    } else {
        terrain.sources.clone()
    };
    let attribution = terrain.credit();
    let mut dem = DemRequest::new(sources.clone(), directory.join(TERRAIN));
    dem.bounds = Some(bounds);
    dem.blend = terrain.blend;
    dem.threads = Some(request.basemap.threads);
    dem.name = Some(format!("{} terrain", request.name()));
    dem.attribution = attribution.clone();
    let report = crate::run_dem(
        &dem,
        &mut |_, message, fraction| progress(STAGE_TERRAIN, message, fraction),
        &|| cancelled(),
    )?;
    let contours = if terrain.contours {
        progress(STAGE_CONTOURS, "Tracing the contour lines", None);
        let mut contours = ContoursRequest::new(sources, directory.join(CONTOURS));
        contours.bounds = Some(bounds);
        contours.blend = terrain.blend;
        contours.threads = Some(request.basemap.threads);
        contours.name = Some(format!("{} contours", request.name()));
        contours.attribution = attribution;
        let traced = crate::run_contours(
            &contours,
            &mut |_, message, fraction| progress(STAGE_CONTOURS, message, fraction),
            &|| cancelled(),
        );
        match traced {
            Ok(report) => Some(report),
            Err(error) if error.message() == osm_raster::contour::NO_LINES => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    Ok((report, contours))
}

fn write_style(
    request: &StylePackRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<StylePackReport, CompileError> {
    write_style_pack(
        request,
        |event| match event {
            StylePackEvent::ReadingArchive => progress(
                STAGE_STYLE,
                "Reading the basemap's labels for the glyphs they use",
                None,
            ),
            StylePackEvent::Fetched { done, total, .. } => progress(
                STAGE_STYLE,
                &format!("Fetched {done} of {total} glyph and sprite files"),
                Some(done as f64 / total.max(1) as f64),
            ),
            _ => {}
        },
        cancelled,
    )
}

#[cfg(feature = "raster")]
fn append(path: &Path, text: &str) -> Result<(), CompileError> {
    use std::io::Write;
    fs::File::options()
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| CompileError::other(format!("Could not write {}: {e}", path.display())))
}

/// Every file under `directory`, relative to it with `/` between parts,
/// sorted.
fn list_files(directory: &Path) -> Result<Vec<String>, CompileError> {
    fn walk(directory: &Path, prefix: &str, files: &mut Vec<String>) -> std::io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), &format!("{path}/"), files)?;
            } else {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(directory, "", &mut files)
        .map_err(|e| CompileError::other(format!("Could not list {}: {e}", directory.display())))?;
    files.sort();
    Ok(files)
}

fn hash_files(
    directory: &Path,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<KitFile>, CompileError> {
    progress(STAGE_MANIFEST, "Hashing the files for the manifest", None);
    let paths = list_files(directory)?;
    let total = paths.len();
    paths
        .into_iter()
        .enumerate()
        .map(|(done, path)| {
            if cancelled() {
                return Err(CompileError::Cancelled);
            }
            progress(
                STAGE_MANIFEST,
                &format!("Hashing {path}"),
                Some(done as f64 / total as f64),
            );
            let (sha256, bytes) =
                archive::sha256_of(&directory.join(&path)).map_err(CompileError::other)?;
            Ok(KitFile {
                path,
                bytes,
                sha256: hex::encode(sha256),
            })
        })
        .collect()
}

/// Writes the manifest and its signature, and returns the kit's size.
fn write_manifest(
    manifest: &KitManifest,
    directory: &Path,
    key: Option<&SecretKey>,
) -> Result<u64, CompileError> {
    let path = directory.join(KIT_MANIFEST);
    let mut text = serde_json::to_vec_pretty(manifest).expect("a manifest serializes");
    text.push(b'\n');
    fs::write(&path, &text)
        .map_err(|e| CompileError::other(format!("Could not write {}: {e}", path.display())))?;
    let mut bytes = manifest.files.iter().map(|file| file.bytes).sum::<u64>() + text.len() as u64;
    if let Some(key) = key {
        archive::sign_file(&path, key)?;
        bytes += fs::metadata(archive::signature_path(&path)).map_or(0, |m| m.len());
    }
    Ok(bytes)
}

/// What [`verify_kit`] found in a sound kit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KitVerification {
    pub manifest: KitManifest,
    /// The size of the files the manifest lists.
    pub bytes: u64,
    /// The public keys, in hex, that signed the manifest; none when the kit
    /// is unsigned.
    pub signed_by: Vec<String>,
    /// Whether one of them is a key the caller trusts.
    pub trusted: bool,
    /// Files in the directory that the manifest does not list, so that
    /// nothing vouches for them.
    pub unlisted: Vec<String>,
}

/// Checks the kit in `directory`: its signature, when it has one, then
/// every file the manifest lists, by size and SHA-256. With `trusted` keys,
/// the kit must be signed by one of them. `progress` receives the stage
/// `verify_kit`.
pub fn verify_kit(
    directory: &Path,
    trusted: &[PublicKey],
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<KitVerification, CompileError> {
    let path = directory.join(KIT_MANIFEST);
    let failed = |message: String| CompileError::other(message);
    if !path.is_file() {
        return Err(CompileError::InvalidRequest(format!(
            "{} is not a kit: it has no {KIT_MANIFEST}",
            directory.display()
        )));
    }
    // Before anything the manifest says is believed.
    let signature = archive::signature_path(&path);
    let (signed_by, is_trusted) = if signature.is_file() {
        let check = archive::verify_file_signature(&path, None, trusted)?;
        (check.signed_by, check.trusted)
    } else if trusted.is_empty() {
        (Vec::new(), false)
    } else {
        return Err(failed(format!(
            "{} is not signed, and a signature by a trusted key is required",
            directory.display()
        )));
    };
    let manifest = KitManifest::read(directory)?;
    let mut problems = Vec::new();
    let total: u64 = manifest.files.iter().map(|file| file.bytes).sum();
    let mut done = 0;
    for file in &manifest.files {
        if cancelled() {
            return Err(CompileError::Cancelled);
        }
        progress(
            STAGE_VERIFY,
            &format!("Checking {}", file.path),
            Some(done as f64 / total.max(1) as f64),
        );
        done += file.bytes;
        let path = directory.join(&file.path);
        // The size first: it needs no reading.
        match fs::metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                problems.push(format!("{} is missing", file.path));
            }
            Err(e) => problems.push(format!("{} cannot be read: {e}", file.path)),
            Ok(metadata) if metadata.len() != file.bytes => problems.push(format!(
                "{} has {} bytes instead of {}",
                file.path,
                metadata.len(),
                file.bytes
            )),
            Ok(_) => match archive::sha256_of(&path) {
                Err(e) => problems.push(e),
                Ok((sha256, _)) if hex::encode(sha256) != file.sha256 => {
                    problems.push(format!("{} was changed", file.path));
                }
                Ok(_) => {}
            },
        }
    }
    if !problems.is_empty() {
        let more = problems.len().saturating_sub(PROBLEMS_SHOWN);
        problems.truncate(PROBLEMS_SHOWN);
        return Err(failed(format!(
            "{} is damaged: {}{}",
            directory.display(),
            problems.join("; "),
            if more > 0 {
                format!("; and {more} more")
            } else {
                String::new()
            }
        )));
    }
    let listed: BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    let signature = archive::signature_path(Path::new(KIT_MANIFEST));
    let unlisted = list_files(directory)?
        .into_iter()
        .filter(|path| {
            path != KIT_MANIFEST && Path::new(path) != signature && !listed.contains(path.as_str())
        })
        .collect();
    Ok(KitVerification {
        manifest,
        bytes: total,
        signed_by,
        trusted: is_trusted,
        unlisted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_paths_stay_inside_the_kit() {
        for path in ["basemap.pmtiles", "style/fonts/Noto Sans Bold/0-255.pbf"] {
            assert!(stays_inside(path), "{path}");
        }
        for path in [
            "",
            "/etc/passwd",
            "../a",
            "a/../b",
            "a//b",
            "a/",
            "./a",
            "C:a",
            "a\\b",
        ] {
            assert!(!stays_inside(path), "{path}");
        }
    }

    #[test]
    fn urls_take_the_base_with_or_without_a_slash() {
        let mut request = KitRequest::new("a.pbf", "kit", "sources", "tmp");
        assert_eq!(request.url(BASEMAP), "basemap.pmtiles");
        for base in ["file:///maps/kit", "file:///maps/kit/"] {
            request.base_url = Some(base.into());
            assert_eq!(request.url(BASEMAP), "file:///maps/kit/basemap.pmtiles");
        }
    }

    #[test]
    fn layers_may_leave_sar_out() {
        let mut request = KitRequest::new("a.pbf", "kit", "sources", "tmp");
        assert!(request.has_sar());
        request.basemap.layers = crate::LayerSelection::except(["sar"]);
        assert!(!request.has_sar());
        request.basemap.layers = crate::LayerSelection::All;
        request.basemap.sar = false;
        assert!(!request.has_sar());
    }
}
