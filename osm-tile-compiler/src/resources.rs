//! The compile's resource plan: one memory budget split into what the read
//! stage holds, the threads' scratch, the tile sort's buffers and the page
//! cache left for the node store, plus the scratch and output disk space the
//! compile will need.
//!
//! The figures per byte of input PBF come from compiles of openstreetmap.fr
//! extracts (Poland, Germany) and Geofabrik's regional ones; they lean high,
//! since files without object metadata pack more objects into each byte. A
//! compile of a small area of a large extract needs less sort, scratch and
//! archive space than planned, never more.

use crate::Shards;
use crate::basemap::BasemapRequest;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// The packed node store, as a share of the input: osm-pbf-ingest measures
/// about 0.75 bytes per PBF byte on Geofabrik extracts (0.68 on Poland's
/// openstreetmap.fr extract, which carries metadata).
const NODE_STORE_PER_PBF: (u64, u64) = (3, 4);
/// The sort runs on disk at the end of the read stage (Poland 0.82).
const RUNS_PER_PBF: (u64, u64) = (9, 10);
/// The archive (Poland 0.72).
const ARCHIVE_PER_PBF: (u64, u64) = (17, 20);
/// What the read stage holds in memory beside the sort and the node store:
/// the relations the profile reads, the membership indexes, the node store's
/// block index, the ways that relations join and the features kept for the
/// end. Poland (2.27 GiB): 0.92 GiB, 0.40, while every relation stayed and
/// member ways were vectors of IDs; half a GiB less since (0.19 to 0.23).
const INGEST_PER_PBF: (u64, u64) = (3, 10);
/// Of that, what pass 1 leaves (Poland 0.31 to 0.34 GiB, 0.14) and pass 2
/// adds on top.
const PASS2_PER_PBF: (u64, u64) = (3, 20);
/// Scratch a render or encode thread holds apart from its sort buffer:
/// decoded blocks, rendered geometry, allocator caches.
const PER_THREAD: u64 = 96 * MIB;
/// Below this much sort buffer per worker, fewer threads with larger
/// buffers beat more threads spilling tiny runs.
const MIN_SORT_PER_THREAD: u64 = 64 * MIB;
/// The sort's floor per worker (`pipeline::WORKER_SORT_BYTES`).
const SORT_FLOOR_PER_THREAD: u64 = 8 * MIB;
/// The sort spills about two bytes per input byte (`pipeline::SPILL_PER_INPUT_BYTE`)
/// and aims for 288 runs in all (`store::target_runs`): past the final merge's
/// fan-in of 384 the runs take an extra merge pass, which cost 31 to 48 s on
/// Germany. A worker's buffer holds a run's frames, about 42 bytes a record,
/// and room for a quarter more sort entries of 12 bytes than those need.
const SPILL_PER_PBF: u64 = 2;
const SORT_RUNS: u64 = 288;
const SORT_BUFFER_PER_FRAME: (u64, u64) = (7, 5);
/// Memory kept back from the budget for everything the plan does not count.
const HEADROOM_MIN: u64 = 512 * MIB;

/// A shard mode compile's shard files, zlib level
/// 1 and no object metadata (Poland: 2.32 GB from 2.44 GB, 0.95).
const SHARD_FILES_PER_PBF: (u64, u64) = (19, 20);
/// The largest of node-balanced shards against an
/// even share, with the objects copied across edges (Poland, 16 shards:
/// 1.23 times the mean way count, 2% more nodes; 64 shards: 1.35, 5.5%).
const SHARD_SKEW: (u64, u64) = (13, 10);
/// Below this share of the node store in page cache
/// the read stage slows down by more than a split costs (Poland: splitting
/// takes about 30% of the read stage; the read stage takes 1.5 times as long
/// with 60% cached).
const SHARD_BELOW_CACHED: f64 = 0.6;
/// [`Shards::Auto`] never splits inputs smaller than this.
const SHARD_MIN_PBF: u64 = GIB;

