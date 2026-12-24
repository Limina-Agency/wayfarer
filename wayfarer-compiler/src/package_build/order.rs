//! Tile-ready ids: the package's order of nodes, edges and shared infos,
//! and the road graph ids that follow from it.
//!
//! A compile renumbers its road graph ([`renumber_in_package_order`], or
//! [`renumber_by_rank`] on top of that order when the package numbers nodes by
//! CCH rank) before it writes the package, so every id the package stores is a position in
//! the package's order: node `i` has id `i`, edge `i` id
//! [`PACKAGE_EDGE_ID_BASE`]` + i`, shared info `i` id `i + 1`, and
//! components are numbered by their first node. The order itself follows
//! from what the graph holds (each node's position on a fixed world lattice,
//! each edge's way, direction and ends), not from the order the compiler
//! made things in. So a compile split into tiles along ranges of the node
//! order can number each tile's nodes, edges and shared infos from the
//! counts of the tiles before it and get the ids, and the bytes, a single
//! compile would: the groundwork for compiling continents as tiles.

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use wayfarer_package::TraversalDirection;
use wayfarer_package::format::{
    RoutingPackageError, edge_id_span_limit, fixed_xyz, to_e7, unit_xyz,
};
use wayfarer_package::sort::par_sort_unstable;
use wayfarer_road_graph::{
    EdgeColumn, NodeColumn, ResolvedEdgeRestriction, RoadGraph, SharedInfoIndex,
};

/// The package's first edge id: edge `i` (in package order) has id
/// `PACKAGE_EDGE_ID_BASE + i`.
pub(crate) const PACKAGE_EDGE_ID_BASE: u64 = 1;

/// The Hilbert curve, four levels of the grid at a time: for a way the curve
/// lies in a cell (0–3) and the next four bits of x and of y (`x << 4 | y`),
/// the eight bits of the index they give, and above them the way it lies in
/// the cell they lead to.
///
/// A way is whether the cell's x and y are swapped (bit 0) and whether both
/// run backwards (bit 1).
const HILBERT_STEPS: [[u16; 256]; 4] = {
    let mut steps = [[0u16; 256]; 4];
    let mut start = 0;
    while start < 4 {
        let mut cell = 0;
        while cell < 256 {
            let (mut way, mut index) = (start as u16, 0u16);
            let mut level = 4;
            while level > 0 {
                level -= 1;
                let (x, y) = ((cell >> (level + 4)) as u16 & 1, (cell >> level) as u16 & 1);
                let (x, y) = if way & 1 != 0 { (y, x) } else { (x, y) };
                let (x, y) = if way & 2 != 0 { (x ^ 1, y ^ 1) } else { (x, y) };
                index = index << 2 | (3 * x) ^ y;
                if y == 0 {
                    way ^= x << 1 | 1;
                }
            }
            steps[start][cell] = way << 8 | index;
            cell += 1;
        }
        start += 1;
    }
    steps
};

/// Hilbert index of (x, y) on a 2^32 grid.
fn hilbert_index(x: u32, y: u32) -> u64 {
    let (mut way, mut index) = (0, 0u64);
    for shift in (0..32).step_by(4).rev() {
        let cell = (x >> shift & 0xf) << 4 | y >> shift & 0xf;
        let step = HILBERT_STEPS[way][cell as usize];
        way = usize::from(step >> 8);
        index = index << 8 | u64::from(step & 0xff);
    }
    index
}

/// A node's place along the package's node order: the Hilbert index of its
/// E7 position on one fixed world lattice (longitude + 180° and latitude +
/// 90° in E7 steps, on a 2^32 grid). It depends on the position alone, not
/// on the package's extent or on other nodes, so any range of keys can be a
/// tile (an aligned Hilbert cell is one contiguous range) and a tile orders
/// its nodes as the whole compile would. Distinct E7 positions have distinct
/// keys, and nearby nodes stay near in memory.
pub(crate) fn world_node_key(lat: f64, lng: f64) -> u64 {
    let lattice =
        |e7: i32, offset: i64| (i64::from(e7) + offset).clamp(0, i64::from(u32::MAX)) as u32;
    hilbert_index(
        lattice(to_e7(lng), 1_800_000_000),
        lattice(to_e7(lat), 900_000_000),
    )
}

