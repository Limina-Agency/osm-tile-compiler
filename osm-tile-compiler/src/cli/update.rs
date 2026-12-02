//! `update`, and the change files and replication server that `compile`
//! applies too.
use super::Command;
use super::args::{number, option, parse_bounds, print_json, value};
use super::status::Status;
use osm_tile_compiler::{
    ChangedTilesRequest, ClipTo, CompileBounds, DEFAULT_MAX_DIFFS, Replication, UpdateEvent,
    UpdateReport, UpdateRequest, ZoomRange, update_extract,
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The change files and replication server `compile` and `update` apply.
#[derive(Debug, Default)]
pub(super) struct ChangeArgs {
    files: Vec<PathBuf>,
    replication: Option<Replication>,
    until: Option<u64>,
    max_diffs: Option<u64>,
    no_clip: bool,
}

impl ChangeArgs {
    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.replication.is_none()
    }

    /// Reads one of the shared options; false when `flag` is not one.
    pub(super) fn parse<'a>(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = &'a OsString>,
    ) -> Result<bool, String> {
        match flag {
            "--changes" => self.files.push(PathBuf::from(value(args, flag)?)),
            "--replication" => {
                let source = value(args, flag)?.to_string_lossy();
                self.replication =
                    Some(Replication::parse(&source).map_err(|e| format!("{flag}: {e}"))?);
            }
            "--until" => self.until = Some(number(value(args, flag)?, flag)?),
            "--max-diffs" => self.max_diffs = Some(number(value(args, flag)?, flag)?),
            "--no-clip" => self.no_clip = true,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The options that only mean something with changes to apply.
    pub(super) fn check(&self, command: &str) -> Result<(), String> {
        if self.replication.is_none() && (self.until.is_some() || self.max_diffs.is_some()) {
            return Err(format!(
                "{command}: --until and --max-diffs need --replication"
            ));
        }
        if self.is_empty() && self.no_clip {
            return Err(format!("{command}: --no-clip needs changes to apply"));
        }
        Ok(())
    }

    pub(super) fn request(
        &self,
        input: &Path,
        output: &Path,
        clip: ClipTo,
        threads: usize,
    ) -> UpdateRequest {
        let mut request = UpdateRequest::new(input, output);
        request.change_files = self.files.clone();
        request.replication = self.replication.clone();
        request.until = self.until;
        request.max_diffs = self.max_diffs.unwrap_or(DEFAULT_MAX_DIFFS);
        request.clip = if self.no_clip { ClipTo::Nothing } else { clip };
        request.threads = threads;
        request
    }
}

#[derive(Debug)]
pub(super) struct UpdateArgs {
    input: PathBuf,
    output: PathBuf,
    changes: ChangeArgs,
    bounds: Option<CompileBounds>,
    threads: Option<usize>,
    json: bool,
    changed_tiles: Option<ChangedTilesRequest>,
}

pub(super) fn parse_update(args: &[OsString]) -> Result<Command, String> {
    let mut paths = Vec::new();
    let mut output = None;
    let mut changes = ChangeArgs::default();
    let mut bounds = None;
    let mut threads = None;
    let mut json = false;
    let mut changed_tiles = None;
    let (mut min_zoom, mut max_zoom) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = option(arg) else {
            paths.push(PathBuf::from(arg));
            continue;
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--output" | "-o" => output = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--changed-tiles" => changed_tiles = Some(PathBuf::from(value(&mut args, &flag)?)),
            "--min-zoom" => min_zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--max-zoom" => max_zoom = Some(number(value(&mut args, &flag)?, &flag)?),
            "--bounds" => bounds = Some(parse_bounds(&mut args, &flag)?),
            "--threads" => {
                let count: usize = number(value(&mut args, &flag)?, &flag)?;
                if count == 0 {
                    return Err("--threads must be at least 1".into());
                }
                threads = Some(count);
            }
            "--json" => json = true,
            "--changes" => {
                return Err("update takes change files as arguments, not --changes".into());
            }
            _ if changes.parse(&flag, &mut args)? => {}
            _ => return Err(format!("unknown update option '{flag}'")),
        }
    }
    let mut paths = paths.into_iter();
    let input = paths.next().ok_or("update needs an input PBF")?;
    changes.files.extend(paths);
    if changes.is_empty() {
        return Err("update needs change files or --replication".into());
    }
    changes.check("update")?;
    if bounds.is_some() && changes.no_clip {
        return Err("--bounds and --no-clip cannot be combined".into());
    }
    let output = output.ok_or("update needs --output <NEW.pbf>")?;
    if changed_tiles.is_none() && (min_zoom.is_some() || max_zoom.is_some()) {
        return Err("--min-zoom and --max-zoom choose the zooms of --changed-tiles".into());
    }
    let changed_tiles = match changed_tiles {
        Some(path) => Some(ChangedTilesRequest {
            output: path,
            zooms: ZoomRange::new(
                min_zoom.unwrap_or(0),
                max_zoom.unwrap_or(ZoomRange::DEFAULT_MAX_ZOOM),
            )
            .map_err(String::from)?,
        }),
        None => None,
    };
    Ok(Command::Update(Box::new(UpdateArgs {
        input,
        output,
        changes,
        bounds,
        threads,
        json,
        changed_tiles,
    })))
}

