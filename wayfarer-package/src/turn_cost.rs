//! Turn costs, and the share of them no path avoids ([`turn_floors`]).
//!
//! A search pays an edge's cost and, at every junction, the cost of the turn
//! onto the next edge ([`turn_cost`]). The node potentials that guide it
//! (`docs/design/stored-potentials.md`) know edges only, so what a route
//! pays in turns is a gap between the bound and the truth, and a search
//! settles every edge that fits into the gap.
//!
//! Much of that cost can't be avoided: a road that ends at a junction turns
//! whichever way it goes on. For each node, `beta(f)` of an edge `f` out of
//! it is the least cost of a turn onto `f`, and `alpha(e)` of an edge `e`
//! into it the least of `turn(e, f) - beta(f)`. So
//! `alpha(e) + beta(f) <= turn(e, f)` for every turn, and along a path
//! `e1 .. ek` that goes on into a further edge the turns cost at least the
//! sum of `beta(e) + alpha(e)` over all but the ends' halves: the
//! *turn floor* of each edge, which a metric can add to the edge's cost and
//! still bound every route from below.
//!
//! The least is taken over every edge at the node, whoever may use it, so
//! the floors belong to the graph alone: they hold for every profile,
//! column and request, whatever edges a request opens or closes. Barriers
//! and restrictions, which depend on the profile, are left out. Only edges
//! that are not in the graph (an off-road patch's) join it at a node without
//! a turn the floors know of; [`node_floors`] is what they have to give back.
//!
//! A container of a bundle sees only some of the edges at a neighbour's
//! nodes (its stubs), and a path crosses there into the neighbour: the turns
//! at a stub count nothing in the container, and the neighbour counts them
//! ([`entry_turn_floor`] at the edge a path leaves by).
//!
//! The bound at a node leaves out the `alpha` of the edge a path reached it
//! by, so from edge to edge it may fall by more than the step cost: it is
//! admissible, not consistent. A one-ended A* that queues an edge again when
//! its cost improves needs no more; a search that adds up two sides' keys
//! does.

use std::ops::Range;

use rayon::prelude::*;

use crate::cch::round_down;
use crate::format::{EDGE_FLAG_LINK, EDGE_FLAG_SHAPE_REVERSED, NO_HEADING, NO_TOKEN, Sections};

/// Seconds per metre-equivalent of turn cost: a 30 km/h reference speed (see
/// `wayfarer_costing`).
pub const TURN_COST_SECONDS_PER_METRE_EQUIVALENT: f64 = 3_600.0 / 30_000.0;

/// The cost, in metre-equivalents, of reversing onto the opposing edge of
/// the same segment: the cost of any turn of 155 degrees or more, so a
/// U-turn in the middle of a road costs what one at a junction does.
pub const U_TURN_COST_METRE_EQUIVALENTS: f64 = 180.0;

/// The revision of [`turn_floors`] and the [`turn_cost`] they are the floors
/// of. A metric that counts the floors names it, and an engine uses only a
/// metric of its own revision: under other turn costs the floors may be too
/// high. Bump it with any change to either (a test pins the turn costs).
pub const TURN_FLOOR_REVISION: u32 = 1;

/// Nodes per task of the parallel passes.
const NODES_PER_TASK: usize = 1 << 13;

/// What the turn costs and floors read of a graph: a package's sections, or
/// a compile's arrays before they are written.
pub trait TurnGraph: Sync {
    fn node_count(&self) -> usize;
    fn edge_count(&self) -> usize;
    /// The edges out of `node`: a range of them, the nodes' in node order.
    fn out_edges(&self, node: usize) -> Range<u32>;
    /// The edges into `node`, pushed onto `into`.
    fn edges_into(&self, node: usize, into: &mut Vec<u32>);
    fn edge_source(&self, edge: u32) -> u32;
    fn edge_target(&self, edge: u32) -> u32;
    fn shared_info(&self, edge: u32) -> u32;
    fn flags(&self, edge: u32) -> u8;
    fn heading_start(&self, edge: u32) -> u16;
    fn heading_end(&self, edge: u32) -> u16;
    fn road_rank(&self, edge: u32) -> u8;
    /// Whether two shared infos are one road: of one way, or sharing a ref,
    /// a name or a route.
    fn same_corridor(&self, left: u32, right: u32) -> bool;
    /// Whether every edge at `node` is in the graph, so that its turns count.
    fn is_complete(&self, node: usize) -> bool;
}

