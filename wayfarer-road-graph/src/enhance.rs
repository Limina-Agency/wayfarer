//! [`enhance_road_graph`]: components, junctions, opposing edges, hierarchy
//! promotion and the enhancement report.

use super::*;

const ENHANCEMENT_NEAR_DUPLICATE_RADIUS_FIXED: i32 = 25;
const ENHANCEMENT_UNSNAPPED_ENDPOINT_RADIUS_FIXED: i32 = 100;
const ENHANCEMENT_SMALL_COMPONENT_NODE_LIMIT: usize = 10;
pub(crate) const ENHANCEMENT_WARNING_EXAMPLE_LIMIT: usize = 32;
pub(crate) const ENHANCEMENT_VERY_SHORT_EDGE_M: f32 = 1.0;

/// Number of [`RoadType`] variants, so per-node tallies can be fixed arrays.
pub(crate) const ROAD_TYPE_COUNT: usize = 8;

/// Slot for `road_type` in a per-node tally.
///
/// An explicit match rather than `as usize`, so reordering the enum cannot
/// silently move counts between road types.
pub(crate) fn road_type_index(road_type: RoadType) -> usize {
    match road_type {
        RoadType::Motorway => 0,
        RoadType::Primary => 1,
        RoadType::Secondary => 2,
        RoadType::Tertiary => 3,
        RoadType::Residential => 4,
        RoadType::Track => 5,
        RoadType::Path => 6,
        RoadType::Other => 7,
    }
}

/// Road types ordered by their label.
///
/// These tallies used to be a `BTreeMap<String, usize>` per node, which emitted
/// alphabetically by label. Flattening in the same order keeps node metadata
/// byte-identical; `road_type_labels_are_sorted` pins it.
pub(crate) const ROAD_TYPES_BY_LABEL: [RoadType; ROAD_TYPE_COUNT] = [
    RoadType::Motorway,
    RoadType::Other,
    RoadType::Path,
    RoadType::Primary,
    RoadType::Residential,
    RoadType::Secondary,
    RoadType::Tertiary,
    RoadType::Track,
];

/// Flatten a per-node tally into the named counts a node carries.
///
/// Sized exactly: a collected `filter_map` starts at four slots, and with two
/// lists per node that spare capacity was ~170 MB of a region's graph.
fn named_counts_from_tally(tally: &[u32; ROAD_TYPE_COUNT]) -> Vec<RoadGraphNamedCount> {
    let mut counts = Vec::with_capacity(tally.iter().filter(|count| **count > 0).count());
    counts.extend(ROAD_TYPES_BY_LABEL.into_iter().filter_map(|road_type| {
        let count = tally[road_type_index(road_type)];
        (count > 0).then(|| RoadGraphNamedCount {
            name: road_type_label(road_type).to_string(),
            count: count as usize,
        })
    }));
    counts
}

/// Undirected neighbours in compressed sparse row form.
///
/// Replaces a `Vec<BTreeSet<usize>>` with one node per entry: for a region-sized
/// graph that was a million separately allocated B-tree nodes, read only to walk
/// components and to ask each node its degree. Two flat arrays do both, with the
/// dedup the set provided done once by sorting.
struct UndirectedAdjacency {
    offsets: Vec<u32>,
    neighbours: Vec<u32>,
}

impl UndirectedAdjacency {
    /// The neighbours over the `included` edges of `network`.
    fn new(network: &RoadNetwork, included: &[bool]) -> Self {
        let node_count = network.node_count();
        let (sources, targets) = (network.sources(), network.targets());
        // A segment's two directions follow each other and join the same
        // pair of nodes: one of them is enough.
        let pairs = || {
            (0..included.len()).filter_map(|edge| {
                let (source, target) = (sources[edge], targets[edge]);
                let repeats = edge > 0
                    && included[edge - 1]
                    && (sources[edge - 1], targets[edge - 1]) == (target, source);
                (included[edge] && !repeats).then_some((source as usize, target as usize))
            })
        };
        let mut offsets = vec![0u32; node_count + 1];
        for (source, target) in pairs() {
            offsets[source + 1] += 1;
            offsets[target + 1] += 1;
        }
        for index in 0..node_count {
            offsets[index + 1] += offsets[index];
        }
        let mut neighbours = vec![0u32; offsets[node_count] as usize];
        let mut cursor = offsets.clone();
        for (source, target) in pairs() {
            neighbours[cursor[source] as usize] = target as u32;
            cursor[source] += 1;
            neighbours[cursor[target] as usize] = source as u32;
            cursor[target] += 1;
        }
        drop(cursor);

        // Sort and dedup each node's run, compacting forward so `offsets` ends
        // up describing distinct neighbours — the set semantics the previous
        // `BTreeSet` gave, without a per-node allocation.
        let mut write = 0usize;
        let mut start = 0usize;
        for index in 0..node_count {
            let end = offsets[index + 1] as usize;
            neighbours[start..end].sort_unstable();
            for read in start..end {
                let value = neighbours[read];
                if write == offsets[index] as usize || neighbours[write - 1] != value {
                    neighbours[write] = value;
                    write += 1;
                }
            }
            offsets[index + 1] = write as u32;
            start = end;
        }
        neighbours.truncate(write);
        neighbours.shrink_to_fit();
        Self {
            offsets,
            neighbours,
        }
    }

