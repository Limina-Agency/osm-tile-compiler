//! Data layers added to an archive that is already compiled, as Tippecanoe's
//! `tile-join` adds layers, without the OSM extract or a new compile
//! ([`run_append_layers`], the CLI's `append-layers`). A team in the field
//! that only has the `.pmtiles` can put its own data into it.
//!
//! The data layers are read and tiled exactly as `data-tiles` and
//! `compile --data` tile them (the same readers, attribute selection,
//! simplification, small-feature dropping and 4 pixel buffer: the code in
//! `data_tiles`). Every tile the new features reach is decompressed, the new
//! layers are added after the layers it has, and it is compressed again;
//! the layers it had keep their bytes. A tile the new features reach but the
//! archive lacks is created, and every other tile is copied byte for byte.
//! A layer the archive already has takes the new features only when its
//! entry says `merge`: that layer is then decoded and written again with
//! the new features after its own.
//!
//! The archive may be PMTiles or MBTiles, of MVT or MLT tiles, gzipped or
//! (PMTiles) not; the output is PMTiles or MBTiles by its extension and
//! keeps the tiles' encoding.

use crate::archive::ArchiveReader;
use crate::data_tiles::{
    Item, LayerInfo, Piece, ReadData, by_tile, extent_bounds, gzip, gzip_level, read_data_layers,
    tile_zoom, write_features,
};
use crate::output::{ArchiveSpec, ArchiveTarget, OutputFormat, PartialArchive, TileWriter};
use crate::tile_geometry::TILE_EXTENT;
use crate::{
    ArchiveCenter, CompileBounds, CompileError, DataLayer, DataLayerReport, TileCompression,
    TileFormat, ZoomRange,
};
use fast_mvt::{MvtLayerBuilder, MvtLazyLayer, MvtLazyReader};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const STAGE_READ_ARCHIVE: &str = "read_archive";
const STAGE_WRITE: &str = "write_tiles";
/// Tiles held before the changed ones among them are encoded, in parallel,
/// and all are written.
const BATCH_TILES: usize = 4096;
/// Changed tiles held before they are encoded and written.
const BATCH_CHANGES: usize = 512;

/// One layer to add: a data layer as `compile_data_layers` takes it, and
/// whether its features may go into a layer of the same name that the
/// archive already has.
///
/// In JSON it is a data layer's object with an optional `"merge": true`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct AppendDataLayer {
    #[serde(flatten)]
    pub layer: DataLayer,
    /// Append the features to the archive's layer of the same name, if it
    /// has one. Without it, a name the archive already has is an error.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub merge: bool,
}

impl AppendDataLayer {
    /// `layer`, refused if the archive already has a layer of its name.
    pub fn new(layer: DataLayer) -> Self {
        Self {
            layer,
            merge: false,
        }
    }

    /// `layer`, whose features go into the archive's layer of its name.
    pub fn merging(layer: DataLayer) -> Self {
        Self { layer, merge: true }
    }
}

impl<'de> Deserialize<'de> for AppendDataLayer {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut object = Map::<String, Value>::deserialize(deserializer)?;
        let merge = match object.remove("merge") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(merge)) => merge,
            Some(other) => {
                return Err(D::Error::custom(format!(
                    "merge must be true or false, got {other}"
                )));
            }
        };
        let layer = serde_json::from_value(Value::Object(object)).map_err(D::Error::custom)?;
        Ok(Self { layer, merge })
    }
}

/// What [`run_append_layers`] adds to which archive, and where it writes the
/// result.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct AppendLayersRequest {
    /// The archive to add to, PMTiles or MBTiles (by its extension) of MVT
    /// or MLT tiles. It is only read.
    pub archive: PathBuf,
    /// The layers to add, at least one. Several may share a layer name;
    /// their features then go into one tile layer, in the order given.
    #[serde(alias = "dataLayers")]
    pub data: Vec<AppendDataLayer>,
    /// The new archive: MBTiles when the extension is `.mbtiles`, else
    /// PMTiles. It must not exist yet, and must not be `archive`.
    pub output: PathBuf,
    /// The lowest zoom the layers are added at [default: the archive's].
    #[serde(default)]
    pub min_zoom: Option<u8>,
    /// The highest zoom the layers are added at [default: the archive's].
    #[serde(default)]
    pub max_zoom: Option<u8>,
}

impl AppendLayersRequest {
    /// `data` added to `archive`, written to `output`.
    pub fn new(
        archive: impl Into<PathBuf>,
        data: Vec<AppendDataLayer>,
        output: impl Into<PathBuf>,
    ) -> Self {
        Self {
            archive: archive.into(),
            data,
            output: output.into(),
            min_zoom: None,
            max_zoom: None,
        }
    }

    /// Checks what can be checked without opening the archive or reading
    /// the data.
    pub fn validate(&self) -> Result<(), CompileError> {
        let invalid = |message: String| Err(CompileError::InvalidRequest(message));
        if self.data.is_empty() {
            return invalid("give at least one data layer to append".into());
        }
        if !self.archive.is_file() {
            return invalid(format!("archive {} does not exist", self.archive.display()));
        }
        if same_file(&self.archive, &self.output) {
            return invalid(format!(
                "the output must be a new file, not the archive {} itself",
                self.archive.display()
            ));
        }
        if self.output.exists() {
            return invalid(format!(
                "refusing to replace existing archive {}",
                self.output.display()
            ));
        }
        if let (Some(min), Some(max)) = (self.min_zoom, self.max_zoom)
            && min > max
        {
            return invalid(format!("min zoom {min} is above max zoom {max}"));
        }
        Ok(())
    }
}