impl TurnGraph for Sections<'_> {
    fn node_count(&self) -> usize {
        self.node_count
    }

    fn edge_count(&self) -> usize {
        self.edge_count
    }

    #[inline]
    fn out_edges(&self, node: usize) -> Range<u32> {
        self.first_out[node]..self.first_out[node + 1]
    }

    fn edges_into(&self, node: usize, into: &mut Vec<u32>) {
        into.extend(self.in_edges(node).map(|(edge, _)| edge));
    }

    fn edge_source(&self, edge: u32) -> u32 {
        self.edge_source(edge as usize)
    }

    #[inline]
    fn edge_target(&self, edge: u32) -> u32 {
        self.edge_target(edge as usize)
    }

    #[inline]
    fn shared_info(&self, edge: u32) -> u32 {
        self.edge_shared_info[edge as usize]
    }

    #[inline]
    fn flags(&self, edge: u32) -> u8 {
        self.edge_flags(edge as usize)
    }

    #[inline]
    fn heading_start(&self, edge: u32) -> u16 {
        self.heading_start[edge as usize]
    }

    #[inline]
    fn heading_end(&self, edge: u32) -> u16 {
        self.heading_end(edge as usize)
    }

    #[inline]
    fn road_rank(&self, edge: u32) -> u8 {
        self.edge_road_rank(edge as usize)
    }

    fn same_corridor(&self, left: u32, right: u32) -> bool {
        let (left, right) = (left as usize, right as usize);
        let token_eq = |a: u32, b: u32| a != NO_TOKEN && a == b;
        self.si_way.same_way(left, right)
            || token_eq(self.si_ref[left], self.si_ref[right])
            || token_eq(self.si_name[left], self.si_name[right])
            || sorted_token_sets_intersect(
                self.si_route_refs.get(left),
                self.si_route_refs.get(right),
            )
    }

    fn is_complete(&self, node: usize) -> bool {
        !self.is_stub(node as u32)
    }
}

/// The angle between two headings (degrees below 360), at most 180.
#[inline]
pub fn heading_delta(a: u16, b: u16) -> u16 {
    let raw = a.abs_diff(b);
    raw.min(360 - raw)
}

/// The cost of turning from edge `previous` onto `next`, seconds: by angle,
/// less along one road and more onto a lower class.
#[inline]
pub fn turn_cost(g: &Sections<'_>, previous: u32, next: u32) -> f64 {
    turn_cost_in(g, previous, next)
}

/// [`turn_cost`] in any graph.
#[inline]
fn turn_cost_in(g: &impl TurnGraph, previous: u32, next: u32) -> f64 {
    let from = TurnFrom::edge(g, previous);
    from.cost(g, next, from.turn(g, next))
}

/// How a path turns from one edge onto the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Straight on along one segment (a closed loop).
    Along,
    /// A U-turn onto the segment's opposing edge.
    Back,
    /// Onto another segment, by this many degrees where both headings are
    /// known.
    Onto(Option<u16>),
}

/// What the turns out of one edge read of it: a search that looks at each
/// of an edge's successors reads it once.
#[derive(Debug, Clone, Copy)]
pub struct TurnFrom {
    edge: u32,
    shared_info: u32,
    flags: u8,
    heading_end: u16,
}

impl TurnFrom {
    #[inline]
    pub fn edge(g: &impl TurnGraph, previous: u32) -> Self {
        Self {
            edge: previous,
            shared_info: g.shared_info(previous),
            flags: g.flags(previous),
            heading_end: g.heading_end(previous),
        }
    }

    /// The edge's `EDGE_FLAG_*` bits.
    #[inline]
    pub fn flags(&self) -> u8 {
        self.flags
    }

    /// The turn onto `next`.
    #[inline(always)]
    pub fn turn(&self, g: &impl TurnGraph, next: u32) -> Turn {
        if self.shared_info == g.shared_info(next) {
            let reversed = (self.flags ^ g.flags(next)) & EDGE_FLAG_SHAPE_REVERSED;
            return if reversed == 0 {
                Turn::Along
            } else {
                Turn::Back
            };
        }
        let (heading_out, heading_in) = (self.heading_end, g.heading_start(next));
        Turn::Onto(
            (heading_out != NO_HEADING && heading_in != NO_HEADING)
                .then(|| heading_delta(heading_out, heading_in)),
        )
    }

