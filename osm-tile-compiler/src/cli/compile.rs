//! `compile` and `compile --request`.
use super::archive::{delta_summary, signed_summary};
use super::args::{list, number, option, parse_bounds, parse_memory, print_json, value};
use super::building_levels::report_levels;
use super::status::{Status, megabytes, write_profile};
use super::update::{ChangeArgs, run_update};
use super::{Command, NAME, data_layers, search};
use crate::interrupt;
use osm_tile_compiler::{
    ArchiveCenter, Area, BasemapRequest, ClipTo, CompileBounds, CompileError, CompileStage,
    ExtractEvent, LayerSelection, OutputFormat, ReadScope, SourcesPolicy, SupplementalDataset,
    ZoomRange,
    archive::{self, ArchiveOptions, SecretKey},
    building_levels_path, compile_basemap, fetch_extract_from, kib, resolve_languages,
};
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Marks a default scratch directory (`<output>.tmp`) as this tool's.
const SCRATCH_MARKER: &str = ".osm-tile-compiler-scratch";
/// The updated PBF `compile --changes` writes in the scratch directory.
const UPDATED_PBF: &str = ".osm-tile-compiler-updated.osm.pbf";
/// Names the Geofabrik index `--area` reads instead of
/// [`osm_tile_compiler::GEOFABRIK_INDEX_URL`]: a mirror, or the
/// local server the tests run.
const GEOFABRIK_INDEX_VAR: &str = "OSM_TILE_COMPILER_GEOFABRIK_INDEX";

#[derive(Debug)]
pub(super) struct CompileArgs {
    input: Input,
    /// More extracts to merge with `input`.
    extra_inputs: Vec<PathBuf>,
    output: PathBuf,
    format: OutputFormat,
    sources: PathBuf,
    omit_sources: Vec<SupplementalDataset>,
    bounds: Option<CompileBounds>,
    polygon: Option<PathBuf>,
    area_only: bool,
    center: Option<ArchiveCenter>,
    archive: ArchiveOptions,
    zoom: ZoomRange,
    threads: Option<usize>,
    sort_memory: Option<u64>,
    memory: Option<u64>,
    plan: bool,
    temp_dir: Option<PathBuf>,
    fetch: bool,
    /// Keep checkpoints when interrupted, and continue from them.
    resume: bool,
    building_levels: bool,
    search_index: bool,
    sar: bool,
    json: bool,
    profile: Option<PathBuf>,
    layers: LayerSelection,
    languages: Option<Vec<String>>,
    changes: ChangeArgs,
    delta_from: Option<PathBuf>,
    sign_delta: Option<PathBuf>,
    merge_cache: osm_tile_compiler::MergeCacheOptions,
    schema: osm_tile_compiler::TileSchema,
    data_layers: Vec<osm_tile_compiler::DataLayer>,
    /// Write the features as GeoParquet into this directory too.
    features: Option<PathBuf>,
}

/// What `compile` reads: a PBF, or a region's extract to download.
#[derive(Debug)]
enum Input {
    Pbf(PathBuf),
    Area { name: String, directory: PathBuf },
}

/// `compile --request <FILE>`.
#[derive(Debug)]
pub(super) struct RequestArgs {
    request: PathBuf,
    threads: Option<usize>,
    json: bool,
}

/// `compile --request <FILE> [--threads <N>] [--json]`: everything else
/// comes from the request.
pub(super) fn parse_compile_request(args: &[OsString]) -> Result<Command, String> {
    let mut request = None;
    let mut threads = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--request") => request = Some(PathBuf::from(value(&mut args, "--request")?)),
            Some("--json") => json = true,
            Some("--threads") => {
                let count: usize = number(value(&mut args, "--threads")?, "--threads")?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            Some(flag) => {
                return Err(format!(
                    "compile --request takes its options from the request; only \
                     --threads and --json go with it, not '{flag}'"
                ));
            }
            None => {
                return Err(format!(
                    "compile --request takes its input from the request, not '{}'",
                    arg.to_string_lossy()
                ));
            }
        }
    }
    Ok(Command::CompileRequest(RequestArgs {
        request: request.ok_or("--request needs a value")?,
        threads,
        json,
    }))
}

pub(super) fn parse_compile(args: &[OsString]) -> Result<Command, String> {
    Ok(match parse_compile_args("compile", args)? {
        Some(args) => Command::Compile(Box::new(args)),
        None => Command::Help,
    })
}

