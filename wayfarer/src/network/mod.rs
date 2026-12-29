//! The road network as the router sees it, for GIS work: every package edge
//! with its attributes and what each profile may do on it
//! ([`RoutingEngine::network_edges`]), each profile's connectivity (its
//! islands, and the edges it can enter but not leave or the other way
//! round: [`RoutingEngine::network_connectivity`]) and the turn and
//! conditional restrictions with those that look wrong
//! ([`RoutingEngine::network_restrictions`]). [`RoutingEngine::write_network`]
//! and [`RoutingEngine::export_network_to_path`] stream them as GeoJSON,
//! GeoJSON text sequences or CSV with WKT geometry, a feature at a time, so a
//! country exports in bounded memory.
//!
//! An edge here is a package edge: one direction of travel along one
//! stretch of road between two junctions, identified by the `edgeId` that
//! route results, overlays and isochrones use. A two-way street is two
//! edges, each other's `opposingEdgeId`.
//!
//! Per profile, an edge's values come from the same costing the searches
//! read (the package's stored column for the default options, else the
//! costing model over the edge's stored attributes), under the request's
//! costing options. Conditional restrictions are left out unless the request
//! sets `costing.conditionalRestrictionEvalAtMs`, as routes do.

mod diagnostics;
mod write;

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::cancellation::RouteCancellation;
use crate::costing::{CostingPolicy, EdgeCostDecision};
use crate::package::{RoutingPackage, SearchGraph};
use crate::search::RoutingEngine;
use crate::types::{GeoPoint, MobilityProfile, RouteCostingOptions, RouteError, RouteOptions};
use wayfarer_package::request::{LegClassCache, RequestView};
use wayfarer_package::{RoadType, TraversalDirection};

pub use diagnostics::{
    NetworkComponent, NetworkConnectivity, NetworkIssue, NetworkIssueCode, NetworkReachability,
    NetworkRestriction, NetworkRestrictionKind, NetworkUnreachableEdge,
};
pub use write::{
    NetworkConnectivitySummary, NetworkExportError, NetworkExportFormat, NetworkExportSummary,
    NetworkLayerSummary, layer_path,
};

/// Attribute classes kept decoded during a scan of the edges: edges come in
/// spatial order, so neighbours share classes, and a country's classes
/// would not fit a constant memory budget.
const CLASS_CACHE_LIMIT: usize = 4096;

/// A layer of a network export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NetworkLayer {
    /// Every edge (inside the box) as a line with its attributes and each
    /// profile's access, one-way, speed, time and cost.
    Edges,
    /// Per profile, every strongly connected piece of the network except
    /// the largest: islands the profile cannot leave or reach.
    Components,
    /// Per profile, the edges outside its largest component: those it can
    /// enter from there but not leave, leave but not enter, or neither.
    Unreachable,
    /// Turn restrictions, via-way restrictions and conditional
    /// restrictions, flagged where they look inconsistent.
    Restrictions,
}

impl NetworkLayer {
    /// Every layer, in export order.
    pub const ALL: [Self; 4] = [
        Self::Edges,
        Self::Components,
        Self::Unreachable,
        Self::Restrictions,
    ];

    /// The layer's name on the wire (`edges`, `components`, …).
    pub fn name(self) -> &'static str {
        match self {
            Self::Edges => "edges",
            Self::Components => "components",
            Self::Unreachable => "unreachable",
            Self::Restrictions => "restrictions",
        }
    }
}

/// What a network export covers: its layers, profiles, area, format and
/// costing options.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkExportRequest {
    /// The layers to export; empty for `edges` alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<NetworkLayer>,
    /// The profiles whose access, speeds and connectivity to report; empty
    /// for every profile the package routes. `default` is `wheeled`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<MobilityProfile>,
    /// Only what lies in this box: `[minLng, minLat, maxLng, maxLat]` in
    /// degrees (GeoJSON's order). An edge is inside when a segment of its
    /// line meets the box. Connectivity is still worked out on the whole
    /// network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// How the features are encoded; without it, taken from the output
    /// file's extension ([`NetworkExportFormat::from_path`]), else GeoJSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<NetworkExportFormat>,
    /// The costing options the profiles' values are worked out under, as a
    /// route request's (`costing`).
    #[serde(default)]
    pub costing: RouteCostingOptions,
    /// Stops a write between features (with `RouteError::Cancelled`). Not
    /// part of the JSON form.
    #[serde(skip)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub cancellation: RouteCancellation,
}

