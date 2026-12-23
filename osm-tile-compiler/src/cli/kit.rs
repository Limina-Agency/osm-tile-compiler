//! `kit` and `verify-kit`.
use super::args::{option, print_json, value};
use super::compile::{CompileArgs, parse_compile_args, prepare};
use super::signing::trusted_key;
use super::status::{Status, megabytes};
use super::{Command, NAME};
use crate::interrupt;
use osm_tile_compiler::archive::{PublicKey, SecretKey};
use osm_tile_compiler::{CompileError, CompileStage, KitReport, KitRequest, run_kit, verify_kit};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The `compile` options a kit chooses itself or has no use for.
const NOT_FOR_KITS: [&str; 13] = [
    "--delta-from",
    "--features",
    "--format",
    "--merge-cache",
    "--plan",
    "--profile",
    "--resume",
    "--reuse-from",
    "--sar",
    "--schema",
    "--search-index",
    "--sign-delta",
    "--request",
];

#[derive(Debug)]
pub(super) struct KitArgs {
    directory: PathBuf,
    name: Option<String>,
    compile: CompileArgs,
    #[cfg(feature = "raster")]
    terrain: Option<osm_tile_compiler::KitTerrain>,
    glyphs: Option<String>,
    sprite: Option<String>,
    base_url: Option<String>,
    sign: Option<PathBuf>,
    json: bool,
}

#[derive(Debug)]
pub(super) struct VerifyKitArgs {
    directory: PathBuf,
    trusted: Vec<PublicKey>,
    json: bool,
}

pub(super) fn parse_kit(args: &[OsString]) -> Result<Command, String> {
    let text = |arg: &OsString| arg.to_string_lossy().into_owned();
    let (mut directory, mut name, mut sign) = (None, None, None);
    let (mut glyphs, mut sprite, mut base_url) = (None, None, None);
    let (mut sar, mut search_index, mut contours, mut json) = (true, true, true, false);
    let mut dem = Vec::new();
    let mut blend = None;
    // The rest is `compile`'s to read.
    let mut compile = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            compile.push(arg.clone());
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" => directory = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--name" => name = Some(text(value(&mut args, &flag)?)),
            "--dem" => dem.push(text(value(&mut args, &flag)?)),
            "--blend" => blend = Some(value(&mut args, &flag)?),
            "--no-contours" => contours = false,
            "--no-sar" => sar = false,
            "--no-search-index" => search_index = false,
            "--glyphs" => glyphs = Some(text(value(&mut args, &flag)?)),
            "--sprite" => sprite = Some(text(value(&mut args, &flag)?)),
            "--base-url" => base_url = Some(text(value(&mut args, &flag)?)),
            "--sign" => sign = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--json" => json = true,
            flag if NOT_FOR_KITS.contains(&flag) => {
                return Err(format!("unknown kit option '{flag}'"));
            }
            _ => compile.push(arg.clone()),
        }
    }
    if dem.is_empty() && (blend.is_some() || !contours) {
        return Err("--blend and --no-contours need --dem <SOURCE>".into());
    }
    #[cfg(feature = "raster")]
    let terrain = if dem.is_empty() {
        None
    } else {
        let sources = dem
            .iter()
            .map(|source| osm_tile_compiler::RasterSource::parse(source))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("--dem: {e}"))?;
        let mut terrain = osm_tile_compiler::KitTerrain::new(sources);
        terrain.contours = contours;
        if let Some(width) = blend {
            terrain.blend = super::raster::blend(width, "--blend")?;
        }
        Some(terrain)
    };
    #[cfg(not(feature = "raster"))]
    if !dem.is_empty() {
        return Err("--dem: this build leaves out raster support (the `raster` feature)".into());
    }
    for (wanted, flag) in [(sar, "--sar"), (search_index, "--search-index")] {
        if wanted {
            compile.push(flag.into());
        }
    }
    compile.extend(["--format".into(), "pmtiles".into()]);
    if let Some(directory) = &directory {
        if directory.file_name().is_none() {
            return Err(format!(
                "--output must name a directory, got {}",
                directory.display()
            ));
        }
        // Names the default scratch directory, `<DIR>.tmp`.
        compile.extend(["--output".into(), directory.into()]);
    }
    let Some(compile) = parse_compile_args("kit", &compile)? else {
        return Ok(Command::Help);
    };
    Ok(Command::Kit(Box::new(KitArgs {
        directory: directory.expect("compile's options need an output"),
        name,
        compile,
        #[cfg(feature = "raster")]
        terrain,
        glyphs,
        sprite,
        base_url,
        sign,
        json,
    })))
}

pub(super) fn kit(args: KitArgs) -> Result<(), String> {
    // A stopped kit removes what it wrote.
    let _cooperating = interrupt::cooperate();
    let partial = osm_tile_compiler::kit_partial_path(&args.directory);
    // Checked before any download, as is the key.
    for path in [&args.directory, &partial] {
        if path.symlink_metadata().is_ok() {
            return Err(format!(
                "{} already exists; choose a new directory or remove it",
                path.display()
            ));
        }
    }
    let sign_with = args.sign.as_deref().map(SecretKey::read).transpose()?;
    let mut status = Status::new();
    let prepared = prepare(args.compile, &mut status)?;
    let _partial_on_exit = interrupt::remove_on_exit(partial);
    prepared.announce(&args.directory, &mut status);

    let mut request = KitRequest::new("", &args.directory, "", "");
    request.basemap = prepared.request.clone();
    request.name = args.name;
    #[cfg(feature = "raster")]
    {
        request.terrain = args.terrain;
    }
    if let Some(glyphs) = args.glyphs {
        request.glyphs = glyphs;
    }
    if let Some(sprite) = args.sprite {
        request.sprite = sprite;
    }
    request.base_url = args.base_url;
    request.sign_with = sign_with;
    #[cfg(feature = "raster")]
    let contours_wanted = request.terrain.as_ref().is_some_and(|t| t.contours);

    let written = run(&request, &mut status);
    let cleanup = prepared.release();
    let written = written.map_err(|error| match error {
        CompileError::Cancelled => format!(
            "the kit was cancelled; {} was not written",
            args.directory.display()
        ),
        error => error.to_string(),
    })?;
    cleanup?;
    report(&mut status, &written);
    #[cfg(feature = "raster")]
    if contours_wanted && written.contours.is_none() {
        status.line("The area is too flat for contour lines, so the kit has none");
    }
    if args.json {
        print_json(&written)?;
    }
    Ok(())
}