/// The options of `command`, which takes `compile`'s; none when they ask
/// for the help.
pub(super) fn parse_compile_args(
    command: &str,
    args: &[OsString],
) -> Result<Option<CompileArgs>, String> {
    let mut input = None;
    let mut extra_inputs = Vec::new();
    let mut area = None;
    let mut download_dir = None;
    let mut output = None;
    let mut format = None;
    let mut sources = None;
    let mut bounds = None;
    let mut polygon = None;
    let mut area_only = false;
    let mut center = None;
    let mut archive = ArchiveOptions::default();
    let mut min_zoom = 0;
    let mut max_zoom = ZoomRange::DEFAULT_MAX_ZOOM;
    let mut threads = None;
    let mut sort_memory = None;
    let mut memory = None;
    let mut plan = false;
    let mut temp_dir = None;
    let mut fetch = false;
    let mut resume = false;
    let mut building_levels = false;
    let mut search_index = false;
    let mut sar = false;
    let mut omit_sources = Vec::new();
    let mut json = false;
    let mut profile = None;
    let mut only_layers = None;
    let mut excluded_layers = None;
    let mut data_layers = Vec::new();
    let mut features = None;
    let mut languages = None;
    let mut schema = osm_tile_compiler::TileSchema::OpenMapTiles;
    let mut changes = ChangeArgs::default();
    let mut delta_from = None;
    let mut sign_delta = None;
    let mut merge_cache = osm_tile_compiler::MergeCacheOptions::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            // Inputs after the first are merged with it.
            if input.is_some() {
                extra_inputs.push(PathBuf::from(arg));
            } else {
                input = Some(PathBuf::from(arg));
            }
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(None),
            "--output" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--format" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                format =
                    Some(OutputFormat::from_id(&id).ok_or_else(|| {
                        format!("--format must be pmtiles or mbtiles, got '{id}'")
                    })?);
            }
            "--sources" => sources = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--area" => area = Some(value(&mut args, &flag)?.to_string_lossy().into_owned()),
            "--download-dir" => download_dir = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--temp-dir" => temp_dir = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--profile" => profile = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--polygon" => polygon = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--area-only" => area_only = true,
            "--name" => archive.name = value(&mut args, &flag)?.to_string_lossy().into_owned(),
            "--description" => {
                archive.description = value(&mut args, &flag)?.to_string_lossy().into_owned()
            }
            "--attribution" => {
                archive.attribution = value(&mut args, &flag)?.to_string_lossy().into_owned()
            }
            "--gzip-level" => {
                archive.gzip_level = number(value(&mut args, &flag)?, &flag)?;
                if archive.gzip_level > 9 {
                    return Err(format!(
                        "--gzip-level must be 0-9, got {}",
                        archive.gzip_level
                    ));
                }
            }
            "--tile-format" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                archive.tile_format = osm_tile_compiler::TileFormat::from_id(&id)
                    .ok_or_else(|| format!("--tile-format must be mvt or mlt, got '{id}'"))?;
            }
            "--tile-compression" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                archive.tile_compression = osm_tile_compiler::TileCompression::from_id(&id)
                    .ok_or_else(|| {
                        format!("--tile-compression must be gzip or none, got '{id}'")
                    })?;
            }
            "--center" => {
                let mut values = [0.0_f64; 3];
                for slot in &mut values {
                    let arg = args
                        .next()
                        .ok_or("--center needs three numbers: LON LAT ZOOM")?;
                    *slot = number(arg, &flag)?;
                }
                let [longitude, latitude, zoom] = values;
                if zoom.fract() != 0.0 || !(0.0..=f64::from(ZoomRange::LIMIT)).contains(&zoom) {
                    return Err(format!(
                        "--center zoom must be a whole number 0-{}, got {zoom}",
                        ZoomRange::LIMIT
                    ));
                }
                center = Some(ArchiveCenter::new(longitude, latitude, zoom as u8));
            }
            "--min-zoom" => min_zoom = number(value(&mut args, &flag)?, &flag)?,
            "--max-zoom" => max_zoom = number(value(&mut args, &flag)?, &flag)?,
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--sort-memory" => {
                let mib: u64 = number(value(&mut args, &flag)?, &flag)?;
                sort_memory = Some(
                    mib.checked_mul(1 << 20)
                        .ok_or("--sort-memory is too large")?,
                );
            }
            "--memory" => {
                let text = value(&mut args, &flag)?.to_string_lossy().into_owned();
                memory = Some(parse_memory(&text).ok_or_else(|| {
                    format!("--memory takes a size such as 16G, 12000M or 4096 (MiB), not '{text}'")
                })?);
            }
            "--plan" => plan = true,
            "--fetch" => fetch = true,
            "--resume" => resume = true,
            "--building-levels" => building_levels = true,
            "--search-index" => search_index = true,
            "--features" => features = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--sar" => sar = true,
            "--omit-sources" => {
                omit_sources.clear();
                for id in list(value(&mut args, &flag)?) {
                    if id == "all" {
                        omit_sources.extend(SupplementalDataset::ALL);
                        continue;
                    }
                    let dataset = SupplementalDataset::from_id(&id).ok_or_else(|| {
                        format!(
                            "--omit-sources: unknown dataset '{id}'; the datasets are {}, or all",
                            SupplementalDataset::ALL
                                .map(SupplementalDataset::id)
                                .join(", ")
                        )
                    })?;
                    omit_sources.push(dataset);
                }
                omit_sources.sort();
                omit_sources.dedup();
            }
            "--json" => json = true,
            "--schema" => {
                let name = value(&mut args, &flag)?.to_string_lossy().into_owned();
                schema = osm_tile_compiler::TileSchema::from_name_or_path(&name)
                    .map_err(|e| format!("--schema: {e}"))?;
            }
            "--layers" => only_layers = Some(list(value(&mut args, &flag)?)),
            "--exclude-layers" => excluded_layers = Some(list(value(&mut args, &flag)?)),
            "--languages" => {
                let list = list(value(&mut args, &flag)?);
                resolve_languages(&list).map_err(|e| format!("--languages: {}", e.message()))?;
                languages = Some(list);
            }
            "--data" => {
                let spec = value(&mut args, &flag)?.to_string_lossy().into_owned();
                data_layers.push(data_layers::parse(&spec)?);
            }
            "--data-layers" => {
                data_layers.extend(data_layers::read_file(Path::new(value(&mut args, &flag)?))?);
            }
            "--delta-from" => delta_from = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--sign-delta" => sign_delta = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--merge-cache" => merge_cache.write = true,
            "--reuse-from" => {
                merge_cache.reuse_from = Some(PathBuf::from(value(&mut args, &flag)?));
                merge_cache.write = true;
            }
            _ if changes.parse(&flag, &mut args)? => {}
            _ => return Err(format!("unknown {command} option '{flag}'")),
        }
    }
    let zoom = ZoomRange::new(min_zoom, max_zoom).map_err(|_| {
        format!(
            "zooms must satisfy 0 <= --min-zoom <= --max-zoom <= {}, got {min_zoom} and {max_zoom}",
            ZoomRange::LIMIT
        )
    })?;
    let (layers, flag) = match (only_layers, excluded_layers) {
        (Some(_), Some(_)) => {
            return Err("--layers and --exclude-layers cannot be combined".into());
        }
        (Some(only), None) => (LayerSelection::only(only), "--layers"),
        (None, Some(except)) => (LayerSelection::except(except), "--exclude-layers"),
        (None, None) => (LayerSelection::All, ""),
    };
    // A configured schema's layers are checked with the request.
    if schema.configured().is_none() {
        layers
            .resolve()
            .map_err(|e| format!("{flag}: {}", e.message()))?;
    }
    if area_only && bounds.is_none() && polygon.is_none() {
        return Err("--area-only needs --bounds or --polygon".into());
    }
    changes.check(command)?;
    if input.is_some() && area.is_some() {
        return Err(format!("{command} takes an input PBF or --area, not both"));
    }
    if area.is_none() && download_dir.is_some() {
        return Err("--download-dir is only used with --area".into());
    }
    let input_given = input.is_some() || area.is_some();
    if !input_given {
        return Err(format!("{command} needs an input PBF or --area <NAME>"));
    }
    let output = output.ok_or_else(|| match command {
        "kit" => "kit needs --output <DIR>".to_owned(),
        _ => format!("{command} needs --output <FILE.pmtiles>"),
    })?;
    if output.file_name().is_none() {
        return Err(format!(
            "--output must name a file, got {}",
            output.display()
        ));
    }
    let format = format.unwrap_or_else(|| OutputFormat::from_path(&output));
    if format != OutputFormat::PmTiles {
        if building_levels {
            return Err(format!(
                "--building-levels needs a PMTiles archive, not {}",
                format.name()
            ));
        }
        if search_index {
            return Err(format!(
                "--search-index needs a PMTiles archive, not {}",
                format.name()
            ));
        }
        if delta_from.is_some() {
            return Err(format!(
                "--delta-from needs a PMTiles archive, not {}",
                format.name()
            ));
        }
        if merge_cache.write {
            return Err(format!(
                "--merge-cache and --reuse-from need a PMTiles archive, not {}",
                format.name()
            ));
        }
    }
    let sources = match sources {
        Some(sources) => sources,
        // Nothing is read from it.
        None if omit_sources.len() == SupplementalDataset::ALL.len() => PathBuf::new(),
        None if schema
            .configured()
            .is_some_and(|schema| !schema.reads_water_polygons()) =>
        {
            PathBuf::new()
        }
        None => return Err(format!("{command} needs --sources <DIR>")),
    };
    if resume && !changes.is_empty() {
        // The updated extract is written again by every attempt, so no
        // checkpoint would match it.
        return Err("--resume does not work with change files or --replication yet".into());
    }
    if !extra_inputs.is_empty() && !changes.is_empty() {
        return Err(
            "change files and --replication apply to one input PBF; update each extract first"
                .into(),
        );
    }
    let input = match (input, area) {
        (Some(path), _) => Input::Pbf(path),
        (None, Some(name)) => Input::Area {
            name,
            directory: download_dir.unwrap_or_else(|| sources.clone()),
        },
        (None, None) => unreachable!("checked above"),
    };
    if sign_delta.is_some() && delta_from.is_none() {
        return Err("--sign-delta signs the --delta-from delta; give --delta-from".into());
    }
    Ok(Some(CompileArgs {
        input,
        extra_inputs,
        output,
        format,
        sources,
        omit_sources,
        bounds,
        polygon,
        area_only,
        center,
        archive,
        zoom,
        threads,
        sort_memory,
        memory,
        plan,
        temp_dir,
        fetch,
        resume,
        building_levels,
        search_index,
        sar,
        json,
        profile,
        layers,
        languages,
        changes,
        delta_from,
        sign_delta,
        merge_cache,
        schema,
        data_layers,
        features,
    }))
}

