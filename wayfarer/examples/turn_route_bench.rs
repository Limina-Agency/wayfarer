//! Routes a corpus and seeded random pairs twice, bounded by the node CCH
//! potentials and by the turn (edge-based) CCH potentials, on two opens of
//! one package; checks that both find the same routes and reports visited
//! edges and search times per profile.
//!
//! ```sh
//! cargo run --release -p wayfarer --example turn_route_bench -- \
//!   <routing.mrt> <corpus.json> [random_pairs=200] [runs=5]
//! ```
//!
//! Search time is the minimum over `runs` of `search_duration_ns`; requests
//! use the corpus dump's options (150 m correlation, 2 M visited budget, no
//! alternatives).

use std::sync::Arc;

use serde_json::Value;
use wayfarer::{GeoPoint, LegRequest, MobilityProfile, RoutingEngine, RoutingPackage};

struct Case {
    label: String,
    origin: GeoPoint,
    destination: GeoPoint,
    profile: MobilityProfile,
}

fn percentile(mut values: Vec<f64>, p: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let path = std::path::Path::new(args.get(1).expect("package"));
    let corpus: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(args.get(2).expect("corpus")).unwrap())
            .unwrap();
    let random_pairs = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(200usize);
    let runs = args.get(4).and_then(|v| v.parse().ok()).unwrap_or(5usize);
    let mut cases = corpus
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
        .collect::<Vec<_>>();
    let (min_lat, max_lat, min_lng, max_lng) = cases.iter().fold(
        (f64::MAX, f64::MIN, f64::MAX, f64::MIN),
        |(a, b, c, d), case| {
            (
                a.min(case.origin.lat).min(case.destination.lat),
                b.max(case.origin.lat).max(case.destination.lat),
                c.min(case.origin.lng).min(case.destination.lng),
                d.max(case.origin.lng).max(case.destination.lng),
            )
        },
    );
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for index in 0..random_pairs {
        let mut point = || {
            GeoPoint::new(
                min_lat + (max_lat - min_lat) * next(),
                min_lng + (max_lng - min_lng) * next(),
            )
        };
        let (origin, destination) = (point(), point());
        cases.push(Case {
            label: format!("random_{index:03}"),
            origin,
            destination,
            profile: if index % 4 == 3 {
                MobilityProfile::OnFoot
            } else {
                MobilityProfile::Wheeled
            },
        });
    }

    let node_package = RoutingPackage::open(path).unwrap();
    node_package.prepare_potentials();
    let turn_package = RoutingPackage::open(path).unwrap();
    turn_package.prepare_potentials();
    let started = std::time::Instant::now();
    let stats = turn_package
        .prepare_turn_potentials(&[MobilityProfile::Wheeled, MobilityProfile::OnFoot])
        .expect("turn potentials");
    eprintln!(
        "turn potentials: {:.0} ms, {} metrics, {:.1} MiB",
        started.elapsed().as_secs_f64() * 1e3,
        stats.metric_count,
        stats.heap_bytes as f64 / (1 << 20) as f64
    );
    let node = RoutingEngine::from_package(Arc::new(node_package));
    let turn = RoutingEngine::from_package(Arc::new(turn_package));

    let request = |case: &Case| {
        let mut request = LegRequest::new(case.origin, case.destination, case.profile);
        request.options.max_correlation_distance_m = 150;
        request.options.max_visited_edge_count = Some(2_000_000);
        request
    };
    // Per profile and corpus/random: (node visited, turn visited, node search ms,
    // turn search ms, node total ms, turn total ms).
    let mut rows: std::collections::BTreeMap<String, Vec<[f64; 6]>> = Default::default();
    let (mut differ, mut compared) = (0usize, 0usize);
    for case in &cases {
        let measure = |engine: &RoutingEngine| {
            let mut best: Option<(wayfarer::LegResult, f64, f64)> = None;
            for _ in 0..runs {
                let Ok(result) = engine.route_leg(request(case)) else {
                    return None;
                };
                let search = result.diagnostics.search_duration_ns as f64 / 1e6;
                let total = result.diagnostics.total_compute_duration_ns as f64 / 1e6;
                best = Some(match best {
                    Some((r, s, t)) => (r, s.min(search), t.min(total)),
                    None => (result, search, total),
                });
            }
            best
        };
        let (Some((a, a_search, a_total)), Some((b, b_search, b_total))) =
            (measure(&node), measure(&turn))
        else {
            continue;
        };
        compared += 1;
        let same_cost = (a.cost - b.cost).abs() <= 1e-9 * a.cost.max(1.0);
        if !same_cost || a.edge_ids != b.edge_ids {
            differ += 1;
            println!(
                "DIFF {}: node {} ({} edges) vs turn {} ({} edges)",
                case.label,
                a.cost,
                a.edge_ids.len(),
                b.cost,
                b.edge_ids.len()
            );
        }
        let class = format!(
            "{:?} {}",
            case.profile,
            if case.label.starts_with("random") {
                "random"
            } else {
                "corpus"
            }
        );
        rows.entry(class).or_default().push([
            a.diagnostics.visited_edge_count as f64,
            b.diagnostics.visited_edge_count as f64,
            a_search,
            b_search,
            a_total,
            b_total,
        ]);
    }
    println!("{compared} routes compared, {differ} differ (cost beyond 1e-9 or edges)");
    println!(
        "| class | routes | visited p50 node → turn | visited p95 node → turn | search p50 ms | search p95 ms | request p50 ms | request p95 ms |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for (class, values) in rows {
        let col = |i: usize| values.iter().map(|v| v[i]).collect::<Vec<_>>();
        println!(
            "| {class} | {} | {:.0} → {:.0} | {:.0} → {:.0} | {:.2} → {:.2} | {:.2} → {:.2} | {:.2} → {:.2} | {:.2} → {:.2} |",
            values.len(),
            percentile(col(0), 0.5),
            percentile(col(1), 0.5),
            percentile(col(0), 0.95),
            percentile(col(1), 0.95),
            percentile(col(2), 0.5),
            percentile(col(3), 0.5),
            percentile(col(2), 0.95),
            percentile(col(3), 0.95),
            percentile(col(4), 0.5),
            percentile(col(5), 0.5),
            percentile(col(4), 0.95),
            percentile(col(5), 0.95),
        );
    }
}
