//! Data-quality diagnostics of a package's network: each profile's strongly
//! connected components and the edges outside its largest one, and the
//! turn and conditional restrictions with what looks wrong about them.
//!
//! Connectivity is over junctions: an edge leads to every edge the profile
//! may take at its end node, turn restrictions aside. A turn restriction can
//! still cut a piece off that these layers show as connected.

use serde::{Deserialize, Serialize};

use super::{NetworkCosting, NetworkExportRequest, edges_in_bbox, resolve_profiles};
use crate::package::{RoutingPackage, SearchGraph};
use crate::search::RoutingEngine;
use crate::types::{GeoPoint, MobilityProfile, RouteError};
use wayfarer_package::request::RequestView;

/// Way ids a component lists at most (enough to find it on a map).
const COMPONENT_WAY_IDS: usize = 20;

/// Metres of the first and last edge a turn restriction's line keeps on
/// either side of its junction.
const RESTRICTION_ARM_M: f64 = 30.0;

/// How an edge outside a profile's largest component relates to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NetworkReachability {
    /// Reached from the largest component, but no way back: a route can
    /// enter and is trapped (a one-way into a dead end, a missing link).
    CannotLeave,
    /// Leads to the largest component, but can't be reached from it.
    CannotEnter,
    /// Neither: an island.
    Isolated,
}

/// One strongly connected component of a profile's network.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkComponent {
    /// The component's rank by edge count: 0 for the largest, 1 for the
    /// next, …
    pub id: u32,
    pub node_count: usize,
    /// Its edges (both directions of a two-way street count).
    pub edge_count: usize,
    /// The length of its edges, each stretch once.
    pub length_m: f64,
    /// `[minLng, minLat, maxLng, maxLat]` of its nodes.
    pub bbox: [f64; 4],
    /// The first OSM ways it lies on, in edge order (at most 20).
    pub osm_way_ids: Vec<i64>,
    /// Its edges, in edge order; empty for the largest component.
    pub edge_ids: Vec<u64>,
}

/// An edge outside a profile's largest component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkUnreachableEdge {
    pub edge_id: u64,
    pub reachability: NetworkReachability,
    /// The component the edge lies in (its `id`), when both its ends are in
    /// one; `None` for an edge between components.
    pub component_id: Option<u32>,
}

/// One profile's connectivity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkConnectivity {
    pub profile: MobilityProfile,
    /// The edges the profile may use.
    pub usable_edge_count: usize,
    /// Components with at least one edge, the largest included.
    pub component_count: usize,
    /// The largest component (without its edge list); `None` when the
    /// profile can use no edge.
    pub main_component: Option<NetworkComponent>,
    /// Every other component with an edge, largest first (those meeting
    /// the request's box).
    pub components: Vec<NetworkComponent>,
    /// The usable edges outside the largest component, in edge order (those
    /// in the request's box).
    pub unreachable: Vec<NetworkUnreachableEdge>,
}

/// What kind of restriction a [`NetworkRestriction`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NetworkRestrictionKind {
    /// A forbidden turn from one edge onto the next at a junction (OSM
    /// `restriction` relations with a via node; an `only_*` restriction is
    /// stored as the turns it forbids).
    Turn,
    /// A forbidden sequence through one or more via ways.
    ViaWay,
    /// A way's `*:conditional` tags.
    Conditional,
}

/// What looks wrong about a restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NetworkIssueCode {
    /// The restriction names an edge the profile can't use, so it changes
    /// nothing for that profile.
    UnusableEdge,
    /// With the junction's turn restrictions, the profile arriving on the
    /// edge has no way on: every edge it could take is forbidden.
    NoExit,
    /// A conditional tag the engine can't read.
    Unparsed,
    /// A conditional tag whose condition the engine never evaluates as
    /// holding (a vehicle property, a sun time, a holiday alone): routing
    /// ignores it.
    NeverActive,
    /// A conditional tag whose key binds no profile (`bus`, `psv`, …).
    BindsNoProfile,
}

/// One issue of a restriction, for one profile or for all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkIssue {
    pub code: NetworkIssueCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<MobilityProfile>,
}

