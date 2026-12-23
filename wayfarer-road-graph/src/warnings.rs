//! Quality warnings found during enhancement: node clusters, edge quality,
//! rich-fact coverage, topology integrity, dead ends and shortcut candidates.

use super::*;

#[derive(Debug, Clone, Copy)]
pub(crate) enum ClusterWarningKind {
    NearDuplicateNodes,
    UnsnappedEndpoints,
}

/// What one cluster scan found: the cluster count and up to four examples.
pub(crate) struct ClusterWarnings {
    kind: ClusterWarningKind,
    cluster_count: usize,
    examples: Vec<RoadGraphQualityExample>,
}

impl ClusterWarnings {
    pub(crate) fn apply(self, report: &mut RoadGraphEnhancementReport) {
        match self.kind {
            ClusterWarningKind::NearDuplicateNodes => {
                report.near_duplicate_node_cluster_count = self.cluster_count;
            }
            ClusterWarningKind::UnsnappedEndpoints => {
                report.unsnapped_endpoint_cluster_count = self.cluster_count;
            }
        }
        for example in self.examples {
            push_quality_example(&mut report.warning_examples, example);
        }
    }
}

pub(crate) fn cluster_warnings(
    graph: &RoadGraph,
    radius_fixed: i32,
    kind: ClusterWarningKind,
) -> ClusterWarnings {
    let mut warnings = ClusterWarnings {
        kind,
        cluster_count: 0,
        examples: Vec::new(),
    };
    // `(node index, lat, lng)`, in node order: a candidate's position is its
    // number below.
    let network = &graph.graph;
    let mut candidates = Vec::<(u32, i32, i32)>::new();
    for index in 0..network.node_count() {
        if matches!(kind, ClusterWarningKind::UnsnappedEndpoints)
            && (network.node_source_node_id(index).is_some()
                || network.node_junction_kind(index) != RoadJunctionKind::DeadEnd)
        {
            continue;
        }
        let (lat, lng) = network.node_lat_lng(index);
        candidates.push((index as u32, to_fixed(lat), to_fixed(lng)));
    }
    // Few nodes are this close to another: the rest are set aside before the
    // sort. Dropping them keeps the others' order, and all below goes by it.
    keep_crowded(&mut candidates, radius_fixed);
    if candidates.len() < 2 {
        // The former code returned before recording a count, leaving it 0.
        return warnings;
    }

    let cell_size = radius_fixed.max(1);
    let cell_of = |candidate: u32| {
        let (_, lat_fixed, lng_fixed) = candidates[candidate as usize];
        (
            lat_fixed.div_euclid(cell_size),
            lng_fixed.div_euclid(cell_size),
        )
    };
    // Candidates by cell (and number within a cell), so the cells a candidate
    // compares with are found by sweeping: a cell's row neighbours are
    // contiguous, and as the sweep moves on, so does the start of each
    // neighbouring row's range. No map of the cells (nearly one per node at
    // this radius) is needed.
    let mut by_cell = (0..candidates.len() as u32).collect::<Vec<_>>();
    by_cell.sort_unstable_by_key(|&candidate| (cell_of(candidate), candidate));
    // The pairs within the radius, as `(candidate, row offset, column offset,
    // other)`, sorted into the order the former per-candidate scan joined
    // them (rows, then columns, then members in number order), so the joins,
    // and the roots the clusters are reported by, are the same.
    let mut pairs = Vec::<(u32, i8, i8, u32)>::new();
    let mut row_starts = [0usize; 3];
    for &candidate in &by_cell {
        let (row, column) = cell_of(candidate);
        let (_, lat_fixed, lng_fixed) = candidates[candidate as usize];
        for (d_lat, row_start) in (-1i32..=1).zip(&mut row_starts) {
            let from = (row + d_lat, column - 1);
            let to = (row + d_lat, column + 1);
            while *row_start < by_cell.len() && cell_of(by_cell[*row_start]) < from {
                *row_start += 1;
            }
            for &other in &by_cell[*row_start..] {
                let other_cell = cell_of(other);
                if other_cell > to {
                    break;
                }
                if other <= candidate {
                    continue;
                }
                let (_, other_lat, other_lng) = candidates[other as usize];
                let d_lat_fixed = lat_fixed - other_lat;
                let d_lng_fixed = lng_fixed - other_lng;
                if d_lat_fixed == 0 && d_lng_fixed == 0 {
                    continue;
                }
                if d_lat_fixed.saturating_mul(d_lat_fixed) + d_lng_fixed.saturating_mul(d_lng_fixed)
                    <= radius_fixed.saturating_mul(radius_fixed)
                {
                    pairs.push((candidate, d_lat as i8, (other_cell.1 - column) as i8, other));
                }
            }
        }
    }
    drop(by_cell);
    pairs.sort_unstable();

    // Only paired candidates can share a cluster. They are renumbered in
    // order, which keeps every join, rank and root as it was over all
    // candidates; a cluster's root and lowest member map back in order too.
    let mut members = pairs
        .iter()
        .flat_map(|&(candidate, _, _, other)| [candidate, other])
        .collect::<Vec<_>>();
    members.sort_unstable();
    members.dedup();
    let member_of = |candidate: u32| {
        members
            .binary_search(&candidate)
            .expect("a paired candidate")
    };
    let mut dsu = DisjointSet::new(members.len());
    for &(candidate, _, _, other) in &pairs {
        dsu.union(member_of(candidate), member_of(other));
    }
    drop(pairs);

    // Cluster sizes and lowest members per root, read in root order: what a
    // map of member lists keyed by root yielded, without a list per node.
    let mut cluster_size = vec![0u32; members.len()];
    let mut cluster_first = vec![0usize; members.len()];
    for index in 0..members.len() {
        let root = dsu.find(index);
        if cluster_size[root] == 0 {
            cluster_first[root] = index;
        }
        cluster_size[root] += 1;
    }
    let clusters = (0..members.len())
        .filter(|&root| cluster_size[root] > 1)
        .map(|root| {
            (
                members[cluster_first[root]] as usize,
                cluster_size[root] as usize,
            )
        })
        .collect::<Vec<_>>();
    warnings.cluster_count = clusters.len();

    for (first_member, member_count) in clusters.into_iter().take(4) {
        let (node_graph_index, lat_fixed, lng_fixed) = candidates[first_member];
        let node = graph.graph.node(NodeIndex::new(node_graph_index as usize));
        let (example_kind, label) = match kind {
            ClusterWarningKind::NearDuplicateNodes => (
                RoadGraphQualityExampleKind::NearDuplicateNodeCluster,
                "near-duplicate node cluster",
            ),
            ClusterWarningKind::UnsnappedEndpoints => (
                RoadGraphQualityExampleKind::UnsnappedEndpointCluster,
                "unsnapped endpoint cluster",
            ),
        };
        warnings.examples.push(RoadGraphQualityExample {
            kind: example_kind,
            message: format!("{} contains {} nodes", label, member_count),
            lat_fixed: Some(lat_fixed),
            lng_fixed: Some(lng_fixed),
            node_id: Some(node.id),
            component_id: node.component_id,
            ..Default::default()
        });
    }
    warnings
}

