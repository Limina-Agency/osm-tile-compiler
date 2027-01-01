//! A split extract: a large `.osm.pbf` cut once into parts by place, so that
//! a small area compiles from the parts it touches instead of the whole file.
//! `pbf-split` ([`crate::run_pbf_split`]) writes one, and a compile takes its
//! directory as the input PBF.
//!
//! The directory holds:
//!
//! - `shard-NN.osm.pbf`, the parts, as osm-pbf-ingest's splitter writes them:
//!   a part's box, the ways with a node in it and the multipolygons and
//!   boundaries with a member way in it, each complete, and every relation
//!   with a member among them;
//! - `wide.osm.pbf`, the ways and area relations that reach over a part
//!   without a node in it, such as a lake shore around it or a ferry line
//!   across it, which that part's file therefore lacks;
//! - `route-order.bin`, for ways in several relations, where in the whole
//!   extract's membership list Planetiler's search starts: the order of a
//!   road's routes depends on it (see `omt::ingest`);
//! - `split.json`, the manifest, written last.
//!
//! The parts' boxes cover the world without overlapping. An area's compile
//! reads the parts whose box touches the area and then `wide.osm.pbf`, and
//! gives the tiles an area-only compile of the whole extract gives: an object
//! whose bounding box touches the area touches the box of a part that is
//! read, and either that part holds it or the wide file does.

use crate::CompileBounds;
use crate::omt::input_area::InputArea;
use crate::omt::{global_membership_keys, route_order};
use osm_pbf_ingest::blob_index::PbfBlobIndex;
use osm_pbf_ingest::changes::{
    BaseIndex, SplitCompression, SplitLayout, SplitOptions, SplitReport, split_pbf,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) const MANIFEST: &str = "split.json";
pub(crate) const WIDE: &str = "wide.osm.pbf";
pub(crate) const ROUTE_ORDER: &str = "route-order.bin";
/// Every relation of the extract, as the splitter writes them; only splitting
/// needs it.
pub(crate) const RELATIONS: &str = "relations.osm.pbf";

/// Every how many node blocks the splitter samples to balance the parts.
const STRIDE: usize = 8;

/// What [`cut`] says of an extract it can't cut.
pub(crate) const NOT_SORTED: &str =
    "not sorted by type then id, which splitting needs; `osmium sort` sorts it";

/// Raised when the files change meaning, or when the relations and ways the
/// read stage uses change: the wide file and the route order hold only those.
const VERSION: u32 = 1;

/// A part's box: west, south, east, north, in 1e-7 degrees as nodes have
/// them, so that a node on an edge is in the part the splitter put it in. A
/// node on the west or south edge is in the box, one on the east or north
/// edge in the next part.
pub(crate) type PartBox = [i32; 4];