pub(super) fn update(args: UpdateArgs) -> Result<(), String> {
    let threads = args
        .threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let clip = match args.bounds {
        Some(bounds) => ClipTo::Bounds(bounds),
        None => ClipTo::HeaderBounds { fallback: None },
    };
    let mut request = args
        .changes
        .request(&args.input, &args.output, clip, threads);
    request.changed_tiles = args.changed_tiles;
    let mut status = Status::new();
    let report = run_update(&request, &mut status)?;
    if args.json {
        print_json(&report)?;
    }
    Ok(())
}

/// Runs an update, reporting its progress on stderr.
pub(super) fn run_update(
    request: &UpdateRequest,
    status: &mut Status,
) -> Result<UpdateReport, String> {
    status.line(&format!(
        "Updating {} into {}",
        request.input.display(),
        request.output.display()
    ));
    let report = update_extract(
        request,
        |event| match event {
            UpdateEvent::Scanned { objects, sorted } => status.line(&format!(
                "Read {objects} objects{}",
                if sorted {
                    ""
                } else {
                    " (not sorted by type and id: new objects go last)"
                }
            )),
            UpdateEvent::Replication {
                url,
                latest,
                first,
                last,
            } => status.line(&if first > last {
                format!("{url} is at {latest}: nothing newer than the input")
            } else {
                format!("{url} is at {latest}: applying diffs {first} to {last}")
            }),
            UpdateEvent::Read {
                name,
                index,
                total,
                report,
            } => status.update(&format!(
                "[{}/{total}] {name}: kept {} of {} changes",
                index + 1,
                report.kept,
                report.objects
            )),
            UpdateEvent::Applying { changes } => {
                status.line(&format!("Applying {changes} changes"))
            }
        },
        || false,
    )
    .map_err(String::from)?;
    status.line(&format!(
        "Wrote {} in {:.1} s: {} objects created, {} modified, {} deleted; {} blocks \
         rewritten, {} added, {} copied{}",
        report.output.display(),
        report.seconds,
        report.created,
        report.modified,
        report.deleted,
        report.blobs_rewritten,
        report.blobs_added,
        report.blobs_copied,
        report
            .diffs
            .map(|[first, last]| format!("; now at diff {last} (from {first})"))
            .unwrap_or_default()
    ));
    if let Some(tiles) = &report.changed_tiles {
        status.line(&format!(
            "Wrote {}: {} tiles the changes reach, from {} boxes{}",
            tiles.output.display(),
            tiles.tiles,
            tiles.boxes,
            if tiles.nodes_missing > 0 {
                format!(
                    "; {} nodes neither file places were left out",
                    tiles.nodes_missing
                )
            } else {
                String::new()
            }
        ));
    }
    Ok(report)
}
