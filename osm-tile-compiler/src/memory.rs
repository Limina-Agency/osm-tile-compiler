//! How much memory the machine can still give this process, for sizing
//! buffers that would otherwise use a fixed, conservative size.

/// Bytes this process can still allocate without the system swapping or
/// reclaiming, as far as the platform says; `None` where it can't tell.
///
/// Linux: `MemAvailable`, lowered to the room left under a cgroup memory
/// limit. The cgroup's own count includes page cache charged to it, which the
/// kernel drops before it reclaims anything else, so the room is the limit
/// less the usage without the file pages no process maps. Those include the
/// active ones, which a compile that has just read a large extract holds by
/// the gigabyte: leaving them in made the room, and the sort buffers sized
/// from it, swing with whatever was read last. macOS: free, inactive, purgeable and speculative pages, the
/// ones the kernel hands out without compressing or swapping; half the
/// installed memory where that can't be read. Windows: the available
/// physical memory.
/// Phones say `None`: an app's share of memory there is far below what the
/// system reports, and going over it gets the app killed.
pub(crate) fn available_bytes() -> Option<u64> {
    platform::available_bytes().filter(|&bytes| bytes > 0)
}

/// How many files the process may have open at once, where the system says.
pub(crate) fn open_file_limit() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut limit = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
        // SAFETY: `limit` is an rlimit the call fills.
        let status = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) };
        // SAFETY: the call succeeded.
        #[allow(clippy::unnecessary_cast)] // the field's width differs by system
        (status == 0).then(|| unsafe { limit.assume_init() }.rlim_cur as u64)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;

    pub(super) fn available_bytes() -> Option<u64> {
        let meminfo = fs::read_to_string("/proc/meminfo").ok();
        let system = meminfo.as_deref().and_then(mem_available);
        let cgroup = fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|groups| cgroup_room(&groups, |path| fs::read_to_string(path).ok()));
        match (system, cgroup) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// `MemAvailable` from `/proc/meminfo`, in bytes.
    pub(super) fn mem_available(meminfo: &str) -> Option<u64> {
        let line = meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))?;
        let kib = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
        kib.checked_mul(1024)
    }

    /// The room left under this process's cgroup memory limit, from its
    /// `/proc/self/cgroup` lines; `None` when no limit applies. `read` reads
    /// a control file.
    pub(super) fn cgroup_room(groups: &str, read: impl Fn(&str) -> Option<String>) -> Option<u64> {
        let number = |path: String| read(&path)?.trim().parse::<u64>().ok();
        for line in groups.lines() {
            let mut fields = line.splitn(3, ':');
            let (Some(id), Some(controllers), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let path = path.trim_end_matches('/');
            if id == "0" && controllers.is_empty() {
                // cgroup v2: "max" when unlimited, which fails to parse.
                let base = format!("/sys/fs/cgroup{path}");
                let limit = number(format!("{base}/memory.max"))?;
                let used = number(format!("{base}/memory.current")).unwrap_or(0);
                let cache = read(&format!("{base}/memory.stat"))
                    .and_then(|stat| unmapped_cache(&stat, ["file", "file_mapped", "shmem"]))
                    .unwrap_or(0);
                return Some(limit.saturating_sub(used.saturating_sub(cache)));
            }
            if controllers.split(',').any(|c| c == "memory") {
                // cgroup v1: an unlimited group reports a limit near 2^63.
                let base = format!("/sys/fs/cgroup/memory{path}");
                let limit = number(format!("{base}/memory.limit_in_bytes"))?;
                if limit >= 1 << 60 {
                    return None;
                }
                let used = number(format!("{base}/memory.usage_in_bytes")).unwrap_or(0);
                // `total_` counts the group's descendants too, as the usage does.
                let cache = read(&format!("{base}/memory.stat"))
                    .and_then(|stat| {
                        unmapped_cache(&stat, ["total_cache", "total_mapped_file", "total_shmem"])
                    })
                    .unwrap_or(0);
                return Some(limit.saturating_sub(used.saturating_sub(cache)));
            }
        }
        None
    }

    /// Page cache the kernel can drop without touching a mapping: the
    /// `[cache, mapped, shmem]` keys of a `memory.stat` file, cache less the
    /// mapped and shared-memory pages it counts. `None` without the cache key.
    pub(super) fn unmapped_cache(stat: &str, [cache, mapped, shmem]: [&str; 3]) -> Option<u64> {
        let value = |key| stat_value(stat, key).unwrap_or(0);
        Some(stat_value(stat, cache)?.saturating_sub(value(mapped) + value(shmem)))
    }

    /// The value of `key` in a cgroup `memory.stat` file.
    pub(super) fn stat_value(stat: &str, key: &str) -> Option<u64> {
        stat.lines().find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            (name == key).then(|| value.trim().parse().ok()).flatten()
        })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            old: *mut c_void,
            old_len: *mut usize,
            new: *mut c_void,
            new_len: usize,
        ) -> c_int;
    }

    pub(super) fn available_bytes() -> Option<u64> {
        reclaimable_pages().or_else(|| installed().map(|total| total / 2))
    }

    fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
        let mut value = 0u64;
        let mut len = size_of::<u64>();
        // SAFETY: the names asked for are integers of at most 64 bits;
        // `value` and `len` describe a buffer of that size, and no new
        // value is set.
        let status = unsafe {
            sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0 && (len == 4 || len == 8)).then_some(value)
    }

    fn installed() -> Option<u64> {
        sysctl_u64(c"hw.memsize")
    }

    /// Free, inactive, purgeable and speculative pages, which the kernel
    /// gives out without compressing or swapping anything: roughly what
    /// Activity Monitor shows as not under pressure.
    #[allow(deprecated)] // libc points to the mach2 crate for these.
    fn reclaimable_pages() -> Option<u64> {
        let mut stats = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = (size_of::<libc::vm_statistics64>() / size_of::<libc::integer_t>())
            as libc::mach_msg_type_number_t;
        // SAFETY: `stats` is a zeroed vm_statistics64 and `count` its size in
        // integers, as HOST_VM_INFO64 requires; the host port needs no release.
        let status = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_VM_INFO64,
                stats.as_mut_ptr().cast(),
                &raw mut count,
            )
        };
        if status != libc::KERN_SUCCESS {
            return None;
        }
        // SAFETY: the call succeeded and filled the structure.
        let stats = unsafe { stats.assume_init() };
        let page = sysctl_u64(c"hw.pagesize").filter(|&size| size > 0)?;
        let pages = u64::from(stats.free_count)
            + u64::from(stats.inactive_count)
            + u64::from(stats.purgeable_count)
            + u64::from(stats.speculative_count);
        Some(pages.saturating_mul(page)).filter(|&bytes| bytes > 0)
    }
}

