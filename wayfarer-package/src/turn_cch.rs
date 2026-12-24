//! The topology of an edge-based (turn-expanded) CCH: a CCH whose vertices
//! are a package's directed edges and whose arcs are the turns between them,
//! so that its metric can hold turn costs and turn restrictions.
//!
//! - **Turn graph** ([`TurnGraph::build`]): vertex `e` per package edge, arc
//!   `e → f` for every out-edge `f` of `e`'s target (U-turns included; a
//!   turn's restriction or cost is the metric's business). Arcs are stored
//!   by source vertex in the order of the target node's out-edges, so the
//!   arc of turn `(e, f)` is `first_out[e] + (f - node_first_out[head(e)])`.
//! - **Order** ([`derived_ranks`]): derived from the stored node order,
//!   without a new nested dissection: an edge ranks with its target node
//!   (its "head"), then by its source's rank. The edges into a separator
//!   node then separate the turn graph wherever the node separates the node
//!   graph (every turn through the node enters it), so the node order's
//!   nested dissection carries over (Buchhold, Wagner, Zeitz and Zündorf,
//!   "Customizable Contraction Hierarchies with Turn Costs", ATMOS 2020,
//!   call this a derived order; cut-based orders computed on the edges are
//!   smaller, but need a new order in the package).
//!
//! - **Restrictions of several turns** ([`TurnStates`]): one that bans
//!   entering `t` only after the edges `e1 … ek` is no property of a turn.
//!   So the turn graph has a copy of `ei` for a path that came through
//!   `e1 … ei-1`: the turn from there onto `ei` leads to the copy instead,
//!   the copies hand over to each other along the sequence, and the last
//!   one's turn onto `t` is a turn a metric can ban. The copies are vertices
//!   after the edges, each ranked with its edge.
//!
//! The topology itself is [`crate::cch::CchArcs::build`] on the turn graph,
//! ([`TurnTopology::build`]), and its customization
//! [`crate::cch_push::customize_pushing`] with one weight per turn.

use std::ops::Range;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::cch::{CchArcs, CchGraph};
use crate::cch_push::TreeLevels;
use crate::format::Sections;

/// The turn graph's vertices: a package's edges, then the copies of edges
/// for paths part of the way through a restriction of several turns (see the
/// module docs).
#[derive(Debug, Default)]
pub struct TurnStates {
    edge_count: usize,
    /// Each copy's edge, ascending.
    edge: Vec<u32>,
    /// `[edge / 64]` bits: the edges with copies.
    copied: Vec<u64>,
    /// The turns onto a copy: (from vertex, entered edge) → copy.
    onto: FxHashMap<(u32, u32), u32>,
    /// The turns restrictions of several turns ban, (from vertex, entered
    /// edge) → profile bits.
    bans: FxHashMap<(u32, u32), u16>,
    /// `[vertex / 64]` bits: those with an entry in either.
    listed: Vec<u64>,
    /// Every profile bit of the bans.
    banned: u16,
}

impl TurnStates {
    /// The vertices for `g`'s restrictions of the profiles in
    /// `profile_bits`.
    pub fn of(g: &Sections<'_>, profile_bits: u16) -> Self {
        let restrictions = (0..g.complex_to.len()).filter_map(|row| {
            let bits = g.complex_mask.get(row) & profile_bits;
            let prefix =
                g.complex_prefix_start[row] as usize..g.complex_prefix_start[row + 1] as usize;
            (bits != 0).then(|| (&g.complex_prefix_pool[prefix], g.complex_to[row], bits))
        });
        Self::from_restrictions(restrictions, g.edge_count)
    }

