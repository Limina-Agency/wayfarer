//! Load-tests one shared engine: `clients` threads answer the same fixed list
//! of random routes between them, optionally while another client keeps asking
//! for matrices, as a server does under mixed traffic.
//!
//! ```sh
//! cargo run --release -p wayfarer --example concurrent_queries -- \
//!   <routing.mrt> <clients> [queries=2000]
//! ```
//!
//! Prints one JSON line: throughput, the latency percentiles as a client
//! sees them, the matrices answered meanwhile, peak resident memory (Linux)
//! and a digest of every route's result, equal for equal results in any
//! order.
//!
//! - `LOAD_ALTERNATIVES=<n>`: alternatives per route (default 0);
//! - `LOAD_MATRIX=<n>`: another client asks for n x n matrices all along;
//! - `LOAD_WORKERS=<n>`: the routes go through a `QueryPool` of n workers,
//!   and a client's latency counts its wait for one (default: each client
//!   calls the engine itself);
//! - `LOAD_BOX=min_lng,min_lat,max_lng,max_lat`: where points are drawn
//!   (default: all of Malopolskie).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use wayfarer::internals::Correlator;
use wayfarer::{
    CorrelationPolicy, GeoPoint, MobilityProfile, QueryPool, QueryPoolOptions, RouteAlternatives,
    RouteMatrixRequest, RouteOptions, RouteRequest, RoutingEngine,
};

const REGION_BOX: [f64; 4] = [19.20, 49.25, 21.30, 50.45];

fn variable<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.parse().ok()
}

/// `count` road points drawn from the box with a fixed seed.
fn road_points(engine: &RoutingEngine, area: [f64; 4], count: usize) -> Vec<GeoPoint> {
    let correlator = Correlator::new(engine.route_graph_view());
    let policy = CorrelationPolicy::from(&RouteOptions::default());
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut unit = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut points = Vec::with_capacity(count);
    while points.len() < count {
        let point = GeoPoint::new(
            area[1] + unit() * (area[3] - area[1]),
            area[0] + unit() * (area[2] - area[0]),
        );
        if correlator
            .candidates(point, MobilityProfile::Wheeled, &policy)
            .is_ok_and(|candidates| !candidates.is_empty())
        {
            points.push(point);
        }
    }
    points
}

/// FNV-1a over what a route answered; the query's index goes in, so the
/// digests of a run add up to the same sum in any order.
fn digest(index: usize, outcome: &Result<wayfarer::RouteResult, wayfarer::RouteFailure>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |value: u64| {
        for byte in value.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    add(index as u64);
    match outcome {
        Ok(route) => {
            add(route.distance_m.to_bits());
            add(route.duration_s.to_bits());
            route.edge_ids.iter().for_each(|edge| add(*edge));
            if let RouteAlternatives::Computed(alternatives) = &route.alternatives {
                for alternative in alternatives {
                    add(alternative.distance_m.to_bits());
                }
            }
        }
        Err(_) => add(u64::MAX),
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
    let usage = "usage: concurrent_queries <routing.mrt> <clients> [queries]";
    let path = args.next().ok_or(usage)?;
    let clients: usize = args.next().ok_or(usage)?.parse()?;
    let queries: usize = args.next().map_or(Ok(2000), |text| text.parse())?;
    let alternatives: usize = variable("LOAD_ALTERNATIVES").unwrap_or(0);
    let matrix: usize = variable("LOAD_MATRIX").unwrap_or(0);
    let area = match std::env::var("LOAD_BOX") {
        Ok(text) => {
            let values = text
                .split(',')
                .map(str::parse)
                .collect::<Result<Vec<f64>, _>>()?;
            values.try_into().map_err(|_| "LOAD_BOX takes 4 numbers")?
        }
        Err(_) => REGION_BOX,
    };

    let pool = match variable::<usize>("LOAD_WORKERS") {
        Some(workers) => Some(QueryPool::new(
            QueryPoolOptions::default()
                .with_workers(workers)
                .with_max_waiting(clients),
        )?),
        None => None,
    };
    let engine = RoutingEngine::open(path.as_ref())?;
    engine.package().prefetch();
    let points = road_points(&engine, area, queries + 1 + 2 * matrix);
    let (ends, places) = points.split_at(queries + 1);
    let route = |index: usize| {
        let mut request =
            RouteRequest::through([ends[index], ends[index + 1]], MobilityProfile::Wheeled);
        request.options.alternatives.requested_alternative_count = alternatives;
        match &pool {
            Some(pool) => pool
                .run(|| engine.route(request))
                .expect("the queue holds every client"),
            None => engine.route(request),
        }
    };
    // Every lazy structure is built before the clock starts.
    for index in 0..queries.min(20) {
        let _ = route(index);
    }

    let next = AtomicUsize::new(0);
    let sum = AtomicU64::new(0);
    let done = AtomicBool::new(false);
    let matrices = AtomicUsize::new(0);
    let started = Instant::now();
    let (mut latencies, elapsed) = std::thread::scope(|scope| {
        if matrix > 0 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    engine.matrix(RouteMatrixRequest::new(
                        places[..matrix].to_vec(),
                        places[matrix..].to_vec(),
                        MobilityProfile::Wheeled,
                    ));
                    matrices.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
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
                        let outcome = route(index);
                        own.push(asked.elapsed().as_secs_f64() * 1e3);
                        sum.fetch_add(digest(index, &outcome), Ordering::Relaxed);
                    }
                })
            })
            .collect::<Vec<_>>();
        let latencies = threads
            .into_iter()
            .flat_map(|thread| thread.join().expect("a client panicked"))
            .collect::<Vec<_>>();
        let elapsed = started.elapsed().as_secs_f64();
        done.store(true, Ordering::Relaxed);
        (latencies, elapsed)
    });
    latencies.sort_by(f64::total_cmp);
    let percentile = |share: f64| latencies[((latencies.len() - 1) as f64 * share) as usize];
    println!(
        "{}",
        serde_json::json!({
            "clients": clients,
            "queries": queries,
            "alternatives": alternatives,
            "matrix": matrix,
            "workers": pool.as_ref().map(|_| variable::<usize>("LOAD_WORKERS")),
            "elapsedS": elapsed,
            "routesPerS": queries as f64 / elapsed,
            "p50Ms": percentile(0.5),
            "p95Ms": percentile(0.95),
            "p99Ms": percentile(0.99),
            "maxMs": percentile(1.0),
            "matrices": matrices.into_inner(),
            "peakRssMib": peak_rss_mib(),
            "digest": format!("{:016x}", sum.into_inner()),
        })
    );
    Ok(())
}
