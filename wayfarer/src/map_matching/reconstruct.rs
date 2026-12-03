//! Reconstructing matches from the decoded trace: sub-paths, their shapes
//! and edge sequences.

use super::{Candidate, Link, MapMatchSubPath, MatchedTraceSample, NO_STATE, State, Step};
use crate::package::SearchGraph;
use crate::types::{CorrelationScoreBreakdown, GeoPoint};

/// The decoded trace, for reconstructing matches.
pub(super) struct Trace<'a, 'g> {
    pub(super) g: SearchGraph<'g>,
    pub(super) steps: &'a [Step],
    pub(super) candidates: &'a [Candidate],
    pub(super) states: &'a [State],
    pub(super) pool: &'a [u32],
}

pub(super) struct Assembled {
    pub(super) samples: Vec<MatchedTraceSample>,
    pub(super) sub_paths: Vec<MapMatchSubPath>,
    /// Each sub-path's traversed pieces `(edge, from, to)`, parallel to its
    /// `edge_ids`.
    pub(super) pieces: Vec<Vec<(u32, f64, f64)>>,
    pub(super) edge_ids: Vec<u64>,
}

impl Trace<'_, '_> {
    /// The match ending at candidate `terminal`: its samples and sub-paths,
    /// with each sample's edge index and observed speed when
    /// `with_attributes`.
    pub(super) fn assemble(
        &self,
        terminal: usize,
        with_geometry: bool,
        with_attributes: bool,
    ) -> Assembled {
        let mut path = Vec::new();
        let mut current = terminal as u32;
        while current != NO_STATE {
            path.push(current as usize);
            current = self.states[current as usize].back;
        }
        path.reverse();

        let mut samples = Vec::with_capacity(path.len());
        let mut sub_paths = Vec::new();
        let mut pieces = Vec::new();
        let mut builder: Option<SubPathBuilder<'_>> = None;
        for index in path {
            let state = &self.states[index];
            let candidate = &self.candidates[index];
            let step = &self.steps[candidate.step];
            match (state.link, builder.as_mut()) {
                (Link::Transition, Some(builder)) => builder.follow(
                    &self.pool[state.path.start as usize..state.path.end as usize],
                    state.start_fraction,
                    candidate.fraction,
                    step.sample_index,
                ),
                (link, _) => {
                    if let Some(done) = builder.take() {
                        let (sub_path, spans) = done.finish();
                        sub_paths.push(sub_path);
                        pieces.push(spans);
                    }
                    let reason = match link {
                        Link::Break(reason) => Some(reason),
                        _ => None,
                    };
                    builder = Some(SubPathBuilder::new(
                        self.g,
                        candidate,
                        step.sample_index,
                        reason,
                        with_geometry,
                    ));
                }
            }
            let mut sample = self.matched_sample(candidate, step, sub_paths.len());
            if with_attributes && let Some(builder) = builder.as_mut() {
                sample.edge_index = builder.edges.len().checked_sub(1);
                sample.observed_speed_mps = builder.observed_speed_mps(step.sampled_at_ms);
            }
            samples.push(sample);
        }
        if let Some(done) = builder {
            let (sub_path, spans) = done.finish();
            sub_paths.push(sub_path);
            pieces.push(spans);
        }
        let edge_ids = compact_edge_sequence(
            sub_paths
                .iter()
                .flat_map(|sub_path| sub_path.edge_ids.iter().copied()),
        );
        Assembled {
            samples,
            sub_paths,
            pieces,
            edge_ids,
        }
    }

    fn matched_sample(
        &self,
        candidate: &Candidate,
        step: &Step,
        sub_path_index: usize,
    ) -> MatchedTraceSample {
        let distance_score = (-candidate.distance_cost).exp();
        let heading_score = (-candidate.heading_cost).exp();
        let total_score = distance_score * heading_score;
        let max_distance_m = f64::from(step.max_distance_m).max(f64::EPSILON);
        MatchedTraceSample {
            sample_index: step.sample_index,
            raw_position: step.position,
            matched_edge_id: self.g.edge_id(candidate.edge as usize),
            snapped_position: candidate.point,
            distance_meters: candidate.distance_m,
            heading_delta_degrees: candidate.heading_delta_deg,
            confidence: (1.0 - candidate.distance_m / max_distance_m).clamp(0.0, 1.0),
            score: total_score,
            score_breakdown: CorrelationScoreBreakdown {
                distance_score,
                heading_score,
                total_score,
                ..CorrelationScoreBreakdown::default()
            },
            sub_path_index,
            fraction_along_edge: candidate.fraction,
            edge_index: None,
            observed_speed_mps: None,
        }
    }
}

/// Builds one sub-path from its first candidate and the transitions after.
struct SubPathBuilder<'g> {
    g: SearchGraph<'g>,
    with_geometry: bool,
    edges: Vec<u32>,
    /// The traversed fractions of each of `edges`.
    spans: Vec<(f64, f64)>,
    /// The furthest fraction reached on the last edge (jitter backwards
    /// along it does not move the path).
    cursor: f64,
    /// The path distance and timestamp of the last matched sample.
    last_fix: (f64, Option<i64>),
    geometry: Vec<GeoPoint>,
    distance_m: f64,
    shape: Vec<GeoPoint>,
    first_sample_index: usize,
    last_sample_index: usize,
    matched_sample_count: usize,
    break_reason: Option<&'static str>,
}