/// The splitter's box of a part it had no nodes left for.
pub(crate) const WORLD: PartBox = [-1_800_000_000, -900_000_000, 1_800_000_000, 900_000_000];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Manifest {
    pub version: u32,
    /// The file name and size of the extract that was split.
    pub source: String,
    pub source_bytes: u64,
    /// The box the extract's header declares.
    pub bounds: Option<[f64; 4]>,
    pub parts: Vec<Part>,
    pub wide_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Part {
    pub file: String,
    pub bytes: u64,
    #[serde(rename = "box")]
    pub area: PartBox,
}

impl Manifest {
    pub(crate) fn new(
        source: String,
        source_bytes: u64,
        bounds: Option<[f64; 4]>,
        parts: Vec<Part>,
        wide_bytes: u64,
    ) -> Self {
        Self {
            version: VERSION,
            source,
            source_bytes,
            bounds,
            parts,
            wide_bytes,
        }
    }
}

/// A split extract's directory.
#[derive(Debug, Clone)]
pub(crate) struct SplitExtract {
    directory: PathBuf,
    manifest: Manifest,
}

impl SplitExtract {
    /// The split extract at `input`, or `None` when `input` is not a
    /// directory.
    pub(crate) fn open(input: &Path) -> Result<Option<Self>, String> {
        if !input.is_dir() {
            return Ok(None);
        }
        let path = input.join(MANIFEST);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "{} is a directory but not a split extract (pbf-split writes those): {}: {e}",
                input.display(),
                path.display()
            )
        })?;
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let unreadable = |e: serde_json::Error| format!("Failed to read {}: {e}", path.display());
        let Versioned { version } = serde_json::from_str(&text).map_err(unreadable)?;
        if version != VERSION {
            return Err(format!(
                "{} was split by another version of the compiler (format {version}, this one \
                 reads {VERSION}); split the extract again",
                input.display()
            ));
        }
        let manifest = serde_json::from_str(&text).map_err(unreadable)?;
        Ok(Some(Self {
            directory: input.to_path_buf(),
            manifest,
        }))
    }

    /// The box the split file's header declared.
    pub(crate) fn bounds(&self) -> Result<CompileBounds, String> {
        let [west, south, east, north] = self.manifest.bounds.ok_or_else(|| {
            format!(
                "{} had no bounding box in its header; the compile needs one",
                self.manifest.source
            )
        })?;
        Ok(CompileBounds::new(north, south, east, west).normalized())
    }

    /// The parts an area reads, in order.
    pub(crate) fn parts(&self, area: &InputArea) -> Vec<(PathBuf, PartBox)> {
        self.manifest
            .parts
            .iter()
            .filter(|part| area.touches_box(degrees(part.area)))
            .map(|part| (self.directory.join(&part.file), part.area))
            .collect()
    }

    /// Bytes an area's compile reads, the wide file included; all of them
    /// when the area is not known.
    pub(crate) fn bytes(&self, area: Option<&InputArea>) -> u64 {
        self.manifest.wide_bytes
            + self
                .manifest
                .parts
                .iter()
                .filter(|part| area.is_none_or(|area| area.touches_box(degrees(part.area))))
                .map(|part| part.bytes)
                .sum::<u64>()
    }

    pub(crate) fn wide(&self) -> PathBuf {
        self.directory.join(WIDE)
    }

    pub(crate) fn route_order(&self) -> Result<RouteOrder, String> {
        RouteOrder::read(&self.directory.join(ROUTE_ORDER))
    }
}

/// The file that identifies `input`: a split extract's manifest, whose
/// directory doesn't change when its files do, or `input` itself.
pub(crate) fn identity(input: &Path) -> PathBuf {
    if input.is_dir() {
        input.join(MANIFEST)
    } else {
        input.to_path_buf()
    }
}

/// What cutting an extract gave: the splitter's report, and the parts in
/// `directory` in its order.
pub(crate) struct Cut {
    pub report: SplitReport,
    pub parts: Vec<Part>,
}

/// Cuts the extract `input`, whose blobs `index` lists, into at most `count`
/// parts of about as many nodes each in `directory`. Writes the route order
/// beside them, and leaves every relation in `relations.osm.pbf`.
pub(crate) fn cut(
    input: &Path,
    index: &PbfBlobIndex,
    directory: &Path,
    count: usize,
    compression: SplitCompression,
    check: &dyn Fn() -> Result<(), String>,
    progress: &mut dyn FnMut(&str),
) -> Result<Cut, String> {
    // Some extracts are sorted without saying so: those are read to see.
    if !index.header().sorted_type_then_id() {
        progress("checking that it is sorted");
        if !BaseIndex::scan(input, false)?.is_sorted() {
            return Err(NOT_SORTED.into());
        }
        check()?;
    }
    let options = SplitOptions {
        layout: SplitLayout::Balanced {
            shards: count,
            stride: STRIDE,
        },
        compression,
        relations_file: true,
        dry_run: false,
    };
    let report = split_pbf(input, directory, &options, |pass| progress(pass))?;
    check()?;
    let mut parts = Vec::with_capacity(count);
    for ((path, area), shard) in report.paths.iter().zip(&report.boxes).zip(&report.shards) {
        let area: PartBox = area.map(|edge| (edge * 1e7).round() as i32);
        // A tiny extract can have fewer places to cut at than parts.
        if count > 1 && area == WORLD && shard.nodes_own == 0 {
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            continue;
        }
        parts.push(Part {
            file: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{} is not a file", path.display()))?,
            bytes: std::fs::metadata(path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .len(),
            area,
        });
    }
    // Every relation, as the membership order needs.
    progress("relations: order");
    let scratch = directory.join("scratch");
    std::fs::create_dir_all(&scratch)
        .map_err(|e| format!("Failed to create {}: {e}", scratch.display()))?;
    let keys = global_membership_keys(&directory.join(RELATIONS), &scratch)?;
    std::fs::remove_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    route_order(&keys).write(&directory.join(ROUTE_ORDER))?;
    check()?;
    Ok(Cut { report, parts })
}

/// For each way in several relations, where among its memberships the search
/// for it lands in the whole extract's list. The ways whose search lands on
/// their first are left out.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RouteOrder {
    /// By way ID.
    hits: Vec<(i64, u32)>,
}