/// Where a compile's memory and disk go, worked out before it starts.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ResourcePlan {
    /// The cores the process may use.
    pub cores: usize,
    /// The threads the compile runs.
    pub threads: usize,
    /// Why `threads` is below `cores`, when the plan chose it.
    pub threads_reason: Option<String>,
    /// The memory the compile may use, after headroom; `None` where the
    /// platform doesn't say and none was asked for, which keeps the sort's
    /// fixed 8 MiB buffers.
    pub memory: Option<u64>,
    /// Whether `memory` is what the request asked for rather than what the
    /// machine has available.
    pub memory_requested: bool,
    /// What the read stage holds beside the sort and the node store.
    pub ingest: u64,
    /// All threads' scratch.
    pub thread_scratch: u64,
    /// The most the tile sort's buffers may hold together.
    pub sort: Option<u64>,
    /// The node store's size, and how much of it the page cache can hold.
    pub node_store: u64,
    pub node_store_cache: Option<u64>,
    /// Scratch space at its peak, the end of the read stage.
    pub scratch: u64,
    /// The archive.
    pub archive: u64,
    /// Free space where the scratch and the archive go, and whether that is
    /// one disk.
    pub scratch_free: Option<u64>,
    pub output_free: Option<u64>,
    pub shared_disk: bool,
    /// Whether the request set the sort memory itself, which then stands.
    sort_requested: bool,
    /// The shards the compile reads its extract in, when `sharded`; else the
    /// ones that would fit the read stage in the budget, when reading the
    /// extract whole does not.
    pub shards: Option<ShardPlan>,
    /// Whether the compile reads its extract in `shards`, as
    /// [`BasemapRequest::shards`] asked. `ingest`, `node_store` and `scratch`
    /// are then the largest shard's and the sharded compile's.
    pub sharded: bool,
}

/// An extract split into shards of about as many nodes each, which are read
/// one after the other (see [`BasemapRequest::shards`]).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ShardPlan {
    pub count: usize,
    /// What the largest shard's read stage holds, its node store cached.
    pub per_shard: u64,
    /// What one read stage over the whole input would hold, likewise.
    pub unsharded: u64,
    /// The shard files on the scratch disk.
    pub files: u64,
}

/// What the plan is worked out from, apart from the machine.
struct Inputs {
    pbf_bytes: u64,
    merged_inputs: bool,
    memory: Option<u64>,
    sort_memory: Option<u64>,
    threads: Option<usize>,
    shards: Option<Shards>,
    /// Whether the shards stay until all are read.
    resume: bool,
}

impl ResourcePlan {
    /// The plan for `request`. With `threads` the compile runs that many;
    /// without, as many as the cores allow and memory supports.
    pub fn for_request(request: &BasemapRequest, threads: Option<usize>) -> Self {
        let pbf_bytes = request.input_bytes();
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let (memory, memory_requested) = match request.memory {
            Some(bytes) => (Some(bytes), true),
            None => (crate::memory::available_bytes(), false),
        };
        let mut plan = Self::work_out(
            &Inputs {
                pbf_bytes,
                merged_inputs: !request.extra_inputs.is_empty(),
                memory,
                sort_memory: request.sort_memory,
                threads,
                shards: request.shards,
                resume: request.resume,
            },
            cores,
        );
        plan.memory_requested = memory_requested;
        plan.scratch_free = free_space(&request.temp_dir);
        plan.output_free = free_space(&request.output);
        plan.shared_disk = same_disk(&request.temp_dir, &request.output);
        plan
    }

    fn work_out(inputs: &Inputs, cores: usize) -> Self {
        let split = |count| {
            let shards = Self::shard_plan(inputs.pbf_bytes, count as u64);
            Self::for_reads(inputs, cores, Some(shards))
        };
        if let Some(Shards::Count(count)) = inputs.shards {
            return split(count);
        }
        let mut whole = Self::for_reads(inputs, cores, None);
        // Judged with the threads a shard's read stage leaves room for: the
        // whole extract's may have pushed some out.
        if split(Shards::MAX).holds_whole(inputs) {
            return whole;
        }
        let fewest = (Shards::MIN..Shards::MAX)
            .map(split)
            .find(|plan| plan.node_store_cached() == Some(1.0))
            .unwrap_or_else(|| split(Shards::MAX));
        if inputs.shards.is_some() {
            return fewest;
        }
        whole.shards = fewest.shards;
        whole
    }

