//! Features as tables rather than tiles, for GIS tools: the features of an
//! archive's tiles read back in longitude and latitude
//! ([`read_archive_features`]), and, with the `geoparquet` feature, the
//! features a compile makes written as GeoParquet
//! ([`BasemapRequest::features`](crate::BasemapRequest::features)).

mod clip;
#[cfg(feature = "geoparquet")]
pub(crate) mod geoparquet;
pub mod wkb;

use crate::archive::{ArchiveReader, Entry};
use crate::control::{CompileError, Control};
use crate::{CompileBounds, PropertyValue};
use clip::{P, Square, signed_area};
use fast_mvt::{MvtReaderRef, MvtValueRef};
use geo_types::{Coord, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Polygon};
use pmtiles::{TileCoord, TileId};
use rayon::prelude::*;
use std::path::Path;

#[cfg(feature = "geoparquet")]
pub use geoparquet::GEOPARQUET_VERSION;
#[cfg(feature = "geoparquet")]
pub(crate) use geoparquet::{ExportFeature, Spill, Spilled, property, write};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[cfg(not(feature = "geoparquet"))]
pub(crate) use without_geoparquet::{ExportFeature, Spill, Spilled, property, write};

/// Where a compile writes its features (`BasemapRequest::features`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub struct FeatureExport {
    /// A directory, which must not exist yet; it gets one
    /// `<layer>.parquet` per layer that has features. It is built beside
    /// itself as `<NAME>.part` and renamed into place when complete.
    pub directory: PathBuf,
}

impl FeatureExport {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// The scratch directory beside the final one.
    pub(crate) fn partial(&self) -> PathBuf {
        let mut name = self
            .directory
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| "features".into());
        name.push(".part");
        self.directory.with_file_name(name)
    }
}

/// What a feature export wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FeatureExportReport {
    pub directory: PathBuf,
    pub layers: Vec<LayerExportReport>,
    /// Features written, in all layers.
    pub features: u64,
    /// Bytes written, in all files.
    pub bytes: u64,
}

/// One layer's file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LayerExportReport {
    pub layer: String,
    pub file: PathBuf,
    pub features: u64,
    /// GeoParquet's `geometry_types`: `Point`, `MultiPolygon`...
    pub geometry_types: Vec<String>,
    /// The attribute columns, after the fixed ones (`id`, `min_zoom`,
    /// `max_zoom`, `geometry`, `bbox`).
    pub columns: Vec<String>,
    /// (west, south, east, north) of every feature.
    pub bounds: [f64; 4],
    pub bytes: u64,
}

/// The spill's stand-ins in a build without GeoParquet, where a request for
/// features is refused before any work starts.
#[cfg(not(feature = "geoparquet"))]
mod without_geoparquet {
    use super::{FeatureExport, FeatureExportReport};
    use crate::PropertyValue;
    use geo_types::Geometry;
    use std::path::PathBuf;

    #[allow(dead_code)]
    pub(crate) struct ExportFeature<'a> {
        pub layer: &'a str,
        pub id: Option<u64>,
        pub min_zoom: u8,
        pub max_zoom: u8,
        pub geometry: &'a Geometry<f64>,
        pub properties: Vec<(&'a str, PropertyValue)>,
    }

    pub(crate) type Spilled = ();

    pub(crate) struct Spill;

    impl Spill {
        pub(crate) fn new(_directory: PathBuf, _worker: usize) -> Self {
            Self
        }

        pub(crate) fn add(
            &mut self,
            _seq: (u64, u32),
            _feature: ExportFeature,
        ) -> Result<(), String> {
            Ok(())
        }

        pub(crate) fn finish(self) -> Result<Spilled, String> {
            Ok(())
        }
    }

    pub(crate) fn property(_value: &serde_json::Value) -> Option<PropertyValue> {
        None
    }

    pub(crate) fn write(
        _export: &FeatureExport,
        _spills: Vec<Spilled>,
        _check: &dyn Fn() -> Result<(), String>,
    ) -> Result<FeatureExportReport, String> {
        Err(super::WITHOUT_GEOPARQUET.into())
    }
}

/// Moves a written feature export into place.
pub(crate) fn persist(export: &FeatureExport) -> Result<(), String> {
    if export.directory.exists() {
        return Err(format!(
            "refusing to replace {}, which appeared during the compile",
            export.directory.display()
        ));
    }
    std::fs::rename(export.partial(), &export.directory)
        .map_err(|e| format!("Failed to write {}: {e}", export.directory.display()))
}