    fn neighbours(&self, node: usize) -> &[u32] {
        let start = self.offsets[node] as usize;
        let end = self.offsets[node + 1] as usize;
        &self.neighbours[start..end]
    }

    fn degree(&self, node: usize) -> usize {
        (self.offsets[node + 1] - self.offsets[node]) as usize
    }
}

/// What enhancement's passes over the edges read of an attribute class, in a
/// few bytes. A class is some 600 bytes behind a pointer, and each directed
/// edge's was looked up several times.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClassFacts {
    pub(crate) road_type: RoadType,
    pub(crate) directional_access: DirectionalAccess,
    /// The class's own tier, or its road type's.
    pub(crate) hierarchy_tier: RoadHierarchyTier,
    pub(crate) inferred_speed_kph: u16,
    pub(crate) osm_forward_mode_mask: ModeMask,
    pub(crate) osm_reverse_mode_mask: ModeMask,
    /// What [`edge_mobility_mode_mask`] derives for an edge in each direction.
    pub(crate) forward_mobility_mode_mask: ModeMask,
    pub(crate) backward_mobility_mode_mask: ModeMask,
    pub(crate) is_link: bool,
    pub(crate) is_roundabout: bool,
    pub(crate) is_service_like: bool,
    pub(crate) missing_rich_facts: MissingRichFacts,
}

impl ClassFacts {
    fn of(info: &SharedEdgeInfo) -> Self {
        Self {
            road_type: info.road_type,
            directional_access: info.directional_access,
            hierarchy_tier: info
                .hierarchy_tier
                .unwrap_or_else(|| base_hierarchy_tier(info.road_type)),
            inferred_speed_kph: infer_speed_kph(info),
            osm_forward_mode_mask: info.osm_forward_mode_mask,
            osm_reverse_mode_mask: info.osm_reverse_mode_mask,
            forward_mobility_mode_mask: edge_mobility_mode_mask(
                info.osm_forward_mode_mask,
                info,
                TraversalDirection::Forward,
            ),
            backward_mobility_mode_mask: edge_mobility_mode_mask(
                info.osm_reverse_mode_mask,
                info,
                TraversalDirection::Backward,
            ),
            is_link: info.is_link,
            is_roundabout: info.is_roundabout,
            is_service_like: info.is_service_like,
            missing_rich_facts: MissingRichFacts::of(info),
        }
    }
}

/// Each edge's shared info and [`ClassFacts`].
pub(crate) struct EdgeFacts<'a> {
    network: &'a RoadNetwork,
    infos: &'a [SharedEdge],
    info_index: &'a SharedInfoIndex,
    classes: Vec<ClassFacts>,
}

impl<'a> EdgeFacts<'a> {
    fn new(
        network: &'a RoadNetwork,
        infos: &'a SharedEdgeInfos,
        info_index: &'a SharedInfoIndex,
    ) -> Self {
        let classes = infos.classes();
        Self {
            network,
            infos: infos.edges(),
            info_index,
            classes: (0..classes.len() as u32)
                .into_par_iter()
                .with_min_len(1024)
                .map(|class| ClassFacts::of(classes.get(class)))
                .collect(),
        }
    }

    /// The position of `edge`'s shared info, if the graph has it.
    #[inline]
    pub(crate) fn info(&self, edge: usize) -> Option<usize> {
        self.info_index.get(self.network.edge_shared_info_id(edge))
    }

    #[inline]
    pub(crate) fn of_info(&self, info: usize) -> &ClassFacts {
        &self.classes[self.infos[info].class as usize]
    }

    pub(crate) fn class_of_info(&self, info: usize) -> u32 {
        self.infos[info].class
    }

    pub(crate) fn osm_way_id(&self, info: usize) -> i64 {
        self.infos[info].osm_way_id
    }

    #[inline]
    pub(crate) fn get(&self, edge: usize) -> Option<&ClassFacts> {
        self.info(edge).map(|info| self.of_info(info))
    }
}

/// What [`enhance_road_graph_with`] derives beyond what routing packages
/// need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnhanceOptions {
    /// Each node's incoming and outgoing edge counts by road type
    /// ([`RoadGraph::node_road_type_counts`]): two small vectors of named
    /// counts per node (~0.2 GiB on a region), which no package stores.
    pub node_road_type_counts: bool,
}

impl Default for EnhanceOptions {
    fn default() -> Self {
        Self {
            node_road_type_counts: true,
        }
    }
}

