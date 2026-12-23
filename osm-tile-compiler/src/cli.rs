//! The human command line: `compile`, `kit`, `verify-kit`, `building-levels`, `search-index`,
//! `search`, `fetch-sources`, `style`, `data-tiles`, `append-layers`, `tile-sizes`, `features`,
//! `inspect`, `verify`, `extract`, `diff`, `apply`, `update`, `pbf-info`, `pbf-merge`, `pbf-clip`,
//! `changed-area`, `serve`, `martin-config`, `osm-layers`, `osm-edits`, `osm-tags`, `dem`,
//! `contours`, `reproject`, `keygen`, `sign`, `verify-signature`, `capabilities`, `completions`,
//! `help`, `--version`.
//! Progress goes to stderr; stdout carries only what was asked for (help,
//! the version, `--json`). Usage errors exit with 2, failures with 1, and
//! a command stopped by Ctrl-C with 130 (see `interrupt`).
mod append_layers;
mod archive;
mod args;
mod building_levels;
mod capabilities;
mod compile;
mod data_layers;
mod data_tiles;
mod features;
mod help;
mod kit;
mod martin;
mod osm_edits;
mod osm_layers;
mod pbf_tools;
#[cfg(feature = "raster")]
mod raster;
#[cfg(feature = "raster")]
mod reproject;
mod schema;
mod search;
mod serve;
mod signing;
mod status;
mod style;
mod tile_sizes;
mod update;

use crate::interrupt;
use archive::{
    DeltaArgs, ExtractArgs, apply, diff, extract, inspect, parse_archive_command,
    parse_delta_command, parse_extract, verify,
};
use args::option;
use building_levels::{BuildingLevelsArgs, building_levels, parse_building_levels};
use compile::{
    CompileArgs, RequestArgs, compile, compile_request, parse_compile, parse_compile_request,
};
use data_layers::parse_data_info;
use help::wrapped;
pub(crate) use help::{HELP, USAGE};
use osm_tile_compiler::{OMT_LANGUAGES as LANGUAGES, OMT_LAYERS as LAYERS, archive::PublicKey};
use schema::{parse_schema, schema_verify};
use signing::{keygen, parse_keygen, parse_signature_command, sign, verify_signature};
use std::ffi::OsString;
use std::path::PathBuf;
use style::{StyleArgs, fetch_sources, parse_fetch_sources, parse_style, style};
use update::{UpdateArgs, parse_update, update};

const NAME: &str = "osm-tile-compiler";

#[derive(Debug)]
enum Command {
    Help,
    Version,
    Compile(Box<CompileArgs>),
    CompileRequest(RequestArgs),
    Kit(Box<kit::KitArgs>),
    VerifyKit(kit::VerifyKitArgs),
    BuildingLevels(BuildingLevelsArgs),
    SearchIndex(search::SearchIndexArgs),
    Features(features::FeaturesArgs),
    Search(search::SearchArgs),
    FetchSources(PathBuf),
    SchemaVerify {
        schema: osm_tile_compiler::TileSchema,
        json: bool,
    },
    SchemaLayers(osm_tile_compiler::TileSchema),
    Style(Box<StyleArgs>),
    Inspect {
        archive: PathBuf,
        json: bool,
    },
    DataInfo {
        spec: String,
        json: bool,
    },
    DataTiles(Box<data_tiles::DataTilesArgs>),
    AppendLayers(Box<append_layers::AppendLayersArgs>),
    TileSizes(tile_sizes::TileSizesArgs),
    Verify {
        archive: PathBuf,
        json: bool,
    },
    Extract(Box<ExtractArgs>),
    Diff(DeltaArgs),
    Apply(DeltaArgs),
    Update(Box<UpdateArgs>),
    Pbf(pbf_tools::PbfCommand),
    Serve(serve::ServeArgs),
    MartinConfig(martin::MartinArgs),
    OsmLayers(osm_layers::OsmLayersArgs),
    OsmEdits(Box<osm_edits::OsmEditsArgs>),
    OsmTags(osm_layers::OsmTagsArgs),
    #[cfg(feature = "raster")]
    Dem(Box<raster::DemArgs>),
    #[cfg(feature = "raster")]
    Contours(Box<raster::ContourArgs>),
    #[cfg(feature = "raster")]
    Reproject(Box<reproject::ReprojectArgs>),
    Completions(String),
    Capabilities {
        json: bool,
    },
    Keygen(PathBuf),
    Sign {
        file: PathBuf,
        key: PathBuf,
        json: bool,
    },
    VerifySignature {
        file: PathBuf,
        trusted: Vec<PublicKey>,
        signature: Option<PathBuf>,
        json: bool,
    },
}