/// Whether `a` and `b` name the same file, comparing their directories as
/// the file system resolves them (`b` need not exist).
fn same_file(a: &Path, b: &Path) -> bool {
    let resolve = |path: &Path| -> Option<PathBuf> {
        if let Ok(path) = path.canonicalize() {
            return Some(path);
        }
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.canonicalize().ok()?,
            _ => std::env::current_dir().ok()?,
        };
        Some(parent.join(path.file_name()?))
    };
    match (resolve(a), resolve(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

/// What [`run_append_layers`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AppendLayersReport {
    pub archive: PathBuf,
    pub output: PathBuf,
    /// `pmtiles` or `mbtiles`.
    pub format: &'static str,
    pub tile_format: TileFormat,
    /// The zooms the layers were added at.
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// The bounds the new archive declares: the archive's, grown to hold
    /// the new features.
    pub bounds: CompileBounds,
    /// The tile layers the data went into, in the request's order.
    pub layers: Vec<String>,
    /// Those of them the archive already had, which took the new features.
    pub merged_layers: Vec<String>,
    /// Tiles in the new archive.
    pub tiles: u64,
    /// Tiles copied byte for byte.
    pub tiles_copied: u64,
    /// Tiles of the archive that took new features.
    pub tiles_changed: u64,
    /// Tiles the archive lacked that the new features created.
    pub tiles_created: u64,
    /// The new archive's size.
    pub bytes: u64,
    /// What each data layer read, in the request's order.
    pub data_layers: Vec<DataLayerReport>,
    /// Problems that did not stop the run, such as a layer with no features.
    pub warnings: Vec<String>,
    pub seconds: f64,
}

/// Visits a tile of the archive: its id, its stored bytes and whether they
/// are gzipped.
type VisitTile<'a> = dyn FnMut(u64, &Arc<Vec<u8>>, bool) -> Result<(), String> + 'a;

/// The archive being added to.
enum Source {
    PmTiles(Box<ArchiveReader>),
    MbTiles(rusqlite::Connection),
}

/// What the archive declares.
struct SourceInfo {
    tile_format: TileFormat,
    /// Whether its tiles are gzipped (for MBTiles, each tile is looked at).
    gzip: bool,
    /// Whether PMTiles declares its tiles uncompressed.
    uncompressed: bool,
    min_zoom: u8,
    max_zoom: u8,
    bounds: CompileBounds,
    center: ArchiveCenter,
    metadata: Map<String, Value>,
    /// Tiles addressed, for progress; 0 when unknown.
    tiles: u64,
}

impl Source {
    fn open(path: &Path) -> Result<(Self, SourceInfo), CompileError> {
        let invalid = |message: String| CompileError::InvalidRequest(message);
        if OutputFormat::from_path(path) == OutputFormat::MbTiles {
            return Self::open_mbtiles(path);
        }
        let mut reader = ArchiveReader::open(path).map_err(|e| {
            invalid(format!(
                "{} is not a readable PMTiles archive: {e}",
                path.display()
            ))
        })?;
        let header = reader.header.clone();
        let tile_format = match header.tile_type {
            1 => TileFormat::Mvt,
            6 => TileFormat::Mlt,
            other => {
                return Err(invalid(format!(
                    "{} holds {} tiles; only vector tiles (MVT or MLT) take data layers",
                    path.display(),
                    crate::archive::tile_type_name(other)
                )));
            }
        };
        let (gzip, uncompressed) = match header.tile_compression {
            1 => (false, true),
            2 => (true, false),
            other => {
                return Err(invalid(format!(
                    "{} has {} tiles; only gzipped or uncompressed tiles are read",
                    path.display(),
                    crate::archive::compression_name(other)
                )));
            }
        };
        let metadata = reader
            .metadata()
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let metadata = match serde_json::from_str::<Value>(&metadata) {
            Ok(Value::Object(object)) => object,
            _ => Map::new(),
        };
        let [west, south, east, north] = header.bounds;
        let info = SourceInfo {
            tile_format,
            gzip,
            uncompressed,
            min_zoom: header.min_zoom,
            max_zoom: header.max_zoom,
            bounds: CompileBounds::new(north, south, east, west),
            center: ArchiveCenter::new(header.center[0], header.center[1], header.center_zoom),
            metadata,
            tiles: header.addressed_tiles,
        };
        Ok((Self::PmTiles(Box::new(reader)), info))
    }

    fn open_mbtiles(path: &Path) -> Result<(Self, SourceInfo), CompileError> {
        let fail = |e: rusqlite::Error| {
            CompileError::InvalidRequest(format!(
                "{} is not a readable MBTiles: {e}",
                path.display()
            ))
        };
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(fail)?;
        let mut rows = Vec::new();
        {
            let mut statement = db
                .prepare("SELECT name, value FROM metadata")
                .map_err(fail)?;
            let mut query = statement.query([]).map_err(fail)?;
            while let Some(row) = query.next().map_err(fail)? {
                if let (Ok(name), Ok(value)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    rows.push((name, value));
                }
            }
        }
        let row = |name: &str| {
            rows.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let tile_format = match row("format").unwrap_or("pbf") {
            "pbf" | "mvt" => TileFormat::Mvt,
            "mlt" => TileFormat::Mlt,
            other => {
                return Err(CompileError::InvalidRequest(format!(
                    "{} holds {other} tiles; only vector tiles (MVT or MLT) take data layers",
                    path.display()
                )));
            }
        };
        let numbers = |text: &str| {
            text.split(',')
                .map(|v| v.trim().parse::<f64>().ok())
                .collect::<Option<Vec<_>>>()
        };
        let (mut min_zoom, mut max_zoom): (u8, u8) = db
            .query_row(
                "SELECT min(zoom_level), max(zoom_level) FROM tiles",
                [],
                |r| Ok((r.get::<_, Option<u8>>(0)?, r.get::<_, Option<u8>>(1)?)),
            )
            .map(|(lo, hi)| (lo.unwrap_or(0), hi.unwrap_or(0)))
            .map_err(fail)?;
        if let Some(zoom) = row("minzoom").and_then(|v| v.trim().parse().ok()) {
            min_zoom = zoom;
        }
        if let Some(zoom) = row("maxzoom").and_then(|v| v.trim().parse().ok()) {
            max_zoom = zoom;
        }
        let bounds = match row("bounds").and_then(numbers).as_deref() {
            Some(&[west, south, east, north]) => CompileBounds::new(north, south, east, west),
            _ => CompileBounds::new(85.051_128_779_806_59, -85.051_128_779_806_59, 180.0, -180.0),
        };
        let center = match row("center").and_then(numbers).as_deref() {
            Some(&[lon, lat, zoom]) => ArchiveCenter::new(lon, lat, zoom as u8),
            Some(&[lon, lat]) => ArchiveCenter::new(lon, lat, min_zoom),
            _ => ArchiveCenter::new(
                bounds.center_longitude(),
                bounds.center_latitude(),
                min_zoom,
            ),
        };
        // The JSON row's keys, then every other row as text, as the
        // metadata object our MBTiles writer splits into rows.
        let mut metadata = match row("json").map(serde_json::from_str::<Value>) {
            Some(Ok(Value::Object(object))) => object,
            _ => Map::new(),
        };
        for (name, value) in &rows {
            match name.as_str() {
                "json" | "bounds" | "center" => {}
                "minzoom" | "maxzoom" => {
                    if let Ok(zoom) = value.trim().parse::<u8>() {
                        metadata.insert(name.clone(), zoom.into());
                    }
                }
                _ => {
                    metadata.insert(name.clone(), Value::String(value.clone()));
                }
            }
        }
        let tiles = db
            .query_row("SELECT count(*) FROM tiles", [], |r| r.get::<_, i64>(0))
            .map_err(fail)?;
        let info = SourceInfo {
            tile_format,
            gzip: true,
            uncompressed: false,
            min_zoom,
            max_zoom,
            bounds,
            center,
            metadata,
            tiles: tiles.max(0) as u64,
        };
        Ok((Self::MbTiles(db), info))
    }

    /// Calls `visit` with each tile, in ascending tile id order: its id, its
    /// stored bytes, and whether they are gzipped. Tiles that share bytes
    /// share the `Arc`.
    fn visit(&mut self, gzipped: bool, visit: &mut VisitTile<'_>) -> Result<(), String> {
        match self {
            Self::PmTiles(reader) => reader.visit_entries(|reader, entry| {
                let stored = Arc::new(reader.tile(&entry)?);
                for id in entry.tile_id..entry.tile_id + u64::from(entry.run_length) {
                    visit(id, &stored, gzipped)?;
                }
                Ok(())
            }),
            Self::MbTiles(db) => {
                let fail = |e: rusqlite::Error| format!("Failed to read the archive's tiles: {e}");
                let mut addresses = Vec::new();
                {
                    let mut statement = db
                        .prepare("SELECT zoom_level, tile_column, tile_row FROM tiles")
                        .map_err(fail)?;
                    let mut rows = statement.query([]).map_err(fail)?;
                    while let Some(row) = rows.next().map_err(fail)? {
                        let (z, x, row_number): (u8, u32, u32) = (
                            row.get(0).map_err(fail)?,
                            row.get(1).map_err(fail)?,
                            row.get(2).map_err(fail)?,
                        );
                        if z > 30 {
                            continue;
                        }
                        let Some(y) = ((1u32 << z) - 1).checked_sub(row_number) else {
                            continue;
                        };
                        let Ok(coord) = pmtiles::TileCoord::new(z, x, y) else {
                            continue;
                        };
                        addresses.push((pmtiles::TileId::from(coord).value(), z, x, row_number));
                    }
                }
                addresses.sort_unstable();
                addresses.dedup_by_key(|a| a.0);
                let mut statement = db
                    .prepare(
                        "SELECT tile_data FROM tiles \
                         WHERE zoom_level = ?1 AND tile_column = ?2 AND tile_row = ?3",
                    )
                    .map_err(fail)?;
                for (id, z, x, row) in addresses {
                    let stored: Vec<u8> = statement
                        .query_row(rusqlite::params![z, x, row], |r| r.get(0))
                        .map_err(fail)?;
                    let gzip = stored.starts_with(&[0x1f, 0x8b]);
                    visit(id, &Arc::new(stored), gzip)?;
                }
                Ok(())
            }
        }
    }
}

/// How tiles are handed to the output's writer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Store {
    /// PMTiles of gzipped tiles: the writer stores what it gets, gzipped.
    Gzip,
    /// PMTiles of uncompressed tiles: the writer unzips what it gets.
    Uncompressed,
    /// MBTiles: the writer stores what it gets, gzipped or not.
    Verbatim,
}

/// One tile of the output, in tile id order.
enum Slot {
    /// A tile the new features do not reach.
    Copy {
        id: u64,
        stored: Arc<Vec<u8>>,
        gzip: bool,
    },
    /// A tile they reach: the archive's (if it has one) and the index of its
    /// pieces in the zoom's tiles.
    Change {
        id: u64,
        existing: Option<(Arc<Vec<u8>>, bool)>,
        tile: usize,
    },
}

/// What becomes of a slot.
enum Written {
    /// Its stored bytes, unchanged.
    Stored,
    /// These bytes.
    Bytes(Vec<u8>),
    /// Nothing: a created tile whose new features vanished at the tile's
    /// resolution.
    Nothing,
}

/// What changed tiles are encoded with, shared by the threads that encode
/// them.
struct Encoder<'a> {
    items: &'a [Item],
    layers: &'a [LayerInfo],
    /// Per tile layer: whether it may merge into the archive's layer.
    merge: Vec<bool>,
    tile_format: TileFormat,
    store: Store,
    /// Whether created tiles are gzipped (MBTiles output).
    created_gzip: bool,
    /// The pieces of the zoom tiled last, sorted, and the runs of each tile.
    pieces: Vec<Piece>,
    tiles: Vec<(u64, std::ops::Range<usize>)>,
}

