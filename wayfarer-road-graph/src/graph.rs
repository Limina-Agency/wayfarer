//! [`RoadGraph`]: the directed graph with its shared edge infos and source
//! facts, the metadata refreshes over them, and shared-info lookup.

use super::*;

#[derive(Debug, Clone, Default)]
pub struct RoadGraph {
    pub graph: RoadNetwork,
    pub graph_id: String,
    pub shared_edge_infos: SharedEdgeInfos,
    pub way_facts: Vec<RoadWayFacts>,
    pub route_memberships: Vec<RoadRouteMembership>,
    pub turn_restrictions: Vec<RoadTurnRestriction>,
    pub resolved_restrictions: Vec<ResolvedEdgeRestriction>,
    /// Each node's edge counts by road type, by node index, when enhancement
    /// derived them ([`EnhanceOptions::node_road_type_counts`]); empty
    /// otherwise.
    pub node_road_type_counts: Vec<NodeRoadTypeCounts>,
    /// ISO 3166-1 alpha-2 country of the build region, used at build time to
    /// resolve implicit `maxspeed` values. Not persisted in snapshots: it only
    /// influences the baked edge speeds, never the serialized format.
    pub country_code: Option<String>,
}

/// A node's incoming and outgoing edge counts by road type label.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeRoadTypeCounts {
    pub incoming: Vec<RoadGraphNamedCount>,
    pub outgoing: Vec<RoadGraphNamedCount>,
}

impl RoadGraph {
    pub fn new(graph_id: impl Into<String>) -> Self {
        Self {
            graph: RoadNetwork::new(),
            graph_id: graph_id.into(),
            shared_edge_infos: SharedEdgeInfos::new(),
            way_facts: Vec::new(),
            route_memberships: Vec::new(),
            turn_restrictions: Vec::new(),
            resolved_restrictions: Vec::new(),
            node_road_type_counts: Vec::new(),
            country_code: None,
        }
    }

    pub fn set_country_code(&mut self, country_code: Option<String>) {
        self.country_code = country_code;
    }

    pub fn add_node(&mut self, node: RoadNode) -> NodeIndex {
        self.graph.add_node(node)
    }

    pub fn add_edge(&mut self, a: NodeIndex, b: NodeIndex, edge: RoadEdge) {
        self.graph.add_edge(a, b, edge);
    }

    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    pub fn edge_count(&self) -> usize {
        self.graph.edge_count()
    }

    pub fn set_way_facts(&mut self, way_facts: Vec<RoadWayFacts>) {
        self.way_facts = dedupe_way_facts(way_facts);
    }

    pub fn set_route_memberships(&mut self, route_memberships: Vec<RoadRouteMembership>) {
        self.route_memberships = dedupe_route_memberships(route_memberships);
    }

    pub fn set_turn_restrictions(&mut self, turn_restrictions: Vec<RoadTurnRestriction>) {
        self.turn_restrictions = dedupe_turn_restrictions(turn_restrictions);
    }

    pub fn set_resolved_restrictions(
        &mut self,
        resolved_restrictions: Vec<ResolvedEdgeRestriction>,
    ) {
        self.resolved_restrictions = dedupe_resolved_restrictions(resolved_restrictions);
    }

    pub fn discard_source_enrichment_inputs(&mut self) {
        self.way_facts.clear();
        self.way_facts.shrink_to_fit();
        self.route_memberships.clear();
        self.route_memberships.shrink_to_fit();
        self.turn_restrictions.clear();
        self.turn_restrictions.shrink_to_fit();
    }

