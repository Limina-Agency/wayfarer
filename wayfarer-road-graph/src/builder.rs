//! [`RoadGraphBuilder`]: pushed ways and traffic-control points to a
//! [`RoadGraph`].

use super::*;
use std::ops::Range;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

const ROUTABLE_WAY_CHUNK_LEN: usize = 16 * 1024;

/// A pushed way as `finish` reads it. A `RoutableWay` is ~780 bytes of
/// attributes, and the compiler pushes one per topology segment, so a region
/// held ~1M copies of mostly the same attributes. Pushes with equal attributes
/// (once the way id and lineage are set aside) share one template: ~60k
/// distinct sets for ~1M pushes on a region.
#[derive(Debug)]
struct PendingWay {
    osm_way_id: i64,
    /// The way without its id, lineage, `points` and `source_node_ids`: an
    /// index into [`RoadGraphBuilder::templates`].
    template: u32,
    /// The end of its points in its chunk's (the start is the previous way's).
    points_end: u32,
    /// The way's sorted, distinct lineage; empty for the common `[osm_way_id]`.
    source_lineage_ids: Box<[i64]>,
}

/// Pushed ways in push order, with their points one after the other.
#[derive(Debug, Default)]
struct WayChunk {
    ways: Vec<PendingWay>,
    /// Every way's points as E7 pairs, half the size of `f64` pairs.
    points: Vec<(i32, i32)>,
    /// `(index in points, point)` of the points that are not the `f64` of their
    /// E7 pair, by index: none of the compiler's.
    exact_points: Vec<(u32, (f64, f64))>,
    /// `(index in points, node id)` of the points that have a source node id,
    /// by index: usually only the ways' ends.
    source_node_ids: Vec<(u32, i64)>,
}

impl WayChunk {
    /// The ways with their points' places in the chunk.
    fn iter(&self) -> impl Iterator<Item = (&PendingWay, Range<usize>)> {
        let mut start = 0;
        self.ways.iter().map(move |way| {
            let points = start..way.points_end as usize;
            start = points.end;
            (way, points)
        })
    }

    /// The chunk's point at `index` as given.
    fn point(&self, index: usize) -> (f64, f64) {
        if !self.exact_points.is_empty()
            && let Ok(at) = self
                .exact_points
                .binary_search_by_key(&index, |(at, _)| *at as usize)
        {
            return self.exact_points[at].1;
        }
        let (lat, lng) = self.points[index];
        (from_fixed(lat), from_fixed(lng))
    }

    /// Adds a way with two points or more.
    fn push(&mut self, way: &TemplateWay) {
        let start = self.points.len();
        self.points.extend(
            way.points
                .iter()
                .map(|&(lat, lng)| (to_fixed(lat), to_fixed(lng))),
        );
        let points_end = chunk_index(self.points.len());
        for (at, (&point, &(lat, lng))) in way.points.iter().zip(&self.points[start..]).enumerate()
        {
            if from_fixed(lat).to_bits() != point.0.to_bits()
                || from_fixed(lng).to_bits() != point.1.to_bits()
            {
                self.exact_points.push(((start + at) as u32, point));
            }
        }
        debug_assert!(way.source_node_ids.is_sorted_by_key(|&(index, _)| index));
        self.source_node_ids.extend(
            way.source_node_ids
                .iter()
                .filter(|&&(index, _)| (index as usize) < way.points.len())
                .map(|&(index, node_id)| (start as u32 + index, node_id)),
        );
        self.ways.push(PendingWay {
            osm_way_id: way.osm_way_id,
            template: way.template.0,
            points_end,
            source_lineage_ids: pending_lineage(way.osm_way_id, &way.source_lineage_ids),
        });
    }

    /// Moves `other`'s ways to the end of this chunk.
    fn append(&mut self, other: Self) {
        let start = self.points.len();
        chunk_index(start + other.points.len());
        let start = start as u32;
        self.points.extend(other.points);
        self.exact_points.extend(
            other
                .exact_points
                .into_iter()
                .map(|(at, point)| (start + at, point)),
        );
        self.source_node_ids.extend(
            other
                .source_node_ids
                .into_iter()
                .map(|(at, id)| (start + at, id)),
        );
        self.ways
            .extend(other.ways.into_iter().map(|way| PendingWay {
                points_end: start + way.points_end,
                ..way
            }));
    }
}

/// A lineage as [`PendingWay::source_lineage_ids`] holds it.
fn pending_lineage(osm_way_id: i64, lineage: &[i64]) -> Box<[i64]> {
    if lineage.iter().all(|id| *id == osm_way_id) {
        return Box::default();
    }
    let mut lineage = lineage.to_vec();
    lineage.sort_unstable();
    lineage.dedup();
    lineage.into_boxed_slice()
}

fn chunk_index(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2^32 points in a run of ways")
}

/// Attributes ways can share, as [`RoadGraphBuilder::way_template`] holds
/// them for [`RoadGraphBuilder::push_template_ways`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WayTemplate(u32);

/// A way pushed with a [`WayTemplate`] for its attributes: what
/// [`RoadGraphBuilder::push_way`] takes from a [`RoutableWay`] besides them.
#[derive(Debug, Clone)]
pub struct TemplateWay {
    pub template: WayTemplate,
    pub osm_way_id: i64,
    pub points: Vec<(f64, f64)>,
    /// `(point index, node id)` for the points that have a source node id,
    /// in point order. Indices past the points are ignored.
    pub source_node_ids: Vec<(u32, i64)>,
    /// Empty for `[osm_way_id]`.
    pub source_lineage_ids: Vec<i64>,
}

/// A way of a run pushed with [`RoadGraphBuilder::push_segment_runs`]: a
/// [`TemplateWay`] whose points are the run's, with source node ids at its
/// ends alone.
#[derive(Debug, Clone, Copy)]
pub struct SegmentWay<'a> {
    /// `None` leaves the way out, uncounted.
    pub template: Option<WayTemplate>,
    pub osm_way_id: i64,
    /// The end of its points in the run's (the start is the previous way's).
    pub points_end: u32,
    pub start_source_node_id: Option<i64>,
    pub end_source_node_id: Option<i64>,
    /// Empty for `[osm_way_id]`.
    pub source_lineage_ids: &'a [i64],
}

/// A template's attributes and what pushing a way with them does.
#[derive(Debug)]
struct Template {
    way: RoutableWay,
    verdict: WayVerdict,
}

/// What [`RoadGraphBuilder::push_way`] does with a way of two points or
/// more, by its attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WayVerdict {
    Closed,
    Restricted,
    NoMode,
    /// Kept for SAR only: no mode may legally use it.
    SarOnly,
    Accepted,
}

impl WayVerdict {
    fn of(way: &RoutableWay) -> Self {
        if way.directional_access == DirectionalAccess::Closed {
            return Self::Closed;
        }
        let mode_mask = way_mode_mask(way);
        // A drivable way the law closes to every mode is kept for SAR (the
        // physical graph): its edges have no
        // legal access, so normal routing never uses them.
        let sar_only =
            mode_mask == 0 && !way.is_ferry && vehicle_drivable_class(way.highway.as_deref());
        if way.access_restricted
            && !matches!(way.access.as_deref(), Some("permit" | "destination"))
            && mode_mask == 0
            && !sar_only
        {
            return Self::Restricted;
        }
        // Construction, proposed and other ways no mode may use by default.
        if mode_mask == 0 && !sar_only {
            return Self::NoMode;
        }
        if sar_only {
            Self::SarOnly
        } else {
            Self::Accepted
        }
    }

    fn keeps(self) -> bool {
        matches!(self, Self::SarOnly | Self::Accepted)
    }
}

/// What became of pushed ways, for the report.
#[derive(Debug, Default)]
struct PushOutcomes {
    /// The accepted ways by road type.
    accepted: Vec<(RoadType, usize)>,
    sar_only: usize,
    /// Short (fewer than two points), closed, restricted, and of no mode.
    rejected: [usize; 4],
}

