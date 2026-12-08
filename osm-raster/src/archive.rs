//! Raster tile archives: PMTiles v3 and MBTiles 1.3.
//!
//! Tiles arrive in whatever order the workers finish them. They are spilled
//! to a scratch file as they come and written to the archive in PMTiles
//! tile-id order at the end, so the archive is clustered and identical tiles
//! (open sea, flat land) are stored once.

use crate::encode::ImageFormat;
use crate::mercator::Tile;
use crate::{RasterError, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The archive format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveFormat {
    #[default]
    Pmtiles,
    Mbtiles,
}

impl ArchiveFormat {
    /// `.mbtiles` (any case) is MBTiles, anything else PMTiles.
    pub fn from_path(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("mbtiles") => Self::Mbtiles,
            _ => Self::Pmtiles,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Pmtiles => "pmtiles",
            Self::Mbtiles => "mbtiles",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "pmtiles" => Some(Self::Pmtiles),
            "mbtiles" => Some(Self::Mbtiles),
            _ => None,
        }
    }
}

/// What the tiles are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileFormat {
    Image(ImageFormat),
    /// Mapbox Vector Tiles, gzip-compressed as stored.
    Mvt,
}

impl From<ImageFormat> for TileFormat {
    fn from(format: ImageFormat) -> Self {
        Self::Image(format)
    }
}

impl TileFormat {
    fn pmtiles(self) -> (pmtiles::TileType, pmtiles::Compression) {
        match self {
            Self::Image(format) => (format.pmtiles(), pmtiles::Compression::None),
            Self::Mvt => (pmtiles::TileType::Mvt, pmtiles::Compression::Gzip),
        }
    }

    /// MBTiles' `format`.
    fn id(self) -> &'static str {
        match self {
            Self::Image(format) => format.id(),
            Self::Mvt => "pbf",
        }
    }
}

/// What the archive header and metadata say.
#[derive(Debug, Clone)]
pub struct ArchiveInfo {
    pub format: TileFormat,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// WGS84 `[west, south, east, north]`.
    pub bounds: [f64; 4],
    /// Longitude, latitude, zoom.
    pub center: (f64, f64, u8),
    /// The TileJSON-like metadata object.
    pub metadata: serde_json::Value,
}

struct Entry {
    id: u64,
    tile: Tile,
    offset: u64,
    length: u32,
    hash: u64,
}

/// Collects encoded tiles, then writes the archive.
pub struct TileSink {
    spill: BufWriter<File>,
    spill_path: PathBuf,
    offset: u64,
    entries: Vec<Entry>,
    pub tiles: u64,
    pub bytes: u64,
}

fn io(context: &str) -> impl Fn(std::io::Error) -> RasterError + '_ {
    move |e| RasterError(format!("{context}: {e}"))
}

fn hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

