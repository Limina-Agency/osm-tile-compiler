#!/usr/bin/env python3
"""A Markdown table of measure.py results side by side.

    report.py TITLE RUN.json...

One column per run, in the order given, with a row for each total and stage.
"""
import json, sys

GIB = 1 << 30


def main():
    title, runs = sys.argv[1], [json.load(open(path)) for path in sys.argv[2:]]
    names = []
    for run in runs:
        names += [s["name"] for s in run["stages"] if s["name"] not in names]
    stage = lambda run, name, key: next((s[key] for s in run["stages"] if s["name"] == name), None)
    rows = [
        ("wall, s", [f"{r['wall_seconds']:.0f}" for r in runs]),
        ("CPU, s", [f"{r['cpu_seconds']:.0f}" for r in runs]),
        ("peak RSS, GiB", [f"{r['peak_rss_bytes'] / GIB:.2f}" for r in runs]),
        ("peak anonymous memory, GiB", [f"{r['peak_anon_bytes'] / GIB:.2f}" for r in runs]),
        ("disk before, GiB", [f"{r['disk_before_bytes'] / GIB:.1f}" for r in runs]),
        ("peak disk, GiB", [f"{r['peak_disk_bytes'] / GIB:.1f}" for r in runs]),
        ("read from disk, GiB", [f"{r['read_bytes'] / GIB:.1f}" for r in runs]),
        ("written to disk, GiB", [f"{r['written_bytes'] / GIB:.1f}" for r in runs]),
    ]
    for name in names:
        cells = []
        for run in runs:
            wall = stage(run, name, "wall_seconds")
            cells.append("-" if wall is None else f"{wall:.0f} / {stage(run, name, 'cpu_seconds'):.0f}")
        rows.append((f"{name}, wall / CPU s", cells))
    print(f"### {title}\n\nCPU: {', '.join(sorted({r['cpu_model'] for r in runs}))}\n")
    print("| | " + " | ".join(r["name"] for r in runs) + " |")
    print("|---|" + "---|" * len(runs))
    for label, cells in rows:
        print(f"| {label} | " + " | ".join(cells) + " |")
    print()


if __name__ == "__main__":
    main()
