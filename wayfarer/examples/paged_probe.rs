//! What each request of a corpus costs a freshly opened package in memory:
//! the package file's pages it brings in (read with `mincore`) and the
//! anonymous memory the process grows by (`RssAnon`), with its time.
//! Linux only.
//!
//!   paged_probe <routing.mrt> <corpus.json> [--mobile] [--cold]
//!               [--max-open-file-mib N] [--max-first-file-mib N]
//!               [--max-first-heap-mib N]
//!
//! `--cold` drops the package's pages from the page cache before the open
//! and reads it without readahead (`MADV_RANDOM`), so the file pages
//! counted are the ones the engine reads, and the numbers repeat run to
//! run. `--mobile` opens with the mobile memory profile. The corpus is the
//! gates' (`benchmarks/gates/<region>-corpus.json`): `origin` and
//! `destination` as [lng, lat], `profile` "wheeled" or "on_foot".
//!
//! Prints one line per request and a summary. With a bound given, exits 1
//! when the open brings in more file pages than it, or the first request
//! (the first drive, on a corpus that starts with one) brings in more file
//! pages or grows the heap by more than it.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("paged_probe reads /proc and mincore: Linux only");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Instant;

    use serde_json::Value;
    use wayfarer::{
        GeoPoint, LegRequest, MobilityProfile, RoutePackageMemoryProfile, RoutingEngine,
        RoutingPackage,
    };

    const MIB: f64 = (1 << 20) as f64;

    /// The address range of the largest mapping of `path` in this process.
    fn mapping_of(path: &Path) -> (usize, usize) {
        let path = std::fs::canonicalize(path).expect("package path");
        let path = path.to_str().expect("UTF-8 path");
        let maps = std::fs::read_to_string("/proc/self/maps").expect("/proc/self/maps");
        maps.lines()
            .filter(|line| line.ends_with(path))
            .filter_map(|line| {
                let (start, end) = line.split_whitespace().next()?.split_once('-')?;
                Some((
                    usize::from_str_radix(start, 16).ok()?,
                    usize::from_str_radix(end, 16).ok()?,
                ))
            })
            .max_by_key(|(start, end)| end - start)
            .expect("the package is mapped")
    }

    fn page_size() -> usize {
        // SAFETY: sysconf has no preconditions.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
    }

    /// Pages of the mapping resident now.
    fn resident_pages(map: (usize, usize)) -> usize {
        let page = page_size();
        let mut vec = vec![0u8; (map.1 - map.0).div_ceil(page)];
        // SAFETY: `map` is a live mapping of this process; `vec` has a byte
        // per page of it.
        let status =
            unsafe { libc::mincore(map.0 as *mut libc::c_void, map.1 - map.0, vec.as_mut_ptr()) };
        assert_eq!(status, 0, "mincore");
        vec.iter().filter(|byte| **byte & 1 == 1).count()
    }

    /// The process's anonymous resident memory, bytes.
    fn rss_anon() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").expect("/proc/self/status");
        status
            .lines()
            .find_map(|line| line.strip_prefix("RssAnon:"))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .map_or(0, |kib| kib << 10)
    }

    /// Drops the package's pages from the page cache.
    fn evict(path: &Path) {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path).expect("open package");
        // SAFETY: a valid descriptor; advice only.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }

    struct Case {
        label: String,
        origin: GeoPoint,
        destination: GeoPoint,
        profile: MobilityProfile,
    }

    fn corpus(path: &str) -> Vec<Case> {
        let corpus: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read corpus"))
                .expect("parse corpus");
        corpus
            .iter()
            .map(|entry| {
                let point = |key: &str| {
                    let pair = entry[key].as_array().expect("point");
                    GeoPoint::new(pair[1].as_f64().unwrap(), pair[0].as_f64().unwrap())
                };
                Case {
                    label: entry["label"].as_str().unwrap_or("case").to_string(),
                    origin: point("origin"),
                    destination: point("destination"),
                    profile: match entry["profile"].as_str() {
                        Some("on_foot") | Some("walking") => MobilityProfile::OnFoot,
                        _ => MobilityProfile::Wheeled,
                    },
                }
            })
            .collect()
    }

    pub(super) fn main() {
        let args = std::env::args().collect::<Vec<_>>();
        let path = Path::new(
            args.get(1)
                .expect("usage: paged_probe <routing.mrt> <corpus.json>"),
        );
        let cases = corpus(args.get(2).expect("corpus path"));
        let flag = |name: &str| args.iter().any(|arg| arg == name);
        let bound = |name: &str| {
            args.iter()
                .position(|arg| arg == name)
                .map(|at| args[at + 1].parse::<f64>().expect("a bound in MiB"))
        };
        let (cold, mobile) = (flag("--cold"), flag("--mobile"));
        let memory = if mobile {
            RoutePackageMemoryProfile::Mobile
        } else {
            RoutePackageMemoryProfile::Desktop
        };
        if cold {
            evict(path);
        }
        let page = page_size();
        let heap_at_start = rss_anon();
        let started = Instant::now();
        let package = Arc::new(RoutingPackage::open_with_profile(path, memory).expect("open"));
        let open_ms = started.elapsed().as_secs_f64() * 1e3;
        let map = mapping_of(path);
        if cold {
            // SAFETY: the package's own mapping; advice only.
            unsafe { libc::madvise(map.0 as *mut libc::c_void, map.1 - map.0, libc::MADV_RANDOM) };
        }
        let mut pages = resident_pages(map);
        let mut heap = rss_anon();
        let open_file_mib = (pages * page) as f64 / MIB;
        println!(
            "open {open_ms:.1} ms, file {open_file_mib:.1} MiB, heap +{:.1} MiB ({} MiB package, {})",
            heap.saturating_sub(heap_at_start) as f64 / MIB,
            ((map.1 - map.0) as f64 / MIB).round(),
            if cold { "cold" } else { "warm" },
        );
        let engine = RoutingEngine::from_package(package);
        println!(
            "{:<44} {:>9} {:>9} {:>11} {:>11}",
            "request", "ms", "result", "file MiB", "heap MiB"
        );
        let mut first = None;
        for case in &cases {
            let mut request = LegRequest::new(case.origin, case.destination, case.profile);
            request.options.max_correlation_distance_m = 300;
            let started = Instant::now();
            let result = engine.route_leg(request);
            let ms = started.elapsed().as_secs_f64() * 1e3;
            let (now_pages, now_heap) = (resident_pages(map), rss_anon());
            let file_mib = (now_pages.saturating_sub(pages) * page) as f64 / MIB;
            let heap_mib = (now_heap as f64 - heap as f64) / MIB;
            (pages, heap) = (now_pages, now_heap);
            first.get_or_insert((file_mib, heap_mib));
            println!(
                "{:<44} {ms:>9.1} {:>9} {file_mib:>+11.2} {heap_mib:>+11.2}",
                case.label,
                result.map_or_else(
                    |_| "error".to_string(),
                    |leg| format!("{:.1} km", leg.distance_m / 1000.0)
                ),
            );
        }
        println!(
            "total: file {:.1} MiB resident, heap +{:.1} MiB",
            (pages * page) as f64 / MIB,
            heap.saturating_sub(heap_at_start) as f64 / MIB,
        );
        let (first_file, first_heap) = first.unwrap_or_default();
        let mut failed = false;
        for (name, value, limit) in [
            ("open file", open_file_mib, bound("--max-open-file-mib")),
            (
                "first request file",
                first_file,
                bound("--max-first-file-mib"),
            ),
            (
                "first request heap",
                first_heap,
                bound("--max-first-heap-mib"),
            ),
        ] {
            if let Some(limit) = limit {
                let ok = value <= limit;
                failed |= !ok;
                println!(
                    "{name}: {value:.2} MiB, bound {limit:.2} MiB: {}",
                    if ok { "ok" } else { "OVER" }
                );
            }
        }
        if failed {
            std::process::exit(1);
        }
    }
}