impl NetworkIssue {
    /// `code`, or `code:profile` (`no_exit:wheeled`).
    pub fn label(&self) -> String {
        let code = serde_json::to_value(self.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        match self.profile {
            Some(profile) => format!("{code}:{}", profile_name(profile)),
            None => code,
        }
    }
}

/// A restriction as the package stores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkRestriction {
    pub kind: NetworkRestrictionKind,
    /// A turn: the edge it forbids leaving and the edge it forbids
    /// entering. A via-way restriction: the forbidden sequence. A
    /// conditional: the edges of the way's stretch.
    pub edge_ids: Vec<u64>,
    /// The OSM ways of `edge_ids`, each once, in order.
    pub osm_way_ids: Vec<i64>,
    /// A turn's junction, as an OSM node (format 3 packages).
    pub via_osm_node_id: Option<i64>,
    /// The request's profiles it applies to (a conditional: those its keys
    /// bind).
    pub profiles: Vec<MobilityProfile>,
    /// A conditional's tags.
    pub conditions: Vec<String>,
    pub issues: Vec<NetworkIssue>,
    /// It does nothing for any profile it applies to, traps a profile, or
    /// can't be read or never holds.
    pub inconsistent: bool,
    /// A turn: the end of the first edge and the start of the second
    /// (30 m each); a via-way restriction: its sequence trimmed so; a
    /// conditional: the stretch.
    pub geometry: Vec<GeoPoint>,
}