    pub fn shared_edge_info(&self, shared_edge_info_id: u64) -> Option<SharedInfoRef<'_>> {
        self.shared_edge_infos
            .iter()
            .find(|info| info.shared_edge_info_id == shared_edge_info_id)
    }

    pub fn refresh_shared_edge_metadata(&mut self) {
        let facts_by_way = self
            .way_facts
            .iter()
            .map(|facts| (facts.osm_way_id, facts.clone()))
            .collect::<HashMap<_, _>>();
        self.refresh_shared_edge_way_facts_with(|way_id| {
            Ok::<_, std::convert::Infallible>(facts_by_way.get(&way_id).cloned())
        })
        .expect("infallible way fact lookup");
        self.refresh_route_membership_metadata();
    }

    pub fn refresh_shared_edge_way_facts_with<F, E>(&mut self, mut load_fact: F) -> Result<(), E>
    where
        F: FnMut(i64) -> Result<Option<RoadWayFacts>, E>,
    {
        let country_code = self.country_code.clone();
        let mut merged = MergedWayFacts::default();
        merged.push(way_facts_run(
            self.shared_edge_infos.edges(),
            self.shared_edge_infos.classes(),
            0,
            country_code.as_deref(),
            &|way_id, _| Some(way_id as u64),
            &mut |way_id| load_fact(way_id as i64),
        )?);
        self.finish_way_facts(merged, country_code.as_deref(), load_fact)
    }

    /// [`Self::refresh_shared_edge_way_facts_with`] across threads, with the
    /// same result.
    pub fn refresh_shared_edge_way_facts_par_with<F, E>(&mut self, load_fact: F) -> Result<(), E>
    where
        F: Fn(i64) -> Result<Option<RoadWayFacts>, E> + Sync,
        E: Send,
    {
        self.refresh_shared_edge_way_facts_by_key(
            |way_id, _| Some(way_id as u64),
            |way_id| load_fact(way_id as i64),
        )
    }

    /// [`Self::refresh_shared_edge_way_facts_par_with`] for facts many ways
    /// share: `key_of` gives a way's key (`None` for a way without facts), and
    /// ways of one key have the facts `load_fact` gives for it (their way id
    /// aside, which is not read), so those are loaded and applied once.
    /// `key_of` also gets a place to remember where it found the last way, 0 at
    /// first: ways are asked for in the infos' order.
    ///
    /// The infos are split into runs that end at a way boundary; each run
    /// collects its attribute classes, and the runs' classes are merged in run
    /// order, so classes are numbered by first use whatever the thread count.
    /// Runs go a batch of one per thread at a time, merged before the next
    /// batch, so only one batch's run-local classes are held beside the merged
    /// ones.
    pub fn refresh_shared_edge_way_facts_by_key<K, F, E>(
        &mut self,
        key_of: K,
        load_fact: F,
    ) -> Result<(), E>
    where
        K: Fn(i64, &mut usize) -> Option<u64> + Sync,
        F: Fn(u64) -> Result<Option<RoadWayFacts>, E> + Sync,
        E: Send,
    {
        let country_code = self.country_code.clone();
        let edges = self.shared_edge_infos.edges();
        let classes = self.shared_edge_infos.classes();
        // Several runs a thread share the work out evenly, but a class that
        // several runs have is worked out in each: one thread takes one run.
        let run_len = match rayon::current_num_threads() {
            1 => edges.len(),
            threads => (edges.len() / (threads * 8)).max(4096),
        };
        let mut runs = Vec::new();
        let mut offset = 0usize;
        while offset < edges.len() {
            let mut end = (offset + run_len).min(edges.len());
            while end < edges.len() && edges[end].osm_way_id == edges[end - 1].osm_way_id {
                end += 1;
            }
            runs.push(offset..end);
            offset = end;
        }
        let mut merged = MergedWayFacts::default();
        for batch in runs.chunks(rayon::current_num_threads().max(1)) {
            let batch = batch
                .par_iter()
                .map(|range| {
                    way_facts_run(
                        &edges[range.clone()],
                        classes,
                        range.start,
                        country_code.as_deref(),
                        &key_of,
                        &mut |key| load_fact(key),
                    )
                })
                .collect::<Result<Vec<_>, E>>()?;
            for run in batch {
                merged.push(run);
            }
        }
        self.finish_way_facts(merged, country_code.as_deref(), |way_id| {
            key_of(way_id, &mut 0).map_or(Ok(None), &load_fact)
        })
    }

    /// Applies the lineage fallback to the infos whose own way had no facts,
    /// and installs the merged runs' classes.
    fn finish_way_facts<F, E>(
        &mut self,
        merged: MergedWayFacts,
        country_code: Option<&str>,
        mut load_fact: F,
    ) -> Result<(), E>
    where
        F: FnMut(i64) -> Result<Option<RoadWayFacts>, E>,
    {
        let MergedWayFacts {
            mut classes,
            mut classes_of,
            fallback,
        } = merged;
        if !fallback.is_empty() {
            let mut interner = TagInterner::new();
            let wanted = fallback
                .iter()
                .map(|&info_index| self.shared_edge_infos.at(info_index).shared_edge_info_id)
                .collect::<HashSet<_>>();
            let lineage = SharedInfoLineage::new(self, |shared_edge_info_id| {
                wanted.contains(&shared_edge_info_id)
            });
            for info_index in fallback {
                let shared_edge_info_id = self.shared_edge_infos.at(info_index).shared_edge_info_id;
                for &way_id in lineage.way_ids(shared_edge_info_id) {
                    if let Some(fact) = load_fact(way_id)? {
                        let mut attrs = classes.get(classes_of[info_index]).clone();
                        apply_way_facts(&mut attrs, &fact, country_code, &mut interner);
                        classes_of[info_index] = classes.intern(attrs);
                        break;
                    }
                }
            }
        }
        self.shared_edge_infos.replace_classes(classes, classes_of);
        self.shared_edge_infos.compact();
        self.refresh_edge_access_masks();
        Ok(())
    }

    pub fn refresh_route_membership_metadata(&mut self) {
        self.refresh_route_membership_metadata_with(&WayRelationAttributes::default());
    }

    /// Sets each shared info's relation-derived attributes: its route refs
    /// from the graph's road route memberships, and its bicycle networks and
    /// lane connectivity from `relations`, over its way and lineage ways.
    pub fn refresh_route_membership_metadata_with(&mut self, relations: &WayRelationAttributes) {
        // Only road routes name the corridor a way belongs to: bus, hiking or
        // cycle routes would earn their ways the same-corridor turn discount.
        let mut route_refs_by_way = FxHashMap::<i64, BTreeSet<String>>::default();
        for membership in self
            .route_memberships
            .iter()
            .filter(|membership| membership.route == "road")
        {
            let entry = route_refs_by_way.entry(membership.way_id).or_default();
            if let Some(value) = membership
                .ref_name
                .as_deref()
                .filter(|value| !value.is_empty())
            {
                entry.insert(value.to_string());
            } else if let Some(value) = membership
                .relation_name
                .as_deref()
                .filter(|value| !value.is_empty())
            {
                entry.insert(value.to_string());
            } else if !membership.route.is_empty() {
                entry.insert(membership.route.clone());
            }
        }

        // With one info per id, an info's lineage is its own, so the table of
        // every info's lineage (about 16 bytes a lineage way, sorted) is only
        // built for any other numbering.
        let lineage = (!SharedInfoIndex::new(&self.shared_edge_infos).is_dense())
            .then(|| SharedInfoLineage::new(self, |_| true));
        // The infos some edge uses, for the first info with other ways in its
        // lineage: few have any.
        let mut used = None;
        // An info of a class without such attributes whose ways are in no
        // relation has nothing to change: most are.
        let related_ways = relations
            .way_ids()
            .chain(route_refs_by_way.keys().copied())
            .collect::<FxHashSet<_>>();
        let classes = self.shared_edge_infos.classes();
        let unrelated_classes = (0..classes.len() as u32)
            .map(|class| {
                let attrs = classes.get(class);
                attrs.route_refs.is_empty()
                    && attrs.bicycle_network == 0
                    && attrs.lane_connectivity.is_empty()
            })
            .collect::<Vec<_>>();
        // A class gets each distinct set of relation attributes once.
        let mut changed = FxHashMap::<(u32, RelationDerived), u32>::default();
        for info_index in 0..self.shared_edge_infos.len() {
            let info = self.shared_edge_infos.at(info_index);
            let lineage_ids = match &lineage {
                Some(lineage) => lineage.way_ids(info.shared_edge_info_id),
                None if info.source_lineage_ids == [info.osm_way_id] => &[],
                None => {
                    let used = used.get_or_insert_with(|| {
                        let info_ids = SharedInfoIndex::new(&self.shared_edge_infos);
                        used_infos(self, &info_ids, |_| true)
                    });
                    if used[info_index] {
                        info.source_lineage_ids
                    } else {
                        &[]
                    }
                }
            };
            if unrelated_classes[info.class as usize]
                && !related_ways.contains(&info.osm_way_id)
                && !lineage_ids
                    .iter()
                    .any(|way_id| related_ways.contains(way_id))
            {
                continue;
            }
            let mut route_refs = BTreeSet::new();
            let mut bicycle_network = 0;
            let mut lane_connectivity = Vec::new();
            for way_id in std::iter::once(info.osm_way_id).chain(lineage_ids.iter().copied()) {
                if let Some(values) = route_refs_by_way.get(&way_id) {
                    route_refs.extend(values.iter().cloned());
                }
                bicycle_network |= relations.bicycle_network(way_id);
                lane_connectivity.extend(relations.lane_connectivity(way_id));
            }
            lane_connectivity.sort_by(|left, right| {
                (
                    left.to_way_id,
                    left.via_node_id,
                    &left.via_way_ids,
                    &left.connectivity,
                )
                    .cmp(&(
                        right.to_way_id,
                        right.via_node_id,
                        &right.via_way_ids,
                        &right.connectivity,
                    ))
            });
            lane_connectivity.dedup();
            if route_refs.iter().eq(info.attrs.route_refs.iter())
                && bicycle_network == info.attrs.bicycle_network
                && lane_connectivity == info.attrs.lane_connectivity
            {
                continue;
            }
            let derived = RelationDerived {
                route_refs: route_refs.into_iter().collect(),
                bicycle_network,
                lane_connectivity,
            };
            let key = (info.class, derived);
            let class = match changed.get(&key) {
                Some(class) => *class,
                None => {
                    let mut attrs = info.attrs.clone();
                    attrs.route_refs = key.1.route_refs.clone();
                    attrs.bicycle_network = key.1.bicycle_network;
                    attrs.lane_connectivity = key.1.lane_connectivity.clone();
                    let class = self.shared_edge_infos.intern(attrs);
                    changed.insert(key, class);
                    class
                }
            };
            self.shared_edge_infos.set_class(info_index, class);
        }
        self.shared_edge_infos.compact();
    }

    fn refresh_edge_access_masks(&mut self) {
        let info_index = SharedInfoIndex::new(&self.shared_edge_infos);
        // A class gives each edge of a direction the same masks.
        let classes = self.shared_edge_infos.classes();
        let class_masks = (0..classes.len() as u32)
            .map(|class| {
                let info = classes.get(class);
                let (forward, reverse) = (info.osm_forward_mode_mask, info.osm_reverse_mode_mask);
                (
                    forward,
                    reverse,
                    edge_mobility_mode_mask(forward, info, TraversalDirection::Forward),
                    edge_mobility_mode_mask(reverse, info, TraversalDirection::Backward),
                )
            })
            .collect::<Vec<_>>();
        let infos = self.shared_edge_infos.edges();
        for edge in 0..self.graph.edge_count() {
            if let Some(info) = info_index.get(self.graph.edge_shared_info_id(edge)) {
                let (forward_mask, reverse_mask, forward_mobility, reverse_mobility) =
                    class_masks[infos[info].class as usize];
                let mobility_mode_mask = match self.graph.edge_traversal_direction(edge) {
                    TraversalDirection::Forward => forward_mobility,
                    TraversalDirection::Backward => reverse_mobility,
                };
                self.graph.set_edge_mode_masks(
                    edge,
                    forward_mask,
                    reverse_mask,
                    mobility_mode_mask,
                );
            }
        }
    }
}

