//! A path's line from its directed edge ids (a matrix cell's, a nearest
//! hit's, a trip leg's): each edge's shape in travel direction, joined.
//! Whole edges: the first and last are not clipped to where the endpoints
//! snapped.

use wayfarer::{GeoPoint, RoutingEngine};

/// The line through `edge_ids`' shapes, or `None` when there are none (or
/// an id is not in the package).
pub(crate) fn path_line(engine: &RoutingEngine, edge_ids: &[u64]) -> Option<Vec<GeoPoint>> {
    if edge_ids.is_empty() {
        return None;
    }
    let view = engine.route_graph_view();
    let mut line: Vec<GeoPoint> = Vec::new();
    for edge_id in edge_ids {
        let record = view.edge_by_id(*edge_id)?;
        let shape = wayfarer_package::directed_geometry(
            &record.shared_info,
            record.edge.traversal_direction,
        );
        for point in shape {
            if line.last() != Some(&point) {
                line.push(point);
            }
        }
    }
    (line.len() >= 2).then_some(line)
}