pub fn enhance_road_graph(graph: &mut RoadGraph) -> RoadGraphEnhancementReport {
    enhance_road_graph_with(graph, EnhanceOptions::default())
}

/// [`enhance_road_graph`] with `options`; the rest of the graph and the report
/// do not depend on them.
pub fn enhance_road_graph_with(
    graph: &mut RoadGraph,
    options: EnhanceOptions,
) -> RoadGraphEnhancementReport {
    let node_count = graph.node_count();
    let mut report = RoadGraphEnhancementReport::default();
    if node_count == 0 {
        return report;
    }

    let info_index_by_id = SharedInfoIndex::new(&graph.shared_edge_infos);
    let edge_count = graph.graph.edge_count();
    let facts = EdgeFacts::new(&graph.graph, &graph.shared_edge_infos, &info_index_by_id);

    // The per-node tallies are fixed arrays indexed by road type rather than a
    // `BTreeMap<String, _>` per node.
    let mut incoming_counts = vec![0u32; node_count];
    let mut outgoing_counts = vec![0u32; node_count];
    let mut incident_roundabout = vec![false; node_count];
    let mut incoming_roundabout_counts = vec![0u32; node_count];
    let mut outgoing_roundabout_counts = vec![0u32; node_count];
    // Only allocated when they are kept (64 bytes a node).
    let tally_len = if options.node_road_type_counts {
        node_count
    } else {
        0
    };
    let mut incoming_road_type_counts = vec![[0u32; ROAD_TYPE_COUNT]; tally_len];
    let mut outgoing_road_type_counts = vec![[0u32; ROAD_TYPE_COUNT]; tally_len];
    let mut highest_road_type = vec![None::<RoadType>; node_count];

    // SAR-only edges (no legal access) stay out of every node tally, the
    // adjacency and the components, so the legal network's junctions,
    // minor approaches, tiers and components are what they were without
    // them. Their own nodes (none of whose edges is legal) get no component.
    let mut sar_only_node = vec![false; node_count];
    let mut legal_edge = Vec::with_capacity(edge_count);
    for edge in 0..edge_count {
        let source = graph.graph.source(edge).index();
        let target = graph.graph.target(edge).index();
        let legal = graph.graph.edge_direction_osm_mode_mask(edge) != 0;
        legal_edge.push(legal);
        if !legal {
            sar_only_node[source] = true;
            sar_only_node[target] = true;
            continue;
        }
        outgoing_counts[source] += 1;
        incoming_counts[target] += 1;
        if let Some(info) = facts.get(edge) {
            if options.node_road_type_counts {
                let slot = road_type_index(info.road_type);
                outgoing_road_type_counts[source][slot] += 1;
                incoming_road_type_counts[target][slot] += 1;
            }
            if info.is_roundabout {
                incident_roundabout[source] = true;
                incident_roundabout[target] = true;
                outgoing_roundabout_counts[source] += 1;
                incoming_roundabout_counts[target] += 1;
            }
            update_highest_road_type(&mut highest_road_type[source], info.road_type);
            update_highest_road_type(&mut highest_road_type[target], info.road_type);
        }
    }

    let adjacency = UndirectedAdjacency::new(&graph.graph, &legal_edge);
    drop(legal_edge);
    for (node, sar_only) in sar_only_node.iter_mut().enumerate() {
        *sar_only &= incoming_counts[node] == 0 && outgoing_counts[node] == 0;
    }
    let (component_codes, component_sizes, component_first_nodes) =
        weak_component_codes(&adjacency, &sar_only_node);
    report.component_count = component_sizes.len();
    report.largest_component_node_count = component_sizes.iter().copied().max().unwrap_or(0);
    report.small_component_count = component_sizes
        .iter()
        .filter(|&&size| size < ENHANCEMENT_SMALL_COMPONENT_NODE_LIMIT)
        .count();
    report.component_size_histogram = component_size_histogram(&component_sizes);
    // Among the largest, the last.
    let largest_component_id = component_sizes
        .iter()
        .enumerate()
        .max_by_key(|(_, size)| **size)
        .map(|(component_id, _)| component_id as u32);

    for (component_id, &size) in component_sizes.iter().enumerate() {
        if report.warning_examples.len() == ENHANCEMENT_WARNING_EXAMPLE_LIMIT {
            break;
        }
        if size < ENHANCEMENT_SMALL_COMPONENT_NODE_LIMIT && component_sizes.len() > 1 {
            // The traversal records each component's lowest node index, which is
            // exactly what scanning `component_ids` for the first match used to
            // find — but without re-scanning every node per small component.
            let node = graph
                .graph
                .node(NodeIndex::new(component_first_nodes[component_id]));
            push_quality_example(
                &mut report.warning_examples,
                RoadGraphQualityExample {
                    kind: RoadGraphQualityExampleKind::SmallComponent,
                    message: format!("weak component {} has {} nodes", component_id, size),
                    lat_fixed: Some(to_fixed(node.lat)),
                    lng_fixed: Some(to_fixed(node.lng)),
                    node_id: Some(node.id),
                    component_id: Some(component_id as u32),
                    ..Default::default()
                },
            );
        }
    }

    let mut junction_kinds = Vec::with_capacity(node_count);
    for index in 0..node_count {
        let isolated = incoming_counts[index] == 0 && outgoing_counts[index] == 0;
        let undirected_degree = adjacency.degree(index);
        junction_kinds.push(if isolated && sar_only_node[index] {
            RoadJunctionKind::Unknown
        } else if isolated {
            report.isolated_node_count += 1;
            RoadJunctionKind::Unknown
        } else if incident_roundabout[index] {
            report.roundabout_node_count += 1;
            RoadJunctionKind::Roundabout
        } else if undirected_degree <= 1 {
            report.dead_end_node_count += 1;
            RoadJunctionKind::DeadEnd
        } else if undirected_degree == 2 {
            report.through_node_count += 1;
            RoadJunctionKind::Through
        } else if undirected_degree <= 4 {
            report.intersection_node_count += 1;
            RoadJunctionKind::Intersection
        } else {
            report.complex_junction_node_count += 1;
            RoadJunctionKind::Complex
        });
    }

    // Per-edge derivations read only the graph, so they run in parallel, a
    // piece of the edges at a time, each writing its own part of the columns.
    let mut derived = DerivedEdges::new(edge_count);
    let tallies = derived
        .pieces()
        .map(|(first_edge, piece)| {
            let mut tally = EdgeTally::default();
            for (at, edge) in (first_edge..first_edge + piece.len()).enumerate() {
                let network = &graph.graph;
                let Some(info_at) = facts.info(edge) else {
                    tally.missing_tiers += 1;
                    continue;
                };
                let info = facts.of_info(info_at);
                let target = network.target(edge).index();
                let source_degree = adjacency.degree(network.source(edge).index());
                let target_degree = adjacency.degree(target);
                let tier =
                    promoted_hierarchy_tier(info.hierarchy_tier, source_degree, target_degree);
                let minor_approach = end_is_minor_approach(
                    info,
                    target_degree,
                    incident_roundabout[target],
                    highest_road_type[target],
                );
                let (start_heading, end_heading) = edge_headings_deg(
                    graph.shared_edge_infos.at(info_at).geometry,
                    network.edge_traversal_direction(edge),
                )
                .unwrap_or((None, None));
                piece.start_heading[at] = heading_code(start_heading);
                piece.end_heading[at] = heading_code(end_heading);
                piece.inferred_speed[at] = info.inferred_speed_kph;
                piece.tier[at] = Some(tier);
                piece.minor_approach[at] = minor_approach;
                tally.tiers[tier as usize] += 1;
                tally.minor_approaches += usize::from(minor_approach);
                tally.with_heading += usize::from(start_heading.is_some() && end_heading.is_some());
            }
            tally
        })
        .reduce(EdgeTally::default, EdgeTally::plus);
    drop(adjacency);
    let tier_edge_counts = tallies.tiers;
    report.minor_approach_edge_count = tallies.minor_approaches;
    report.edges_with_heading_count = tallies.with_heading;
    report.hierarchy_prepared_edge_count = tier_edge_counts.iter().sum();
    report.edges_with_inferred_speed_count = report.hierarchy_prepared_edge_count;
    report.missing_hierarchy_tier_edge_count = tallies.missing_tiers;

    // By shared-info position (an id's last position, as `info_index_by_id`
    // answers), so the infos of one id all read the tier its last edge set.
    let mut shared_hierarchy_updates =
        vec![None::<RoadHierarchyTier>; graph.shared_edge_infos.len()];
    for (edge, &tier) in derived.tier.iter().enumerate() {
        if let Some(info) = facts.info(edge) {
            shared_hierarchy_updates[info] = tier;
        }
    }
    drop(facts);

    graph.graph.set_edge_enhancements(derived);
    graph.graph.set_node_enhancements(&NodeEnhancements {
        component_codes: &component_codes,
        incoming: &incoming_counts,
        outgoing: &outgoing_counts,
        junction_kinds: &junction_kinds,
        highest_road_types: &highest_road_type,
        roundabout_entries: &incoming_roundabout_counts,
        roundabout_exits: &outgoing_roundabout_counts,
    });
    drop(component_codes);
    drop(junction_kinds);
    drop(highest_road_type);
    drop(incoming_roundabout_counts);
    drop(outgoing_roundabout_counts);

    graph.node_road_type_counts = if options.node_road_type_counts {
        incoming_road_type_counts
            .iter()
            .zip(&outgoing_road_type_counts)
            .map(|(incoming, outgoing)| NodeRoadTypeCounts {
                incoming: named_counts_from_tally(incoming),
                outgoing: named_counts_from_tally(outgoing),
            })
            .collect()
    } else {
        Vec::new()
    };
    drop(incoming_road_type_counts);
    drop(outgoing_road_type_counts);

    // What `increment_named_count` per edge built: the tiers seen, by name.
    for tier in [
        RoadHierarchyTier::Local,
        RoadHierarchyTier::Collector,
        RoadHierarchyTier::Arterial,
        RoadHierarchyTier::Highway,
    ] {
        let count = tier_edge_counts[tier as usize];
        if count > 0 {
            report
                .hierarchy_tier_distribution
                .push(RoadGraphNamedCount {
                    name: hierarchy_tier_label(tier).to_string(),
                    count,
                });
        }
    }
    report
        .hierarchy_tier_distribution
        .sort_by(|a, b| a.name.cmp(&b.name));

    // The update depends only on an info's class and tier, so it runs once per
    // distinct pair. The pairs are numbered by first use, then the finished
    // attributes go to a new table sized for them, interned in that order, so
    // it comes out compact (numbered by first use) and the old table is not
    // grown past a doubling before it is dropped. A class's last pair takes
    // its old attributes rather than a copy, so the sets are not held twice.
    // Pairs by class and tier (none, or one of four).
    let mut pair_slots = vec![[u32::MAX; 5]; graph.shared_edge_infos.class_count()];
    let mut pairs = Vec::<(u32, Option<RoadHierarchyTier>)>::new();
    let mut classes_of = Vec::with_capacity(graph.shared_edge_infos.len());
    for info in graph.shared_edge_infos.edges() {
        let tier_update = info_index_by_id
            .get(info.shared_edge_info_id)
            .and_then(|info_index| shared_hierarchy_updates[info_index]);
        let slot =
            &mut pair_slots[info.class as usize][tier_update.map_or(0, |tier| tier as usize + 1)];
        if *slot == u32::MAX {
            *slot = pairs.len() as u32;
            pairs.push((info.class, tier_update));
        }
        classes_of.push(*slot);
    }
    drop(pair_slots);
    drop(shared_hierarchy_updates);
    let mut pairs_left = vec![0u32; graph.shared_edge_infos.class_count()];
    for &(class, _) in &pairs {
        pairs_left[class as usize] += 1;
    }
    let mut old = graph
        .shared_edge_infos
        .take_classes()
        .into_boxes()
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    let mut finished = SharedInfoClasses::with_capacity(pairs.len());
    let class_of_slot = pairs
        .into_iter()
        .map(|(class, tier_update)| {
            let class = class as usize;
            pairs_left[class] -= 1;
            let mut attrs = if pairs_left[class] == 0 {
                old[class].take().expect("a class's last pair")
            } else {
                old[class].clone().expect("a class not yet taken")
            };
            finish_shared_info_attrs(&mut attrs, tier_update);
            finished.intern_boxed(attrs)
        })
        .collect::<Vec<u32>>();
    drop(old);
    drop(pairs_left);
    for class in &mut classes_of {
        *class = class_of_slot[*class as usize];
    }
    graph
        .shared_edge_infos
        .replace_classes(finished, classes_of);

    let opposing = opposing_edge_indices(graph);
    graph.graph.set_opposing_edges(&opposing);

    // The two cluster scans only read the graph, so they run concurrently and
    // are applied in their former order.
    let (near_duplicates, unsnapped_endpoints) = rayon::join(
        || {
            cluster_warnings(
                graph,
                ENHANCEMENT_NEAR_DUPLICATE_RADIUS_FIXED,
                ClusterWarningKind::NearDuplicateNodes,
            )
        },
        || {
            cluster_warnings(
                graph,
                ENHANCEMENT_UNSNAPPED_ENDPOINT_RADIUS_FIXED,
                ClusterWarningKind::UnsnappedEndpoints,
            )
        },
    );
    near_duplicates.apply(&mut report);
    unsnapped_endpoints.apply(&mut report);
    let facts = EdgeFacts::new(&graph.graph, &graph.shared_edge_infos, &info_index_by_id);
    let out_edges = graph.graph.adjacency(Direction::Outgoing);
    add_topology_integrity_warnings(
        graph,
        &mut report,
        &facts,
        &out_edges,
        TopologyFacts {
            opposing: &opposing,
            incoming_counts: &incoming_counts,
            outgoing_counts: &outgoing_counts,
            largest_component_id,
        },
    );
    drop(opposing);
    add_edge_quality_warnings(graph, &mut report, &facts);
    add_rich_road_fact_coverage_warnings(graph, &mut report, &facts);
    add_dead_end_quality_warnings(graph, &mut report, &facts);
    // Shared infos of ways closed to every mode (kept for SAR) aside.
    report.one_way_asymmetry_count = (0..graph.shared_edge_infos.len())
        .filter(|&info| {
            let info = facts.of_info(info);
            info.directional_access != DirectionalAccess::Both
                && info.osm_forward_mode_mask | info.osm_reverse_mode_mask != 0
        })
        .count();
    report.shortcut_candidate_report = detect_shortcut_candidates(graph, &facts, &out_edges);

    report
}

