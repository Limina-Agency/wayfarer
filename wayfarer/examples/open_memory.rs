//! What opening a package and its first routes cost in memory: live heap
//! (counting allocator), anonymous and file-backed resident memory
//! (`/proc/self/status`, Linux), and time, step by step.
//!
//! ```sh
//! cargo run --release -p wayfarer --example open_memory -- \
//!   <routing.mrt> [desktop|mobile] [route...]
//! ```
//!
//! Each route is `lng,lat;lng,lat[;walk]`. Without routes it runs a set for
//! Poland when the package covers Szczecin, else one for Kraków.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use wayfarer::{
    GeoPoint, LegRequest, MobilityProfile, RoutePackageMemoryProfile, RoutingEngine, RoutingPackage,
};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: forwards to the system allocator and only counts bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            if new_size > layout.size() {
                let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed)
                    + (new_size - layout.size());
                PEAK.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// (RssAnon, RssFile) in MiB.
fn rss() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find(|line| line.starts_with(name))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|kib| kib.parse::<f64>().ok())
            .map_or(f64::NAN, |kib| kib / 1024.0)
    };
    (field("RssAnon:"), field("RssFile:"))
}

fn step<T>(label: &str, work: impl FnOnce() -> T) -> T {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (anon0, file0) = rss();
    let started = Instant::now();
    let out = work();
    let ms = started.elapsed().as_secs_f64() * 1e3;
    let after = LIVE.load(Ordering::Relaxed);
    let peak = PEAK.load(Ordering::Relaxed);
    let (anon, file) = rss();
    println!(
        "{label:<28} {ms:>9.1} ms  heap {:>8.1} MiB (kept {:>+8.1}, peak {:>+8.1})  anon {:>8.1} ({:>+8.1})  file {:>8.1} ({:>+8.1}) MiB",
        mib(after),
        mib(after) - mib(before),
        mib(peak) - mib(before),
        anon,
        anon - anon0,
        file,
        file - file0,
    );
    out
}

fn parse_point(text: &str) -> GeoPoint {
    let (lng, lat) = text.split_once(',').expect("lng,lat");
    GeoPoint::new(lat.trim().parse().unwrap(), lng.trim().parse().unwrap())
}

fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let path = args.get(1).expect("routing package path");
    let profile = match args.get(2).map(String::as_str) {
        Some("mobile") => RoutePackageMemoryProfile::Mobile,
        _ => RoutePackageMemoryProfile::Desktop,
    };
    let mut routes = args.iter().skip(3).cloned().collect::<Vec<_>>();
    let package = step("open", || {
        RoutingPackage::open_with_profile(std::path::Path::new(path), profile).expect("open")
    });
    let counts = package.counts();
    println!(
        "profile {profile:?}, {} nodes, {} edges, {:.1} MiB file",
        counts.node_count,
        counts.edge_count,
        mib(package.byte_len())
    );
    if routes.is_empty() {
        let poland = counts.node_count > 5_000_000;
        routes = if poland {
            [
                "14.55,53.43;22.00,50.04",
                "21.01,52.23;18.65,54.35",
                "16.93,52.41;19.94,50.06",
                "17.03,51.11;21.01,52.23",
                "19.94,50.06;20.05,50.07",
                "21.00,52.22;21.03,52.24;walk",
                "19.94,50.06;20.04,50.10;walk",
            ]
        } else {
            [
                "19.9448,50.0647;20.0381,50.0720",
                "19.9448,50.0647;20.6905,49.6249",
                "19.94,49.30;20.20,50.30",
                "19.9384,50.0614;19.9100,50.0300",
                "19.9384,50.0614;19.9500,50.0700;walk",
                "19.94,50.06;20.04,50.10;walk",
                "19.9448,50.0647;20.0381,50.0720",
            ]
        }
        .iter()
        .map(|s| s.to_string())
        .collect();
    }
    if std::env::var_os("PREPARE").is_some() {
        let stats = step("prepare_potentials", || package.prepare_potentials());
        println!("    {stats:?}");
    }
    let package = Arc::new(package);
    let engine = RoutingEngine::from_package(package.clone());
    for (index, route) in routes.iter().enumerate() {
        let parts = route.split(';').collect::<Vec<_>>();
        let profile = if parts.get(2) == Some(&"walk") {
            MobilityProfile::OnFoot
        } else {
            MobilityProfile::Wheeled
        };
        let mut request = LegRequest::new(parse_point(parts[0]), parse_point(parts[1]), profile);
        request.options.max_correlation_distance_m = 500;
        request.options.max_visited_edge_count = Some(20_000_000);
        let label = format!("route {index} {profile:?}");
        let result = step(&label, || engine.route_leg(request));
        match result {
            Ok(leg) => println!(
                "    {:.1} km, {:.0} s, {} visited",
                leg.distance_m / 1000.0,
                leg.duration_s,
                leg.diagnostics.visited_edge_count
            ),
            Err(error) => println!("    error: {error}"),
        }
    }
}