    /// The plan for reading the input whole, or in `sharded`.
    fn for_reads(inputs: &Inputs, cores: usize, sharded: Option<ShardPlan>) -> Self {
        let share = |(num, den): (u64, u64)| inputs.pbf_bytes / den * num;
        // What one read stage takes of the input's share.
        let one_read = |bytes: u64| match &sharded {
            Some(shards) => largest_shard(bytes, shards.count as u64),
            None => bytes,
        };
        let node_store = one_read(share(NODE_STORE_PER_PBF));
        let ingest = one_read(share(INGEST_PER_PBF));
        let runs = share(RUNS_PER_PBF);
        let merged = if inputs.merged_inputs {
            inputs.pbf_bytes
        } else {
            0
        };
        let scratch = match &sharded {
            None => node_store + runs + merged,
            // The runs take the place of the shards as they are read, unless
            // those stay; the next shard's node store is built beside one in
            // use. The merged extract goes once it is split.
            Some(shards) => {
                let reading = if inputs.resume {
                    shards.files + runs
                } else {
                    shards.files.max(runs) + largest_shard(runs, shards.count as u64)
                };
                (merged + shards.files).max(reading + 2 * node_store)
            }
        };
        let memory = inputs
            .memory
            .map(|bytes| bytes.saturating_sub((bytes / 10).max(HEADROOM_MIN)));
        let cores = cores.max(1);
        let (threads, threads_reason) = match (inputs.threads, memory) {
            (Some(threads), _) => (threads.max(1), None),
            (None, Some(memory)) => {
                let fits = memory.saturating_sub(ingest) / (PER_THREAD + MIN_SORT_PER_THREAD);
                let threads = usize::try_from(fits).unwrap_or(usize::MAX).clamp(1, cores);
                let reason = (threads < cores).then(|| {
                    format!(
                        "{threads} of {cores} cores: each thread needs about {} MiB beside \
                         the read stage's {}",
                        (PER_THREAD + MIN_SORT_PER_THREAD) / MIB,
                        gib(ingest)
                    )
                });
                (threads, reason)
            }
            (None, None) => (cores, None),
        };
        let thread_scratch = PER_THREAD * threads as u64;
        let left = memory.map(|memory| memory.saturating_sub(ingest + thread_scratch));
        let sort = inputs
            .sort_memory
            .or_else(|| left.map(|left| sort_ceiling(left, inputs.pbf_bytes, node_store, threads)));
        let node_store_cache = left.map(|left| left.saturating_sub(sort.unwrap_or(0)));
        Self {
            cores,
            threads,
            threads_reason,
            memory,
            memory_requested: false,
            ingest,
            thread_scratch,
            sort,
            node_store,
            node_store_cache,
            scratch,
            archive: share(ARCHIVE_PER_PBF),
            scratch_free: None,
            output_free: None,
            shared_disk: false,
            sort_requested: inputs.sort_memory.is_some(),
            sharded: sharded.is_some(),
            shards: sharded,
        }
    }

    /// Whether one read stage over the whole input, beside this plan's threads
    /// and a sort of 64 MiB for each, would keep enough of its node store in
    /// page cache; also when the input is small or the memory is not known.
    fn holds_whole(&self, inputs: &Inputs) -> bool {
        let Some(memory) = self.memory.filter(|_| inputs.pbf_bytes >= SHARD_MIN_PBF) else {
            return true;
        };
        let share = |(num, den): (u64, u64)| inputs.pbf_bytes / den * num;
        let sort = MIN_SORT_PER_THREAD * self.threads as u64;
        let cached = memory.saturating_sub(self.thread_scratch + sort + share(INGEST_PER_PBF));
        cached as f64 >= share(NODE_STORE_PER_PBF) as f64 * SHARD_BELOW_CACHED
    }

    fn shard_plan(pbf_bytes: u64, count: u64) -> ShardPlan {
        let share = |(num, den): (u64, u64)| pbf_bytes / den * num;
        let unsharded = share(INGEST_PER_PBF) + share(NODE_STORE_PER_PBF);
        ShardPlan {
            count: count as usize,
            per_shard: largest_shard(unsharded, count),
            unsharded,
            files: share(SHARD_FILES_PER_PBF),
        }
    }