/// `value`'s bits, ordered as [`f64::total_cmp`] orders the values.
fn ordered_f64(value: f64) -> i64 {
    let bits = value.to_bits() as i64;
    bits ^ (((bits >> 63) as u64) >> 1) as i64
}

/// Where a node goes in the package's order: along the world Hilbert curve
/// ([`world_node_key`]), then nodes at one E7 position (possible only where a
/// position is not an E7 value) by exact position, then by OSM node id. Ties
/// left (synthesized nodes at one exact position) go by the build's order.
pub(crate) fn package_node_key(
    lat: f64,
    lng: f64,
    source_node_id: Option<i64>,
) -> (u64, i64, i64, Option<i64>) {
    (
        world_node_key(lat, lng),
        ordered_f64(lat),
        ordered_f64(lng),
        source_node_id,
    )
}

/// Where an edge goes among the edges of its source node: by its way, its
/// direction along the way, its target's place in the package, its segment
/// of the way and its length. It says what the edge is, not when the builder
/// made it. Ties left (one way running twice between two nodes in one
/// direction, with one length) go by the road graph's edge ids.
pub(crate) fn within_node_edge_key(
    osm_way_id: i64,
    direction: TraversalDirection,
    target: u32,
    segment_index: u32,
    distance_m: f32,
) -> (i64, bool, u32, u32, u32) {
    (
        osm_way_id,
        direction == TraversalDirection::Backward,
        target,
        segment_index,
        distance_m.to_bits(),
    )
}

/// Whether `graph`'s ids are those of a package order: node `i` has id `i`,
/// edge `i` id `PACKAGE_EDGE_ID_BASE + i` and shared info `i` id `i + 1`,
/// edges are grouped by source and every node has an edge. A graph
/// [`renumber_in_package_order`] has renumbered is; the package build
/// renumbers any other graph it writes in format 3. It reads every id once.
pub fn has_package_order_ids(graph: &RoadGraph) -> bool {
    let network = &graph.graph;
    let sources = network.sources();
    let mut used = vec![false; network.node_count()];
    for node in sources.iter().chain(network.targets()) {
        if let Some(slot) = used.get_mut(*node as usize) {
            *slot = true;
        }
    }
    sources.is_sorted()
        && !used.contains(&false)
        && (0..network.node_count()).all(|node| network.node_id(node) == node as i64)
        && (0..network.edge_count())
            .all(|edge| network.edge_id(edge) == PACKAGE_EDGE_ID_BASE + edge as u64)
        && graph
            .shared_edge_infos
            .edges()
            .iter()
            .enumerate()
            .all(|(index, info)| info.shared_edge_info_id == index as u64 + 1)
}

/// Gives `graph` the ids its package should have, and stores its nodes,
/// edges and shared infos in that order: node, edge and shared-info ids
/// become positions in the package's order (nodes and shared infos no edge
/// uses get the ids after those), components are numbered by their first
/// node in that order, and resolved restrictions and opposing edges are
/// renamed to match.
///
/// The package's order follows from the graph alone: nodes along a Hilbert
/// curve over a fixed world lattice of E7 positions (ties by exact position,
/// then OSM node id); a node's out-edges by their way id, direction along the
/// way, target, segment of the way and length (then the current id); shared
/// infos by their first edge. Node `i` gets id `i`, edge `i` id `i + 1`,
/// shared info `i` id `i + 1`. So a compile split into tiles along ranges of
/// the node order can number each tile from the counts of the tiles before
/// it and get the ids a single compile gets. Since every id is its index
/// (plus one), the id columns take no space, and the package build reads
/// the graph in place. Renumbering a second time changes nothing. A
/// restriction or opposing edge that names no edge of the graph is left
/// naming none (id 0, which no edge has).
pub fn renumber_in_package_order(graph: &mut RoadGraph) -> Result<(), RoutingPackageError> {
    let (nodes, _) = package_node_order(graph)?;
    let edges = package_edge_order(graph, &nodes)?;
    renumber(graph, nodes, edges.raw)
}