    /// The cost of `turn`, the one onto `next` ([`turn_cost`]).
    #[inline]
    pub fn cost(&self, g: &impl TurnGraph, next: u32, turn: Turn) -> f64 {
        let delta = match turn {
            Turn::Along | Turn::Onto(None) => return 0.0,
            Turn::Back => {
                return U_TURN_COST_METRE_EQUIVALENTS * TURN_COST_SECONDS_PER_METRE_EQUIVALENT;
            }
            Turn::Onto(Some(delta)) => delta,
        };
        if delta < 35 {
            return 0.0;
        }
        turn_cost_of(
            delta,
            (self.flags | g.flags(next)) & EDGE_FLAG_LINK != 0,
            || g.same_corridor(self.shared_info, g.shared_info(next)),
            // Read here: most turns are none.
            g.road_rank(self.edge),
            g.road_rank(next),
        )
    }
}

/// The cost of a turn by `delta` degrees between two segments: `link` when
/// one is a link road, `same_corridor` when they are one road, and their
/// road ranks.
#[inline]
pub fn turn_cost_of(
    delta: u16,
    link: bool,
    same_corridor: impl FnOnce() -> bool,
    rank_previous: u8,
    rank_next: u8,
) -> f64 {
    let base = if delta < 35 {
        return 0.0;
    } else if delta < 100 {
        35.0
    } else if delta < 155 {
        90.0
    } else {
        180.0
    };
    let mut cost: f64 = if link && delta < 155 {
        (base * 0.5f64).max(15.0)
    } else {
        base
    };
    if delta < 100 && same_corridor() {
        cost *= 0.7;
    } else if !link && rank_previous > rank_next {
        cost *= 1.0 + f64::from(rank_previous - rank_next) * 0.2;
    }
    cost * TURN_COST_SECONDS_PER_METRE_EQUIVALENT
}

/// Whether two sorted token lists share a token.
pub fn sorted_token_sets_intersect(left: &[u32], right: &[u32]) -> bool {
    let (mut left, mut right) = (left.iter().peekable(), right.iter().peekable());
    while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
        match a.cmp(b) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => left.next(),
            std::cmp::Ordering::Greater => right.next(),
        };
    }
    false
}

/// `beta(next)`: the least cost of a turn onto `next`, over the edges
/// `before` into its source.
fn entry_floor(g: &impl TurnGraph, before: &[u32], next: u32) -> f32 {
    let least = before
        .iter()
        .map(|previous| turn_cost_in(g, *previous, next))
        .fold(f64::INFINITY, f64::min);
    if least.is_finite() {
        round_down(least)
    } else {
        0.0
    }
}

/// `alpha(previous)`: the least cost of a turn off `previous` beyond the
/// `beta` of the edge it turns onto (`after`: the edges out of its target,
/// with their `beta`).
fn exit_floor(
    g: &impl TurnGraph,
    previous: u32,
    after: impl IntoIterator<Item = (u32, f32)>,
) -> f32 {
    let least = after
        .into_iter()
        .map(|(next, beta)| turn_cost_in(g, previous, next) - f64::from(beta))
        .fold(f64::INFINITY, f64::min);
    if least.is_finite() {
        round_down(least.max(0.0))
    } else {
        0.0
    }
}

/// Every edge's turn floor (see the module docs), seconds.
pub fn turn_floors(g: &impl TurnGraph) -> Vec<f32> {
    let (nodes, edges) = (g.node_count(), g.edge_count());
    let first_out = |node: usize| match node.checked_sub(1) {
        Some(before) => g.out_edges(before).end as usize,
        None => 0,
    };
    // By edge: its `beta`, by the nodes the edges leave.
    let mut floors = vec![0f32; edges];
    let mut rest = &mut floors[..];
    let mut tasks = Vec::new();
    for start in (0..nodes).step_by(NODES_PER_TASK) {
        let end = (start + NODES_PER_TASK).min(nodes);
        let (chunk, tail) = rest.split_at_mut(first_out(end) - first_out(start));
        tasks.push((start..end, chunk));
        rest = tail;
    }
    tasks.into_par_iter().for_each(|(nodes, chunk)| {
        let base = first_out(nodes.start);
        let mut before = Vec::new();
        for node in nodes.filter(|node| g.is_complete(*node)) {
            before.clear();
            g.edges_into(node, &mut before);
            for next in g.out_edges(node) {
                chunk[next as usize - base] = entry_floor(g, &before, next);
            }
        }
    });
    let alpha = (0..edges as u32)
        .into_par_iter()
        .with_min_len(NODES_PER_TASK)
        .map(|edge| {
            let node = g.edge_target(edge) as usize;
            if !g.is_complete(node) {
                return 0.0;
            }
            let after = g.out_edges(node);
            exit_floor(g, edge, after.map(|next| (next, floors[next as usize])))
        })
        .collect::<Vec<_>>();
    floors
        .par_iter_mut()
        .zip(alpha)
        .for_each(|(beta, alpha)| *beta = round_down(f64::from(*beta) + f64::from(alpha)));
    floors
}