impl PushOutcomes {
    /// Counts a way by its verdict, or `None` for one of fewer than two
    /// points.
    fn count(&mut self, verdict: Option<WayVerdict>, road_type: RoadType) {
        match verdict {
            None => self.rejected[0] += 1,
            Some(WayVerdict::Closed) => self.rejected[1] += 1,
            Some(WayVerdict::Restricted) => self.rejected[2] += 1,
            Some(WayVerdict::NoMode) => self.rejected[3] += 1,
            Some(WayVerdict::SarOnly) => self.sar_only += 1,
            Some(WayVerdict::Accepted) => {
                match self
                    .accepted
                    .iter_mut()
                    .find(|(known, _)| *known == road_type)
                {
                    Some((_, count)) => *count += 1,
                    None => self.accepted.push((road_type, 1)),
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct RoadGraphBuilder {
    graph_id: String,
    country_code: Option<String>,
    /// Pushed ways in chunks: `finish` consumes them in order and frees each
    /// chunk as it goes, instead of holding every way until the whole graph has
    /// been built.
    ways: Vec<WayChunk>,
    /// The distinct pushed attributes (see [`PendingWay::template`]), and
    /// their indices by [`way_attrs_hash`].
    templates: Vec<Template>,
    way_attrs: FxHashMap<u64, Vec<u32>>,
    next_edge_id: u64,
    next_shared_edge_info_id: u64,
    barrier_nodes: HashMap<i64, NodeBarrierTags>,
    traffic_controls: FxHashMap<(i32, i32), TrafficControlPoint>,
    report: RoadGraphBuildReport,
}

/// Which way along its way a traffic control faces (OSM
/// `traffic_signals:direction` or `direction`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrafficControlDirection {
    #[default]
    Both,
    Forward,
    Backward,
}

/// A traffic control node: signals, a stop or give-way sign, or a crossing
/// with signals, at a position (an OSM node of some way).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrafficControlPoint {
    pub lat: f64,
    pub lng: f64,
    pub control: TrafficControl,
    pub direction: TrafficControlDirection,
}

/// A control on a way's stretch within this distance of a junction of motor
/// roads belongs to that junction: it controls the traffic approaching the
/// junction, not the traffic leaving it (stop lines and crossings are a few
/// metres before the junction node). An edge this short between two
/// signalised junction nodes is inside one junction and is not signalled
/// again.
pub const JUNCTION_CONTROL_RANGE_M: f64 = 35.0;

impl RoadGraphBuilder {
    pub fn new(graph_id: impl Into<String>) -> Self {
        Self {
            graph_id: graph_id.into(),
            country_code: None,
            ways: Vec::new(),
            templates: Vec::new(),
            way_attrs: FxHashMap::default(),
            next_edge_id: 1,
            next_shared_edge_info_id: 1,
            barrier_nodes: HashMap::new(),
            traffic_controls: FxHashMap::default(),
            report: RoadGraphBuildReport::default(),
        }
    }

    /// Register traffic control nodes. During [`RoadGraphBuilder::finish`]
    /// each directed edge takes the strongest control a vehicle meets before
    /// leaving it at its end: one at its end node (unless it faces the other
    /// way), or one on its stretch that faces its direction. A control on the
    /// stretch that faces both ways goes to the direction approaching the
    /// junction of motor roads it is near (within
    /// [`JUNCTION_CONTROL_RANGE_M`]), and to both directions elsewhere.
    /// Crossing signals stay crossing signals near a junction: where the
    /// junction is signalised its own signals are mapped too (a stronger
    /// control on the same edge), and where it is not they are a pedestrian
    /// crossing beside a side street.
    pub fn set_traffic_control_points(&mut self, points: Vec<TrafficControlPoint>) {
        self.traffic_controls = points
            .into_iter()
            .map(|point| ((to_fixed(point.lat), to_fixed(point.lng)), point))
            .collect();
    }

    /// Register barrier node tags keyed by OSM node id. During [`RoadGraphBuilder::finish`], any
    /// registered node that threads through a road way's interior is turned into
    /// a mode-aware crossing constraint (see [`derive_node_barrier`]).
    pub fn set_barrier_node_tags(&mut self, barrier_nodes: HashMap<i64, NodeBarrierTags>) {
        self.barrier_nodes = barrier_nodes;
    }

    /// Set the ISO 3166-1 alpha-2 country used to resolve implicit `maxspeed`
    /// values while baking edge speeds. Defaults to `None` (countryless
    /// keywords only).
    pub fn with_country_code(mut self, country_code: Option<String>) -> Self {
        self.country_code = country_code;
        self
    }

    pub fn push_way(&mut self, mut way: RoutableWay) {
        if way.points.len() < 2 {
            let mut outcomes = PushOutcomes::default();
            outcomes.count(None, way.road_type);
            self.record_outcomes(outcomes);
            return;
        }
        // Ids that do not match the points one to one are ignored.
        let source_node_ids = if way.source_node_ids.len() == way.points.len() {
            way.source_node_ids
                .iter()
                .enumerate()
                .filter_map(|(index, node_id)| node_id.map(|node_id| (index as u32, node_id)))
                .collect()
        } else {
            Vec::new()
        };
        let pushed = TemplateWay {
            template: WayTemplate(0),
            osm_way_id: way.osm_way_id,
            points: std::mem::take(&mut way.points),
            source_node_ids,
            source_lineage_ids: std::mem::take(&mut way.source_lineage_ids),
        };
        let template = self.way_template(way);
        self.push_template_ways(vec![TemplateWay { template, ..pushed }]);
    }

    /// The template for `way`'s attributes (all but its id, lineage, points
    /// and source node ids, which are ignored), the same for equal ones.
    pub fn way_template(&mut self, mut way: RoutableWay) -> WayTemplate {
        way.osm_way_id = 0;
        way.points = Vec::new();
        way.source_node_ids = Vec::new();
        way.source_lineage_ids = Vec::new();
        let bucket = self.way_attrs.entry(way_attrs_hash(&way)).or_default();
        if let Some(&index) = bucket
            .iter()
            .find(|&&index| self.templates[index as usize].way == way)
        {
            return WayTemplate(index);
        }
        let index = u32::try_from(self.templates.len()).expect("fewer than 2^32 way templates");
        bucket.push(index);
        let verdict = WayVerdict::of(&way);
        self.templates.push(Template { way, verdict });
        WayTemplate(index)
    }

    /// Pushes ways in order, each as [`push_way`](Self::push_way) of it with
    /// its template's attributes would; they are prepared in parallel.
    pub fn push_template_ways(&mut self, ways: Vec<TemplateWay>) {
        let templates = &self.templates;
        let prepared = ways
            .par_chunks(ROUTABLE_WAY_CHUNK_LEN)
            .map(|ways| pending_chunk(templates, ways))
            .collect::<Vec<_>>();
        for (outcomes, chunk) in prepared {
            self.record_outcomes(outcomes);
            match self.ways.last_mut() {
                Some(last) if last.ways.len() + chunk.ways.len() <= ROUTABLE_WAY_CHUNK_LEN => {
                    last.append(chunk);
                }
                _ => self.ways.push(chunk),
            }
        }
    }

    /// Pushes runs of ways in order, each way as
    /// [`push_template_ways`](Self::push_template_ways) would. A run comes
    /// with how many ways it has; `read` gives them, in order, to the function
    /// it is passed, and returns their points as E7 (latitude, longitude)
    /// pairs. The runs are read in parallel, and each keeps its points'
    /// vector: a few thousand ways make a good run.
    pub fn push_segment_runs<R: Send>(
        &mut self,
        runs: Vec<(usize, R)>,
        read: impl Fn(R, &mut dyn FnMut(SegmentWay<'_>)) -> Vec<(i32, i32)> + Sync,
    ) {
        let templates = &self.templates;
        let prepared = runs
            .into_par_iter()
            .map(|(way_count, run)| pending_run(templates, way_count, |way| read(run, way)))
            .collect::<Vec<_>>();
        for (outcomes, chunk) in prepared {
            self.record_outcomes(outcomes);
            if !chunk.ways.is_empty() {
                self.ways.push(chunk);
            }
        }
    }

    fn record_outcomes(&mut self, outcomes: PushOutcomes) {
        let PushOutcomes {
            accepted,
            sar_only,
            rejected,
        } = outcomes;
        self.report.sar_only_way_count += sar_only;
        self.report.dropped_short_way_count += rejected[0];
        self.report.dropped_closed_way_count += rejected[1];
        self.report.dropped_restricted_way_count += rejected[2];
        for (reason, count) in ["short", "closed", "restricted", "no_mode"]
            .into_iter()
            .zip(rejected)
        {
            self.report.record_rejected_ways(reason, count);
        }
        for (road_type, count) in accepted {
            self.report.record_accepted_ways(road_type, count);
        }
    }

    pub fn finish(self) -> RoadGraph {
        self.finish_with_report().0
    }

    pub fn finish_with_report(mut self) -> (RoadGraph, RoadGraphBuildReport) {
        let country_code = self.country_code.take();
        self.way_attrs = FxHashMap::default();
        let mut graph = RoadGraph::new(self.graph_id);
        graph.country_code = country_code.clone();
        if self.ways.iter().all(|chunk| chunk.ways.is_empty()) {
            return (graph, self.report);
        }
        let ways = std::mem::take(&mut self.ways);
        let templates = std::mem::take(&mut self.templates);
        let layout = ChunkLayout::new(&ways);

        // Which way points close a segment, and where motor roads meet:
        // found by sorting the points by coordinate, then each way point that
        // starts or ends a segment (a visit) is numbered into a node.
        let (flags, links) = point_flags(&ways, &layout, &templates, &self.barrier_nodes);
        let numbering = number_nodes(&ways, &layout, &flags, links);
        // Where each chunk's visits start.
        let mut visit_starts = (0..ways.len())
            .into_par_iter()
            .map(|chunk| visit_count(&flags[layout.chunk_points(chunk)]))
            .collect::<Vec<_>>();
        let mut visits = 0;
        for start in &mut visit_starts {
            (*start, visits) = (visits, visits + *start);
        }

        // Grown by doubling, the node vector ended up to half unused.
        let node_count = numbering.nodes.len();
        graph
            .graph
            .reserve_exact_nodes(node_count + node_count / 64 + 64);
        // Sized once: grown by doubling, the shared-info vector held its old
        // and new buffers at once and ended up to half unused (~0.5 GiB on a
        // region), and the edge vector likewise. Plazas add a few more; the
        // slack keeps them from forcing a doubling.
        let segment_count = numbering.visit_nodes.len() - layout.way_count;
        let shared_info_estimate = segment_count + segment_count / 64 + 64;
        graph.shared_edge_infos.reserve_exact(shared_info_estimate);
        // A way's segments share their end points: each segment has one more
        // point than it adds to the way (plazas: two per spoke).
        graph.shared_edge_infos.reserve_points_exact(
            layout.point_count - layout.way_count
                + segment_count
                + 2 * (shared_info_estimate - segment_count),
        );
        graph.graph.reserve_exact_edges(2 * shared_info_estimate);
        // A segment continues from its start node's position: the way's own
        // point unless a way of exact (not E7) points made the node, which
        // only a caller other than the compiler pushes.
        let node_positions = ways
            .iter()
            .any(|chunk| !chunk.exact_points.is_empty())
            .then(|| {
                numbering
                    .nodes
                    .iter()
                    .map(|node| (node.lat, node.lng))
                    .collect::<Vec<_>>()
            });
        for (id, node) in numbering.nodes.into_iter().enumerate() {
            graph.add_node(RoadNode {
                id: id as i64,
                lat: node.lat,
                lng: node.lng,
                source_node_id: node.source_node_id,
                ..Default::default()
            });
        }
        let visit_nodes = numbering.visit_nodes;

        // What each template's segments take from it, once per template.
        let segment_templates = templates
            .par_iter()
            .map(|template| SegmentTemplate::new(&template.way, country_code.as_deref()))
            .collect::<Vec<_>>();

        // Where each chunk's shared infos and edges start: a way's segments
        // are its visits after its first point, and each adds one shared
        // info and its template's edges.
        let chunk_counts = (0..ways.len())
            .into_par_iter()
            .map(|chunk| {
                let flags = &flags[layout.chunk_points(chunk)];
                let (mut infos, mut edges) = (0, 0);
                for (way, points) in ways[chunk].iter() {
                    let segments = visit_count(&flags[points]) - 1;
                    infos += segments;
                    edges +=
                        segments * segment_templates[way.template as usize].edges_per_segment();
                }
                (infos, edges)
            })
            .collect::<Vec<_>>();
        let mut id_starts = Vec::with_capacity(ways.len());
        let (mut next_info, mut next_edge) = (self.next_shared_edge_info_id, self.next_edge_id);
        for (infos, edges) in chunk_counts {
            id_starts.push((next_info, next_edge));
            next_info += infos as u64;
            next_edge += edges as u64;
        }

        // A chunk of ways is planned into ready columns (segments, lengths,
        // controls, shared infos and edges) across the pool while the one
        // before it is appended to the graph in order.
        let controls = TrafficControls::new(&self.traffic_controls);
        let planner = SegmentPlanner {
            flags: &flags,
            visit_nodes: &visit_nodes,
            node_positions: node_positions.as_deref(),
            controls: &controls,
            templates: &templates,
            segment_templates: &segment_templates,
        };
        let plan = |(index, chunk): (usize, WayChunk)| {
            let (first_info, first_edge) = id_starts[index];
            let batches = planner.plan(
                &chunk,
                SegmentIds {
                    point: layout.point_starts[index],
                    visit: visit_starts[index],
                    info: first_info,
                    edge: first_edge,
                },
            );
            // The chunk's ways are freed here, across the pool.
            drop(chunk);
            batches
        };
        let mut emitter = SegmentEmitter {
            templates: &templates,
            segment_templates: &segment_templates,
            template_classes: vec![u32::MAX; templates.len()],
            access_masks: Vec::new(),
            plaza_accumulators: HashMap::new(),
        };
        let mut chunks = ways.into_iter().enumerate();
        let mut current = chunks.next().map(plan);
        while let Some(batches) = current.take() {
            let (next, ()) = rayon::join(
                || chunks.next().map(plan),
                || emitter.emit(batches, &mut graph, &mut self.report),
            );
            current = next;
        }
        assert_eq!(
            (
                graph.shared_edge_infos.len() as u64,
                graph.graph.edge_count() as u64
            ),
            (
                next_info - self.next_shared_edge_info_id,
                next_edge - self.next_edge_id
            ),
            "the chunks add the shared infos and edges they counted"
        );
        (self.next_shared_edge_info_id, self.next_edge_id) = (next_info, next_edge);
        drop(flags);
        drop(visit_nodes);
        drop(node_positions);
        for (osm_mode_mask, mobility_mode_mask, count) in emitter.access_masks {
            self.report
                .record_access_masks(osm_mode_mask, mobility_mode_mask, count);
        }
        let plaza_accumulators = emitter.plaza_accumulators;

        // The plazas look nodes up by position: only their own ring points'.
        let node_map = plaza_node_map(&graph, &plaza_accumulators);
        synthesize_pedestrian_plazas(
            &mut graph,
            &node_map,
            plaza_accumulators,
            &mut self.next_edge_id,
            &mut self.next_shared_edge_info_id,
            &mut self.report,
        );

        // Barriers, on every graph node that is a barrier node: the profiles
        // each closes or gates in normal routing, and its class
        // for the SAR `barriers` relaxation. The engine applies them at
        // transitions through the node.
        if !self.barrier_nodes.is_empty() {
            for node in 0..graph.graph.node_count() {
                let Some(tags) = graph
                    .graph
                    .node_source_node_id(node)
                    .and_then(|id| self.barrier_nodes.get(&id))
                else {
                    continue;
                };
                let (mut barrier_class, mut barrier_access) = graph.graph.node_barrier(node);
                self.report.barrier_nodes_seen += 1;
                match derive_node_barrier(tags) {
                    None => self.report.barrier_unknown_value_count += 1,
                    Some(barrier) if barrier.has_effect() => {
                        let access = barrier.profile_access();
                        barrier_access = access.to_format_2();
                        self.report.barrier_constraints_applied += 1;
                        // Tallied for the profiles every package has, so
                        // that the bicycle and truck slots leave the counts
                        // as they were.
                        let legacy = u16::from(wayfarer_package::format::FORMAT_2_PROFILE_BITS);
                        self.report.barrier_hard_block_count +=
                            usize::from(access.closed() & legacy != 0);
                        self.report.barrier_conditional_count +=
                            usize::from(access.gate() & legacy != 0);
                    }
                    Some(_) => {}
                }
                if let Some(class) = sar_barrier_class(tags) {
                    barrier_class = class as u8;
                    self.report.sar_barrier_node_count += 1;
                }
                graph
                    .graph
                    .set_node_barrier(node, barrier_class, barrier_access);
            }
        }

        self.report.created_node_count = graph.node_count();
        (graph, self.report)
    }
}

/// Pushed ways' outcomes, and those kept as `finish` reads them.
fn pending_chunk(templates: &[Template], ways: &[TemplateWay]) -> (PushOutcomes, WayChunk) {
    let mut outcomes = PushOutcomes::default();
    let mut chunk = WayChunk::default();
    for way in ways {
        let template = &templates[way.template.0 as usize];
        let verdict = (way.points.len() >= 2).then_some(template.verdict);
        outcomes.count(verdict, template.way.road_type);
        if verdict.is_some_and(WayVerdict::keeps) {
            chunk.push(way);
        }
    }
    (outcomes, chunk)
}

/// [`pending_chunk`] of a run of ways ([`RoadGraphBuilder::push_segment_runs`]).
fn pending_run(
    templates: &[Template],
    way_count: usize,
    read: impl FnOnce(&mut dyn FnMut(SegmentWay<'_>)) -> Vec<(i32, i32)>,
) -> (PushOutcomes, WayChunk) {
    let mut outcomes = PushOutcomes::default();
    let mut ways = Vec::with_capacity(way_count);
    let mut source_node_ids = Vec::with_capacity(2 * way_count);
    // Where the run's points of the ways left out are, and how many they are.
    let mut left_out = Vec::<Range<usize>>::new();
    let mut left_out_count = 0;
    let mut start = 0;
    let points = read(&mut |way| {
        let range = start..way.points_end;
        start = way.points_end;
        let kept = way.template.filter(|template| {
            let template = &templates[template.0 as usize];
            let verdict = (range.len() >= 2).then_some(template.verdict);
            outcomes.count(verdict, template.way.road_type);
            verdict.is_some_and(WayVerdict::keeps)
        });
        let Some(template) = kept else {
            left_out_count += range.len() as u32;
            left_out.push(range.start as usize..range.end as usize);
            return;
        };
        let (first, points_end) = (range.start - left_out_count, range.end - left_out_count);
        source_node_ids.extend(way.start_source_node_id.map(|node_id| (first, node_id)));
        source_node_ids.extend(
            way.end_source_node_id
                .map(|node_id| (points_end - 1, node_id)),
        );
        ways.push(PendingWay {
            osm_way_id: way.osm_way_id,
            template: template.0,
            points_end,
            source_lineage_ids: pending_lineage(way.osm_way_id, way.source_lineage_ids),
        });
    });
    assert_eq!(start as usize, points.len(), "the ways have all points");
    let chunk = WayChunk {
        ways,
        points: without_ranges(points, &left_out),
        exact_points: Vec::new(),
        source_node_ids,
    };
    (outcomes, chunk)
}

/// `values` without those at `ranges`, which are in order and apart.
fn without_ranges<T: Copy>(mut values: Vec<T>, ranges: &[Range<usize>]) -> Vec<T> {
    let mut kept = ranges.first().map_or(values.len(), |range| range.start);
    for (at, range) in ranges.iter().enumerate() {
        let next = ranges
            .get(at + 1)
            .map_or(values.len(), |following| following.start);
        values.copy_within(range.end..next, kept);
        kept += next - range.end;
    }
    values.truncate(kept);
    values
}

/// Where each chunk of pending ways starts in the ways' points, flattened in
/// push order.
struct ChunkLayout {
    /// One more entry than chunks, the last the point count.
    point_starts: Vec<usize>,
    point_count: usize,
    way_count: usize,
}

impl ChunkLayout {
    fn new(ways: &[WayChunk]) -> Self {
        let mut point_starts = Vec::with_capacity(ways.len() + 1);
        let mut total = 0;
        point_starts.push(0);
        for chunk in ways {
            total += chunk.points.len();
            point_starts.push(total);
        }
        Self {
            point_starts,
            point_count: total,
            way_count: ways.iter().map(|chunk| chunk.ways.len()).sum(),
        }
    }

    /// `values`, one a point, cut into the chunks' parts.
    fn split<'a, T>(&self, mut values: &'a mut [T]) -> Vec<&'a mut [T]> {
        self.point_starts
            .windows(2)
            .map(|bounds| {
                let (piece, rest) = std::mem::take(&mut values).split_at_mut(bounds[1] - bounds[0]);
                values = rest;
                piece
            })
            .collect()
    }

    fn chunk_points(&self, chunk: usize) -> Range<usize> {
        self.point_starts[chunk]..self.point_starts[chunk + 1]
    }
}

/// [`point_flags`] bits of a way point.
const FIRST_POINT: u8 = 1;
const LAST_POINT: u8 = 2;
/// On a way some motor mode may use.
const MOTOR_WAY_POINT: u8 = 4;
/// A barrier node with an effect: it closes a segment inside a way.
const BARRIER_POINT: u8 = 8;
/// Another way point shares its coordinate: a junction, which closes a
/// segment.
const SHARED_POINT: u8 = 16;
/// A junction of three or more motor road arms (a way's interior point is
/// two arms, an end one), where traffic controls are placed.
const MOTOR_JUNCTION_POINT: u8 = 32;
/// A visit (see [`VISIT_POINT`]) that is its coordinate's first: a node.
const NODE_POINT: u8 = 64;
/// Another way point may share its coordinate ([`SeenPoints`]); only while the
/// flags are made.
const MAYBE_SHARED_POINT: u8 = 128;
/// A point that starts or ends a segment, called a visit of its node.
const VISIT_POINT: u8 = FIRST_POINT | LAST_POINT | BARRIER_POINT | SHARED_POINT;

/// How many of `flags`' points start or end a segment.
fn visit_count(flags: &[u8]) -> usize {
    flags
        .iter()
        .filter(|&&flag| flag & VISIT_POINT != 0)
        .count()
}

/// Which coordinates came once and which again, by a hash of them, two bits a
/// slot: a coordinate that seems to come once does, so most way points (those
/// of a road's shape) need no sorting to be known as nobody else's.
struct SeenPoints {
    words: Vec<AtomicU64>,
    slot_bits: u32,
}

impl SeenPoints {
    fn new(point_count: usize) -> Self {
        // Four to eight slots a point.
        let slot_bits = (point_count.max(8) as u64 * 4)
            .next_power_of_two()
            .trailing_zeros();
        let mut words = Vec::new();
        words.resize_with(1 << (slot_bits - 5), AtomicU64::default);
        Self { words, slot_bits }
    }

    /// The word of `key`'s slot and the slot's first bit in it.
    fn slot(&self, key: u64) -> (&AtomicU64, u64) {
        let slot = key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (u64::BITS - self.slot_bits);
        (&self.words[(slot >> 5) as usize], 1 << (2 * (slot & 31)))
    }

    fn insert(&self, key: u64) {
        let (word, once) = self.slot(key);
        if word.load(Ordering::Relaxed) & once != 0
            || word.fetch_or(once, Ordering::Relaxed) & once != 0
        {
            word.fetch_or(once << 1, Ordering::Relaxed);
        }
    }

    fn came_again(&self, key: u64) -> bool {
        let (word, once) = self.slot(key);
        word.load(Ordering::Relaxed) & once << 1 != 0
    }
}

/// `values` for threads that each write their own places.
fn as_atomic_u8(values: &mut [u8]) -> &[AtomicU8] {
    // SAFETY: an `AtomicU8` has the size and alignment of a `u8`, and the
    // borrow is exclusive.
    unsafe { &*(std::ptr::from_mut(values) as *const [AtomicU8]) }
}

/// [`as_atomic_u8`] of `u32`s.
fn as_atomic_u32(values: &mut [u32]) -> &[AtomicU32] {
    const { assert!(align_of::<AtomicU32>() == align_of::<u32>()) };
    // SAFETY: an `AtomicU32` has the size and (asserted) alignment of a
    // `u32`, and the borrow is exclusive.
    unsafe { &*(std::ptr::from_mut(values) as *const [AtomicU32]) }
}

/// Flags every way point ([`FIRST_POINT`] … [`NODE_POINT`]). The coordinates
/// that may come more than once are sorted with their points: a run of more
/// than one is a shared coordinate, and its motor arms are summed. Each run's
/// points that start or end a segment are linked to the first of them, the
/// node: returns the flags and, for the other ones, the links, flattened in
/// push order.
fn point_flags(
    ways: &[WayChunk],
    layout: &ChunkLayout,
    templates: &[Template],
    barrier_nodes: &HashMap<i64, NodeBarrierTags>,
) -> (Vec<u8>, Vec<u32>) {
    let motor_templates = templates
        .par_iter()
        .map(|template| way_mode_mask(&template.way) & MOTOR_MODES != 0)
        .collect::<Vec<_>>();
    let closing_barriers = barrier_nodes
        .iter()
        .filter(|(_, tags)| barrier_node_applies(tags))
        .map(|(node_id, _)| *node_id)
        .collect::<FxHashSet<_>>();
    // Points are numbered with `u32`s from here on.
    u32::try_from(layout.point_count).expect("fewer than 2^32 way points");
    let mut flags = vec![0u8; layout.point_count];
    let seen = SeenPoints::new(layout.point_count);
    ways.par_iter()
        .zip(layout.split(&mut flags))
        .for_each(|(chunk, flags)| {
            for (way, points) in chunk.iter() {
                let (first, last) = (points.start, points.end - 1);
                if motor_templates[way.template as usize] {
                    flags[points].fill(MOTOR_WAY_POINT);
                }
                flags[first] |= FIRST_POINT;
                flags[last] |= LAST_POINT;
            }
            if !closing_barriers.is_empty() {
                for (at, node_id) in &chunk.source_node_ids {
                    if closing_barriers.contains(node_id) {
                        flags[*at as usize] |= BARRIER_POINT;
                    }
                }
            }
            for &point in &chunk.points {
                seen.insert(point_key(point));
            }
        });
    drop(motor_templates);

    // A visit nobody else's coordinate can be is a node.
    let maybe_shared = ways
        .par_iter()
        .zip(layout.split(&mut flags))
        .map(|(chunk, flags)| {
            let mut count = 0;
            for (&point, flag) in chunk.points.iter().zip(flags) {
                if seen.came_again(point_key(point)) {
                    *flag |= MAYBE_SHARED_POINT;
                    count += 1;
                } else if *flag & VISIT_POINT != 0 {
                    *flag |= NODE_POINT;
                }
            }
            count
        })
        .collect::<Vec<usize>>();
    drop(seen);
    let mut keyed = collect_by_chunks(&maybe_shared, |chunk| {
        let points = layout.chunk_points(chunk);
        let start = points.start as u32;
        ways[chunk]
            .points
            .iter()
            .zip(&flags[points])
            .enumerate()
            .filter(|(_, (_, flag))| **flag & MAYBE_SHARED_POINT != 0)
            .map(move |(at, (&point, _))| (point_key(point), start + at as u32))
    });
    wayfarer_package::sort::par_sort_unstable(&mut keyed);

    // Every point is in one run at most, so each flag and link is one
    // thread's: the atomics only let the runs write to scattered places.
    let mut links = vec![0u32; layout.point_count];
    {
        let (flags, links) = (as_atomic_u8(&mut flags), as_atomic_u32(&mut links));
        keyed
            .par_chunk_by(|left, right| left.0 == right.0)
            .for_each(|run| {
                let flag = |point: u32| flags[point as usize].load(Ordering::Relaxed);
                let shared = if run.len() > 1 {
                    let motor_arms = run
                        .iter()
                        .map(|&(_, point)| flag(point))
                        .filter(|flag| flag & MOTOR_WAY_POINT != 0)
                        .map(|flag| {
                            u32::from(flag & FIRST_POINT == 0) + u32::from(flag & LAST_POINT == 0)
                        })
                        .sum::<u32>();
                    if motor_arms >= 3 {
                        SHARED_POINT | MOTOR_JUNCTION_POINT
                    } else {
                        SHARED_POINT
                    }
                } else {
                    0
                };
                let mut first_visit = None;
                for &(_, point) in run {
                    let mut flag = (flag(point) | shared) & !MAYBE_SHARED_POINT;
                    if flag & VISIT_POINT != 0 {
                        match first_visit {
                            None => {
                                first_visit = Some(point);
                                flag |= NODE_POINT;
                            }
                            Some(first) => links[point as usize].store(first, Ordering::Relaxed),
                        }
                    }
                    flags[point as usize].store(flag, Ordering::Relaxed);
                }
            });
    }
    (flags, links)
}

/// A graph node before it is added: its first visit's position and the first
/// source node id its visits have.
struct NodeSeed {
    lat: f64,
    lng: f64,
    source_node_id: Option<i64>,
}

/// The graph's nodes, and the node of each visit (a way point that starts
/// or ends a segment), in push order.
struct NodeNumbering {
    nodes: Vec<NodeSeed>,
    visit_nodes: Vec<u32>,
}

/// A chunk's points with a flag of `wanted`, by their index in the chunk, with
/// their source node ids.
fn chunk_visits<'a>(
    chunk: &'a WayChunk,
    flags: &'a [u8],
    wanted: u8,
) -> impl Iterator<Item = (usize, Option<i64>)> + 'a {
    let mut sources = chunk.source_node_ids.iter().peekable();
    flags
        .iter()
        .enumerate()
        .filter(move |(_, flag)| **flag & wanted != 0)
        .map(move |(at, _)| {
            while sources
                .next_if(|&&(source_at, _)| (source_at as usize) < at)
                .is_some()
            {}
            let source_node_id = sources
                .next_if(|&&(source_at, _)| source_at as usize == at)
                .map(|&(_, node_id)| node_id);
            (at, source_node_id)
        })
}

/// Numbers the nodes in the order the ways first visit their coordinates
/// (a way's start, then each segment's end), as the serial loop did. The first
/// visits ([`NODE_POINT`]) are numbered in push order, chunk by chunk in
/// parallel from each chunk's count, and every other visit reads its first
/// visit's node through its link ([`point_flags`]). A node takes its first
/// visit's position and the smallest source node id its visits have.
fn number_nodes(
    ways: &[WayChunk],
    layout: &ChunkLayout,
    flags: &[u8],
    mut links: Vec<u32>,
) -> NodeNumbering {
    let chunk_flags = |chunk: usize| &flags[layout.chunk_points(chunk)];
    let count = |flag: u8| {
        (0..ways.len())
            .into_par_iter()
            .map(|chunk| {
                chunk_flags(chunk)
                    .iter()
                    .filter(|&&value| value & flag != 0)
                    .count()
            })
            .collect::<Vec<_>>()
    };
    let node_lens = count(NODE_POINT);
    let visit_lens = count(VISIT_POINT);
    let mut nodes = collect_by_chunks(&node_lens, |chunk| {
        chunk_visits(&ways[chunk], chunk_flags(chunk), NODE_POINT).map(
            move |(at, source_node_id)| {
                let (lat, lng) = ways[chunk].point(at);
                NodeSeed {
                    lat,
                    lng,
                    source_node_id,
                }
            },
        )
    });
    u32::try_from(nodes.len()).expect("fewer than 2^32 graph nodes");

    // A node's own link becomes its number.
    let mut next_node = 0u32;
    let first_nodes = node_lens
        .iter()
        .map(|&len| {
            let first = next_node;
            next_node += len as u32;
            first
        })
        .collect::<Vec<_>>();
    layout
        .split(&mut links)
        .into_par_iter()
        .zip(first_nodes)
        .enumerate()
        .for_each(|(chunk, (links, mut node))| {
            for (link, flag) in links.iter_mut().zip(chunk_flags(chunk)) {
                if flag & NODE_POINT != 0 {
                    *link = node;
                    node += 1;
                }
            }
        });
    let node_of = |point: usize| {
        if flags[point] & NODE_POINT != 0 {
            links[point]
        } else {
            links[links[point] as usize]
        }
    };
    let visit_nodes = collect_by_chunks(&visit_lens, |chunk| {
        layout
            .chunk_points(chunk)
            .filter(|&point| flags[point] & VISIT_POINT != 0)
            .map(node_of)
    });

    // A node takes the smallest source node id any of its visits has, so it
    // does not depend on which way reached the position first.
    let smaller_sources = (0..ways.len())
        .into_par_iter()
        .flat_map_iter(|chunk| {
            let start = layout.point_starts[chunk];
            let nodes = &nodes;
            ways[chunk]
                .source_node_ids
                .iter()
                .map(move |&(at, source_node_id)| (start + at as usize, source_node_id))
                .filter(|&(point, _)| flags[point] & (VISIT_POINT | NODE_POINT) != 0)
                .filter_map(move |(point, source_node_id)| {
                    let node = node_of(point);
                    nodes[node as usize]
                        .source_node_id
                        .is_none_or(|current| source_node_id < current)
                        .then_some((node, source_node_id))
                })
        })
        .collect::<Vec<_>>();
    for (node, source_node_id) in smaller_sources {
        let current = &mut nodes[node as usize].source_node_id;
        if current.is_none_or(|current| source_node_id < current) {
            *current = Some(source_node_id);
        }
    }
    NodeNumbering { nodes, visit_nodes }
}

/// The items `items(chunk)` yields for each chunk, chunk after chunk,
/// collected in parallel into one vector allocated at its size: `chunk_lens`
/// holds how many each chunk yields.
fn collect_by_chunks<T, I>(chunk_lens: &[usize], items: impl Fn(usize) -> I + Sync) -> Vec<T>
where
    T: Send,
    I: Iterator<Item = T>,
{
    let len = chunk_lens.iter().sum();
    let mut out = Vec::with_capacity(len);
    let mut pieces = Vec::with_capacity(chunk_lens.len());
    let mut rest = &mut out.spare_capacity_mut()[..len];
    for &chunk_len in chunk_lens {
        let (piece, tail) = std::mem::take(&mut rest).split_at_mut(chunk_len);
        pieces.push(piece);
        rest = tail;
    }
    pieces
        .into_par_iter()
        .enumerate()
        .for_each(|(chunk, piece)| {
            let mut written = 0;
            for item in items(chunk) {
                piece[written].write(item);
                written += 1;
            }
            assert_eq!(written, piece.len(), "a chunk yields what it counted");
        });
    // SAFETY: each chunk wrote every slot of its piece (asserted above), and
    // the pieces tile the first `len` slots.
    unsafe { out.set_len(len) };
    out
}

/// Everything a segment's shared info and edges take from its way's
/// attributes, derived once per template.
struct SegmentTemplate {
    /// The shared info of each segment, but its id, way id and geometry.
    info: SharedEdgeInfo,
    osm_forward_mode_mask: ModeMask,
    osm_reverse_mode_mask: ModeMask,
    physical_forward: bool,
    physical_backward: bool,
    road_factor: f32,
    hierarchy_tier: Option<RoadHierarchyTier>,
    pedestrian_area: bool,
}

impl SegmentTemplate {
    fn new(way: &RoutableWay, country_code: Option<&str>) -> Self {
        let road_factor = road_surface_factor(way);
        let (osm_forward_mode_mask, osm_reverse_mode_mask) = derive_osm_mode_masks_from_way(way);
        // Vehicles legally denied on a drivable way: its vehicle
        // directions get edges anyway (SAR only where no mode is left).
        let vehicle_denied = vehicle_legally_denied(
            way.is_ferry,
            way.highway.as_deref(),
            osm_forward_mode_mask | osm_reverse_mode_mask,
        );
        // Paths R5 can open (footways, cycleways, …: not steps) are
        // physically drivable in the directions their one-way allows,
        // also where no mode may legally use that direction.
        let physical = vehicle_denied
            || (path_physically_drivable(way.is_ferry, way.highway.as_deref())
                && mobility_mode_mask_from_osm(osm_forward_mode_mask | osm_reverse_mode_mask)
                    & MobilityMode::WHEELED
                    == 0);
        let legal_reason = LegalReason::from_tags(
            way.access.as_deref(),
            way.vehicle.as_deref(),
            way.motor_vehicle.as_deref(),
            way.motorcar.as_deref(),
            &[],
            vehicle_denied,
        )
        .0;
        let hierarchy_tier = Some(base_hierarchy_tier(way.road_type));
        let maxspeed_kph = parse_maxspeed_kph_with_country(way.maxspeed.as_deref(), country_code);
        let inferred_speed_kph = infer_speed_kph_for_facts(
            way.road_type,
            maxspeed_kph,
            way.surface.as_deref(),
            way.tracktype.as_deref(),
            way.smoothness.as_deref(),
            way.has_ford,
        );
        let info = SharedEdgeInfo {
            // Set per segment.
            shared_edge_info_id: 0,
            // Set per way.
            osm_way_id: 0,
            road_type: way.road_type,
            geometry: Vec::new(),
            directional_access: way.directional_access,
            highway: way.highway.clone(),
            name: way.name.clone(),
            ref_name: way.ref_name.clone(),
            route_refs: Vec::new(),
            access: way.access.clone(),
            service: way.service.clone(),
            surface: way.surface.clone(),
            tracktype: way.tracktype.clone(),
            smoothness: way.smoothness.clone(),
            maxspeed_kph,
            maxspeed_forward_kph: parse_maxspeed_kph_with_country(
                way.maxspeed_forward.as_deref(),
                country_code,
            ),
            maxspeed_backward_kph: parse_maxspeed_kph_with_country(
                way.maxspeed_backward.as_deref(),
                country_code,
            ),
            hgv_maxspeed_kph: parse_maxspeed_kph_with_country(
                way.maxspeed_hgv.as_deref(),
                country_code,
            ),
            max_height_cm: parse_length_cm(way.maxheight.as_deref()),
            max_width_cm: parse_length_cm(way.maxwidth.as_deref()),
            physical_width_cm: parse_length_cm(way.width.as_deref()),
            max_weight_kg: parse_mass_kg(way.maxweight.as_deref()),
            max_axle_load_kg: parse_mass_kg(way.maxaxleload.as_deref()),
            incline_percent: parse_incline_percent(way.incline.as_deref()),
            is_4wd_only: way.is_4wd_only,
            is_motorroad: oneway_value_is_yes(way.motorroad.as_deref()),
            is_lit: way.is_lit,
            sac_scale: way.sac_scale.clone(),
            mtb_scale: way.mtb_scale.clone(),
            trail_visibility: way.trail_visibility.clone(),
            sidewalk: way.sidewalk.clone(),
            crossing: way.crossing.clone(),
            lane_count: parse_lane_count(way.lanes.as_deref()),
            lanes: way.lanes.clone(),
            turn_lanes: None,
            turn_lanes_forward: None,
            turn_lanes_backward: None,
            lane_connectivity_available: false,
            speed_source: Some(speed_source_for_values(maxspeed_kph)),
            free_flow_speed_kph: Some(inferred_speed_kph as f32),
            constrained_speed_kph: Some(constrained_speed_kph(inferred_speed_kph)),
            admin_country_id: None,
            admin_region_id: None,
            timezone_id: None,
            conditional_restrictions: way
                .conditional_restrictions
                .iter()
                .map(|value| value.to_string())
                .collect(),
            layer: parse_layer(way.layer.as_deref()),
            level: way.level.clone(),
            destination: way.destination.clone(),
            destination_ref: way.destination_ref.clone(),
            destination_street: way.destination_street.clone(),
            junction_ref: way.junction_ref.clone(),
            is_toll: way.is_toll,
            is_ferry: way.is_ferry,
            has_gate: way.has_gate,
            is_access_restricted: way.is_access_restricted,
            is_link: way.is_link,
            is_roundabout: way.is_roundabout,
            is_bridge: way.has_bridge,
            is_tunnel: way.has_tunnel,
            has_ford: way.has_ford,
            is_service_like: way.service.is_some()
                || matches!(way.highway.as_deref(), Some("service")),
            is_destination_only: way.is_destination_only,
            osm_forward_mode_mask,
            osm_reverse_mode_mask,
            hierarchy_tier,
            legal_reason,
            // From the way's facts and relations, which the compile applies
            // to the graph's shared infos after the build.
            bicycle_network: 0,
            cycle_lane_forward: CycleLane::None,
            cycle_lane_backward: CycleLane::None,
            has_shoulder_forward: false,
            has_shoulder_backward: false,
            bicycle_use_sidepath: false,
            bicycle_dismount: false,
            max_length_cm: None,
            hgv: None,
            hazmat_denied: 0,
            hov: None,
            is_indoor: false,
            is_toll_cash_only: false,
            lane_connectivity: Vec::new(),
        };
        Self {
            info,
            osm_forward_mode_mask,
            osm_reverse_mode_mask,
            physical_forward: physical && way.directional_access.allows_forward(),
            physical_backward: physical && way.directional_access.allows_backward(),
            road_factor,
            hierarchy_tier,
            pedestrian_area: is_pedestrian_area(way),
        }
    }
}

impl SegmentTemplate {
    /// The directed edges each segment of a way of this template adds.
    fn edges_per_segment(&self) -> usize {
        usize::from(self.osm_forward_mode_mask != 0 || self.physical_forward)
            + usize::from(self.osm_reverse_mode_mask != 0 || self.physical_backward)
    }
}

/// One segment of a way, planned: its nodes, its first and last point in its
/// chunk, its length and its end controls.
struct SegmentPlan {
    start_node: u32,
    end_node: u32,
    start: usize,
    end: usize,
    distance: f64,
    forward_control: TrafficControl,
    backward_control: TrafficControl,
}

/// Where a run of ways starts: its first point and visit among all ways',
/// and the ids of its first shared info and edge.
#[derive(Debug, Clone, Copy)]
struct SegmentIds {
    point: usize,
    visit: usize,
    info: u64,
    edge: u64,
}

/// Ways are planned into a [`SegmentBatch`] this many at a time.
const SEGMENT_BATCH_WAYS: usize = 256;

/// A pedestrian area's way, for its plaza: its way id, template and points.
type PlazaWay = (i64, u32, Vec<(f64, f64)>);

/// A run of ways' segments, ready to append to the graph: their shared infos
/// (keyed by template) and directed edges, the templates in the order the
/// infos first use them, and their report counts.
#[derive(Default)]
struct SegmentBatch {
    infos: SharedInfoBatch,
    edges: EdgeBatch,
    first_uses: Vec<u32>,
    /// The pedestrian areas' ways, in order.
    plazas: Vec<PlazaWay>,
    traffic_controlled_edges: usize,
    sar_only_edges: usize,
    zero_access_edges: usize,
    /// How many edges have each (OSM, mobility) mode mask pair, in the order
    /// the pairs come.
    access_masks: Vec<(ModeMask, ModeMask, usize)>,
}

impl SegmentBatch {
    fn count_access_mask(&mut self, osm_mode_mask: ModeMask, mobility_mode_mask: ModeMask) {
        count_access_mask(&mut self.access_masks, osm_mode_mask, mobility_mode_mask, 1);
    }
}

/// Adds `count` to the (OSM, mobility) pair's entry of `access_masks`, which
/// lists the pairs in the order they come.
fn count_access_mask(
    access_masks: &mut Vec<(ModeMask, ModeMask, usize)>,
    osm_mode_mask: ModeMask,
    mobility_mode_mask: ModeMask,
    count: usize,
) {
    match access_masks
        .iter_mut()
        .find(|(osm, mobility, _)| (*osm, *mobility) == (osm_mode_mask, mobility_mode_mask))
    {
        Some((_, _, total)) => *total += count,
        None => access_masks.push((osm_mode_mask, mobility_mode_mask, count)),
    }
}

/// Splits ways into segments and builds their shared infos and edges,
/// independently of every other way.
struct SegmentPlanner<'a> {
    flags: &'a [u8],
    visit_nodes: &'a [u32],
    /// Node positions, when a segment can't continue from its way's own
    /// point (see `finish_with_report`).
    node_positions: Option<&'a [(f64, f64)]>,
    controls: &'a TrafficControls<'a>,
    templates: &'a [Template],
    segment_templates: &'a [SegmentTemplate],
}

impl SegmentPlanner<'_> {
    /// The chunk's segments, in batches of consecutive ways built in
    /// parallel, in order: the chunk starts at `first`.
    fn plan(&self, chunk: &WayChunk, first: SegmentIds) -> Vec<SegmentBatch> {
        // Where each batch's ways start.
        let mut starts = Vec::with_capacity(chunk.ways.len().div_ceil(SEGMENT_BATCH_WAYS));
        let mut at = first;
        for (index, (way, points)) in chunk.iter().enumerate() {
            if index % SEGMENT_BATCH_WAYS == 0 {
                starts.push(at);
            }
            let visits =
                visit_count(&self.flags[first.point + points.start..first.point + points.end]);
            let segments = visits - 1;
            at.point += points.len();
            at.visit += visits;
            at.info += segments as u64;
            at.edge += (segments
                * self.segment_templates[way.template as usize].edges_per_segment())
                as u64;
        }
        chunk
            .ways
            .par_chunks(SEGMENT_BATCH_WAYS)
            .zip(starts)
            .map(|(ways, start)| self.batch(chunk, ways, first.point, start))
            .collect()
    }

    /// The segments of `ways`, consecutive ones of `chunk` (whose points start
    /// at `chunk_point`), starting at `start`.
    fn batch(
        &self,
        chunk: &WayChunk,
        ways: &[PendingWay],
        chunk_point: usize,
        start: SegmentIds,
    ) -> SegmentBatch {
        let mut batch = SegmentBatch::default();
        let mut used = FxHashSet::default();
        let SegmentIds {
            point,
            mut visit,
            info: mut next_info,
            edge: mut next_edge,
        } = start;
        let mut points_start = point - chunk_point;
        let (mut segments, mut scratch) = (Vec::new(), PlanScratch::default());
        for pending in ways {
            let points = points_start..pending.points_end as usize;
            points_start = points.end;
            if self.segment_templates[pending.template as usize].pedestrian_area {
                batch.plazas.push((
                    pending.osm_way_id,
                    pending.template,
                    points.clone().map(|at| chunk.point(at)).collect(),
                ));
            }
            self.plan_way(
                chunk,
                points,
                chunk_point,
                &self.visit_nodes[visit..],
                &mut segments,
                &mut scratch,
            );
            visit += segments.len() + 1;
            if segments.is_empty() {
                continue;
            }
            if used.insert(pending.template) {
                batch.first_uses.push(pending.template);
            }
            let way = &self.templates[pending.template as usize].way;
            let template = &self.segment_templates[pending.template as usize];
            let osm_forward_mode_mask = template.osm_forward_mode_mask;
            let osm_reverse_mode_mask = template.osm_reverse_mode_mask;
            let base_cost_factor = way.road_type.cost_factor();
            for (segment_index, segment) in segments.iter().enumerate() {
                let (start_node_idx, end_node_idx) = (
                    NodeIndex::new(segment.start_node as usize),
                    NodeIndex::new(segment.end_node as usize),
                );
                let distance = segment.distance;
                let (forward_control, backward_control) =
                    (segment.forward_control, segment.backward_control);
                let segment_index = segment_index as u32;
                batch.traffic_controlled_edges += usize::from(
                    osm_forward_mode_mask != 0 && forward_control != TrafficControl::None,
                ) + usize::from(
                    osm_reverse_mode_mask != 0 && backward_control != TrafficControl::None,
                );
                let shared_edge_info_id = next_info;
                next_info += 1;
                let info_index = match self.node_positions {
                    None => batch.infos.push_fixed(
                        shared_edge_info_id,
                        pending.osm_way_id,
                        &chunk.points[segment.start..=segment.end],
                        pending.template,
                    ),
                    Some(_) => {
                        let points = self.segment_points(chunk, segment, segment_index > 0);
                        batch.infos.push(
                            shared_edge_info_id,
                            pending.osm_way_id,
                            &points,
                            pending.template,
                        )
                    }
                };
                if !pending.source_lineage_ids.is_empty() {
                    batch
                        .infos
                        .set_source_lineage_ids(info_index, &pending.source_lineage_ids);
                }
                if let Some(coverage_id) = &way.coverage_id {
                    batch
                        .infos
                        .set_coverage_id(info_index, Arc::clone(coverage_id));
                }

                for (allowed, osm_mode_mask, from, to, direction, end_control) in [
                    (
                        osm_forward_mode_mask != 0 || template.physical_forward,
                        osm_forward_mode_mask,
                        start_node_idx,
                        end_node_idx,
                        TraversalDirection::Forward,
                        forward_control,
                    ),
                    (
                        osm_reverse_mode_mask != 0 || template.physical_backward,
                        osm_reverse_mode_mask,
                        end_node_idx,
                        start_node_idx,
                        TraversalDirection::Backward,
                        backward_control,
                    ),
                ] {
                    if !allowed {
                        continue;
                    }
                    let edge_id = next_edge;
                    next_edge += 1;
                    let mobility_mode_mask =
                        edge_mobility_mode_mask(osm_mode_mask, &template.info, direction);
                    batch.edges.push(
                        from,
                        to,
                        BuiltEdge {
                            edge_id,
                            shared_edge_info_id,
                            distance_m: distance as f32,
                            base_cost: distance as f32 * base_cost_factor * template.road_factor,
                            mobility_mode_mask,
                            osm_forward_mode_mask,
                            osm_reverse_mode_mask,
                            hierarchy_tier: template.hierarchy_tier,
                            traversal_direction: direction,
                            segment_index,
                            end_control,
                        },
                    );
                    if osm_mode_mask == 0 {
                        batch.sar_only_edges += 1;
                    } else {
                        batch.count_access_mask(osm_mode_mask, mobility_mode_mask);
                        if mobility_mode_mask == 0 {
                            batch.zero_access_edges += 1;
                        }
                    }
                }
            }
        }
        batch
    }

    /// The segment's points when some way point is exact: the way's own, but
    /// for the first of a segment that `continues` another, which is its
    /// node's.
    fn segment_points(
        &self,
        chunk: &WayChunk,
        segment: &SegmentPlan,
        continues: bool,
    ) -> Vec<(f64, f64)> {
        let mut points = (segment.start..=segment.end)
            .map(|at| chunk.point(at))
            .collect::<Vec<_>>();
        if let Some(positions) = self.node_positions
            && continues
        {
            points[0] = positions[segment.start_node as usize];
        }
        points
    }

    /// Plans the segments of the way with the given `points` of `chunk`, whose
    /// points start at `chunk_point`, and `visit_nodes` into `segments`
    /// (cleared first).
    fn plan_way(
        &self,
        chunk: &WayChunk,
        points: Range<usize>,
        chunk_point: usize,
        visit_nodes: &[u32],
        segments: &mut Vec<SegmentPlan>,
        scratch: &mut PlanScratch,
    ) {
        segments.clear();
        let flag = |at: usize| self.flags[chunk_point + at];
        let mut start = points.start;
        let mut previous = LengthPoint::new(chunk.point(start));
        let mut distance = 0.0;
        // Whether a traffic control may be at one of the segment's points.
        let mut controlled = self.controls.may_have(chunk.points[start]);
        for at in points.start + 1..points.end {
            // The segment's length is its steps' sum in order, as
            // `calculate_path_distance` adds them.
            let point = LengthPoint::new(chunk.point(at));
            distance += previous.distance_to(&point);
            previous = point;
            let control_here = self.controls.may_have(chunk.points[at]);
            controlled |= control_here;
            // A shared point (a junction), a barrier with an effect, or the
            // way's end closes a segment.
            if flag(at) & VISIT_POINT == 0 {
                continue;
            }
            let mut segment = SegmentPlan {
                start_node: visit_nodes[segments.len()],
                end_node: visit_nodes[segments.len() + 1],
                start,
                end: at,
                distance,
                forward_control: TrafficControl::None,
                backward_control: TrafficControl::None,
            };
            if controlled {
                let PlanScratch { points, steps } = scratch;
                points.clear();
                points.extend(self.segment_points(chunk, &segment, !segments.is_empty()));
                steps.clear();
                steps.extend(points.windows(2).map(calculate_path_distance));
                (segment.forward_control, segment.backward_control) = segment_end_controls(
                    points,
                    steps,
                    distance,
                    self.controls.points,
                    flag(start) & MOTOR_JUNCTION_POINT != 0,
                    flag(at) & MOTOR_JUNCTION_POINT != 0,
                );
            }
            if let Some(positions) = self.node_positions {
                previous = LengthPoint::new(positions[segment.end_node as usize]);
            }
            segments.push(segment);
            start = at;
            distance = 0.0;
            controlled = control_here;
        }
    }
}

/// Buffers [`SegmentPlanner::plan_way`] reuses from way to way.
#[derive(Default)]
struct PlanScratch {
    points: Vec<(f64, f64)>,
    /// The length of each step between the points.
    steps: Vec<f64>,
}

/// The traffic controls by position, with a bit per hash of a position that
/// has one: nearly every way point has none, which a bit tells.
struct TrafficControls<'a> {
    points: &'a FxHashMap<(i32, i32), TrafficControlPoint>,
    present: Vec<u64>,
    slot_bits: u32,
}

