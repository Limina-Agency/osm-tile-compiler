//! Shard mode: a large extract is split into pieces by place, and the compile
//! reads them one after the other into the one tile sort, so that the memory
//! of the read stage follows a piece's size rather than the extract's.
//!
//! osm-pbf-ingest's splitter writes the shards into the compile's scratch
//! directory. Each holds its box's nodes, every way with a node there and
//! every multipolygon and boundary with such a way, complete. An object that
//! several shards hold is rendered from one of them, and its place in the
//! sort comes from its OSM ID, so the archive is the same, byte for byte, as
//! an ordinary compile's.

use crate::control::{CompileStage, Control};
use crate::split_extract::{self, Cut, NOT_SORTED, PartBox, RELATIONS, ROUTE_ORDER, RouteOrder};
use osm_pbf_ingest::blob_index::PbfBlobIndex;
use osm_pbf_ingest::changes::{MAX_SHARDS, SplitCompression};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

/// How many shards a compile reads its extract in: see
/// [`BasemapRequest::shards`](crate::BasemapRequest::shards). As text and in
/// JSON, `auto` or a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ShardsJson", into = "ShardsJson")]
#[non_exhaustive]
pub enum Shards {
    /// As many as it takes for each to fit in the compile's memory, as
    /// [`ResourcePlan`](crate::ResourcePlan) works out. An extract that fits
    /// whole is not split.
    Auto,
    /// This many, [`Shards::MIN`] to [`Shards::MAX`].
    Count(usize),
}

impl Shards {
    pub const MIN: usize = 2;
    pub const MAX: usize = MAX_SHARDS;

    pub(crate) fn check(self) -> Result<(), String> {
        match self {
            Self::Count(count) if !(Self::MIN..=Self::MAX).contains(&count) => Err(format!(
                "the shards must be auto or {} to {}, got {count}",
                Self::MIN,
                Self::MAX
            )),
            _ => Ok(()),
        }
    }
}

impl FromStr for Shards {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let shards = match text.parse() {
            Ok(count) => Self::Count(count),
            Err(_) if text == "auto" => Self::Auto,
            Err(_) => {
                return Err(format!(
                    "the shards must be auto or {} to {}, got '{text}'",
                    Self::MIN,
                    Self::MAX
                ));
            }
        };
        shards.check().map(|()| shards)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ShardsJson {
    Count(usize),
    Name(String),
}

impl TryFrom<ShardsJson> for Shards {
    type Error = String;

    fn try_from(json: ShardsJson) -> Result<Self, String> {
        match json {
            ShardsJson::Count(count) => Self::Count(count).check().map(|()| Self::Count(count)),
            ShardsJson::Name(name) => name.parse(),
        }
    }
}

impl From<Shards> for ShardsJson {
    fn from(shards: Shards) -> Self {
        match shards {
            Shards::Auto => Self::Name("auto".into()),
            Shards::Count(count) => Self::Count(count),
        }
    }
}

/// The shards a compile read, in its result.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ShardsReport {
    pub count: usize,
    /// The time splitting took, which the compile's `total_seconds` include.
    pub split_seconds: f64,
}

/// The shards of one compile, in a directory of its scratch directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ShardSet {
    /// Left out of a checkpoint, which knows its directory.
    #[serde(skip)]
    directory: PathBuf,
    parts: Vec<split_extract::Part>,
    split_seconds: f64,
    /// Whether the files stay until every shard is read, for a later attempt
    /// to read again, rather than each going once it is read.
    #[serde(skip)]
    pub keep: bool,
}

/// The shards' directory in the scratch directory.
const DIRECTORY: &str = "shards";
/// The splitter's passes, each reported as it starts, and the relations'
/// order after them.
const PASSES: u64 = 7;

pub(crate) fn directory(scratch: &Path) -> PathBuf {
    scratch.join(DIRECTORY)
}

