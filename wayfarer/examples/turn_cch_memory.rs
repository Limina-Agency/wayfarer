//! What the edge-based (turn) CCH costs in memory on one package, phase by
//! phase: open, node potentials, `prepare_turn_potentials(profiles)`,
//! routes bounded by the turn potentials, and one large vehicle matrix
//! answered from them. For each phase: wall time, live heap after it and
//! its peak (counting allocator), anonymous resident memory after it and
//! its peak (sampled from `/proc/self/status` every 5 ms; Linux), and the
//! process's resident high-water mark (file pages of the mapped package
//! included).
//!
//! ```sh
//! cargo run --release -p wayfarer --example turn_cch_memory -- \
//!   <routing.mrt> [profiles=wheeled] [routes=200] [matrix=1000]
//! ```
//!
//! `profiles` is a comma-separated list (`none` prepares the topology
//! alone, which is dropped after it: its peak is the topology's);
//! `routes` random pairs are routed per profile, `matrix` sources and
//! targets for the first vehicle profile, run twice (0 skips either). Points are drawn
//! with a fixed seed from `TURN_BOX=min_lng,min_lat,max_lng,max_lat`
//! (default: all of Małopolskie) and kept when they snap to a road within
//! 150 m. Prints a table to stderr and one JSON line to stdout.
//! `TURN_PREPARE=0` prepares nothing: routes then use the turn metrics the
//! package stores, or node potentials alone. `RAYON_NUM_THREADS` sets the threads; `TURN_ANON_LIMIT_MIB=<MiB>` stops
//! the process (exit code 3) once its anonymous resident memory passes the
//! limit, to find where a package outgrows a machine without the OOM killer.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wayfarer::internals::Correlator;
use wayfarer::{
    CorrelationPolicy, GeoPoint, LegRequest, MobilityProfile, RouteMatrixCellStatus,
    RouteMatrixRequest, RouteOptions, RoutingEngine, RoutingPackage,
};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: forwards to the system allocator and only counts bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grow(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grow(layout.size());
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
                grow(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        moved
    }
}

fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// All of Małopolskie, as a lng/lat box.
const REGION_BOX: [f64; 4] = [19.20, 49.25, 21.30, 50.45];

const MIB: f64 = 1024.0 * 1024.0;

/// A line of `/proc/self/status` in KiB (Linux; 0 elsewhere).
fn status_kib(key: &str) -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix(key)?
                    .strip_prefix(':')?
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse()
                    .ok()
            })
        })
        .unwrap_or(0)
}