/// Every way id in the lineage of each shared info's directed edges, ascending
/// and distinct per info: what a map of per-info sets held, as one sorted
/// list of `(shared info id, way id)` pairs instead of a set per info.
/// A shared info's attributes that come from relations, as
/// [`RoadGraph::refresh_route_membership_metadata_with`] sets them.
#[derive(PartialEq, Eq, Hash)]
struct RelationDerived {
    route_refs: Vec<String>,
    bicycle_network: u8,
    lane_connectivity: Vec<LaneConnectivity>,
}

/// Way attributes from relations other than road routes, by way id.
#[derive(Debug, Clone, Default)]
pub struct WayRelationAttributes {
    /// [`BicycleNetwork`] bits by way id, sorted by way id, one entry a way.
    bicycle_networks: Vec<(i64, u8)>,
    /// `type=connectivity` relations, sorted by `from` way.
    lane_connectivity: Vec<RoadLaneConnectivity>,
}

impl WayRelationAttributes {
    /// From each way's bicycle network bits (a way may repeat; its bits are
    /// joined) and the lane connectivity relations.
    pub fn new(
        mut bicycle_networks: Vec<(i64, u8)>,
        mut lane_connectivity: Vec<RoadLaneConnectivity>,
    ) -> Self {
        bicycle_networks.sort_unstable();
        bicycle_networks.dedup_by(|next, kept| {
            if next.0 == kept.0 {
                kept.1 |= next.1;
                true
            } else {
                false
            }
        });
        lane_connectivity.sort_by(|left, right| {
            left.from_way_id
                .cmp(&right.from_way_id)
                .then(left.cmp(right))
        });
        lane_connectivity.dedup();
        Self {
            bicycle_networks,
            lane_connectivity,
        }
    }