impl ShardSet {
    /// Splits `input` into `count` shards in `scratch`, in the
    /// `SplitExtract` stage. A cancel takes effect when the splitter is done.
    pub(crate) fn split(
        input: &Path,
        count: usize,
        scratch: &Path,
        control: &Control,
    ) -> Result<Self, String> {
        let start = Instant::now();
        let message = format!("Splitting the extract into {count} shards");
        control.stage(CompileStage::SplitExtract, &message)?;
        control.set_total(PASSES);
        let _stage = crate::stage_profile::Stage::start("split_extract");
        let directory = directory(scratch);
        // Shards an interrupted attempt left unfinished.
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory)
            .map_err(|e| format!("Failed to create {}: {e}", directory.display()))?;
        let index = PbfBlobIndex::scan(input)
            .map_err(|e| format!("Failed to inspect {}: {e}", input.display()))?;
        let mut passes = 0;
        let Cut { parts, .. } = split_extract::cut(
            input,
            &index,
            &directory,
            count,
            // They are read once, from the disk they are written to.
            SplitCompression::Zlib(1),
            &|| control.check(),
            &mut |pass| {
                control.message(format!("{message} ({pass})"));
                control.set_done(passes);
                passes += 1;
            },
        )
        .map_err(|error| match error {
            error if error == NOT_SORTED => format!("{} is {error}", input.display()),
            error => error,
        })?;
        let relations = directory.join(RELATIONS);
        std::fs::remove_file(&relations).map_err(|e| format!("{}: {e}", relations.display()))?;
        Ok(Self {
            directory,
            parts,
            split_seconds: start.elapsed().as_secs_f64(),
            keep: false,
        })
    }

    /// The set an earlier attempt recorded, if its files are all in `scratch`.
    pub(crate) fn recorded(mut self, scratch: &Path) -> Option<Self> {
        self.directory = directory(scratch);
        let complete = self.directory.join(ROUTE_ORDER).is_file()
            && (self.parts.iter()).all(|part| {
                std::fs::metadata(self.directory.join(&part.file))
                    .is_ok_and(|metadata| metadata.len() == part.bytes)
            });
        complete.then_some(self)
    }

    /// Forces the files to disk, before a checkpoint names them.
    pub(crate) fn sync(&self) -> Result<(), String> {
        crate::resume::sync_file(&self.directory.join(ROUTE_ORDER))?;
        (self.parts.iter())
            .try_for_each(|part| crate::resume::sync_file(&self.directory.join(&part.file)))
    }

    /// Each shard's file, size and box, in the order they are read.
    pub(crate) fn files(&self) -> Vec<(PathBuf, u64, PartBox)> {
        (self.parts.iter())
            .map(|part| (self.directory.join(&part.file), part.bytes, part.area))
            .collect()
    }

    /// The shards' bytes together.
    pub(crate) fn bytes(&self) -> u64 {
        self.parts.iter().map(|part| part.bytes).sum()
    }

    pub(crate) fn route_order(&self) -> Result<Arc<RouteOrder>, String> {
        RouteOrder::read(&self.directory.join(ROUTE_ORDER)).map(Arc::new)
    }

    pub(crate) fn report(&self) -> ShardsReport {
        ShardsReport {
            count: self.parts.len(),
            split_seconds: self.split_seconds,
        }
    }

    /// Removes what is left of the shards once all are read.
    pub(crate) fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_are_auto_or_a_count_as_text_and_json() {
        for (text, json, shards) in [
            ("auto", r#""auto""#, Shards::Auto),
            ("2", "2", Shards::Count(2)),
            ("64", "64", Shards::Count(64)),
        ] {
            assert_eq!(text.parse::<Shards>().unwrap(), shards);
            assert_eq!(serde_json::from_str::<Shards>(json).unwrap(), shards);
            assert_eq!(serde_json::to_string(&shards).unwrap(), json);
        }
        for text in ["1", "65", "0", "-2", "many", ""] {
            let error = text.parse::<Shards>().unwrap_err();
            assert!(error.contains("auto or 2 to 64"), "{error}");
        }
        assert!(serde_json::from_str::<Shards>("1").is_err());
    }
}