/// Drops the candidates that have no other within `radius_fixed` in both
/// coordinates, without looking at pairs: each is counted in its square of a
/// grid, by a hash of the square, and stays if a square its surroundings touch
/// counts another one. It may keep a few that are alone.
fn keep_crowded(candidates: &mut Vec<(u32, i32, i32)>, radius_fixed: i32) {
    // Wide enough that most surroundings are inside one square, narrow enough
    // that most squares hold one node.
    const SQUARE_BITS: u32 = 9;
    let slot_bits = (candidates.len().max(1) as u64 * 4)
        .next_power_of_two()
        .trailing_zeros();
    let square = |value: i64| value >> SQUARE_BITS;
    let slot = |row: i64, column: i64| {
        let key = (row as u64) << 32 ^ (column as u64 & u64::from(u32::MAX));
        (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (u64::BITS - slot_bits)) as usize
    };
    // Counts up to two are all that matters.
    let mut counts = vec![0u8; 1 << slot_bits];
    for &(_, lat, lng) in candidates.iter() {
        let count = &mut counts[slot(square(lat.into()), square(lng.into()))];
        *count = (*count + 1).min(2);
    }
    let radius = i64::from(radius_fixed);
    candidates.retain(|&(_, lat, lng)| {
        let (lat, lng) = (i64::from(lat), i64::from(lng));
        let own = (square(lat), square(lng));
        (square(lat - radius)..=square(lat + radius)).any(|row| {
            (square(lng - radius)..=square(lng + radius))
                .any(|column| counts[slot(row, column)] > u8::from((row, column) == own))
        })
    });
}