impl NetworkExportRequest {
    /// An export of the edges layer for every profile, in GeoJSON.
    pub fn new() -> Self {
        Self::default()
    }

    /// This request with `layers`.
    pub fn with_layers(mut self, layers: impl IntoIterator<Item = NetworkLayer>) -> Self {
        self.layers = layers.into_iter().collect();
        self
    }

    /// This request with `layer` added.
    pub fn with_layer(mut self, layer: NetworkLayer) -> Self {
        self.layers.push(layer);
        self
    }

    /// This request with `profiles`.
    pub fn with_profiles(mut self, profiles: impl IntoIterator<Item = MobilityProfile>) -> Self {
        self.profiles = profiles.into_iter().collect();
        self
    }

    /// This request with `profile` added.
    pub fn with_profile(mut self, profile: MobilityProfile) -> Self {
        self.profiles.push(profile);
        self
    }

    /// This request limited to a box, in degrees.
    pub fn with_bbox(mut self, min_lng: f64, min_lat: f64, max_lng: f64, max_lat: f64) -> Self {
        self.bbox = Some([min_lng, min_lat, max_lng, max_lat]);
        self
    }

    /// This request in `format`.
    pub fn with_format(mut self, format: NetworkExportFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// This request with `costing`.
    pub fn with_costing(mut self, costing: RouteCostingOptions) -> Self {
        self.costing = costing;
        self
    }

    /// This request with `cancellation`.
    pub fn with_cancellation(mut self, cancellation: RouteCancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    /// The layers to export, in export order, each once.
    pub fn resolved_layers(&self) -> Vec<NetworkLayer> {
        if self.layers.is_empty() {
            return vec![NetworkLayer::Edges];
        }
        NetworkLayer::ALL
            .into_iter()
            .filter(|layer| self.layers.contains(layer))
            .collect()
    }

    /// Checks the box: four finite numbers, minimum at most maximum,
    /// latitudes within ±90.
    pub fn validate(&self) -> Result<(), RouteError> {
        if let Some([min_lng, min_lat, max_lng, max_lat]) = self.bbox {
            let finite = [min_lng, min_lat, max_lng, max_lat]
                .iter()
                .all(|value| value.is_finite());
            if !finite
                || min_lng > max_lng
                || min_lat > max_lat
                || min_lat < -90.0
                || max_lat > 90.0
            {
                return Err(RouteError::InvalidRequest {
                    reason: "bbox must be [minLng, minLat, maxLng, maxLat] with min <= max",
                });
            }
        }
        Ok(())
    }
}

/// A network export to a file (the C ABI's `wayfarer_export_network`):
/// the export request's fields and the path to write to. Several layers go
/// to `path` with `-<layer>` added to its name each.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkExportFileRequest {
    /// The file to write (UTF-8).
    pub path: String,
    #[serde(flatten)]
    pub request: NetworkExportRequest,
}

impl NetworkExportFileRequest {
    /// An export of `request` to `path`.
    pub fn new(path: impl Into<String>, request: NetworkExportRequest) -> Self {
        Self {
            path: path.into(),
            request,
        }
    }

    /// This request writing to `path`.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// This request with `request`'s layers, profiles, box, format and
    /// costing.
    pub fn with_request(mut self, request: NetworkExportRequest) -> Self {
        self.request = request;
        self
    }
}

/// One profile's view of an edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkEdgeProfile {
    pub profile: MobilityProfile,
    /// The profile may travel the edge in its direction.
    pub access: bool,
    /// The profile may travel the edge but not its opposing edge (or it has
    /// none).
    pub oneway: bool,
    /// The edge's travel time for the profile; `None` without access.
    pub duration_s: Option<f64>,
    /// Length over travel time, in km/h; `None` without access.
    pub speed_kph: Option<f64>,
    /// What the search pays for the edge (its time with the profile's
    /// preferences and penalties); `None` without access.
    pub cost: Option<f64>,
}

/// An edge's climb and grades in its direction of travel (packages compiled
/// with `--attributes elevation`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkEdgeElevation {
    pub climb_m: f64,
    pub descent_m: f64,
    /// Net rise over length, in percent (negative downhill).
    pub grade_pct: f64,
    /// The steepest 100 m uphill and downhill, in percent.
    pub max_up_grade_pct: f64,
    pub max_down_grade_pct: f64,
}