#[cfg(windows)]
mod platform {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    pub(super) fn available_bytes() -> Option<u64> {
        let mut status = MemoryStatusEx {
            length: size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `status` is a MEMORYSTATUSEX with its length set, as the
        // call requires.
        let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
        (ok != 0).then_some(status.avail_phys)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    /// Android, iOS and other systems: unknown, so callers keep their fixed
    /// sizes.
    pub(super) fn available_bytes() -> Option<u64> {
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::platform::{cgroup_room, mem_available, stat_value, unmapped_cache};
    use std::collections::HashMap;

    #[test]
    fn reads_mem_available() {
        let meminfo =
            "MemTotal:       16000000 kB\nMemFree:  100 kB\nMemAvailable:   12000000 kB\n";
        assert_eq!(mem_available(meminfo), Some(12_000_000 * 1024));
        assert_eq!(mem_available("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn reads_cgroup_limits() {
        let files = HashMap::from([
            ("/sys/fs/cgroup/job/memory.max", "1000\n"),
            ("/sys/fs/cgroup/job/memory.current", "400\n"),
            ("/sys/fs/cgroup/free/memory.max", "max\n"),
            ("/sys/fs/cgroup/memory/v1/memory.limit_in_bytes", "2000\n"),
            ("/sys/fs/cgroup/memory/v1/memory.usage_in_bytes", "500\n"),
            (
                "/sys/fs/cgroup/memory/v1free/memory.limit_in_bytes",
                "9223372036854771712\n",
            ),
        ]);
        let read = |path: &str| files.get(path).map(|s| s.to_string());
        assert_eq!(cgroup_room("0::/job\n", read), Some(600));
        assert_eq!(cgroup_room("0::/free\n", read), None);
        assert_eq!(cgroup_room("4:memory:/v1\n1:cpu:/x\n", read), Some(1500));
        assert_eq!(cgroup_room("4:cpu,memory:/v1free\n", read), None);
        assert_eq!(cgroup_room("", read), None);
    }

    #[test]
    fn leaves_page_cache_out_of_cgroup_usage() {
        let files = HashMap::from([
            ("/sys/fs/cgroup/job/memory.max", "1000\n"),
            ("/sys/fs/cgroup/job/memory.current", "900\n"),
            (
                "/sys/fs/cgroup/job/memory.stat",
                "anon 300\nfile 600\nactive_file 400\ninactive_file 200\n\
                 file_mapped 50\nshmem 30\n",
            ),
            ("/sys/fs/cgroup/memory/v1/memory.limit_in_bytes", "2000\n"),
            ("/sys/fs/cgroup/memory/v1/memory.usage_in_bytes", "1900\n"),
            (
                "/sys/fs/cgroup/memory/v1/memory.stat",
                "cache 10\ntotal_rss 400\ntotal_cache 1500\ntotal_mapped_file 200\n\
                 total_shmem 100\ntotal_active_file 900\n",
            ),
        ]);
        let read = |path: &str| files.get(path).map(|s| s.to_string());
        // 900 used, 600 of it cache, active or not, less 80 mapped or shared:
        // 380 held.
        assert_eq!(cgroup_room("0::/job\n", read), Some(620));
        // v1 takes the hierarchical figures, as the usage is: 1900 less 1200.
        assert_eq!(cgroup_room("4:memory:/v1\n", read), Some(1300));
    }

    #[test]
    fn counts_unmapped_cache() {
        let keys = ["file", "file_mapped", "shmem"];
        assert_eq!(unmapped_cache("file 10\nfile_mapped 3\n", keys), Some(7));
        assert_eq!(
            unmapped_cache("file 10\nfile_mapped 8\nshmem 8\n", keys),
            Some(0)
        );
        assert_eq!(unmapped_cache("anon 10\n", keys), None);
    }

    #[test]
    fn reads_memory_stat_values() {
        let stat = "file 10\ninactive_file 7\ntotal_inactive_file 9\n";
        assert_eq!(stat_value(stat, "inactive_file"), Some(7));
        assert_eq!(stat_value(stat, "total_inactive_file"), Some(9));
        assert_eq!(stat_value(stat, "missing"), None);
    }

    #[test]
    fn this_machine_reports_memory() {
        assert!(super::available_bytes().is_some_and(|bytes| bytes > 0));
    }
}