fn pbf_bounds(input: &Path) -> Result<CompileBounds, String> {
    let index = osm_pbf_ingest::blob_index::PbfBlobIndex::scan(input)
        .map_err(|e| format!("Failed to inspect {}: {e}", input.display()))?;
    let b = index.header().bounds.ok_or_else(|| {
        format!(
            "{} has no bounding box in its header; pass --bounds W S E N",
            input.display()
        )
    })?;
    // A box crossing the antimeridian has west above east, or east past 180.
    Ok(CompileBounds::new(b.north, b.south, b.east, b.west).normalized())
}

/// Creates the default scratch directory, or reuses one an interrupted
/// compile left, and returns its marker file, locked until
/// `release_scratch`.
fn claim_scratch(directory: &Path, resume: bool, status: &mut Status) -> Result<File, String> {
    let marker_path = directory.join(SCRATCH_MARKER);
    if directory.exists() && !marker_path.is_file() {
        return Err(format!(
            "{} already exists and is not an {NAME} scratch directory; \
             remove it or pass --temp-dir",
            directory.display()
        ));
    }
    let marker = std::fs::create_dir_all(directory)
        .and_then(|()| {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&marker_path)
        })
        .map_err(|e| format!("Failed to create {}: {e}", directory.display()))?;
    match marker.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(format!(
                "{} is in use by another compile of the same output; \
                 wait for it or pass --temp-dir",
                directory.display()
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(format!("Failed to lock {}: {e}", marker_path.display()));
        }
    }
    // A resumable compile keeps what it finds: its checkpoint decides.
    if !resume
        && remove_all_but(directory, &marker_path)
            .map_err(|e| format!("Failed to clear {}: {e}", directory.display()))?
    {
        status.line(&format!(
            "Removed what an interrupted compile left in {}",
            directory.display()
        ));
    }
    Ok(marker)
}

