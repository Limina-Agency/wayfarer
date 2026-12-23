//! Topology: a layer's lines split at shared and snapped nodes into edges.

use super::*;
use std::mem::MaybeUninit;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct PointKey {
    pub(crate) lat: i64,
    pub(crate) lng: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SnapCompatKey {
    layer_value: Option<String>,
    pub(crate) brunnel: BrunnelKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) enum BrunnelKind {
    #[default]
    Surface,
    Bridge,
    Tunnel,
    Ford,
    /// A ferry or shuttle-train line (`route=ferry`/`shuttle_train`). It meets
    /// other lines only at the nodes it shares with them, never where it
    /// crosses one, even another ferry.
    Ferry,
}

/// Lines go to the parallel passes over a layer in groups of this many, each
/// group's items written to its own range of a vector sized once.
pub(crate) const LINE_GROUP: usize = 1024;

/// Lines whose edges are built at a time: each batch's lines and points are
/// freed before the next, so they shrink as the edges grow. A whole number of
/// [`LayerPoints`]' blocks.
const EDGE_BATCH_LINES: usize = 16 * 1024;
const _: () = assert!(EDGE_BATCH_LINES.is_multiple_of(BLOCK_LINES));

pub(crate) fn line_groups(line_count: usize) -> impl IndexedParallelIterator<Item = Range<usize>> {
    (0..line_count.div_ceil(LINE_GROUP))
        .into_par_iter()
        .map(move |group| group * LINE_GROUP..((group + 1) * LINE_GROUP).min(line_count))
}

/// The items `items` yields for each group of `line_count` lines, group after
/// group, collected in parallel into one vector allocated at its size:
/// `group_lens` holds how many each group yields.
pub(crate) fn collect_by_line_groups<T, I>(
    line_count: usize,
    group_lens: &[usize],
    items: impl Fn(Range<usize>) -> I + Sync,
) -> Vec<T>
where
    T: Send,
    I: Iterator<Item = T>,
{
    let len = group_lens.iter().sum();
    let mut out = Vec::with_capacity(len);
    let mut pieces = Vec::with_capacity(group_lens.len());
    let mut rest = &mut out.spare_capacity_mut()[..len];
    for &group_len in group_lens {
        let (piece, tail) = std::mem::take(&mut rest).split_at_mut(group_len);
        pieces.push(piece);
        rest = tail;
    }
    // The pieces are written in parallel, so the vector's pages are first
    // touched across the pool too.
    line_groups(line_count)
        .zip(pieces)
        .for_each(|(lines, piece)| {
            let mut written = 0;
            for item in items(lines) {
                piece[written].write(item);
                written += 1;
            }
            assert_eq!(written, piece.len(), "a line group yields what it counted");
        });
    // SAFETY: each group wrote every slot of its piece (asserted above), and
    // the pieces tile the first `len` slots.
    unsafe { out.set_len(len) };
    out
}

pub(crate) fn append_layer_network(
    network: &mut SharedLineNetwork,
    inputs: Vec<SharedLineInput>,
    observer: &mut dyn FnMut(&str),
    render_products: bool,
    sink: EdgeSink<'_>,
) {
    assert!(
        !render_products || matches!(sink, EdgeSink::Topology),
        "render products read the topology's own edges"
    );
    let layer = inputs.first().map(|input| input.layer);
    let mut lines = inputs;
    let mut points = LayerPoints::take_from(&mut lines);
    if points.point_count() == 0 {
        return;
    }
    let layer_name = match layer {
        Some(SharedLineLayer::Roads) => "roads",
        Some(SharedLineLayer::WaterLines) => "water_lines",
        Some(SharedLineLayer::Railways) => "railways",
        None => "unknown",
    };
    observer(&format!("{layer_name}_raw_lines"));
    let planes = LinePlanes::new(&lines);
    if matches!(layer, Some(SharedLineLayer::Roads)) {
        repair_road_crossings(&lines, &planes, &mut points, &mut network.stats);
        observer(&format!("{layer_name}_repaired"));
    }

    let first_of_node = first_of_nodes(&points, &planes);
    drop(planes);
    let anchors = LayerAnchors::new(&points, &first_of_node);
    let (anchor_nodes, node_points) = number_anchor_nodes(&points, first_of_node, &anchors);

    let batches = match sink {
        EdgeSink::Topology => None,
        EdgeSink::Batches(batches) => Some(batches),
        EdgeSink::Runs(runs) => {
            runs.append(lines, points, &anchors, &anchor_nodes, &node_points);
            observer(&format!("{layer_name}_topology_edges"));
            return;
        }
    };

    // Edges go straight into the topology, which is sized once for them, or,
    // when `batches` takes them, into one vector per batch of lines below. Edge
    // ids run on from the edges of the layers before, wherever those went.
    let appended_from = network.topology.edges.len()
        + batches
            .as_deref()
            .map_or(0, |batches| batches.iter().map(Vec::len).sum());
    let edge_count = anchors.edge_count();
    let node_offset = network.topology.nodes.len() as u32;
    if batches.is_none() {
        network.topology.edges.reserve_exact(edge_count);
    }
    let mut layer_batches = Vec::new();
    // The lines' edges are written into their places a batch of lines at a
    // time, from the last batch back: each batch is drained in parallel, and
    // its points freed, so the lines shrink as the edges grow, and each line's
    // last edge takes over its shared handles.
    while !lines.is_empty() {
        let first_line = (lines.len() - 1) / EDGE_BATCH_LINES * EDGE_BATCH_LINES;
        let range = anchors.edge_offset(first_line)..anchors.edge_offset(lines.len());
        let mut own = Vec::new();
        let mut rest = if batches.is_some() {
            own.reserve_exact(range.len());
            &mut own.spare_capacity_mut()[..range.len()]
        } else {
            &mut network.topology.edges.spare_capacity_mut()[range.clone()]
        };
        let mut pieces = Vec::with_capacity(lines.len() - first_line);
        for line in first_line..lines.len() {
            let edges = anchors.edge_offset(line + 1) - anchors.edge_offset(line);
            let (piece, tail) = std::mem::take(&mut rest).split_at_mut(edges);
            pieces.push(piece);
            rest = tail;
        }
        lines
            .par_drain(first_line..)
            .zip(pieces)
            .enumerate()
            .filter(|(_, (_, piece))| !piece.is_empty())
            .for_each(|(offset, (input, piece))| {
                let line = first_line + offset;
                let anchor_range = anchors.range(line);
                write_line_edges(
                    input,
                    points.line(line),
                    points.range(line).start as u32,
                    &anchors.points[anchor_range.clone()],
                    &anchor_nodes[anchor_range],
                    node_offset,
                    // Edge ids run on line by line.
                    (appended_from + anchors.edge_offset(line)) as u32,
                    piece,
                );
            });
        if lines.capacity() > 2 * lines.len() + EDGE_BATCH_LINES {
            lines.shrink_to_fit();
        }
        points.free_from(first_line);
        if batches.is_some() {
            // SAFETY: every line of the batch wrote each of its edges' slots
            // (`write_line_edges` fills its piece), and the lines' pieces
            // tile the vector's first `range.len()` spare slots.
            unsafe { own.set_len(range.len()) };
            layer_batches.push(own);
        }
    }
    match batches {
        Some(batches) => {
            layer_batches.reverse();
            batches.append(&mut layer_batches);
        }
        // SAFETY: every line wrote each of its edges' slots (`write_line_edges`
        // fills its piece), and the lines' pieces tile the first `edge_count`
        // spare slots.
        None => unsafe {
            let edges = &mut network.topology.edges;
            edges.set_len(appended_from + edge_count)
        },
    }
    drop(lines);
    drop(points);
    drop(anchors);
    drop(anchor_nodes);
    observer(&format!("{layer_name}_topology_edges"));
    if edge_count == 0 {
        return;
    }
    network
        .topology
        .nodes
        .par_extend(node_points.par_iter().enumerate().map(|(local_id, point)| {
            SharedTopologyNode {
                id: node_offset + local_id as u32,
                lat: from_fixed(point.key().lat),
                lng: from_fixed(point.key().lng),
                source_node_id: point.source_node_id(),
            }
        }));
    drop(node_points);

    // The render pass reads exactly the edges appended above, so it borrows
    // them back out of the topology instead of keeping a second copy.
    if !render_products {
        return;
    }

    // `stats` is moved out so the render pass can borrow the topology edges
    // immutably while still recording into it.
    let mut stats = std::mem::take(&mut network.stats);
    let appended_edges = &network.topology.edges[appended_from..];
    let render_lines = if matches!(layer, Some(SharedLineLayer::Roads)) {
        build_road_render_products(appended_edges, &mut stats)
    } else {
        build_render_products_for_layer(appended_edges, &mut stats)
    };
    network.stats = stats;
    network.render.render_lines.extend(render_lines);
    observer(&format!("{layer_name}_render_products"));
}

/// Where [`append_layer_network`] puts a layer's edges.
pub(crate) enum EdgeSink<'a> {
    /// The network's topology.
    Topology,
    /// A vector per batch of lines.
    Batches(&'a mut Vec<Vec<SharedTopologyEdge>>),
    /// The compact form, nodes too: the network keeps neither.
    Runs(&'a mut SegmentRuns),
}

impl EdgeSink<'_> {
    pub(crate) fn reborrow(&mut self) -> EdgeSink<'_> {
        match self {
            Self::Topology => EdgeSink::Topology,
            Self::Batches(batches) => EdgeSink::Batches(batches),
            Self::Runs(runs) => EdgeSink::Runs(runs),
        }
    }
}

