//! [`SharedLineNetworkBuilder`]: pushed inputs to a [`SharedLineNetwork`], layer
//! by layer.

use super::*;

#[derive(Debug, Default)]
pub struct SharedLineNetworkBuilder {
    inputs: Vec<SharedLineInput>,
    /// Interns each input's tag lists on the way in, so the buffered inputs,
    /// the raw lines and the topology edges built from them all share one
    /// allocation per distinct list rather than one per feature.
    attrs: AttrListInterner,
    /// Each distinct routing value once, shared by the inputs, their raw
    /// lines and their topology edges.
    routing: FxHashSet<Arc<RoadRoutingAttrs>>,
}

impl SharedLineNetworkBuilder {
    pub fn push_input(&mut self, mut input: SharedLineInput) {
        input.attrs = if attrs_are_normalized(&input.attrs) {
            self.attrs.intern_shared(input.attrs)
        } else {
            let mut attrs = input.attrs.to_vec();
            normalize_attrs(&mut attrs);
            self.attrs.intern(attrs)
        };
        input.compile_inputs = self.attrs.intern_shared(input.compile_inputs);
        input.routing = input
            .routing
            .map(|routing| match self.routing.get(&*routing) {
                Some(shared) => Arc::clone(shared),
                None => {
                    self.routing.insert(Arc::clone(&routing));
                    routing
                }
            });
        input.source_lineage_ids.sort_unstable();
        input.source_lineage_ids.dedup();
        self.inputs.push(input);
    }

