//! `inspect`, `verify`, `extract`, `diff` and `apply`.
use super::Command;
use super::args::{number, option, parse_bounds, print_json, value};
use super::signing::trusted_key;
use super::status::megabytes;
use crate::interrupt;
use osm_tile_compiler::{
    CompileBounds, ZoomRange,
    archive::{self, ArchiveReport, DeltaManifest, PublicKey, SecretKey},
    kib,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug)]
pub(super) struct ExtractArgs {
    input: PathBuf,
    output: PathBuf,
    bounds: Option<CompileBounds>,
    polygon: Option<PathBuf>,
    min_zoom: Option<u8>,
    max_zoom: Option<u8>,
    json: bool,
}

/// `diff` and `apply`: the old archive, then the new archive (`diff`) or the
/// delta (`apply`).
#[derive(Debug)]
pub(super) struct DeltaArgs {
    base: PathBuf,
    other: PathBuf,
    output: PathBuf,
    json: bool,
    /// `diff --sign`.
    sign: Option<PathBuf>,
    /// `diff --changed-tiles`.
    changed_tiles: Option<PathBuf>,
    /// `apply --trusted-key`.
    trusted: Vec<PublicKey>,
    /// `apply --in-place`: `output` is `base`, replaced atomically.
    in_place: bool,
}

pub(super) fn parse_archive_command(name: &str, args: &[OsString]) -> Result<Command, String> {
    let mut archive = None;
    let mut json = false;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag) => return Err(format!("unknown {name} option '{flag}'")),
            None if archive.is_some() => {
                return Err(format!(
                    "unexpected argument '{}': {name} takes one archive",
                    arg.to_string_lossy()
                ));
            }
            None => archive = Some(PathBuf::from(arg)),
        }
    }
    let archive = archive.ok_or_else(|| format!("{name} needs an archive"))?;
    Ok(if name == "inspect" {
        Command::Inspect { archive, json }
    } else {
        Command::Verify { archive, json }
    })
}

pub(super) fn parse_extract(args: &[OsString]) -> Result<Command, String> {
    let mut input = None;
    let mut output = None;
    let mut bounds = None;
    let mut polygon = None;
    let (mut min_zoom, mut max_zoom) = (None, None);
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if input.is_some() {
                return Err(format!(
                    "unexpected argument '{}': extract takes one archive",
                    arg.to_string_lossy()
                ));
            }
            input = Some(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, "--output")?)),
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--polygon" => polygon = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--min-zoom" => min_zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--max-zoom" => max_zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--json" => json = true,
            _ => return Err(format!("unknown extract option '{flag}'")),
        }
    }
    if let (Some(min), Some(max)) = (min_zoom, max_zoom)
        && min > max
    {
        return Err(format!(
            "--min-zoom must not exceed --max-zoom, got {min} and {max}"
        ));
    }
    if bounds.is_none() && polygon.is_none() && min_zoom.is_none() && max_zoom.is_none() {
        return Err("extract needs --bounds, --polygon, --min-zoom or --max-zoom".into());
    }
    Ok(Command::Extract(Box::new(ExtractArgs {
        input: input.ok_or("extract needs an archive")?,
        output: output.ok_or("extract needs --output")?,
        bounds,
        polygon,
        min_zoom,
        max_zoom,
        json,
    })))
}

pub(super) fn parse_delta_command(name: &str, args: &[OsString]) -> Result<Command, String> {
    let mut paths = Vec::new();
    let mut output = None;
    let mut json = false;
    let (mut sign, mut changed_tiles, mut trusted) = (None, None, Vec::new());
    let mut in_place = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some("--output" | "-o") => output = Some(PathBuf::from(value(&mut args, "--output")?)),
            Some(flag @ "--sign") if name == "diff" => {
                sign = Some(PathBuf::from(value(&mut args, flag)?));
            }
            Some(flag @ "--changed-tiles") if name == "diff" => {
                changed_tiles = Some(PathBuf::from(value(&mut args, flag)?));
            }
            Some(flag @ "--trusted-key") if name == "apply" => {
                trusted.push(trusted_key(value(&mut args, flag)?)?);
            }
            Some("--in-place") if name == "apply" => in_place = true,
            Some(flag) => return Err(format!("unknown {name} option '{flag}'")),
            None => paths.push(PathBuf::from(arg)),
        }
    }
    let second = if name == "diff" {
        "NEW.pmtiles"
    } else {
        "FILE.delta"
    };
    let [base, other]: [PathBuf; 2] = paths
        .try_into()
        .map_err(|_| format!("{name} takes two files: OLD.pmtiles and {second}"))?;
    let output = match (output, in_place) {
        (Some(_), true) => return Err("apply takes --output or --in-place, not both".into()),
        (None, true) => base.clone(),
        (output, false) => output.ok_or_else(|| {
            if name == "apply" {
                "apply needs --output or --in-place".to_string()
            } else {
                format!("{name} needs --output")
            }
        })?,
    };
    let args = DeltaArgs {
        base,
        other,
        output,
        json,
        sign,
        changed_tiles,
        trusted,
        in_place,
    };
    Ok(if name == "diff" {
        Command::Diff(args)
    } else {
        Command::Apply(args)
    })
}