/// The nodes in the package's order, those edges use first (their count
/// comes with them).
fn package_node_order(graph: &RoadGraph) -> Result<(Vec<u32>, usize), RoutingPackageError> {
    let network = &graph.graph;
    let node_count = network.node_count();
    let edge_count = network.edge_count();
    if edge_count >= u32::MAX as usize || node_count >= u32::MAX as usize {
        return Err(RoutingPackageError::Unsupported(
            "the graph exceeds u32 indexing".into(),
        ));
    }
    let (sources, targets) = (network.sources(), network.targets());

    // Nodes: the endpoints of edges by key, then the others by key.
    let mut node_used = vec![false; node_count];
    for (source, target) in sources.iter().zip(targets) {
        node_used[*source as usize] = true;
        node_used[*target as usize] = true;
    }
    let by_key = |used: bool| {
        let mut nodes = (0..node_count)
            .into_par_iter()
            .filter(|raw| node_used[*raw] == used)
            .map(|raw| {
                let (lat, lng) = network.node_lat_lng(raw);
                (world_node_key(lat, lng), raw as u32)
            })
            .collect::<Vec<_>>();
        par_sort_unstable(&mut nodes);
        // Nodes of one position go by the rest of their key.
        for ties in nodes
            .chunk_by_mut(|left, right| left.0 == right.0)
            .filter(|ties| ties.len() > 1)
        {
            ties.sort_unstable_by_key(|&(_, raw)| {
                let (lat, lng) = network.node_lat_lng(raw as usize);
                let source_node_id = network.node_source_node_id(raw as usize);
                (package_node_key(lat, lng, source_node_id), raw)
            });
        }
        nodes
    };
    let used = by_key(true);
    let unused = by_key(false);
    let used_count = used.len();
    let nodes = used
        .into_iter()
        .chain(unused)
        .map(|(_, raw)| raw)
        .collect::<Vec<_>>();
    drop(node_used);
    Ok((nodes, used_count))
}

/// Nodes whose out-edges a task of [`package_edge_order`] sorts.
const EDGE_SORT_NODES: usize = 1 << 12;

/// A graph's edges in the package's order, by their current index.
struct EdgeOrder {
    /// Where each node's out-edges start in `raw`, by the node's place in the
    /// order; one more entry than nodes.
    first_out: Vec<u32>,
    raw: Vec<u32>,
    /// The place of each current node.
    node_position: Vec<u32>,
}

