//! The correlation lookup on two packages of the same road graph that differ
//! only in their request grids: every envelope must select the same edges.
//!
//! ```sh
//! cargo run --release -p wayfarer --example grid_parity -- <a.mrt> <b.mrt> [envelopes=20000]
//! ```
//!
//! The envelopes, drawn with a fixed seed, sit on points of the shape
//! segments, moved by up to two detail cells (0.02°) and from 1 m to 3 km
//! across, half of them on segments whose box spans detail cells both ways
//! (where a grid that lists only the cells near a segment and one that lists
//! its whole box differ), and some anywhere in the package's box. It prints
//! one JSON summary and fails on the first envelope the two answer
//! differently.

use std::path::PathBuf;
use std::time::Instant;

use wayfarer::{GeoPoint, RoutingEngine};
use wayfarer_package::lat_lng_envelope_for_radius;

/// A detail cell's side (`wayfarer_package::request::DETAIL_TILE_DEG`).
const DETAIL_CELL_DEG: f64 = 0.02;

/// xorshift64*: a fixed sequence on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

type Segment = ((f64, f64), (f64, f64));

/// Whether the segment's box spans detail cells both ways, so that the
/// segment may miss some of them: the segments two such grids may list in
/// different cells.
fn spans_cells(((a_lat, a_lng), (b_lat, b_lng)): Segment) -> bool {
    let cell = |deg: f64, base: f64| ((deg + base) / DETAIL_CELL_DEG).floor();
    cell(a_lat, 90.0) != cell(b_lat, 90.0) && cell(a_lng, 180.0) != cell(b_lng, 180.0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: grid_parity <a.mrt> <b.mrt> [envelopes=20000]");
        std::process::exit(2);
    }
    let count: usize = args
        .get(2)
        .map_or(20_000, |n| n.parse().expect("envelopes"));
    let a = RoutingEngine::open(&PathBuf::from(&args[0])).expect("open a");
    let b = RoutingEngine::open(&PathBuf::from(&args[1])).expect("open b");
    let (a, b) = (a.route_graph_view(), b.route_graph_view());
    assert_eq!(a.raw_edge_count(), b.raw_edge_count(), "edge counts");

    // The shape segments: every one that spans detail cells both ways, and
    // up to a million others, kept by reservoir.
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut long, mut short) = (Vec::<Segment>::new(), Vec::<Segment>::new());
    let mut short_seen = 0usize;
    let (mut min_lat, mut min_lng, mut max_lat, mut max_lng) =
        (90.0f64, 180.0f64, -90.0f64, -180.0f64);
    for raw in 0..a.raw_edge_count() {
        let Some(edge) = a.edge_record_by_raw_edge_index(raw) else {
            continue;
        };
        for window in edge.geometry.windows(2) {
            let segment = (
                (window[0].lat, window[0].lng),
                (window[1].lat, window[1].lng),
            );
            for GeoPoint { lat, lng } in [window[0], window[1]] {
                min_lat = min_lat.min(lat);
                max_lat = max_lat.max(lat);
                min_lng = min_lng.min(lng);
                max_lng = max_lng.max(lng);
            }
            if spans_cells(segment) {
                long.push(segment);
            } else {
                short_seen += 1;
                if short.len() < 1_000_000 {
                    short.push(segment);
                } else {
                    let at = rng.below(short_seen);
                    if at < short.len() {
                        short[at] = segment;
                    }
                }
            }
        }
    }
    assert!(!short.is_empty() || !long.is_empty(), "no shapes");

    let start = Instant::now();
    let (mut selected, mut empty, mut on_long) = (0usize, 0usize, 0usize);
    for index in 0..count {
        let (lat, lng) = if index % 10 == 9 {
            (
                min_lat + rng.unit() * (max_lat - min_lat),
                min_lng + rng.unit() * (max_lng - min_lng),
            )
        } else {
            let use_long = !long.is_empty() && (short.is_empty() || index % 2 == 0);
            let ((a_lat, a_lng), (b_lat, b_lng)) = if use_long {
                on_long += 1;
                long[rng.below(long.len())]
            } else {
                short[rng.below(short.len())]
            };
            let t = rng.unit();
            let reach = [0.0, 0.002, 0.01, 0.04][rng.below(4)];
            (
                a_lat + (b_lat - a_lat) * t + (rng.unit() * 2.0 - 1.0) * reach,
                a_lng + (b_lng - a_lng) * t + (rng.unit() * 2.0 - 1.0) * reach,
            )
        };
        let radius_m = [1, 30, 300, 3_000][rng.below(4)];
        let envelope = lat_lng_envelope_for_radius(GeoPoint::new(lat, lng), radius_m);
        let found_a = a.candidate_edges_in_envelope(envelope.0, envelope.1, envelope.2, envelope.3);
        let found_b = b.candidate_edges_in_envelope(envelope.0, envelope.1, envelope.2, envelope.3);
        if found_a != found_b {
            let ids = |found: &[wayfarer::internals::GraphViewEdge]| {
                found
                    .iter()
                    .map(|edge| edge.edge.edge_id)
                    .collect::<Vec<_>>()
            };
            eprintln!(
                "envelope {index} {envelope:?}: a selects {:?}, b selects {:?}",
                ids(&found_a),
                ids(&found_b)
            );
            std::process::exit(1);
        }
        selected += found_a.len();
        empty += usize::from(found_a.is_empty());
    }
    println!(
        "{{\"envelopes\": {count}, \"onLongSegments\": {on_long}, \"longSegments\": {}, \
         \"selected\": {selected}, \"empty\": {empty}, \"mismatches\": 0, \"seconds\": {:.1}}}",
        long.len(),
        start.elapsed().as_secs_f64()
    );
}
