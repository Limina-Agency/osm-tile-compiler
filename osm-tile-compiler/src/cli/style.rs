//! `style` and `fetch-sources`.
use super::Command;
use super::args::{list, option, value};
use super::status::{Status, megabytes};
use crate::interrupt;
use osm_tile_compiler::{
    FetchEvent, FetchMode, Relief, StyleFormat, StylePackEvent, StylePackRequest, StyleRequest,
    StyleSchema, SupplementalDataset, fetch_sources as fetch_datasets, kib, resolve_languages,
    run_style, write_style_pack,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct StyleArgs {
    archive: String,
    glyphs: Option<String>,
    sprite: Option<String>,
    offline: Option<PathBuf>,
    archive_file: Option<PathBuf>,
    languages: Option<Vec<String>>,
    base_url: Option<String>,
    sar: bool,
    tile_format: osm_tile_compiler::TileFormat,
    format: StyleFormat,
    output: Option<PathBuf>,
    schema: Option<StyleSchema>,
    json: bool,
    relief: Relief,
    schema_file: Option<PathBuf>,
    layer_styles: Option<PathBuf>,
    layer_styles_archive: Option<String>,
}

pub(super) fn parse_fetch_sources(args: &[OsString]) -> Result<Command, String> {
    let mut directory = None;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some(flag) => return Err(format!("unknown fetch-sources option '{flag}'")),
            None if directory.is_some() => {
                return Err(format!(
                    "unexpected argument '{}': fetch-sources takes one directory",
                    arg.to_string_lossy()
                ));
            }
            None => directory = Some(PathBuf::from(arg)),
        }
    }
    Ok(Command::FetchSources(
        directory.ok_or("fetch-sources needs a directory")?,
    ))
}