/// The state of a run while the archive's tiles stream through.
struct Run<'a> {
    encoder: Encoder<'a>,
    zoom: ZoomRange,
    /// The new features' bounds, which tiles are cut within.
    bounds: CompileBounds,
    cancelled: &'a dyn Fn() -> bool,
    writer: Box<dyn TileWriter + 'a>,
    /// The next zoom whose pieces are to be tiled.
    next_zoom: u8,
    /// The first of the encoder's tiles not yet passed.
    next_tile: usize,
    slots: Vec<Slot>,
    changes: usize,
    copied: u64,
    changed: u64,
    created: u64,
}

impl Run<'_> {
    /// Moves up to tile id `id`: every tile of new features below it is
    /// queued as created, tiling further zooms as they are reached.
    fn advance_to(&mut self, id: u64) -> Result<(), CompileError> {
        loop {
            while let Some(&(tile_id, _)) = self.encoder.tiles.get(self.next_tile) {
                if tile_id >= id {
                    return Ok(());
                }
                self.push(Slot::Change {
                    id: tile_id,
                    existing: None,
                    tile: self.next_tile,
                })?;
                self.next_tile += 1;
            }
            if self.next_zoom > self.zoom.max() || first_id(self.next_zoom) > id {
                return Ok(());
            }
            self.flush()?;
            let z = self.next_zoom;
            self.next_zoom += 1;
            let pieces = tile_zoom(
                self.encoder.items,
                z,
                z == self.zoom.max(),
                self.bounds,
                self.cancelled,
            )?;
            let mut at = 0;
            self.encoder.tiles = by_tile(&pieces)
                .into_iter()
                .map(|run| {
                    let range = at..at + run.len();
                    at = range.end;
                    (run[0].0, range)
                })
                .collect();
            self.encoder.pieces = pieces;
            self.next_tile = 0;
        }
    }

    /// One tile of the archive.
    fn source_tile(
        &mut self,
        id: u64,
        stored: &Arc<Vec<u8>>,
        gzip: bool,
    ) -> Result<(), CompileError> {
        self.advance_to(id)?;
        match self.encoder.tiles.get(self.next_tile) {
            Some(&(tile_id, _)) if tile_id == id => {
                self.push(Slot::Change {
                    id,
                    existing: Some((stored.clone(), gzip)),
                    tile: self.next_tile,
                })?;
                self.next_tile += 1;
            }
            _ => self.push(Slot::Copy {
                id,
                stored: stored.clone(),
                gzip,
            })?,
        }
        Ok(())
    }

    fn push(&mut self, slot: Slot) -> Result<(), CompileError> {
        if matches!(slot, Slot::Change { .. }) {
            self.changes += 1;
        }
        self.slots.push(slot);
        if self.slots.len() >= BATCH_TILES || self.changes >= BATCH_CHANGES {
            self.flush()?;
        }
        Ok(())
    }

    /// Encodes the queued changed tiles in parallel and writes every queued
    /// tile in order.
    fn flush(&mut self) -> Result<(), CompileError> {
        if self.slots.is_empty() {
            return Ok(());
        }
        if (self.cancelled)() {
            return Err(CompileError::Cancelled);
        }
        let slots = std::mem::take(&mut self.slots);
        self.changes = 0;
        let encoder = &self.encoder;
        let written = slots
            .par_iter()
            .map(|slot| encoder.encode(slot))
            .collect::<Result<Vec<_>, String>>()
            .map_err(CompileError::other)?;
        for (slot, written) in slots.iter().zip(written) {
            let (id, stored) = match slot {
                Slot::Copy { id, stored, .. } => (*id, Some(stored)),
                Slot::Change { id, existing, .. } => (*id, existing.as_ref().map(|(s, _)| s)),
            };
            let bytes: &[u8] = match &written {
                Written::Nothing => continue,
                Written::Stored => stored.expect("only stored tiles are kept").as_slice(),
                Written::Bytes(bytes) => bytes,
            };
            self.writer
                .write_tile(id, bytes)
                .map_err(CompileError::other)?;
            match slot {
                Slot::Copy { .. } => self.copied += 1,
                Slot::Change { existing: None, .. } => self.created += 1,
                Slot::Change { .. } if matches!(written, Written::Stored) => self.copied += 1,
                Slot::Change { .. } => self.changed += 1,
            }
        }
        Ok(())
    }
}