impl SegmentRuns {
    /// Appends a layer's lines, their edges a run for each of the points'
    /// blocks, and its nodes. Each block is freed as its run is written.
    fn append(
        &mut self,
        mut lines: Vec<SharedLineInput>,
        points: LayerPoints,
        anchors: &LayerAnchors,
        anchor_nodes: &[u32],
        node_points: &[RawPoint],
    ) {
        let first_line = self.lines.len();
        let node_offset = self.node_source_ids.len() as u32;
        let line_count = lines.len();
        self.runs
            .par_extend(points.into_blocks().map(|(block, range, points)| {
                let block_lines = block * BLOCK_LINES..((block + 1) * BLOCK_LINES).min(line_count);
                let edges =
                    anchors.edge_offset(block_lines.start)..anchors.edge_offset(block_lines.end);
                let mut run = SegmentRun {
                    first_line: first_line + block_lines.start,
                    line_ends: Vec::with_capacity(block_lines.len()),
                    segments: Vec::with_capacity(edges.len()),
                    // An edge has a point more than it adds to its line.
                    points: Vec::with_capacity(points.len() + edges.len()),
                };
                for line in block_lines {
                    let anchor_range = anchors.range(line);
                    let line_anchors = anchors.points[anchor_range.clone()]
                        .windows(2)
                        .zip(anchor_nodes[anchor_range].windows(2));
                    for (ends, nodes) in line_anchors {
                        let place = |end: u32| end as usize - range.start;
                        let stretch = &points[place(ends[0])..=place(ends[1])];
                        simplified_indices(
                            stretch.len(),
                            |index| stretch[index].key(),
                            |index| run.points.push(stretch[index].position.into()),
                        );
                        run.segments.push(RunSegment {
                            start_node: nodes[0] + node_offset,
                            end_node: nodes[1] + node_offset,
                            points_end: run.points.len() as u32,
                        });
                    }
                    run.line_ends.push(run.segments.len() as u32);
                }
                run
            }));
        self.node_source_ids
            .par_extend(node_points.par_iter().map(RawPoint::source_node_id));
        if self.lines.is_empty() {
            self.lines = lines;
        } else {
            self.lines.append(&mut lines);
        }
    }
}