pub(super) fn inspect(path: &Path, json: bool) -> Result<(), String> {
    let report = osm_tile_compiler::archive::inspect(path)?;
    if json {
        print_json(&report)?;
        return Ok(());
    }
    print!("{}", describe(path, &report));
    Ok(())
}

pub(super) fn verify(path: &Path, json: bool) -> Result<(), String> {
    let report = osm_tile_compiler::archive::inspect(path)?;
    if json {
        print_json(&report)?;
    }
    if report.problem_count == 0 {
        if !json {
            println!(
                "{}: valid, {} tiles checked",
                path.display(),
                report.tile_stats.tiles()
            );
        }
        return Ok(());
    }
    if !json {
        for problem in &report.problems {
            eprintln!("problem: {problem}");
        }
    }
    let unlisted = report.problem_count - report.problems.len() as u64;
    Err(format!(
        "{} has {} problems{}",
        path.display(),
        report.problem_count,
        if unlisted > 0 {
            format!(" ({unlisted} not listed)")
        } else {
            String::new()
        }
    ))
}

pub(super) fn extract(args: ExtractArgs) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let url = args
        .input
        .to_str()
        .filter(|text| archive::is_remote_source(text))
        .map(str::to_owned);
    let mut request = match &url {
        Some(url) => archive::ExtractRequest::remote(url, &args.output),
        None => archive::ExtractRequest::new(&args.input, &args.output),
    };
    request.bounds = args.bounds;
    if let Some(polygon) = &args.polygon {
        request.polygon = Some(osm_tile_compiler::CompileArea::read(polygon)?);
    }
    if args.min_zoom.is_some() || args.max_zoom.is_some() {
        // Without --max-zoom, up to whatever the source holds.
        let max = args.max_zoom.unwrap_or(ZoomRange::LIMIT);
        let min = args.min_zoom.unwrap_or(0).min(max);
        request.zoom = Some(ZoomRange::new(min, max).map_err(|_| {
            format!(
                "zooms must satisfy 0 <= --min-zoom <= --max-zoom <= {}, got {min} and {max}",
                ZoomRange::LIMIT
            )
        })?);
    }
    let started = Instant::now();
    if let Some(url) = &url
        && !args.json
    {
        eprintln!("Reading {url} by range requests");
    }
    let report = archive::extract(&request, interrupt::requested)?;
    if args.json {
        print_json(&report)?;
    } else {
        let [west, south, east, north] = report.bounds;
        eprintln!(
            "Wrote {}: {}, {} of {} tiles, zooms {}-{}, bounds {west} {south} {east} {north}, in {:.1} s",
            args.output.display(),
            megabytes(report.bytes),
            report.tiles,
            report.source_tiles,
            report.zooms[0],
            report.zooms[1],
            started.elapsed().as_secs_f64()
        );
        if url.is_some() {
            eprintln!(
                "Downloaded {} in {} range requests",
                megabytes(report.bytes_read),
                report.requests
            );
        }
    }
    Ok(())
}

pub(super) fn delta_summary(manifest: &DeltaManifest, delta_bytes: u64) -> String {
    let megabytes = |bytes: u64| {
        if bytes < 1_000_000 {
            format!("{:.1} kB", bytes as f64 / 1e3)
        } else {
            megabytes(bytes)
        }
    };
    let tiles = &manifest.tiles;
    format!(
        "{} delta for a {} archive ({} copied from the old one, {} tiles patched); tiles: {} changed, {} added, {} removed, {} unchanged",
        megabytes(delta_bytes),
        megabytes(manifest.target.bytes),
        megabytes(manifest.copied_bytes),
        manifest.patched_tiles,
        tiles.changed,
        tiles.added,
        tiles.removed,
        tiles.unchanged
    )
}

pub(super) fn diff(args: DeltaArgs) -> Result<(), String> {
    let mut options = archive::DiffOptions::default();
    if let Some(key) = &args.sign {
        options.sign_with = Some(SecretKey::read(key)?);
    }
    options.changed_tiles = args.changed_tiles.clone();
    let _partial = interrupt::remove_on_exit(archive::partial_path(&args.output));
    let report = archive::diff_with(&args.base, &args.other, &args.output, &options)?;
    if args.json {
        print_json(&report)?;
    } else {
        eprintln!(
            "Wrote {}: {}{}",
            args.output.display(),
            delta_summary(&report.manifest, report.delta_bytes),
            signed_summary(&report.signed_by)
        );
        if let Some((path, tiles)) = &report.changed_tiles {
            eprintln!("Wrote {}: {tiles} tiles differ", path.display());
        }
    }
    Ok(())
}

pub(super) fn signed_summary(signed_by: &[String]) -> String {
    if signed_by.is_empty() {
        "; not signed".into()
    } else {
        format!("; signed by {}", signed_by.join(", "))
    }
}

