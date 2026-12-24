//! Times one large origin-destination matrix on a real package, as a GIS
//! accessibility study runs it: random road points in a box (a fixed seed),
//! no edge ids, one request.
//!
//! ```sh
//! cargo run --release -p wayfarer --example matrix_scale -- \
//!   <routing.mrt> <sources> <targets> [profile=wheeled] [seed=1]
//! ```
//!
//! Prints one JSON line: the sizes, the warm-up (the first route of the
//! profile, which prepares its potentials), the matrix's wall and process CPU
//! time, the threads it ran on, its peak resident memory (the process's
//! high-water mark, reset before the matrix on Linux), the JSON size of its
//! result and its cell counts by status. `benchmarks/matrix/matrix.sh` runs
//! the cases of the ROADMAP's matrix table.
//!
//! - `MATRIX_BOX=min_lng,min_lat,max_lng,max_lat`: where points are drawn
//!   (default: all of Malopolskie);
//! - `MATRIX_MAX_DURATION_S=<s>`, `MATRIX_MAX_DISTANCE_M=<m>`: a cut-off on
//!   the request (`RouteMatrixRequest::max_duration_s` and `max_distance_m`);
//! - `MATRIX_STREAM=1`: the cells through `RoutingEngine::matrix_for_each`
//!   instead of one result, each written as a CSV line to a counting sink;
//! - `MATRIX_DUMP=<file>`: the whole result as JSON, for exact before/after
//!   diffs (not with `MATRIX_STREAM`).
//! - `MATRIX_TURNS=1`: prepare the edge-based (turn) CCH for the profile
//!   in the warm-up (`RoutingPackage::prepare_turn_potentials`), so that
//!   large vehicle matrices are answered from it;
//! - `MATRIX_REPEAT=<n>`: `n` more matrices after it, each from new sources
//!   to the same targets, as a service with fixed destinations asks them;
//!   `repeatS` lists their engine times;
//! - `MATRIX_PREPARATION_MIB=<n>`: the memory a matrix may take to prepare
//!   turn potentials for itself
//!   (`RoutingPackage::set_matrix_preparation_limit`; 0 for none);
//! - `MATRIX_FIELDS=<json>`: more fields of the request, such as
//!   `{"options": {"costing": {"avoidTolls": 1}}}`;
//! - `MATRIX_REQUEST=<file>`: write the request as JSON and stop, to time
//!   the same matrix with `wayfarer matrix --request <file>`.

use std::io::Write;
use std::time::Instant;

use wayfarer::internals::Correlator;
use wayfarer::{
    CorrelationPolicy, GeoPoint, MobilityProfile, RouteMatrixCellStatus, RouteMatrixRequest,
    RouteOptions, RoutingEngine,
};

/// All of Malopolskie, as a lng/lat box.
const REGION_BOX: [f64; 4] = [19.20, 49.25, 21.30, 50.45];

/// A writer that only counts bytes.
#[derive(Default)]
struct Counter(usize);

impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `count` points drawn from `[min_lng, min_lat, max_lng, max_lat]` with
/// `seed`, keeping those that correlate to a road for `profile` within
/// 150 m (as a matrix request would snap them).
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

/// The process's user and system CPU seconds (Linux; 0 elsewhere).
fn process_cpu_s() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    // Fields after the command name, which is in parentheses.
    let fields = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.split_whitespace().collect::<Vec<_>>())
        .unwrap_or_default();
    let ticks = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    // utime and stime are fields 14 and 15 of the line, 12 and 13 here; the
    // kernel reports them in USER_HZ, 100 on every Linux target.
    (ticks(11) + ticks(12)) / 100.0
}

/// A line of `/proc/self/status` in MiB (Linux; 0 elsewhere).
fn status_mib(key: &str) -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix(key)?
                    .trim_start_matches(':')
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<f64>()
                    .ok()
            })
        })
        .map_or(0.0, |kib| kib / 1024.0)
}

/// Resets the process's peak resident memory to its current size (Linux).
fn reset_peak_rss() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