/// Runs the command line on `args` (without the program name) and returns the
/// process exit status.
pub fn main(args: Vec<OsString>) -> i32 {
    let command = match parse(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}\n\nRun '{NAME} --help' for details.");
            return 2;
        }
    };
    let result = match command {
        Command::Help => {
            println!(
                "{}",
                HELP.replace("{LAYERS}", &wrapped(&LAYERS))
                    .replace("{LANGUAGES}", &wrapped(LANGUAGES))
            );
            Ok(())
        }
        Command::Version => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Compile(args) => compile(*args),
        Command::CompileRequest(args) => compile_request(args),
        Command::Kit(args) => kit::kit(*args),
        Command::VerifyKit(args) => kit::verify(args),
        Command::BuildingLevels(args) => building_levels(args),
        Command::SearchIndex(args) => search::search_index(args),
        Command::Features(args) => features::run(args),
        Command::Search(args) => search::search(args),
        Command::FetchSources(directory) => fetch_sources(&directory),
        Command::SchemaVerify { schema, json } => schema_verify(&schema, json),
        Command::SchemaLayers(schema) => {
            match schema.configured() {
                None => LAYERS.iter().for_each(|layer| println!("{layer}")),
                Some(schema) => schema.layers().iter().for_each(|layer| println!("{layer}")),
            }
            Ok(())
        }
        Command::Style(args) => style(*args),
        Command::Inspect { archive, json } => inspect(&archive, json),
        Command::DataInfo { spec, json } => data_layers::info(&spec, json),
        Command::DataTiles(args) => data_tiles::run(*args),
        Command::AppendLayers(args) => append_layers::run(*args),
        Command::TileSizes(args) => tile_sizes::run(args),
        Command::Verify { archive, json } => verify(&archive, json),
        Command::Extract(args) => extract(*args),
        Command::Diff(args) => diff(args),
        Command::Apply(args) => apply(args),
        Command::Update(args) => update(*args),
        Command::Pbf(command) => pbf_tools::run(command),
        Command::Serve(args) => serve::run(args),
        Command::MartinConfig(args) => martin::run(args),
        Command::OsmLayers(args) => osm_layers::osm_layers(args),
        Command::OsmEdits(args) => osm_edits::osm_edits(*args),
        Command::OsmTags(args) => osm_layers::osm_tags(args),
        #[cfg(feature = "raster")]
        Command::Dem(args) => raster::dem(*args),
        #[cfg(feature = "raster")]
        Command::Contours(args) => raster::contours(*args),
        #[cfg(feature = "raster")]
        Command::Reproject(args) => reproject::run(*args),
        Command::Keygen(path) => keygen(&path),
        Command::Sign { file, key, json } => sign(&file, &key, json),
        Command::VerifySignature {
            file,
            trusted,
            signature,
            json,
        } => verify_signature(&file, &trusted, signature.as_deref(), json),
        Command::Capabilities { json } => capabilities::run(json),
        Command::Completions(shell) => {
            let script = crate::completions::script(&shell, NAME).expect("checked when parsed");
            print!("{script}");
            Ok(())
        }
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("error: {message}");
            if interrupt::requested() {
                interrupt::EXIT_STATUS
            } else {
                1
            }
        }
    }
}

