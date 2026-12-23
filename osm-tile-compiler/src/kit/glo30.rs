//! The Copernicus GLO-30 elevation model over an area: which of its 1° COGs
//! to read from its public bucket.

use crate::{CompileBounds, CompileError, RasterSource};
use std::collections::BTreeSet;

/// The [`KitTerrain`](super::KitTerrain) source that stands for the
/// Copernicus GLO-30 tiles over the area: 30 m, nearly worldwide, free to
/// use with [`COPERNICUS_GLO30_ATTRIBUTION`].
pub const COPERNICUS_GLO30: &str = "copernicus-glo30";

/// The notice the GLO-30 licence asks of adapted data.
pub const COPERNICUS_GLO30_ATTRIBUTION: &str = "produced using Copernicus WorldDEM-30 © DLR \
     e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018 provided under COPERNICUS by \
     the European Union and ESA; all rights reserved";

/// What the licence asks to add to a licence text that covers the data.
pub(super) const LIABILITY: &str = "\nThe organisations in charge of the Copernicus programme \
     by law or by delegation do not incur any liability for any use of the Copernicus \
     WorldDEM-30.\n";

const BUCKET: &str = "https://copernicus-dem-30m.s3.amazonaws.com";

pub(super) fn stands_for(source: &RasterSource) -> bool {
    source.path == COPERNICUS_GLO30
}

/// `sources` with each [`COPERNICUS_GLO30`] replaced by the model's tiles
/// over `bounds`, which keep its datum, offset and priority.
pub(super) fn expand(
    sources: &[RasterSource],
    bounds: CompileBounds,
) -> Result<Vec<RasterSource>, CompileError> {
    let url = format!("{BUCKET}/tileList.txt");
    let list = crate::sources::agent()
        .get(&url)
        .call()
        .and_then(|mut response| response.body_mut().read_to_string())
        .map_err(|e| CompileError::Download(format!("Could not download {url}: {e}")))?;
    let tiles = tiles_over(bounds, &list);
    if tiles.is_empty() {
        return Err(CompileError::InvalidRequest(
            "Copernicus GLO-30 has no elevation over the area; leave it out".into(),
        ));
    }
    Ok(sources
        .iter()
        .flat_map(|source| {
            if !stands_for(source) {
                return vec![source.clone()];
            }
            tiles
                .iter()
                .map(|tile| {
                    let mut source = source.clone();
                    source.path = format!("{BUCKET}/{tile}/{tile}.tif");
                    source
                })
                .collect()
        })
        .collect())
}

/// The tiles of `list` (one name a line) that `bounds` touches. Open sea has
/// none.
fn tiles_over(bounds: CompileBounds, list: &str) -> Vec<String> {
    let listed: BTreeSet<&str> = list.lines().map(str::trim).collect();
    let degrees = |low: f64, high: f64| low.floor() as i32..(high.ceil() as i32);
    degrees(bounds.south, bounds.north)
        .flat_map(|south| degrees(bounds.west, bounds.east).map(move |west| tile_name(south, west)))
        .filter(|name| listed.contains(name.as_str()))
        .collect()
}

/// The tile whose south-west corner is at these degrees.
fn tile_name(south: i32, west: i32) -> String {
    format!(
        "Copernicus_DSM_COG_10_{}{:02}_00_{}{:03}_00_DEM",
        if south < 0 { 'S' } else { 'N' },
        south.abs(),
        if west < 0 { 'W' } else { 'E' },
        west.abs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_are_named_by_their_south_west_corner() {
        assert_eq!(
            tile_name(49, 20),
            "Copernicus_DSM_COG_10_N49_00_E020_00_DEM"
        );
        assert_eq!(
            tile_name(-1, -78),
            "Copernicus_DSM_COG_10_S01_00_W078_00_DEM"
        );
        assert_eq!(tile_name(0, 0), "Copernicus_DSM_COG_10_N00_00_E000_00_DEM");
    }

    #[test]
    fn the_tiles_over_a_box_are_those_the_list_has() {
        let list = [(49, 19), (49, 20), (48, 20), (50, 20)]
            .map(|(south, west)| tile_name(south, west))
            .join("\r\n");
        let over = |north, south, east, west| {
            tiles_over(CompileBounds::new(north, south, east, west), &list)
        };
        assert_eq!(over(49.35, 49.15, 20.25, 20.1), [tile_name(49, 20)]);
        assert_eq!(
            over(49.35, 48.9, 20.25, 19.7),
            // 48°N 19°E is not listed.
            [tile_name(48, 20), tile_name(49, 19), tile_name(49, 20)]
        );
        // A box ending on a degree takes nothing beyond it.
        assert_eq!(over(50.0, 49.0, 20.0, 19.0), [tile_name(49, 19)]);
        assert!(over(-10.0, -11.0, 5.0, 4.0).is_empty());
    }
}