/// The edges in the package's order when its nodes are in the order `nodes`:
/// by source, then by [`within_node_edge_key`] with targets by their places
/// in it.
fn package_edge_order(graph: &RoadGraph, nodes: &[u32]) -> Result<EdgeOrder, RoutingPackageError> {
    let network = &graph.graph;
    let node_count = network.node_count();
    let edge_count = network.edge_count();
    let (sources, targets) = (network.sources(), network.targets());
    debug_assert_eq!(nodes.len(), node_count);
    // New id (= position) per current node.
    let mut node_position = vec![0u32; node_count];
    for (position, raw) in nodes.iter().enumerate() {
        node_position[*raw as usize] = position as u32;
    }

    // By source, counted into place in their current order, then each node's
    // few by `within_node_edge_key`.
    let shared_edges = graph.shared_edge_infos.edges();
    let shared_by_id = SharedInfoIndex::new(&graph.shared_edge_infos);
    let mut first_out = vec![0u32; node_count + 1];
    for source in sources {
        first_out[node_position[*source as usize] as usize + 1] += 1;
    }
    for node in 0..node_count {
        first_out[node + 1] += first_out[node];
    }
    let mut edge_raw = vec![0u32; edge_count];
    let mut next_out = first_out.clone();
    for (raw, source) in sources.iter().enumerate() {
        let slot = &mut next_out[node_position[*source as usize] as usize];
        edge_raw[*slot as usize] = raw as u32;
        *slot += 1;
    }
    drop(next_out);
    let within_node_key = |raw: u32| {
        let edge = raw as usize;
        let shared = shared_by_id
            .get(network.edge_shared_info_id(edge))
            .ok_or_else(missing_shared_info)?;
        Ok::<_, RoutingPackageError>((
            within_node_edge_key(
                shared_edges[shared].osm_way_id,
                network.edge_traversal_direction(edge),
                node_position[targets[edge] as usize],
                network.edge_segment_index(edge),
                network.edge_distance_m(edge),
            ),
            network.edge_id(edge),
            raw,
        ))
    };
    // Runs of nodes, each with its part of the edges.
    let mut runs = Vec::with_capacity(node_count.div_ceil(EDGE_SORT_NODES));
    let mut rest = edge_raw.as_mut_slice();
    for first in (0..node_count).step_by(EDGE_SORT_NODES) {
        let bounds = &first_out[first..=(first + EDGE_SORT_NODES).min(node_count)];
        let len = (bounds[bounds.len() - 1] - bounds[0]) as usize;
        let (run, tail) = std::mem::take(&mut rest).split_at_mut(len);
        runs.push((bounds, run));
        rest = tail;
    }
    runs.into_par_iter().try_for_each(|(bounds, run)| {
        let mut keys = Vec::new();
        for node in bounds.windows(2) {
            let place = |bound: u32| (bound - bounds[0]) as usize;
            let edges = &mut run[place(node[0])..place(node[1])];
            if edges.len() < 2 {
                continue;
            }
            keys.clear();
            for &raw in edges.iter() {
                keys.push(within_node_key(raw)?);
            }
            keys.sort_unstable();
            for (edge, (_, _, raw)) in edges.iter_mut().zip(&keys) {
                *edge = *raw;
            }
        }
        Ok::<_, RoutingPackageError>(())
    })?;
    Ok(EdgeOrder {
        first_out,
        raw: edge_raw,
        node_position,
    })
}

fn missing_shared_info() -> RoutingPackageError {
    RoutingPackageError::Unsupported("an edge's shared edge info is missing".into())
}