pub(crate) fn add_edge_quality_warnings(
    graph: &RoadGraph,
    report: &mut RoadGraphEnhancementReport,
    facts: &EdgeFacts<'_>,
) {
    let network = &graph.graph;
    let edge_count = network.edge_count();
    let missing_heading_count = edge_count - report.edges_with_heading_count;
    let missing_speed_count = edge_count - report.edges_with_inferred_speed_count;
    let mut short_edge_count = 0usize;
    for index in 0..edge_count {
        if network.edge_distance_m(index) < ENHANCEMENT_VERY_SHORT_EDGE_M {
            short_edge_count += 1;
            push_edge_example(graph, report, facts, index, |edge| {
                (
                    RoadGraphQualityExampleKind::AbnormalEdgeLength,
                    format!(
                        "directed edge {} has abnormal length {:.3} m",
                        edge.edge_id, edge.distance_m
                    ),
                )
            });
        }
        // Every edge with a shared info has a speed.
        if missing_speed_count > 0 && facts.info(index).is_none() {
            report.missing_shared_edge_info_count += 1;
            push_edge_example(graph, report, facts, index, |edge| {
                (
                    RoadGraphQualityExampleKind::MissingInferredSpeed,
                    format!(
                        "directed edge {} references missing shared edge metadata",
                        edge.edge_id
                    ),
                )
            });
        }
    }
    if missing_heading_count > 0 {
        report.missing_heading_edge_count = missing_heading_count;
        push_quality_example(
            &mut report.warning_examples,
            RoadGraphQualityExample {
                kind: RoadGraphQualityExampleKind::MissingHeading,
                message: format!(
                    "{} directed edges are missing headings",
                    missing_heading_count
                ),
                ..Default::default()
            },
        );
    }
    if missing_speed_count > 0 {
        report.missing_inferred_speed_edge_count = missing_speed_count;
        push_quality_example(
            &mut report.warning_examples,
            RoadGraphQualityExample {
                kind: RoadGraphQualityExampleKind::MissingInferredSpeed,
                message: format!(
                    "{} directed edges are missing inferred speeds",
                    missing_speed_count
                ),
                ..Default::default()
            },
        );
    }
    if short_edge_count > 0 {
        push_quality_example(
            &mut report.warning_examples,
            RoadGraphQualityExample {
                kind: RoadGraphQualityExampleKind::AbnormalEdgeLength,
                message: format!("{} directed edges are shorter than 1 m", short_edge_count),
                ..Default::default()
            },
        );
    }
}

/// The rich facts a class of a major road is missing: a bit each, none for a
/// class of a minor road.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MissingRichFacts(u8);

impl MissingRichFacts {
    const LANE: u8 = 1 << 0;
    const SIGN_OR_DESTINATION: u8 = 1 << 1;
    const ADMIN: u8 = 1 << 2;
    const TIMEZONE: u8 = 1 << 3;

    pub(crate) fn of(info: &SharedEdgeInfo) -> Self {
        if !is_major_road_for_rich_fact_coverage(info.road_type) {
            return Self(0);
        }
        let missing_lane = info.lane_count.is_none()
            && info.lanes.is_none()
            && info.turn_lanes.is_none()
            && info.turn_lanes_forward.is_none()
            && info.turn_lanes_backward.is_none();
        let missing_sign_or_destination = info.name.is_none()
            && info.ref_name.is_none()
            && info.route_refs.is_empty()
            && info.destination.is_none()
            && info.destination_ref.is_none()
            && info.destination_street.is_none()
            && info.junction_ref.is_none();
        let missing_admin = info.admin_country_id.is_none() || info.admin_region_id.is_none();
        let missing_timezone = info.timezone_id.is_none();
        let bits = [
            (missing_lane, Self::LANE),
            (missing_sign_or_destination, Self::SIGN_OR_DESTINATION),
            (missing_admin, Self::ADMIN),
            (missing_timezone, Self::TIMEZONE),
        ];
        Self(
            bits.into_iter()
                .filter(|(missing, _)| *missing)
                .fold(0, |bits, (_, bit)| bits | bit),
        )
    }
}

pub(crate) fn add_rich_road_fact_coverage_warnings(
    graph: &RoadGraph,
    report: &mut RoadGraphEnhancementReport,
    facts: &EdgeFacts<'_>,
) {
    let mut example_count = 0usize;
    // Edges by the facts they are missing.
    let mut edge_counts = [0usize; 1 << 4];
    for index in 0..graph.graph.edge_count() {
        let Some(info) = facts.get(index) else {
            continue;
        };
        let MissingRichFacts(missing) = info.missing_rich_facts;
        edge_counts[missing as usize] += 1;
        if missing != 0 && example_count < 8 {
            example_count += 1;
            push_edge_example(graph, report, facts, index, |edge| {
                let missing = [
                    (MissingRichFacts::LANE, "lane"),
                    (MissingRichFacts::SIGN_OR_DESTINATION, "sign/destination"),
                    (MissingRichFacts::ADMIN, "admin"),
                    (MissingRichFacts::TIMEZONE, "timezone"),
                ]
                .into_iter()
                .filter(|(bit, _)| missing & bit != 0)
                .map(|(_, name)| name)
                .collect::<Vec<_>>();
                (
                    RoadGraphQualityExampleKind::MissingRichRoadFacts,
                    format!(
                        "major directed edge {} is missing rich road facts: {}",
                        edge.edge_id,
                        missing.join(", ")
                    ),
                )
            });
        }
    }
    let missing = |bit: u8| {
        edge_counts
            .iter()
            .enumerate()
            .filter(|(missing, _)| *missing as u8 & bit != 0)
            .map(|(_, count)| count)
            .sum::<usize>()
    };
    report.major_edge_missing_lane_fact_count += missing(MissingRichFacts::LANE);
    report.major_edge_missing_sign_or_destination_fact_count +=
        missing(MissingRichFacts::SIGN_OR_DESTINATION);
    report.major_edge_missing_admin_fact_count += missing(MissingRichFacts::ADMIN);
    report.major_edge_missing_timezone_fact_count += missing(MissingRichFacts::TIMEZONE);
}