pub(super) fn parse_style(args: &[OsString]) -> Result<Command, String> {
    let mut archive = None;
    let mut glyphs = None;
    let mut sprite = None;
    let mut offline = None;
    let mut archive_file = None;
    let mut languages = None;
    let mut base_url = None;
    let mut sar = false;
    let mut tile_format = osm_tile_compiler::TileFormat::Mvt;
    let mut format = StyleFormat::Maplibre;
    let mut output = None;
    let mut schema = None;
    let mut json = false;
    let mut relief = Relief::default();
    let mut schema_file = None;
    let mut layer_styles = None;
    let mut layer_styles_archive = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            if archive.is_some() {
                return Err(format!(
                    "unexpected argument '{}': style takes one archive URL",
                    arg.to_string_lossy()
                ));
            }
            archive = Some(arg.to_string_lossy().into_owned());
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--glyphs" => {
                let url = value(&mut args, &flag)?.to_string_lossy().into_owned();
                if !url.contains("{fontstack}") || !url.contains("{range}") {
                    return Err(format!(
                        "--glyphs must contain {{fontstack}} and {{range}}, got '{url}'"
                    ));
                }
                glyphs = Some(url);
            }
            "--sprite" => sprite = Some(value(&mut args, &flag)?.to_string_lossy().into_owned()),
            "--offline" => offline = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--archive-file" => archive_file = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--languages" => {
                let list = list(value(&mut args, &flag)?);
                resolve_languages(&list).map_err(|e| format!("--languages: {}", e.message()))?;
                languages = Some(list);
            }
            "--base-url" => {
                base_url = Some(value(&mut args, &flag)?.to_string_lossy().into_owned());
            }
            "--sar" => sar = true,
            "--tile-format" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                tile_format = osm_tile_compiler::TileFormat::from_id(&id)
                    .ok_or_else(|| format!("--tile-format must be mvt or mlt, got '{id}'"))?;
            }
            "--format" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                format = StyleFormat::from_id(&id)
                    .ok_or_else(|| format!("--format must be maplibre or qml, got '{id}'"))?;
            }
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--schema" => {
                let id = value(&mut args, &flag)?.to_string_lossy().into_owned();
                schema = Some(StyleSchema::from_id(&id).ok_or_else(|| {
                    format!("--schema must be openmaptiles or shortbread, got '{id}'")
                })?);
            }
            "--json" => json = true,
            "--schema-file" => schema_file = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--layer-styles" => layer_styles = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--layer-styles-archive" => {
                layer_styles_archive =
                    Some(value(&mut args, &flag)?.to_string_lossy().into_owned());
            }
            "--hillshade" | "--terrain" => {
                if relief.dem_url.is_some() {
                    return Err("give one of --hillshade and --terrain".into());
                }
                relief.dem_url = Some(value(&mut args, &flag)?.to_string_lossy().into_owned());
                relief.terrain = flag == "--terrain";
            }
            "--dem-encoding" => {
                let encoding = value(&mut args, &flag)?.to_string_lossy().into_owned();
                if !matches!(encoding.as_str(), "terrarium" | "mapbox") {
                    return Err(format!(
                        "--dem-encoding takes terrarium or mapbox, got '{encoding}'"
                    ));
                }
                relief.encoding = encoding;
            }
            "--dem-tile-size" => {
                let size: u32 = super::args::number(value(&mut args, &flag)?, &flag)?;
                if !matches!(size, 256 | 512) {
                    return Err("--dem-tile-size must be 256 or 512".into());
                }
                relief.tile_size = size;
            }
            "--contours" => {
                relief.contours_url = Some(value(&mut args, &flag)?.to_string_lossy().into_owned());
            }
            "--contour-layer" => {
                relief.contour_layer = value(&mut args, &flag)?.to_string_lossy().into_owned();
            }
            _ => return Err(format!("unknown style option '{flag}'")),
        }
    }
    if offline.is_some() {
        for (given, flag) in [
            (format == StyleFormat::Qml, "--format qml"),
            (output.is_some(), "--output"),
            (schema.is_some(), "--schema"),
            (json, "--json"),
            (schema_file.is_some(), "--schema-file"),
            (layer_styles.is_some(), "--layer-styles"),
            (layer_styles_archive.is_some(), "--layer-styles-archive"),
        ] {
            if given {
                return Err(format!(
                    "{flag} does not go with --offline, which writes a MapLibre style pack"
                ));
            }
        }
    }
    if offline.is_none() {
        for (given, flag) in [
            (languages.is_some(), "--languages"),
            (archive_file.is_some(), "--archive-file"),
            (base_url.is_some(), "--base-url"),
        ] {
            if given {
                return Err(format!("{flag} needs --offline"));
            }
        }
    }
    if relief.dem_url.is_none() {
        for (given, flag) in [
            (relief.encoding != "terrarium", "--dem-encoding"),
            (relief.tile_size != 512, "--dem-tile-size"),
        ] {
            if given {
                return Err(format!("{flag} needs --hillshade or --terrain"));
            }
        }
    }
    if layer_styles_archive.is_some() && layer_styles.is_none() {
        return Err("--layer-styles-archive needs --layer-styles".into());
    }
    if relief.contours_url.is_none() && relief.contour_layer != "contour" {
        return Err("--contour-layer needs --contours".into());
    }
    Ok(Command::Style(Box::new(StyleArgs {
        archive: archive.ok_or("style needs an archive URL")?,
        glyphs,
        sprite,
        offline,
        archive_file,
        languages,
        base_url,
        sar,
        tile_format,
        format,
        output,
        schema,
        json,
        relief,
        schema_file,
        layer_styles,
        layer_styles_archive,
    })))
}

/// Fetches every dataset into `directory`, reporting each on `status`.
fn fetch(directory: &Path, status: &mut Status) -> Result<(), String> {
    fetch_datasets(
        directory,
        &SupplementalDataset::ALL,
        FetchMode::Verify,
        |event| match event {
            FetchEvent::Checking { dataset, .. } => {
                status.update(&format!("{}: verifying", dataset.file_name()))
            }
            FetchEvent::Downloading { dataset, url } => {
                status.line(&format!("{}: downloading {url}", dataset.file_name()))
            }
            FetchEvent::Received {
                dataset,
                bytes,
                total,
            } => status.update(&match total {
                Some(total) if total > 0 => format!(
                    "{}: {} of {} ({:.0}%)",
                    dataset.file_name(),
                    megabytes(bytes),
                    megabytes(total),
                    bytes as f64 / total as f64 * 100.0
                ),
                _ => format!("{}: {}", dataset.file_name(), megabytes(bytes)),
            }),
            FetchEvent::Ready {
                dataset,
                bytes,
                downloaded,
            } => status.line(&format!(
                "{}: {} ({})",
                dataset.file_name(),
                if downloaded {
                    "downloaded"
                } else {
                    "up to date"
                },
                megabytes(bytes)
            )),
            _ => {}
        },
        interrupt::requested,
    )
    .map(drop)
    .map_err(String::from)
}