/// A profile's JSON name (`on_foot`).
pub(crate) fn profile_name(profile: MobilityProfile) -> String {
    serde_json::to_value(profile)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// One bit per edge.
struct EdgeBits(Vec<u64>);

impl EdgeBits {
    fn new(len: usize, set: impl Fn(usize) -> bool + Sync) -> Self {
        use rayon::prelude::*;
        Self(
            (0..len.div_ceil(64))
                .into_par_iter()
                .map(|word| {
                    (0..64)
                        .filter(|bit| word * 64 + bit < len && set(word * 64 + bit))
                        .fold(0u64, |bits, bit| bits | (1 << bit))
                })
                .collect(),
        )
    }

    #[inline]
    fn get(&self, at: usize) -> bool {
        self.0[at / 64] & (1 << (at % 64)) != 0
    }
}

/// The nodes reached from `seeds` over usable edges, forward (out-edges) or
/// backward (in-edges).
fn reach(g: &SearchGraph<'_>, usable: &EdgeBits, seeds: &[u32], forward: bool) -> Vec<bool> {
    let mut seen = vec![false; g.node_count];
    let mut queue = Vec::with_capacity(seeds.len());
    for seed in seeds {
        if !std::mem::replace(&mut seen[*seed as usize], true) {
            queue.push(*seed);
        }
    }
    while let Some(node) = queue.pop() {
        let node = node as usize;
        if forward {
            for edge in g.first_out[node]..g.first_out[node + 1] {
                let next = g.edge_target(edge as usize);
                if usable.get(edge as usize) && !std::mem::replace(&mut seen[next as usize], true) {
                    queue.push(next);
                }
            }
        } else {
            for (edge, source) in g.in_edges(node) {
                if usable.get(edge as usize) && !std::mem::replace(&mut seen[source as usize], true)
                {
                    queue.push(source);
                }
            }
        }
    }
    seen
}

fn grow_bbox(bbox: &mut [f64; 4], (lat, lng): (f64, f64)) {
    bbox[0] = bbox[0].min(lng);
    bbox[1] = bbox[1].min(lat);
    bbox[2] = bbox[2].max(lng);
    bbox[3] = bbox[3].max(lat);
}

/// One profile's connectivity (see [`RoutingEngine::network_connectivity`]).
fn connectivity(
    costing: &NetworkCosting<'_>,
    slot: usize,
    inside: Option<&[u32]>,
) -> NetworkConnectivity {
    let g = &costing.view;
    let profile = costing.sources[slot].profile;
    let usable = EdgeBits::new(g.edge_count, |edge| costing.usable(slot, edge as u32));
    let (component, count) = wayfarer_package::components::strongly_connected_components(
        g.first_out,
        g.edge_targets(),
        |edge| usable.get(edge),
    );
    // Internal edges and nodes per component.
    let mut edges = vec![0usize; count as usize];
    let mut usable_edge_count = 0;
    for node in 0..g.node_count {
        for edge in g.first_out[node] as usize..g.first_out[node + 1] as usize {
            if usable.get(edge) {
                usable_edge_count += 1;
                if component[g.edge_target(edge) as usize] == component[node] {
                    edges[component[node] as usize] += 1;
                }
            }
        }
    }
    let mut nodes = vec![0usize; count as usize];
    for of in &component {
        nodes[*of as usize] += 1;
    }
    // Components with an edge, largest first (ties to the earlier found).
    let mut ranked = (0..count)
        .filter(|c| edges[*c as usize] > 0)
        .collect::<Vec<_>>();
    ranked.sort_by_key(|c| std::cmp::Reverse(edges[*c as usize]));
    let mut rank = vec![u32::MAX; count as usize];
    for (at, c) in ranked.iter().enumerate() {
        rank[*c as usize] = at as u32;
    }
    let Some(&main) = ranked.first() else {
        return NetworkConnectivity {
            profile,
            usable_edge_count,
            component_count: 0,
            main_component: None,
            components: Vec::new(),
            unreachable: Vec::new(),
        };
    };
    let main_nodes = (0..g.node_count as u32)
        .filter(|node| component[*node as usize] == main)
        .collect::<Vec<_>>();
    let from_main = reach(g, &usable, &main_nodes, true);
    let to_main = reach(g, &usable, &main_nodes, false);
    drop(main_nodes);

    let selected = |edge: u32| inside.is_none_or(|inside| inside.binary_search(&edge).is_ok());
    let mut summaries = ranked
        .iter()
        .map(|c| NetworkComponent {
            id: rank[*c as usize],
            node_count: nodes[*c as usize],
            edge_count: edges[*c as usize],
            length_m: 0.0,
            bbox: [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            osm_way_ids: Vec::new(),
            edge_ids: Vec::new(),
        })
        .collect::<Vec<_>>();
    let mut meets_box = vec![inside.is_none(); ranked.len()];
    let mut unreachable = Vec::new();
    for node in 0..g.node_count {
        for edge in g.first_out[node]..g.first_out[node + 1] {
            if !usable.get(edge as usize) {
                continue;
            }
            let target = g.edge_target(edge as usize) as usize;
            let own = (component[target] == component[node])
                .then(|| rank[component[node] as usize])
                .filter(|rank| *rank != u32::MAX);
            if let Some(id) = own {
                let summary = &mut summaries[id as usize];
                let index = edge as usize;
                let twin = g.edge_twin(index);
                // Each stretch once: a twin inside the component counts at
                // the smaller index.
                let twin_inside = twin != wayfarer_package::format::NO_TWIN
                    && usable.get(twin as usize)
                    && twin < edge;
                if !twin_inside {
                    summary.length_m += f64::from(g.edge_length[index]);
                }
                grow_bbox(&mut summary.bbox, g.node_lat_lng(node as u32));
                grow_bbox(&mut summary.bbox, g.node_lat_lng(target as u32));
                if id != 0 {
                    summary.edge_ids.push(g.edge_id(index));
                    if summary.osm_way_ids.len() < COMPONENT_WAY_IDS {
                        let way = g.si_way.get(g.edge_shared_info[index] as usize);
                        if way != 0 && !summary.osm_way_ids.contains(&way) {
                            summary.osm_way_ids.push(way);
                        }
                    }
                }
                if selected(edge) {
                    meets_box[id as usize] = true;
                }
                if id == 0 {
                    continue;
                }
            }
            if !selected(edge) {
                continue;
            }
            let reachability = match (from_main[node], to_main[target]) {
                (true, false) => NetworkReachability::CannotLeave,
                (false, true) => NetworkReachability::CannotEnter,
                (false, false) => NetworkReachability::Isolated,
                // On a cycle through the main component: inside it.
                (true, true) => continue,
            };
            unreachable.push(NetworkUnreachableEdge {
                edge_id: g.edge_id(edge as usize),
                reachability,
                component_id: own,
            });
        }
    }
    // Edges in id order (node order visits them in package order already
    // when ids are implied; sort for packages that store ids).
    unreachable.sort_by_key(|edge| edge.edge_id);
    let mut summaries = summaries.into_iter();
    let main_component = summaries.next();
    let components = summaries
        .zip(meets_box.into_iter().skip(1))
        .filter_map(|(mut summary, meets)| {
            summary.edge_ids.sort_unstable();
            meets.then_some(summary)
        })
        .collect();
    NetworkConnectivity {
        profile,
        usable_edge_count,
        component_count: ranked.len(),
        main_component,
        components,
        unreachable,
    }
}

/// The first `metres` of `points` (all of them when shorter).
fn head_m(points: &[GeoPoint], metres: f64) -> Vec<GeoPoint> {
    let mut out = Vec::new();
    let mut left = metres;
    for pair in points.windows(2) {
        if out.is_empty() {
            out.push(pair[0]);
        }
        let step = wayfarer_package::haversine_m(pair[0], pair[1]);
        if step >= left {
            let t = if step > 0.0 { left / step } else { 0.0 };
            out.push(GeoPoint::new(
                pair[0].lat + (pair[1].lat - pair[0].lat) * t,
                pair[0].lng + (pair[1].lng - pair[0].lng) * t,
            ));
            return out;
        }
        left -= step;
        out.push(pair[1]);
    }
    if out.is_empty() {
        out.extend(points.first().copied());
    }
    out
}

/// The last `metres` of `points`.
fn tail_m(points: &[GeoPoint], metres: f64) -> Vec<GeoPoint> {
    let mut reversed = points.to_vec();
    reversed.reverse();
    let mut out = head_m(&reversed, metres);
    out.reverse();
    out
}

/// What restrictions read about edges: shapes, ways, nodes, and each
/// profile's use.
struct RestrictionReader<'a, 'g> {
    costing: &'a NetworkCosting<'g>,
    shape: Vec<GeoPoint>,
}

impl RestrictionReader<'_, '_> {
    fn view(&self) -> &SearchGraph<'_> {
        &self.costing.view
    }

    /// The edge's line in its direction of travel.
    fn line(&mut self, edge: u32) -> Vec<GeoPoint> {
        let g = self.costing.view;
        g.edge_shape(edge, &mut self.shape);
        if g.edge_flags(edge as usize) & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED != 0 {
            self.shape.reverse();
        }
        self.shape.clone()
    }

    fn ways(&self, edges: &[u32]) -> Vec<i64> {
        let g = self.view();
        let mut ways = Vec::new();
        for edge in edges {
            let way = g.si_way.get(g.edge_shared_info[*edge as usize] as usize);
            if way != 0 && !ways.contains(&way) {
                ways.push(way);
            }
        }
        ways
    }

    /// The trimmed line through a sequence of edges.
    fn sequence_line(&mut self, edges: &[u32]) -> Vec<GeoPoint> {
        let mut line = Vec::new();
        for (at, edge) in edges.iter().enumerate() {
            let full = self.line(*edge);
            let part = if at == 0 {
                tail_m(&full, RESTRICTION_ARM_M)
            } else if at + 1 == edges.len() {
                head_m(&full, RESTRICTION_ARM_M)
            } else {
                full
            };
            let skip = usize::from(!line.is_empty() && !part.is_empty());
            line.extend(part.into_iter().skip(skip));
        }
        line
    }
}

/// The restrictions (see [`RoutingEngine::network_restrictions`]).
fn restrictions(costing: &NetworkCosting<'_>, inside: Option<&[u32]>) -> Vec<NetworkRestriction> {
    let g = costing.view;
    let slots = costing.sources.len();
    let selected = |edge: u32| inside.is_none_or(|inside| inside.binary_search(&edge).is_ok());
    let applying = |mask: u16| {
        (0..slots)
            .filter(|slot| mask & costing.sources[*slot].bit != 0)
            .collect::<Vec<_>>()
    };
    let mut reader = RestrictionReader {
        costing,
        shape: Vec::new(),
    };
    let mut out = Vec::new();

    // Turns, grouped by the edge they leave (rows are sorted by it).
    let rows = g.simple_from.len();
    let mut start = 0;
    while start < rows {
        let from = g.simple_from[start];
        let end = start + g.simple_from[start..].partition_point(|edge| *edge == from);
        let via = g.edge_target(from as usize);
        // Profiles left no way on at the junction by these rows.
        let trapped = (0..slots)
            .filter(|slot| {
                let bit = costing.sources[*slot].bit;
                if !costing.usable(*slot, from) {
                    return false;
                }
                let exits = (g.first_out[via as usize]..g.first_out[via as usize + 1])
                    .filter(|next| costing.usable(*slot, *next))
                    .collect::<Vec<_>>();
                !exits.is_empty()
                    && exits.iter().all(|next| {
                        (start..end).any(|row| {
                            g.simple_to[row] == *next && g.simple_mask.get(row) & bit != 0
                        })
                    })
            })
            .collect::<Vec<_>>();
        for row in start..end {
            let to = g.simple_to[row];
            let slots_here = applying(g.simple_mask.get(row));
            if slots_here.is_empty() || !(selected(from) || selected(to)) {
                continue;
            }
            let mut issues = Vec::new();
            let mut moot = 0;
            for slot in &slots_here {
                if !costing.usable(*slot, from) || !costing.usable(*slot, to) {
                    moot += 1;
                    issues.push(NetworkIssue {
                        code: NetworkIssueCode::UnusableEdge,
                        profile: Some(costing.sources[*slot].profile),
                    });
                }
            }
            for slot in &trapped {
                if slots_here.contains(slot) {
                    issues.push(NetworkIssue {
                        code: NetworkIssueCode::NoExit,
                        profile: Some(costing.sources[*slot].profile),
                    });
                }
            }
            let inconsistent = moot == slots_here.len()
                || issues
                    .iter()
                    .any(|issue| issue.code == NetworkIssueCode::NoExit);
            out.push(NetworkRestriction {
                kind: NetworkRestrictionKind::Turn,
                edge_ids: vec![g.edge_id(from as usize), g.edge_id(to as usize)],
                osm_way_ids: reader.ways(&[from, to]),
                via_osm_node_id: g.osm_node_id(via),
                profiles: slots_here
                    .iter()
                    .map(|slot| costing.sources[*slot].profile)
                    .collect(),
                conditions: Vec::new(),
                issues,
                inconsistent,
                geometry: reader.sequence_line(&[from, to]),
            });
        }
        start = end;
    }

    // Via-way restrictions.
    for row in 0..g.complex_to.len() {
        let slots_here = applying(g.complex_mask.get(row));
        let prefix = &g.complex_prefix_pool
            [g.complex_prefix_start[row] as usize..g.complex_prefix_start[row + 1] as usize];
        let mut sequence = prefix.to_vec();
        sequence.push(g.complex_to[row]);
        if slots_here.is_empty() || !sequence.iter().any(|edge| selected(*edge)) {
            continue;
        }
        let mut issues = Vec::new();
        for slot in &slots_here {
            if sequence.iter().any(|edge| !costing.usable(*slot, *edge)) {
                issues.push(NetworkIssue {
                    code: NetworkIssueCode::UnusableEdge,
                    profile: Some(costing.sources[*slot].profile),
                });
            }
        }
        out.push(NetworkRestriction {
            kind: NetworkRestrictionKind::ViaWay,
            edge_ids: sequence
                .iter()
                .map(|edge| g.edge_id(*edge as usize))
                .collect(),
            osm_way_ids: reader.ways(&sequence),
            via_osm_node_id: None,
            profiles: slots_here
                .iter()
                .map(|slot| costing.sources[*slot].profile)
                .collect(),
            conditions: Vec::new(),
            inconsistent: issues.len() == slots_here.len(),
            issues,
            geometry: reader.sequence_line(&sequence),
        });
    }

    // Conditional tags, once per stretch.
    let mut by_shared = g
        .conditional_edges
        .iter()
        .map(|edge| (g.edge_shared_info[*edge as usize], *edge))
        .collect::<Vec<_>>();
    by_shared.sort_unstable();
    let mut at = 0;
    while at < by_shared.len() {
        let shared = by_shared[at].0;
        let end = at + by_shared[at..].partition_point(|(of, _)| *of == shared);
        let edges = by_shared[at..end]
            .iter()
            .map(|(_, edge)| *edge)
            .collect::<Vec<_>>();
        at = end;
        if !edges.iter().any(|edge| selected(*edge)) {
            continue;
        }
        let conditions = g.conditional_restrictions(shared);
        let mut issues = Vec::new();
        let mut bound = Vec::new();
        for condition in &conditions {
            let parsed = wayfarer_costing::parse_conditional_restrictions(condition);
            if parsed.is_empty() {
                issues.push(NetworkIssue {
                    code: NetworkIssueCode::Unparsed,
                    profile: None,
                });
            }
            for clause in &parsed {
                if !wayfarer_costing::condition_can_hold(clause.condition()) {
                    issues.push(NetworkIssue {
                        code: NetworkIssueCode::NeverActive,
                        profile: None,
                    });
                }
                let binds_any =
                    wayfarer_package::format::KNOWN_PROFILES
                        .into_iter()
                        .any(|profile| {
                            wayfarer_costing::conditional_key_binds_profile(clause.key(), profile)
                        });
                if !binds_any {
                    issues.push(NetworkIssue {
                        code: NetworkIssueCode::BindsNoProfile,
                        profile: None,
                    });
                }
                for slot in 0..slots {
                    let profile = costing.sources[slot].profile;
                    if wayfarer_costing::conditional_key_binds_profile(clause.key(), profile)
                        && !bound.contains(&slot)
                    {
                        bound.push(slot);
                    }
                }
            }
        }
        bound.sort_unstable();
        let mut moot = 0;
        for slot in &bound {
            if !edges.iter().any(|edge| costing.usable(*slot, *edge)) {
                moot += 1;
                issues.push(NetworkIssue {
                    code: NetworkIssueCode::UnusableEdge,
                    profile: Some(costing.sources[*slot].profile),
                });
            }
        }
        issues.dedup();
        let inconsistent = (!bound.is_empty() && moot == bound.len())
            || issues.iter().any(|issue| {
                matches!(
                    issue.code,
                    NetworkIssueCode::Unparsed | NetworkIssueCode::NeverActive
                )
            });
        // The stretch along its stored shape: the edge that runs with it,
        // else the first.
        let along = edges
            .iter()
            .copied()
            .find(|edge| {
                g.edge_flags(*edge as usize) & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED
                    == 0
            })
            .unwrap_or(edges[0]);
        out.push(NetworkRestriction {
            kind: NetworkRestrictionKind::Conditional,
            edge_ids: edges.iter().map(|edge| g.edge_id(*edge as usize)).collect(),
            osm_way_ids: reader.ways(&edges[..1]),
            via_osm_node_id: None,
            profiles: bound
                .iter()
                .map(|slot| costing.sources[*slot].profile)
                .collect(),
            conditions,
            issues,
            inconsistent,
            geometry: reader.line(along),
        });
    }
    out
}

impl RoutingEngine {
    fn network_context(
        &self,
        request: &NetworkExportRequest,
    ) -> Result<(&RoutingPackage, Vec<MobilityProfile>, RequestView<'_>), RouteError> {
        request.validate()?;
        let package = self.package();
        let request_view = package
            .file()
            .request_view()
            .ok_or(RouteError::GraphNotReady)?;
        let profiles = resolve_profiles(package, request)?;
        Ok((package, profiles, request_view))
    }

    /// Each of the request's profiles' connectivity over the whole package:
    /// its strongly connected components (junction to junction over the
    /// edges it may use, turn restrictions aside), the largest one's size,
    /// every other component with an edge and the edges outside the largest
    /// one with how they relate to it. With a box, only the components and
    /// edges meeting it are listed. Takes about 10 bytes per node and a bit
    /// per edge while a profile is worked out, then what it lists.
    pub fn network_connectivity(
        &self,
        request: &NetworkExportRequest,
    ) -> Result<Vec<NetworkConnectivity>, RouteError> {
        let (package, profiles, request_view) = self.network_context(request)?;
        let costing = NetworkCosting::new(package, &profiles, &request.costing);
        let inside = edges_in_bbox(&request_view, request);
        let mut out = Vec::with_capacity(profiles.len());
        for slot in 0..profiles.len() {
            request.cancellation.check()?;
            out.push(connectivity(&costing, slot, inside.as_deref()));
        }
        Ok(out)
    }

    /// The package's turn restrictions, via-way restrictions and
    /// conditional tags that apply to the request's profiles (conditional
    /// tags whatever they bind), each with the issues found: a restriction
    /// naming an edge a profile can't use, a junction it leaves without a
    /// way on, a conditional tag that can't be read or never holds. With a
    /// box, those with an edge in it.
    pub fn network_restrictions(
        &self,
        request: &NetworkExportRequest,
    ) -> Result<Vec<NetworkRestriction>, RouteError> {
        let (package, profiles, request_view) = self.network_context(request)?;
        let costing = NetworkCosting::new(package, &profiles, &request.costing);
        let inside = edges_in_bbox(&request_view, request);
        Ok(restrictions(&costing, inside.as_deref()))
    }
}