impl<'a> TrafficControls<'a> {
    fn new(points: &'a FxHashMap<(i32, i32), TrafficControlPoint>) -> Self {
        let slot_bits = (points.len().max(4) as u64 * 16)
            .next_power_of_two()
            .trailing_zeros();
        let mut controls = Self {
            points,
            present: vec![0; 1 << (slot_bits - 6)],
            slot_bits,
        };
        for &position in points.keys() {
            let slot = controls.slot(position);
            controls.present[slot / 64] |= 1 << (slot % 64);
        }
        controls
    }

    fn slot(&self, position: (i32, i32)) -> usize {
        (point_key(position).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (u64::BITS - self.slot_bits))
            as usize
    }

    fn may_have(&self, position: (i32, i32)) -> bool {
        let slot = self.slot(position);
        self.present[slot / 64] >> (slot % 64) & 1 != 0
    }
}

/// Appends planned segments to the graph, in push order: their shared
/// infos (classes interned as they come), their directed edges and their
/// counts.
struct SegmentEmitter<'a> {
    templates: &'a [Template],
    segment_templates: &'a [SegmentTemplate],
    /// Each template's shared-info class, once a segment of it has been
    /// added ([`u32::MAX`] before): interned the first time, so the classes
    /// are numbered in the order segments first use them.
    template_classes: Vec<u32>,
    /// How many directed edges have each (OSM, mobility) mode mask pair, in
    /// the order the pairs come: added to the report at the end.
    access_masks: Vec<(ModeMask, ModeMask, usize)>,
    plaza_accumulators: HashMap<i64, PlazaAccumulator>,
}

