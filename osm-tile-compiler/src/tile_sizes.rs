//! A grid of an archive's tiles and their sizes, as GeoJSON: one polygon
//! per tile, its bounds in longitude and latitude, with the bytes it is
//! stored in and, for vector tiles (MVT and MLT), each layer's features and
//! bytes ([`run_tile_size_grid`], the CLI's `tile-sizes`). A GIS draws it
//! over the map to show where tiles are large and which layers make them
//! so.

use crate::CompileError;
use crate::archive::ArchiveReader;
use crate::mlt::decode;
use pmtiles::{TileCoord, TileId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Tiles between checks of the cancel callback and progress reports.
const REPORT_EVERY: u64 = 4096;

/// What [`run_tile_size_grid`] measures, and where it writes the grid.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct TileSizeGridRequest {
    /// A PMTiles archive, or MBTiles when the extension is `.mbtiles`.
    pub archive: PathBuf,
    /// The GeoJSON file to write; one already there is replaced.
    pub output: PathBuf,
    /// The zooms to list [default: every zoom of the archive].
    #[serde(default)]
    pub zooms: Vec<u8>,
}

impl TileSizeGridRequest {
    /// Every tile of `archive` into `output`.
    pub fn new(archive: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            archive: archive.into(),
            output: output.into(),
            zooms: Vec::new(),
        }
    }
}

/// What [`run_tile_size_grid`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TileSizeGridReport {
    pub archive: PathBuf,
    pub output: PathBuf,
    /// The archive's tile type: `mvt`, `mlt`, `png` and so on.
    pub tile_type: String,
    /// Tiles listed.
    pub tiles: u64,
    /// Their stored bytes, together.
    pub bytes: u64,
    /// Per zoom: tiles, bytes and the largest tile.
    pub zooms: Vec<ZoomSizes>,
    /// The layers the grid has columns for, `<layer>_features` and
    /// `<layer>_bytes`; empty for raster tiles.
    pub layers: Vec<String>,
    pub seconds: f64,
}

/// The tiles of one zoom of a [`TileSizeGridReport`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ZoomSizes {
    pub zoom: u8,
    pub tiles: u64,
    pub bytes: u64,
    pub max_bytes: u64,
    /// The largest tile, as `z/x/y`.
    pub max_tile: String,
}

/// One layer of a decoded tile.
struct LayerSize {
    name: String,
    features: u64,
    /// Encoded bytes, uncompressed.
    bytes: u64,
}