impl RouteOrder {
    /// `hits` in any order.
    pub(crate) fn new(mut hits: Vec<(i64, u32)>) -> Self {
        hits.retain(|(_, hit)| *hit > 0);
        hits.sort_unstable();
        Self { hits }
    }

    /// The position the search lands on, from the way's first membership.
    pub(crate) fn hit(&self, way: i64) -> usize {
        self.hits
            .binary_search_by_key(&way, |(way, _)| *way)
            .map_or(0, |at| self.hits[at].1 as usize)
    }

    pub(crate) fn write(&self, path: &Path) -> Result<(), String> {
        let bytes: Vec<u8> = self
            .hits
            .iter()
            .flat_map(|(way, hit)| {
                let mut entry = [0; 12];
                entry[..8].copy_from_slice(&way.to_le_bytes());
                entry[8..].copy_from_slice(&hit.to_le_bytes());
                entry
            })
            .collect();
        std::fs::write(path, bytes).map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }

    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let (entries, rest) = bytes.as_chunks::<12>();
        if !rest.is_empty() {
            return Err(format!("{} is cut short", path.display()));
        }
        let hits = entries
            .iter()
            .map(|entry| {
                let (way, hit) = entry.split_at(8);
                (
                    i64::from_le_bytes(way.try_into().expect("8 bytes")),
                    u32::from_le_bytes(hit.try_into().expect("4 bytes")),
                )
            })
            .collect();
        Ok(Self { hits })
    }
}

/// Whether a node's location, in degrees, is in a part. The outermost boxes
/// hold the world's own east and north edge too, so every node is in one part.
pub(crate) fn box_holds(
    &[west, south, east, north]: &PartBox,
    latitude: f64,
    longitude: f64,
) -> bool {
    let decimicro = |degrees: f64| (degrees * 1e7).round() as i32;
    let (latitude, longitude) = (decimicro(latitude), decimicro(longitude));
    longitude >= west
        && (longitude < east || east == WORLD[2])
        && latitude >= south
        && (latitude < north || north == WORLD[3])
}

/// A box in degrees.
pub(crate) fn degrees(area: PartBox) -> [f64; 4] {
    area.map(|edge| f64::from(edge) / 1e7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_order_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(ROUTE_ORDER);
        let order = RouteOrder::new(vec![(900, 2), (-3, 1), (17, 0), (i64::MAX, 7)]);
        order.write(&path).unwrap();
        let read = RouteOrder::read(&path).unwrap();
        assert_eq!(read, order);
        assert_eq!(
            [-3, 17, 18, 900, i64::MAX].map(|way| read.hit(way)),
            [1, 0, 0, 2, 7]
        );
        std::fs::write(&path, [0; 13]).unwrap();
        assert!(RouteOrder::read(&path).unwrap_err().contains("cut short"));
    }

    #[test]
    fn every_node_is_in_one_part() {
        // Edges whose degrees round differently as v * 1e-7 and v / 1e7.
        let (x, y) = (200_000_003, 502_000_000);
        let boxes: [PartBox; 4] = [
            [WORLD[0], WORLD[1], x, y],
            [x, WORLD[1], WORLD[2], y],
            [WORLD[0], y, x, WORLD[3]],
            [x, y, WORLD[2], WORLD[3]],
        ];
        for longitude in [WORLD[0], x - 1, x, x + 1, WORLD[2]] {
            for latitude in [WORLD[1], y - 1, y, y + 1, WORLD[3]] {
                let node = (f64::from(latitude) / 1e7, f64::from(longitude) / 1e7);
                let parts: Vec<usize> = (0..4)
                    .filter(|&part| box_holds(&boxes[part], node.0, node.1))
                    .collect();
                let expected = usize::from(longitude >= x) + 2 * usize::from(latitude >= y);
                assert_eq!(parts, [expected], "{node:?}");
            }
        }
    }

    #[test]
    fn a_directory_without_a_manifest_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let error = SplitExtract::open(directory.path()).unwrap_err();
        assert!(error.contains("not a split extract"), "{error}");
        std::fs::write(directory.path().join(MANIFEST), r#"{"version": 99}"#).unwrap();
        let error = SplitExtract::open(directory.path()).unwrap_err();
        assert!(error.contains("split the extract again"), "{error}");
        assert!(
            SplitExtract::open(&directory.path().join("a.osm.pbf"))
                .unwrap()
                .is_none()
        );
    }
}
