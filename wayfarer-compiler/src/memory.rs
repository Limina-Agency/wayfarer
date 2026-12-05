//! The memory this process may use: the machine's (Linux `/proc/meminfo`),
//! or less under a control group's limit (cgroup v2 `memory.max`, as a
//! container or `systemd-run -p MemoryMax=` sets it).

use std::path::PathBuf;

/// A `/proc/meminfo` field in bytes.
fn meminfo(field: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = text
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}

/// The control groups this process is in, innermost first, with their
/// memory limits: `(limit, anonymous memory in use)` for each one that sets
/// one.
fn cgroup_limits() -> Vec<(u64, u64)> {
    let Ok(text) = std::fs::read_to_string("/proc/self/cgroup") else {
        return Vec::new();
    };
    // cgroup v2: one line, "0::/path".
    let Some(path) = text.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Vec::new();
    };
    let mut dir = PathBuf::from("/sys/fs/cgroup").join(path.trim().trim_start_matches('/'));
    let mut limits = Vec::new();
    loop {
        let limit = std::fs::read_to_string(dir.join("memory.max"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok());
        if let Some(limit) = limit {
            let anon = std::fs::read_to_string(dir.join("memory.stat"))
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("anon "))
                        .and_then(|value| value.trim().parse::<u64>().ok())
                })
                .unwrap_or(0);
            limits.push((limit, anon));
        }
        if dir == std::path::Path::new("/sys/fs/cgroup") || !dir.pop() {
            break;
        }
    }
    limits
}

/// The memory this process may use in all, in bytes: the machine's, or a
/// control group's limit when lower.
pub(crate) fn memory_total() -> Option<u64> {
    let machine = meminfo("MemTotal");
    cgroup_limits()
        .into_iter()
        .map(|(limit, _)| limit)
        .chain(machine)
        .min()
}

/// The memory this process can still take, in bytes: the machine's
/// available memory (`MemAvailable`, which counts the page cache it can
/// reclaim), or under a control group's limit what anonymous memory leaves
/// of it (page cache in the group is reclaimed too), when lower.
pub(crate) fn memory_available() -> Option<u64> {
    let machine = meminfo("MemAvailable");
    cgroup_limits()
        .into_iter()
        .map(|(limit, anon)| limit.saturating_sub(anon))
        .chain(machine)
        .min()
}

/// The memory this process may use in all, in bytes, for callers outside
/// the crate (see `memory_total`); 8 GiB when it can't be read.
pub fn memory_total_or_default() -> u64 {
    memory_total().unwrap_or(8 << 30)
}