fn is_major_road_for_rich_fact_coverage(road_type: RoadType) -> bool {
    matches!(
        road_type,
        RoadType::Motorway | RoadType::Primary | RoadType::Secondary | RoadType::Tertiary
    )
}

/// What [`add_topology_integrity_warnings`] takes from enhancement.
pub(crate) struct TopologyFacts<'a> {
    /// Each edge's opposing edge ([`opposing_edge_indices`]).
    pub(crate) opposing: &'a [u32],
    pub(crate) incoming_counts: &'a [u32],
    pub(crate) outgoing_counts: &'a [u32],
    pub(crate) largest_component_id: Option<u32>,
}

/// Whether `distance_m` is within the tolerance of `geometry`'s length
/// ([`add_topology_integrity_warnings`]), told from a rough length.
///
/// It takes the parallels' scale from the first point alone, a cosine for the
/// polyline instead of five trigonometric functions a step, and asks for the
/// least tolerance, 5 m, less what that can be off by. `false` when unsure:
/// the exact length decides then.
fn is_surely_near_length(geometry: InfoGeometry<'_>, distance_m: f32) -> bool {
    /// Within this many degrees of the first point (some 50 km) a step is as
    /// long as on a plane, to 1 in 10^5.
    const NEAR_DEG: f64 = 0.5;
    const DEG_M: f64 = wayfarer_package::format::EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
    let first = geometry.get(0);
    let scale = math::cos(first.0.to_radians());
    let mut previous = first;
    let (mut length_deg, mut lng_deg, mut lat_reach_deg) = (0.0f64, 0.0f64, 0.0f64);
    for point in geometry.iter().skip(1) {
        let (lat_reach, lng_reach) = ((point.0 - first.0).abs(), (point.1 - first.1).abs());
        if !(lat_reach < NEAR_DEG && lng_reach < NEAR_DEG) {
            return false;
        }
        lat_reach_deg = lat_reach_deg.max(lat_reach);
        let d_lat = point.0 - previous.0;
        let d_lng = point.1 - previous.1;
        lng_deg += d_lng.abs();
        length_deg += (d_lat * d_lat + (d_lng * scale) * (d_lng * scale)).sqrt();
        previous = point;
    }
    // A parallel's scale differs from the first point's by at most the
    // latitude between them (in radians).
    let off_deg = lng_deg * lat_reach_deg.to_radians() + length_deg * 1e-4;
    (f64::from(distance_m) - length_deg * DEG_M).abs() + off_deg * DEG_M < 4.9
}