/// Lists every tile of `request.archive` into a GeoJSON grid. Progress goes
/// to `progress` as (`read_tiles`, message, fraction of the archive's
/// tiles). When `cancelled` returns true the run stops with
/// [`CompileError::Cancelled`] and leaves no grid.
pub fn run_tile_size_grid(
    request: &TileSizeGridRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<TileSizeGridReport, CompileError> {
    let start = Instant::now();
    let invalid = CompileError::InvalidRequest;
    if !request.archive.is_file() {
        return Err(invalid(format!(
            "the archive {} does not exist",
            request.archive.display()
        )));
    }
    if let Some(&zoom) = request.zooms.iter().find(|&&z| z > 30) {
        return Err(invalid(format!("zoom {zoom} is beyond any archive's")));
    }
    let mut source = Source::open(&request.archive).map_err(invalid)?;
    let tile_type = source.tile_type();
    let vector = matches!(tile_type, "mvt" | "mlt");
    let mut layers: Vec<String> = if vector { source.metadata_layers() } else { Vec::new() };
    let total = source.tile_count();

    let mut partial = request.output.as_os_str().to_owned();
    partial.push(format!(".{}.partial", std::process::id()));
    let partial = PathBuf::from(partial);
    let written = write_grid(
        &partial,
        &mut source,
        request,
        tile_type,
        &mut layers,
        total,
        progress,
        cancelled,
    );
    let zooms = match written {
        Ok(zooms) => zooms,
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            return Err(error);
        }
    };
    std::fs::rename(&partial, &request.output).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        CompileError::other(format!(
            "Failed to write {}: {e}",
            request.output.display()
        ))
    })?;
    Ok(TileSizeGridReport {
        archive: request.archive.clone(),
        output: request.output.clone(),
        tile_type: tile_type.to_owned(),
        tiles: zooms.iter().map(|z| z.tiles).sum(),
        bytes: zooms.iter().map(|z| z.bytes).sum(),
        zooms,
        layers,
        seconds: start.elapsed().as_secs_f64(),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_grid(
    path: &Path,
    source: &mut Source,
    request: &TileSizeGridRequest,
    tile_type: &str,
    layers: &mut Vec<String>,
    total: Option<u64>,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<ZoomSizes>, CompileError> {
    let fail = |e: std::io::Error| CompileError::other(format!("Failed to write {}: {e}", path.display()));
    let file = File::create(path).map_err(fail)?;
    let mut out = BufWriter::new(file);
    out.write_all(b"{\"type\":\"FeatureCollection\",\"features\":[\n")
        .map_err(fail)?;
    let mut zooms: BTreeMap<u8, ZoomSizes> = BTreeMap::new();
    let mut count = 0u64;
    let mut first = true;
    let mut failure: Option<CompileError> = None;
    let message = format!("Measuring the tiles of {}", request.archive.display());
    progress("read_tiles", &message, Some(0.0));
    let visited = source.visit(&request.zooms, &mut |(z, x, y), stored, raw| {
            count += 1;
            if count.is_multiple_of(REPORT_EVERY) {
                if cancelled() {
                    failure = Some(CompileError::Cancelled);
                    return Err("cancelled".into());
                }
                progress(
                    "read_tiles",
                    &format!("{count} tiles measured"),
                    total.map(|t| count as f64 / t.max(1) as f64),
                );
            }
            let decoded = match (tile_type, raw) {
                ("mvt", Some(raw)) => Some(mvt_layers(raw)),
                ("mlt", Some(raw)) => Some(mlt_layers(raw)),
                _ => None,
            };
            // In this order, which a GIS shows as the attribute table's columns.
            let mut properties: Vec<(String, serde_json::Value)> = Vec::new();
            properties.push(("z".into(), z.into()));
            properties.push(("x".into(), x.into()));
            properties.push(("y".into(), y.into()));
            properties.push(("tile".into(), format!("{z}/{x}/{y}").into()));
            properties.push(("bytes".into(), (stored.len() as u64).into()));
            if let Some(raw) = raw {
                properties.push(("raw_bytes".into(), (raw.len() as u64).into()));
            }
            match decoded {
                Some(Ok(sizes)) => {
                    for size in &sizes {
                        if !layers.contains(&size.name) {
                            layers.push(size.name.clone());
                        }
                    }
                    let features: u64 = sizes.iter().map(|s| s.features).sum();
                    properties.push(("features".into(), features.into()));
                    properties.push(("layers".into(), (sizes.len() as u64).into()));
                    for layer in layers.iter() {
                        let size = sizes.iter().find(|s| &s.name == layer);
                        properties.push((format!("{layer}_features"), size.map_or(0, |s| s.features).into(),
                        ));
                        properties.push((format!("{layer}_bytes"), size.map_or(0, |s| s.bytes).into(),
                        ));
                    }
                }
                Some(Err(error)) => {
                    properties.push(("error".into(), error.into()));
                }
                None => {}
            }
            let zoom = zooms.entry(z).or_insert_with(|| ZoomSizes {
                zoom: z,
                tiles: 0,
                bytes: 0,
                max_bytes: 0,
                max_tile: String::new(),
            });
            let bytes = stored.len() as u64;
            zoom.tiles += 1;
            zoom.bytes += bytes;
            if bytes > zoom.max_bytes || zoom.max_tile.is_empty() {
                zoom.max_bytes = bytes;
                zoom.max_tile = format!("{z}/{x}/{y}");
            }
            let id = TileCoord::new(z, x, y).map_or(0, |c| TileId::from(c).value());
            let mut feature = format!("{{\"type\":\"Feature\",\"id\":{id},\"properties\":{{");
            for (i, (key, value)) in properties.iter().enumerate() {
                if i > 0 {
                    feature.push(',');
                }
                feature.push_str(&serde_json::Value::from(key.as_str()).to_string());
                feature.push(':');
                feature.push_str(&value.to_string());
            }
            let geometry = serde_json::json!({"type": "Polygon", "coordinates": [tile_ring(z, x, y)]});
            feature.push_str(&format!("}},\"geometry\":{geometry}}}"));
            if !first {
                out.write_all(b",\n").map_err(|e| e.to_string())?;
            }
            first = false;
            out.write_all(feature.as_bytes()).map_err(|e| e.to_string())?;
            Ok(())
        });
    visited.map_err(|message| failure.take().unwrap_or_else(|| CompileError::other(message)))?;
    if cancelled() {
        return Err(CompileError::Cancelled);
    }
    out.write_all(b"\n]}\n").map_err(fail)?;
    out.into_inner()
        .map_err(|e| fail(e.into_error()))?
        .sync_all()
        .map_err(fail)?;
    progress("read_tiles", &format!("{count} tiles measured"), Some(1.0));
    Ok(zooms.into_values().collect())
}

/// The tile's square in longitude and latitude, counter-clockwise from its
/// south-west corner, rounded to 1e-7 degrees.
fn tile_ring(z: u8, x: u32, y: u32) -> Vec<[f64; 2]> {
    let n = f64::from(1u32 << z);
    let round = |v: f64| (v * 1e7).round() / 1e7;
    let longitude = |x: f64| round(x / n * 360.0 - 180.0);
    let latitude = |y: f64| {
        round(
            (std::f64::consts::PI * (1.0 - 2.0 * y / n))
                .sinh()
                .atan()
                .to_degrees(),
        )
    };
    let (x, y) = (f64::from(x), f64::from(y));
    let (west, east, north, south) = (
        longitude(x),
        longitude(x + 1.0),
        latitude(y),
        latitude(y + 1.0),
    );
    vec![
        [west, south],
        [east, south],
        [east, north],
        [west, north],
        [west, south],
    ]
}

fn varint(bytes: &[u8], at: &mut usize) -> Result<u64, String> {
    decode::read_varint(bytes, at)
}

/// The layers of an MVT tile: each `Tile.layers` field, its name and the
/// number of its features.
fn mvt_layers(tile: &[u8]) -> Result<Vec<LayerSize>, String> {
    let mut layers = Vec::new();
    for (field, body) in protobuf_fields(tile)? {
        if field != 3 {
            continue;
        }
        let (mut name, mut features) = (String::new(), 0);
        for (field, value) in protobuf_fields(body)? {
            match field {
                1 => name = String::from_utf8_lossy(value).into_owned(),
                2 => features += 1,
                _ => {}
            }
        }
        layers.push(LayerSize {
            name,
            features,
            bytes: body.len() as u64,
        });
    }
    Ok(layers)
}

/// The length-delimited fields of a protobuf message, as (field number,
/// bytes); other wire types are skipped.
fn protobuf_fields(bytes: &[u8]) -> Result<Vec<(u64, &[u8])>, String> {
    let mut fields = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let key = varint(bytes, &mut at)?;
        match key & 7 {
            0 => {
                varint(bytes, &mut at)?;
            }
            1 => at += 8,
            5 => at += 4,
            2 => {
                let length = varint(bytes, &mut at)? as usize;
                let end = at
                    .checked_add(length)
                    .filter(|&end| end <= bytes.len())
                    .ok_or("an MVT field runs past the end of the tile")?;
                fields.push((key >> 3, &bytes[at..end]));
                at = end;
            }
            wire => return Err(format!("unknown protobuf wire type {wire}")),
        }
        if at > bytes.len() {
            return Err("an MVT field runs past the end of the tile".into());
        }
    }
    Ok(fields)
}

/// The layers of an MLT tile: each v1 frame, decoded.
fn mlt_layers(tile: &[u8]) -> Result<Vec<LayerSize>, String> {
    let mut layers = Vec::new();
    for (tag, frame) in decode::frames(tile)? {
        if tag != decode::TAG_V1 {
            continue;
        }
        for layer in decode::decode(frame)? {
            layers.push(LayerSize {
                name: layer.name,
                features: layer.features.len() as u64,
                bytes: frame.len() as u64,
            });
        }
    }
    Ok(layers)
}

/// The archive the tiles are read from.
enum Source {
    PmTiles(Box<ArchiveReader>),
    MbTiles {
        db: rusqlite::Connection,
        metadata: BTreeMap<String, String>,
    },
}

/// Visits a tile: its z, x, y, its stored bytes and, when they can be
/// decompressed, its uncompressed bytes.
type Visit<'a> = dyn FnMut((u8, u32, u32), &[u8], Option<&[u8]>) -> Result<(), String> + 'a;

impl Source {
    fn open(path: &Path) -> Result<Self, String> {
        if crate::OutputFormat::from_path(path) != crate::OutputFormat::MbTiles {
            return Ok(Self::PmTiles(Box::new(ArchiveReader::open(path)?)));
        }
        let fail =
            |e: rusqlite::Error| format!("{} is not a readable MBTiles: {e}", path.display());
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(fail)?;
        let mut metadata = BTreeMap::new();
        {
            let mut statement = db
                .prepare("SELECT name, value FROM metadata")
                .map_err(fail)?;
            let mut rows = statement.query([]).map_err(fail)?;
            while let Some(row) = rows.next().map_err(fail)? {
                if let (Ok(name), Ok(value)) = (row.get::<_, String>(0), row.get::<_, String>(1))
                {
                    metadata.insert(name, value);
                }
            }
        }
        db.prepare("SELECT tile_data FROM tiles LIMIT 0")
            .map_err(fail)?;
        Ok(Self::MbTiles { db, metadata })
    }

    fn tile_type(&self) -> &'static str {
        match self {
            Self::PmTiles(reader) => match reader.header.tile_type {
                1 => "mvt",
                2 => "png",
                3 => "jpeg",
                4 => "webp",
                5 => "avif",
                6 => "mlt",
                _ => "unknown",
            },
            Self::MbTiles { metadata, .. } => match metadata.get("format").map(String::as_str) {
                Some("png") => "png",
                Some("jpg" | "jpeg") => "jpeg",
                Some("webp") => "webp",
                Some("mlt") => "mlt",
                _ => "mvt",
            },
        }
    }

    /// The layers the metadata's `vector_layers` lists, in its order.
    fn metadata_layers(&mut self) -> Vec<String> {
        let metadata: serde_json::Value = match self {
            Self::PmTiles(reader) => reader
                .metadata()
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default(),
            Self::MbTiles { metadata, .. } => metadata
                .get("json")
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_default(),
        };
        metadata["vector_layers"]
            .as_array()
            .map(|layers| {
                layers
                    .iter()
                    .filter_map(|layer| layer["id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The tiles the archive says it addresses, when it says.
    fn tile_count(&self) -> Option<u64> {
        match self {
            Self::PmTiles(reader) => {
                Some(reader.header.addressed_tiles).filter(|&count| count > 0)
            }
            Self::MbTiles { db, .. } => db
                .query_row("SELECT count(*) FROM tiles", [], |row| row.get::<_, i64>(0))
                .ok()
                .map(|count| count as u64),
        }
    }

    /// Calls `visit` with each tile of `zooms` (every zoom when empty), in
    /// the archive's order.
    fn visit(&mut self, zooms: &[u8], visit: &mut Visit<'_>) -> Result<(), String> {
        let wanted = |z: u8| zooms.is_empty() || zooms.contains(&z);
        match self {
            Self::PmTiles(reader) => {
                let compression = reader.header.tile_compression;
                // The tile ids of each wanted zoom.
                let ranges = (0..=30u8)
                    .filter(|&z| wanted(z))
                    .map(|z| (first_id(z), first_id(z + 1)))
                    .collect::<Vec<_>>();
                reader.visit_entries_within(
                    |first, end| ranges.iter().any(|&(lo, hi)| first < hi && lo < end),
                    |reader, entry| {
                        let run = entry.tile_id..entry.tile_id + u64::from(entry.run_length);
                        if !ranges.iter().any(|&(lo, hi)| run.start < hi && lo < run.end) {
                            return Ok(());
                        }
                        let stored = reader.tile(&entry)?;
                        let raw = match compression {
                            1 => Some(stored.clone()),
                            2 => crate::archive::decompress_gzip(&stored).ok(),
                            _ => None,
                        };
                        for id in run {
                            let coord = TileCoord::from(TileId::new(id).map_err(|e| e.to_string())?);
                            if wanted(coord.z()) {
                                visit((coord.z(), coord.x(), coord.y()), &stored, raw.as_deref())?;
                            }
                        }
                        Ok(())
                    },
                )
            }
            Self::MbTiles { db, .. } => {
                let fail = |e: rusqlite::Error| e.to_string();
                let mut statement = db
                    .prepare(
                        "SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles \
                         ORDER BY zoom_level, tile_column, tile_row",
                    )
                    .map_err(fail)?;
                let mut rows = statement.query([]).map_err(fail)?;
                while let Some(row) = rows.next().map_err(fail)? {
                    let z: u8 = row.get(0).map_err(fail)?;
                    if !wanted(z) || z > 30 {
                        continue;
                    }
                    let x: u32 = row.get(1).map_err(fail)?;
                    let row_number: u32 = row.get(2).map_err(fail)?;
                    let Some(y) = ((1u32 << z) - 1).checked_sub(row_number) else {
                        continue;
                    };
                    let stored: Vec<u8> = row.get(3).map_err(fail)?;
                    let raw = if stored.starts_with(&[0x1f, 0x8b]) {
                        crate::archive::decompress_gzip(&stored).ok()
                    } else {
                        Some(stored.clone())
                    };
                    visit((z, x, y), &stored, raw.as_deref())?;
                }
                Ok(())
            }
        }
    }
}

/// The first PMTiles tile id of zoom `z`: the tiles of every zoom below.
fn first_id(z: u8) -> u64 {
    (0..z).map(|z| 1u64 << (2 * u32::from(z))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_rings_follow_the_tile_grid() {
        assert_eq!(
            tile_ring(0, 0, 0),
            [
                [-180.0, -85.0511288],
                [180.0, -85.0511288],
                [180.0, 85.0511288],
                [-180.0, 85.0511288],
                [-180.0, -85.0511288]
            ]
        );
        let ring = tile_ring(1, 1, 0);
        assert_eq!(ring[0], [0.0, 0.0]);
        assert_eq!(ring[2], [180.0, 85.0511288]);
        assert_eq!(first_id(0), 0);
        assert_eq!(first_id(1), 1);
        assert_eq!(first_id(2), 5);
        assert_eq!(
            first_id(14),
            TileId::from(TileCoord::new(14, 0, 0).unwrap()).value()
        );
    }

    #[test]
    fn mvt_layers_count_features() {
        let mut builder = fast_mvt::MvtLayerBuilder::new("water").unwrap();
        for _ in 0..3 {
            let mut feature = builder.feature_of(fast_mvt::MvtGeomType::Point);
            feature
                .points([fast_mvt::MvtCoord { x: 1, y: 2 }])
                .unwrap();
            builder = feature.end();
        }
        let mut tile = builder.encode();
        tile.extend(fast_mvt::MvtLayerBuilder::new("empty").unwrap().encode());
        let layers = mvt_layers(&tile).unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!((layers[0].name.as_str(), layers[0].features), ("water", 3));
        assert_eq!((layers[1].name.as_str(), layers[1].features), ("empty", 0));
        assert!(layers[0].bytes > layers[1].bytes);
        let mlt = crate::mlt::from_mvt(&tile).unwrap();
        let layers = mlt_layers(&mlt).unwrap();
        assert_eq!(layers.len(), 1, "MLT leaves out empty layers");
        assert_eq!(layers[0].features, 3);
    }
}
