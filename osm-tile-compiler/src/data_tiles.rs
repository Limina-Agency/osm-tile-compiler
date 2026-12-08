//! Vector tiles from data layers alone: the features of GeoJSON, CSV,
//! Shapefile, GeoPackage, FlatGeobuf or GeoParquet files tiled into a
//! PMTiles or MBTiles archive of MVT or MLT tiles, with no OSM extract and
//! no supplemental datasets ([`run_compile_data_layers`], the CLI's
//! `data-tiles`).
//!
//! Each [`DataLayer`] is read as `compile --data` reads it (the same readers,
//! reprojection, zooms and attribute selection), then tiled here: lines and
//! polygons are simplified per zoom with the compiler's generalization (0.1
//! pixel below the highest zoom, 1/16 pixel at it), lines and polygons
//! under a pixel are dropped below the highest zoom, and everything is
//! clipped to each tile with a 4 pixel buffer. Features are not merged or
//! thinned, and keep the order they have in their file.
//!
//! The archive has no OpenStreetMap content, so its attribution is only the
//! data layers' own credits (and `attribution` if given): no OpenMapTiles
//! or OpenStreetMap credit is added.

use crate::coordinate_groups::{WorldGeometry, WorldPoint, WorldRingGroup, lng_lat_to_world};
use crate::generalization::{GeometryPolicy, generalize_world_geometry_with_policy};
use crate::output::{ArchiveSpec, ArchiveTarget, OutputFormat, PartialArchive};
use crate::tile_geometry::{TileGeometry, TilePoint, TileRingGroup};
use crate::tile_slicer::{
    WorldRect, clip_polyline_segments_to_rect, clip_prepared_polygon_groups_to_rect,
    prepare_polygon_groups, segments_in_x_range,
};
use crate::tile_stats::{TILE_WARNING_BYTES, TileStats, TileStatsBuilder};
use crate::{
    ArchiveCenter, CompileBounds, CompileError, DataLayer, DataLayerReport, TileCompression,
    TileFormat, ZoomRange,
};
use fast_mvt::{MvtLayerBuilder, MvtValueRef};
use geo_types::Geometry;
use pmtiles::{TileCoord, TileId};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

/// The buffer around each tile that features are clipped to, in pixels of
/// a 256 pixel tile, as the profile's layers default to.
const BUFFER_PIXELS: f64 = 4.0;
/// The latitude limit of Web Mercator tiles.
const MAX_LATITUDE: f64 = 85.051_128_779_806_59;
/// Features tiled between checks of the cancel callback.
const CHUNK: usize = 2048;

/// What [`run_compile_data_layers`] tiles, and where it writes the archive.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CompileDataLayersRequest {
    /// The layers, at least one. Several may share a layer name; their
    /// features then go into one tile layer, in the order given.
    pub data_layers: Vec<DataLayer>,
    /// The archive: MBTiles when the extension is `.mbtiles`, else
    /// PMTiles. It must not exist yet.
    pub output: PathBuf,
    /// How the tiles are encoded [default: MVT].
    #[serde(default)]
    pub tile_format: TileFormat,
    /// The lowest zoom written [default: 0].
    #[serde(default)]
    pub min_zoom: Option<u8>,
    /// The highest zoom written [default: 14].
    #[serde(default)]
    pub max_zoom: Option<u8>,
    /// Only the features meeting this box, and only the tiles meeting it,
    /// are written [default: every feature, and the archive's bounds are
    /// their extent].
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// The metadata's `name` [default: the layer names].
    #[serde(default)]
    pub name: Option<String>,
    /// The metadata's `description` [default: one naming the layers].
    #[serde(default)]
    pub description: Option<String>,
    /// The metadata's `attribution`, before the layers' own credits
    /// [default: only the layers' credits].
    #[serde(default)]
    pub attribution: Option<String>,
}

impl CompileDataLayersRequest {
    /// `data_layers` into `output` at zooms 0 to 14 as MVT.
    pub fn new(data_layers: Vec<DataLayer>, output: impl Into<PathBuf>) -> Self {
        Self {
            data_layers,
            output: output.into(),
            tile_format: TileFormat::Mvt,
            min_zoom: None,
            max_zoom: None,
            bounds: None,
            name: None,
            description: None,
            attribution: None,
        }
    }

    /// The zooms written.
    pub fn zoom(&self) -> Result<ZoomRange, CompileError> {
        let min = self.min_zoom.unwrap_or(0);
        let max = self.max_zoom.unwrap_or(14);
        ZoomRange::new(min, max).map_err(|_| {
            CompileError::InvalidRequest(format!(
                "zooms must satisfy 0 <= min zoom <= max zoom <= {}, got {min} and {max}",
                ZoomRange::LIMIT
            ))
        })
    }