/// Edges a task of the edge derivations takes.
const EDGE_PIECE_LEN: usize = 1 << 16;

/// What enhancement derives for each edge, a column per value
/// ([`RoadNetwork::set_edge_enhancements`]).
pub(crate) struct DerivedEdges {
    /// [`heading_code`]s.
    pub(crate) start_heading: Vec<u16>,
    pub(crate) end_heading: Vec<u16>,
    /// 0 for none: a speed is 3 or more.
    pub(crate) inferred_speed: Vec<u16>,
    pub(crate) tier: Vec<Option<RoadHierarchyTier>>,
    pub(crate) minor_approach: Vec<bool>,
}

/// A run of edges' part of [`DerivedEdges`].
struct DerivedPiece<'a> {
    start_heading: &'a mut [u16],
    end_heading: &'a mut [u16],
    inferred_speed: &'a mut [u16],
    tier: &'a mut [Option<RoadHierarchyTier>],
    minor_approach: &'a mut [bool],
}

impl DerivedPiece<'_> {
    fn len(&self) -> usize {
        self.tier.len()
    }
}

impl DerivedEdges {
    /// For `len` edges, with nothing derived.
    fn new(len: usize) -> Self {
        Self {
            start_heading: vec![0; len],
            end_heading: vec![0; len],
            inferred_speed: vec![0; len],
            tier: vec![None; len],
            minor_approach: vec![false; len],
        }
    }