/// The plane each line lies in, as a small id, so a snapped position is told
/// by (position, id) rather than by a cloned [`SnapCompatKey`]. Only the ids'
/// equality matters.
pub(crate) struct LinePlanes {
    pub(crate) of_line: Vec<u32>,
    /// Whether a plane is one of the ferries', by its id.
    pub(crate) is_ferry: Vec<bool>,
}

impl LinePlanes {
    pub(crate) fn new(lines: &[SharedLineInput]) -> Self {
        // `push_input` shares each distinct tag list, so a few thousand lists
        // are read rather than every line's.
        let address = |line: &SharedLineInput| Arc::as_ptr(&line.attrs) as *const () as usize;
        let lists = lines
            .par_iter()
            .fold(FxHashMap::default, |mut lists, line| {
                lists.entry(address(line)).or_insert(&line.attrs);
                lists
            })
            .reduce(FxHashMap::default, |mut lists, more| {
                lists.extend(more);
                lists
            });
        let mut ids = FxHashMap::<SnapCompatKey, u32>::default();
        let mut is_ferry = Vec::new();
        let plane_of_list = lists
            .into_iter()
            .map(|(address, attrs)| {
                let key = snap_compat_key(attrs);
                let ferry = key.brunnel == BrunnelKind::Ferry;
                let id = *ids.entry(key).or_insert_with(|| {
                    is_ferry.push(ferry);
                    is_ferry.len() as u32 - 1
                });
                (address, id)
            })
            .collect::<FxHashMap<_, _>>();
        let of_line = lines
            .par_iter()
            .map(|line| plane_of_list[&address(line)])
            .collect();
        Self { of_line, is_ferry }
    }
}