/// Empties the scratch directory while its marker is still locked, then
/// removes the marker and the directory.
fn release_scratch(directory: &Path, marker: File) -> Result<(), String> {
    let marker_path = directory.join(SCRATCH_MARKER);
    remove_all_but(directory, &marker_path)
        .map_err(|e| format!("Failed to remove {}: {e}", directory.display()))?;
    // Windows cannot remove an open file. A compile that claims the empty
    // directory in between keeps it. Unlock before closing: a process spawned
    // by another thread can hold a duplicate of the descriptor until it
    // execs, and on Unix that duplicate keeps the lock held after the close.
    let _ = marker.unlock();
    drop(marker);
    let _ = std::fs::remove_file(&marker_path);
    let _ = std::fs::remove_dir(directory);
    Ok(())
}

/// Removes everything in `directory` except `keep`; true if there was any.
fn remove_all_but(directory: &Path, keep: &Path) -> std::io::Result<bool> {
    let mut removed = false;
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path == keep {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
        removed = true;
    }
    Ok(removed)
}

/// Downloads the Geofabrik extract `name` names into `directory`, or finds
/// it there, and returns its path.
fn area_extract(name: &str, directory: &Path, status: &mut Status) -> Result<PathBuf, String> {
    let mut file = String::new();
    let index_url = std::env::var(GEOFABRIK_INDEX_VAR)
        .ok()
        .filter(|url| !url.is_empty());
    fetch_extract_from(
        index_url
            .as_deref()
            .unwrap_or(osm_tile_compiler::GEOFABRIK_INDEX_URL),
        directory,
        name,
        |event| match event {
            ExtractEvent::Resolving { url } => {
                status.line(&format!("Looking up '{name}' in {url}"))
            }
            ExtractEvent::Found { extract } => {
                file = extract.file_name();
                status.line(&format!(
                    "'{name}' is Geofabrik's {} ({}{})",
                    extract.id,
                    extract.name,
                    extract
                        .parent
                        .as_deref()
                        .map(|parent| format!(", in {parent}"))
                        .unwrap_or_default()
                ))
            }
            ExtractEvent::Downloading { url } => status.line(&format!("{file}: downloading {url}")),
            ExtractEvent::Received { bytes, total } => status.update(&match total {
                Some(total) if total > 0 => format!(
                    "{file}: {} of {} ({:.0}%)",
                    megabytes(bytes),
                    megabytes(total),
                    bytes as f64 / total as f64 * 100.0
                ),
                _ => format!("{file}: {}", megabytes(bytes)),
            }),
            ExtractEvent::Ready {
                path,
                bytes,
                downloaded,
            } => status.line(&format!(
                "{}: {} ({})",
                path.display(),
                if downloaded {
                    "downloaded"
                } else {
                    "already present, not downloaded again"
                },
                megabytes(bytes)
            )),
            _ => {}
        },
        interrupt::requested,
    )
    .map_err(String::from)
}