/// The usage error `args` give, if any. For the completions' test.
#[cfg(test)]
pub(crate) fn usage_error(args: &[OsString]) -> Option<String> {
    parse(args).err()
}

fn parse(args: &[OsString]) -> Result<Command, String> {
    let Some(first) = args.first() else {
        return Err("no command given".into());
    };
    let rest = &args[1..];
    match first.to_str() {
        Some("help" | "--help" | "-h") => Ok(Command::Help),
        Some("--version" | "-V") => Ok(Command::Version),
        Some("compile") if rest.iter().any(|arg| arg == "--request") => parse_compile_request(rest),
        Some("compile") => parse_compile(rest),
        Some("kit") => kit::parse_kit(rest),
        Some("verify-kit") => kit::parse_verify_kit(rest),
        Some("building-levels") => parse_building_levels(rest),
        Some("search-index") => search::parse_search_index(rest),
        Some("features") => features::parse(rest),
        Some("search") => search::parse_search(rest),
        Some("fetch-sources") => parse_fetch_sources(rest),
        Some("schema") => parse_schema(rest),
        Some("style") => parse_style(rest),
        Some(name @ ("inspect" | "verify")) => parse_archive_command(name, rest),
        Some("data-info") => parse_data_info(rest),
        Some("data-tiles") => data_tiles::parse(rest),
        Some("append-layers") => append_layers::parse(rest),
        Some("tile-sizes") => tile_sizes::parse(rest),
        Some("extract") => parse_extract(rest),
        Some(name @ ("diff" | "apply")) => parse_delta_command(name, rest),
        Some("update") => parse_update(rest),
        Some("pbf-info") => pbf_tools::parse_pbf_info(rest),
        Some("pbf-merge") => pbf_tools::parse_pbf_merge(rest),
        Some("pbf-clip") => pbf_tools::parse_pbf_clip(rest),
        Some("changed-area") => pbf_tools::parse_changed_area(rest),
        Some("serve") => serve::parse(rest),
        Some("martin-config") => martin::parse(rest),
        Some("osm-layers") => osm_layers::parse_osm_layers(rest),
        Some("osm-edits") => osm_edits::parse_osm_edits(rest),
        Some("osm-tags") => osm_layers::parse_osm_tags(rest),
        #[cfg(feature = "raster")]
        Some("dem") => raster::parse_dem(rest),
        #[cfg(feature = "raster")]
        Some("contours") => raster::parse_contours(rest),
        #[cfg(feature = "raster")]
        Some("reproject") => reproject::parse(rest),
        #[cfg(not(feature = "raster"))]
        Some("dem" | "contours" | "reproject") => {
            Err("this build leaves out raster support (the `raster` feature)".into())
        }
        Some("keygen") => parse_keygen(rest),
        Some(name @ ("sign" | "verify-signature")) => parse_signature_command(name, rest),
        Some("capabilities") => capabilities::parse(rest),
        Some("completions") => parse_completions(rest),
        _ => Err(format!("unknown command '{}'", first.to_string_lossy())),
    }
}

fn parse_completions(args: &[OsString]) -> Result<Command, String> {
    let shells = "bash, zsh or fish";
    match args {
        [shell] if option(shell).is_none() => {
            let shell = shell.to_string_lossy().into_owned();
            if crate::completions::SHELLS.contains(&shell.as_str()) {
                Ok(Command::Completions(shell))
            } else {
                Err(format!(
                    "unknown shell '{shell}'; completions are for {shells}"
                ))
            }
        }
        [flag] if matches!(flag.to_str(), Some("--help" | "-h")) => Ok(Command::Help),
        [] => Err(format!("completions needs a shell: {shells}")),
        _ => Err(format!("completions takes one shell: {shells}")),
    }
}