impl Encoder<'_> {
    /// What one slot writes.
    fn encode(&self, slot: &Slot) -> Result<Written, String> {
        match slot {
            Slot::Copy { stored, gzip, .. } => self.stored(stored, *gzip),
            Slot::Change { id, existing, tile } => {
                let raw = match existing {
                    Some((stored, true)) => Some(crate::archive::decompress_gzip(stored)?),
                    Some((stored, false)) => Some(stored.to_vec()),
                    None => None,
                };
                let pieces = &self.pieces[self.tiles[*tile].1.clone()];
                let appended = append_to_tile(
                    raw.as_deref(),
                    pieces,
                    self.items,
                    self.layers,
                    &self.merge,
                    self.tile_format,
                )
                .map_err(|e| {
                    let coord = pmtiles::TileCoord::from(
                        pmtiles::TileId::new(*id).expect("ids come from the archive or the tiler"),
                    );
                    format!("tile {}/{}/{}: {e}", coord.z(), coord.x(), coord.y())
                })?;
                match (appended, existing) {
                    (None, Some((stored, gzip))) => self.stored(stored, *gzip),
                    (None, None) => Ok(Written::Nothing),
                    (Some(raw), existing) => {
                        let gzip = existing.as_ref().map_or(self.created_gzip, |(_, g)| *g);
                        self.compressed(&raw, gzip).map(Written::Bytes)
                    }
                }
            }
        }
    }

    /// An archive's tile as the writer takes it.
    fn stored(&self, stored: &[u8], gzip: bool) -> Result<Written, String> {
        Ok(match (self.store, gzip) {
            (Store::Verbatim, _) | (Store::Gzip | Store::Uncompressed, true) => Written::Stored,
            (Store::Gzip, false) => Written::Bytes(gzip_tile(stored)?),
            (Store::Uncompressed, false) => Written::Bytes(gzip_level(stored, 0)?),
        })
    }

    /// A new tile as the writer takes it.
    fn compressed(&self, raw: &[u8], gzip: bool) -> Result<Vec<u8>, String> {
        match self.store {
            Store::Gzip => gzip_tile(raw),
            Store::Uncompressed => gzip_level(raw, 0),
            Store::Verbatim if gzip => gzip_tile(raw),
            Store::Verbatim => Ok(raw.to_vec()),
        }
    }
}