    /// From (the edges before the last, the last, profile bits) of each.
    fn from_restrictions<'r>(
        restrictions: impl Iterator<Item = (&'r [u32], u32, u16)>,
        edge_count: usize,
    ) -> Self {
        // An Aho-Corasick automaton: a state per started sequence, the root
        // first, each with its last edge, parent and the longest other
        // state its sequence ends with.
        struct State {
            edge: u32,
            parent: u32,
            depth: u32,
            suffix: u32,
            next: Vec<(u32, u32)>,
            bans: Vec<(u32, u16)>,
        }
        let state = |edge, parent, depth| State {
            edge,
            parent,
            depth,
            suffix: 0,
            next: Vec::new(),
            bans: Vec::new(),
        };
        let mut states = vec![state(0, 0, 0)];
        for (before, to, bits) in restrictions {
            let mut at = 0;
            for edge in before {
                let known = states[at].next.iter().find(|(e, _)| e == edge);
                at = match known {
                    Some((_, next)) => *next as usize,
                    None => {
                        let next = states.len();
                        let depth = states[at].depth + 1;
                        states.push(state(*edge, at as u32, depth));
                        states[at].next.push((*edge, next as u32));
                        next
                    }
                };
            }
            if at != 0 {
                states[at].bans.push((to, bits));
            }
        }
        // Shorter sequences first, so that a state's suffix is complete:
        // the suffix's turns and bans are the state's too.
        let mut order = (1..states.len()).collect::<Vec<_>>();
        order.sort_by_key(|at| states[*at].depth);
        for at in &order {
            let State { edge, parent, .. } = states[*at];
            let mut suffix = parent as usize;
            let suffix = loop {
                if suffix == 0 {
                    break 0;
                }
                suffix = states[suffix].suffix as usize;
                if let Some((_, next)) = states[suffix].next.iter().find(|(e, _)| *e == edge) {
                    break *next;
                }
            };
            states[*at].suffix = suffix;
        }
        // A sequence of one edge is the edge itself; the longer ones are
        // copies, by edge.
        let mut copies = (order.iter().copied())
            .filter(|at| states[*at].depth > 1)
            .collect::<Vec<_>>();
        copies.sort_by_key(|at| (states[*at].edge, *at));
        let mut vertex = states.iter().map(|state| state.edge).collect::<Vec<_>>();
        for (copy, at) in copies.iter().enumerate() {
            vertex[*at] = (edge_count + copy) as u32;
        }
        let mut copied = vec![0; edge_count.div_ceil(64)];
        for at in &copies {
            let edge = states[*at].edge;
            copied[edge as usize / 64] |= 1 << (edge % 64);
        }
        let mut turns = Self {
            edge_count,
            copied,
            edge: copies.iter().map(|at| states[*at].edge).collect(),
            listed: vec![0; (edge_count + copies.len()).div_ceil(64)],
            ..Self::default()
        };
        for at in order {
            let from = vertex[at];
            let mut suffix = at;
            while suffix != 0 {
                for (edge, next) in &states[suffix].next {
                    // The longest sequence wins.
                    turns
                        .onto
                        .entry((from, *edge))
                        .or_insert(vertex[*next as usize]);
                }
                for (to, bits) in &states[suffix].bans {
                    *turns.bans.entry((from, *to)).or_default() |= bits;
                    turns.banned |= bits;
                }
                suffix = states[suffix].suffix as usize;
            }
            turns.listed[from as usize / 64] |= 1 << (from % 64);
        }
        turns
    }

    /// Edges and copies.
    pub fn vertex_count(&self) -> usize {
        self.edge_count + self.edge.len()
    }

    /// The edge `vertex` is or copies.
    #[inline]
    pub fn edge(&self, vertex: u32) -> u32 {
        match (vertex as usize).checked_sub(self.edge_count) {
            None => vertex,
            Some(copy) => self.edge[copy],
        }
    }

    /// The copies of `edge`.
    #[inline]
    pub fn copies(&self, edge: u32) -> Range<u32> {
        if self.copied[edge as usize / 64] & (1 << (edge % 64)) == 0 {
            return 0..0;
        }
        let first = self.edge.partition_point(|of| *of < edge);
        let count = self.edge[first..]
            .iter()
            .take_while(|of| **of == edge)
            .count();
        (self.edge_count + first) as u32..(self.edge_count + first + count) as u32
    }

    /// Where the turn from `vertex` onto `edge` leads.
    #[inline]
    pub fn next(&self, vertex: u32, edge: u32) -> u32 {
        if !self.is_listed(vertex) {
            return edge;
        }
        self.onto.get(&(vertex, edge)).copied().unwrap_or(edge)
    }