pub(super) fn compile(args: CompileArgs) -> Result<(), String> {
    // Downloads and the compile stop when asked, removing what they wrote.
    let _cooperating = interrupt::cooperate();
    let levels = building_levels_path(&args.output);
    let search_index = osm_tile_compiler::search_index_path(&args.output);
    let search_index = args.search_index.then_some(&search_index);
    // A resumable compile checks them against its checkpoint: an attempt
    // that was interrupted may have written them.
    for archive in [Some(&args.output), Some(&levels), search_index]
        .into_iter()
        .flatten()
        .filter(|_| !args.resume)
    {
        if archive.exists() {
            return Err(format!(
                "refusing to replace existing archive {}",
                archive.display()
            ));
        }
    }
    let delta = match &args.delta_from {
        Some(old) => {
            if !old.is_file() {
                return Err(format!("--delta-from: {} does not exist", old.display()));
            }
            let delta = args.output.with_extension("delta");
            if delta.exists() {
                return Err(format!(
                    "refusing to replace existing delta {}",
                    delta.display()
                ));
            }
            Some((old.clone(), delta))
        }
        None => None,
    };
    // Read before the compile, so a bad key fails before any work.
    let sign_key = match &args.sign_delta {
        Some(path) => Some(SecretKey::read(path)?),
        None => None,
    };
    let mut status = Status::new();
    let (output_path, profile_path) = (args.output.clone(), args.profile.clone());
    let (plan_only, resume, json) = (args.plan, args.resume, args.json);
    let prepared = prepare(args, &mut status)?;
    if plan_only {
        prepared.report_plan(&mut status);
        return prepared.release();
    }
    prepared.announce(&output_path, &mut status);
    let request = &prepared.request;
    if resume && osm_tile_compiler::checkpoint_directory(request).is_dir() {
        status.line(&format!(
            "Resuming from the checkpoint in {}",
            osm_tile_compiler::checkpoint_directory(request).display()
        ));
    }
    if profile_path.is_some() {
        osm_tile_compiler::stage_profile::start(request.threads);
    }
    let output = run_compile(request, &mut status);
    let profile = osm_tile_compiler::stage_profile::finish();
    // A resumable compile that did not finish keeps its checkpoints.
    let cleanup = if resume && output.is_err() {
        prepared.keep_scratch();
        Ok(())
    } else {
        prepared.release()
    };
    let resume_hint = if resume {
        "; run the same command again to resume it"
    } else {
        ""
    };
    let output = output.map_err(|error| match error {
        CompileError::Cancelled => format!(
            "the compile was cancelled; {} was not written{resume_hint}",
            output_path.display()
        ),
        error if resume => format!("{error}{resume_hint}"),
        error => error.to_string(),
    })?;
    if let Some(stage) = output.resumed_from {
        status.line(&format!("Resumed an interrupted compile at {}", stage.id()));
    }
    cleanup?;
    let result = &output.result;
    report_compile(&mut status, &output);
    write_profile(&mut status, profile_path.as_deref(), profile)?;
    if let Some((old, delta_path)) = &delta {
        let _partial = interrupt::remove_on_exit(archive::partial_path(delta_path));
        let mut options = archive::DiffOptions::default();
        options.sign_with = sign_key.clone();
        let report = archive::diff_with(old, &output_path, delta_path, &options)?;
        status.line(&format!(
            "Wrote {}: {}{}",
            delta_path.display(),
            delta_summary(&report.manifest, report.delta_bytes),
            signed_summary(&report.signed_by)
        ));
    }
    if json {
        print_json(result)?;
    }
    Ok(())
}

