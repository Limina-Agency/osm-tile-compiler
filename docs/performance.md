# Performance

Measurements of the compiler's time, memory and disk use. The comparison with
Planetiler is in `parity.md`.

## Baseline for 0.1.3

The numbers later changes are measured against. Measured on 2026-11-19 on a
laptop: AMD Ryzen 7 5800H (8 cores, 16 threads), 16 GiB of RAM, Windows 11,
NVMe SSD (NTFS), otherwise idle. Command line (mimalloc) built from `main`
at 0.1.3 (`45dee3c`), `--building-levels`, the real supplemental datasets
(already unpacked and cached). Extracts from Geofabrik: Małopolskie
(2026-11-17, 194 MiB) and Poland (2026-11-18, 2022 MiB). Each figure is the
median of three runs (four for the area-only compile), interleaved so that
every thread count saw the same machine; 16 threads is all the cores.

- Time is wall-clock for the whole process. Peak RSS is the peak working
  set, which counts the memory-mapped extract; peak private is the peak
  commit charge (`PeakPagefileUsage`), the nearer figure to anonymous memory.
- Peak scratch is the output's directory (scratch, archive and building
  levels as they are written), sampled every 0.25 s.
- Every run of a compile wrote the same archive, byte for byte, at every
  thread count.

### Małopolskie

| Threads | Time | Peak RSS | Peak private | Peak scratch |
|---|---|---|---|---|
| 2 | 46.0 s | 474 MiB | 435 MiB | 365 MiB (1.9×) |
| 4 | 24.9 s | 570 MiB | 558 MiB | 361 MiB (1.9×) |
| 8 | 16.7 s | 735 MiB | 804 MiB | 357 MiB (1.8×) |
| 16 | 15.5 s | 1190 MiB | 1364 MiB | 335 MiB (1.7×) |

- 146.6 MiB archive (11,293 tiles) and 26.3 MiB of building levels.
- Runs varied by under 1% in time.
- Stages with 2 threads: `index_osm` 0.8 s, `read_osm` 24.7 s,
  `write_tiles` 17.8 s, `building_levels` 2.4 s. With 16: 0.3, 6.5, 6.8 and
  1.6 s.
- The scratch peaks twice, about equally: at the end of `read_osm` (the
  packed node store, about 125 MiB, and the compressed sort runs) and at the
  end of `write_tiles` (the runs and the finished archive).

### Poland, whole extract

| Threads | Time | Peak RSS | Peak private | Peak scratch |
|---|---|---|---|---|
| 2 | 537.1 s | 2891 MiB | 2536 MiB | 4598 MiB (2.3×) |
| 4 | 295.6 s | 3003 MiB | 2703 MiB | 4639 MiB (2.3×) |
| 8 | 213.7 s | 3229 MiB | 3073 MiB | 4631 MiB (2.3×) |
| 16 | 200.5 s | 3636 MiB | 3550 MiB | 4639 MiB (2.3×) |

- 1654 MiB archive (222,127 tiles, 58.9 million features) and 305.5 MiB of
  building levels.
- The first two rounds agreed within 6%; the third ran 20–30% slower at 4,
  8 and 16 threads, probably from other work on the machine, so the median is the
  slower of the first two.
- Stages with 2 threads: `index_osm` 7.7 s, `read_osm` 253 s, `write_tiles`
  235 s, `building_levels` 32 s. With 16: 2.9, 70, 90 and 26 s.
- Past 8 threads, time barely improves while memory still grows.

### Poland, `--area-only` of a small box

`--bounds 19.90 50.04 19.98 50.08 --area-only` (central Kraków, about 6 by
4 km) from the whole Poland extract:

| Threads | Time (range) | Peak RSS | Peak private | Peak scratch |
|---|---|---|---|---|
| 2 | 31.6 s (22.8–45.2) | 2700 MiB | 1341 MiB | 1556 MiB |
| 4 | 15.1 s (13.8–17.2) | 2772 MiB | 1447 MiB | 1550 MiB |
| 8 | 11.6 s (11.0–45.2) | 2935 MiB | 1673 MiB | 1550 MiB |
| 16 | 12.9 s (11.4–29.2) | 3204 MiB | 2033 MiB | 1550 MiB |

- 4.0 MiB archive (44 tiles) and 0.7 MiB of building levels.
- Times spread widely because most of the work is reading the 2 GiB extract:
  the slow runs found it out of the page cache (one 2-thread run spent 7 s
  reading the supplemental datasets and 18 s indexing, against 0.3 s and
  8 s). With a warm cache, `read_osm` takes 7.5 s on 16 threads and
  `write_tiles` under 0.5 s.
- A small area-only compile still uses more memory and scratch than the
  whole of Małopolskie: the cost scales with the extract read, not the area.

## Stage profile

`compile --profile <FILE.json>` (and `building-levels --profile`) measures
each stage of a compile, prints a table on stderr and writes the report as
JSON. Library users call `stage_profile::start` and `stage_profile::finish`.
The archive is the same byte for byte with or without it, and the cost is
within run-to-run noise (Berlin at 4 threads, three runs each: 15.24 s
without, 15.27 s with).

For each stage it reports:

- `wall_seconds`, and `cpu_seconds` for the whole process. `busy_threads` is
  CPU / wall, the threads busy on average; `efficiency` is that over the
  threads given.
- `driver_busy`: the CPU / wall of the thread that runs the stage. Near 100%
  the driver is the bottleneck however many workers there are.
- On Linux, `thread_groups`: CPU per group of threads (`omt-render`,
  `omt-encode`, `compile-pool`, `driver`, and `unnamed` for the threads the
  driver starts: the PBF reader and decoders, the intermediate merge), and the
  stage's peak RSS, sampled every 50 ms. Elsewhere these are left out; on
  Windows the CPU times are too.
- `counters`: work timed inside the stage, summed over threads:
  `render_busy`, `render_queue_full_wait` (the driver waiting for a render
  worker), `spill_sort_write`, `encode_tile` and `archive_write`.

The stages run one after another: `read_sources`, `index_osm` (pass 1),
`ways` (pass 2), `relations`, `render_drain`, `intermediate_merge`,
`final_merge` (the merge, encode and write of `write_tiles`),
`finalize_archive`, then `building_levels.scan`, `.levels` and `.write`.

### First profiles, 1 to 4 threads

Measured on 2026-11-21 on a 4-core cloud VM (Intel Xeon @ 2.10 GHz, 4
hardware threads, 16 GiB, Linux), `--building-levels`, the real supplemental
datasets, from `main` at `54d4d6a` plus the profiler. One run each; every
thread count wrote the same archive. Stages under 0.3 s at 1 thread are left
out (`read_sources` 0.2 s; `relations`, `render_drain`, the intermediate
merge, finalizing and the building levels' scan and write together under
0.3 s). The reports are in the project files under `stage-profile/`.

| Region | Stage | 1 thread | 2 | 4 | 1→4 | Busy at 4 | Driver at 4 |
|---|---|---|---|---|---|---|---|
| Berlin | total | 52.7 s | 26.5 s | 15.2 s | 3.5× | | |
| | `index_osm` | 1.0 s | 0.6 s | 0.4 s | 2.5× | 2.59 | 41% |
| | `ways` | 24.9 s | 12.4 s | 6.7 s | 3.7× | 3.88 | 3% |
| | `final_merge` | 24.6 s | 12.2 s | 7.3 s | 3.4× | 3.93 | 37% |
| | `building_levels.levels` | 2.0 s | 1.0 s | 0.5 s | 3.6× | 3.53 | 99% |
| Pomorskie | total | 71.0 s | 37.2 s | 23.3 s | 3.0× | | |
| | `index_osm` | 1.1 s | 0.7 s | 0.5 s | 2.4× | 3.32 | 28% |
| | `ways` | 36.5 s | 18.9 s | 10.8 s | 3.4× | 3.91 | 1% |
| | `final_merge` | 29.2 s | 15.1 s | 10.4 s | 2.8× | 3.56 | 44% |
| | `building_levels.levels` | 3.7 s | 2.0 s | 1.1 s | 3.2× | 3.59 | 100% |
| Małopolskie | total | 128.8 s | 64.8 s | 36.0 s | 3.6× | | |
| | `index_osm` | 2.0 s | 1.1 s | 0.7 s | 2.7× | 3.28 | 28% |
| | `ways` | 69.7 s | 34.7 s | 18.2 s | 3.8× | 3.92 | 1% |
| | `final_merge` | 51.4 s | 25.7 s | 15.3 s | 3.4× | 3.76 | 44% |
| | `building_levels.levels` | 5.1 s | 2.9 s | 1.3 s | 3.8× | 3.94 | 98% |

Peak RSS at 1, 2 and 4 threads: Berlin 246, 295 and 394 MiB; Pomorskie 243,
300 and 387 MiB; Małopolskie 371, 418 and 501 MiB.

What they show:

- `ways` is bound by the render workers: they are busy 3.7 of 4 threads,
  the driver waits on a full render queue for nearly the whole stage, and
  the PBF decoders use about 0.2 of a thread. Pass 2 starting as many
  decoders as render workers costs little CPU.
- `final_merge` has a serial floor: the driver merges the runs and feeds the
  encoders on one thread, 6.8 s of CPU on Małopolskie (4.5 s on Pomorskie,
  2.7 s on Berlin) at any thread count. At 4 threads it is busy 44% of the
  stage; with about 51 s of encoding on Małopolskie it saturates near 8
  encoders, so the stage cannot drop under about 7 s however many threads
  it gets. That is what the parallel final merge removes.
- `relations` takes under 0.15 s on all three regions; its tail matters
  only for extracts with large relations, such as Poland.
- The building levels scale 3.2–3.8× to 4 threads, and their scan and write
  take under 0.05 s here; Poland's flat 2→16 thread time needs a profile
  on Poland itself.
- What fitting cannot show here: the 2–8 thread loss and SMT on the 8-core
  laptop. A 4-core VM scales almost linearly; the same command on the
  baseline laptop at 2, 8 and 16 threads is the next profile.

## Memory

Peak resident memory of a whole process (`ru_maxrss`), from two runs each
on 2026-11-04 on a Linux x86-64 laptop (mimalloc), with the small synthetic
supplemental datasets of the tests rather than the real 1.5 GB:

| Compile | 2 threads | 4 threads |
|---|---|---|
| Monaco (`fixtures/monaco.osm.pbf`, 0.4 MB), command line | 82–85 MiB | 98–114 MiB |
| Monaco, `compile_basemap` (`examples/compile_basemap.rs`) | 91 MiB | 101–105 MiB |

Most of that is fixed: per-thread sort buffers (8 MiB each; see "Sort
runs" for when they grow), queues and
decoder state. Building levels read the basemap a tile at a time (see
"Building levels" below).

## Sort runs

The render workers sort tile records in 8 MiB buffers and spill each full
buffer to a run in the scratch directory; the final merge reads up to 384
runs at once (128 until 2026-12-23, see "Smaller sort buffers" below). A planet spills about 240 GB of records, which at 8 MiB is
some 30,000 runs, and those used to be merged twice in full (30,000 to 235
to 2) before the final merge.

The buffers grow only as far as the compile needs to end with about 288
runs (96 before). The compile expects to spill twice its input PBF's size (1.7 to
1.9 for the extracts measured here, 2.5 to 2.9 before "Sorting and merging by feature and tile" below); once the workers have spilled 16 runs
between them, each worker's next buffer holds the bytes still expected,
spread over the runs left to 288. Near and past the estimate, a quarter of
what was spilled is taken to be still to come. A buffer at most doubles at
once and never exceeds its share of the sort memory: the sort's account in
the compile's memory budget (see "Memory budget" below; elsewhere than Linux,
macOS and Windows the buffers stay at 8 MiB). `--sort-memory <MIB>` or
`BasemapRequest::sort_memory` sets it instead. When memory caps the
buffers, as on a planet, an intermediate pass merges only the smallest runs
needed to leave 384, which are the small early ones. Extracts that spill
less than 96 runs at 8 MiB (Berlin, Pomorskie and Małopolskie spill 30 to
67) are unchanged.

Before that, from 2026-11-21, each buffer grew past 64 runs to everything
its worker had spilled so far, so half the compile's records were in memory
at the end. A Poland compile with 2 threads peaked at 6.5 GiB against
0.1.3's 2.5 GiB; see "Sizing sort runs from the input" below.

Measured on 2026-11-21 in a cloud container (4 cores, 15 GiB, Linux), 4
threads, `--omit-sources all`, Geofabrik extracts of 2026-11-18. Every
archive is byte-identical to main's.

| Compile | main | memory-sized runs |
|---|---|---|
| Berlin | 12.4 s, 358 MiB, 31 runs | 12.3 s, 355 MiB, 30 runs |
| Pomorskie | 17.3 s, 373 MiB, 41 runs | 16.7 s, 387 MiB, 42 runs |
| Małopolskie | 28.5 s, 497 MiB, 67 runs | 27.9 s, 498 MiB, 67 runs |

To see the planet's case on a small file, the 8 MiB start was scaled down
to 18 KiB in a build for this measurement only, so that Małopolskie spills
as many runs as a planet does. `--sort-memory 16` matches, at that scale,
this machine's 4 workers with half of its 15 GiB on a planet; 64 matches a
machine with four times the memory per worker.

| Małopolskie, 18 KiB start | Runs | Intermediate passes | Time | Peak RSS |
|---|---|---|---|---|
| main | 30,032 | 7.4 s | 40.1 s | 452 MiB |
| memory-sized, `--sort-memory 16` | 314 | 3.4 s | 34.5 s | 461 MiB |
| memory-sized, `--sort-memory 64` | 148 | 0.0 s | 29.3 s | 502 MiB |

### Memory budget

Since 2026-12-03 (experiment branch) a compile works from one memory budget:
`--memory` or `BasemapRequest::memory`, by default what the machine has
available less a tenth or 512 MiB. On Linux the reading leaves the page
cache no process maps out of a cgroup's usage, active pages too (counting
only inactive ones made Germany's sort spill anywhere from 200 to 1,700 runs,
depending on what had been read last); on macOS it is free, inactive,
purgeable and speculative pages. `ResourcePlan` splits the budget into what
the read stage holds (estimated at 0.30 bytes per input byte), 96 MiB per
thread, the tile sort (half of the rest) and page cache for the node store
(the other half). When half would hold runs too small for the final merge to
take in one pass (about 3 bytes spilled per input byte, aimed at 288 runs),
the sort takes what it needs, up to three quarters of the rest. Once pass 1 is done, the sort's share is worked out again from the
memory the process holds then. Threads are cut below the core count only when
each could not have 160 MiB. `--plan` prints the split, the disk space the
compile needs and the warnings, and exits; a compile prints the same lines
first, and refuses to start when the scratch disk can't hold the node store.

osm-pbf-ingest maps the node store with `MADV_RANDOM`. Lookups jump around
the whole file, and once it no longer fit in page cache the default readahead
read 128 KiB per lookup and evicted the pages other lookups needed.

Measured on 2026-12-02 and 03 in a cloud container (4 vCPU, 15 GiB, about
500 MB/s disk), openstreetmap.fr Poland (2.44 GB), `--omit-sources all`,
4 threads, page cache dropped before each run, the compile in a cgroup v1
memory limit, which charges page cache too. One run each.