pub(super) fn fetch_sources(directory: &Path) -> Result<(), String> {
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    status.line(&format!(
        "Fetching supplemental datasets into {}",
        directory.display()
    ));
    fetch(directory, &mut status)?;
    status.line(&format!(
        "Supplemental datasets ready in {}",
        directory.display()
    ));
    Ok(())
}

/// Prints the style for the archive, or with `--offline` writes the pack.
pub(super) fn style(args: StyleArgs) -> Result<(), String> {
    let Some(directory) = args.offline else {
        let mut request = StyleRequest::new(args.archive);
        request.format = args.format;
        request.output = args.output;
        request.glyphs = args.glyphs;
        request.sprite = args.sprite;
        request.sar = args.sar;
        request.tile_format = args.tile_format;
        request.schema = args.schema;
        request.relief = args.relief;
        request.custom_schema = args.schema_file;
        request.layer_styles = args.layer_styles;
        request.layer_styles_archive = args.layer_styles_archive;
        let report = run_style(&request, &mut |_, _, _| {}, &|| false)
            .map_err(|e| e.message().to_string())?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
        } else if let Some(style) = &report.style {
            print!("{style}");
        } else if let Some(output) = &report.output {
            eprintln!(
                "Wrote {}: the {} style for {}{}{}, {} styles, {}",
                output.display(),
                match report.format {
                    StyleFormat::Qml => "QGIS",
                    _ => "MapLibre",
                },
                match (report.basemap, report.schema) {
                    (false, _) => "style blocks only",
                    (true, StyleSchema::Shortbread) => "Shortbread",
                    _ => "OpenMapTiles",
                },
                if report.sar {
                    " with the sar layer"
                } else {
                    ""
                },
                match (report.basemap, report.block_styles) {
                    (true, n) if n > 0 => format!(" and {n} from style blocks"),
                    _ => String::new(),
                },
                report.styles,
                kib(report.bytes)
            );
        }
        return Ok(());
    };
    let _cooperating = interrupt::cooperate();
    let mut status = Status::new();
    // ARCHIVE_URL may name the archive on this machine.
    let local = args
        .archive
        .strip_prefix("pmtiles://")
        .unwrap_or(&args.archive);
    let local = Path::new(local.strip_prefix("file://").unwrap_or(local));
    let archive_file = args
        .archive_file
        .or_else(|| local.is_file().then(|| local.to_owned()));
    if archive_file.is_none() {
        status.line(&format!(
            "{} is not a local file: writing the Latin glyph ranges{}, not \
             necessarily every one the labels use; --archive-file reads them",
            args.archive,
            if args.languages.is_some() {
                " and --languages' scripts"
            } else {
                ""
            }
        ));
    }
    let mut request = StylePackRequest::new(&directory, args.archive);
    request.archive_file = archive_file;
    request.languages = args.languages;
    request.base_url = args.base_url;
    request.sar = args.sar;
    request.tile_format = args.tile_format;
    request.relief = args.relief;
    if let Some(glyphs) = args.glyphs {
        request.glyphs = glyphs;
    }
    if let Some(sprite) = args.sprite {
        request.sprite = sprite;
    }
    status.line(&format!(
        "Writing an offline style pack to {}",
        directory.display()
    ));
    let report = write_style_pack(
        &request,
        |event| match event {
            StylePackEvent::ReadingArchive => {
                status.update("Reading the archive's labels for the glyphs they use")
            }
            StylePackEvent::Fetched { done, total, bytes } => {
                status.update(&format!("Fetched {done} of {total} files, {}", kib(bytes)))
            }
            _ => {}
        },
        interrupt::requested,
    )
    .map_err(|e| e.message().to_string())?;
    for path in &report.missing {
        status.line(&format!("Not at the source, left out: {path}"));
    }
    status.line(&format!(
        "Wrote {}: style.json, {} glyph ranges of {} fonts, the sprite; {} files, {}",
        report.directory.display(),
        report.ranges.len(),
        report.fontstacks.len(),
        report.files,
        kib(report.bytes)
    ));
    Ok(())
}