/// A compile that is ready to run: its inputs are there, its scratch
/// directory is claimed and its resources are planned.
pub(super) struct Prepared {
    pub(super) request: BasemapRequest,
    plan: osm_tile_compiler::ResourcePlan,
    /// The extract with the changes applied, to remove afterwards.
    updated_input: Option<PathBuf>,
    /// The locked marker of a default scratch directory.
    scratch: Option<File>,
    _scratch_on_exit: Option<interrupt::Registered>,
}

impl Prepared {
    /// Says what is about to be compiled into `output`, and with what.
    pub(super) fn announce(&self, output: &Path, status: &mut Status) {
        let request = &self.request;
        let bounds = request.area.bounds.expect("set by prepare");
        status.line(&format!(
            "Compiling {} into {} (bounds {} {} {} {}, zooms {}-{}, {} threads)",
            request.input_pbf.display(),
            output.display(),
            bounds.west,
            bounds.south,
            bounds.east,
            bounds.north,
            request.zoom.min(),
            request.zoom.max(),
            request.threads,
        ));
        for line in self.plan.lines() {
            status.line(&format!("  {line}"));
        }
        for warning in self.plan.warnings() {
            status.line(&format!("warning: {warning}"));
        }
    }

    /// `--plan`'s output.
    fn report_plan(&self, status: &mut Status) {
        for line in self.plan.lines() {
            status.line(&line);
        }
        for warning in self.plan.warnings() {
            status.line(&format!("warning: {warning}"));
        }
        if let Some(error) = self.plan.disk_error() {
            status.line(&format!("error: {error}"));
        }
    }

    /// Removes what the compile needed only while it ran.
    pub(super) fn release(self) -> Result<(), String> {
        self.remove_updated_input();
        match self.scratch {
            Some(marker) => release_scratch(&self.request.temp_dir, marker),
            None => Ok(()),
        }
    }

    /// Leaves the scratch directory, for `--resume`.
    fn keep_scratch(self) {
        self.remove_updated_input();
    }

    fn remove_updated_input(&self) {
        if let Some(updated) = &self.updated_input {
            let _ = std::fs::remove_file(updated);
        }
    }
}