/// One package edge with what the router reads about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkEdge {
    /// The edge's id, as route results (`edgeIds`, `edgeAttributions`),
    /// overlays and isochrones name it. Stable for one package; recompiling
    /// a changed extract renumbers edges.
    pub edge_id: u64,
    /// The edge in the other direction over the same stretch, if any.
    pub opposing_edge_id: Option<u64>,
    /// The stretch both directions share.
    pub shared_edge_info_id: u64,
    /// The OpenStreetMap way the edge lies on, where the package records
    /// one.
    pub osm_way_id: Option<i64>,
    /// The OpenStreetMap nodes the edge leaves and enters (format 3
    /// packages; `None` for a node the compiler made, such as a split).
    pub from_osm_node_id: Option<i64>,
    pub to_osm_node_id: Option<i64>,
    /// The road class costing reads.
    pub road_class: RoadType,
    /// The OSM `highway` value.
    pub highway: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "ref")]
    pub ref_name: Option<String>,
    pub length_m: f64,
    /// Along the way's digitisation (`forward`) or against it.
    pub direction: TraversalDirection,
    pub bridge: bool,
    pub tunnel: bool,
    pub ferry: bool,
    pub toll: bool,
    pub ford: bool,
    pub roundabout: bool,
    pub link: bool,
    /// Vehicles may use it only to reach somewhere on it.
    pub destination_only: bool,
    pub surface: Option<String>,
    pub tracktype: Option<String>,
    pub smoothness: Option<String>,
    /// The posted limit for this direction.
    pub maxspeed_kph: Option<f64>,
    /// The speed the compiler inferred where none is posted.
    pub inferred_speed_kph: Option<f64>,
    pub lanes: Option<u8>,
    pub layer: Option<i16>,
    /// `None` without the elevation group or off the terrain.
    pub elevation: Option<NetworkEdgeElevation>,
    /// The way's `*:conditional` tags as stored.
    pub conditional_restrictions: Vec<String>,
    /// One entry per profile of the request, in its order.
    pub profiles: Vec<NetworkEdgeProfile>,
    /// The edge's line in its direction of travel.
    pub geometry: Vec<GeoPoint>,
}

/// The profiles every network call reports: the request's (with `default`
/// read as `wheeled`, each once), or every profile the package routes.
#[allow(deprecated)]
pub(crate) fn resolve_profiles(
    package: &RoutingPackage,
    request: &NetworkExportRequest,
) -> Result<Vec<MobilityProfile>, RouteError> {
    let routable = |profile: MobilityProfile| package.file().has_route_edges_for_profile(profile);
    if request.profiles.is_empty() {
        return Ok(wayfarer_package::format::KNOWN_PROFILES
            .into_iter()
            .filter(|profile| *profile != MobilityProfile::Default && routable(*profile))
            .collect());
    }
    let mut profiles = Vec::new();
    for profile in &request.profiles {
        let profile = match profile {
            MobilityProfile::Default => MobilityProfile::Wheeled,
            other => *other,
        };
        if !routable(profile) {
            return Err(RouteError::ImpossibleMobilityProfile { profile });
        }
        if !profiles.contains(&profile) {
            profiles.push(profile);
        }
    }
    Ok(profiles)
}

/// How one profile's edge values are read.
#[derive(Clone, Copy)]
struct ProfileSource {
    profile: MobilityProfile,
    bit: u16,
    mask: wayfarer_package::ModeMask,
    /// The stored column, when the searches read it for these options.
    stored: Option<usize>,
}

/// Each profile's cost and duration per edge, as the searches see them
/// under one set of costing options, without a column held in memory.
pub(crate) struct NetworkCosting<'g> {
    view: SearchGraph<'g>,
    /// The options the columns are costed under (normalized, without an
    /// evaluation time).
    options: RouteOptions,
    /// With an evaluation time: the same options with it, for the edges
    /// carrying conditional tags.
    timed: Option<RouteOptions>,
    sources: Vec<ProfileSource>,
}

impl<'g> NetworkCosting<'g> {
    fn new(
        package: &'g RoutingPackage,
        profiles: &[MobilityProfile],
        costing: &RouteCostingOptions,
    ) -> Self {
        let view = package.view();
        let mut plain = costing.normalized();
        plain.conditional_restriction_eval_at_ms = None;
        plain.conditional_restriction_utc_offset_s = 0;
        let defaults = plain == RouteCostingOptions::default().normalized();
        let timed = costing.conditional_restriction_eval_at_ms.map(|at| {
            // Conditional tags are read in the package's local time, as
            // a route reads them.
            let offset_s = package
                .file()
                .time_zone()
                .map_or(0, |time_zone| time_zone.utc_offset_s(at));
            RouteOptions {
                costing: costing
                    .normalized()
                    .with_conditional_restriction_utc_offset_s(offset_s),
                ..RouteOptions::default()
            }
        });
        let sources = profiles
            .iter()
            .map(|profile| ProfileSource {
                profile: *profile,
                bit: view.profile_bit(*profile),
                mask: profile.mobility_mode_mask(),
                stored: (defaults && package.stored_costs_hold(*profile))
                    .then(|| package.file().column_for(*profile))
                    .flatten(),
            })
            .collect();
        Self {
            view,
            options: RouteOptions {
                costing: plain,
                ..RouteOptions::default()
            },
            timed,
            sources,
        }
    }