/// Why a build without the `geoparquet` feature refuses a feature export.
pub(crate) const WITHOUT_GEOPARQUET: &str =
    "this build writes no GeoParquet: build osm-tile-compiler with the geoparquet feature";

/// What [`read_archive_features`] reads.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FeatureQuery {
    /// The zoom whose tiles are read [default: the archive's highest, where
    /// every feature has its full detail].
    pub zoom: Option<u8>,
    /// Only these layers [default: every layer].
    pub layers: Vec<String>,
    /// Only the tiles that meet this box [default: every tile].
    pub bounds: Option<CompileBounds>,
    /// Cut each feature to its tile's own square [default: true]: a point in
    /// a tile's buffer is left to the tile it lies in, and lines and polygons
    /// are cut at the tile's edges, so the pieces from neighbouring tiles
    /// meet without overlapping. Without it, every feature comes as its tile
    /// holds it, buffer included, and features near tile edges repeat.
    pub clip: bool,
}

impl Default for FeatureQuery {
    fn default() -> Self {
        Self {
            zoom: None,
            layers: Vec::new(),
            bounds: None,
            clip: true,
        }
    }
}

/// One feature of one tile, in WGS84 longitude and latitude.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ArchiveFeature {
    pub layer: String,
    /// The tile's feature id, if it has one (in an OpenMapTiles archive, the
    /// OSM id × 10, plus 1 for a node, 2 for a way, 3 for a relation).
    pub id: Option<u64>,
    /// The tile it was read from.
    pub zoom: u8,
    pub tile_x: u32,
    pub tile_y: u32,
    pub geometry: Geometry<f64>,
    /// The attributes, in the order the tile lists them.
    pub properties: Vec<(String, PropertyValue)>,
}

/// What [`read_archive_features`] read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ArchiveFeatures {
    /// The zoom read.
    pub zoom: u8,
    /// Tiles read.
    pub tiles: u64,
    /// The features, tile by tile in the archive's tile order.
    pub features: Vec<ArchiveFeature>,
}

/// Reads the features of an archive's tiles (PMTiles, or MBTiles by its
/// `.mbtiles` extension; MVT or MapLibre Tiles) at one zoom, as `query`
/// says, on `threads` threads. `should_cancel` is asked about every 50 ms.
///
/// Geometry comes as the tiles hold it: simplified for the zoom read, and
/// cut into one piece per tile. Join a feature's pieces by its `id` where
/// it has one (GeoPandas' `dissolve(by="id")`).
pub fn read_archive_features(
    archive: &Path,
    query: &FeatureQuery,
    threads: usize,
    should_cancel: impl Fn() -> bool,
) -> Result<ArchiveFeatures, CompileError> {
    crate::control::run(
        threads,
        false,
        |_| {},
        should_cancel,
        |control| read(archive, query, control),
    )
}

/// Writes the features of an archive's tiles, as [`read_archive_features`]
/// reads them, as GeoParquet into `export`'s directory, one file per layer.
/// `min_zoom` and `max_zoom` are the zoom read. Needs the `geoparquet`
/// feature.
pub fn write_archive_features(
    archive: &Path,
    export: &FeatureExport,
    query: &FeatureQuery,
    threads: usize,
    should_cancel: impl Fn() -> bool,
) -> Result<FeatureExportReport, CompileError> {
    if !cfg!(feature = "geoparquet") {
        return Err(CompileError::InvalidRequest(WITHOUT_GEOPARQUET.into()));
    }
    if export.directory.exists() {
        return Err(CompileError::InvalidRequest(format!(
            "refusing to replace existing {}",
            export.directory.display()
        )));
    }
    let guard = crate::control::RemoveOnDrop::directory(export.partial());
    let mut spill_dir = export.partial().into_os_string();
    spill_dir.push("-spill");
    let spill_dir = PathBuf::from(spill_dir);
    let _spill_guard = crate::control::RemoveOnDrop::directory(spill_dir.clone());
    let report = crate::control::run(
        threads,
        false,
        |_| {},
        should_cancel,
        |control| {
            let read = read(archive, query, control)?;
            let mut spill = Spill::new(spill_dir.clone(), 0);
            for (index, feature) in read.features.iter().enumerate() {
                if index % 4096 == 0 {
                    control.check()?;
                }
                spill.add(
                    (index as u64, 0),
                    ExportFeature {
                        layer: &feature.layer,
                        id: feature.id,
                        min_zoom: read.zoom,
                        max_zoom: read.zoom,
                        geometry: &feature.geometry,
                        properties: feature
                            .properties
                            .iter()
                            .map(|(key, value)| (key.as_str(), value.clone()))
                            .collect(),
                    },
                )?;
            }
            // Without geoparquet the spill is a stub whose result is ().
            #[cfg_attr(not(feature = "geoparquet"), allow(clippy::let_unit_value))]
            let spilled = spill.finish()?;
            let report = write(export, vec![spilled], &|| control.check())?;
            control.check()?;
            persist(export)?;
            Ok(report)
        },
    )?;
    guard.keep();
    Ok(report)
}