/// Checks a compile, downloads its extract, claims its scratch directory,
/// applies its changes and plans its resources.
pub(super) fn prepare(args: CompileArgs, status: &mut Status) -> Result<Prepared, String> {
    if let Some(polygon) = &args.polygon {
        // Read here too, so a bad polygon fails before any download.
        osm_tile_compiler::CompileArea::read(polygon)?;
    }
    if !args.fetch {
        // A configured schema reads at most the water polygons.
        let configured = args.schema.configured();
        let missing = SupplementalDataset::ALL
            .into_iter()
            .filter(|dataset| !args.omit_sources.contains(dataset))
            .filter(|dataset| match &configured {
                None => true,
                Some(schema) => {
                    *dataset == SupplementalDataset::WaterPolygons && schema.reads_water_polygons()
                }
            })
            .filter(|dataset| !dataset.is_present(&args.sources))
            .map(SupplementalDataset::file_name)
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "{} is missing supplemental datasets: {}. Download them with \
                 '{NAME} fetch-sources {}', pass --fetch, or leave them out with \
                 --omit-sources",
                args.sources.display(),
                missing.join(", "),
                args.sources.display()
            ));
        }
    }
    for dataset in &args.omit_sources {
        status.line(&format!(
            "Leaving out {}: {}",
            dataset.id(),
            dataset.without_warning()
        ));
    }
    // After the checks above, so that none fails after a long download.
    let input = match args.input {
        Input::Pbf(path) => path,
        Input::Area { name, directory } => area_extract(&name, &directory, status)?,
    };
    let bounds = match args.bounds {
        Some(bounds) => bounds,
        None => {
            let mut bounds = pbf_bounds(&input)?;
            for extra in &args.extra_inputs {
                let more = pbf_bounds(extra)?;
                if bounds.wraps() || more.wraps() {
                    return Err(
                        "an extract's header box crosses the antimeridian; give --bounds".into(),
                    );
                }
                bounds = CompileBounds::new(
                    bounds.north.max(more.north),
                    bounds.south.min(more.south),
                    bounds.east.max(more.east),
                    bounds.west.min(more.west),
                );
            }
            bounds
        }
    };
    // A default scratch directory is ours alone, and it is removed afterwards
    // whether or not the compile succeeds. Its marker file, locked for the
    // whole compile, tells one left by an interrupted compile, which is
    // reused, from one in use, and from anything else, which are refused.
    let owned_temp = args.temp_dir.is_none();
    let temp_dir = args.temp_dir.unwrap_or_else(|| {
        let mut name = args.output.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        args.output.with_file_name(name)
    });
    let scratch = if owned_temp {
        Some(claim_scratch(&temp_dir, args.resume, status)?)
    } else {
        None
    };
    // A second Ctrl-C ends the process without waiting for the compile to
    // clean up; a default scratch directory is then removed at least, unless
    // it holds checkpoints to resume from.
    let scratch_on_exit =
        (owned_temp && !args.resume).then(|| interrupt::remove_on_exit(temp_dir.clone()));
    let threads = args
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    // A plan reads nothing and writes nothing, the changes included.
    let input = if args.changes.is_empty() || args.plan {
        input
    } else {
        // The changes are clipped to the extract's header box, or to the
        // compiled area when the header has none.
        let path = temp_dir.join(UPDATED_PBF);
        let clip = ClipTo::HeaderBounds {
            fallback: Some(bounds),
        };
        let updated = std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("Failed to create {}: {e}", temp_dir.display()))
            .and_then(|()| {
                // One left by an interrupted compile.
                let _ = std::fs::remove_file(&path);
                let request = args.changes.request(&input, &path, clip, threads);
                run_update(&request, status)
            });
        if let Err(error) = updated {
            let _ = std::fs::remove_file(&path);
            if let Some(marker) = scratch {
                let _ = release_scratch(&temp_dir, marker);
            }
            return Err(error);
        }
        path
    };
    let updated_input = (!args.changes.is_empty() && !args.plan).then(|| input.clone());
    let mut request =
        BasemapRequest::new(input, args.output.clone(), args.sources, temp_dir.clone());
    request.extra_inputs = args.extra_inputs;
    request.format = Some(args.format);
    request.sources_policy = if args.fetch {
        SourcesPolicy::FetchMissing
    } else {
        SourcesPolicy::UsePresent
    };
    request.omit_sources = args.omit_sources;
    request.area = Area::bounds(bounds);
    request.area.polygon = args.polygon.map(Into::into);
    if args.area_only {
        request.area.read = ReadScope::NearArea;
    }
    request.center = args.center;
    request.archive = args.archive;
    request.zoom = args.zoom;
    request.threads = threads;
    request.layers = args.layers;
    request.languages = args.languages;
    request.building_levels = args.building_levels;
    request.search_index = args.search_index;
    request.sar = args.sar;
    request.sort_memory = args.sort_memory;
    request.merge_cache = args.merge_cache;
    request.schema = args.schema;
    request.resume = args.resume;
    request.data_layers = args.data_layers;
    request.features = args
        .features
        .map(osm_tile_compiler::features::FeatureExport::new);
    request.memory = args.memory;
    // The plan picks the threads unless --threads did, and says where the
    // memory and disk go before anything is read.
    let plan = osm_tile_compiler::ResourcePlan::for_request(&request, args.threads);
    request.threads = plan.threads;
    Ok(Prepared {
        request,
        plan,
        updated_input,
        scratch,
        _scratch_on_exit: scratch_on_exit,
    })
}