pub(crate) fn add_topology_integrity_warnings(
    graph: &RoadGraph,
    report: &mut RoadGraphEnhancementReport,
    facts: &EdgeFacts<'_>,
    out_edges: &Adjacency,
    topology: TopologyFacts<'_>,
) {
    // Both checks compare edges that leave the same node, so they walk the
    // graph's own adjacency: the former per-edge `BTreeSet` / `BTreeMap`, and
    // then sorted vectors of every edge's key, dominated enhancement's peak
    // memory, yet only a handful of duplicates are ever reported.
    let TopologyFacts {
        opposing,
        incoming_counts,
        outgoing_counts,
        largest_component_id,
    } = topology;
    let network = &graph.graph;
    let has_edge = |source: usize, target: usize, id: u64, direction: TraversalDirection| {
        out_edges
            .edges(NodeIndex::new(source))
            .iter()
            .map(|&edge| edge as usize)
            .any(|edge| {
                network.target(edge).index() == target
                    && network.edge_shared_info_id(edge) == id
                    && network.edge_traversal_direction(edge) == direction
            })
    };
    let geometry_distance_m =
        |info: usize| calculate_path_distance(graph.shared_edge_infos.at(info).geometry) as f32;
    // The checks each directed edge fails, decided in parallel; the walk below
    // counts them and records examples in edge order, as before.
    const DIRECTIONAL_MISMATCH: u8 = 1 << 0;
    const MISSING_OPPOSING: u8 = 1 << 1;
    const MISSING_GEOMETRY: u8 = 1 << 2;
    const DISTANCE_MISMATCH: u8 = 1 << 3;
    const UNREACHABLE_MAJOR: u8 = 1 << 4;
    const UNCONNECTED_LINK: u8 = 1 << 5;
    let failed_checks = |edge: usize| {
        let Some(info_at) = facts.info(edge) else {
            return 0u8;
        };
        // SAR-only edges have no legal access by design (and no
        // component): they are not the legal network's defects.
        if network.edge_direction_osm_mode_mask(edge) == 0 {
            return 0u8;
        }
        let info = facts.of_info(info_at);
        let source = network.source(edge).index();
        let target = network.target(edge).index();
        let direction = network.edge_traversal_direction(edge);
        let mut failed = 0u8;
        let (expected_mask, expected_mobility_mask) = match direction {
            TraversalDirection::Forward => {
                (info.osm_forward_mode_mask, info.forward_mobility_mode_mask)
            }
            TraversalDirection::Backward => {
                (info.osm_reverse_mode_mask, info.backward_mobility_mode_mask)
            }
        };
        if expected_mask == 0 || network.edge_mobility_mode_mask(edge) != expected_mobility_mask {
            failed |= DIRECTIONAL_MISMATCH;
        }
        if info.directional_access == DirectionalAccess::Both {
            // The opposing edge is over the same shared info in the other
            // direction: nearly always the one looked for.
            let opposing = opposing[edge] as usize;
            let found = opposing < network.edge_count()
                && network.source(opposing).index() == target
                && network.target(opposing).index() == source;
            if !found
                && !has_edge(
                    target,
                    source,
                    network.edge_shared_info_id(edge),
                    opposite_traversal_direction(direction),
                )
            {
                failed |= MISSING_OPPOSING;
            }
        }
        let geometry = graph.shared_edge_infos.at(info_at).geometry;
        let distance_m = network.edge_distance_m(edge);
        if geometry.len() < 2 {
            failed |= MISSING_GEOMETRY;
        } else if !is_surely_near_length(geometry, distance_m) {
            let geometry_distance_m = geometry_distance_m(info_at);
            let tolerance_m = 5.0f32.max(geometry_distance_m * 0.15);
            if (distance_m - geometry_distance_m).abs() > tolerance_m {
                failed |= DISTANCE_MISMATCH;
            }
        }
        if is_major_road_type(info.road_type)
            && largest_component_id.is_some()
            && network.node_component_id(source) != largest_component_id
        {
            failed |= UNREACHABLE_MAJOR;
        }
        let incident = |node: usize| incoming_counts[node] + outgoing_counts[node];
        if info.is_link
            && (network.node_component_id(source) != largest_component_id
                || incident(source) <= 1
                || incident(target) <= 1)
        {
            failed |= UNCONNECTED_LINK;
        }
        failed
    };
    let failed_edges = (0..network.edge_count())
        .into_par_iter()
        .with_min_len(1 << 12)
        .filter_map(|edge| {
            let failed = failed_checks(edge);
            (failed != 0).then_some((edge as u32, failed))
        })
        .collect::<Vec<_>>();

    /// How many examples of each failed check are recorded.
    const EXAMPLES: usize = 4;
    for (index, failed) in failed_edges {
        let index = index as usize;
        if failed & DIRECTIONAL_MISMATCH != 0 {
            report.directional_access_mismatch_count += 1;
            if report.directional_access_mismatch_count <= EXAMPLES {
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::DirectionalAccessMismatch,
                        format!(
                            "directed edge {} traversal/access masks do not match shared edge access",
                            edge.edge_id
                        ),
                    )
                });
            }
        }

        if failed & MISSING_OPPOSING != 0 {
            report.missing_opposing_edge_count += 1;
            if report.missing_opposing_edge_count <= EXAMPLES {
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::MissingOpposingEdge,
                        format!(
                            "directed edge {} has no opposing edge for bidirectional shared segment {}",
                            edge.edge_id, edge.shared_edge_info_id
                        ),
                    )
                });
            }
        }

        if failed & MISSING_GEOMETRY != 0 {
            report.missing_geometry_count += 1;
            if report.missing_geometry_count <= EXAMPLES {
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::MissingGeometry,
                        format!(
                            "directed edge {} references shared segment {} with fewer than two geometry points",
                            edge.edge_id, edge.shared_edge_info_id
                        ),
                    )
                });
            }
        } else if failed & DISTANCE_MISMATCH != 0 {
            report.distance_geometry_mismatch_count += 1;
            if report.distance_geometry_mismatch_count <= EXAMPLES {
                let geometry_distance_m = facts.info(index).map_or(0.0, geometry_distance_m);
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::DistanceGeometryMismatch,
                        format!(
                            "directed edge {} distance {:.1} m differs from geometry {:.1} m",
                            edge.edge_id, edge.distance_m, geometry_distance_m
                        ),
                    )
                });
            }
        }

        if failed & UNREACHABLE_MAJOR != 0 {
            report.unreachable_major_edge_count += 1;
            if report.unreachable_major_edge_count <= EXAMPLES {
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::UnreachableMajorRoad,
                        format!(
                            "major directed edge {} is outside the largest routeable component",
                            edge.edge_id
                        ),
                    )
                });
            }
        }

        if failed & UNCONNECTED_LINK != 0 {
            report.unconnected_link_edge_count += 1;
            if report.unconnected_link_edge_count <= EXAMPLES {
                push_edge_example(graph, report, facts, index, |edge| {
                    (
                        RoadGraphQualityExampleKind::UnconnectedLink,
                        format!(
                            "link directed edge {} appears disconnected or weakly attached",
                            edge.edge_id
                        ),
                    )
                });
            }
        }
    }

    // Legal edges with an info that share their source, target, way and
    // direction: groups in that key's order, each in edge order (the order the
    // former map appended examples in).
    let duplicate_groups = (0..network.node_count())
        .into_par_iter()
        .with_min_len(1 << 12)
        .filter_map(|source| {
            let edges = out_edges.edges(NodeIndex::new(source));
            // Few nodes have two edges to one other node.
            let repeats_target = edges.len() > 16
                || edges.iter().enumerate().any(|(at, &edge)| {
                    let target = network.target(edge as usize);
                    edges[..at]
                        .iter()
                        .any(|&other| network.target(other as usize) == target)
                });
            if !repeats_target {
                return None;
            }
            let groups = duplicate_edges(facts, network, source, edges);
            (!groups.is_empty()).then_some(groups)
        })
        .collect::<Vec<_>>();
    for (key, group) in duplicate_groups.iter().flatten() {
        report.duplicate_parallel_edge_count += group.len() - 1;
        for &index in group.iter().skip(1).take(4) {
            push_edge_example(graph, report, facts, index, |edge| {
                (
                    RoadGraphQualityExampleKind::DuplicateParallelEdge,
                    format!(
                        "directed edge {} duplicates OSM way {} between the same node pair",
                        edge.edge_id, key.2
                    ),
                )
            });
        }
    }
}