    /// The shards the compile splits its extract into, if it does.
    pub fn shard_count(&self) -> Option<usize> {
        let shards = self.shards.as_ref().filter(|_| self.sharded)?;
        Some(shards.count)
    }

    /// What the read stage still needs once pass 1 is done, so that the sort
    /// can be resized from the memory the process actually holds then.
    pub(crate) fn budget(&self, pbf_bytes: u64) -> Option<Budget> {
        if self.sort_requested {
            return None;
        }
        Some(Budget {
            memory: self.memory?,
            pass2: pbf_bytes / PASS2_PER_PBF.1 * PASS2_PER_PBF.0,
            thread_scratch: self.thread_scratch,
            threads: self.threads,
            pbf_bytes,
            node_store: pbf_bytes / NODE_STORE_PER_PBF.1 * NODE_STORE_PER_PBF.0,
        })
    }

    /// The fraction of the node store the page cache can hold, 0 to 1.
    pub fn node_store_cached(&self) -> Option<f64> {
        let cache = self.node_store_cache?;
        Some(if self.node_store == 0 {
            1.0
        } else {
            (cache as f64 / self.node_store as f64).min(1.0)
        })
    }

    /// The plan in a few lines fit to show before a compile.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match self.memory {
            Some(memory) => {
                let cache = self.node_store_cache.unwrap_or(0);
                let node_store = if cache >= self.node_store {
                    format!("node store ~{} fits in page cache", gib(self.node_store))
                } else {
                    format!(
                        "node store cache ~{} of ~{} ({:.0}%)",
                        gib(cache),
                        gib(self.node_store),
                        self.node_store_cached().unwrap_or(0.0) * 100.0
                    )
                };
                lines.push(format!(
                    "Memory {} ({}): read stage ~{}, {} threads ~{}, sort up to {}, {node_store}",
                    gib(memory),
                    if self.memory_requested {
                        "requested"
                    } else {
                        "available, less headroom"
                    },
                    gib(self.ingest),
                    self.threads,
                    gib(self.thread_scratch),
                    self.sort.map_or("8 MiB a thread".into(), gib),
                ));
            }
            None => lines.push(format!(
                "Memory: not known on this system; the sort keeps {}, node store ~{}",
                self.sort
                    .map_or("8 MiB buffers a thread".to_string(), |sort| format!(
                        "buffers of up to {} in all",
                        gib(sort)
                    )),
                gib(self.node_store)
            )),
        }
        match &self.shards {
            Some(shards) if self.sharded => lines.push(format!(
                "Shards: split into {} (~{} of files), read one at a time at ~{} each; the \
                 extract whole would take ~{}",
                shards.count,
                gib(shards.files),
                gib(shards.per_shard),
                gib(shards.unsharded),
            )),
            Some(shards) => lines.push(format!(
                "Shards: none; reading the extract whole takes ~{}, and --shards auto would \
                 split it into {} of ~{} each",
                gib(shards.unsharded),
                shards.count,
                gib(shards.per_shard),
            )),
            None => {}
        }
        let free = |free: Option<u64>| {
            free.map_or("free space unknown".into(), |f| format!("{} free", gib(f)))
        };
        if self.shared_disk {
            lines.push(format!(
                "Disk: ~{} scratch and ~{} archive on one disk ({})",
                gib(self.scratch),
                gib(self.archive),
                free(self.scratch_free)
            ));
        } else {
            lines.push(format!(
                "Disk: ~{} scratch ({}), ~{} archive ({})",
                gib(self.scratch),
                free(self.scratch_free),
                gib(self.archive),
                free(self.output_free)
            ));
        }
        lines.push(match &self.threads_reason {
            Some(reason) => format!("Threads: {reason}"),
            None => format!("Threads: {} of {} cores", self.threads, self.cores),
        });
        lines
    }

    /// What may make the compile slow or fail, worth saying before it starts.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(memory) = self.memory
            && memory < self.ingest + self.thread_scratch
        {
            warnings.push(format!(
                "the read stage needs about {} and the threads {}, more than the {} budget: \
                 the compile may swap or be stopped by the system; fewer threads, a smaller \
                 area or more memory would help",
                gib(self.ingest),
                gib(self.thread_scratch),
                gib(memory)
            ));
        }
        if let Some(cached) = self.node_store_cached()
            && cached < 0.5
            && self.node_store >= GIB
        {
            warnings.push(format!(
                "only about {:.0}% of the ~{} node store fits in the memory left over: \
                 expect the read stage to take longer (about 1.5x at 60% and 2x at 25% on an \
                 SSD; far longer on a spinning disk){}",
                cached * 100.0,
                gib(self.node_store),
                if self.shards.is_some() && !self.sharded {
                    "; --shards auto avoids that"
                } else {
                    ""
                }
            ));
        }
        let needed = |space: u64| space + space / 10;
        if self.shared_disk {
            if let Some(free) = self.scratch_free
                && free < needed(self.scratch + self.archive)
                && free >= self.scratch_floor().0
            {
                warnings.push(format!(
                    "the scratch and the archive may need about {} together, and the disk \
                     has {} free",
                    gib(self.scratch + self.archive),
                    gib(free)
                ));
            }
        } else {
            if let Some(free) = self.scratch_free
                && free < needed(self.scratch)
                && free >= self.scratch_floor().0
            {
                warnings.push(format!(
                    "the scratch may need about {} and its disk has {} free",
                    gib(self.scratch),
                    gib(free)
                ));
            }
            if let Some(free) = self.output_free
                && free < needed(self.archive)
            {
                warnings.push(format!(
                    "the archive may need about {} and its disk has {} free",
                    gib(self.archive),
                    gib(free)
                ));
            }
        }
        warnings
    }

    /// The least scratch space the compile can't do without, and what for: the
    /// shards, or the node store, which is built for the whole extract
    /// whatever the area.
    fn scratch_floor(&self) -> (u64, &'static str) {
        match &self.shards {
            Some(shards) if self.sharded => (shards.files, "the shards"),
            _ => (self.node_store, "the node store"),
        }
    }

    /// Why the compile can't start: its scratch disk can't hold even the node
    /// store, or the shards.
    pub fn disk_error(&self) -> Option<String> {
        let free = self.scratch_free?;
        let (floor, what) = self.scratch_floor();
        (free < floor).then(|| {
            format!(
                "the scratch directory's disk has {} free, and the compile needs about {} \
                 there for {what} alone ({} with the tile sort); free some space or \
                 pass a scratch directory on another disk",
                gib(free),
                gib(floor),
                gib(self.scratch)
            )
        })
    }
}