    /// Checks what can be checked without reading the data.
    pub fn validate(&self) -> Result<(), CompileError> {
        let invalid = |message: String| Err(CompileError::InvalidRequest(message));
        if self.data_layers.is_empty() {
            return invalid("give at least one data layer".into());
        }
        let zoom = self.zoom()?;
        for layer in &self.data_layers {
            layer.validate(zoom)?;
        }
        if let Some(b) = self.bounds {
            let finite = [b.north, b.south, b.east, b.west]
                .iter()
                .all(|v| v.is_finite());
            if !finite || b.south >= b.north || b.west == b.east {
                return invalid(format!(
                    "bounds must be finite with south below north and west different from \
                     east, got west {} south {} east {} north {}",
                    b.west, b.south, b.east, b.north
                ));
            }
        }
        if self.output.exists() {
            return invalid(format!(
                "refusing to replace existing archive {}",
                self.output.display()
            ));
        }
        Ok(())
    }
}

/// What [`run_compile_data_layers`] wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CompileDataLayersReport {
    pub output: PathBuf,
    /// `pmtiles` or `mbtiles`.
    pub format: &'static str,
    pub tile_format: TileFormat,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// The bounds the archive declares.
    pub bounds: CompileBounds,
    /// The tile layers, in the order the metadata lists them.
    pub layers: Vec<String>,
    /// Tiles written.
    pub tiles: u64,
    /// The archive's size.
    pub bytes: u64,
    /// What each data layer read, in the request's order.
    pub data_layers: Vec<DataLayerReport>,
    /// Sizes of the tiles per zoom and layer, and the largest tiles.
    pub tile_stats: TileStats,
    /// Problems that did not stop the run, such as a layer with no features.
    pub warnings: Vec<String>,
    pub seconds: f64,
}

/// One feature read, ready to tile.
pub(crate) struct Item {
    /// Its tile layer, an index into the declared layers.
    pub layer: usize,
    pub id: u64,
    pub geometry: Geometry<f64>,
    pub attributes: Vec<(String, serde_json::Value)>,
    pub min_zoom: u8,
    pub max_zoom: u8,
}

/// A tile layer of the archive and what its features hold.
#[derive(Default)]
pub(crate) struct LayerInfo {
    pub name: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Attribute names and their types, as the metadata lists them.
    pub fields: BTreeMap<String, &'static str>,
}

/// A piece of a feature in one tile: (tile id, index of its [`Item`],
/// geometry).
pub(crate) type Piece = (u64, usize, TileGeometry);

/// What [`read_data_layers`] read: the tile layers in the order the
/// request first names them, every feature, and what each data layer read.
pub(crate) struct ReadData {
    pub layers: Vec<LayerInfo>,
    pub items: Vec<Item>,
    pub reports: Vec<DataLayerReport>,
    /// West, south, east, north of every feature read.
    pub extent: Option<[f64; 4]>,
    /// Data layers with no features.
    pub warnings: Vec<String>,
}

const STAGE_READ: &str = "read_data_layers";
const STAGE_WRITE: &str = "write_tiles";

