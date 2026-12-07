import json, sys
import numpy as np

name = sys.argv[1]
meta = json.load(open(f"rust-{name}.json"))
w, h = meta["ts"]
rust = np.fromfile(f"rust-{name}.f32", dtype="<f4").reshape(h, w)

ref = np.fromfile(f"gdal-{name}.raw", dtype="<f4").reshape(h, w)
both = np.isfinite(rust) & np.isfinite(ref)
only_rust = np.isfinite(rust) & ~np.isfinite(ref)
only_gdal = ~np.isfinite(rust) & np.isfinite(ref)
d = np.abs(rust[both] - ref[both])
# Pixels well inside the data, away from coverage edges.
print(json.dumps({
  "source": name,
  "pixels_compared": int(both.sum()),
  "only_rust": int(only_rust.sum()), "only_gdal": int(only_gdal.sum()),
  "mean_abs_m": float(d.mean()), "p99_abs_m": float(np.percentile(d, 99)),
  "p999_abs_m": float(np.percentile(d, 99.9)), "max_abs_m": float(d.max()),
  "share_within_0_5m": float((d <= 0.5).mean()),
  "height_range_m": [float(np.nanmin(ref)), float(np.nanmax(ref))],
}))