    /// Whether a restriction of several turns bans the turn from `vertex`
    /// onto `edge` to the profile with `profile_bit`.
    #[inline]
    pub fn bans(&self, vertex: u32, edge: u32, profile_bit: u16) -> bool {
        self.is_listed(vertex)
            && (self.bans.get(&(vertex, edge))).is_some_and(|bits| bits & profile_bit != 0)
    }

    /// Whether any is banned to it.
    pub fn bans_any(&self, profile_bit: u16) -> bool {
        self.banned & profile_bit != 0
    }

    #[inline]
    fn is_listed(&self, vertex: u32) -> bool {
        self.listed[vertex as usize / 64] & (1 << (vertex % 64)) != 0
    }

    /// Bytes of heap.
    pub fn heap_bytes(&self) -> usize {
        self.edge.len() * 4
            + (self.copied.len() + self.listed.len()) * 8
            + (self.onto.len() + self.bans.len()) * 13
    }
}

/// The turn graph of a node graph (see the module docs), as a
/// [`CchGraph`]'s arrays: every arc is a "lone" in-arc (turns have no twins).
pub struct TurnGraph {
    /// CSR offsets of each vertex's turns (`vertex_count + 1`).
    pub first_out: Vec<u32>,
    /// The vertex each turn enters.
    pub arc_target: Vec<u32>,
    /// Every turn, by (entered vertex, turn).
    pub lone_in: Vec<u32>,
    /// `[vertex / 64]` bits: the vertices entered by some turn.
    pub lone_present: Vec<u64>,
}

impl TurnGraph {
    /// The turns of `g` between the vertices `states`; `None` when they
    /// outgrow 32-bit ids.
    pub fn build(g: &CchGraph<'_>, states: &TurnStates) -> Option<Self> {
        let first_out = turn_offsets(g, states)?;
        let m = states.vertex_count();
        let turns = first_out[m] as usize;
        let mut arc_target = vec![0u32; turns];
        arc_chunks(&mut arc_target, &first_out)
            .into_par_iter()
            .for_each(|(start, chunk)| {
                let mut at = 0;
                for e in start..(start + EDGE_CHUNK).min(m) {
                    let head = g.edge_target.get(states.edge(e as u32) as usize) as usize;
                    let out = g.first_out[head]..g.first_out[head + 1];
                    let len = out.len();
                    for (slot, f) in chunk[at..at + len].iter_mut().zip(out) {
                        *slot = states.next(e as u32, f);
                    }
                    at += len;
                }
            });
        // Counting sort of the turns by the vertex they enter, stable in turn
        // order.
        let mut count = vec![0u32; m + 1];
        for f in &arc_target {
            count[*f as usize + 1] += 1;
        }
        for e in 0..m {
            count[e + 1] += count[e];
        }
        let mut lone_present = vec![0u64; m.div_ceil(64)];
        for e in 0..m {
            if count[e + 1] > count[e] {
                lone_present[e / 64] |= 1 << (e % 64);
            }
        }
        let mut lone_in = vec![0u32; turns];
        for (arc, f) in arc_target.iter().enumerate() {
            let slot = &mut count[*f as usize];
            lone_in[*slot as usize] = arc as u32;
            *slot += 1;
        }
        Some(Self {
            first_out,
            arc_target,
            lone_in,
            lone_present,
        })
    }

    /// The turn graph as a [`CchGraph`] (edges: turns).
    pub fn graph(&self) -> CchGraph<'_> {
        CchGraph {
            first_out: &self.first_out,
            edge_target: (&self.arc_target).into(),
            lone_in_edge: &self.lone_in,
            lone_in_present: &self.lone_present,
        }
    }

    /// Bytes of heap.
    pub fn heap_bytes(&self) -> usize {
        (self.first_out.len() + self.arc_target.len() + self.lone_in.len()) * 4
            + self.lone_present.len() * 8
    }
}

/// The turn graph's arcs and its nodes by elimination-tree level: what a
/// customization needs.
pub struct TurnTopology {
    pub arcs: CchArcs,
    pub levels: TreeLevels,
    /// The turn graph's arcs.
    pub turn_count: usize,
}