    /// The columns in runs of [`EDGE_PIECE_LEN`] edges, each with its first
    /// edge.
    fn pieces(&mut self) -> impl ParallelIterator<Item = (usize, DerivedPiece<'_>)> {
        (
            self.start_heading.par_chunks_mut(EDGE_PIECE_LEN),
            self.end_heading.par_chunks_mut(EDGE_PIECE_LEN),
            self.inferred_speed.par_chunks_mut(EDGE_PIECE_LEN),
            self.tier.par_chunks_mut(EDGE_PIECE_LEN),
            self.minor_approach.par_chunks_mut(EDGE_PIECE_LEN),
        )
            .into_par_iter()
            .enumerate()
            .map(
                |(piece, (start_heading, end_heading, inferred_speed, tier, minor_approach))| {
                    (
                        piece * EDGE_PIECE_LEN,
                        DerivedPiece {
                            start_heading,
                            end_heading,
                            inferred_speed,
                            tier,
                            minor_approach,
                        },
                    )
                },
            )
    }
}

/// A heading as a column holds it: 0 for none, else the heading plus one.
fn heading_code(heading_deg: Option<u16>) -> u16 {
    heading_deg.map_or(0, |heading_deg| heading_deg + 1)
}

/// Counts over the derived edges.
#[derive(Default)]
struct EdgeTally {
    minor_approaches: usize,
    with_heading: usize,
    /// Edges per tier.
    tiers: [usize; 4],
    missing_tiers: usize,
}