/// Where a tile's bytes come from.
enum Tiles {
    PmTiles {
        entries: Vec<(Entry, u32, u32)>,
        compression: u8,
    },
    MbTiles {
        /// (x, y in XYZ, tile_row as stored).
        tiles: Vec<(u32, u32, u32)>,
    },
}

fn read(
    archive: &Path,
    query: &FeatureQuery,
    control: &Control,
) -> Result<ArchiveFeatures, String> {
    let mbtiles = crate::OutputFormat::from_path(archive) == crate::OutputFormat::MbTiles;
    let (zoom, mlt, tiles) = if mbtiles {
        mbtiles_tiles(archive, query)?
    } else {
        pmtiles_tiles(archive, query)?
    };
    let count = match &tiles {
        Tiles::PmTiles { entries, .. } => entries.len(),
        Tiles::MbTiles { tiles } => tiles.len(),
    };
    control.set_total(count as u64);
    const CHUNK: usize = 16;
    let decode = |tile: Vec<u8>, x: u32, y: u32, out: &mut Vec<ArchiveFeature>| {
        let tile = if mlt {
            crate::mlt::to_mvt(&tile).map_err(|e| {
                format!(
                    "tile {zoom}/{x}/{y} of {} is malformed: {e}",
                    archive.display()
                )
            })?
        } else {
            tile
        };
        read_tile(&tile, zoom, x, y, query, out)
            .ok_or_else(|| format!("tile {zoom}/{x}/{y} of {} is malformed", archive.display()))
    };
    let parts: Vec<Vec<ArchiveFeature>> = match &tiles {
        Tiles::PmTiles {
            entries,
            compression,
        } => entries
            .par_chunks(CHUNK)
            .map_init(
                || ArchiveReader::open(archive),
                |reader, chunk| {
                    control.check()?;
                    let reader = reader.as_mut().map_err(|e| e.clone())?;
                    let mut out = Vec::new();
                    for (entry, x, y) in chunk {
                        let stored = reader.tile(entry)?;
                        let tile = crate::archive::decompress_tile(&stored, *compression)?;
                        decode(tile, *x, *y, &mut out)?;
                    }
                    control.add_done(chunk.len() as u64);
                    Ok(out)
                },
            )
            .collect::<Result<_, String>>()?,
        Tiles::MbTiles { tiles } => tiles
            .par_chunks(CHUNK)
            .map_init(
                || open_mbtiles(archive),
                |db, chunk| {
                    control.check()?;
                    let db = db.as_ref().map_err(|e| e.clone())?;
                    let mut out = Vec::new();
                    for &(x, y, row) in chunk {
                        let stored: Vec<u8> = db
                            .query_row(
                                "SELECT tile_data FROM tiles WHERE zoom_level = ?1 AND \
                                 tile_column = ?2 AND tile_row = ?3",
                                rusqlite::params![zoom, x, row],
                                |r| r.get(0),
                            )
                            .map_err(|e| format!("Failed to read tile {zoom}/{x}/{y}: {e}"))?;
                        decode(gunzip_if_needed(stored)?, x, y, &mut out)?;
                    }
                    control.add_done(chunk.len() as u64);
                    Ok(out)
                },
            )
            .collect::<Result<_, String>>()?,
    };
    control.check()?;
    Ok(ArchiveFeatures {
        zoom,
        tiles: count as u64,
        features: parts.into_iter().flatten().collect(),
    })
}

