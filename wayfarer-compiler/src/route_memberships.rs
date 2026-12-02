//! Route relation memberships, held compactly from collection to the graph.
//!
//! A compile reads the memberships of `route=road` relations (they name the
//! corridor a way belongs to) and counts all of them for the graph manifest.
//! Bus, hiking and cycle routes make up nearly all rows (Poland: 3.3 M rows,
//! 0.4 M of them road routes), so collection keeps each relation's tags once
//! and each way member as a 16-byte row instead of a `RoadRouteMembership`
//! (136 bytes and up to five strings each).
//!
//! Bicycle and mountain bike routes reach the graph only as each way's
//! [`BicycleNetwork`] bits, and `type=connectivity` relations, collected
//! here too, as their `from` way's lane connectivity.

use std::collections::HashMap;

use osm_pbf_ingest::{NormalizedRelation, RelationMemberType};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use wayfarer_road_graph::{
    BicycleNetwork, RoadLaneConnectivity, RoadRouteMembership, WayRelationAttributes,
};

/// The tags a membership copies from its route relation.
#[derive(Debug, PartialEq, Eq, Hash)]
struct RouteRelation {
    relation_id: i64,
    route: Box<str>,
    network: Option<Box<str>>,
    ref_name: Option<Box<str>>,
    relation_name: Option<Box<str>>,
}

/// A way member of a route relation: indices into the relations and roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MembershipRow {
    way_id: i64,
    relation: u32,
    /// 0 for no role, else 1 + the index into `roles`.
    role: u32,
}

#[derive(Debug, Default)]
pub(crate) struct CollectedRouteMemberships {
    relations: Vec<RouteRelation>,
    roles: Vec<Box<str>>,
    role_ids: FxHashMap<Box<str>, u32>,
    rows: Vec<MembershipRow>,
    lane_connectivity: Vec<RoadLaneConnectivity>,
}

impl CollectedRouteMemberships {
    /// Adds a relation's way members if it is a route (`type=route` with a
    /// non-empty `route` tag).
    pub(crate) fn push_relation(&mut self, relation: &NormalizedRelation) {
        if relation.tags.get("type") == Some("connectivity") {
            self.lane_connectivity
                .extend(lane_connectivity_from_relation(relation));
            return;
        }
        if relation.tags.get("type") != Some("route") {
            return;
        }
        let Some(route) = relation
            .tags
            .get("route")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return;
        };
        let mut members = relation
            .members
            .iter()
            .filter(|member| member.member_type == RelationMemberType::Way)
            .peekable();
        if members.peek().is_none() {
            return;
        }
        let index = u32::try_from(self.relations.len()).expect("route relation count fits u32");
        self.relations.push(RouteRelation {
            relation_id: relation.relation_id,
            route: route.into(),
            network: relation.tags.get("network").map(Into::into),
            ref_name: relation.tags.get("ref").map(Into::into),
            relation_name: relation.tags.get("name").map(Into::into),
        });
        for member in members {
            let role = if member.role.is_empty() {
                0
            } else if let Some(id) = self.role_ids.get(member.role.as_str()) {
                *id
            } else {
                self.roles.push(member.role.as_str().into());
                let id = u32::try_from(self.roles.len()).expect("role count fits u32");
                self.role_ids.insert(member.role.as_str().into(), id);
                id
            };
            self.rows.push(MembershipRow {
                way_id: member.member_id,
                relation: index,
                role,
            });
        }
    }

    /// The memberships of ways in `graph_way_ids` (sorted): how many distinct
    /// ones there are (equal in every field counts once), the road routes'
    /// memberships as records, by way id, relation id and role, and the
    /// bicycle networks and lane connectivity of those ways.
    pub(crate) fn finish(
        self,
        graph_way_ids: &[i64],
    ) -> (usize, Vec<RoadRouteMembership>, WayRelationAttributes) {
        let Self {
            relations,
            roles,
            rows,
            mut lane_connectivity,
            ..
        } = self;
        lane_connectivity.retain(|row| graph_way_ids.binary_search(&row.from_way_id).is_ok());
        // Relations with the same id and tags are one relation for the
        // count (an id listed twice in the input).
        let mut first_of = HashMap::<&RouteRelation, u32>::with_capacity(relations.len());
        let canonical = relations
            .iter()
            .enumerate()
            .map(|(index, relation)| *first_of.entry(relation).or_insert(index as u32))
            .collect::<Vec<_>>();
        drop(first_of);
        let mut kept = rows
            .into_par_iter()
            .filter(|row| graph_way_ids.binary_search(&row.way_id).is_ok())
            .map(|row| MembershipRow {
                relation: canonical[row.relation as usize],
                ..row
            })
            .collect::<Vec<_>>();
        kept.par_sort_unstable();
        kept.dedup();
        let count = kept.len();
        let bicycle_networks = kept
            .iter()
            .filter_map(|row| {
                let relation = &relations[row.relation as usize];
                let bit = BicycleNetwork::from_route(&relation.route, relation.network.as_deref())?;
                Some((row.way_id, bit))
            })
            .collect::<Vec<_>>();
        let text = |value: &Option<Box<str>>| value.as_deref().map(str::to_string);
        let mut road = kept
            .iter()
            .filter(|row| &*relations[row.relation as usize].route == "road")
            .map(|row| {
                let relation = &relations[row.relation as usize];
                RoadRouteMembership {
                    relation_id: relation.relation_id,
                    way_id: row.way_id,
                    route: relation.route.to_string(),
                    network: text(&relation.network),
                    ref_name: text(&relation.ref_name),
                    relation_name: text(&relation.relation_name),
                    member_role: (row.role != 0).then(|| roles[row.role as usize - 1].to_string()),
                }
            })
            .collect::<Vec<_>>();
        road.sort_by(|left, right| {
            left.way_id
                .cmp(&right.way_id)
                .then(left.relation_id.cmp(&right.relation_id))
                .then(left.member_role.cmp(&right.member_role))
        });
        (
            count,
            road,
            WayRelationAttributes::new(bicycle_networks, lane_connectivity),
        )
    }
}