/// The largest shard's part of `bytes`, split into `count` shards.
fn largest_shard(bytes: u64, count: u64) -> u64 {
    bytes / count / SHARD_SKEW.1 * SHARD_SKEW.0
}

/// The part of the plan the read stage uses to resize the tile sort once
/// pass 1 has built what it keeps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Budget {
    memory: u64,
    /// What pass 2 is expected to add.
    pass2: u64,
    thread_scratch: u64,
    threads: usize,
    /// The whole input, which decides how much the one sort spills.
    pbf_bytes: u64,
    /// The node store this read stage reads at random.
    node_store: u64,
}

impl Budget {
    /// The budget for one shard's read stage, whose
    /// pass 2 adds its share of what the whole input's would.
    pub(crate) fn for_shard(&self, shard_bytes: u64, total_bytes: u64) -> Self {
        let share = shard_bytes as f64 / total_bytes.max(1) as f64;
        Self {
            pass2: (self.pass2 as f64 * share) as u64,
            node_store: (self.node_store as f64 * share) as u64,
            ..*self
        }
    }

    /// The sort's ceiling after pass 1, from the memory the process holds
    /// now; `None` where that can't be read.
    pub(crate) fn sort_after_index(&self) -> Option<u64> {
        let held = process_anonymous_bytes()?;
        let left = self
            .memory
            .saturating_sub(held + self.pass2 + self.thread_scratch);
        let sort = sort_ceiling(left, self.pbf_bytes, self.node_store, self.threads);
        if std::env::var_os("OSM_TILE_COMPILER_DEBUG_MEMORY").is_some() {
            eprintln!(
                "memory: {} held after pass 1, {} expected from pass 2, sort up to {}",
                gib(held),
                gib(self.pass2),
                gib(sort)
            );
        }
        Some(sort)
    }
}