/// The longitude and latitude box of tile `x`, `y` at zoom `z`:
/// (west, south, east, north).
fn tile_box(z: u8, x: u32, y: u32) -> (f64, f64, f64, f64) {
    let corner = |x: u32, y: u32| tile_point(z, x, y, 1, 0.0, 0.0);
    let (west, north) = corner(x, y);
    let (east, south) = corner(x + 1, y + 1);
    (west, south, east, north)
}

fn wanted_tile(query: &FeatureQuery, z: u8, x: u32, y: u32) -> bool {
    query.bounds.is_none_or(|bounds| {
        let (west, south, east, north) = tile_box(z, x, y);
        bounds.meets(west, south, east, north)
    })
}

fn pmtiles_tiles(archive: &Path, query: &FeatureQuery) -> Result<(u8, bool, Tiles), String> {
    let mut reader = ArchiveReader::open(archive)?;
    let mlt = match reader.header.tile_type {
        1 => false,
        6 => true,
        _ => return Err(format!("{} holds no vector tiles", archive.display())),
    };
    let (min, max) = (reader.header.min_zoom, reader.header.max_zoom);
    let zoom = zoom_in(query.zoom, min, max, archive)?;
    let compression = reader.header.tile_compression;
    let mut entries = Vec::new();
    reader.visit_entries(|_, entry| {
        for id in entry.tile_id..entry.tile_id + u64::from(entry.run_length) {
            let coord = TileCoord::from(TileId::new(id).map_err(|e| e.to_string())?);
            if coord.z() == zoom && wanted_tile(query, zoom, coord.x(), coord.y()) {
                entries.push((entry, coord.x(), coord.y()));
            }
        }
        Ok(())
    })?;
    Ok((
        zoom,
        mlt,
        Tiles::PmTiles {
            entries,
            compression,
        },
    ))
}

fn zoom_in(zoom: Option<u8>, min: u8, max: u8, archive: &Path) -> Result<u8, String> {
    let zoom = zoom.unwrap_or(max);
    if !(min..=max).contains(&zoom) {
        return Err(format!(
            "{} holds zooms {min} to {max}, not {zoom}",
            archive.display()
        ));
    }
    Ok(zoom)
}

fn open_mbtiles(path: &Path) -> Result<rusqlite::Connection, String> {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("{} is not a readable MBTiles: {e}", path.display()))
}

fn mbtiles_tiles(archive: &Path, query: &FeatureQuery) -> Result<(u8, bool, Tiles), String> {
    let db = open_mbtiles(archive)?;
    let failed = |e: rusqlite::Error| format!("Failed to read {}: {e}", archive.display());
    let format: Option<String> = db
        .query_row(
            "SELECT value FROM metadata WHERE name = 'format'",
            [],
            |r| r.get(0),
        )
        .ok();
    let mlt = match format.as_deref() {
        Some("pbf") | None => false,
        Some("mlt") => true,
        Some(other) => {
            return Err(format!(
                "{} holds {other} tiles, not vector tiles",
                archive.display()
            ));
        }
    };
    let (min, max): (Option<u8>, Option<u8>) = db
        .query_row(
            "SELECT MIN(zoom_level), MAX(zoom_level) FROM tiles",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(failed)?;
    let (Some(min), Some(max)) = (min, max) else {
        return Err(format!("{} holds no tiles", archive.display()));
    };
    let zoom = zoom_in(query.zoom, min, max, archive)?;
    let mut statement = db
        .prepare(
            "SELECT tile_column, tile_row FROM tiles WHERE zoom_level = ?1 \
             ORDER BY tile_column, tile_row",
        )
        .map_err(failed)?;
    let rows = statement
        .query_map([zoom], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))
        .map_err(failed)?;
    let flip = (1u32 << zoom) - 1;
    let mut tiles = Vec::new();
    for row in rows {
        let (x, row) = row.map_err(failed)?;
        let y = flip.saturating_sub(row);
        if wanted_tile(query, zoom, x, y) {
            tiles.push((x, y, row));
        }
    }
    tiles.sort_by_key(|&(x, y, _)| {
        TileCoord::new(zoom, x, y).map_or(u64::MAX, |coord| TileId::from(coord).value())
    });
    Ok((zoom, mlt, Tiles::MbTiles { tiles }))
}