    /// Every way with some attribute; one may repeat.
    fn way_ids(&self) -> impl Iterator<Item = i64> + '_ {
        let bicycle_networks = self.bicycle_networks.iter().map(|(way_id, _)| *way_id);
        bicycle_networks.chain(self.lane_connectivity.iter().map(|row| row.from_way_id))
    }

    pub fn bicycle_network(&self, way_id: i64) -> u8 {
        self.bicycle_networks
            .binary_search_by_key(&way_id, |(id, _)| *id)
            .map_or(0, |at| self.bicycle_networks[at].1)
    }

    /// The lane connectivity of the relations whose `from` way is `way_id`.
    pub fn lane_connectivity(&self, way_id: i64) -> impl Iterator<Item = LaneConnectivity> + '_ {
        let start = self
            .lane_connectivity
            .partition_point(|row| row.from_way_id < way_id);
        self.lane_connectivity[start..]
            .iter()
            .take_while(move |row| row.from_way_id == way_id)
            .map(|row| LaneConnectivity {
                to_way_id: row.to_way_id,
                via_node_id: row.via_node_id,
                via_way_ids: row.via_way_ids.clone(),
                connectivity: Arc::from(row.connectivity.as_str()),
            })
    }
}

struct SharedInfoLineage {
    info_ids: Vec<u64>,
    way_ids: Vec<i64>,
}