fn gzip_tile(raw: &[u8]) -> Result<Vec<u8>, String> {
    gzip(raw)
}

/// The first PMTiles tile id of zoom `z`.
fn first_id(z: u8) -> u64 {
    (0..z).map(|z| 1u64 << (2 * u32::from(z))).sum()
}

/// One layer of a tile as stored: an MVT `layers` field or an MLT frame,
/// whole, with its name when it is a layer.
struct Chunk<'a> {
    name: Option<String>,
    bytes: &'a [u8],
}

/// The top-level fields of an MVT tile, whole.
fn mvt_chunks(tile: &[u8]) -> Result<Vec<Chunk<'_>>, String> {
    let bad = || "not an MVT tile".to_string();
    let varint = |at: &mut usize| -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *tile.get(*at).ok_or_else(bad)?;
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err(bad())
    };
    let mut chunks = Vec::new();
    let mut at = 0;
    while at < tile.len() {
        let start = at;
        let key = varint(&mut at)?;
        match key & 7 {
            0 => {
                varint(&mut at)?;
            }
            1 => at += 8,
            5 => at += 4,
            2 => {
                let length = usize::try_from(varint(&mut at)?).map_err(|_| bad())?;
                at = at.checked_add(length).ok_or_else(bad)?;
            }
            _ => return Err(bad()),
        }
        if at > tile.len() {
            return Err(bad());
        }
        let bytes = &tile[start..at];
        let name = if key >> 3 == 3 {
            let reader = MvtLazyReader::new(bytes).map_err(|e| format!("not an MVT tile: {e}"))?;
            reader.layers().next().map(|layer| layer.name().to_owned())
        } else {
            None
        };
        chunks.push(Chunk { name, bytes });
    }
    Ok(chunks)
}

/// The frames of an MLT tile, whole.
fn mlt_chunks(tile: &[u8]) -> Result<Vec<Chunk<'_>>, String> {
    crate::mlt::decode::frames(tile)?
        .into_iter()
        .map(|(tag, bytes)| {
            let name = if tag == crate::mlt::decode::TAG_V1 {
                Some(crate::mlt::decode::layer_name(bytes)?)
            } else {
                None
            };
            Ok(Chunk { name, bytes })
        })
        .collect()
}