/// The peak of `RssAnon` since the last [`AnonSampler::reset`], polled on a
/// thread of its own.
struct AnonSampler {
    peak_kib: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AnonSampler {
    fn start() -> Self {
        let peak_kib = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let limit_kib = std::env::var("TURN_ANON_LIMIT_MIB")
            .ok()
            .and_then(|mib| mib.parse::<usize>().ok())
            .map(|mib| mib * 1024);
        let thread = {
            let (peak_kib, stop) = (peak_kib.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let anon = status_kib("RssAnon");
                    peak_kib.fetch_max(anon, Ordering::Relaxed);
                    if limit_kib.is_some_and(|limit| anon > limit) {
                        eprintln!(
                            "stopped: anon {:.1} MiB past TURN_ANON_LIMIT_MIB, heap {:.1} MiB",
                            anon as f64 / 1024.0,
                            LIVE.load(Ordering::Relaxed) as f64 / MIB,
                        );
                        std::process::exit(3);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        Self {
            peak_kib,
            stop,
            thread: Some(thread),
        }
    }

    fn reset(&self) {
        self.peak_kib
            .store(status_kib("RssAnon"), Ordering::Relaxed);
    }

    fn peak_kib(&self) -> usize {
        self.peak_kib
            .load(Ordering::Relaxed)
            .max(status_kib("RssAnon"))
    }
}

impl Drop for AnonSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One phase's measurements.
struct Phase {
    name: String,
    ms: f64,
    heap_mib: f64,
    heap_peak_mib: f64,
    anon_mib: f64,
    anon_peak_mib: f64,
    hwm_mib: f64,
    extra: Value,
}

struct Meter {
    sampler: AnonSampler,
    phases: Vec<Phase>,
}

impl Meter {
    fn run<T>(&mut self, name: &str, work: impl FnOnce() -> (T, Value)) -> T {
        PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        self.sampler.reset();
        let started = Instant::now();
        let (value, extra) = work();
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let phase = Phase {
            name: name.to_owned(),
            ms,
            heap_mib: LIVE.load(Ordering::Relaxed) as f64 / MIB,
            heap_peak_mib: PEAK.load(Ordering::Relaxed) as f64 / MIB,
            anon_mib: status_kib("RssAnon") as f64 / 1024.0,
            anon_peak_mib: self.sampler.peak_kib() as f64 / 1024.0,
            hwm_mib: status_kib("VmHWM") as f64 / 1024.0,
            extra,
        };
        eprintln!(
            "{:<22} {:>10.0} ms  heap {:>8.1} MiB (peak {:>8.1})  anon {:>8.1} MiB (peak {:>8.1})  hwm {:>8.1} MiB  {}",
            phase.name,
            phase.ms,
            phase.heap_mib,
            phase.heap_peak_mib,
            phase.anon_mib,
            phase.anon_peak_mib,
            phase.hwm_mib,
            if phase.extra.is_null() {
                String::new()
            } else {
                phase.extra.to_string()
            },
        );
        self.phases.push(phase);
        value
    }
}

/// `count` points drawn from `area` with `seed`, keeping those that snap to
/// a road for `profile` within 150 m.
fn sampled_points(
    engine: &RoutingEngine,
    [min_lng, min_lat, max_lng, max_lat]: [f64; 4],
    count: usize,
    profile: MobilityProfile,
    seed: u64,
) -> Vec<GeoPoint> {
    let correlator = Correlator::new(engine.route_graph_view());
    let options = RouteOptions {
        max_correlation_distance_m: 150,
        ..RouteOptions::default()
    };
    let policy = CorrelationPolicy::from(&options);
    let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ seed.wrapping_mul(0x2545_f491_4f6c_dd1d);
    let mut unit = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut points = Vec::with_capacity(count);
    let mut attempts = 0;
    while points.len() < count && attempts < count * 1000 {
        attempts += 1;
        let candidate = GeoPoint::new(
            min_lat + (max_lat - min_lat) * unit(),
            min_lng + (max_lng - min_lng) * unit(),
        );
        if correlator
            .candidates(candidate, profile, &policy)
            .is_ok_and(|candidates| !candidates.is_empty())
        {
            points.push(candidate);
        }
    }
    points
}

fn percentile(mut values: Vec<f64>, p: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * p).round() as usize]
}

fn is_vehicle(profile: MobilityProfile) -> bool {
    matches!(
        profile,
        MobilityProfile::Wheeled
            | MobilityProfile::Tracked
            | MobilityProfile::Emergency
            | MobilityProfile::Truck
    )
}

fn round(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let Some(path) = args.first() else {
        eprintln!("usage: turn_cch_memory <routing.mrt> [profiles] [routes] [matrix]");
        std::process::exit(2);
    };
    let profiles = match args.get(1).map_or("wheeled", String::as_str) {
        "none" | "" => Vec::new(),
        names => names
            .split(',')
            .map(|name| {
                serde_json::from_value::<MobilityProfile>(Value::String(name.to_owned()))
                    .expect("a profile name")
            })
            .collect::<Vec<_>>(),
    };
    let routes = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(200usize);
    let matrix = args
        .get(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000usize);
    let area = std::env::var("TURN_BOX").ok().map_or(REGION_BOX, |text| {
        let values = text
            .split(',')
            .map(|value| value.trim().parse::<f64>().expect("TURN_BOX"))
            .collect::<Vec<_>>();
        [values[0], values[1], values[2], values[3]]
    });

    let mut meter = Meter {
        sampler: AnonSampler::start(),
        phases: Vec::new(),
    };
    let package = meter.run("open", || {
        let package = RoutingPackage::open(Path::new(path)).expect("a routing package");
        let counts = package.counts();
        let extra = json!({ "nodes": counts.node_count, "edges": counts.edge_count,
            "fileMib": round(package.byte_len() as f64 / MIB) });
        (package, extra)
    });
    let counts = package.counts();
    meter.run("node potentials", || {
        let stats = package.prepare_potentials();
        let extra = stats.map_or(
            Value::Null,
            |s| json!({ "arcs": s.arc_count, "heapMib": round(s.heap_bytes as f64 / MIB) }),
        );
        ((), extra)
    });
    let prepare = std::env::var("TURN_PREPARE").as_deref() != Ok("0");
    let turn_stats = meter.run("turn potentials", || {
        let stats = prepare.then(|| package.prepare_turn_potentials(&profiles));
        let stats = stats.flatten();
        let extra = stats.as_ref().map_or(json!({ "built": false }), |s| {
            json!({
                "vertices": s.vertex_count,
                "turns": s.turn_count,
                "arcs": s.arc_count,
                "height": s.elimination_tree_height,
                "metrics": s.metric_count,
                "orderMs": s.order_ms.round(),
                "topologyMs": s.topology_ms.round(),
                "customizeMs": s.customize_ms.round(),
                "heapMib": round(s.heap_bytes as f64 / MIB),
                "finiteArcs": s.finite_arcs,
            })
        });
        (stats, extra)
    });
    let engine = RoutingEngine::from_package(Arc::new(package));

    if routes > 0 && (turn_stats.is_some() || !prepare) {
        for profile in &profiles {
            let points = sampled_points(&engine, area, routes * 2, *profile, 7);
            let name = format!("routes {profile:?}");
            meter.run(&name, || {
                let (mut search_ms, mut total_ms, mut visited) = (vec![], vec![], vec![]);
                let mut failed = 0usize;
                for [origin, destination] in points.as_chunks::<2>().0 {
                    let mut request = LegRequest::new(*origin, *destination, *profile);
                    request.options.max_correlation_distance_m = 150;
                    match engine.route_leg(request) {
                        Ok(result) => {
                            let d = &result.diagnostics;
                            search_ms.push(d.search_duration_ns as f64 / 1e6);
                            total_ms.push(d.total_compute_duration_ns as f64 / 1e6);
                            visited.push(d.visited_edge_count as f64);
                        }
                        Err(_) => failed += 1,
                    }
                }
                let extra = json!({
                    "routed": search_ms.len(),
                    "failed": failed,
                    "searchP50Ms": round(percentile(search_ms.clone(), 0.5)),
                    "searchP95Ms": round(percentile(search_ms, 0.95)),
                    "requestP50Ms": round(percentile(total_ms.clone(), 0.5)),
                    "requestP95Ms": round(percentile(total_ms, 0.95)),
                    "visitedP50": percentile(visited, 0.5),
                });
                ((), extra)
            });
        }
    }

    if let Some(profile) = profiles.iter().copied().find(|p| is_vehicle(*p))
        && matrix > 0
        && (turn_stats.is_some() || !prepare)
    {
        let sources = sampled_points(&engine, area, matrix, profile, 1);
        let targets = sampled_points(&engine, area, matrix, profile, 1 ^ 0x5bd1_e995);
        // Twice: the first builds the metric's triangles, which stay.
        for name in [format!("matrix {profile:?}"), "matrix again".into()] {
            meter.run(&name, || {
                let mut request =
                    RouteMatrixRequest::new(sources.clone(), targets.clone(), profile);
                request.include_edge_ids = false;
                let result = engine.matrix(request);
                let reachable = result
                    .cells
                    .iter()
                    .filter(|cell| cell.status == RouteMatrixCellStatus::Reachable)
                    .count();
                let extra = json!({ "sources": sources.len(), "targets": targets.len(),
                    "reachable": reachable, "cells": result.cells.len() });
                drop(result);
                ((), extra)
            });
        }
    }

    let edges = counts.edge_count.max(1) as f64;
    let phases = meter
        .phases
        .iter()
        .map(|p| {
            json!({
                "phase": p.name,
                "ms": p.ms.round(),
                "heapMib": round(p.heap_mib),
                "heapPeakMib": round(p.heap_peak_mib),
                "anonMib": round(p.anon_mib),
                "anonPeakMib": round(p.anon_peak_mib),
                "hwmMib": round(p.hwm_mib),
                "heapBytesPerEdge": round(p.heap_mib * MIB / edges),
                "heapPeakBytesPerEdge": round(p.heap_peak_mib * MIB / edges),
                "extra": p.extra,
            })
        })
        .collect::<Vec<_>>();
    println!(
        "{}",
        json!({
            "package": path,
            "profiles": profiles.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>(),
            "threads": rayon::current_num_threads(),
            "edges": counts.edge_count,
            "nodes": counts.node_count,
            "phases": phases,
        })
    );
}