/// An edge's source, target, way and direction.
type DuplicateKey = (usize, usize, i64, TraversalDirection);

/// The groups of more than one of `source`'s out-`edges` that share a key, in
/// key order, each in edge order.
fn duplicate_edges(
    facts: &EdgeFacts<'_>,
    network: &RoadNetwork,
    source: usize,
    edges: &[u32],
) -> Vec<(DuplicateKey, Vec<usize>)> {
    let mut keys = edges
        .iter()
        .map(|&edge| edge as usize)
        .filter(|&edge| network.edge_direction_osm_mode_mask(edge) != 0)
        .filter_map(|edge| {
            let key: DuplicateKey = (
                source,
                network.target(edge).index(),
                facts.osm_way_id(facts.info(edge)?),
                network.edge_traversal_direction(edge),
            );
            Some((key, edge))
        })
        .collect::<Vec<_>>();
    keys.sort_unstable();
    keys.chunk_by(|left, right| left.0 == right.0)
        .filter(|group| group.len() > 1)
        .map(|group| (group[0].0, group.iter().map(|&(_, edge)| edge).collect()))
        .collect()
}

fn is_major_road_type(road_type: RoadType) -> bool {
    matches!(
        road_type,
        RoadType::Motorway | RoadType::Primary | RoadType::Secondary
    )
}

pub(crate) fn add_dead_end_quality_warnings(
    graph: &RoadGraph,
    report: &mut RoadGraphEnhancementReport,
    facts: &EdgeFacts<'_>,
) {
    const EXAMPLES: usize = 8;
    let network = &graph.graph;
    let ends = |edge: usize| [network.source(edge).index(), network.target(edge).index()];
    let mut touches_non_service = vec![false; network.node_count()];
    for edge in 0..network.edge_count() {
        if facts
            .get(edge)
            .is_some_and(|info| !info.is_service_like && info.road_type != RoadType::Path)
        {
            for node in ends(edge) {
                touches_non_service[node] = true;
            }
        }
    }
    // The first dead ends in node order, with their edges' lineage.
    let mut dead_ends = (0..network.node_count())
        .filter(|&node| {
            touches_non_service[node]
                && network.node_junction_kind(node) == RoadJunctionKind::DeadEnd
        })
        .take(EXAMPLES.min(ENHANCEMENT_WARNING_EXAMPLE_LIMIT - report.warning_examples.len()))
        .map(|node| (node, BTreeSet::new()))
        .collect::<Vec<_>>();
    if dead_ends.is_empty() {
        return;
    }
    let mut is_reported = touches_non_service;
    is_reported.fill(false);
    for (node, _) in &dead_ends {
        is_reported[*node] = true;
    }
    for edge in 0..network.edge_count() {
        if !ends(edge).iter().any(|&node| is_reported[node]) {
            continue;
        }
        let lineage = edge_lineage(graph, facts, edge);
        for (_, source_lineage_ids) in dead_ends
            .iter_mut()
            .filter(|(node, _)| ends(edge).contains(node))
        {
            source_lineage_ids.extend(lineage.iter().copied());
        }
    }
    for (node, source_lineage_ids) in dead_ends {
        let node = network.node(NodeIndex::new(node));
        push_quality_example(
            &mut report.warning_examples,
            RoadGraphQualityExample {
                kind: RoadGraphQualityExampleKind::NonServiceDeadEnd,
                message: format!("dead-end node {} touches non-service road edges", node.id),
                lat_fixed: Some(to_fixed(node.lat)),
                lng_fixed: Some(to_fixed(node.lng)),
                node_id: Some(node.id),
                component_id: node.component_id,
                source_lineage_ids: source_lineage_ids.into_iter().collect(),
                ..Default::default()
            },
        );
    }
}