fn gunzip_if_needed(data: Vec<u8>) -> Result<Vec<u8>, String> {
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&data[..]), &mut out)
            .map_err(|e| format!("Failed to decompress a tile: {e}"))?;
        Ok(out)
    } else {
        Ok(data)
    }
}

/// Longitude and latitude of a point in tile units.
fn tile_point(z: u8, x: u32, y: u32, extent: u32, px: f64, py: f64) -> (f64, f64) {
    let n = 2f64.powi(i32::from(z));
    let fx = (f64::from(x) + px / f64::from(extent)) / n;
    let fy = (f64::from(y) + py / f64::from(extent)) / n;
    let lon = fx * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * fy))
        .sinh()
        .atan()
        .to_degrees();
    (lon, lat)
}

/// Reads the features of one MVT tile, or None if it is malformed.
fn read_tile(
    tile: &[u8],
    z: u8,
    x: u32,
    y: u32,
    query: &FeatureQuery,
    out: &mut Vec<ArchiveFeature>,
) -> Option<()> {
    let reader = MvtReaderRef::new(tile).ok()?;
    for layer in reader.layers() {
        let name = layer.name();
        if !query.layers.is_empty() && !query.layers.iter().any(|l| l == name) {
            continue;
        }
        let extent = layer.extent();
        if extent == 0 {
            return None;
        }
        let square = Square {
            size: f64::from(extent),
        };
        let project = |[px, py]: P| {
            let (lon, lat) = tile_point(z, x, y, extent, px, py);
            Coord { x: lon, y: lat }
        };
        for feature in layer.features() {
            let parts = parts(feature.geometry_commands())?;
            let geometry = match feature.geom_type_value() {
                Some(1) => points(parts, query.clip.then_some(square), &project),
                Some(2) => lines(parts, query.clip.then_some(square), &project),
                Some(3) => polygons(parts, query.clip.then_some(square), &project),
                _ => None,
            };
            let Some(geometry) = geometry else {
                continue;
            };
            let mut properties = Vec::new();
            for property in feature.properties() {
                let (key, value) = property.ok()?;
                let value = match value {
                    MvtValueRef::Null => continue,
                    MvtValueRef::String(text) => PropertyValue::String(text.to_string()),
                    MvtValueRef::Bool(v) => PropertyValue::Bool(v),
                    MvtValueRef::Int(v) | MvtValueRef::SInt(v) => PropertyValue::Int(v),
                    MvtValueRef::UInt(v) => match i64::try_from(v) {
                        Ok(v) => PropertyValue::Int(v),
                        Err(_) => PropertyValue::Float(v as f64),
                    },
                    MvtValueRef::Float(v) => PropertyValue::Float(f64::from(v)),
                    MvtValueRef::Double(v) => PropertyValue::Float(v),
                };
                properties.push((key.to_string(), value));
            }
            out.push(ArchiveFeature {
                layer: name.to_string(),
                id: feature.id().filter(|&id| id != 0),
                zoom: z,
                tile_x: x,
                tile_y: y,
                geometry,
                properties,
            });
        }
    }
    Some(())
}

/// A geometry's parts in tile units, each with whether it was closed.
fn parts(mut commands: impl Iterator<Item = u32>) -> Option<Vec<(Vec<P>, bool)>> {
    let unzigzag = |value: u32| (value >> 1) as i32 ^ -((value & 1) as i32);
    let (mut x, mut y) = (0_i32, 0_i32);
    let mut parts: Vec<(Vec<P>, bool)> = Vec::new();
    while let Some(command) = commands.next() {
        let count = command >> 3;
        match command & 7 {
            1 => {
                for _ in 0..count {
                    x = x.wrapping_add(unzigzag(commands.next()?));
                    y = y.wrapping_add(unzigzag(commands.next()?));
                    parts.push((vec![[f64::from(x), f64::from(y)]], false));
                }
            }
            2 => {
                let (part, _) = parts.last_mut()?;
                for _ in 0..count {
                    x = x.wrapping_add(unzigzag(commands.next()?));
                    y = y.wrapping_add(unzigzag(commands.next()?));
                    part.push([f64::from(x), f64::from(y)]);
                }
            }
            7 => {
                let (part, closed) = parts.last_mut()?;
                if let Some(&first) = part.first() {
                    part.push(first);
                }
                *closed = true;
            }
            _ => return None,
        }
    }
    Some(parts)
}