impl SharedInfoLineage {
    fn new(graph: &RoadGraph, include: impl Fn(u64) -> bool) -> Self {
        let info_index = SharedInfoIndex::new(&graph.shared_edge_infos);
        let used = used_infos(graph, &info_index, include);
        drop(info_index);
        let mut pairs = graph
            .shared_edge_infos
            .iter()
            .zip(used)
            .filter(|(_, used)| *used)
            .flat_map(|(info, _)| {
                info.source_lineage_ids
                    .iter()
                    .map(move |way_id| (info.shared_edge_info_id, *way_id))
            })
            .collect::<Vec<_>>();
        pairs.par_sort_unstable();
        pairs.dedup();
        let (info_ids, way_ids) = pairs.into_iter().unzip();
        Self { info_ids, way_ids }
    }

    fn way_ids(&self, shared_edge_info_id: u64) -> &[i64] {
        let start = self
            .info_ids
            .partition_point(|info_id| *info_id < shared_edge_info_id);
        let end = start
            + self.info_ids[start..].partition_point(|info_id| *info_id == shared_edge_info_id);
        &self.way_ids[start..end]
    }
}

/// Whether some directed edge uses each shared info, by position, among the
/// infos whose id `include` accepts. The lineage is the info's: an info counts
/// once some edge uses it.
fn used_infos(
    graph: &RoadGraph,
    info_index: &SharedInfoIndex,
    include: impl Fn(u64) -> bool,
) -> Vec<bool> {
    let mut used = vec![false; graph.shared_edge_infos.len()];
    for edge in 0..graph.graph.edge_count() {
        let shared_edge_info_id = graph.graph.edge_shared_info_id(edge);
        if let Some(index) = info_index.get(shared_edge_info_id)
            && include(shared_edge_info_id)
        {
            used[index] = true;
        }
    }
    used
}

