# Raster warp against GDAL

`osm-raster`'s warp compared with `gdalwarp` on the same Web Mercator grid:
every z12 tile (512 px) that the sources cover, bilinear resampling, 4 threads.

## Data

Copernicus GLO-30 DEM, four 1° tiles over Małopolska (N49–N50, E019–E020),
from the AWS open data bucket:

```sh
for t in N49_00_E019_00 N49_00_E020_00 N50_00_E019_00 N50_00_E020_00; do
  curl -O https://copernicus-dem-30m.s3.amazonaws.com/Copernicus_DSM_COG_10_${t}_DEM/Copernicus_DSM_COG_10_${t}_DEM.tif
done
```

A UTM copy (EPSG:32634, 30 m, DEFLATE, overviews) made with GDAL stands for a
projected national DEM:

```sh
gdalbuildvrt glo30.vrt Copernicus_*.tif
gdalwarp -t_srs EPSG:32634 -tr 30 30 -r bilinear -of COG glo30.vrt utm34.tif
```

## Running

```sh
cargo run --release -p osm-raster --example warp_bench -- --zoom 12 --out rust-utm34.f32 utm34.tif > rust-utm34.json
# The same grid from GDAL: te and ts come from the JSON line.
gdalwarp -t_srs EPSG:3857 -te <te> -ts <ts> -r bilinear -ot Float32 -dstnodata nan \
  -multi -wo NUM_THREADS=4 -of ENVI utm34.tif gdal-utm34.raw
python3 compare.py utm34
```

## Results (2026-12-07, 4 vCPU cloud container, GDAL 3.8.4)

| Source | Tiles | osm-raster | gdalwarp |
| --- | ---: | ---: | ---: |
| 4 GLO-30 tiles, EPSG:4326 | 828 | 2.1–2.4 s | 5.9–6.5 s |
| UTM 34N COG | 888 | 1.8 s | 4.6–4.7 s |
| UTM 34N COG, every pixel transformed exactly | 888 | 14.8 s | 15.3 s |

gdalwarp times are with `-of MEM`, so neither side pays for writing output.

Values:

- With every pixel transformed exactly (`--threshold 0`, `gdalwarp -et 0`), the
  two agree to 0.0007 m everywhere: same georeferencing (including
  PixelIsPoint), same bilinear kernel, same projection maths.
- The approximate transformer (0.125 source pixels) stays within 0.18 m of the
  exact result on the UTM source and within 0.01 m on a GLO-30 tile.
- One GLO-30 tile on its own matches GDAL to 0.004 m. The four-tile mosaic
  differs by 0.42 m on average because `gdalbuildvrt` resamples tiles of
  different widths (1″ below 50°N, 1.5″ above) onto one averaged grid before
  warping; osm-raster samples each source at its own resolution.