impl EdgeTally {
    fn plus(self, other: Self) -> Self {
        Self {
            minor_approaches: self.minor_approaches + other.minor_approaches,
            with_heading: self.with_heading + other.with_heading,
            tiers: std::array::from_fn(|tier| self.tiers[tier] + other.tiers[tier]),
            missing_tiers: self.missing_tiers + other.missing_tiers,
        }
    }
}

/// Each directed edge's opposing edge, in edge order, as its index in the
/// graph's edges (`u32::MAX` for none): the edge over the same shared info and
/// segment in the other direction. A repeated key resolves to its last edge,
/// as a map collected in edge order does.
pub fn opposing_edge_indices(graph: &RoadGraph) -> Vec<u32> {
    opposing_edge_indices_of(&graph.graph)
}

/// Edges of one shared info [`opposing_edge_indices_of`] looks through one by
/// one: a segment has two.
const OPPOSING_CHAIN_LIMIT: u32 = 32;

/// [`opposing_edge_indices`] of a graph's network alone.
///
/// The edges are found through chains of the edges of each shared info, last
/// edge first (4 bytes a shared info and an edge). Ids too sparse for that, or
/// an id of many edges, go by the edges sorted by key instead.
pub fn opposing_edge_indices_of(edges: &RoadNetwork) -> Vec<u32> {
    let edge_count = edges.edge_count();
    let id_span = (0..edge_count)
        .map(|edge| edges.edge_shared_info_id(edge))
        .max()
        .map_or(0, |last| last.saturating_add(1));
    if id_span > 4 * edge_count as u64 + 1024 {
        return opposing_edge_indices_by_key(edges);
    }
    let mut last_edge = vec![u32::MAX; id_span as usize];
    let mut chain_len = vec![0u8; id_span as usize];
    let mut previous = Vec::with_capacity(edge_count);
    for edge in 0..edge_count {
        let id = edges.edge_shared_info_id(edge) as usize;
        if u32::from(chain_len[id]) == OPPOSING_CHAIN_LIMIT {
            return opposing_edge_indices_by_key(edges);
        }
        chain_len[id] += 1;
        previous.push(std::mem::replace(&mut last_edge[id], edge as u32));
    }
    drop(chain_len);
    (0..edge_count)
        .into_par_iter()
        .with_min_len(OPPOSING_MIN_LEN)
        .map(|edge| {
            let direction = edges.edge_traversal_direction(edge);
            let segment = edges.edge_segment_index(edge);
            let mut at = last_edge[edges.edge_shared_info_id(edge) as usize];
            while at != u32::MAX {
                let other = at as usize;
                if edges.edge_traversal_direction(other) != direction
                    && edges.edge_segment_index(other) == segment
                {
                    break;
                }
                at = previous[other];
            }
            at
        })
        .collect()
}