/// Renumbers `graph` with node `nodes[i]` as node `i` and edge `edge_raw[i]`
/// as edge `i` (each lists all once; the edges grouped by source, in the
/// nodes' order), and its shared infos and components in the order that
/// follows, as [`renumber_in_package_order`] does for its order.
fn renumber(
    graph: &mut RoadGraph,
    nodes: Vec<u32>,
    edge_raw: Vec<u32>,
) -> Result<(), RoutingPackageError> {
    let network = &graph.graph;
    let node_count = network.node_count();
    let edge_count = network.edge_count();
    let shared_by_id = SharedInfoIndex::new(&graph.shared_edge_infos);
    // Position per current edge id (a dense lookup, as the package build's).
    let old_base = (0..edge_count)
        .map(|raw| network.edge_id(raw))
        .min()
        .unwrap_or(0);
    let span = (0..edge_count)
        .map(|raw| network.edge_id(raw) - old_base)
        .max()
        .map_or(0, |span| span as usize + 1);
    if span > edge_id_span_limit(edge_count) {
        return Err(RoutingPackageError::Unsupported(format!(
            "edge ids span {span} values for {edge_count} edges"
        )));
    }
    let mut position_by_old_id = vec![u32::MAX; span];
    for (position, raw) in edge_raw.iter().enumerate() {
        let id = network.edge_id(*raw as usize);
        let slot = &mut position_by_old_id[(id - old_base) as usize];
        if *slot != u32::MAX {
            return Err(RoutingPackageError::Unsupported(format!(
                "edge id {id} is not unique"
            )));
        }
        *slot = position as u32;
    }
    let new_edge_id = |old: u64| {
        old.checked_sub(old_base)
            .and_then(|slot| position_by_old_id.get(slot as usize))
            .filter(|position| **position != u32::MAX)
            .map_or(0, |position| PACKAGE_EDGE_ID_BASE + u64::from(*position))
    };

    // Shared infos: by their first edge, then the unused ones in their
    // current order; and each edge's new shared-info id, in the new edge
    // order.
    let shared_count = graph.shared_edge_infos.len();
    let mut shared_ids = vec![0u32; shared_count];
    let mut shared_order = Vec::with_capacity(shared_count);
    let edge_shared_ids = edge_raw
        .iter()
        .map(|raw| {
            let index = shared_by_id
                .get(network.edge_shared_info_id(*raw as usize))
                .ok_or_else(missing_shared_info)?;
            let id = &mut shared_ids[index];
            if *id == 0 {
                shared_order.push(index as u32);
                *id = shared_order.len() as u32;
            }
            Ok(*id)
        })
        .collect::<Result<Vec<_>, RoutingPackageError>>()?;
    drop(shared_by_id);
    shared_order.extend((0..shared_count as u32).filter(|index| shared_ids[*index as usize] == 0));
    drop(shared_ids);

    // Components, by their first node. Most nodes are in the component of the
    // node before them.
    let mut components = FxHashMap::<u32, u32>::default();
    let mut last_component = None;
    for raw in &nodes {
        let component = network.node_component_id(*raw as usize);
        if component != last_component
            && let Some(component) = component
        {
            let next = components.len() as u32;
            components.entry(component).or_insert(next);
        }
        last_component = component;
    }

    // Into the new order, then the new ids: each its index (plus one). The
    // ids given anew below are not moved first.
    let network = &mut graph.graph;
    network.release_edge_columns(&[EdgeColumn::EdgeId, EdgeColumn::SharedEdgeInfoId]);
    network.release_node_columns(&[NodeColumn::Id]);
    network.permute_edges(&edge_raw);
    drop(edge_raw);
    network.permute_nodes(&nodes);
    if graph.node_road_type_counts.len() == node_count {
        let mut counts = std::mem::take(&mut graph.node_road_type_counts);
        graph.node_road_type_counts = nodes
            .iter()
            .map(|raw| std::mem::take(&mut counts[*raw as usize]))
            .collect();
    }
    drop(nodes);
    network.renumber_edges(
        |_, edge| PACKAGE_EDGE_ID_BASE + edge as u64,
        |_, edge| u64::from(edge_shared_ids[edge]),
        |network, edge| network.edge_opposing_edge_id(edge).map(new_edge_id),
    );
    drop(edge_shared_ids);
    network.renumber_nodes(
        |_, node| node as i64,
        |network, node| {
            network
                .node_component_id(node)
                .map(|component| components[&component])
        },
    );
    // The store moves into the new order too, so that the package build
    // (which reads the shared infos in id order) reads them in place.
    graph.shared_edge_infos.reorder(&shared_order, 1);
    for restriction in &mut graph.resolved_restrictions {
        match restriction {
            ResolvedEdgeRestriction::Simple {
                from_edge_id,
                to_edge_id,
                ..
            } => {
                *from_edge_id = new_edge_id(*from_edge_id);
                *to_edge_id = new_edge_id(*to_edge_id);
            }
            ResolvedEdgeRestriction::Complex {
                from_edge_id,
                to_edge_id,
                via_edge_ids,
                ..
            } => {
                *from_edge_id = new_edge_id(*from_edge_id);
                *to_edge_id = new_edge_id(*to_edge_id);
                for via in via_edge_ids {
                    *via = new_edge_id(*via);
                }
            }
        }
    }
    Ok(())
}

/// A graph's nodes and edges in the package's order, without moving the graph
/// into it: what the CCH order reads, and what [`renumber_by_rank`] composes
/// with it.
pub(crate) struct PackageOrder {
    /// The current node of each place; the first `used` have an edge.
    nodes: Vec<u32>,
    /// Where each node's out-edges start, by place, over the used nodes.
    pub(crate) first_out: Vec<u32>,
    edge_raw: Vec<u32>,
    /// Each edge's target's place, by the edge's.
    pub(crate) edge_target: Vec<u32>,
    /// The used nodes' positions as the package stores them, by place.
    pub(crate) node_xyz: Vec<i32>,
}