impl SegmentEmitter<'_> {
    fn emit(
        &mut self,
        batches: Vec<SegmentBatch>,
        graph: &mut RoadGraph,
        report: &mut RoadGraphBuildReport,
    ) {
        for batch in batches {
            for (osm_way_id, template, points) in batch.plazas {
                let way = &self.templates[template as usize].way;
                self.plaza_accumulators
                    .entry(osm_way_id)
                    .or_insert_with(|| PlazaAccumulator {
                        highway: way.highway.as_deref().map(str::to_string),
                        surface: way.surface.clone(),
                        allow_bicycle: plaza_allows_bicycle(way),
                        segments: Vec::new(),
                    })
                    .segments
                    .push(points);
            }
            for &template in &batch.first_uses {
                let class = &mut self.template_classes[template as usize];
                if *class == u32::MAX {
                    *class = graph
                        .shared_edge_infos
                        .intern(self.segment_templates[template as usize].info.clone());
                }
            }
            let infos = batch.infos.len();
            let template_classes = &self.template_classes;
            graph
                .shared_edge_infos
                .append(batch.infos, |template| template_classes[template as usize]);
            graph.graph.append_edges(&batch.edges);
            report.created_shared_segment_count += infos;
            report.created_directed_edge_count += batch.edges.len();
            report.traffic_controlled_edge_count += batch.traffic_controlled_edges;
            report.sar_only_edge_count += batch.sar_only_edges;
            report.zero_access_edge_count += batch.zero_access_edges;
            for (osm_mode_mask, mobility_mode_mask, count) in batch.access_masks {
                count_access_mask(
                    &mut self.access_masks,
                    osm_mode_mask,
                    mobility_mode_mask,
                    count,
                );
            }
        }
    }
}

