//! Tile size statistics gathered while an archive is written: per zoom and
//! layer, the largest tiles, and the tiles above a warning size. Only
//! observes the output; it never changes a tile.
use pmtiles::{TileCoord, TileId};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Tiles larger than this, compressed, are reported as warnings.
pub const TILE_WARNING_BYTES: u64 = 1024 * 1024;
/// How many of the largest tiles the statistics list.
const LARGEST_TILES: usize = 10;

/// Sizes of the tiles written to an archive. Compressed sizes are the bytes
/// stored for a tile; layer sizes are uncompressed protobuf bytes, the
/// measure that compares across layers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TileStats {
    /// The compressed size above which a tile counts in `over_warning`.
    pub warning_bytes: u64,
    /// Tiles whose compressed size exceeds `warning_bytes`.
    pub over_warning: u64,
    /// Zooms that have tiles, ascending.
    pub zooms: Vec<ZoomStats>,
    /// The largest tiles by compressed size, largest first.
    pub largest: Vec<TileSize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ZoomStats {
    pub zoom: u8,
    pub tiles: u64,
    /// Compressed bytes of all tiles at this zoom.
    pub bytes: u64,
    /// Compressed tile size percentiles (nearest rank) and maximum.
    pub p50_bytes: u64,
    pub p90_bytes: u64,
    pub p99_bytes: u64,
    pub max_bytes: u64,
    /// Uncompressed size per layer at this zoom.
    pub layers: BTreeMap<String, LayerStats>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LayerStats {
    /// Tiles that contain the layer.
    pub tiles: u64,
    pub bytes: u64,
    pub max_bytes: u64,
    /// The tile holding the largest instance of the layer, as `z/x/y`.
    pub max_tile: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TileSize {
    /// `z/x/y`.
    pub tile: String,
    /// Compressed bytes.
    pub bytes: u64,
    /// Uncompressed bytes per layer, largest first.
    pub layers: Vec<(String, u64)>,
}

#[derive(Default)]
struct ZoomAccumulator {
    /// Compressed tile sizes and how many tiles have each: an archive's
    /// tiles take few distinct sizes, and a run of one tile takes one entry
    /// however long it is.
    sizes: FxHashMap<u64, u64>,
    layers: BTreeMap<String, LayerStats>,
}

/// Collects `TileStats` from tiles as they are written, in any order.
pub(crate) struct TileStatsBuilder {
    warning_bytes: u64,
    over_warning: u64,
    zooms: BTreeMap<u8, ZoomAccumulator>,
    /// The largest tiles so far, with their tile IDs, largest first and by
    /// ascending ID among equal sizes.
    largest: Vec<(u64, TileSize)>,
}

fn tile_name(tile_id: u64) -> String {
    match TileId::new(tile_id) {
        Ok(id) => {
            let coord = TileCoord::from(id);
            format!("{}/{}/{}", coord.z(), coord.x(), coord.y())
        }
        Err(_) => format!("#{tile_id}"),
    }
}

/// The zoom of a tile ID and the first ID past that zoom, or `u8::MAX` and
/// `u64::MAX` for an ID past the deepest zoom.
fn zoom_of(tile_id: u64) -> (u8, u64) {
    let Ok(id) = TileId::new(tile_id) else {
        return (u8::MAX, u64::MAX);
    };
    let zoom = TileCoord::from(id).z();
    // Zooms 0 to z hold (4^(z+1) - 1) / 3 tiles.
    let end = ((1u128 << (2 * (u32::from(zoom) + 1))) - 1) / 3;
    (zoom, u64::try_from(end).unwrap_or(u64::MAX))
}

impl TileStatsBuilder {
    pub(crate) fn new(warning_bytes: u64) -> Self {
        Self {
            warning_bytes,
            over_warning: 0,
            zooms: BTreeMap::new(),
            largest: Vec::new(),
        }
    }

    /// Records one tile: its ID, its compressed size, and the uncompressed
    /// size of each of its layers.
    pub(crate) fn add(&mut self, tile_id: u64, bytes: u64, layers: &[(&str, u64)]) {
        self.add_run(tile_id, 1, bytes, layers);
    }

    /// Records a tile that `run` consecutive tile IDs share, as [`add`]
    /// would for each of them. The cost does not depend on `run`, which in a
    /// corrupt archive can be in the billions.
    ///
    /// [`add`]: Self::add
    pub(crate) fn add_run(&mut self, tile_id: u64, run: u64, bytes: u64, layers: &[(&str, u64)]) {
        // A run may go on into deeper zooms.
        let mut first = tile_id;
        let end = tile_id.saturating_add(run);
        while first < end {
            let (zoom, zoom_end) = zoom_of(first);
            let tiles = zoom_end.min(end) - first;
            self.add_to_zoom(zoom, first, tiles, bytes, layers);
            first += tiles;
        }
        if bytes > self.warning_bytes {
            self.over_warning = self.over_warning.saturating_add(run);
        }
        // Among equal sizes the lowest IDs rank first, so no more than these
        // can be listed.
        for id in tile_id..tile_id.saturating_add(run.min(LARGEST_TILES as u64)) {
            self.rank(id, bytes, layers);
        }
    }

    fn add_to_zoom(
        &mut self,
        zoom: u8,
        first: u64,
        tiles: u64,
        bytes: u64,
        layers: &[(&str, u64)],
    ) {
        let accumulator = self.zooms.entry(zoom).or_default();
        let count = accumulator.sizes.entry(bytes).or_default();
        *count = count.saturating_add(tiles);
        for &(name, layer_bytes) in layers {
            let stats = accumulator.layers.entry(name.to_string()).or_default();
            stats.tiles = stats.tiles.saturating_add(tiles);
            stats.bytes = stats
                .bytes
                .saturating_add(layer_bytes.saturating_mul(tiles));
            if layer_bytes > stats.max_bytes || stats.max_tile.is_empty() {
                stats.max_bytes = layer_bytes;
                stats.max_tile = tile_name(first);
            }
        }
    }

    /// Lists the tile among the largest if it is one of them so far.
    fn rank(&mut self, tile_id: u64, bytes: u64, layers: &[(&str, u64)]) {
        let ranks_before = |(other_bytes, other_id): (u64, u64)| {
            bytes > other_bytes || (bytes == other_bytes && tile_id < other_id)
        };
        let full = self.largest.len() >= LARGEST_TILES;
        if full
            && !self
                .largest
                .last()
                .is_some_and(|(id, last)| ranks_before((last.bytes, *id)))
        {
            return;
        }
        let mut sizes = layers
            .iter()
            .map(|&(name, size)| (name.to_string(), size))
            .collect::<Vec<_>>();
        sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let at = self
            .largest
            .iter()
            .position(|(id, other)| ranks_before((other.bytes, *id)))
            .unwrap_or(self.largest.len());
        self.largest.insert(
            at,
            (
                tile_id,
                TileSize {
                    tile: tile_name(tile_id),
                    bytes,
                    layers: sizes,
                },
            ),
        );
        self.largest.truncate(LARGEST_TILES);
    }

    pub(crate) fn finish(self) -> TileStats {
        let zooms = self
            .zooms
            .into_iter()
            .map(|(zoom, accumulator)| {
                let mut sizes = accumulator.sizes.into_iter().collect::<Vec<_>>();
                sizes.sort_unstable();
                let tiles = sizes
                    .iter()
                    .fold(0u64, |sum, &(_, count)| sum.saturating_add(count));
                // Nearest rank: the smallest size with at least p% of tiles
                // at or below it.
                let percentile = |p: u128| {
                    let rank = (p * u128::from(tiles)).div_ceil(100).max(1);
                    let mut at_or_below = 0u128;
                    sizes
                        .iter()
                        .find(|&&(_, count)| {
                            at_or_below += u128::from(count);
                            at_or_below >= rank
                        })
                        .map_or(0, |&(size, _)| size)
                };
                ZoomStats {
                    zoom,
                    tiles,
                    bytes: sizes.iter().fold(0u64, |sum, &(size, count)| {
                        sum.saturating_add(size.saturating_mul(count))
                    }),
                    p50_bytes: percentile(50),
                    p90_bytes: percentile(90),
                    p99_bytes: percentile(99),
                    max_bytes: sizes.last().map_or(0, |&(size, _)| size),
                    layers: accumulator.layers,
                }
            })
            .collect();
        TileStats {
            warning_bytes: self.warning_bytes,
            over_warning: self.over_warning,
            zooms,
            largest: self.largest.into_iter().map(|(_, size)| size).collect(),
        }
    }
}

impl TileStats {
    /// The number of tiles written.
    pub fn tiles(&self) -> u64 {
        self.zooms.iter().map(|zoom| zoom.tiles).sum()
    }

    /// A warning naming the tiles over the warning size, if there are any.
    pub fn warning(&self) -> Option<String> {
        let largest = self.largest.first()?;
        (self.over_warning > 0).then(|| {
            let layers = largest
                .layers
                .iter()
                .take(3)
                .map(|(name, bytes)| format!("{name} {}", kib(*bytes)))
                .collect::<Vec<_>>()
                .join(", ");
            let tiles = match self.over_warning {
                1 => "1 tile exceeds".to_string(),
                n => format!("{n} tiles exceed"),
            };
            format!(
                "{tiles} {} compressed; the largest, {}, is {} (uncompressed: {layers})",
                kib(self.warning_bytes),
                largest.tile,
                kib(largest.bytes),
            )
        })
    }
}

/// Bytes as KiB with one decimal, e.g. `1024.0 KiB`.
pub fn kib(bytes: u64) -> String {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(z: u8, x: u32, y: u32) -> u64 {
        TileId::from(TileCoord::new(z, x, y).unwrap()).value()
    }

    #[test]
    fn summarizes_zooms_layers_and_percentiles() {
        let mut builder = TileStatsBuilder::new(1000);
        for size in 1..=100 {
            builder.add(id(14, size as u32, 0), size, &[("building", size * 2)]);
        }
        builder.add(id(13, 0, 0), 7, &[("water", 30), ("building", 5)]);
        let stats = builder.finish();
        assert_eq!(stats.zooms.len(), 2);
        let z13 = &stats.zooms[0];
        assert_eq!(
            (z13.zoom, z13.tiles, z13.max_bytes, z13.p50_bytes),
            (13, 1, 7, 7)
        );
        let z14 = &stats.zooms[1];
        assert_eq!((z14.tiles, z14.bytes), (100, 5050));
        assert_eq!(
            (z14.p50_bytes, z14.p90_bytes, z14.p99_bytes, z14.max_bytes),
            (50, 90, 99, 100)
        );
        let building = &z14.layers["building"];
        assert_eq!(
            (building.tiles, building.bytes, building.max_bytes),
            (100, 10100, 200)
        );
        assert_eq!(building.max_tile, "14/100/0");
        assert_eq!(stats.over_warning, 0);
        assert_eq!(stats.warning(), None);
    }

    #[test]
    fn keeps_the_largest_tiles_in_order_whatever_the_arrival_order() {
        let sizes = [5, 300, 42, 300, 7, 999, 1, 64, 128, 256, 512, 2, 3, 300];
        let mut forward = TileStatsBuilder::new(u64::MAX);
        let mut backward = TileStatsBuilder::new(u64::MAX);
        for (i, &size) in sizes.iter().enumerate() {
            forward.add(id(14, i as u32, 0), size, &[]);
        }
        for (i, &size) in sizes.iter().enumerate().rev() {
            backward.add(id(14, i as u32, 0), size, &[]);
        }
        let (forward, backward) = (forward.finish(), backward.finish());
        assert_eq!(forward, backward);
        let largest = forward
            .largest
            .iter()
            .map(|t| (t.tile.as_str(), t.bytes))
            .collect::<Vec<_>>();
        assert_eq!(
            largest,
            [
                ("14/5/0", 999),
                ("14/10/0", 512),
                ("14/1/0", 300),
                ("14/3/0", 300),
                ("14/13/0", 300),
                ("14/9/0", 256),
                ("14/8/0", 128),
                ("14/7/0", 64),
                ("14/2/0", 42),
                ("14/4/0", 7),
            ]
        );
    }

    #[test]
    fn a_run_counts_as_its_tiles_added_one_by_one() {
        let layers = [("water", 30), ("building", 5)];
        // From the last tiles of zoom 2 through zoom 3 into zoom 4.
        let (first, run) = (id(3, 0, 0) - 3, 3 + 64 + 9);
        let mut runs = TileStatsBuilder::new(20);
        let mut singles = TileStatsBuilder::new(20);
        for builder in [&mut runs, &mut singles] {
            builder.add(id(3, 5, 5), 25, &[("water", 31)]);
            builder.add(id(4, 9, 9), 7, &[]);
        }
        runs.add_run(first, run, 21, &layers);
        for tile_id in first..first + run {
            singles.add(tile_id, 21, &layers);
        }
        let stats = runs.finish();
        assert_eq!(
            stats
                .zooms
                .iter()
                .map(|z| (z.zoom, z.tiles))
                .collect::<Vec<_>>(),
            [(2, 3), (3, 65), (4, 10)]
        );
        assert_eq!(stats, singles.finish());
    }

    #[test]
    fn zooms_end_where_the_next_begins() {
        for z in 0..=20 {
            assert_eq!(zoom_of(id(z, 0, 0)), (z, id(z + 1, 0, 0)));
            assert_eq!(zoom_of(id(z + 1, 0, 0) - 1).0, z);
        }
        assert_eq!(zoom_of(u64::MAX), (u8::MAX, u64::MAX));
        // The deepest zoom the PMTiles IDs reach still ends past its tiles.
        let deepest = (0..=u8::MAX)
            .take_while(|&z| TileCoord::new(z, 0, 0).is_ok())
            .last()
            .unwrap();
        let (zoom, end) = zoom_of(id(deepest, 0, 0));
        assert!(zoom == deepest && end > id(deepest, 0, 0));
    }

    #[test]
    fn warns_about_tiles_over_the_warning_size() {
        let mut builder = TileStatsBuilder::new(1024);
        builder.add(id(14, 0, 0), 1024, &[]);
        builder.add(
            id(14, 1, 0),
            4096,
            &[
                ("poi", 1024),
                ("building", 8192),
                ("water", 2048),
                ("park", 10),
            ],
        );
        let stats = builder.finish();
        assert_eq!(stats.over_warning, 1);
        assert_eq!(
            stats.warning().unwrap(),
            "1 tile exceeds 1.0 KiB compressed; the largest, 14/1/0, is 4.0 KiB \
             (uncompressed: building 8.0 KiB, water 2.0 KiB, poi 1.0 KiB)"
        );
    }
}