/// `tile` (uncompressed, `None` for a tile the archive lacks) with the
/// features of `pieces` added: the archive's layers as they are, a layer
/// that merges written again with the new features after its own, then the
/// new layers. `None` when no new feature is left at the tile's resolution.
fn append_to_tile(
    tile: Option<&[u8]>,
    pieces: &[Piece],
    items: &[Item],
    layers: &[LayerInfo],
    merge: &[bool],
    format: TileFormat,
) -> Result<Option<Vec<u8>>, String> {
    let failed = |e: fast_mvt::MvtError| format!("Failed to write an MVT tile: {e}");
    // The pieces of each tile layer, in layer order.
    let mut groups: Vec<(usize, &[Piece])> = Vec::new();
    let mut at = 0;
    while at < pieces.len() {
        let layer = items[pieces[at].1].layer;
        let end = at + pieces[at..].partition_point(|p| items[p.1].layer == layer);
        groups.push((layer, &pieces[at..end]));
        at = end;
    }
    let chunks = match (tile, format) {
        (None, _) => Vec::new(),
        (Some(tile), TileFormat::Mvt) => mvt_chunks(tile)?,
        (Some(tile), TileFormat::Mlt) => mlt_chunks(tile)?,
    };
    let encode = |mvt: Vec<u8>| -> Result<Vec<u8>, String> {
        match format {
            TileFormat::Mvt => Ok(mvt),
            TileFormat::Mlt => crate::mlt::from_mvt(&mvt),
        }
    };
    let mut out = Vec::with_capacity(tile.map_or(0, <[u8]>::len) + 1024);
    let mut done = vec![false; groups.len()];
    let mut added = 0;
    for chunk in &chunks {
        let found = chunk.name.as_deref().and_then(|name| {
            groups
                .iter()
                .position(|(layer, _)| layers[*layer].name == name)
        });
        let Some(group) = found else {
            out.extend_from_slice(chunk.bytes);
            continue;
        };
        let (layer, group_pieces) = groups[group];
        if !merge[layer] {
            return Err(format!(
                "the archive already has a layer {}; append to it with merge",
                layers[layer].name
            ));
        }
        // The layer's MVT message.
        let mvt;
        let message = match format {
            TileFormat::Mvt => chunk.bytes,
            TileFormat::Mlt => {
                mvt = crate::mlt::to_mvt(chunk.bytes)?;
                &mvt[..]
            }
        };
        let reader = MvtLazyReader::new(message).map_err(|e| format!("not an MVT tile: {e}"))?;
        let entry = reader.layers().next().ok_or("an empty layer")?;
        let existing = MvtLazyLayer::decode(entry.data()).map_err(failed)?;
        let extent = existing.extent();
        let mut builder = MvtLayerBuilder::new(layers[layer].name.as_str()).map_err(failed)?;
        if let Some(extent) = std::num::NonZeroU32::new(extent) {
            builder.extent(extent);
        }
        for feature in existing.features() {
            let feature = feature.map_err(failed)?;
            let geometry = feature.geometry().map_err(failed)?;
            let mut copy = builder.feature(&geometry).map_err(failed)?;
            copy.id(feature.id());
            for property in feature.properties() {
                let (key, value) = property.map_err(failed)?;
                copy.tag_ref(key, value).map_err(failed)?;
            }
            builder = copy.end();
        }
        let (builder, written) = write_features(builder, group_pieces, items, extent)?;
        done[group] = true;
        if written == 0 {
            out.extend_from_slice(chunk.bytes);
            continue;
        }
        added += written;
        out.extend(encode(builder.encode())?);
    }
    for (group, (layer, group_pieces)) in groups.iter().enumerate() {
        if done[group] {
            continue;
        }
        let builder = MvtLayerBuilder::new(layers[*layer].name.as_str()).map_err(failed)?;
        let (builder, written) = write_features(builder, group_pieces, items, TILE_EXTENT as u32)?;
        if written == 0 {
            continue;
        }
        added += written;
        out.extend(encode(builder.encode())?);
    }
    Ok((added > 0).then_some(out))
}