    fn profiles(&self) -> impl Iterator<Item = MobilityProfile> + '_ {
        self.sources.iter().map(|source| source.profile)
    }

    /// The (cost, duration) of `edge` for the `slot`th profile; `None`
    /// where the profile can't use it.
    fn values(&self, slot: usize, edge: u32) -> Option<(f32, f32)> {
        let source = &self.sources[slot];
        let view = &self.view;
        if let Some(timed) = &self.timed
            && view.conditional_edges.binary_search(&edge).is_ok()
        {
            let policy = CostingPolicy::new(source.profile, timed);
            return match view.edge_cost_decision(&policy, edge, source.bit, source.mask) {
                EdgeCostDecision::Allowed(costed) => {
                    Some((costed.cost as f32, costed.duration_s as f32))
                }
                _ => None,
            };
        }
        let (cost, duration) = match source.stored {
            Some(column) => {
                let edge = edge as usize;
                (
                    view.edge_cost[column * view.edge_count + edge],
                    view.edge_durations(column).get(edge),
                )
            }
            None => {
                let policy = CostingPolicy::new(source.profile, &self.options);
                let inputs = view.cost_inputs(edge, source.bit, source.mask);
                match policy.edge_cost_inputs(&inputs) {
                    EdgeCostDecision::Allowed(costed) => {
                        (costed.cost as f32, costed.duration_s as f32)
                    }
                    _ => return None,
                }
            }
        };
        (cost.is_finite() && duration.is_finite()).then_some((cost, duration))
    }

    fn usable(&self, slot: usize, edge: u32) -> bool {
        self.values(slot, edge).is_some()
    }
}

/// The edges a request covers, in edge order.
enum EdgeSet {
    All(Range<u32>),
    Listed(std::vec::IntoIter<u32>),
}

impl Iterator for EdgeSet {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        match self {
            Self::All(range) => range.next(),
            Self::Listed(edges) => edges.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::All(range) => range.size_hint(),
            Self::Listed(edges) => edges.size_hint(),
        }
    }
}

/// The compact edges inside the request's box, sorted; `None` without one.
pub(crate) fn edges_in_bbox(
    request_view: &RequestView<'_>,
    request: &NetworkExportRequest,
) -> Option<Vec<u32>> {
    request.bbox.map(|[min_lng, min_lat, max_lng, max_lat]| {
        request_view.edges_in_envelope(min_lat, min_lng, max_lat, max_lng)
    })
}

/// The package's edges, one [`NetworkEdge`] at a time (see
/// [`RoutingEngine::network_edges`]).
pub struct NetworkEdges<'a> {
    request: RequestView<'a>,
    costing: NetworkCosting<'a>,
    edges: EdgeSet,
    classes: LegClassCache,
    has_elevation: bool,
}

