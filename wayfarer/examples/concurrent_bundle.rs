//! Load-tests one shared bundle: `clients` threads answer the same fixed
//! list of random car routes between them.
//!
//! ```sh
//! cargo run --release -p wayfarer --features experimental-regions \
//!   --example concurrent_bundle -- <manifest.json> <clients> [queries=200]
//! ```
//!
//! Prints one JSON line: throughput, the latency percentiles, peak resident
//! memory (Linux) and a digest of every route, equal for equal routes in any
//! order. `LOAD_BOX=min_lng,min_lat,max_lng,max_lat`: where points are drawn
//! (default: Poland).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use wayfarer::regions::{Bundle, BundleLocation, BundlePath};
use wayfarer::{GeoPoint, MobilityProfile, SnapRequest};

const POLAND_BOX: [f64; 4] = [14.5, 49.3, 23.8, 54.6];

/// The candidates of `count` road points drawn from the box with a fixed
/// seed.
fn road_points(bundle: &Bundle, area: [f64; 4], count: usize) -> Vec<Vec<BundleLocation>> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut unit = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let points = std::iter::repeat_with(|| {
        GeoPoint::new(
            area[1] + unit() * (area[3] - area[1]),
            area[0] + unit() * (area[2] - area[0]),
        )
    });
    points
        .map(|point| bundle.snap(&SnapRequest::new(point, MobilityProfile::Wheeled)))
        .filter(|candidates| !candidates.is_empty())
        .take(count)
        .collect()
}

/// FNV-1a over a route; its index goes in, so the digests of a run add up to
/// the same sum in any order.
fn digest(index: usize, path: Option<&BundlePath>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |value: u64| {
        for byte in value.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    add(index as u64);
    match path {
        Some(path) => {
            add(path.cost.to_bits());
            add(path.distance_m.to_bits());
            for edge in &path.edges {
                add(u64::from(edge.region) << 32 | u64::from(edge.edge));
            }
        }
        None => add(u64::MAX),
    }
    hash
}

fn peak_rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
            line.split_whitespace().nth(1)?.parse::<f64>().ok()
        })
        .map_or(f64::NAN, |kib| kib / 1024.0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: concurrent_bundle <manifest.json> <clients> [queries]";
    let path = args.next().ok_or(usage)?;
    let clients: usize = args.next().ok_or(usage)?.parse()?;
    let queries: usize = args.next().map_or(Ok(200), |text| text.parse())?;
    let area = match std::env::var("LOAD_BOX") {
        Ok(text) => {
            let values = text
                .split(',')
                .map(str::parse)
                .collect::<Result<Vec<f64>, _>>()?;
            values.try_into().map_err(|_| "LOAD_BOX takes 4 numbers")?
        }
        Err(_) => POLAND_BOX,
    };
    let bundle = Bundle::open(path.as_ref())?;
    let ends = road_points(&bundle, area, queries + 1);
    let route =
        |index: usize| bundle.route(MobilityProfile::Wheeled, &ends[index], &ends[index + 1]);
    // Every route once before the clock starts: what is built on first use
    // is built, and the packages are in the page cache.
    let warmed = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..clients.max(4) {
            scope.spawn(|| {
                while let index = warmed.fetch_add(1, Ordering::Relaxed)
                    && index < queries
                {
                    let _ = route(index);
                }
            });
        }
    });

    let next = AtomicUsize::new(0);
    let sum = AtomicU64::new(0);
    let started = Instant::now();
    let mut latencies = std::thread::scope(|scope| {
        let threads = (0..clients)
            .map(|_| {
                scope.spawn(|| {
                    let mut own = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= queries {
                            return own;
                        }
                        let asked = Instant::now();
                        let outcome = route(index).expect("a route the bundle can answer");
                        own.push(asked.elapsed().as_secs_f64() * 1e3);
                        sum.fetch_add(digest(index, outcome.as_ref()), Ordering::Relaxed);
                    }
                })
            })
            .collect::<Vec<_>>();
        threads
            .into_iter()
            .flat_map(|thread| thread.join().expect("a client panicked"))
            .collect::<Vec<_>>()
    });
    let elapsed = started.elapsed().as_secs_f64();
    latencies.sort_by(f64::total_cmp);
    let percentile = |share: f64| latencies[((latencies.len() - 1) as f64 * share) as usize];
    println!(
        "{}",
        serde_json::json!({
            "clients": clients,
            "queries": queries,
            "containers": bundle.region_count(),
            "routesPerS": queries as f64 / elapsed,
            "p50Ms": percentile(0.5),
            "p95Ms": percentile(0.95),
            "p99Ms": percentile(0.99),
            "maxMs": percentile(1.0),
            "stateMib": bundle.memory().state_bytes as f64 / 1048576.0,
            "peakRssMib": peak_rss_mib(),
            "digest": format!("{:016x}", sum.into_inner()),
        })
    );
    Ok(())
}