/// The graph's nodes at the plazas' ring points, by position: the lookups
/// [`synthesize_pedestrian_plazas`] makes.
fn plaza_node_map(
    graph: &RoadGraph,
    plaza_accumulators: &HashMap<i64, PlazaAccumulator>,
) -> FxHashMap<(i32, i32), NodeIndex> {
    let keys = plaza_accumulators
        .values()
        .flat_map(|accumulator| accumulator.segments.iter().flatten())
        .map(|&(lat, lng)| (to_fixed(lat), to_fixed(lng)))
        .collect::<FxHashSet<_>>();
    if keys.is_empty() {
        return FxHashMap::default();
    }
    (0..graph.graph.node_count())
        .into_par_iter()
        .filter_map(|index| {
            let (lat, lng) = graph.graph.node_lat_lng(index);
            let key = (to_fixed(lat), to_fixed(lng));
            keys.contains(&key).then_some((key, NodeIndex::new(index)))
        })
        .collect()
}

/// The controls a vehicle meets on one segment before leaving it, (forward,
/// backward): see [`RoadGraphBuilder::set_traffic_control_points`].
/// `steps` are the lengths between consecutive `points` and `length_m` their
/// sum in order. `start_junction` and `end_junction` tell whether the
/// segment's ends are junctions of motor roads.
fn segment_end_controls(
    points: &[(f64, f64)],
    steps: &[f64],
    length_m: f64,
    controls: &FxHashMap<(i32, i32), TrafficControlPoint>,
    start_junction: bool,
    end_junction: bool,
) -> (TrafficControl, TrafficControl) {
    use TrafficControlDirection as D;
    let last = points.len() - 1;
    let control_at = |index: usize| {
        let (lat, lng) = points[index];
        controls.get(&(to_fixed(lat), to_fixed(lng)))
    };
    let signalled_node = |index: usize| {
        control_at(index).is_some_and(|point| point.control == TrafficControl::TrafficSignals)
    };
    // An edge inside one signalised junction is not signalled again.
    let internal =
        length_m <= JUNCTION_CONTROL_RANGE_M && signalled_node(0) && signalled_node(last);
    let (mut forward, mut backward) = (TrafficControl::None, TrafficControl::None);
    if let Some(point) = control_at(last)
        && point.direction != D::Backward
        && !internal
    {
        forward = forward.max(point.control);
    }
    if let Some(point) = control_at(0)
        && point.direction != D::Forward
        && !internal
    {
        backward = backward.max(point.control);
    }
    let mut along_m = 0.0;
    for index in 1..last {
        along_m += steps[index - 1];
        let Some(point) = control_at(index) else {
            continue;
        };
        let near_start = start_junction && along_m <= JUNCTION_CONTROL_RANGE_M;
        let near_end = end_junction && length_m - along_m <= JUNCTION_CONTROL_RANGE_M;
        let (to_end, to_start) = match point.direction {
            D::Forward => (true, false),
            D::Backward => (false, true),
            D::Both => match (near_start, near_end) {
                (true, false) => (false, true),
                (false, true) => (true, false),
                (true, true) => (length_m - along_m <= along_m, along_m <= length_m - along_m),
                (false, false) => (true, true),
            },
        };
        if to_end {
            forward = forward.max(point.control);
        }
        if to_start {
            backward = backward.max(point.control);
        }
    }
    (forward, backward)
}