impl TurnTopology {
    /// The topology of `turns` in the order `ranks` ([`derived_ranks`]);
    /// `None` past the 31-bit arc ids.
    pub fn build(turns: TurnGraph, ranks: Vec<u32>) -> Option<Self> {
        let arcs = CchArcs::build(&turns.graph(), Some(&ranks))?;
        drop(ranks);
        let turn_count = turns.arc_target.len();
        drop(turns);
        Some(Self {
            levels: TreeLevels::of(&arcs),
            arcs,
            turn_count,
        })
    }

    /// Per vertex its rank.
    pub fn ranks(&self) -> Vec<u32> {
        let order = &self.arcs.order;
        (0..order.len() as u32)
            .into_par_iter()
            .map(|e| order.rank(e))
            .collect()
    }

    /// Per rank its elimination-tree parent.
    pub fn parents(&self) -> Vec<u32> {
        (0..self.arcs.node_count())
            .into_par_iter()
            .map(|x| self.arcs.parent(x))
            .collect()
    }

    /// Bytes of heap.
    pub fn heap_bytes(&self) -> usize {
        self.arcs.heap_bytes() + self.levels.heap_bytes()
    }
}

/// Edges per parallel task.
const EDGE_CHUNK: usize = 1 << 14;

/// Per vertex, where its turns start (`vertex_count + 1` entries): prefix
/// sums of its edge's target's out-degree. `None` past 32-bit turn ids.
fn turn_offsets(g: &CchGraph<'_>, states: &TurnStates) -> Option<Vec<u32>> {
    let m = states.vertex_count();
    let mut first = Vec::with_capacity(m + 1);
    first.push(0u32);
    let mut total = 0u64;
    for e in 0..m {
        let head = g.edge_target.get(states.edge(e as u32) as usize) as usize;
        total += u64::from(g.first_out[head + 1] - g.first_out[head]);
        if total >= u64::from(u32::MAX) {
            return None;
        }
        first.push(total as u32);
    }
    Some(first)
}

/// `data` cut at every [`EDGE_CHUNK`]th edge's first turn.
fn arc_chunks<'a, T>(mut data: &'a mut [T], first: &[u32]) -> Vec<(usize, &'a mut [T])> {
    let m = first.len() - 1;
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < m {
        let end = (start + EDGE_CHUNK).min(m);
        let len = (first[end] - first[start]) as usize;
        let (chunk, rest) = data.split_at_mut(len);
        chunks.push((start, chunk));
        data = rest;
        start = end;
    }
    chunks
}

/// How the turn graph's order derives from the node order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivedOrder {
    /// By the target node's rank, then the source's (the default).
    Head,
    /// By the source node's rank, then the target's (the paper's).
    Tail,
}