/// A `type=connectivity` relation's rows: one per `from` and `to` way pair,
/// with its via node or ways. A relation with no `connectivity` value, or
/// with both via nodes and via ways or several via nodes, has none.
fn lane_connectivity_from_relation(relation: &NormalizedRelation) -> Vec<RoadLaneConnectivity> {
    let Some(connectivity) = relation
        .tags
        .get("connectivity")
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Vec::new();
    };
    let mut from = Vec::new();
    let mut to = Vec::new();
    let mut via_nodes = Vec::new();
    let mut via_ways = Vec::new();
    for member in &relation.members {
        match (member.role.as_str(), member.member_type) {
            ("from", RelationMemberType::Way) => from.push(member.member_id),
            ("to", RelationMemberType::Way) => to.push(member.member_id),
            ("via", RelationMemberType::Node) => via_nodes.push(member.member_id),
            ("via", RelationMemberType::Way) => via_ways.push(member.member_id),
            _ => {}
        }
    }
    let via_node_id = match (&via_nodes[..], &via_ways[..]) {
        ([], _) => None,
        ([node], []) => Some(*node),
        _ => return Vec::new(),
    };
    let mut rows = Vec::with_capacity(from.len() * to.len());
    for &from_way_id in &from {
        for &to_way_id in &to {
            rows.push(RoadLaneConnectivity {
                relation_id: relation.relation_id,
                from_way_id,
                to_way_id,
                via_node_id,
                via_way_ids: via_ways.clone(),
                connectivity: connectivity.to_string(),
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use osm_pbf_ingest::NormalizedRelationMember;

    fn relation(
        id: i64,
        tags: &[(&str, &str)],
        members: &[(&str, i64, bool)],
    ) -> NormalizedRelation {
        let mut relation_tags = osm_pbf_ingest::Tags::new();
        for (key, value) in tags {
            relation_tags.insert(key, value);
        }
        NormalizedRelation {
            relation_id: id,
            tags: relation_tags,
            members: members
                .iter()
                .map(|(role, member_id, is_node)| NormalizedRelationMember {
                    member_type: if *is_node {
                        RelationMemberType::Node
                    } else {
                        RelationMemberType::Way
                    },
                    member_id: *member_id,
                    role: role.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn bicycle_routes_and_connectivity_reach_their_ways() {
        let mut collected = CollectedRouteMemberships::default();
        collected.push_relation(&relation(
            1,
            &[("type", "route"), ("route", "bicycle"), ("network", "ncn")],
            &[("", 10, false), ("", 11, false)],
        ));
        collected.push_relation(&relation(
            2,
            &[("type", "route"), ("route", "mtb")],
            &[("", 11, false), ("", 99, false)],
        ));
        collected.push_relation(&relation(
            3,
            &[("type", "route"), ("route", "road"), ("ref", "7")],
            &[("", 10, false)],
        ));
        collected.push_relation(&relation(
            4,
            &[("type", "connectivity"), ("connectivity", "1:1|2:2")],
            &[("from", 10, false), ("via", 5, true), ("to", 11, false)],
        ));
        // No `connectivity` value; a `from` way outside the graph.
        collected.push_relation(&relation(
            5,
            &[("type", "connectivity")],
            &[("from", 11, false), ("to", 10, false)],
        ));
        collected.push_relation(&relation(
            6,
            &[("type", "connectivity"), ("connectivity", "1:2")],
            &[("from", 99, false), ("to", 10, false)],
        ));
        let (count, road, relations) = collected.finish(&[10, 11]);
        assert_eq!(count, 4);
        assert_eq!(road.len(), 1);
        assert_eq!(relations.bicycle_network(10), BicycleNetwork::NATIONAL);
        assert_eq!(
            relations.bicycle_network(11),
            BicycleNetwork::NATIONAL | BicycleNetwork::MOUNTAIN
        );
        assert_eq!(relations.bicycle_network(99), 0);
        let lanes = relations.lane_connectivity(10).collect::<Vec<_>>();
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].to_way_id, 11);
        assert_eq!(lanes[0].via_node_id, Some(5));
        assert_eq!(&*lanes[0].connectivity, "1:1|2:2");
        assert_eq!(relations.lane_connectivity(11).count(), 0);
        assert_eq!(relations.lane_connectivity(99).count(), 0);
    }
}