/// A hash of the attributes pushed ways are most often told apart by. Equal
/// attributes hash equally; the full comparison is `RoutableWay`'s `==`.
fn way_attrs_hash(way: &RoutableWay) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    (way.road_type as u8, way.directional_access as u8).hash(&mut hasher);
    for value in [
        &way.highway,
        &way.name,
        &way.ref_name,
        &way.access,
        &way.service,
        &way.surface,
        &way.maxspeed,
        &way.foot,
        &way.bicycle,
        &way.lanes,
        &way.layer,
        &way.coverage_id,
    ] {
        value.as_deref().hash(&mut hasher);
    }
    (
        way.is_roundabout,
        way.is_link,
        way.has_bridge,
        way.has_tunnel,
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// The modes OSM tagging allows on `way`, before any direction.
fn way_mode_mask(way: &RoutableWay) -> ModeMask {
    derive_osm_mode_mask(
        way.highway.as_deref(),
        way.access.as_deref(),
        way.vehicle.as_deref(),
        way.motor_vehicle.as_deref(),
        way.motorcar.as_deref(),
        way.bicycle.as_deref(),
        way.foot.as_deref(),
        way.motorroad.as_deref(),
    )
}

/// A fixed-point coordinate as one sortable key.
fn point_key((lat, lng): (i32, i32)) -> u64 {
    (u64::from(lat as u32) << 32) | u64::from(lng as u32)
}