#[cfg(feature = "snapshot")]
pub(crate) fn shared_edge_info<'a>(
    graph: &'a RoadGraph,
    info_index_by_id: &SharedInfoIndex,
    shared_edge_info_id: u64,
) -> Option<SharedInfoRef<'a>> {
    info_index_by_id
        .get(shared_edge_info_id)
        .and_then(|index| graph.shared_edge_infos.get(index))
}

/// Shared-info position by id.
///
/// The builder numbers shared infos 1, 2, 3… in order, so a lookup is usually
/// arithmetic; any other numbering falls back to a map with the same answers
/// (for a repeated id, its last position). Enhancement looks an info up several
/// times per directed edge, and hashing was a measurable share of it.
pub struct SharedInfoIndex {
    dense_len: Option<usize>,
    by_id: HashMap<u64, usize>,
}

impl SharedInfoIndex {
    pub fn new(infos: &SharedEdgeInfos) -> Self {
        let infos = infos.edges();
        let dense = infos
            .iter()
            .enumerate()
            .all(|(index, info)| info.shared_edge_info_id == index as u64 + 1);
        if dense {
            Self {
                dense_len: Some(infos.len()),
                by_id: HashMap::new(),
            }
        } else {
            Self {
                dense_len: None,
                by_id: infos
                    .iter()
                    .enumerate()
                    .map(|(index, info)| (info.shared_edge_info_id, index))
                    .collect(),
            }
        }
    }

    pub fn get(&self, shared_edge_info_id: u64) -> Option<usize> {
        match self.dense_len {
            Some(len) => (shared_edge_info_id >= 1 && shared_edge_info_id <= len as u64)
                .then(|| (shared_edge_info_id - 1) as usize),
            None => self.by_id.get(&shared_edge_info_id).copied(),
        }
    }

    /// Whether the infos are numbered 1, 2, 3… in order, so each id names
    /// exactly one info.
    pub fn is_dense(&self) -> bool {
        self.dense_len.is_some()
    }

    pub fn contains_key(&self, shared_edge_info_id: &u64) -> bool {
        self.get(*shared_edge_info_id).is_some()
    }
}

fn dedupe_way_facts(way_facts: Vec<RoadWayFacts>) -> Vec<RoadWayFacts> {
    let mut by_way = BTreeMap::new();
    for fact in way_facts {
        by_way.insert(fact.osm_way_id, fact);
    }
    by_way.into_values().collect()
}

fn dedupe_route_memberships(
    route_memberships: Vec<RoadRouteMembership>,
) -> Vec<RoadRouteMembership> {
    // First occurrence wins. The keys borrow from the memberships rather than
    // cloning five strings each into an ordered set.
    let mut seen = HashSet::with_capacity(route_memberships.len());
    let first_occurrence = route_memberships
        .iter()
        .map(|membership| {
            seen.insert((
                membership.relation_id,
                membership.way_id,
                &membership.route,
                &membership.network,
                &membership.ref_name,
                &membership.relation_name,
                &membership.member_role,
            ))
        })
        .collect::<Vec<_>>();
    drop(seen);
    // A fresh vector, so the input's spare capacity is not carried along.
    let mut deduped = Vec::with_capacity(first_occurrence.iter().filter(|first| **first).count());
    deduped.extend(
        route_memberships
            .into_iter()
            .zip(first_occurrence)
            .filter_map(|(membership, first)| first.then_some(membership)),
    );
    deduped
}

fn dedupe_turn_restrictions(
    turn_restrictions: Vec<RoadTurnRestriction>,
) -> Vec<RoadTurnRestriction> {
    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for restriction in turn_restrictions {
        let key = (
            restriction.relation_id,
            restriction.from_way_id,
            restriction.to_way_id,
            restriction.via_member_type,
            restriction.via_member_id,
            restriction.via_way_ids.clone(),
            restriction.restriction.clone(),
            restriction.modes.clone(),
            restriction.except_modes.clone(),
        );
        if seen.insert(key) {
            deduped.push(restriction);
        }
    }
    deduped
}