/// Writes a line's edges into `out`, one per stretch of its `points` between
/// consecutive anchors (`anchors`, with their nodes `anchor_nodes`), numbered
/// on from `first_edge_id`, with their nodes numbered on from `node_offset`.
/// `first_point` is the place of the line's first point among the layer's, as
/// the anchors are given. The line's last edge takes over its shared handles;
/// the others clone them.
fn write_line_edges(
    line: SharedLineInput,
    points: &[RawPoint],
    first_point: u32,
    anchors: &[u32],
    anchor_nodes: &[u32],
    node_offset: u32,
    first_edge_id: u32,
    out: &mut [MaybeUninit<SharedTopologyEdge>],
) {
    let SharedLineInput {
        feature_id,
        layer,
        geometry: _,
        node_chain: _,
        source_lineage_ids,
        attrs,
        compile_inputs,
        min_zoom,
        max_zoom,
        sort_order,
        routing,
    } = line;
    let source_lineage_ids: Arc<[i64]> = if source_lineage_ids.is_empty() {
        Arc::new([feature_id])
    } else {
        source_lineage_ids.into()
    };
    assert_eq!(
        out.len() + 1,
        anchors.len(),
        "a line has an edge per anchor pair"
    );
    let geometry = |offset: usize| {
        let index = |anchor: u32| (anchor - first_point) as usize;
        let (start_index, end_index) = (index(anchors[offset]), index(anchors[offset + 1]));
        debug_assert!(start_index < end_index);
        let stretch = &points[start_index..=end_index];
        let mut geometry = Vec::with_capacity(stretch.len());
        simplified_indices(
            stretch.len(),
            |index| stretch[index].key(),
            |index| {
                let point = stretch[index].key();
                geometry.push((from_fixed(point.lat), from_fixed(point.lng)));
            },
        );
        geometry.shrink_to_fit();
        geometry
    };
    let edge = |offset: usize,
                attrs: Arc<[(String, String)]>,
                compile_inputs: Arc<[(String, String)]>,
                source_lineage_ids: Arc<[i64]>,
                routing: Option<Arc<RoadRoutingAttrs>>| SharedTopologyEdge {
        edge_id: first_edge_id + offset as u32,
        feature_id,
        layer,
        geometry: geometry(offset),
        attrs,
        compile_inputs,
        min_zoom,
        max_zoom,
        sort_order,
        start_node: anchor_nodes[offset] + node_offset,
        end_node: anchor_nodes[offset + 1] + node_offset,
        source_lineage_ids,
        routing,
    };
    let last = out.len() - 1;
    for (offset, slot) in out[..last].iter_mut().enumerate() {
        slot.write(edge(
            offset,
            Arc::clone(&attrs),
            Arc::clone(&compile_inputs),
            Arc::clone(&source_lineage_ids),
            routing.clone(),
        ));
    }
    out[last].write(edge(
        last,
        attrs,
        compile_inputs,
        source_lineage_ids,
        routing,
    ));
}

/// A point's E7 coordinates. Line points are the node store's `i32` E7
/// values (or crossings inserted between them), so they fit.
pub(crate) fn e7(point: PointKey) -> [i32; 2] {
    let fit = |value: i64| i32::try_from(value).expect("line coordinates are E7 i32 values");
    [fit(point.lat), fit(point.lng)]
}

/// The plane a line lies in. `bridge=no`, `tunnel=no` and `ford=no` are the
/// surface, and so is `layer=0`, the default layer.
fn snap_compat_key(attrs: &[(String, String)]) -> SnapCompatKey {
    let layer_value = attr_value(attrs, "layer")
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.parse::<i16>().ok() != Some(0))
        .map(str::to_string);
    let is_set = |key: &str| attr_value(attrs, key).is_some_and(|value| value != "no");
    let brunnel = if matches!(attr_value(attrs, "route"), Some("ferry" | "shuttle_train")) {
        BrunnelKind::Ferry
    } else if is_set("bridge") {
        BrunnelKind::Bridge
    } else if is_set("tunnel") {
        BrunnelKind::Tunnel
    } else if is_set("ford") {
        BrunnelKind::Ford
    } else {
        BrunnelKind::Surface
    };
    SnapCompatKey {
        layer_value,
        brunnel,
    }
}