/// Runs a kit, printing a line as each stage starts and counters in place.
fn run(request: &KitRequest, status: &mut Status) -> Result<KitReport, CompileError> {
    let start = Instant::now();
    let mut current = String::new();
    run_kit(
        request,
        &mut |stage, message, fraction| {
            if stage != current && stage != CompileStage::FetchSources.id() {
                current = stage.to_owned();
                status.line(&format!(
                    "[{:>7.1}s] {message}",
                    start.elapsed().as_secs_f64()
                ));
            } else if let Some(fraction) = fraction {
                status.update(&format!("{message} {:.0}%", fraction * 100.0));
            }
        },
        &interrupt::requested,
    )
}

fn report(status: &mut Status, kit: &KitReport) {
    let manifest = &kit.manifest;
    status.line(&format!(
        "Wrote {}: {} in {} files",
        kit.directory.display(),
        megabytes(kit.bytes),
        manifest.files.len() + 1 + usize::from(kit.signed_by.is_some()),
    ));
    let size = |path: &str| {
        let file = manifest.files.iter().find(|file| file.path == path);
        megabytes(file.map_or(0, |file| file.bytes))
    };
    let basemap = &manifest.basemap;
    status.line(&format!(
        "  {}: {}, zooms {}-{}{}",
        basemap.path,
        size(&basemap.path),
        basemap.min_zoom,
        basemap.max_zoom,
        if basemap.sar {
            ", with the sar layer"
        } else {
            ""
        }
    ));
    if let Some(path) = &manifest.search_index {
        let names = kit.search_index.as_ref().map_or(0, |index| index.records);
        status.line(&format!("  {path}: {}, {names} names", size(path)));
    }
    if let Some(path) = &manifest.building_levels {
        status.line(&format!("  {path}: {}", size(path)));
    }
    let relief = [
        manifest
            .terrain
            .as_ref()
            .map(|t| (&t.path, t.min_zoom, t.max_zoom)),
        manifest
            .contours
            .as_ref()
            .map(|c| (&c.path, c.min_zoom, c.max_zoom)),
    ];
    for (path, min_zoom, max_zoom) in relief.into_iter().flatten() {
        status.line(&format!(
            "  {path}: {}, zooms {min_zoom}-{max_zoom}",
            size(path)
        ));
    }
    status.line(&format!("  {}", manifest.style.path));
    if let Some(time) = &manifest.osm_data_timestamp {
        status.line(&format!("OSM data as of {time}"));
    }
    for warning in &kit.compile.warnings {
        status.line(&format!("warning: {warning}"));
    }
    if !kit.missing.is_empty() {
        status.line(&format!(
            "warning: the style's source has no {}",
            kit.missing.join(", ")
        ));
    }
    match &kit.signed_by {
        Some(key) => status.line(&format!("Signed by {key}")),
        None => status.line(&format!(
            "Not signed: '{NAME} keygen' makes a key for --sign, or sign {} later",
            kit.directory
                .join(osm_tile_compiler::KIT_MANIFEST)
                .display()
        )),
    }
}

pub(super) fn parse_verify_kit(args: &[OsString]) -> Result<Command, String> {
    let (mut directory, mut trusted, mut json) = (None, Vec::new(), false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag @ "--trusted-key") => trusted.push(trusted_key(value(&mut args, flag)?)?),
            Some(flag) => return Err(format!("unknown verify-kit option '{flag}'")),
            None if directory.is_some() => return Err("verify-kit takes one kit".into()),
            None => directory = Some(PathBuf::from(arg)),
        }
    }
    Ok(Command::VerifyKit(VerifyKitArgs {
        directory: directory.ok_or("verify-kit needs a kit's directory")?,
        trusted,
        json,
    }))
}

pub(super) fn verify(args: VerifyKitArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    let directory: &Path = &args.directory;
    let verified = verify_kit(
        directory,
        &args.trusted,
        &mut |_, message, _| status.update(message),
        &interrupt::requested,
    )
    .map_err(|e| e.to_string())?;
    for path in &verified.unlisted {
        status.line(&format!(
            "warning: {path} is not part of the kit; nothing vouches for it"
        ));
    }
    status.line(&format!(
        "{}: all {} files match the manifest ({}); {}",
        directory.display(),
        verified.manifest.files.len(),
        megabytes(verified.bytes),
        if verified.signed_by.is_empty() {
            "not signed".to_owned()
        } else {
            format!(
                "signed by {}{}",
                verified.signed_by.join(", "),
                if verified.trusted {
                    ", a trusted key"
                } else {
                    ""
                }
            )
        }
    ));
    if args.json {
        print_json(&verified)?;
    }
    Ok(())
}