    pub fn extend_inputs<I>(&mut self, inputs: I)
    where
        I: IntoIterator<Item = SharedLineInput>,
    {
        for input in inputs {
            self.push_input(input);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inputs.is_empty()
    }

    /// The inputs pushed so far, in push order: for a caller that pushes its
    /// lines before their geometry is known and fills it in afterwards.
    pub fn inputs_mut(&mut self) -> &mut [SharedLineInput] {
        &mut self.inputs
    }

    /// Keeps only the inputs `keep` accepts, in push order.
    pub fn retain_inputs(&mut self, keep: impl FnMut(&SharedLineInput) -> bool) {
        self.inputs.retain(keep);
    }

    pub fn finish(self) -> SharedLineNetwork {
        self.finish_with_observer(&mut |_| {})
    }

    /// Build topology only: identical nodes, edges and topology-repair stats
    /// to [`finish`](Self::finish), without deriving render products. For
    /// consumers such as the routing compiler that would discard them.
    pub fn finish_topology_only(self) -> SharedLineNetwork {
        self.finish_inner(&mut |_| {}, false, EdgeSink::Topology)
    }

    /// Build topology only, as [`finish_topology_only`](Self::finish_topology_only)
    /// does, with the topology's edges handed back in batches, in edge id
    /// order, instead of in `topology.edges` (left empty). A consumer that
    /// takes the edges in order can free each batch as it goes, where one
    /// vector of them all stays allocated, or is copied as it shrinks, until
    /// the last edge is taken.
    pub fn finish_topology_batches(self) -> (SharedLineNetwork, Vec<Vec<SharedTopologyEdge>>) {
        self.finish_topology_batches_with_observer(&mut |_| {})
    }

    /// [`finish_topology_batches`](Self::finish_topology_batches), reporting a
    /// named checkpoint at each internal phase as
    /// [`finish_with_observer`](Self::finish_with_observer) does.
    pub fn finish_topology_batches_with_observer(
        self,
        observer: &mut dyn FnMut(&str),
    ) -> (SharedLineNetwork, Vec<Vec<SharedTopologyEdge>>) {
        let mut batches = Vec::new();
        let network = self.finish_inner(observer, false, EdgeSink::Batches(&mut batches));
        (network, batches)
    }

    /// Build topology only, as [`finish_topology_only`](Self::finish_topology_only)
    /// does, with its edges and nodes in a compact form instead of in
    /// `topology` (left empty): a few flat vectors rather than several
    /// allocations an edge. The observer is called as by
    /// [`finish_with_observer`](Self::finish_with_observer).
    pub fn finish_segment_runs(
        self,
        observer: &mut dyn FnMut(&str),
    ) -> (SharedLineNetwork, SegmentRuns) {
        let mut runs = SegmentRuns::default();
        let network = self.finish_inner(observer, false, EdgeSink::Runs(&mut runs));
        (network, runs)
    }

    /// Build the network, reporting a named checkpoint at each internal phase.
    ///
    /// This is one call that dominates a build's memory, and its phases hold
    /// very different things: assembled raw lines, the topology being appended,
    /// and the render products derived from it. A caller with allocation
    /// counters can attribute the peak to a phase instead of to the call.
    pub fn finish_with_observer(self, observer: &mut dyn FnMut(&str)) -> SharedLineNetwork {
        self.finish_inner(observer, true, EdgeSink::Topology)
    }

    pub fn finish_topology_only_with_observer(
        self,
        observer: &mut dyn FnMut(&str),
    ) -> SharedLineNetwork {
        self.finish_inner(observer, false, EdgeSink::Topology)
    }

    fn finish_inner(
        mut self,
        observer: &mut dyn FnMut(&str),
        render_products: bool,
        mut edges: EdgeSink<'_>,
    ) -> SharedLineNetwork {
        // Layer processing order decides topology id assignment; do not reorder.
        // Equal inputs keep their push order (the index breaks ties), as the
        // stable `sort_by` this replaces kept them. Sorting keys and permuting
        // in place needs 16 bytes an input, where sorting the inputs
        // themselves allocated a buffer as large as them.
        let inputs = &self.inputs;
        let mut order = inputs
            .par_iter()
            .enumerate()
            .map(|(index, input)| InputKey {
                class: (input.layer as u32) << 16
                    | u32::from(input.min_zoom) << 8
                    | u32::from(input.sort_order),
                index: u32::try_from(index).expect("fewer than 2^32 inputs"),
                feature_id: input.feature_id,
            })
            .collect::<Vec<_>>();
        order.par_sort_unstable_by(|left, right| {
            let attrs = |key: &InputKey| &inputs[key.index as usize].attrs;
            (left.class, left.feature_id)
                .cmp(&(right.class, right.feature_id))
                .then_with(|| attrs(left).cmp(attrs(right)))
                .then_with(|| left.index.cmp(&right.index))
        });
        permute_in_place(
            &mut self.inputs,
            order.iter().map(|key| key.index).collect(),
        );
        drop(order);

        let mut network = SharedLineNetwork::default();
        network.stats.input_lines = self.inputs.len();

        // Sorted by layer, each layer's inputs are one run: the later layers
        // are split off the end, and the first keeps the inputs' buffer, so no
        // input is copied. The buckets are consumed in `SHARED_LINE_LAYERS`
        // order (the layers' sort order) so topology node and edge ids are
        // assigned exactly as before.
        let mut buckets: [Vec<SharedLineInput>; SHARED_LINE_LAYERS.len()] =
            std::array::from_fn(|_| Vec::new());
        for (slot, layer) in SHARED_LINE_LAYERS.iter().enumerate().rev() {
            let start = self.inputs.partition_point(|input| input.layer < *layer);
            buckets[slot] = if start == 0 {
                std::mem::take(&mut self.inputs)
            } else {
                self.inputs.split_off(start)
            };
        }
        debug_assert!(self.inputs.is_empty());

        observer("inputs_bucketed");
        for layer_inputs in buckets {
            if layer_inputs.is_empty() {
                continue;
            }
            append_layer_network(
                &mut network,
                layer_inputs,
                observer,
                render_products,
                edges.reborrow(),
            );
        }

        observer("layers_appended");
        (network.stats.topology_nodes, network.stats.topology_edges) = match &edges {
            EdgeSink::Topology => (network.topology.nodes.len(), network.topology.edges.len()),
            EdgeSink::Batches(batches) => (
                network.topology.nodes.len(),
                batches.iter().map(Vec::len).sum(),
            ),
            EdgeSink::Runs(runs) => (
                runs.node_source_ids.len(),
                runs.runs.iter().map(|run| run.segments.len()).sum(),
            ),
        };
        network.stats.render_lines = network.render.render_lines.len();
        network.render.render_lines.sort_by(|left, right| {
            (
                left.layer,
                left.min_zoom,
                left.sort_order,
                left.feature_id,
                left.start_node,
                left.end_node,
            )
                .cmp(&(
                    right.layer,
                    right.min_zoom,
                    right.sort_order,
                    right.feature_id,
                    right.start_node,
                    right.end_node,
                ))
        });
        network
    }
}

/// What decides an input's place in the network: its layer, minimum zoom and
/// sort order as one number, then its feature id, its attributes, and its
/// index.
struct InputKey {
    class: u32,
    index: u32,
    feature_id: i64,
}

/// Puts `items[order[i]]` at `i`, following each cycle of the permutation
/// with swaps. A place that is done leads to itself.
pub(crate) fn permute_in_place<T>(items: &mut [T], mut order: Vec<u32>) {
    debug_assert_eq!(items.len(), order.len());
    for start in 0..items.len() {
        let mut at = start;
        loop {
            let from = std::mem::replace(&mut order[at], at as u32) as usize;
            if from == start || from == at {
                break;
            }
            items.swap(at, from);
            at = from;
        }
    }
}

/// Layer processing order. `append_layer_network` assigns topology node and
/// edge ids by appending, so this order is part of the output contract (and
/// is the layers' sort order).
const SHARED_LINE_LAYERS: [SharedLineLayer; 3] = [
    SharedLineLayer::Roads,
    SharedLineLayer::WaterLines,
    SharedLineLayer::Railways,
];
