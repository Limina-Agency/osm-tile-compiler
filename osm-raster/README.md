# osm-raster

The raster crate of osm-tile-compiler, in pure Rust (no GDAL, no PROJ):

- reads GeoTIFF and Cloud Optimized GeoTIFF files, locally or over HTTP
  range requests, in any coordinate system proj4rs can express;
- warps them to Web Mercator, choosing overviews as gdalwarp does;
- writes raster-dem elevation tiles (Terrarium or Terrain-RGB, PNG or
  lossless WebP) and contour lines (MVT) as PMTiles or MBTiles;
- reprojects points and rasters, writing float32 Cloud Optimized GeoTIFFs,
  on the Web Mercator tile grid if asked.

The command line's `dem`, `contours` and `reproject` commands and the
Python functions are built on it. `docs/raster.md` in the repository
describes the options, sizes and the comparison with GDAL.

Without the default `raster` feature only the coordinate systems (`crs`)
are built.