| Build | Memory limit | Read stage | Disk read | Peak anonymous | Compile |
|---|---|---|---|---|---|
| main | none | 137 to 142 s | 2.3 GB | 1,666 MiB | 246 to 257 s |
| branch | none | 138 s | 2.3 GB | 1,670 MiB | 255 s |
| main | 2.6 GB | 292 s | 141 GB | 1,653 MiB | 404 s |
| main + `MADV_RANDOM` | 2.6 GB | 211 s | 16 GB | 1,671 MiB | 323 s |
| branch | 2.6 GB | 198 s | 10.5 GB | 1,325 MiB | 312 s |
| main + `MADV_RANDOM` | 2.1 GB | 270 s | 29 GB | 1,671 MiB | 379 s |
| branch | 2.1 GB | 238 s | 15 GB | 1,130 MiB | 377 s |

Every archive is byte-identical. Under a limit the budget gives the sort less
(318 MiB at 2.6 GB, 32 MiB at 2.1 GB, against up to 5.3 GiB without one), so
the compile holds 20 to 32% less anonymous memory and leaves it to the node
store's pages; at 2.1 GB that bought an intermediate merge of the runs and
came out even. The speed under pressure is mostly the readahead hint's.

Since 2026-12-03 (integration branch) pass 1 keeps only the relations the
read stage uses: areas (`multipolygon`, `boundary`, `land_area`) and those
whose memberships the profile reads. In Poland that is 175,000 of 292,000
relations and 1.8 of 5.7 million members; bus and bicycle routes,
restrictions and public transport go. A member's role is an interned handle,
16 bytes a member rather than 40, and the ways relations join keep their node
IDs as varint deltas. Same container, no limit, back to back:

| Build | Held after pass 1 | Peak anonymous | Compile |
|---|---|---|---|
| integration, before | (0.47 GiB on 12-02) | 1,687 MiB | 191 s |
| relations kept by the profile, roles interned | 353 MiB | 1,356 MiB | 200 s |
| and packed member ways | 317 MiB | 1,177 MiB | 190 s |