/// The `beta` of every edge out of `node`, with the edges into it left in
/// `before`.
fn entry_floors(g: &impl TurnGraph, node: u32, before: &mut Vec<u32>) -> Vec<(u32, f32)> {
    before.clear();
    g.edges_into(node as usize, before);
    g.out_edges(node as usize)
        .map(|next| (next, entry_floor(g, before, next)))
        .collect()
}

/// Edge `edge`'s turn floor alone, as [`turn_floors`] gives it.
pub fn turn_floor(g: &Sections<'_>, edge: u32) -> f32 {
    let mut before = Vec::new();
    let edge_index = edge as usize;
    let (source, target) = (g.edge_source(edge_index), g.edge_target(edge_index));
    let (mut beta, mut alpha) = (0.0, 0.0);
    if g.is_complete(source as usize) {
        g.edges_into(source as usize, &mut before);
        beta = entry_floor(g, &before, edge);
    }
    if g.is_complete(target as usize) {
        let after = entry_floors(g, target, &mut before);
        alpha = exit_floor(g, edge, after);
    }
    round_down(f64::from(beta) + f64::from(alpha))
}

/// The part of `edge`'s turn floor at its source (`beta`): the least cost of
/// a turn onto it. In a container it is what the bounds up to a leaving
/// portal edge add, since the neighbour, where the edge's source is a stub,
/// leaves it out.
pub fn entry_turn_floor(g: &Sections<'_>, edge: u32) -> f32 {
    let source = g.edge_source(edge as usize) as usize;
    if !g.is_complete(source) {
        return 0.0;
    }
    let mut before = Vec::new();
    g.edges_into(source, &mut before);
    entry_floor(g, &before, edge)
}

/// The most of the floors that belongs to `node`: the largest `alpha` of an
/// edge into it, and the largest `beta` of an edge out of it. A path that
/// leaves the graph at the node, or joins it there, without a turn between
/// two of its edges pays that much less than the floors say.
pub fn node_floors(g: &Sections<'_>, node: u32) -> (f32, f32) {
    if !g.is_complete(node as usize) {
        return (0.0, 0.0);
    }
    let mut before = Vec::new();
    let after = entry_floors(g, node, &mut before);
    let alpha = before
        .iter()
        .map(|previous| exit_floor(g, *previous, after.iter().copied()))
        .fold(0.0, f32::max);
    let beta = after.iter().map(|(_, beta)| *beta).fold(0.0, f32::max);
    (alpha, beta)
}

/// `cost` (per edge) with `floors` added.
pub fn with_floors(cost: &[f32], floors: &[f32]) -> Vec<f32> {
    cost.par_iter()
        .zip(floors)
        .with_min_len(1 << 16)
        .map(|(cost, floor)| add_floor(*cost, *floor))
        .collect()
}

/// `cost` of an edge with its turn floor added.
#[inline]
pub fn add_floor(cost: f32, floor: f32) -> f32 {
    if cost.is_finite() {
        round_down(f64::from(cost) + f64::from(floor))
    } else {
        cost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every turn cost, hashed: a change needs a new
    /// [`TURN_FLOOR_REVISION`], or engines would read metrics whose floors
    /// are the old costs'.
    #[test]
    fn the_turn_costs_are_the_floor_revisions() {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut add = |value: f64| {
            for byte in value.to_bits().to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        };
        for delta in 0..=180 {
            for (link, same) in [(false, false), (false, true), (true, false), (true, true)] {
                for (previous, next) in (1..=8).flat_map(|p| (1..=8).map(move |n| (p, n))) {
                    add(turn_cost_of(delta, link, || same, previous, next));
                }
            }
        }
        add(U_TURN_COST_METRE_EQUIVALENTS * TURN_COST_SECONDS_PER_METRE_EQUIVALENT);
        assert_eq!((TURN_FLOOR_REVISION, hash), (1, 2_583_055_092_014_427_495));
    }
}