/// What the edges of a shortcut have in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShortcutKey<'a> {
    road_type: RoadTypeCode,
    name: Option<&'a str>,
    ref_name: Option<&'a str>,
    access: Option<&'a str>,
}

/// [`road_type_index`], which can be hashed.
type RoadTypeCode = usize;

/// Each class's [`ShortcutKey`], as a number: equal for equal keys.
fn shortcut_key_numbers(classes: &SharedInfoClasses) -> Vec<u32> {
    let mut numbers = FxHashMap::<ShortcutKey<'_>, u32>::default();
    (0..classes.len() as u32)
        .map(|class| {
            let info = classes.get(class);
            let next = numbers.len() as u32;
            *numbers
                .entry(ShortcutKey {
                    road_type: road_type_index(info.road_type),
                    name: info.name.as_deref(),
                    ref_name: info.ref_name.as_deref(),
                    access: info.access.as_deref(),
                })
                .or_insert(next)
        })
        .collect()
}

pub(crate) fn detect_shortcut_candidates(
    graph: &RoadGraph,
    facts: &EdgeFacts<'_>,
    out_edges: &Adjacency,
) -> RoadGraphShortcutCandidateReport {
    let mut report = RoadGraphShortcutCandidateReport::default();
    let network = &graph.graph;
    let class_keys = shortcut_key_numbers(graph.shared_edge_infos.classes());
    let key_of = |edge: usize| {
        facts
            .info(edge)
            .map(|info| class_keys[facts.class_of_info(info) as usize])
    };
    // The only out-edge of `node` with `key`, but for `current` and those back
    // to `previous`, if exactly one is.
    let successor = |node: usize, previous: usize, current: usize, key: u32| {
        let mut candidates = out_edges
            .edges(NodeIndex::new(node))
            .iter()
            .map(|&edge| edge as usize)
            .filter(|&edge| {
                edge != current
                    && network.target(edge).index() != previous
                    && key_of(edge) == Some(key)
            });
        candidates.next().filter(|_| candidates.next().is_none())
    };
    // Edges already in a candidate, by edge index. Edge ids are unique, so this
    // is the former set of edge ids without a tree lookup per edge.
    let mut seen_edges = vec![false; network.edge_count()];
    let mut chain = Vec::new();
    for first_edge in 0..network.edge_count() {
        let mut end_node = network.target(first_edge).index();
        // Most edges end at a junction: they start no chain.
        if network.node_junction_kind(end_node) != RoadJunctionKind::Through
            || seen_edges[first_edge]
        {
            continue;
        }
        let Some(key) = key_of(first_edge) else {
            continue;
        };
        let start_node = network.source(first_edge).index();
        let mut previous_node = start_node;
        let mut distance_m = network.edge_distance_m(first_edge).max(0.0);
        chain.clear();
        chain.push(first_edge);
        while network.node_junction_kind(end_node) == RoadJunctionKind::Through {
            let current = chain[chain.len() - 1];
            let Some(next) = successor(end_node, previous_node, current, key) else {
                break;
            };
            if seen_edges[next] || chain.contains(&next) {
                break;
            }
            chain.push(next);
            distance_m += network.edge_distance_m(next).max(0.0);
            previous_node = end_node;
            end_node = network.target(next).index();
        }

        if chain.len() < 2 {
            continue;
        }

        for &edge in &chain {
            seen_edges[edge] = true;
        }
        report.candidate_count += 1;
        report.candidate_edge_count += chain.len();
        if report.examples.len() < 8 {
            let info = facts
                .info(first_edge)
                .expect("the chain's first edge has a key");
            let attrs = graph.shared_edge_infos.at(info).attrs;
            let start = network.node(NodeIndex::new(start_node));
            report.examples.push(RoadGraphShortcutCandidateExample {
                start_node_id: start.id,
                end_node_id: network.node_id(end_node),
                edge_count: chain.len(),
                distance_millimeters: (distance_m * 1000.0).round().max(0.0) as u64,
                road_type: attrs.road_type,
                name: attrs.name.as_deref().map(str::to_string),
                ref_name: attrs.ref_name.as_deref().map(str::to_string),
                component_id: start.component_id,
            });
        }
    }
    report
}