/// Tiles `request`'s data layers into one archive. Progress goes to
/// `progress` as (stage, message, fraction): `read_data_layers` while the
/// files are read, `write_tiles` while each zoom is tiled and written.
/// When `cancelled` returns true the run stops with
/// [`CompileError::Cancelled`] and leaves no archive.
pub fn run_compile_data_layers(
    request: &CompileDataLayersRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<CompileDataLayersReport, CompileError> {
    let start = Instant::now();
    request.validate()?;
    let zoom = request.zoom()?;
    let bounds = request.bounds.map(CompileBounds::normalized);
    let ReadData {
        layers,
        items,
        reports,
        extent,
        mut warnings,
    } = read_data_layers(&request.data_layers, zoom, bounds, progress, cancelled)?;
    if items.is_empty() {
        return Err(CompileError::InvalidRequest(format!(
            "the data layers have no features{} to tile",
            if bounds.is_some() {
                " within the bounds"
            } else {
                ""
            }
        )));
    }
    let declared_bounds = match bounds {
        Some(b) => b,
        None => extent_bounds(extent.expect("features were read")),
    };
    let center = ArchiveCenter::new(
        declared_bounds.center_longitude(),
        declared_bounds.center_latitude(),
        declared_bounds.fit_zoom().clamp(zoom.min(), zoom.max()),
    );
    let metadata = metadata(request, &layers, &reports, zoom).to_string();
    let format = OutputFormat::from_path(&request.output);
    let spec = ArchiveSpec {
        bounds: &declared_bounds,
        center,
        metadata_json: &metadata,
        min_zoom: zoom.min(),
        max_zoom: zoom.max(),
        tile_format: request.tile_format,
        tile_compression: TileCompression::Gzip,
    };
    if let Some(parent) = request.output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| CompileError::other(e.to_string()))?;
    }
    let partial = PartialArchive::create(&request.output, format).map_err(CompileError::other)?;
    let mut stats = TileStatsBuilder::new(TILE_WARNING_BYTES);
    {
        let mut writer = partial.open_writer(&spec).map_err(CompileError::other)?;
        for z in zoom.min()..=zoom.max() {
            if cancelled() {
                return Err(CompileError::Cancelled);
            }
            let span = f64::from(zoom.max() - zoom.min() + 1);
            progress(
                STAGE_WRITE,
                &format!("Tiling zoom {z}"),
                Some(f64::from(z - zoom.min()) / span),
            );
            let pieces = tile_zoom(&items, z, z == zoom.max(), declared_bounds, cancelled)?;
            let tiles = by_tile(&pieces);
            if cancelled() {
                return Err(CompileError::Cancelled);
            }
            let encoded = tiles
                .par_iter()
                .map(|pieces| encode_tile(pieces, &items, &layers, request.tile_format))
                .collect::<Result<Vec<_>, String>>()
                .map_err(CompileError::other)?;
            for (pieces, encoded) in tiles.iter().zip(encoded) {
                let Some((bytes, sizes)) = encoded else {
                    continue;
                };
                let tile_id = pieces[0].0;
                writer
                    .write_tile(tile_id, &bytes)
                    .map_err(CompileError::other)?;
                let sizes = sizes
                    .iter()
                    .map(|(name, size)| (name.as_str(), *size))
                    .collect::<Vec<_>>();
                stats.add(tile_id, bytes.len() as u64, &sizes);
            }
        }
        if cancelled() {
            return Err(CompileError::Cancelled);
        }
        progress(STAGE_WRITE, "Finishing the archive", Some(1.0));
        writer.finalize().map_err(CompileError::other)?;
    }
    partial
        .persist(&request.output)
        .map_err(CompileError::other)?;
    let tile_stats = stats.finish();
    warnings.extend(tile_stats.warning());
    Ok(CompileDataLayersReport {
        bytes: std::fs::metadata(&request.output).map_or(0, |m| m.len()),
        output: request.output.clone(),
        format: format.id(),
        tile_format: request.tile_format,
        min_zoom: zoom.min(),
        max_zoom: zoom.max(),
        bounds: declared_bounds.archive_bounds(),
        layers: layers.iter().map(|l| l.name.clone()).collect(),
        tiles: tile_stats.tiles(),
        data_layers: reports,
        tile_stats,
        warnings,
        seconds: start.elapsed().as_secs_f64(),
    })
}