/// The ids of the layers the metadata lists.
fn metadata_layers(metadata: &Map<String, Value>) -> Vec<String> {
    metadata
        .get("vector_layers")
        .and_then(Value::as_array)
        .map(|layers| {
            layers
                .iter()
                .filter_map(|layer| layer["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The archive's metadata with the new layers: listed in `vector_layers`
/// (a merged layer's zooms and fields grown), in `data_layers`, their
/// credits in `attribution`, and `bounds` if it has them.
fn updated_metadata(
    mut metadata: Map<String, Value>,
    layers: &[LayerInfo],
    reports: &[DataLayerReport],
    data: &[AppendDataLayer],
    bounds: CompileBounds,
) -> Map<String, Value> {
    let vector_layers = metadata
        .entry("vector_layers")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !vector_layers.is_array() {
        *vector_layers = Value::Array(Vec::new());
    }
    let vector_layers = vector_layers.as_array_mut().expect("an array");
    for layer in layers {
        let fields = layer
            .fields
            .iter()
            .map(|(key, kind)| (key.clone(), Value::from(*kind)))
            .collect::<Map<_, _>>();
        match vector_layers
            .iter_mut()
            .find(|entry| entry["id"].as_str() == Some(layer.name.as_str()))
        {
            Some(entry) => {
                let zoom = |entry: &Value, key: &str| entry[key].as_u64().map(|z| z as u8);
                let min = zoom(entry, "minzoom").map_or(layer.min_zoom, |z| z.min(layer.min_zoom));
                let max = zoom(entry, "maxzoom").map_or(layer.max_zoom, |z| z.max(layer.max_zoom));
                if let Some(object) = entry.as_object_mut() {
                    object.insert("minzoom".into(), min.into());
                    object.insert("maxzoom".into(), max.into());
                    let known = object
                        .entry("fields")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(known) = known.as_object_mut() {
                        for (key, kind) in fields {
                            match known.get(&key) {
                                None => {
                                    known.insert(key, kind);
                                }
                                Some(old) if *old != kind => {
                                    known.insert(key, Value::from("String"));
                                }
                                Some(_) => {}
                            }
                        }
                    }
                }
            }
            None => vector_layers.push(serde_json::json!({
                "id": layer.name,
                "minzoom": layer.min_zoom,
                "maxzoom": layer.max_zoom,
                "fields": fields,
            })),
        }
    }
    let data_layers = metadata
        .entry("data_layers")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !data_layers.is_array() {
        *data_layers = Value::Array(Vec::new());
    }
    let data_layers = data_layers.as_array_mut().expect("an array");
    for report in reports {
        data_layers.push(serde_json::json!({
            "id": report.layer,
            "file": report.file,
            "format": report.format,
            "features": report.read.features,
        }));
    }
    let mut attribution = metadata
        .get("attribution")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    for credit in data
        .iter()
        .filter_map(|d| d.layer.attribution.as_deref())
        .filter(|credit| !credit.is_empty())
    {
        if !attribution.contains(credit) {
            if !attribution.is_empty() {
                attribution.push(' ');
            }
            attribution.push_str(credit);
        }
    }
    if !attribution.is_empty() {
        metadata.insert("attribution".into(), attribution.into());
    }
    let box_ = [bounds.west, bounds.south, bounds.east, bounds.north];
    match metadata.get("bounds") {
        Some(Value::Array(_)) => {
            metadata.insert("bounds".into(), serde_json::json!(box_));
        }
        Some(Value::String(_)) => {
            let text = box_.map(|v| v.to_string()).join(",");
            metadata.insert("bounds".into(), text.into());
        }
        _ => {}
    }
    metadata
}

/// Adds `request`'s data layers to its archive, writing a new archive. Progress
/// goes to `progress` as (stage, message, fraction): `read_archive` while
/// the archive is opened, `read_data_layers` while the files are read,
/// `write_tiles` while the tiles are copied and changed. When `cancelled`
/// returns true the run stops with [`CompileError::Cancelled`] and leaves no
/// output.
pub fn run_append_layers(
    request: &AppendLayersRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<AppendLayersReport, CompileError> {
    let start = Instant::now();
    request.validate()?;
    let invalid = |message: String| CompileError::InvalidRequest(message);
    progress(
        STAGE_READ_ARCHIVE,
        &format!("Reading {}", request.archive.display()),
        None,
    );
    let (mut source, info) = Source::open(&request.archive)?;
    let min = request.min_zoom.unwrap_or(info.min_zoom);
    let max = request.max_zoom.unwrap_or(info.max_zoom);
    if min < info.min_zoom || max > info.max_zoom || min > max {
        return Err(invalid(format!(
            "zooms {min} to {max} must lie within the archive's zooms, {} to {}",
            info.min_zoom, info.max_zoom
        )));
    }
    let zoom = ZoomRange::new(min, max).map_err(|e| invalid(e.to_string()))?;
    let existing = metadata_layers(&info.metadata);
    for data in &request.data {
        data.layer.validate(zoom)?;
        let name = data.layer.layer.as_str();
        if !data.merge && existing.iter().any(|layer| layer == name) {
            return Err(invalid(format!(
                "the archive already has a layer {name}; give its data layer \"merge\": true \
                 (merge=true on the command line) to append features to it, or another name"
            )));
        }
    }
    let data_layers = request
        .data
        .iter()
        .map(|data| data.layer.clone())
        .collect::<Vec<_>>();
    let ReadData {
        layers,
        items,
        reports,
        extent,
        mut warnings,
    } = read_data_layers(&data_layers, zoom, None, progress, cancelled)?;
    let Some(extent) = extent.filter(|_| !items.is_empty()) else {
        return Err(invalid("the data layers have no features to append".into()));
    };
    // A layer merges if any of its entries says so.
    let merge = layers
        .iter()
        .map(|layer| {
            request
                .data
                .iter()
                .any(|data| data.merge && data.layer.layer.as_str() == layer.name)
        })
        .collect::<Vec<_>>();
    let merged_layers = layers
        .iter()
        .filter(|layer| existing.contains(&layer.name))
        .map(|layer| layer.name.clone())
        .collect::<Vec<_>>();

    // Tiles only where the new features are, as data-tiles cuts them.
    let data_bounds = extent_bounds(extent);
    let old = info.bounds;
    let bounds = CompileBounds::new(
        old.north.max(data_bounds.north),
        old.south.min(data_bounds.south),
        old.east.max(data_bounds.east),
        old.west.min(data_bounds.west),
    );
    if bounds != old {
        warnings.push(format!(
            "the new features reach beyond the archive's bounds; they grow to west {} south {} \
             east {} north {}",
            bounds.west, bounds.south, bounds.east, bounds.north
        ));
    }
    let metadata = Value::Object(updated_metadata(
        info.metadata,
        &layers,
        &reports,
        &request.data,
        bounds,
    ))
    .to_string();
    let format = OutputFormat::from_path(&request.output);
    let store = match (format, info.uncompressed) {
        (OutputFormat::MbTiles, _) => Store::Verbatim,
        (_, true) => Store::Uncompressed,
        _ => Store::Gzip,
    };
    let spec = ArchiveSpec {
        bounds: &bounds,
        center: info.center,
        metadata_json: &metadata,
        min_zoom: info.min_zoom,
        max_zoom: info.max_zoom,
        tile_format: info.tile_format,
        tile_compression: if store == Store::Uncompressed {
            TileCompression::None
        } else {
            TileCompression::Gzip
        },
    };
    if let Some(parent) = request.output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CompileError::other(e.to_string()))?;
    }
    let partial = PartialArchive::create(&request.output, format).map_err(CompileError::other)?;
    let (copied, changed, created) = {
        let writer = partial.open_writer(&spec).map_err(CompileError::other)?;
        let mut run = Run {
            encoder: Encoder {
                items: &items,
                layers: &layers,
                merge,
                tile_format: info.tile_format,
                store,
                created_gzip: info.gzip,
                pieces: Vec::new(),
                tiles: Vec::new(),
            },
            zoom,
            bounds: data_bounds,
            cancelled,
            writer,
            next_zoom: zoom.min(),
            next_tile: 0,
            slots: Vec::new(),
            changes: 0,
            copied: 0,
            changed: 0,
            created: 0,
        };
        let total = info.tiles;
        let mut seen = 0u64;
        let mut failure: Option<CompileError> = None;
        let visited = source.visit(info.gzip, &mut |id, stored, gzip| {
            seen += 1;
            if seen.is_multiple_of(16_384) {
                if cancelled() {
                    failure = Some(CompileError::Cancelled);
                    return Err(crate::control::CANCELLED.into());
                }
                let fraction = (total > 0).then(|| (seen as f64 / total as f64).min(1.0));
                progress(STAGE_WRITE, &format!("Writing tile {seen}"), fraction);
            }
            run.source_tile(id, stored, gzip).map_err(|error| {
                let message = error.message().to_string();
                failure = Some(error);
                message
            })
        });
        if let Err(message) = visited {
            return Err(match failure {
                Some(error) => error,
                None if cancelled() => CompileError::Cancelled,
                None => CompileError::other(format!(
                    "Failed to read {}: {message}",
                    request.archive.display()
                )),
            });
        }
        run.advance_to(u64::MAX)?;
        run.flush()?;
        if cancelled() {
            return Err(CompileError::Cancelled);
        }
        progress(STAGE_WRITE, "Finishing the archive", Some(1.0));
        let Run {
            writer,
            copied,
            changed,
            created,
            ..
        } = run;
        writer.finalize().map_err(CompileError::other)?;
        (copied, changed, created)
    };
    partial
        .persist(&request.output)
        .map_err(CompileError::other)?;
    Ok(AppendLayersReport {
        archive: request.archive.clone(),
        output: request.output.clone(),
        format: format.id(),
        tile_format: info.tile_format,
        min_zoom: zoom.min(),
        max_zoom: zoom.max(),
        bounds: bounds.archive_bounds(),
        layers: layers.iter().map(|l| l.name.clone()).collect(),
        merged_layers,
        tiles: copied + changed + created,
        tiles_copied: copied,
        tiles_changed: changed,
        tiles_created: created,
        bytes: std::fs::metadata(&request.output).map_or(0, |m| m.len()),
        data_layers: reports,
        warnings,
        seconds: start.elapsed().as_secs_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_take_merge_beside_a_data_layer() {
        let entry: AppendDataLayer = serde_json::from_value(serde_json::json!({
            "layer": "field",
            "source": {"path": "a.geojson"},
            "minZoom": 12,
            "merge": true
        }))
        .unwrap();
        assert!(entry.merge);
        assert_eq!(entry.layer.layer.as_str(), "field");
        assert_eq!(entry.layer.min_zoom, Some(12));
        let plain: AppendDataLayer = serde_json::from_value(serde_json::json!({
            "layer": "field", "source": {"path": "a.geojson"}
        }))
        .unwrap();
        assert!(!plain.merge);
        for bad in [
            serde_json::json!({"layer": "x", "source": {"path": "a.csv"}, "merge": "yes"}),
            serde_json::json!({"layer": "x", "source": {"path": "a.csv"}, "bogus": 1}),
        ] {
            assert!(serde_json::from_value::<AppendDataLayer>(bad).is_err());
        }
        let request: AppendLayersRequest = serde_json::from_value(serde_json::json!({
            "archive": "a.pmtiles",
            "data": [{"layer": "x", "source": {"path": "a.csv"}}],
            "output": "b.pmtiles",
            "maxZoom": 14
        }))
        .unwrap();
        assert_eq!(request.max_zoom, Some(14));
    }

    #[test]
    fn the_output_must_not_be_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.pmtiles");
        std::fs::write(&archive, b"x").unwrap();
        let layer = DataLayer::new("x", crate::DataInput::new(dir.path().join("a.csv")));
        let request = AppendLayersRequest::new(
            &archive,
            vec![AppendDataLayer::new(layer)],
            dir.path().join(".").join("a.pmtiles"),
        );
        let error = request.validate().unwrap_err().to_string();
        assert!(error.contains("not the archive"), "{error}");
    }

    #[test]
    fn mvt_chunks_split_layers_whole() {
        let a = MvtLayerBuilder::new("a").unwrap().encode();
        let b = MvtLayerBuilder::new("bee").unwrap().encode();
        let tile = [a.clone(), b.clone()].concat();
        let chunks = mvt_chunks(&tile).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].name.as_deref(), Some("a"));
        assert_eq!(chunks[0].bytes, &a[..]);
        assert_eq!(chunks[1].name.as_deref(), Some("bee"));
        assert_eq!(chunks[1].bytes, &b[..]);
        assert!(mvt_chunks(&[0x1a, 0x7f]).is_err());
    }

    #[test]
    fn metadata_grows_with_new_and_merged_layers() {
        let metadata = serde_json::json!({
            "attribution": "© OSM",
            "vector_layers": [{"id": "poi", "minzoom": 12, "maxzoom": 14, "fields": {"name": "String"}}],
            "bounds": [7.4, 43.7, 7.5, 43.8]
        });
        let Value::Object(metadata) = metadata else {
            unreachable!()
        };
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("name".to_string(), "String");
        fields.insert("status".to_string(), "String");
        let layers = vec![
            LayerInfo {
                name: "poi".into(),
                min_zoom: 10,
                max_zoom: 14,
                fields: fields.clone(),
            },
            LayerInfo {
                name: "field".into(),
                min_zoom: 8,
                max_zoom: 14,
                fields,
            },
        ];
        let mut data = DataLayer::new("field", crate::DataInput::new("f.geojson"));
        data.attribution = Some("Team A".into());
        let updated = updated_metadata(
            metadata,
            &layers,
            &[],
            &[AppendDataLayer::new(data)],
            CompileBounds::new(43.9, 43.7, 7.5, 7.4),
        );
        let vector_layers = updated["vector_layers"].as_array().unwrap();
        assert_eq!(vector_layers.len(), 2);
        assert_eq!(vector_layers[0]["minzoom"], 10);
        assert_eq!(vector_layers[0]["fields"]["status"], "String");
        assert_eq!(vector_layers[1]["id"], "field");
        assert_eq!(updated["attribution"], "© OSM Team A");
        assert_eq!(updated["bounds"][3], 43.9);
        assert!(updated["data_layers"].as_array().unwrap().is_empty());
    }
}