pub(super) fn apply(args: DeltaArgs) -> Result<(), String> {
    let _partial = interrupt::remove_on_exit(archive::partial_path(&args.output));
    let report = if args.in_place {
        archive::apply_in_place(&args.base, &args.other, &args.trusted)?
    } else {
        archive::apply_trusted(&args.base, &args.other, &args.output, &args.trusted)?
    };
    if args.json {
        print_json(&report)?;
    } else {
        eprintln!(
            "Wrote {} (SHA-256 {}): {}{}{}",
            args.output.display(),
            report.manifest.target.sha256,
            delta_summary(&report.manifest, report.delta_bytes),
            signed_summary(&report.signed_by),
            if report.trusted {
                ", a trusted key"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// `inspect`'s text: the header, metadata, size statistics and problems.
fn describe(path: &Path, report: &ArchiveReport) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    let [west, south, east, north] = report.bounds;
    let (longitude, latitude, zoom) = report.center;
    let _ = writeln!(
        text,
        "{}: {:.1} MB, {} tiles ({}), zooms {}-{}{}",
        path.display(),
        report.file_bytes as f64 / 1e6,
        report.tile_type,
        report.tile_compression,
        report.zooms[0],
        report.zooms[1],
        if report.clustered { ", clustered" } else { "" }
    );
    let _ = writeln!(text, "Bounds: {west} {south} {east} {north}");
    let _ = writeln!(text, "Center: {longitude} {latitude} at zoom {zoom}");
    let _ = writeln!(
        text,
        "Tiles: {} addressed, {} entries, {} distinct",
        report.addressed_tiles, report.tile_entries, report.tile_contents
    );
    let metadata = &report.metadata;
    let layers = metadata["vector_layers"]
        .as_array()
        .map(|layers| {
            layers
                .iter()
                .filter_map(|layer| layer["id"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let raster = matches!(report.tile_type.as_str(), "png" | "webp" | "jpeg" | "avif");
    if raster {
        let mut line = format!(
            "Metadata: {}; raster",
            metadata["name"].as_str().unwrap_or("no name")
        );
        if let Some(encoding) = metadata["encoding"].as_str() {
            let _ = write!(line, ", {encoding} heights");
        }
        if let Some(size) = metadata["tileSize"].as_u64() {
            let _ = write!(line, ", {size} px tiles");
        }
        let _ = writeln!(text, "{line}");
    } else {
        let _ = writeln!(
            text,
            "Metadata: {} ({}); layers: {layers}",
            metadata["name"].as_str().unwrap_or("no name"),
            metadata["version"].as_str().unwrap_or("no version"),
        );
    }
    if let Some(generator) = metadata["generator"].as_str() {
        let _ = writeln!(text, "Generator: {generator}");
    }
    // Raster archives, and contour lines made from rasters, hold no OSM data.
    let from_rasters = raster
        || metadata["generator"]
            .as_str()
            .is_some_and(|g| g.starts_with("osm-raster"));
    match metadata["osm_data_timestamp"].as_str() {
        _ if from_rasters => {}
        Some(time) => {
            let mut line = format!("OSM data as of {time}");
            if let Some(sequence) = metadata["osm_replication_sequence"].as_i64() {
                let _ = write!(line, ", sequence {sequence}");
            }
            if let Some(url) = metadata["osm_replication_url"].as_str() {
                let _ = write!(line, " of {url}");
            }
            let _ = writeln!(text, "{line}");
        }
        None => {
            let _ = writeln!(
                text,
                "OSM data: date unknown (the extract's header gives none)"
            );
        }
    }
    let _ = writeln!(
        text,
        "\nzoom    tiles       total      p50      p90      p99      max"
    );
    let number = |bytes: u64| format!("{:.1}", bytes as f64 / 1024.0);
    for zoom in &report.tile_stats.zooms {
        let _ = writeln!(
            text,
            "{:>4} {:>8} {:>11} {:>8} {:>8} {:>8} {:>8}",
            zoom.zoom,
            zoom.tiles,
            number(zoom.bytes),
            number(zoom.p50_bytes),
            number(zoom.p90_bytes),
            number(zoom.p99_bytes),
            number(zoom.max_bytes),
        );
    }
    let _ = writeln!(text, "(KiB as stored)\n\nLargest tiles:");
    for tile in &report.tile_stats.largest {
        let layers = tile
            .layers
            .iter()
            .take(3)
            .map(|(name, bytes)| format!("{name} {}", kib(*bytes)))
            .collect::<Vec<_>>()
            .join(", ");
        let mut line = format!("  {:<16} {:>12}", tile.tile, kib(tile.bytes));
        if !layers.is_empty() {
            let _ = write!(line, "  ({layers})");
        }
        let _ = writeln!(text, "{line}");
    }
    if report.problem_count == 0 {
        let _ = writeln!(text, "\nNo problems found.");
    } else {
        let _ = writeln!(text, "\n{} problems:", report.problem_count);
        for problem in &report.problems {
            let _ = writeln!(text, "  {problem}");
        }
    }
    text
}