impl NetworkEdges<'_> {
    /// The profiles each edge reports, in order.
    pub fn profiles(&self) -> Vec<MobilityProfile> {
        self.costing.profiles().collect()
    }

    /// Whether the package stores elevation (each edge's `elevation` can be
    /// set).
    pub fn has_elevation(&self) -> bool {
        self.has_elevation
    }

    fn edge(&mut self, edge: u32) -> Option<NetworkEdge> {
        if self.classes.len() > CLASS_CACHE_LIMIT {
            self.classes.clear();
        }
        let record = self.request.leg_record_cached(edge, &mut self.classes)?;
        let view = &self.costing.view;
        let opposing = record
            .edge
            .opposing_edge_id
            .and_then(|id| view.edge_for_id(id));
        let profiles = (0..self.costing.sources.len())
            .map(|slot| {
                let values = self.costing.values(slot, edge);
                let back = opposing.is_some_and(|back| self.costing.usable(slot, back));
                let length = f64::from(record.edge.distance_m);
                NetworkEdgeProfile {
                    profile: self.costing.sources[slot].profile,
                    access: values.is_some(),
                    oneway: values.is_some() && !back,
                    duration_s: values.map(|(_, duration)| f64::from(duration)),
                    speed_kph: values
                        .filter(|(_, duration)| *duration > 0.0)
                        .map(|(_, duration)| length / f64::from(duration) * 3.6),
                    cost: values.map(|(cost, _)| f64::from(cost)),
                }
            })
            .collect();
        let info = &record.shared_info;
        let direction = record.edge.traversal_direction;
        let maxspeed = match direction {
            TraversalDirection::Forward => info.maxspeed_forward_kph,
            TraversalDirection::Backward => info.maxspeed_backward_kph,
        }
        .or(info.maxspeed_kph);
        let length_m = f64::from(record.edge.distance_m);
        let elevation = record
            .elevation
            .filter(|elevation| elevation.is_known())
            .map(|elevation| {
                let climb_m = f64::from(elevation.climb_dm) / 10.0;
                let descent_m = f64::from(elevation.descent_dm) / 10.0;
                let permille =
                    |code| f64::from(wayfarer_package::elevation::grade_permille(code)) / 10.0;
                NetworkEdgeElevation {
                    climb_m,
                    descent_m,
                    grade_pct: if length_m > 0.0 {
                        (climb_m - descent_m) / length_m * 100.0
                    } else {
                        0.0
                    },
                    max_up_grade_pct: permille(elevation.max_up),
                    max_down_grade_pct: permille(elevation.max_down),
                }
            });
        let text = |value: &Option<std::sync::Arc<str>>| value.as_deref().map(str::to_string);
        let shared = view.edge_shared_info[edge as usize];
        let conditional_restrictions = if info.conditional_restrictions.is_empty()
            && view.conditional_edges.binary_search(&edge).is_ok()
        {
            view.conditional_restrictions(shared)
        } else {
            info.conditional_restrictions.clone()
        };
        Some(NetworkEdge {
            edge_id: record.edge.edge_id,
            opposing_edge_id: record.edge.opposing_edge_id,
            shared_edge_info_id: record.edge.shared_edge_info_id,
            osm_way_id: (record.osm_way_id != 0).then_some(record.osm_way_id),
            from_osm_node_id: view.osm_node_id(record.source_index),
            to_osm_node_id: view.osm_node_id(record.target_index),
            road_class: info.road_type,
            highway: text(&info.highway),
            name: text(&info.name),
            ref_name: text(&info.ref_name),
            length_m,
            direction,
            bridge: info.is_bridge,
            tunnel: info.is_tunnel,
            ferry: info.is_ferry,
            toll: info.is_toll,
            ford: info.has_ford,
            roundabout: info.is_roundabout,
            link: info.is_link,
            destination_only: info.is_destination_only,
            surface: text(&info.surface),
            tracktype: text(&info.tracktype),
            smoothness: text(&info.smoothness),
            maxspeed_kph: maxspeed.map(f64::from),
            inferred_speed_kph: record.edge.inferred_speed_kph.map(f64::from),
            lanes: info.lane_count,
            layer: info.layer,
            elevation,
            conditional_restrictions,
            profiles,
            geometry: record.directed_geometry(),
        })
    }
}

impl Iterator for NetworkEdges<'_> {
    type Item = NetworkEdge;

    fn next(&mut self) -> Option<NetworkEdge> {
        loop {
            let edge = self.edges.next()?;
            if let Some(record) = self.edge(edge) {
                return Some(record);
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, self.edges.size_hint().1)
    }
}

impl RoutingEngine {
    /// Every edge of the package (or of the request's box), in package
    /// order, with its attributes and each of the request's profiles'
    /// access, one-way, travel time, speed and cost under its costing
    /// options. Lazy: each edge is read when the iterator reaches it, and
    /// nothing grows with the package but the box's edge list.
    pub fn network_edges(
        &self,
        request: &NetworkExportRequest,
    ) -> Result<NetworkEdges<'_>, RouteError> {
        request.validate()?;
        let package = self.package();
        let request_view = package
            .file()
            .request_view()
            .ok_or(RouteError::GraphNotReady)?;
        let profiles = resolve_profiles(package, request)?;
        let edges = match edges_in_bbox(&request_view, request) {
            Some(edges) => EdgeSet::Listed(edges.into_iter()),
            None => EdgeSet::All(0..package.counts().edge_count as u32),
        };
        Ok(NetworkEdges {
            request: request_view,
            costing: NetworkCosting::new(package, &profiles, &request.costing),
            edges,
            classes: LegClassCache::default(),
            has_elevation: package.has_elevation(),
        })
    }
}
