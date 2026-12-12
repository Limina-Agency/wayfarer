//! Times building the edge-based (turn) CCH potentials of a routing package:
//! the derived order, the topology and the customization of each named
//! profile's metric, on fresh opens; and the node potentials beside them.
//!
//! ```sh
//! cargo run --release -p wayfarer --example turn_potentials_bench -- \
//!   <routing.mrt> [runs=3] [profiles=wheeled,on_foot]
//! ```
//!
//! `RAYON_NUM_THREADS` sets the threads; `WAYFARER_TURN_ORDER=tail` (with
//! the `debug-env` feature) the other derived order.

use std::path::Path;

use wayfarer::{MobilityProfile, RoutingPackage};

fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("VmRSS:"))
                .and_then(|line| line.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .map_or(0.0, |kb| kb / 1024.0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: turn_potentials_bench <routing.mrt> [runs] [profiles]");
    let runs = args.next().and_then(|runs| runs.parse().ok()).unwrap_or(3);
    let profiles = args
        .next()
        .unwrap_or_else(|| "wheeled".to_owned())
        .split(',')
        .map(|name| {
            serde_json::from_value::<MobilityProfile>(serde_json::Value::String(name.to_owned()))
                .expect("a profile name")
        })
        .collect::<Vec<_>>();
    for run in 0..runs {
        let package = RoutingPackage::open(Path::new(&path)).expect("a routing package");
        let before = rss_mib();
        let node = package
            .prepare_potentials()
            .expect("a package with a CCH order");
        let after_node = rss_mib();
        let started = std::time::Instant::now();
        let stats = package
            .prepare_turn_potentials(&profiles)
            .expect("a turn CCH");
        let wall_ms = started.elapsed().as_secs_f64() * 1e3;
        println!(
            "run {run}: node CCH: nodes {} arcs {} height {} customize {:.0} ms heap {:.1} MiB (rss +{:.0} MiB)",
            node.node_count,
            node.arc_count,
            node.elimination_tree_height,
            node.customize_ms,
            node.heap_bytes as f64 / (1 << 20) as f64,
            after_node - before,
        );
        println!(
            "run {run}: turn CCH: vertices {} turns {} arcs {} ({:.2} per vertex, {:.1}x node arcs) height {} \
             order {:.0} ms topology {:.0} ms metrics {} customize {:.0} ms wall {wall_ms:.0} ms \
             heap {:.1} MiB (rss +{:.0} MiB) finite up/down/either {:?}",
            stats.vertex_count,
            stats.turn_count,
            stats.arc_count,
            stats.arc_count as f64 / stats.vertex_count as f64,
            stats.arc_count as f64 / node.arc_count as f64,
            stats.elimination_tree_height,
            stats.order_ms,
            stats.topology_ms,
            stats.metric_count,
            stats.customize_ms,
            stats.heap_bytes as f64 / (1 << 20) as f64,
            rss_mib() - after_node,
            stats.finite_arcs,
        );
    }
}