fn env_f64(name: &str) -> Option<f64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.len() < 3 {
        eprintln!("usage: matrix_scale <routing.mrt> <sources> <targets> [profile] [seed]");
        std::process::exit(2);
    }
    let sources_n = args[1].parse::<usize>().expect("sources");
    let targets_n = args[2].parse::<usize>().expect("targets");
    let profile_name = args.get(3).map_or("wheeled", String::as_str);
    let profile: MobilityProfile =
        serde_json::from_value(serde_json::Value::String(profile_name.to_string()))
            .expect("profile");
    let seed = args
        .get(4)
        .map_or(1, |seed| seed.parse::<u64>().expect("seed"));
    let area = std::env::var("MATRIX_BOX").ok().map_or(REGION_BOX, |text| {
        let values = text
            .split(',')
            .map(|value| value.trim().parse::<f64>().expect("MATRIX_BOX"))
            .collect::<Vec<_>>();
        [values[0], values[1], values[2], values[3]]
    });

    let opened = Instant::now();
    let engine = RoutingEngine::open(std::path::Path::new(&args[0])).expect("open package");
    let open_s = opened.elapsed().as_secs_f64();

    if let Some(mib) = env_f64("MATRIX_PREPARATION_MIB") {
        (engine.package()).set_matrix_preparation_limit((mib * f64::from(1 << 20)) as usize);
    }

    let sources = sampled_points(&engine, area, sources_n, profile, seed);
    let targets = sampled_points(&engine, area, targets_n, profile, seed ^ 0x5bd1_e995);

    // The profile's first matrix prepares its potentials.
    let warm = Instant::now();
    if std::env::var_os("MATRIX_TURNS").is_some() {
        engine.package().prepare_turn_potentials(&[profile]);
    }
    let mut warmup = RouteMatrixRequest::new(vec![sources[0]], vec![targets[0]], profile);
    warmup.include_edge_ids = false;
    engine.matrix(warmup);
    let warmup_s = warm.elapsed().as_secs_f64();

    let mut request = RouteMatrixRequest::new(sources.clone(), targets.clone(), profile);
    request.include_edge_ids = false;
    let max_duration_s = env_f64("MATRIX_MAX_DURATION_S");
    let max_distance_m = env_f64("MATRIX_MAX_DISTANCE_M");
    request.max_duration_s = max_duration_s;
    request.max_distance_m = max_distance_m;
    if let Ok(fields) = std::env::var("MATRIX_FIELDS") {
        let fields = serde_json::from_str::<serde_json::Map<_, _>>(&fields).expect("fields");
        let mut json = serde_json::to_value(&request).expect("request");
        json.as_object_mut().expect("an object").extend(fields);
        request = serde_json::from_value(json).expect("request with MATRIX_FIELDS");
    }
    let stream = std::env::var("MATRIX_STREAM").is_ok_and(|value| value == "1");
    if let Ok(path) = std::env::var("MATRIX_REQUEST") {
        let file = std::fs::File::create(path).expect("request file");
        serde_json::to_writer(std::io::BufWriter::new(file), &request).expect("request");
        return;
    }

    let repeats = env_f64("MATRIX_REPEAT").unwrap_or(0.0) as u64;
    let repeated = (1..=repeats)
        .map(|repeat| RouteMatrixRequest {
            sources: sampled_points(&engine, area, sources_n, profile, seed ^ (repeat << 32)),
            ..request.clone()
        })
        .collect::<Vec<_>>();

    let rss_before_mib = status_mib("VmRSS");
    reset_peak_rss();
    let cpu = process_cpu_s();
    let started = Instant::now();
    let mut counts = [0usize; 5];
    let mut count = |status: RouteMatrixCellStatus, beyond_limit: bool| {
        counts[match status {
            RouteMatrixCellStatus::Reachable => 0,
            RouteMatrixCellStatus::Unreachable if beyond_limit => 4,
            RouteMatrixCellStatus::Unreachable => 1,
            RouteMatrixCellStatus::NoCandidate => 2,
            RouteMatrixCellStatus::Failed => 3,
        }] += 1;
    };
    let mut engine_s = 0.0;
    let output_bytes = if stream {
        let mut sink = std::io::BufWriter::new(Counter::default());
        let summary = engine.matrix_for_each(request, |cell| {
            count(cell.status, cell.beyond_limit());
            let _ = writeln!(
                sink,
                "{},{},{},{}",
                cell.source_index,
                cell.target_index,
                cell.duration_s.unwrap_or(f64::NAN),
                cell.distance_m.unwrap_or(f64::NAN),
            );
        });
        let _ = summary;
        sink.into_inner().map_or(0, |counter| counter.0)
    } else {
        let result = engine.matrix(request);
        engine_s = started.elapsed().as_secs_f64();
        for cell in &result.cells {
            count(cell.status, cell.beyond_limit());
        }
        let mut counter = Counter::default();
        serde_json::to_writer(&mut counter, &result).expect("encode");
        if let Ok(path) = std::env::var("MATRIX_DUMP") {
            let file = std::fs::File::create(path).expect("dump file");
            serde_json::to_writer(std::io::BufWriter::new(file), &result).expect("dump");
        }
        counter.0
    };
    let wall_s = started.elapsed().as_secs_f64();
    let cpu_s = process_cpu_s() - cpu;
    let peak_rss_mib = status_mib("VmHWM");

    let repeat_s = repeated
        .into_iter()
        .map(|request| {
            let started = Instant::now();
            engine.matrix(request);
            round(started.elapsed().as_secs_f64())
        })
        .collect::<Vec<_>>();

    println!(
        "{}",
        serde_json::json!({
            "package": args[0],
            "profile": profile_name,
            "seed": seed,
            "sources": sources.len(),
            "targets": targets.len(),
            "cells": sources.len() * targets.len(),
            "maxDurationS": max_duration_s,
            "maxDistanceM": max_distance_m,
            "stream": stream,
            "threads": rayon::current_num_threads(),
            "openS": round(open_s),
            "warmupS": round(warmup_s),
            "wallS": round(wall_s),
            "engineS": round(engine_s),
            "repeatS": repeat_s,
            "cpuS": round(cpu_s),
            "rssBeforeMib": round(rss_before_mib),
            "peakRssMib": round(peak_rss_mib),
            "outputBytes": output_bytes,
            "reachable": counts[0],
            "unreachable": counts[1],
            "beyondLimit": counts[4],
            "noCandidate": counts[2],
            "failed": counts[3],
        })
    );
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}