/// The most the tile sort's `threads` buffers may hold together, out of the
/// `left` bytes that neither the read stage nor the threads' scratch takes.
/// The sort grows only as far as the compile needs (`SortBudget`), so this is
/// a ceiling. Half of `left` keeps the other half for the node store's pages,
/// which a large compile reads at random; a compile whose sort would spill
/// past the final merge's fan-in at that size takes what it needs instead,
/// as long as the node store keeps as much as it can use, up to a quarter.
/// An extra merge pass reads and writes every run again in order, which
/// costs less than a node store a quarter less cached.
fn sort_ceiling(left: u64, pbf_bytes: u64, node_store: u64, threads: usize) -> u64 {
    let threads = threads.max(1) as u64;
    let run = pbf_bytes.saturating_mul(SPILL_PER_PBF) / SORT_RUNS;
    let needed = run / SORT_BUFFER_PER_FRAME.1 * SORT_BUFFER_PER_FRAME.0 * threads;
    let room = left - node_store.min(left / 4);
    (left / 2)
        .max(needed.min(room))
        .max(SORT_FLOOR_PER_THREAD * threads)
}

/// Anonymous memory the process holds: its heap, not mapped files.
fn process_anonymous_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let kib = status
            .lines()
            .find_map(|line| line.strip_prefix("RssAnon:"))?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(kib * 1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn gib(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{} MiB", bytes.div_ceil(MIB))
    }
}

/// The nearest part of `path` that exists, so that a file or directory not
/// yet made is measured on the disk it will be made on.
fn existing(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    absolute.ancestors().find(|p| p.exists()).map(Into::into)
}

/// Free space for an unprivileged writer on the disk that holds `path`.
fn free_space(path: &std::path::Path) -> Option<u64> {
    let path = existing(path)?;
    platform::free_space(&path)
}

fn same_disk(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (existing(a), existing(b)) {
        (Some(a), Some(b)) => platform::same_disk(&a, &b),
        _ => false,
    }
}