/// Reads `data_layers` as `data-tiles` and `compile --data` read them: each
/// within `bounds` (and a tile of its highest zoom around them) when given,
/// its attributes selected and renamed, at its zooms within `zoom`. Progress
/// goes to `progress` under the `read_data_layers` stage.
pub(crate) fn read_data_layers(
    data_layers: &[DataLayer],
    zoom: ZoomRange,
    bounds: Option<CompileBounds>,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<ReadData, CompileError> {
    let mut warnings = Vec::new();
    // The tile layers, in the order the request first names them.
    let mut layers: Vec<LayerInfo> = Vec::new();
    for data in data_layers {
        let (min, max) = data.zoom_range(zoom);
        match layers.iter_mut().find(|l| l.name == data.layer.as_str()) {
            Some(layer) => {
                layer.min_zoom = layer.min_zoom.min(min);
                layer.max_zoom = layer.max_zoom.max(max);
            }
            None => layers.push(LayerInfo {
                name: data.layer.as_str().to_owned(),
                min_zoom: min,
                max_zoom: max,
                fields: BTreeMap::new(),
            }),
        }
    }

    let mut items = Vec::new();
    let mut reports = Vec::new();
    let mut extent: Option<[f64; 4]> = None;
    let count = data_layers.len();
    for (index, data) in data_layers.iter().enumerate() {
        let message = format!(
            "Reading data layer {} from {}",
            data.layer,
            data.source.path.display()
        );
        progress(STAGE_READ, &message, Some(index as f64 / count as f64));
        let layer = layers
            .iter()
            .position(|l| l.name == data.layer.as_str())
            .expect("every data layer is declared");
        let (min_zoom, max_zoom) = data.zoom_range(zoom);
        let read_bounds = bounds.map(|b| read_bounds(b, max_zoom));
        let mut seen = 0u64;
        let read = data.source.read_inner(read_bounds, &mut |feature| {
            seen += 1;
            if seen.is_multiple_of(4096) && cancelled() {
                return Err(crate::control::CANCELLED.into());
            }
            let attributes = data
                .tile_attributes(feature.properties)
                .into_iter()
                .collect::<Vec<_>>();
            let fields = &mut layers[layer].fields;
            for (key, value) in &attributes {
                let kind = match value {
                    serde_json::Value::Bool(_) => "Boolean",
                    serde_json::Value::Number(_) => "Number",
                    _ => "String",
                };
                let entry = fields.entry(key.clone()).or_insert(kind);
                if *entry != kind {
                    *entry = "String";
                }
            }
            if let Some(rect) = geo::BoundingRect::bounding_rect(&feature.geometry) {
                let e = extent.get_or_insert([f64::MAX, f64::MAX, f64::MIN, f64::MIN]);
                e[0] = e[0].min(rect.min().x);
                e[1] = e[1].min(rect.min().y);
                e[2] = e[2].max(rect.max().x);
                e[3] = e[3].max(rect.max().y);
            }
            items.push(Item {
                layer,
                id: feature.id,
                geometry: feature.geometry,
                attributes,
                min_zoom,
                max_zoom,
            });
            Ok(())
        });
        let read = match read {
            Ok(read) => read,
            Err(_) if cancelled() => return Err(CompileError::Cancelled),
            Err(message) => {
                return Err(CompileError::Failed {
                    stage: Some(crate::CompileStage::ReadSources),
                    message,
                });
            }
        };
        if read.features == 0 {
            warnings.push(format!(
                "data layer {} has no features{} ({} outside, {} without geometry)",
                data.layer,
                if bounds.is_some() {
                    " within the bounds"
                } else {
                    ""
                },
                read.outside_bounds,
                read.without_geometry
            ));
        }
        let format = data.source.resolved_format()?;
        reports.push(DataLayerReport {
            layer: data.layer.as_str().to_owned(),
            file: data
                .source
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            format: format.id().to_owned(),
            read,
        });
    }
    progress(STAGE_READ, "Read the data layers", Some(1.0));
    Ok(ReadData {
        layers,
        items,
        reports,
        extent,
        warnings,
    })
}

/// The bounds of an extent (west, south, east, north), within Web
/// Mercator's latitudes.
pub(crate) fn extent_bounds([west, south, east, north]: [f64; 4]) -> CompileBounds {
    CompileBounds::new(
        north.min(MAX_LATITUDE),
        south.max(-MAX_LATITUDE),
        east.min(180.0),
        west.max(-180.0),
    )
}

/// The pieces of `items` at zoom `z` (`top` when it is the highest zoom
/// written), within `bounds`, sorted by tile, then layer, then the
/// features' order in the request.
pub(crate) fn tile_zoom(
    items: &[Item],
    z: u8,
    top: bool,
    bounds: CompileBounds,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Piece>, CompileError> {
    let mut pieces: Vec<Piece> = Vec::new();
    let candidates = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.min_zoom <= z && z <= item.max_zoom)
        .collect::<Vec<_>>();
    for chunk in candidates.chunks(CHUNK) {
        if cancelled() {
            return Err(CompileError::Cancelled);
        }
        let tiled = chunk
            .par_iter()
            .map(|(index, item)| {
                // Only tiles meeting the declared bounds: a tile that only
                // the buffer reaches lies outside them.
                tile_feature(&item.geometry, z, top, Some(bounds))
                    .into_iter()
                    .map(|(tile_id, geometry)| (tile_id, *index, geometry))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        pieces.extend(tiled.into_iter().flatten());
    }
    pieces.sort_by_key(|&(tile_id, index, _)| (tile_id, items[index].layer, index));
    Ok(pieces)
}

/// Sorted pieces split into runs of one tile each.
pub(crate) fn by_tile(pieces: &[Piece]) -> Vec<&[Piece]> {
    let mut tiles = Vec::new();
    let mut at = 0;
    while at < pieces.len() {
        let tile_id = pieces[at].0;
        let end = at + pieces[at..].partition_point(|p| p.0 == tile_id);
        tiles.push(&pieces[at..end]);
        at = end;
    }
    tiles
}

/// The box features are read in: `bounds` and a tile of the layer's
/// highest zoom around it, so that the tiles at the edge get every feature
/// that reaches into them.
fn read_bounds(bounds: CompileBounds, max_zoom: u8) -> CompileBounds {
    let margin = 360.0 / f64::from(1u32 << max_zoom);
    if bounds.wraps() || bounds.width() + 2.0 * margin >= 360.0 {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            180.0,
            -180.0,
        )
    } else {
        CompileBounds::new(
            (bounds.north + margin).min(90.0),
            (bounds.south - margin).max(-90.0),
            bounds.east + margin,
            bounds.west - margin,
        )
        .normalized()
    }
}

/// The archive's metadata: TileJSON-like, with `vector_layers` and
/// `data_layers`.
fn metadata(
    request: &CompileDataLayersRequest,
    layers: &[LayerInfo],
    reports: &[DataLayerReport],
    zoom: ZoomRange,
) -> serde_json::Value {
    let names = layers
        .iter()
        .map(|l| l.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut credits: Vec<&str> = Vec::new();
    for credit in request
        .attribution
        .as_deref()
        .into_iter()
        .chain(
            request
                .data_layers
                .iter()
                .filter_map(|d| d.attribution.as_deref()),
        )
        .filter(|credit| !credit.is_empty())
    {
        if !credits.contains(&credit) {
            credits.push(credit);
        }
    }
    let vector_layers = layers
        .iter()
        .map(|layer| {
            serde_json::json!({
                "id": layer.name,
                "minzoom": layer.min_zoom,
                "maxzoom": layer.max_zoom,
                "fields": layer.fields,
            })
        })
        .collect::<Vec<_>>();
    let data_layers = reports
        .iter()
        .map(|report| {
            serde_json::json!({
                "id": report.layer,
                "file": report.file,
                "format": report.format,
                "features": report.read.features,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "name": request.name.clone().unwrap_or_else(|| names.clone()),
        "description": request
            .description
            .clone()
            .unwrap_or_else(|| format!("Data layers: {names}")),
        "attribution": credits.join(" "),
        "type": "overlay",
        "format": request.tile_format.metadata_format(),
        "minzoom": zoom.min(),
        "maxzoom": zoom.max(),
        "generator": crate::omt::GENERATOR,
        "vector_layers": vector_layers,
        "data_layers": data_layers,
    })
}

/// A geometry in world tile coordinates at zoom `z`.
fn world_geometry(geometry: &Geometry<f64>, z: u8) -> Option<WorldGeometry> {
    let point =
        |c: geo_types::Coord<f64>| lng_lat_to_world(c.x, c.y.clamp(-MAX_LATITUDE, MAX_LATITUDE), z);
    let line = |l: &geo_types::LineString<f64>| l.0.iter().map(|&c| point(c)).collect::<Vec<_>>();
    let ring = |l: &geo_types::LineString<f64>| {
        let mut ring = line(l);
        if let Some(&first) = ring.first()
            && ring.last() != Some(&first)
        {
            ring.push(first);
        }
        ring
    };
    let polygon = |p: &geo_types::Polygon<f64>| WorldRingGroup {
        exterior: ring(p.exterior()),
        holes: p.interiors().iter().map(ring).collect(),
    };
    Some(match geometry {
        Geometry::Point(p) => WorldGeometry::Point(vec![point(p.0)]),
        Geometry::MultiPoint(points) => {
            WorldGeometry::Point(points.0.iter().map(|p| point(p.0)).collect())
        }
        Geometry::LineString(l) => WorldGeometry::Line(vec![line(l)]),
        Geometry::MultiLineString(lines) => WorldGeometry::Line(lines.0.iter().map(line).collect()),
        Geometry::Polygon(p) => WorldGeometry::Polygon(vec![polygon(p)]),
        Geometry::MultiPolygon(polygons) => {
            WorldGeometry::Polygon(polygons.0.iter().map(polygon).collect())
        }
        _ => return None,
    })
}

fn floor_i32(v: f64) -> i32 {
    v.floor().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// A world point in the coordinates of tile `x`, `y` at extent 4096.
fn tile_point(p: WorldPoint, x: i32, y: i32) -> TilePoint {
    TilePoint::new(
        floor_i32((p.x - f64::from(x)) * 4096.0 + 0.5),
        floor_i32((p.y - f64::from(y)) * 4096.0 + 0.5),
    )
}

/// A ring snapped to the tile grid, closed, wound as `outer` asks, or
/// `None` when nothing of it is left.
fn snap_ring(ring: &[WorldPoint], x: i32, y: i32, outer: bool) -> Option<Vec<TilePoint>> {
    let mut ring = ring
        .iter()
        .map(|p| tile_point(*p, x, y))
        .collect::<Vec<_>>();
    ring.dedup();
    if ring.first() != ring.last() {
        ring.push(*ring.first()?);
    }
    if ring.len() < 4 {
        return None;
    }
    let area = ring
        .windows(2)
        .map(|p| i64::from(p[0].x) * i64::from(p[1].y) - i64::from(p[1].x) * i64::from(p[0].y))
        .sum::<i64>();
    if area == 0 {
        return None;
    }
    if (area > 0) != outer {
        ring.reverse();
    }
    Some(ring)
}

fn bounds_of(points: impl Iterator<Item = WorldPoint>) -> Option<(f64, f64, f64, f64)> {
    points.fold(None, |b, p| {
        Some(match b {
            None => (p.x, p.y, p.x, p.y),
            Some((x0, y0, x1, y1)) => (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y)),
        })
    })
}

/// The pieces of one feature at zoom `z`, as (tile id, geometry): the
/// feature simplified for the zoom and clipped to each tile it reaches,
/// buffer included, within `bounds` when given.
fn tile_feature(
    geometry: &Geometry<f64>,
    z: u8,
    top: bool,
    bounds: Option<CompileBounds>,
) -> Vec<(u64, TileGeometry)> {
    let mut out = Vec::new();
    let Some(world) = world_geometry(geometry, z) else {
        return out;
    };
    let (tolerance, size) = if top { (0.0625, 0.0625) } else { (0.1, 1.0) };
    let policy = GeometryPolicy {
        simplification_tolerance: tolerance * 16.0,
        min_line_length: size * 16.0,
        min_polygon_area: (size * 16.0_f64).powi(2),
        min_hole_area_world: (size / 256.0_f64).powi(2),
    };
    let Some(world) = generalize_world_geometry_with_policy(policy, world).geometry else {
        return out;
    };
    let points: Box<dyn Iterator<Item = WorldPoint> + '_> = match &world {
        WorldGeometry::Point(points) => Box::new(points.iter().copied()),
        WorldGeometry::Line(lines) => Box::new(lines.iter().flatten().copied()),
        WorldGeometry::Polygon(groups) => {
            Box::new(groups.iter().flat_map(|g| g.exterior.iter().copied()))
        }
    };
    let Some((left, top_y, right, bottom)) = bounds_of(points) else {
        return out;
    };
    let buffer = BUFFER_PIXELS / 256.0;
    let last = (1_i32 << z) - 1;
    let min_x = (floor_i32(left - buffer)).max(0);
    let max_x = (floor_i32(right + buffer)).min(last);
    let mut min_y = (floor_i32(top_y - buffer)).max(0);
    let mut max_y = (floor_i32(bottom + buffer)).min(last);
    // The columns and rows of the bounds, when given.
    let mut columns = vec![(min_x, max_x)];
    if let Some(b) = bounds {
        columns = b
            .tile_columns(z)
            .map(|(first, end)| (first.max(min_x), end.min(max_x)))
            .filter(|(first, end)| first <= end)
            .collect();
        let row = |latitude: f64| {
            floor_i32(lng_lat_to_world(0.0, latitude.clamp(-MAX_LATITUDE, MAX_LATITUDE), z).y)
                .clamp(0, last)
        };
        min_y = min_y.max(row(b.north));
        max_y = max_y.min(row(b.south));
    }
    if min_y > max_y {
        return out;
    }
    let id = |x: i32, y: i32| {
        TileCoord::new(z, x as u32, y as u32)
            .map(|coord| TileId::from(coord).value())
            .ok()
    };
    let prepared = match &world {
        WorldGeometry::Polygon(groups) => Some(prepare_polygon_groups(groups)),
        _ => None,
    };
    for x in columns.into_iter().flat_map(|(first, end)| first..=end) {
        let (column_min, column_max) = (f64::from(x) - buffer, f64::from(x) + 1.0 + buffer);
        match &world {
            WorldGeometry::Point(points) => {
                for y in min_y..=max_y {
                    let rect = rect(x, y, buffer);
                    let inside = points
                        .iter()
                        .filter(|p| {
                            p.x >= rect.min_x
                                && p.x <= rect.max_x
                                && p.y >= rect.min_y
                                && p.y <= rect.max_y
                        })
                        .map(|p| tile_point(*p, x, y))
                        .collect::<Vec<_>>();
                    if let (false, Some(id)) = (inside.is_empty(), id(x, y)) {
                        out.push((id, TileGeometry::Point(inside)));
                    }
                }
            }
            WorldGeometry::Line(lines) => {
                let segments = lines
                    .iter()
                    .map(|line| segments_in_x_range(line, column_min, column_max))
                    .collect::<Vec<_>>();
                if segments.iter().all(Vec::is_empty) {
                    continue;
                }
                for y in min_y..=max_y {
                    let rect = rect(x, y, buffer);
                    let paths = lines
                        .iter()
                        .zip(&segments)
                        .flat_map(|(line, segments)| {
                            clip_polyline_segments_to_rect(line, segments, rect, f64::from(x))
                        })
                        .map(|line| {
                            let mut path = line
                                .into_iter()
                                // X is already local to the column.
                                .map(|p| tile_point(p, 0, y))
                                .collect::<Vec<_>>();
                            path.dedup();
                            path
                        })
                        .filter(|path| path.len() > 1)
                        .collect::<Vec<_>>();
                    if let (false, Some(id)) = (paths.is_empty(), id(x, y)) {
                        out.push((
                            id,
                            TileGeometry::Line {
                                scale_exp: 0,
                                paths,
                            },
                        ));
                    }
                }
            }
            WorldGeometry::Polygon(_) => {
                let prepared = prepared.as_ref().expect("prepared for polygons");
                // The column's stripe first, so each tile clips only that.
                let stripe = clip_prepared_polygon_groups_to_rect(
                    prepared,
                    WorldRect {
                        min_x: column_min,
                        max_x: column_max,
                        min_y: f64::from(min_y) - buffer,
                        max_y: f64::from(max_y) + 1.0 + buffer,
                    },
                );
                if stripe.is_empty() {
                    continue;
                }
                let stripe_bounds = stripe
                    .iter()
                    .map(|g| bounds_of(g.exterior.iter().copied()))
                    .collect::<Vec<_>>();
                let stripe = prepare_polygon_groups(&stripe);
                for y in min_y..=max_y {
                    let rect = rect(x, y, buffer);
                    if stripe_bounds
                        .iter()
                        .all(|b| b.is_none_or(|(_, y0, _, y1)| y1 < rect.min_y || y0 > rect.max_y))
                    {
                        continue;
                    }
                    let groups = clip_prepared_polygon_groups_to_rect(&stripe, rect)
                        .into_iter()
                        .filter_map(|group| {
                            Some(TileRingGroup {
                                exterior: snap_ring(&group.exterior, x, y, true)?,
                                holes: group
                                    .holes
                                    .iter()
                                    .filter_map(|hole| snap_ring(hole, x, y, false))
                                    .collect(),
                            })
                        })
                        .collect::<Vec<_>>();
                    if let (false, Some(id)) = (groups.is_empty(), id(x, y)) {
                        out.push((id, TileGeometry::Polygon(groups)));
                    }
                }
            }
        }
    }
    out
}

fn rect(x: i32, y: i32, buffer: f64) -> WorldRect {
    WorldRect {
        min_x: f64::from(x) - buffer,
        max_x: f64::from(x) + 1.0 + buffer,
        min_y: f64::from(y) - buffer,
        max_y: f64::from(y) + 1.0 + buffer,
    }
}

/// An attribute value as MVT writes it.
fn mvt_value(value: &serde_json::Value) -> Option<MvtValueRef<'_>> {
    Some(match value {
        serde_json::Value::Bool(v) => MvtValueRef::Bool(*v),
        serde_json::Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(v), _) => MvtValueRef::SInt(v),
            (None, Some(v)) => MvtValueRef::UInt(v),
            _ => MvtValueRef::Double(n.as_f64()?),
        },
        serde_json::Value::String(v) => MvtValueRef::String(v),
        _ => return None,
    })
}

/// Adds the features of `pieces` (each of one layer) to `builder`, in
/// their order, scaled to the layer's `extent`, and returns the builder and
/// the number of features written: a piece with nothing left at the tile's
/// resolution is skipped.
pub(crate) fn write_features(
    mut builder: MvtLayerBuilder,
    pieces: &[Piece],
    items: &[Item],
    extent: u32,
) -> Result<(MvtLayerBuilder, usize), String> {
    let failed = |e: fast_mvt::MvtError| format!("Failed to write an MVT tile: {e}");
    let mut written = 0;
    for (_, index, geometry) in pieces {
        let scaled;
        let geometry = if extent == crate::tile_geometry::TILE_EXTENT as u32 {
            geometry
        } else {
            scaled = scale_geometry(geometry, extent);
            &scaled
        };
        let Some(shape) = geometry.mvt_shape() else {
            continue;
        };
        let item = &items[*index];
        let mut feature = builder.feature_of(geometry.geometry_type());
        feature.id(Some(item.id));
        shape.write(&mut feature).map_err(failed)?;
        for (key, value) in &item.attributes {
            if let Some(value) = mvt_value(value) {
                feature.tag_ref(key, value).map_err(failed)?;
            }
        }
        builder = feature.end();
        written += 1;
    }
    Ok((builder, written))
}

/// A geometry of a 4096 extent tile in a tile of `extent`.
fn scale_geometry(geometry: &TileGeometry, extent: u32) -> TileGeometry {
    let factor = f64::from(extent) / f64::from(crate::tile_geometry::TILE_EXTENT);
    let point = |p: &TilePoint| {
        TilePoint::new(
            floor_i32(f64::from(p.x) * factor + 0.5),
            floor_i32(f64::from(p.y) * factor + 0.5),
        )
    };
    let path = |path: &Vec<TilePoint>| {
        let mut path = path.iter().map(point).collect::<Vec<_>>();
        path.dedup();
        path
    };
    match geometry {
        TileGeometry::Point(points) => TileGeometry::Point(points.iter().map(point).collect()),
        TileGeometry::Line { scale_exp, paths } => {
            let factor = factor / f64::from(1u32 << scale_exp);
            TileGeometry::Line {
                scale_exp: 0,
                paths: paths
                    .iter()
                    .map(|path| {
                        let mut path = path
                            .iter()
                            .map(|p| {
                                TilePoint::new(
                                    floor_i32(f64::from(p.x) * factor + 0.5),
                                    floor_i32(f64::from(p.y) * factor + 0.5),
                                )
                            })
                            .collect::<Vec<_>>();
                        path.dedup();
                        path
                    })
                    .filter(|path| path.len() > 1)
                    .collect(),
            }
        }
        TileGeometry::Polygon(groups) => TileGeometry::Polygon(
            groups
                .iter()
                .map(|group| TileRingGroup {
                    exterior: path(&group.exterior),
                    holes: group.holes.iter().map(path).collect(),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// One tile, gzipped, with each layer's encoded size; `None` when nothing
/// is left of its features once they are rounded to the tile's grid.
/// `pieces` are sorted by layer.
#[allow(clippy::type_complexity)]
fn encode_tile(
    pieces: &[Piece],
    items: &[Item],
    layers: &[LayerInfo],
    format: TileFormat,
) -> Result<Option<(Vec<u8>, Vec<(String, u64)>)>, String> {
    let failed = |e: fast_mvt::MvtError| format!("Failed to write an MVT tile: {e}");
    let mut tile = Vec::new();
    let mut sizes = Vec::new();
    let mut at = 0;
    while at < pieces.len() {
        let layer = items[pieces[at].1].layer;
        let end = at + pieces[at..].partition_point(|p| items[p.1].layer == layer);
        let builder = MvtLayerBuilder::new(layers[layer].name.as_str()).map_err(failed)?;
        let (builder, written) = write_features(
            builder,
            &pieces[at..end],
            items,
            crate::tile_geometry::TILE_EXTENT as u32,
        )?;
        at = end;
        if written == 0 {
            continue;
        }
        let mut bytes = builder.encode();
        if format == TileFormat::Mlt {
            bytes = crate::mlt::from_mvt(&bytes)?;
        }
        sizes.push((layers[layer].name.clone(), bytes.len() as u64));
        tile.extend_from_slice(&bytes);
    }
    if tile.is_empty() {
        return Ok(None);
    }
    Ok(Some((gzip(&tile)?, sizes)))
}

/// `bytes` gzipped as the compiler gzips tiles.
pub(crate) fn gzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    gzip_level(bytes, 6)
}

/// `bytes` gzipped at `level`, 0 (stored) to 9.
pub(crate) fn gzip_level(bytes: &[u8], level: u32) -> Result<Vec<u8>, String> {
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(bytes.len() / 2),
        flate2::Compression::new(level),
    );
    encoder.write_all(bytes).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_crossing_tiles_is_clipped_into_each() {
        let line = Geometry::LineString(geo_types::LineString::from(vec![
            (-10.0, 10.0),
            (10.0, -10.0),
        ]));
        let pieces = tile_feature(&line, 1, true, None);
        let tiles = pieces
            .iter()
            .map(|(id, _)| {
                let c = TileCoord::from(TileId::new(*id).unwrap());
                (c.x(), c.y())
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            tiles,
            [(0, 0), (1, 1), (0, 1), (1, 0)].into_iter().collect()
        );
    }

    #[test]
    fn polygons_are_wound_and_clipped_with_a_buffer() {
        let square = Geometry::Polygon(geo_types::Polygon::new(
            geo_types::LineString::from(vec![
                (40.0, 40.0),
                (41.0, 40.0),
                (41.0, 41.0),
                (40.0, 41.0),
            ]),
            vec![],
        ));
        let pieces = tile_feature(&square, 2, false, None);
        assert_eq!(pieces.len(), 1, "inside one tile of zoom 2");
        let TileGeometry::Polygon(groups) = &pieces[0].1 else {
            panic!("a polygon");
        };
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].exterior.first(), groups[0].exterior.last());
        // Bounds leave out the tiles outside them.
        let bounds = CompileBounds::new(-10.0, -20.0, -10.0, -20.0);
        assert!(tile_feature(&square, 2, false, Some(bounds)).is_empty());
    }

    #[test]
    fn small_features_are_dropped_below_the_top_zoom() {
        // About a quarter of a pixel at zoom 3.
        let tiny = Geometry::LineString(geo_types::LineString::from(vec![(0.0, 0.0), (0.05, 0.0)]));
        assert!(tile_feature(&tiny, 3, false, None).is_empty());
        assert!(!tile_feature(&tiny, 3, true, None).is_empty());
    }
}