/// The source lineage of `edge`: its shared info's (none when the info is
/// missing).
fn edge_lineage<'a>(graph: &'a RoadGraph, facts: &EdgeFacts<'_>, edge: usize) -> &'a [i64] {
    facts.info(edge).map_or(&[], |info| {
        graph.shared_edge_infos.at(info).source_lineage_ids
    })
}

/// Records an example about the edge at `index`, whose kind and message
/// `describe` gives, unless the report has all it takes.
fn push_edge_example(
    graph: &RoadGraph,
    report: &mut RoadGraphEnhancementReport,
    facts: &EdgeFacts<'_>,
    index: usize,
    describe: impl FnOnce(&RoadEdge) -> (RoadGraphQualityExampleKind, String),
) {
    if report.warning_examples.len() >= ENHANCEMENT_WARNING_EXAMPLE_LIMIT {
        return;
    }
    let network = &graph.graph;
    let edge = network.edge(EdgeIndex::new(index));
    let (kind, message) = describe(&edge);
    report.warning_examples.push(RoadGraphQualityExample {
        kind,
        message,
        edge_id: Some(edge.edge_id),
        component_id: network.node_component_id(network.source(index).index()),
        source_lineage_ids: edge_lineage(graph, facts, index).to_vec(),
        ..Default::default()
    });
}

pub(crate) fn push_quality_example(
    examples: &mut Vec<RoadGraphQualityExample>,
    example: RoadGraphQualityExample,
) {
    if examples.len() < ENHANCEMENT_WARNING_EXAMPLE_LIMIT {
        examples.push(example);
    }
}

#[derive(Debug, Clone)]
struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
            rank: vec![0; len],
        }
    }

    fn find(&mut self, value: usize) -> usize {
        if self.parent[value] != value {
            self.parent[value] = self.find(self.parent[value]);
        }
        self.parent[value]
    }

    fn union(&mut self, a: usize, b: usize) {
        let mut a_root = self.find(a);
        let mut b_root = self.find(b);
        if a_root == b_root {
            return;
        }
        if self.rank[a_root] < self.rank[b_root] {
            std::mem::swap(&mut a_root, &mut b_root);
        }
        self.parent[b_root] = a_root;
        if self.rank[a_root] == self.rank[b_root] {
            self.rank[a_root] += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A splitmix64 stream.
    fn random(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (*state ^ (*state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[test]
    fn crowded_candidates_keep_every_pair_within_the_radius() {
        let mut state = 7;
        for (radius, span) in [(25, 3_000), (100, 20_000), (25, i64::from(u32::MAX))] {
            let candidates = (0..400)
                .map(|index| {
                    let mut at = || (random(&mut state) % span as u64) as i64 - span / 2;
                    (index, at() as i32, at() as i32)
                })
                .chain([(400, i32::MAX, i32::MIN), (401, i32::MAX - 3, i32::MIN + 3)])
                .collect::<Vec<_>>();
            let mut kept = candidates.clone();
            keep_crowded(&mut kept, radius);
            assert!(kept.is_sorted());
            let near = |a: i32, b: i32| (i64::from(a) - i64::from(b)).abs() <= i64::from(radius);
            for one in &candidates {
                let paired = candidates
                    .iter()
                    .any(|other| other.0 != one.0 && near(one.1, other.1) && near(one.2, other.2));
                assert!(!paired || kept.contains(one), "{one:?}");
            }
        }
    }

    #[test]
    fn a_rough_length_agrees_with_the_exact_tolerance() {
        let mut state = 11;
        let mut sure = 0;
        for case in 0..4_000 {
            let mut unit = || (random(&mut state) % 2_000_001) as f64 / 1e6 - 1.0;
            let step = [1e-5, 1e-3, 3e-2, 0.4][case % 4];
            let mut point = (unit() * 89.0, unit() * 180.0);
            let mut points = vec![point];
            for _ in 0..1 + case % 7 {
                point = (point.0 + unit() * step, point.1 + unit() * step);
                points.push(point);
            }
            let mut infos = SharedEdgeInfos::new();
            infos.push(SharedEdgeInfo {
                geometry: points,
                ..Default::default()
            });
            let geometry = infos.at(0).geometry;
            let exact = calculate_path_distance(geometry) as f32;
            for distance_m in [exact, exact + 4.0, exact + 4.95, exact + 5.05, exact * 1.2] {
                if is_surely_near_length(geometry, distance_m) {
                    sure += 1;
                    assert!(
                        (distance_m - exact).abs() <= 5.0,
                        "case {case}: {distance_m}"
                    );
                }
            }
        }
        assert!(sure > 4_000, "only {sure} lengths told roughly");
    }
}