#[cfg(unix)]
mod platform {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    pub(super) fn free_space(path: &Path) -> Option<u64> {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: `name` is a NUL-terminated path and `stats` a statvfs the
        // call fills.
        let status = unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) };
        if status != 0 {
            return None;
        }
        // SAFETY: the call succeeded.
        let stats = unsafe { stats.assume_init() };
        #[allow(clippy::unnecessary_cast)] // the field widths differ by system
        Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
    }

    pub(super) fn same_disk(a: &Path, b: &Path) -> bool {
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev(),
            _ => false,
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Path};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    pub(super) fn free_space(path: &Path) -> Option<u64> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `wide` is a NUL-terminated UTF-16 path; the totals may be
        // null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &raw mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }

    pub(super) fn same_disk(a: &Path, b: &Path) -> bool {
        let prefix = |p: &Path| match p.components().next() {
            Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_ascii_lowercase()),
            _ => None,
        };
        prefix(a).is_some() && prefix(a) == prefix(b)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::path::Path;

    pub(super) fn free_space(_: &Path) -> Option<u64> {
        None
    }

    pub(super) fn same_disk(_: &Path, _: &Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(pbf_gib: u64, memory_gib: Option<u64>, threads: Option<usize>) -> Inputs {
        Inputs {
            pbf_bytes: pbf_gib * GIB,
            merged_inputs: false,
            memory: memory_gib.map(|g| g * GIB),
            sort_memory: None,
            threads,
            shards: None,
            resume: false,
        }
    }

    #[test]
    fn a_small_extract_on_a_big_machine_keeps_every_core() {
        let plan = ResourcePlan::work_out(&inputs(1, Some(32), None), 16);
        assert_eq!(plan.threads, 16);
        assert_eq!(plan.threads_reason, None);
        assert!(plan.node_store_cached() == Some(1.0));
        assert!(plan.warnings().is_empty());
    }

    #[test]
    fn europe_on_a_16_gib_laptop_keeps_its_threads() {
        // 31 GiB of input: ~9.3 GiB read stage, ~23 GiB node store. Before
        // the read stage dropped the relations the profile never reads, it
        // left room for 2 threads.
        let plan = ResourcePlan::work_out(&inputs(31, Some(16), None), 8);
        assert_eq!(plan.threads, 8);
        assert!(plan.threads_reason.is_none());
        // The node store warning points to shard mode.
        let warnings = plan.warnings().join("\n");
        assert!(warnings.contains("--shards auto"), "{warnings}");
    }

    #[test]
    fn memory_caps_threads_only_when_it_must() {
        // 4 GiB of input on 4 GiB: about 1.8 GiB read stage leaves room for
        // about 11 threads of 160 MiB.
        let plan = ResourcePlan::work_out(&inputs(4, Some(4), None), 32);
        assert!(plan.threads < 32);
        assert!(plan.threads >= 1);
        assert!(plan.threads_reason.is_some());
        // Asked for, the count stands.
        let plan = ResourcePlan::work_out(&inputs(4, Some(4), Some(32)), 32);
        assert_eq!(plan.threads, 32);
    }

    #[test]
    fn the_sort_takes_half_of_what_is_left_and_never_below_its_floor() {
        let plan = ResourcePlan::work_out(&inputs(2, Some(16), Some(4)), 4);
        let memory = plan.memory.unwrap();
        let left = memory - plan.ingest - plan.thread_scratch;
        assert_eq!(plan.sort, Some(left / 2));
        assert_eq!(plan.node_store_cache, Some(left - left / 2));
        let tight = ResourcePlan::work_out(&inputs(8, Some(2), Some(4)), 4);
        assert_eq!(tight.sort, Some(4 * SORT_FLOOR_PER_THREAD));
        assert_eq!(tight.node_store_cache, Some(0));
    }

    #[test]
    fn a_sort_headed_past_one_merge_pass_takes_up_to_three_quarters() {
        // 10 GiB on 4 GiB: the read stage leaves about 130 MiB, half of which
        // would spill some 700 runs.
        let plan = ResourcePlan::work_out(&inputs(10, Some(4), Some(4)), 4);
        let left = plan.memory.unwrap() - plan.ingest - plan.thread_scratch;
        let sort = plan.sort.unwrap();
        assert!(sort > left / 2, "{sort} of {left}");
        assert!(plan.node_store_cache.unwrap() >= left / 4);
        // Short of what it needs, it stops at three quarters.
        assert_eq!(sort_ceiling(2 * GIB, 24 * GIB, 8 * GIB, 8), 3 * GIB / 2);
        // With room to spare it takes only what it needs.
        assert_eq!(sort_ceiling(64 * GIB, 4 * GIB, 3 * GIB, 4), 32 * GIB);
        // Runs of 114 MiB need 159 MiB a worker; the node store keeps its
        // quarter.
        let run = 16 * GIB * SPILL_PER_PBF / SORT_RUNS;
        assert_eq!(sort_ceiling(2 * GIB, 16 * GIB, GIB / 4, 8), run / 5 * 7 * 8);
    }

    #[test]
    fn an_explicit_sort_memory_wins() {
        let mut asked = inputs(2, Some(16), Some(4));
        asked.sort_memory = Some(123 * MIB);
        assert_eq!(ResourcePlan::work_out(&asked, 4).sort, Some(123 * MIB));
    }

    #[test]
    fn unknown_memory_keeps_the_old_behaviour() {
        let plan = ResourcePlan::work_out(&inputs(2, None, None), 6);
        assert_eq!(plan.threads, 6);
        assert_eq!(plan.sort, None);
        assert_eq!(plan.node_store_cache, None);
        assert!(plan.warnings().is_empty());
    }

    #[test]
    fn a_disk_too_small_for_the_node_store_is_an_error() {
        let mut plan = ResourcePlan::work_out(&inputs(10, Some(16), Some(4)), 4);
        plan.scratch_free = Some(plan.node_store - 1);
        assert!(plan.disk_error().is_some());
        plan.scratch_free = Some(plan.node_store + 1);
        assert!(plan.disk_error().is_none());
        plan.shared_disk = true;
        assert!(!plan.warnings().is_empty());
    }

    /// The plan with `--shards auto`.
    fn auto(mut inputs: Inputs, cores: usize) -> ResourcePlan {
        inputs.shards = Some(Shards::Auto);
        ResourcePlan::work_out(&inputs, cores)
    }

    #[test]
    fn auto_reads_what_fits_whole() {
        // Poland on 16 GiB, and an extract too small to be worth a split.
        for (bytes, memory_gib) in [(2_438_053_031, 16), (500 * MIB, 1)] {
            let whole = ResourcePlan::work_out(&inputs_bytes(bytes, memory_gib), 4);
            assert_eq!(whole.shards, None);
            let plan = auto(inputs_bytes(bytes, memory_gib), 4);
            assert_eq!(plan.shard_count(), None);
            assert_eq!(plan, whole);
        }
        // Nor does it guess where the memory is not known.
        assert_eq!(auto(inputs(31, None, None), 4).shard_count(), None);
    }

    #[test]
    fn poland_on_a_2_gib_budget_shards_a_few_ways() {
        let plan = auto(inputs_bytes(2_438_053_031, 2), 4);
        assert!((2..=8).contains(&plan.shard_count().unwrap()), "{plan:?}");
        let per_shard = plan.shards.as_ref().unwrap().per_shard;
        assert!(per_shard + plan.thread_scratch <= plan.memory.unwrap());
    }

    #[test]
    fn europe_on_16_gib_shards_so_each_read_stage_fits() {
        let whole = ResourcePlan::work_out(&inputs(31, Some(16), None), 8);
        let plan = auto(inputs(31, Some(16), None), 8);
        assert!((4..=32).contains(&plan.shard_count().unwrap()), "{plan:?}");
        // The ordinary plan advises the same, and doesn't do it.
        assert_eq!(whole.shard_count(), None);
        assert_eq!(whole.shards, plan.shards);
        assert!(whole.lines().iter().any(|l| l.contains("--shards auto")));
        let per_shard = plan.shards.as_ref().unwrap().per_shard;
        assert!(per_shard + plan.thread_scratch <= plan.memory.unwrap());
        assert_eq!(plan.node_store_cached(), Some(1.0));
        assert!(plan.warnings().is_empty(), "{:?}", plan.warnings());
        assert!(plan.lines().iter().any(|l| l.contains("split into")));
    }

    #[test]
    fn shards_keep_every_core_where_a_whole_read_cannot() {
        // Europe on 8 GiB: one read stage alone would take 9.3.
        let whole = ResourcePlan::work_out(&inputs(31, Some(8), None), 8);
        assert_eq!(whole.threads, 1);
        let plan = auto(inputs(31, Some(8), None), 8);
        assert_eq!(plan.threads, 8);
        assert!(plan.shard_count().unwrap() > 8);
    }

    #[test]
    fn a_count_asked_for_stands_and_needs_room_for_the_shards() {
        let mut asked = inputs(2, Some(64), Some(4));
        asked.shards = Some(Shards::Count(5));
        let mut plan = ResourcePlan::work_out(&asked, 4);
        assert_eq!(plan.shard_count(), Some(5));
        let files = plan.shards.as_ref().unwrap().files;
        assert!(plan.scratch > files);
        plan.scratch_free = Some(files - 1);
        assert!(plan.disk_error().unwrap().contains("for the shards"));
        // Shards kept for another attempt lie beside all of the sort's runs.
        asked.resume = true;
        assert!(ResourcePlan::work_out(&asked, 4).scratch > plan.scratch);
    }

    fn inputs_bytes(pbf_bytes: u64, memory_gib: u64) -> Inputs {
        Inputs {
            pbf_bytes,
            merged_inputs: false,
            memory: Some(memory_gib * GIB),
            sort_memory: None,
            threads: Some(4),
            shards: None,
            resume: false,
        }
    }

    #[test]
    fn this_machine_reports_free_space() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_space(dir.path()).is_some_and(|free| free > 0));
        assert!(free_space(&dir.path().join("not/yet/made")).is_some());
        assert!(same_disk(dir.path(), &dir.path().join("x")));
    }
}