Berlin, Pomorskie, Malopolskie and Poland come out byte-identical. Under the
2.6 GB limit the same Poland compile took 204 s (312 s on the experiment
branch before today's perf branches joined it), with 1,028 MiB peak
anonymous: the smaller read stage leaves the sort 509 MiB rather than 318.

### Sizing sort runs from the input

Measured on 2026-11-23 in a cloud container (4 cores, 15 GiB, Linux),
`--omit-sources all`, Geofabrik extracts of 2026-11-18. "Three regions" is
Berlin, Pomorskie and Małopolskie merged into one 369 MiB PBF with
`osm-pbf-ingest`'s `merge_pbf` example, a fifth of Poland. Each figure is the
mean of two runs, interleaved; peak RSS is `ru_maxrss`, peak anonymous is
`RssAnon` sampled every 0.1 s. Every archive is byte-identical to main's.

| Compile | Build | Time | Peak RSS | Peak anonymous | Most runs at once |
|---|---|---|---|---|---|
| Three regions, 2 threads | 0.1.3 | 141 s | 876 MiB | 575 MiB | 137 |
| | main | 105 s | 1555 MiB | 1246 MiB | 69 |
| | sized from the input | 105 s | 728 MiB | 424 MiB | 90 |
| Three regions, 4 threads | 0.1.3 | 81 s | 991 MiB | 690 MiB | 139 |
| | main | 61 s | 1655 MiB | 1341 MiB | 74 |
| | sized from the input | 58 s | 853 MiB | 551 MiB | 92 |
| Małopolskie, 4 threads | 0.1.3 | 34 s | 627 MiB | 471 MiB | 69 |
| | main | 29 s | 495 MiB | 344 MiB | 68 |
| | sized from the input | 30 s | 495 MiB | 339 MiB | 68 |

- main's buffers grow with the compile, each to about half of what its
  worker has spilled. Sized from the input, the largest buffer was under
  30 MiB here; it grows with the input divided by the 96 runs aimed for.

Poland, the same container, one run each: the openstreetmap.fr extract of
2026-11-23 (2.27 GiB; Geofabrik can't be reached from it), `--bounds 14.07
48.99 24.16 55.04`, since that extract's header has no box. The branch's
archives are byte-identical to main's. About 1.6 GiB of each peak RSS is
the memory-mapped extract and the program.

| Compile | Build | Time | Peak RSS | Peak anonymous | Most runs at once |
|---|---|---|---|---|---|
| Poland, 2 threads | 0.1.3 | 487 s | 2994 MiB | 1413 MiB | 741 |
| | main | 392 s | 4790 MiB | 3209 MiB | 75 |
| | sized from the input | 385 s | 2865 MiB | 1283 MiB | 84 |
| Poland, 4 threads | 0.1.3 | 278 s | 3124 MiB | 1544 MiB | 741 |
| | main | 224 s | 5962 MiB | 4381 MiB | 83 |
| | sized from the input | 223 s | 3278 MiB | 1696 MiB | 86 |

- The extra runs cost nothing measurable: 90 runs still merge in one pass.
- Małopolskie spills fewer runs than the buffers need to grow for, so it is
  unchanged.

### Smaller sort buffers

Since 2026-12-23. In a heap profile of a compile with Europe's sort buffers,
the buffers were 97% of the heap at its peak. Two changes make them smaller:

- A buffered record's sort entry is 12 bytes (its tile, layer and frame)
  rather than 32. Records average about 65 bytes, so the entries took half
  as much again as the records. A spill orders the entries by tile and
  layer, then each layer of a tile by the key its frames hold.
- The final merge reads up to 384 runs and the sort aims for 288, not 96.

The features that wait for the end of the read stage (river members, transit
stops), which grow with every shard, are also kept packed.

Measured on 2026-12-23 in a cloud container (4 vCPU, 15 GiB, Linux), 4
threads, openstreetmap.fr Poland (2.45 GB). Peaks are `/proc/<pid>/status`
sampled every 0.1 s. Every archive is byte-identical to main's.

| Compile | Build | Time | Peak RSS | Peak anonymous | Runs | Largest buffer |
|---|---|---|---|---|---|---|
| Poland, `--omit-sources all` | main | 438, 417 s | 2736 MiB | 1143 MiB | 90 | 143 MiB |
| | branch | 416, 426 s | 2250 MiB | 658 MiB | 256 | 42 MiB |
| Poland, Europe's buffers | main | – | 4229 MiB | 3904 MiB | 44 | 883 MiB |
| | branch | – | 2611 MiB | 2294 MiB | 47 | 499 MiB |

- "Europe's buffers" is Poland in 5 shards, with the supplemental datasets,
  told to expect the bytes of the 64-shard Europe compile, so that the
  buffers grow as large as they do there. One run each, with other work on
  the machine, so without times. Its shards spill too little to end near the
  288 runs aimed for.
- A compile of Europe itself has not been measured yet.

## Shard mode

`compile --shards <N|auto>` (`BasemapRequest::shards`) splits the extract
into pieces of about as many nodes each, in the scratch directory, and reads
them one after the other into the one tile sort. The read stage's memory and
its node store, the largest thing a compile reads at random, are then one
piece's. An object that several pieces hold is rendered from the piece its
anchor is in (a node's place, a way's first node, a relation's first member
way's), and its order in the sort comes from its OSM ID, so the archive is the
same byte for byte.

`auto` reads the extract whole when memory holds its read stage and at least
60% of its node store, and otherwise takes the fewest pieces whose node store
stays in page cache. While one piece is rendered the next one's first pass
runs, so the pieces after the first cost little more than their own objects.

Measured on 2027-01-01 in a cloud container (4 vCPU, 15 GiB, Linux),
openstreetmap.fr Poland (2.45 GB), `--omit-sources all`, 4 threads, page cache
dropped before each run, one run each. "Limit" is `--memory`, with the compile
in a cgroup of 7% more, which charges page cache too. Every archive is
byte-identical.

| Limit | Mode | Split | Read stage | Compile | Peak anonymous | Scratch |
|---|---|---|---|---|---|---|
| none | whole | – | 83 s | 146 s | 615 MiB | 3.2 GiB |
| 2 GiB | whole | – | 115 s | 169 s | 610 MiB | 3.2 GiB |
| | `auto`, 5 shards | 32 s | 74 s | 161 s | 859 MiB | 2.8 GiB |
| 1.5 GB | whole | – | 161 s | 232 s | 551 MiB | 3.2 GiB |
| | `auto`, 10 shards | 33 s | 79 s | 168 s | 728 MiB | 2.5 GiB |

- A split costs about what the read stage gains at 2 GiB, and pays below it.
  With memory to spare it only costs, which is why `auto` leaves it out.
- The shards' time hardly changes with the memory: each piece's node store
  fits either way.

Europe on GitHub's `ubuntu-24.04` runners (4 vCPU, 16 GB, no limit set), from
Geofabrik's extract of 2026-12-31 (35.8 GB), with the supplemental datasets
and one command, `compile europe.osm.pbf --shards …`. One run each, on
different runners, so the times don't compare.

| Mode | CPU | Split | Read stage | Compile | Peak RSS | Disk beside the input |
|---|---|---|---|---|---|---|
| `auto`, 7 shards | EPYC 9V45 | 615 s | 1,677 s | 55 min 35 s | 8.7 GiB | 43.5 GiB |
| 64 shards | EPYC 7763 | 716 s | 2,072 s | 71 min 28 s | 4.1 GiB | 38.2 GiB |

- Both archives are the same 30.0 GB, byte for byte: 22.8 million tiles, which
  `verify` decoded. Read whole, the read stage would need about 35 GiB.
- The disk is the peak of the shards, the sort's runs, the datasets and the
  archive together. `--resume` keeps the shards longer and needs up to 32 GiB
  more.
- The peak RSS counts mapped files, such as the node store's pages, which the
  system can take back.

## Cost in an app's process

Measured once on 2026-11-04 on a laptop: AMD Ryzen 7 5800H (8 cores, 16
threads), 15 GiB of RAM, Linux, NVMe (btrfs), load under 3 at the start of
every run. One compile per process, through an app's compile host, which
calls `compile_basemap` with building levels on, the system allocator (no
mimalloc) and the real supplemental datasets, already unpacked and in the
page cache. These are Linux numbers; Apple silicon follows below.

| Extract | Threads | Time | Peak RSS | Peak anonymous | Peak scratch disk | Basemap + building levels |
|---|---|---|---|---|---|---|
| Monaco (`fixtures/monaco.osm.pbf`, 0.4 MiB) | 2 | 0.5 s | 72 MiB | – | under 1 MiB | 0.27 + 0.06 MiB |
| Monaco | 4 | 0.5 s | 81 MiB | – | under 1 MiB | 0.27 + 0.06 MiB |
| Monaco | 16 | 0.5 s | 86 MiB | – | under 1 MiB | 0.27 + 0.06 MiB |
| Monaco, no supplemental datasets | 2 | 0.2 s | 39 MiB | – | under 1 MiB | 0.24 + 0.06 MiB |
| Małopolskie (Geofabrik, 194 MiB) | 2 | 60.7 s | 713 MiB | 546 MiB | 1050 MiB | 146.5 + 26.3 MiB |
| Małopolskie | 4 | 34.0 s | 841 MiB | 799 MiB | 1038 MiB | |
| Małopolskie | 16 | 21.7 s | 1285 MiB | 1174 MiB | 1050 MiB | |
| Małopolskie, no supplemental datasets | 16 | 22.4 s | 1297 MiB | 1121 MiB | 1040 MiB | 146.3 + 26.3 MiB |

- Peak RSS is `ru_maxrss`; about 380 MiB of it is file-backed (the
  memory-mapped extract and the program), which a phone can drop. Peak
  anonymous is `RssAnon` sampled every 0.5 s, nearer what counts against an
  iPhone's memory limit (– where the run was too short to sample).
- Scratch disk is the whole staging directory, sampled every 0.5 s: the
  scratch and the archive as it is written. In 0.1.2 it peaks in
  `write_tiles`, at 5.4 times the extract; see Scratch disk below for what
  changed since.
- Stages with 2 threads: `index_osm` 2.0 s, `read_osm` 29.4 s, `write_tiles`
  24.1 s, `building_levels` 2.4 s, and 2.6 s before them (starting, the
  supplemental datasets). With 16: 1.9, 8.8, 9.3 and 1.5 s.
- `building_levels` is the compile's memory peak (546 MiB with 2 threads,
  against 333 MiB in `read_osm`; 799 against 462 with 4, 1174 against 905
  with 16).
- The supplemental datasets, once unpacked and cached, cost an inland
  region almost nothing in time or memory; they cost disk: 1.45 GB of
  downloads unpacked into another 2.23 GB.

## Scratch disk

Measured on 2026-11-19 on a cloud VM: 4 vCPUs (Intel Xeon, 2.1 GHz), 15 GiB
of RAM, Linux, ext4. Command line (mimalloc), `--omit-sources all`,
Małopolskie (Geofabrik, 2026-11-18, 194 MiB). Each figure is the median of
three runs, interleaved so that every build saw the same machine. Peak RSS is
`ru_maxrss`, peak anonymous is `RssAnon`, and scratch disk is the output's
directory (scratch and partial archive), both sampled every 0.25 s.

| Build | Threads | Time | Peak RSS | Peak anonymous | Peak scratch disk |
|---|---|---|---|---|---|
| 0.1.2 | 2 | 51.4 s | 750 MiB | 371 MiB | 1049 MiB (5.4×) |
| Node store deleted after `read_osm` | 2 | 51.4 s | 759 MiB | 379 MiB | 898 MiB (4.6×) |
| And zstd sort runs | 2 | 52.1 s | 751 MiB | 371 MiB | 590 MiB (3.0×) |
| 0.1.2 | 4 | 28.4 s | 872 MiB | 491 MiB | 1047 MiB (5.4×) |
| Node store deleted after `read_osm` | 4 | 28.4 s | 867 MiB | 487 MiB | 890 MiB (4.6×) |
| And zstd sort runs | 4 | 28.6 s | 876 MiB | 496 MiB | 581 MiB (3.0×) |

- Every run wrote the same archive, byte for byte (146 MiB).
- What fills the scratch directory, at 4 threads: the node store, 370 MiB,
  from `index_osm` to the end of `read_osm`; the sort runs, 534 MiB raw or
  about 220 MiB compressed, from `read_osm` to the end of `write_tiles`; and
  the archive, written in `write_tiles`. 0.1.2 kept the node store to the
  end, so all three met in `write_tiles`.
- The peak is now at the end of `read_osm`: the node store and the
  compressed runs. Smaller still needs a smaller node store, which lives in
  `osm-pbf-ingest`.
- The runs compress 2.4 times at zstd level 1; level 3 gets 2.5 and 1 MiB
  blocks no more than 64 KiB ones, so the fastest level and small blocks
  (64 KiB of memory for each run a merge has open) stay.
- 16 threads were not measured here.

### Columnar sort runs

Measured on 2026-11-19 on the same kind of cloud VM (4 vCPUs, 15 GiB, ext4),
command line (mimalloc), `--omit-sources all`, Małopolskie (2026-11-18,
194 MiB), this time with the packed node store of `osm-pbf-ingest` 0.3. Each
figure is the median of three runs, interleaved; scratch disk is the output's
directory, sampled every 0.1 s.

| Build | Threads | Time | Peak scratch disk | Sort runs |
|---|---|---|---|---|
| 0.1.3 | 2 | 52.8 s | 369 MiB (2.0×) | 225 MiB |
| Columnar sort runs | 2 | 52.5 s | 312 MiB (1.7×) | 168 MiB |
| 0.1.3 | 4 | 29.3 s | 369 MiB (2.0×) | 225 MiB |
| Columnar sort runs | 4 | 29.9 s | 312 MiB (1.7×) | 168 MiB |

- Every run wrote the same archive, byte for byte (146 MiB).
- 0.1.3 already peaked at 2.0 times the extract, not 3.0: the node store is
  146 MiB, not 370. The peak is at the end of `read_osm` (node store and
  runs) and, about as high, at the end of `write_tiles` (runs and archive).
- The runs hold 535 MiB of records as frames. zstd on the frame stream made
  that 225 MiB (2.4×); the columnar blocks make it 168 MiB (3.2×). A block
  spreads its records over seven streams, each its own zstd frame: sort keys
  and insertion sequences as deltas from the previous record, then the
  payload's fixed fields, counts, coordinates, attribute keys and attribute
  values. A polygon ring's last point, always its first again, is left out.
- What is left is mostly coordinates, which zstd barely shrinks (138 MiB of
  varints to 118 MiB, before closing points were left out). Splitting x from y, or low from high bytes, saved under 2%;
  256 KiB blocks save 2.5% and cost each open reader four times the memory.

### Sorting and merging by feature and tile

Since 2026-12-23. A feature that falls in several tiles gives each of them a
record, and the records differ only in their geometry. Three changes use that:

- A sort buffer holds what a feature's records share (layer, sort key, IDs and
  attributes) once, and each record points back to it. A record's frame takes
  about 42 bytes instead of 65, so a buffer holds more records and the sort
  spills fewer runs. Coordinates are encoded straight into the buffer.
- A run names the tile and layer once for each group of records, and leaves
  out the source ordinals that follow from the OSM IDs. A record's place in
  the sort takes about 1.9 bytes of a run instead of 3.8.
- The final merge hands each encoder thread a whole tile, as pieces of the
  runs' decoded blocks, and the thread merges the tile's records. The one
  thread that merged every record used to be 12 s of Poland's CPU time.

Measured on 2026-12-23 in a cloud container (4 vCPU, 15 GiB, Linux), 4
threads, `--omit-sources all`. Every archive is byte-identical to main's.

| Compile | Build | CPU | Sort and spill | Run decoding | Merging | Encoding | Raw frames |
|---|---|---|---|---|---|---|---|
| Poland (2.45 GB) | before | 588 s | 31.7 s | 22.5 s | 12.2 s | 229 s | 6.7 GB |
| | after | 513 s | 28.0 s | 13.5 s | 3.2 s | 187 s | 4.3 GB |
| Małopolskie, Europe's buffers | before | 53.2 s | 3.3 s | 2.1 s | 0.8 s | 18.0 s | 604 MB |
| | after | 49.1 s | 1.9 s | 1.3 s | 0.1 s | 16.8 s | 387 MB |

- Poland is one run each; Małopolskie is the median of five, interleaved.
- With Europe's buffers (250 MB a worker) Małopolskie's peak RSS went from
  1425 to 975 MiB.
- The runs take 162 MB on disk for Małopolskie instead of 178.

## Building levels

Measured on 2026-11-19 on the cloud VM of "Scratch disk" (4 vCPUs, 15 GiB),
command line (mimalloc), `building-levels` on the Małopolskie basemap above
(146 MiB). Each figure is the median of three runs, interleaved. Both builds
wrote the same archive, byte for byte, and the same report.

| Build | Threads | Time | Peak RSS |
|---|---|---|---|
| 0.1.3 | 1 | 5.87 s | 310 MiB |
| Tile at a time, grids by quadrant | 1 | 4.93 s | 88 MiB |
| 0.1.3 | 2 | 3.24 s | 400 MiB |
| Tile at a time, grids by quadrant | 2 | 2.81 s | 132 MiB |
| 0.1.3 | 4 | 1.57 s | 541 MiB |
| Tile at a time, grids by quadrant | 4 | 1.29 s | 195 MiB |
| 0.1.3 | 16 | 1.70 s | 1179 MiB |
| Tile at a time, grids by quadrant | 16 | 1.44 s | 544 MiB |

- 0.1.3 read the whole basemap into memory, and each thread held every grid
  of its z11 tile at once: sixteen z13, four z12 and one z11, 2.5 MiB each.
  Now tiles are read one at a time, a z11 tile's z14 tiles go quadrant by
  quadrant, so one grid a zoom is open, and finished grids are filled again
  rather than freed. The gzipped tiles, held until the archive is written,
  no longer keep the encoder's spare room.
- What is left grows with threads mostly through mimalloc keeping freed
  memory for a while: with the system allocator the same pass peaks at
  74 MiB on 4 threads and 206 MiB on 16.
- In `compile --building-levels` on 4 threads, peak anonymous memory went
  from 537 to 469 MiB (two runs each), and building levels are no longer
  the compile's peak.

## On Apple silicon

Measured on 2026-11-17 on an Apple M5 (10 cores, 16 GB, macOS 27.2.1), in
a throwaway SwiftUI app on the iOS 27 simulator (iPhone 18 Pro), which runs
on the Mac's CPU. The app calls `compile_basemap` through a static library
(system allocator) on 4 threads, with the extract and the supplemental
datasets in its Documents folder. Małopolskie is Geofabrik's extract of
2026-11-02 (194 MiB). Peak RSS is the whole app's, SwiftUI included.

| Run | Time | Peak RSS | Basemap + building levels |
|---|---|---|---|
| Datasets and building levels, first run (extracts the datasets) | 26.7 s | 890 MiB | 146.3 + 26.3 MiB |
| Datasets and building levels, datasets already extracted | 20.5 s | 871 MiB | 146.3 + 26.3 MiB |
| No supplemental datasets, no building levels | 20.9 s | 845 MiB | 146.1 MiB |
| macOS command line (mimalloc), as the second run | 16.1 s | 783 MiB | the same bytes as the simulator's |

- Stages of the second run: `read_sources` 0.9 s (8.7 s in the first,
  extracting), `index_osm` 0.6 s, `read_osm` 8.8 s, `write_tiles` 8.9 s,
  `building_levels` 1.1 s.
- Every archive passed `verify`'s checks, and the scratch directory was
  empty afterwards.
- Monaco (`fixtures/monaco.osm.pbf`, no supplemental datasets) took 0.13 s
  in the simulator, again byte-identical to macOS.
- The phone measured below is faster than this on Małopolskie (17.0 s),
  with a newer library.

## On an iPhone

Measured on 2026-11-24 on an iPhone 17 (`iPhone18,3`, 6 cores, 7.5 GiB,
iOS 27.2.1, not in Low Power Mode), with the device test app in
`ios/DeviceTest`, which calls `compile_basemap` through the C ABI
(`osm-tile-compiler-ffi` 0.3.0, ABI 1, release XCFramework, system
allocator) on 4 threads. No supplemental datasets, no building levels.
Małopolskie is Geofabrik's extract of 2026-11-18 (194 MiB), copied into the
app's Documents. One run each, launched from the home screen without a
debugger; the thermal state was nominal before and after every run.

| Region | Time | CPU | Peak footprint | Least available | Peak resident | Archive | First render |
|---|---|---|---|---|---|---|---|
| Monaco (`fixtures/monaco.osm.pbf`) | 0.09 s | 0.2 s | 33 MiB | 3343 MiB | 78 MiB | 0.2 MiB | 0.64 s |
| Kraków centre (area of Małopolskie, `near_area`) | 2.1 s | 8.6 s | 198 MiB | 3178 MiB | 488 MiB | 5.8 MiB | 0.07 s |
| Małopolskie, whole extract | 17.0 s | 73.4 s | 171 MiB | 3205 MiB | 633 MiB | 146.4 MiB | 0.08 s |

- Peak footprint is `phys_footprint` sampled every 100 ms during the
  compile: what iOS's memory limit counts, for the whole app, SwiftUI
  included (23 to 35 MiB before the compile). It leaves out file-backed
  pages such as the memory-mapped extract, so it is not comparable with the
  peak RSS of the tables above. Peak resident is the process's
  `resident_size_max`, the nearer figure to those.
- Least available is the lowest `os_proc_available_memory()` during the
  compile: the app stayed more than 3 GiB under its limit, without the
  increased-memory-limit entitlement.
- Stages: Kraków centre `index_osm` 0.6 s, `read_osm` 1.0 s, `write_tiles`
  0.3 s (bounds 19.88–20.01 E, 50.03–50.09 N); Małopolskie 0.3, 9.8 and
  6.7 s. Against the simulator on the M5 (0.1.x, 8.8 s reading and 8.9 s
  writing), the gain is in `write_tiles`.
- The Kraków area peaks above the whole extract, plausibly because a
  `near_area` read holds the area's tagged nodes from the first pass until
  the second (central Kraków is dense in POIs and addresses); not measured
  further.
- Writing the offline style pack (`write_style_pack`, glyphs and sprite
  fetched over Wi-Fi, 2.0 to 4.0 MB) took 0.9 to 1.6 s.
- First render is MapLibre Native's first full render of the archive
  through a `pmtiles://file://` URL, from opening the map.
- The scratch directory was empty after every run. The runs are in the
  app's `Documents/runs.jsonl`.
- Not measured yet: the supplemental datasets on the phone, building
  levels, other thread counts and iPhones with less memory.

## Cancelling

Cancelling Małopolskie on 4 threads with `examples/compile_basemap.rs`
(`--cancel-at STAGE --after SECONDS`) returned in 0.17 s (`index_osm`),
0.11 s (`read_osm`), 0.10–0.41 s (`write_tiles`, the longest while the
heavy low-zoom tiles are encoded) and 0.08 s (`building_levels`), leaving
no files.