impl<'g> SubPathBuilder<'g> {
    fn new(
        g: SearchGraph<'g>,
        candidate: &Candidate,
        sample_index: usize,
        break_reason: Option<&'static str>,
        with_geometry: bool,
    ) -> Self {
        Self {
            g,
            with_geometry,
            edges: vec![candidate.edge],
            spans: vec![(candidate.fraction, candidate.fraction)],
            cursor: candidate.fraction,
            last_fix: (0.0, None),
            geometry: if with_geometry {
                vec![candidate.point]
            } else {
                Vec::new()
            },
            distance_m: 0.0,
            shape: Vec::new(),
            first_sample_index: sample_index,
            last_sample_index: sample_index,
            matched_sample_count: 1,
            break_reason,
        }
    }

    fn follow(
        &mut self,
        edges: &[u32],
        start_fraction: f64,
        end_fraction: f64,
        sample_index: usize,
    ) {
        let last = edges.len().saturating_sub(1);
        for (at, edge) in edges.iter().enumerate() {
            let from = if at == 0 { start_fraction } else { 0.0 };
            let to = if at == last { end_fraction } else { 1.0 };
            self.piece(*edge, from, to);
        }
        self.last_sample_index = sample_index;
        self.matched_sample_count += 1;
    }

    fn piece(&mut self, edge: u32, from: f64, to: f64) {
        let from = if self.edges.last() == Some(&edge) {
            from.max(self.cursor)
        } else {
            self.edges.push(edge);
            self.spans.push((from, from));
            self.cursor = from;
            from
        };
        if to <= from {
            return;
        }
        self.distance_m += (to - from) * f64::from(self.g.edge_length[edge as usize]);
        self.cursor = to;
        if let Some(span) = self.spans.last_mut() {
            span.1 = to;
        }
        if self.with_geometry {
            self.g.edge_shape(edge, &mut self.shape);
            append_clipped(&self.shape, from, to, &mut self.geometry);
        }
    }

    /// The speed along the path from the last matched sample to one at
    /// `sampled_at_ms`, the path's end (m/s), which then becomes the last.
    /// None for the sub-path's first sample.
    fn observed_speed_mps(&mut self, sampled_at_ms: Option<i64>) -> Option<f64> {
        let (from_m, from_ms) =
            std::mem::replace(&mut self.last_fix, (self.distance_m, sampled_at_ms));
        if self.matched_sample_count < 2 {
            return None;
        }
        match (from_ms, sampled_at_ms) {
            (Some(from), Some(to)) if to > from => {
                Some((self.distance_m - from_m) / ((to - from) as f64 / 1000.0))
            }
            _ => None,
        }
    }

    /// The sub-path, and its traversed pieces `(edge, from, to)`.
    fn finish(self) -> (MapMatchSubPath, Vec<(u32, f64, f64)>) {
        let pieces = self
            .edges
            .iter()
            .zip(&self.spans)
            .map(|(edge, (from, to))| (*edge, *from, *to))
            .collect();
        let sub_path = MapMatchSubPath {
            first_sample_index: self.first_sample_index,
            last_sample_index: self.last_sample_index,
            matched_sample_count: self.matched_sample_count,
            edge_ids: self
                .edges
                .iter()
                .map(|edge| self.g.edge_id(*edge as usize))
                .collect(),
            geometry: self.geometry,
            distance_meters: self.distance_m,
            break_reason: self.break_reason.map(str::to_string),
            edges: Vec::new(),
            duration_s: None,
        };
        (sub_path, pieces)
    }
}

/// Appends the stretch of `shape` between fractions `from` and `to` (of its
/// length) to `out`, skipping a first point `out` already ends with.
fn append_clipped(shape: &[GeoPoint], from: f64, to: f64, out: &mut Vec<GeoPoint>) {
    let total_m = shape
        .windows(2)
        .map(|segment| segment[0].distance_to(segment[1]))
        .sum::<f64>();
    if shape.len() < 2 || total_m <= f64::EPSILON {
        return;
    }
    let (start_m, end_m) = (from.clamp(0.0, 1.0) * total_m, to.clamp(0.0, 1.0) * total_m);
    push_point(out, point_at_distance(shape, start_m));
    let mut cumulative_m = 0.0;
    for segment in shape.windows(2) {
        cumulative_m += segment[0].distance_to(segment[1]);
        if cumulative_m > start_m && cumulative_m < end_m {
            push_point(out, segment[1]);
        }
    }
    push_point(out, point_at_distance(shape, end_m));
}

fn push_point(out: &mut Vec<GeoPoint>, point: GeoPoint) {
    if out.last().is_none_or(|last| last.distance_to(point) >= 0.1) {
        out.push(point);
    }
}

fn point_at_distance(points: &[GeoPoint], distance_m: f64) -> GeoPoint {
    let mut cumulative_m = 0.0;
    for segment in points.windows(2) {
        let segment_m = segment[0].distance_to(segment[1]);
        if segment_m <= f64::EPSILON {
            continue;
        }
        if cumulative_m + segment_m >= distance_m {
            let t = ((distance_m - cumulative_m) / segment_m).clamp(0.0, 1.0);
            return GeoPoint::new(
                segment[0].lat + (segment[1].lat - segment[0].lat) * t,
                segment[0].lng + (segment[1].lng - segment[0].lng) * t,
            );
        }
        cumulative_m += segment_m;
    }
    points.last().copied().unwrap_or(GeoPoint::new(0.0, 0.0))
}

fn compact_edge_sequence(edge_ids: impl Iterator<Item = u64>) -> Vec<u64> {
    let mut compacted = Vec::new();
    for edge_id in edge_ids {
        if compacted.last().copied() != Some(edge_id) {
            compacted.push(edge_id);
        }
    }
    compacted
}