impl TileSink {
    /// A sink spilling into a new file in `scratch`.
    pub fn new(scratch: &Path) -> Result<Self> {
        std::fs::create_dir_all(scratch).map_err(io("scratch directory"))?;
        let spill_path = scratch.join(format!(
            "osm-raster-tiles-{}-{}.spill",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let file = File::create(&spill_path).map_err(io("scratch file"))?;
        Ok(Self {
            spill: BufWriter::with_capacity(1 << 20, file),
            spill_path,
            offset: 0,
            entries: Vec::new(),
            tiles: 0,
            bytes: 0,
        })
    }

    pub fn add(&mut self, tile: Tile, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.spill.write_all(bytes).map_err(io("scratch file"))?;
        self.entries.push(Entry {
            id: tile.pmtiles_id(),
            tile,
            offset: self.offset,
            length: u32::try_from(bytes.len()).map_err(|_| "a tile over 4 GiB")?,
            hash: hash(bytes),
        });
        self.offset += bytes.len() as u64;
        self.tiles += 1;
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    /// Writes the archive to `path` (through a temporary file beside it, so
    /// a failure leaves no partial archive) and removes the scratch file.
    pub fn finish(mut self, path: &Path, format: ArchiveFormat, info: &ArchiveInfo) -> Result<()> {
        self.spill.flush().map_err(io("scratch file"))?;
        self.entries.sort_by_key(|e| e.id);
        let mut spill = File::open(&self.spill_path).map_err(io("scratch file"))?;
        let partial = path.with_extension(format!(
            "{}.partial",
            path.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
        ));
        let _ = std::fs::remove_file(&partial);
        let result = match format {
            ArchiveFormat::Pmtiles => write_pmtiles(&partial, &mut spill, &self.entries, info),
            ArchiveFormat::Mbtiles => write_mbtiles(&partial, &mut spill, &self.entries, info),
        };
        let _ = std::fs::remove_file(&self.spill_path);
        if let Err(e) = result {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        std::fs::rename(&partial, path).map_err(io("output archive"))?;
        Ok(())
    }
}

impl Drop for TileSink {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spill_path);
    }
}

fn read_entry(spill: &mut File, entry: &Entry, buffer: &mut Vec<u8>) -> Result<()> {
    buffer.resize(entry.length as usize, 0);
    spill
        .seek(SeekFrom::Start(entry.offset))
        .and_then(|_| spill.read_exact(buffer))
        .map_err(io("scratch file"))
}

fn write_pmtiles(
    path: &Path,
    spill: &mut File,
    entries: &[Entry],
    info: &ArchiveInfo,
) -> Result<()> {
    let file = File::create(path).map_err(io("output archive"))?;
    let [west, south, east, north] = info.bounds;
    let (tile_type, compression) = info.format.pmtiles();
    let mut writer = pmtiles::PmTilesWriter::new(tile_type)
        .precompressed(compression)
        .min_zoom(info.min_zoom)
        .max_zoom(info.max_zoom)
        .bounds(west, south, east, north)
        .center(info.center.0, info.center.1)
        .center_zoom(info.center.2)
        .metadata(info.metadata.to_string())
        .create(BufWriter::with_capacity(1 << 20, file))
        .map_err(|e| RasterError(format!("PMTiles: {e}")))?;
    let mut buffer = Vec::new();
    for entry in entries {
        read_entry(spill, entry, &mut buffer)?;
        let coord = pmtiles::TileCoord::new(entry.tile.z, entry.tile.x, entry.tile.y)
            .map_err(|e| RasterError(format!("tile {}: {e}", entry.tile)))?;
        writer
            .add_tile(coord, &buffer)
            .map_err(|e| RasterError(format!("PMTiles: {e}")))?;
    }
    writer
        .finalize()
        .map_err(|e| RasterError(format!("PMTiles: {e}")))
}

fn write_mbtiles(
    path: &Path,
    spill: &mut File,
    entries: &[Entry],
    info: &ArchiveInfo,
) -> Result<()> {
    let sql = |e: rusqlite::Error| RasterError(format!("MBTiles: {e}"));
    let mut db = rusqlite::Connection::open(path).map_err(sql)?;
    db.execute_batch(
        "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA page_size = 65536;
         CREATE TABLE metadata (name TEXT NOT NULL, value TEXT);
         CREATE TABLE map (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_id INTEGER);
         CREATE TABLE images (tile_id INTEGER PRIMARY KEY, tile_data BLOB);
         CREATE VIEW tiles AS SELECT map.zoom_level AS zoom_level, map.tile_column AS tile_column,
             map.tile_row AS tile_row, images.tile_data AS tile_data
             FROM map JOIN images ON images.tile_id = map.tile_id;",
    )
    .map_err(sql)?;
    let transaction = db.transaction().map_err(sql)?;
    {
        let mut metadata = transaction
            .prepare("INSERT INTO metadata (name, value) VALUES (?1, ?2)")
            .map_err(sql)?;
        let [west, south, east, north] = info.bounds;
        let mut rows: Vec<(String, String)> = vec![
            ("format".into(), info.format.id().into()),
            ("minzoom".into(), info.min_zoom.to_string()),
            ("maxzoom".into(), info.max_zoom.to_string()),
            ("bounds".into(), format!("{west},{south},{east},{north}")),
            (
                "center".into(),
                format!("{},{},{}", info.center.0, info.center.1, info.center.2),
            ),
            (
                "type".into(),
                info.metadata["type"]
                    .as_str()
                    .unwrap_or("baselayer")
                    .to_string(),
            ),
        ];
        if let Some(object) = info.metadata.as_object() {
            // MBTiles 1.3 keeps vector_layers in the `json` row.
            if let Some(layers) = object.get("vector_layers") {
                rows.push((
                    "json".into(),
                    serde_json::json!({ "vector_layers": layers }).to_string(),
                ));
            }
            for (key, value) in object {
                if key == "vector_layers" || rows.iter().any(|(k, _)| k == key) {
                    continue;
                }
                let text = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                rows.push((key.clone(), text));
            }
        }
        for (name, value) in rows {
            metadata.execute((name, value)).map_err(sql)?;
        }
        let mut map = transaction
            .prepare("INSERT INTO map (zoom_level, tile_column, tile_row, tile_id) VALUES (?1, ?2, ?3, ?4)")
            .map_err(sql)?;
        let mut images = transaction
            .prepare("INSERT INTO images (tile_id, tile_data) VALUES (?1, ?2)")
            .map_err(sql)?;
        // Identical tiles are stored once; a hash match is confirmed by
        // comparing bytes.
        let mut seen: HashMap<u64, Vec<(i64, Vec<u8>)>> = HashMap::new();
        let mut buffer = Vec::new();
        let mut next_id = 0i64;
        for entry in entries {
            read_entry(spill, entry, &mut buffer)?;
            let candidates = seen.entry(entry.hash).or_default();
            let id = match candidates.iter().find(|(_, bytes)| *bytes == buffer) {
                Some((id, _)) => *id,
                None => {
                    next_id += 1;
                    images.execute((next_id, &buffer)).map_err(sql)?;
                    // Only small tiles are likely to repeat; keep those.
                    if buffer.len() <= 4096 {
                        candidates.push((next_id, buffer.clone()));
                    }
                    next_id
                }
            };
            let tms_row = (1u32 << entry.tile.z) - 1 - entry.tile.y;
            map.execute((entry.tile.z, entry.tile.x, tms_row, id))
                .map_err(sql)?;
        }
    }
    transaction
        .execute_batch("CREATE UNIQUE INDEX map_index ON map (zoom_level, tile_column, tile_row);")
        .map_err(sql)?;
    transaction.commit().map_err(sql)?;
    Ok(())
}