impl PackageOrder {
    /// The order [`renumber_in_package_order`] would give `graph`. A graph
    /// with ids of that order already ([`has_package_order_ids`]) keeps the
    /// order it is in.
    pub(crate) fn of(graph: &RoadGraph) -> Result<Self, RoutingPackageError> {
        let network = &graph.graph;
        let (nodes, used, first_out, edge_raw, edge_target);
        if has_package_order_ids(graph) {
            let node_count = network.node_count();
            let mut starts = vec![0u32; node_count + 1];
            for source in network.sources() {
                starts[*source as usize + 1] += 1;
            }
            for node in 0..node_count {
                starts[node + 1] += starts[node];
            }
            nodes = (0..node_count as u32).collect::<Vec<_>>();
            used = node_count;
            first_out = starts;
            edge_raw = (0..network.edge_count() as u32).collect::<Vec<_>>();
            edge_target = network.targets().to_vec();
        } else {
            let (order, used_count) = package_node_order(graph)?;
            let edges = package_edge_order(graph, &order)?;
            let mut starts = edges.first_out;
            starts.truncate(used_count + 1);
            let targets = network.targets();
            edge_target = edges
                .raw
                .par_iter()
                .map(|raw| edges.node_position[targets[*raw as usize] as usize])
                .collect();
            nodes = order;
            used = used_count;
            first_out = starts;
            edge_raw = edges.raw;
        }
        let mut node_xyz = vec![0i32; used * 3];
        node_xyz
            .par_chunks_mut(3)
            .with_min_len(1 << 10)
            .zip(&nodes)
            .for_each(|(xyz, raw)| {
                let (lat, lng) = network.node_lat_lng(*raw as usize);
                xyz.copy_from_slice(&fixed_xyz(unit_xyz(lat, lng)));
            });
        Ok(Self {
            nodes,
            first_out,
            edge_raw,
            edge_target,
            node_xyz,
        })
    }
}