fn line_string(points: &[P], project: &impl Fn(P) -> Coord<f64>) -> LineString<f64> {
    LineString(points.iter().map(|&p| project(p)).collect())
}

fn points(
    parts: Vec<(Vec<P>, bool)>,
    clip: Option<Square>,
    project: &impl Fn(P) -> Coord<f64>,
) -> Option<Geometry<f64>> {
    let mut kept: Vec<geo_types::Point<f64>> = parts
        .into_iter()
        .flat_map(|(part, _)| part)
        .filter(|&p| clip.is_none_or(|square| square.owns(p)))
        .map(|p| project(p).into())
        .collect();
    match kept.len() {
        0 => None,
        1 => kept.pop().map(Geometry::Point),
        _ => Some(Geometry::MultiPoint(MultiPoint(kept))),
    }
}

fn lines(
    parts: Vec<(Vec<P>, bool)>,
    clip: Option<Square>,
    project: &impl Fn(P) -> Coord<f64>,
) -> Option<Geometry<f64>> {
    let mut kept: Vec<LineString<f64>> = Vec::new();
    for (part, _) in parts {
        if part.len() < 2 {
            continue;
        }
        match clip {
            Some(square) => kept.extend(
                square
                    .line(&part)
                    .iter()
                    .map(|piece| line_string(piece, project)),
            ),
            None => kept.push(line_string(&part, project)),
        }
    }
    match kept.len() {
        0 => None,
        1 => kept.pop().map(Geometry::LineString),
        _ => Some(Geometry::MultiLineString(MultiLineString(kept))),
    }
}

/// Polygons from rings: an exterior ring (positive area in tile units)
/// starts a polygon, and the rings after it with negative area are its
/// holes.
fn polygons(
    parts: Vec<(Vec<P>, bool)>,
    clip: Option<Square>,
    project: &impl Fn(P) -> Coord<f64>,
) -> Option<Geometry<f64>> {
    let mut grouped: Vec<(Vec<P>, Vec<Vec<P>>)> = Vec::new();
    for (ring, _) in parts {
        if ring.len() < 4 {
            continue;
        }
        let area = signed_area(&ring);
        if area > 0.0 {
            grouped.push((ring, Vec::new()));
        } else if area < 0.0
            && let Some((_, holes)) = grouped.last_mut()
        {
            holes.push(ring);
        }
    }
    let mut kept: Vec<Polygon<f64>> = Vec::new();
    for (exterior, holes) in grouped {
        let (exterior, holes) = match clip {
            Some(square) => {
                let Some(exterior) = square.ring(&exterior) else {
                    continue;
                };
                (
                    exterior,
                    holes.iter().filter_map(|h| square.ring(h)).collect(),
                )
            }
            None => (exterior, holes),
        };
        kept.push(Polygon::new(
            line_string(&exterior, project),
            holes.iter().map(|h| line_string(h, project)).collect(),
        ));
    }
    match kept.len() {
        0 => None,
        1 => kept.pop().map(Geometry::Polygon),
        _ => Some(Geometry::MultiPolygon(MultiPolygon(kept))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_points_and_boxes_are_in_degrees() {
        let (lon, lat) = tile_point(0, 0, 0, 4096, 2048.0, 2048.0);
        assert!(lon.abs() < 1e-9 && lat.abs() < 1e-9);
        let (west, south, east, north) = tile_box(1, 1, 0);
        assert_eq!((west, east), (0.0, 180.0));
        assert!(south.abs() < 1e-9 && (north - 85.0511).abs() < 1e-3);
    }

    #[test]
    fn closed_parts_become_polygons_with_holes() {
        let ring = |points: &[[f64; 2]]| (points.to_vec(), true);
        let parts = vec![
            ring(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]]),
            ring(&[[2., 2.], [2., 4.], [4., 4.], [4., 2.], [2., 2.]]),
            ring(&[[20., 20.], [30., 20.], [30., 30.], [20., 20.]]),
        ];
        let identity = |[x, y]: P| Coord { x, y };
        let Some(Geometry::MultiPolygon(polygons)) = polygons(parts, None, &identity) else {
            panic!("a multipolygon")
        };
        assert_eq!(polygons.0.len(), 2);
        assert_eq!(polygons.0[0].interiors().len(), 1);
    }
}