/// Edges a task of [`opposing_edge_indices_of`] takes at least.
const OPPOSING_MIN_LEN: usize = 1 << 14;

/// [`opposing_edge_indices_of`] whatever the shared info ids are, through the
/// edge indices sorted by key.
fn opposing_edge_indices_by_key(edges: &RoadNetwork) -> Vec<u32> {
    let key = |edge: usize, direction: TraversalDirection| {
        (
            edges.edge_shared_info_id(edge),
            edges.edge_segment_index(edge),
            direction,
        )
    };
    let edge_key = |index: u32| {
        let edge = index as usize;
        key(edge, edges.edge_traversal_direction(edge))
    };
    let mut by_key = (0..u32::try_from(edges.edge_count()).expect("fewer than 2^32 edges"))
        .collect::<Vec<u32>>();
    // Ties stay in edge order, so a key's last position is its last edge.
    by_key.par_sort_unstable_by_key(|&index| (edge_key(index), index));
    (0..edges.edge_count())
        .into_par_iter()
        .map(|edge| {
            let wanted = key(
                edge,
                opposite_traversal_direction(edges.edge_traversal_direction(edge)),
            );
            let end = by_key.partition_point(|&index| edge_key(index) <= wanted);
            match by_key[..end].last() {
                Some(&last) if edge_key(last) == wanted => last,
                _ => u32::MAX,
            }
        })
        .collect()
}

pub(crate) fn opposite_traversal_direction(direction: TraversalDirection) -> TraversalDirection {
    match direction {
        TraversalDirection::Forward => TraversalDirection::Backward,
        TraversalDirection::Backward => TraversalDirection::Forward,
    }
}

/// Each node's weak component of `adjacency` (its id plus one, 0 for none),
/// the components' sizes, and the lowest node index in each. The `skip` nodes
/// (SAR-only: no legal edge, so no neighbour here) get no component.
///
/// The traversal visits start nodes in ascending order, so `start` is already
/// the lowest-indexed node of the component it opens — the same node a scan of
/// the component ids for the first match would return, obtained for free.
fn weak_component_codes(
    adjacency: &UndirectedAdjacency,
    skip: &[bool],
) -> (Vec<u32>, Vec<usize>, Vec<usize>) {
    let node_count = skip.len();
    let mut codes = vec![0u32; node_count];
    let mut component_sizes = Vec::new();
    let mut component_first_nodes = Vec::new();
    let mut pending = Vec::new();
    for start in 0..node_count {
        if codes[start] != 0 || skip[start] {
            continue;
        }
        let code = component_sizes.len() as u32 + 1;
        let mut size = 0usize;
        pending.push(start);
        codes[start] = code;
        while let Some(node) = pending.pop() {
            size += 1;
            for &next in adjacency.neighbours(node) {
                let next = next as usize;
                if codes[next] == 0 {
                    codes[next] = code;
                    pending.push(next);
                }
            }
        }
        component_sizes.push(size);
        component_first_nodes.push(start);
    }
    (codes, component_sizes, component_first_nodes)
}

/// An info's hierarchy tier (`tier_update`, else its own, else its road
/// type's), speeds and lane connectivity, as enhancement leaves them.
fn finish_shared_info_attrs(info: &mut SharedEdgeInfo, tier_update: Option<RoadHierarchyTier>) {
    info.hierarchy_tier = tier_update
        .or(info.hierarchy_tier)
        .or_else(|| Some(base_hierarchy_tier(info.road_type)));
    if info.speed_source.is_none() {
        info.speed_source = Some(speed_source_for_values(info.maxspeed_kph));
    }
    if info.free_flow_speed_kph.is_none() {
        let speed = infer_speed_kph(info);
        info.free_flow_speed_kph = Some(speed as f32);
        info.constrained_speed_kph = Some(constrained_speed_kph(speed));
    } else if info.constrained_speed_kph.is_none() {
        info.constrained_speed_kph = info
            .free_flow_speed_kph
            .map(|speed| (speed * 0.85).max(3.0));
    }
    info.lane_connectivity_available = info.lane_connectivity_available
        || info.turn_lanes.is_some()
        || info.turn_lanes_forward.is_some()
        || info.turn_lanes_backward.is_some();
}