/// Renumbers `graph` by CCH rank: the node at place `order[i]` of the
/// package's order `package` becomes node `i` (`order` is rank → place, over
/// the nodes edges use), the nodes no edge uses stay after them, a node's
/// out-edges keep the order they have in the package's, and shared infos and
/// components follow as in the package order. Format 3 numbers nodes this way
/// (`docs/design/format-3.md`, section 8.3). Returns the used nodes'
/// positions ([`PackageOrder::node_xyz`]) in the new order.
///
/// The graph moves once, straight from the order it was built in: put into
/// the package's order first, its columns were gathered twice.
pub(crate) fn renumber_by_rank(
    graph: &mut RoadGraph,
    package: PackageOrder,
    order: &[u32],
) -> Result<Vec<i32>, RoutingPackageError> {
    let PackageOrder {
        nodes,
        first_out,
        edge_raw,
        edge_target,
        node_xyz,
    } = package;
    drop(edge_target);
    debug_assert_eq!(order.len() + 1, first_out.len());
    let xyz = order
        .iter()
        .flat_map(|place| {
            let at = *place as usize * 3;
            [node_xyz[at], node_xyz[at + 1], node_xyz[at + 2]]
        })
        .collect::<Vec<_>>();
    drop(node_xyz);
    let mut edges = Vec::with_capacity(edge_raw.len());
    for place in order {
        let at = *place as usize;
        edges.extend_from_slice(&edge_raw[first_out[at] as usize..first_out[at + 1] as usize]);
    }
    drop(edge_raw);
    drop(first_out);
    let ranked = order
        .iter()
        .map(|place| nodes[*place as usize])
        .chain(nodes[order.len()..].iter().copied())
        .collect::<Vec<_>>();
    drop(nodes);
    renumber(graph, ranked, edges)?;
    Ok(xyz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayfarer_package::{DirectionalAccess, RoadType};
    use wayfarer_road_graph::{RoadGraphBuilder, RoutableWay, enhance_road_graph};

    /// Streets meeting at shared nodes, one of them one-way, pushed in
    /// `order`.
    fn streets(order: &[usize]) -> RoadGraph {
        let ways = [
            (11, vec![(50.0, 19.9), (50.001, 19.9), (50.002, 19.9)]),
            (7, vec![(50.001, 19.899), (50.001, 19.9), (50.001, 19.901)]),
            (3, vec![(50.002, 19.9), (50.002, 19.901), (50.001, 19.901)]),
            (5, vec![(50.0, 19.9), (50.0, 19.901), (50.001, 19.901)]),
        ];
        let mut builder = RoadGraphBuilder::new("renumber");
        for index in order {
            let (osm_way_id, points) = ways[*index].clone();
            builder.push_way(RoutableWay {
                osm_way_id,
                points,
                road_type: RoadType::Residential,
                directional_access: if osm_way_id == 3 {
                    DirectionalAccess::Forward
                } else {
                    DirectionalAccess::Both
                },
                highway: Some("residential".into()),
                ..Default::default()
            });
        }
        let mut graph = builder.finish();
        enhance_road_graph(&mut graph);
        graph
    }

    /// Each edge as (source, target, way, direction, id, shared-info id),
    /// by package position, and each node's (position, id, component).
    fn ids(graph: &RoadGraph) -> (Vec<String>, Vec<String>) {
        let way_of = |id: u64| {
            graph
                .shared_edge_infos
                .iter()
                .find(|info| info.shared_edge_info_id == id)
                .unwrap()
                .osm_way_id
        };
        let mut edges = graph
            .graph
            .edge_references()
            .map(|edge| {
                let (source, target) = (
                    graph.graph.node(edge.source()),
                    graph.graph.node(edge.target()),
                );
                let edge = edge.weight();
                (
                    edge.edge_id,
                    format!(
                        "{:?} {:?} way {} {:?} shared {} opposing {:?}",
                        (source.lat, source.lng),
                        (target.lat, target.lng),
                        way_of(edge.shared_edge_info_id),
                        edge.traversal_direction,
                        edge.shared_edge_info_id,
                        edge.opposing_edge_id,
                    ),
                )
            })
            .collect::<Vec<_>>();
        edges.sort();
        let mut nodes = graph
            .graph
            .node_weights()
            .map(|node| {
                format!(
                    "{} {:?} {:?}",
                    node.id,
                    (node.lat, node.lng),
                    node.component_id
                )
            })
            .collect::<Vec<_>>();
        nodes.sort();
        (
            edges
                .into_iter()
                .map(|(id, edge)| format!("{id}: {edge}"))
                .collect(),
            nodes,
        )
    }

    #[test]
    fn renumbered_ids_follow_from_the_graph_not_the_push_order() {
        let mut first = streets(&[0, 1, 2, 3]);
        let mut second = streets(&[3, 1, 0, 2]);
        assert_ne!(
            ids(&first),
            ids(&second),
            "the builder numbers by push order"
        );
        renumber_in_package_order(&mut first).unwrap();
        renumber_in_package_order(&mut second).unwrap();
        assert_eq!(ids(&first), ids(&second));

        // Positions: edge ids 1..=n, shared-info ids 1..=m, node ids 0..n.
        let mut edge_ids = first
            .graph
            .edge_weights()
            .map(|edge| edge.edge_id)
            .collect::<Vec<_>>();
        edge_ids.sort_unstable();
        assert_eq!(
            edge_ids,
            (1..=first.edge_count() as u64).collect::<Vec<_>>()
        );
        let mut shared_ids = first
            .shared_edge_infos
            .iter()
            .map(|info| info.shared_edge_info_id)
            .collect::<Vec<_>>();
        shared_ids.sort_unstable();
        assert_eq!(
            shared_ids,
            (1..=first.shared_edge_infos.len() as u64).collect::<Vec<_>>()
        );
        let mut node_ids = first
            .graph
            .node_weights()
            .map(|node| node.id)
            .collect::<Vec<_>>();
        node_ids.sort_unstable();
        assert_eq!(node_ids, (0..first.node_count() as i64).collect::<Vec<_>>());

        // Stored in that order: every id is its index (plus one).
        for edge in 0..first.edge_count() {
            assert_eq!(first.graph.edge_id(edge), edge as u64 + 1);
        }
        for node in 0..first.node_count() {
            assert_eq!(first.graph.node_id(node), node as i64);
        }
        for (index, info) in first.shared_edge_infos.iter().enumerate() {
            assert_eq!(info.shared_edge_info_id, index as u64 + 1);
        }

        // A second pass changes nothing.
        let before = ids(&first);
        renumber_in_package_order(&mut first).unwrap();
        assert_eq!(ids(&first), before);
    }

    #[test]
    fn numbering_by_rank_skips_the_package_order() {
        let reversed = |package: &PackageOrder| {
            (0..package.first_out.len() as u32 - 1)
                .rev()
                .collect::<Vec<_>>()
        };
        let mut twice = streets(&[3, 1, 0, 2]);
        renumber_in_package_order(&mut twice).unwrap();
        let package = PackageOrder::of(&twice).unwrap();
        let rank = reversed(&package);
        let twice_xyz = renumber_by_rank(&mut twice, package, &rank).unwrap();

        let mut once = streets(&[0, 1, 2, 3]);
        let package = PackageOrder::of(&once).unwrap();
        let once_xyz = renumber_by_rank(&mut once, package, &rank).unwrap();

        assert_eq!(once_xyz, twice_xyz);
        assert_eq!(once.graph.sources(), twice.graph.sources());
        assert_eq!(once.graph.targets(), twice.graph.targets());
        assert_eq!(ids(&once), ids(&twice));
    }

    /// The Hilbert index one level at a time, as its definition goes.
    fn hilbert_index_by_level(mut x: u32, mut y: u32) -> u64 {
        let mut index = 0u64;
        let mut s = 1u32 << 31;
        while s > 0 {
            let rx = u32::from(x & s > 0);
            let ry = u32::from(y & s > 0);
            index += u64::from(s) * u64::from(s) * u64::from((3 * rx) ^ ry);
            if ry == 0 {
                if rx == 1 {
                    x = (s - 1).wrapping_sub(x);
                    y = (s - 1).wrapping_sub(y);
                }
                std::mem::swap(&mut x, &mut y);
            }
            s >>= 1;
        }
        index
    }

    #[test]
    fn four_levels_at_a_time_give_the_same_hilbert_index() {
        let mut state = 1u64;
        for _ in 0..20_000 {
            state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            let (x, y) = ((state >> 32) as u32, state as u32);
            assert_eq!(hilbert_index(x, y), hilbert_index_by_level(x, y));
        }
        for x in [0, 1, u32::MAX - 1, u32::MAX] {
            for y in [0, 1, u32::MAX - 1, u32::MAX] {
                assert_eq!(hilbert_index(x, y), hilbert_index_by_level(x, y));
            }
        }
    }

    #[test]
    fn world_keys_follow_the_hilbert_curve_on_one_lattice() {
        // Distinct E7 positions, distinct keys; the key ignores everything
        // but the position.
        let a = world_node_key(50.0, 19.9);
        assert_ne!(a, world_node_key(50.0000001, 19.9));
        assert_ne!(a, world_node_key(50.0, 19.9000001));
        assert_eq!(a, world_node_key(50.00000001, 19.9));
        // The lattice's corners.
        assert_eq!(world_node_key(-90.0, -180.0), 0);
        assert!(world_node_key(90.0, 180.0) > a);
        // A Hilbert curve's first quadrant (x and y below the half) comes
        // first: the south-west of the lattice before its north-east.
        assert!(world_node_key(-60.0, -170.0) < world_node_key(60.0, 170.0));
    }
}