/// Per vertex of `states`, `g`'s edges and their copies, its rank in the
/// turn graph, from `node_rank` (node → rank). Ties (the edges between two
/// nodes) go by vertex.
pub fn derived_ranks(
    g: &CchGraph<'_>,
    node_rank: &[u32],
    order: DerivedOrder,
    states: &TurnStates,
) -> Vec<u32> {
    let m = states.vertex_count();
    let n = g.node_count();
    let mut keys = Vec::with_capacity(m);
    for u in 0..n {
        for e in g.first_out[u]..g.first_out[u + 1] {
            let (tail, head) = (
                node_rank[u],
                node_rank[g.edge_target.get(e as usize) as usize],
            );
            let (first, second) = match order {
                DerivedOrder::Head => (head, tail),
                DerivedOrder::Tail => (tail, head),
            };
            let key = (u64::from(first) << 32) | u64::from(second);
            keys.push((key, e));
            keys.extend(states.copies(e).map(|copy| (key, copy)));
        }
    }
    keys.par_sort_unstable();
    let mut rank = vec![0u32; m];
    for (r, (_, e)) in keys.into_iter().enumerate() {
        rank[e as usize] = r as u32;
    }
    rank
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square 0-1-2-3 with both directions on every side, and a lone
    /// edge 0 → 2.
    fn square() -> (Vec<u32>, Vec<u32>, Vec<u32>, Vec<u64>) {
        // Node 0: 0→1 (e0), 0→3 (e1), 0→2 (e2); node 1: 1→0 (e3), 1→2 (e4);
        // node 2: 2→1 (e5), 2→3 (e6); node 3: 3→2 (e7), 3→0 (e8).
        let first_out = vec![0, 3, 5, 7, 9];
        let edge_target = vec![1, 3, 2, 0, 2, 1, 3, 2, 0];
        let lone_in_edge = vec![2];
        let lone_in_present = vec![1 << 2];
        (first_out, edge_target, lone_in_edge, lone_in_present)
    }

    #[test]
    fn turns_enter_every_out_edge_of_the_target() {
        let (first_out, edge_target, lone_in_edge, lone_in_present) = square();
        let g = CchGraph {
            first_out: &first_out,
            edge_target: (&edge_target).into(),
            lone_in_edge: &lone_in_edge,
            lone_in_present: &lone_in_present,
        };
        let states = TurnStates::from_restrictions(std::iter::empty(), g.edge_count());
        let t = TurnGraph::build(&g, &states).expect("small");
        for (e, head) in edge_target.iter().enumerate() {
            let head = *head as usize;
            let turns = &t.arc_target[t.first_out[e] as usize..t.first_out[e + 1] as usize];
            let expected = (first_out[head]..first_out[head + 1]).collect::<Vec<_>>();
            assert_eq!(turns, expected.as_slice());
        }
        // Every turn once in `lone_in`, by entered edge.
        let mut seen = t.lone_in.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..t.arc_target.len() as u32).collect::<Vec<_>>());
        assert!(
            t.lone_in
                .windows(2)
                .all(|w| t.arc_target[w[0] as usize] <= t.arc_target[w[1] as usize])
        );
        let ranks = derived_ranks(&g, &[0, 1, 2, 3], DerivedOrder::Head, &states);
        let arcs = crate::cch::CchArcs::build(&t.graph(), Some(&ranks)).expect("a topology");
        assert!(crate::cch::CustomizationArrays::build(&t.graph(), &arcs).is_some());
    }

    /// Following a random path's turns from vertex to vertex bans the turns
    /// that complete a restriction's edges, for its profiles only, under
    /// restrictions that overlap and contain each other.
    #[test]
    fn vertices_tell_the_restrictions_a_path_completes() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let (mut banned, mut copied) = (0, 0);
        for _ in 0..200 {
            // Few edges, so that sequences meet.
            let edges = 2 + below(4);
            let restrictions = (0..1 + below(8))
                .map(|_| {
                    let before = (0..1 + below(4))
                        .map(|_| below(edges) as u32)
                        .collect::<Vec<_>>();
                    (before, below(edges) as u32, 1 + below(3) as u16)
                })
                .collect::<Vec<_>>();
            let states = TurnStates::from_restrictions(
                (restrictions.iter()).map(|(before, to, bits)| (before.as_slice(), *to, *bits)),
                edges as usize,
            );
            for edge in 0..edges as u32 {
                assert!(states.copies(edge).all(|copy| states.edge(copy) == edge));
            }
            let copies = (0..edges as u32).map(|edge| states.copies(edge).len());
            assert_eq!(
                states.vertex_count(),
                edges as usize + copies.sum::<usize>()
            );
            let mut path = vec![below(edges) as u32];
            let mut at = path[0];
            for _ in 0..200 {
                let next = below(edges) as u32;
                for profile_bit in [1, 2] {
                    let expected = restrictions.iter().any(|(before, to, bits)| {
                        *to == next && bits & profile_bit != 0 && path.ends_with(before)
                    });
                    assert_eq!(states.bans(at, next, profile_bit), expected);
                    assert!(!expected || states.bans_any(profile_bit));
                    banned += usize::from(expected);
                }
                at = states.next(at, next);
                assert_eq!(states.edge(at), next);
                copied += usize::from(at != next);
                path.push(next);
            }
        }
        assert!(banned > 1_000 && copied > 1_000, "{banned} {copied}");
    }
}