/// Runs a compile, printing a line as each stage starts and download
/// progress in place.
fn run_compile(
    request: &BasemapRequest,
    status: &mut Status,
) -> Result<osm_tile_compiler::BasemapOutput, CompileError> {
    let start = Instant::now();
    let mut stage = None;
    compile_basemap(
        request,
        |progress| {
            if progress.stage == CompileStage::FetchSources {
                let percent = progress
                    .fraction
                    .map(|f| format!(" {:.0}%", f * 100.0))
                    .unwrap_or_default();
                status.update(&format!("{}{percent}", progress.message));
            } else if stage != Some(progress.stage) {
                status.line(&format!(
                    "[{:>7.1}s] {}",
                    start.elapsed().as_secs_f64(),
                    progress.message
                ));
            }
            stage = Some(progress.stage);
        },
        interrupt::requested,
    )
}

/// The summary of a finished compile: what it wrote, how current its data
/// is, its largest tile, the merge cache, warnings and building levels.
fn report_compile(status: &mut Status, output: &osm_tile_compiler::BasemapOutput) {
    let result = &output.result;
    status.line(&format!(
        "Wrote {}: {} tiles, {} features in {:.1} s",
        output.archive.display(),
        result.tiles,
        result.profile_features,
        result.total_seconds
    ));
    if let Some(time) = result.osm_data.timestamp_rfc3339() {
        status.line(&format!("OSM data as of {time}"));
    }
    if let Some(largest) = result.tile_stats.largest.first() {
        status.line(&format!(
            "Largest tile: {} at {}",
            largest.tile,
            kib(largest.bytes)
        ));
    }
    for data in &result.data_layers {
        status.line(&format!(
            "Data layer {}: {} features from {} ({}, {}){}",
            data.layer,
            data.read.features,
            data.file,
            data.format,
            data.read.crs,
            match (data.read.outside_bounds, data.read.without_geometry) {
                (0, 0) => String::new(),
                (outside, empty) =>
                    format!("; skipped {outside} outside the area, {empty} without geometry"),
            }
        ));
    }
    if let Some(cache) = &result.merge_cache {
        status.line(&format!(
            "Merge cache: reused {} tiles and {} tile layers, encoded {} tile layers",
            cache.tiles_reused, cache.layers_reused, cache.layers_encoded
        ));
    }
    for warning in &result.warnings {
        status.line(&format!("warning: {warning}"));
    }
    if let Some((path, report)) = &output.building_levels {
        report_levels(status, path, report);
    }
    if let Some((path, report)) = &output.search_index {
        search::report_index(status, path, report);
    }
    if let Some(features) = &result.features {
        super::features::report_export(status, features);
    }
}

/// `compile --request`: the compile a worker request asks for, with the
/// command line's progress, and its manifest written where it says.
pub(super) fn compile_request(args: RequestArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let (mut request, manifest) = crate::worker_request::read(&args.request)?;
    if let Some(threads) = args.threads {
        request.threads = threads;
    }
    let mut status = Status::new();
    status.line(&format!(
        "Compiling {} into {} as {} asks ({} threads)",
        request.input_pbf.display(),
        request.output.display(),
        args.request.display(),
        request.threads
    ));
    let output = run_compile(&request, &mut status).map_err(|error| match error {
        CompileError::Cancelled => format!(
            "the compile was cancelled; {} was not written",
            request.output.display()
        ),
        error => error.to_string(),
    })?;
    report_compile(&mut status, &output);
    std::fs::write(
        &manifest,
        serde_json::to_vec_pretty(&output.manifest()).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Failed to write the manifest {}: {e}", manifest.display()))?;
    status.line(&format!("Wrote {}", manifest.display()));
    if args.json {
        print_json(&output.result)?;
    }
    Ok(())
}