/// Whether an edge of `info` yields where it ends, at a node of
/// `target_degree` neighbours: it enters a roundabout, or a road of a higher
/// class meets it there. A link merging onto a motorway or trunk does not
/// yield (it has its acceleration lane).
fn end_is_minor_approach(
    info: &ClassFacts,
    target_degree: usize,
    target_roundabout: bool,
    target_highest: Option<RoadType>,
) -> bool {
    if target_degree < 3 || info.is_roundabout {
        return false;
    }
    target_roundabout
        || target_highest.is_some_and(|highest| {
            road_type_rank(highest) > road_type_rank(info.road_type)
                && !(info.is_link && highest == RoadType::Motorway)
        })
}

fn update_highest_road_type(slot: &mut Option<RoadType>, road_type: RoadType) {
    if slot
        .map(|current| road_type_rank(road_type) > road_type_rank(current))
        .unwrap_or(true)
    {
        *slot = Some(road_type);
    }
}

fn road_type_rank(road_type: RoadType) -> u8 {
    match road_type {
        RoadType::Path => 1,
        RoadType::Track => 2,
        RoadType::Other => 3,
        RoadType::Residential => 4,
        RoadType::Tertiary => 5,
        RoadType::Secondary => 6,
        RoadType::Primary => 7,
        RoadType::Motorway => 8,
    }
}

pub(crate) fn road_type_label(road_type: RoadType) -> &'static str {
    match road_type {
        RoadType::Motorway => "motorway",
        RoadType::Primary => "primary",
        RoadType::Secondary => "secondary",
        RoadType::Tertiary => "tertiary",
        RoadType::Residential => "residential",
        RoadType::Track => "track",
        RoadType::Path => "path",
        RoadType::Other => "other",
    }
}

pub(crate) fn component_size_histogram(
    component_sizes: &[usize],
) -> Vec<RoadGraphComponentSizeBucket> {
    let ranges = [
        ("1", 1usize, Some(1usize)),
        ("2-4", 2, Some(4)),
        ("5-9", 5, Some(9)),
        ("10-49", 10, Some(49)),
        ("50-199", 50, Some(199)),
        ("200-999", 200, Some(999)),
        ("1000+", 1000, None),
    ];
    ranges
        .into_iter()
        .filter_map(|(label, min_node_count, max_node_count)| {
            let component_count = component_sizes
                .iter()
                .filter(|&&size| {
                    size >= min_node_count
                        && max_node_count
                            .map(|max_node_count| size <= max_node_count)
                            .unwrap_or(true)
                })
                .count();
            (component_count > 0).then_some(RoadGraphComponentSizeBucket {
                label: label.to_string(),
                min_node_count,
                max_node_count,
                component_count,
            })
        })
        .collect()
}

#[cfg(test)]
mod enhance_tests {
    use super::*;

    #[test]
    fn opposing_edges_by_chain_are_those_by_key() {
        let mut graph = RoadGraph::new("opposing");
        let nodes = [(); 3].map(|()| graph.add_node(RoadNode::default()));
        // (shared info, segment, backward): pairs, a lone edge, repeated keys
        // and one info over several segments.
        let edges = [
            (1, 0, false),
            (1, 0, true),
            (2, 0, false),
            (3, 0, true),
            (3, 1, true),
            (3, 1, false),
            (3, 0, false),
            (1, 0, true),
            (3, 0, false),
        ];
        for (id, segment_index, backward) in edges {
            graph.add_edge(
                nodes[0],
                nodes[1],
                RoadEdge {
                    shared_edge_info_id: id,
                    segment_index,
                    traversal_direction: if backward {
                        TraversalDirection::Backward
                    } else {
                        TraversalDirection::Forward
                    },
                    ..Default::default()
                },
            );
        }
        let none = u32::MAX;
        let expected = [7, 0, none, 8, 5, 4, 3, 0, 3];
        assert_eq!(opposing_edge_indices(&graph), expected);
        assert_eq!(opposing_edge_indices_by_key(&graph.graph), expected);
        // Sparse ids, and many edges of one info, take the sorted way.
        graph
            .graph
            .update_edge(EdgeIndex::new(2), |edge| edge.shared_edge_info_id = 1 << 40);
        assert_eq!(opposing_edge_indices(&graph), expected);
        for _ in 0..2 * OPPOSING_CHAIN_LIMIT {
            let edge = graph.graph.edge(EdgeIndex::new(1));
            graph.add_edge(nodes[1], nodes[2], edge);
        }
        assert_eq!(
            opposing_edge_indices(&graph)[0],
            8 + 2 * OPPOSING_CHAIN_LIMIT
        );
    }
}