fn dedupe_resolved_restrictions(
    resolved_restrictions: Vec<ResolvedEdgeRestriction>,
) -> Vec<ResolvedEdgeRestriction> {
    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for restriction in resolved_restrictions {
        let key = serde_json::to_string(&restriction).unwrap_or_default();
        if seen.insert(key) {
            deduped.push(restriction);
        }
    }
    deduped
}

/// One run of infos with its way facts applied: the run's classes, each
/// info's class among them, and the infos whose own way has no facts (by
/// position in the graph).
struct WayFactsRun {
    classes: SharedInfoClasses,
    classes_of: Vec<u32>,
    without_own_facts: Vec<usize>,
}

/// Runs' classes merged in run order: each class is numbered by its first use.
#[derive(Default)]
struct MergedWayFacts {
    classes: SharedInfoClasses,
    classes_of: Vec<u32>,
    fallback: Vec<usize>,
}

impl MergedWayFacts {
    fn push(&mut self, run: WayFactsRun) {
        self.fallback.extend(run.without_own_facts);
        if self.classes.is_empty() {
            self.classes = run.classes;
            self.classes_of = run.classes_of;
            return;
        }
        let global = run
            .classes
            .into_boxes()
            .into_iter()
            .map(|attrs| self.classes.intern_boxed(attrs))
            .collect::<Vec<_>>();
        self.classes_of
            .extend(run.classes_of.iter().map(|local| global[*local as usize]));
    }
}

/// Applies each way's facts to its infos in `edges` (which start at info
/// `offset`), once per distinct class and key ([`RoadGraph::refresh_shared_edge_way_facts_by_key`]).
fn way_facts_run<E>(
    edges: &[SharedEdge],
    old: &SharedInfoClasses,
    offset: usize,
    country_code: Option<&str>,
    key_of: &dyn Fn(i64, &mut usize) -> Option<u64>,
    load_fact: &mut dyn FnMut(u64) -> Result<Option<RoadWayFacts>, E>,
) -> Result<WayFactsRun, E> {
    /// A class with a key's facts applied, or itself when the key has none.
    #[derive(Clone, Copy)]
    struct Applied {
        class: u32,
        has_facts: bool,
    }
    // Interned so the run's classes share one allocation per distinct string.
    let mut interner = TagInterner::new();
    let mut classes = SharedInfoClasses::default();
    let mut classes_of = Vec::with_capacity(edges.len());
    let mut without_own_facts = Vec::new();
    let mut near = 0;
    let mut applied = FxHashMap::<(Option<u64>, u32), Applied>::default();
    // The last edge's: a way's infos follow each other.
    let mut last = None::<(i64, Option<u64>, u32, Applied)>;
    for (at, edge) in edges.iter().enumerate() {
        let of_way = last.filter(|(way_id, ..)| *way_id == edge.osm_way_id);
        let to = match of_way {
            Some((_, _, class, to)) if class == edge.class => to,
            _ => {
                let key = match of_way {
                    Some((_, key, ..)) => key,
                    None => key_of(edge.osm_way_id, &mut near),
                };
                let to = match applied.entry((key, edge.class)) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let fact = match key {
                            Some(key) => load_fact(key)?,
                            None => None,
                        };
                        let mut attrs = old.get(edge.class).clone();
                        if let Some(fact) = &fact {
                            apply_way_facts(&mut attrs, fact, country_code, &mut interner);
                        }
                        *entry.insert(Applied {
                            class: classes.intern(attrs),
                            has_facts: fact.is_some(),
                        })
                    }
                };
                last = Some((edge.osm_way_id, key, edge.class, to));
                to
            }
        };
        if !to.has_facts {
            without_own_facts.push(offset + at);
        }
        classes_of.push(to.class);
    }
    Ok(WayFactsRun {
        classes,
        classes_of,
        without_own_facts,
    })
}
