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
//! The topology itself is [`crate::cch::CchArcs::build`] on the turn graph,
//! ([`TurnTopology::build`]), and its customization
//! [`crate::cch_push::customize_pushing`] with one weight per turn.

use rayon::prelude::*;

use crate::cch::{CchArcs, CchGraph};
use crate::cch_push::TreeLevels;

/// The turn graph of a node graph (see the module docs), as a
/// [`CchGraph`]'s arrays: every arc is a "lone" in-arc (turns have no twins).
pub struct TurnGraph {
    /// CSR offsets of each edge's turns (`edge_count + 1`).
    pub first_out: Vec<u32>,
    /// The edge each turn enters.
    pub arc_target: Vec<u32>,
    /// Every turn, by (entered edge, turn).
    pub lone_in: Vec<u32>,
    /// `[edge / 64]` bits: the edges entered by some turn.
    pub lone_present: Vec<u64>,
}

impl TurnGraph {
    /// The turns of `g`; `None` when they outgrow 32-bit ids.
    pub fn build(g: &CchGraph<'_>) -> Option<Self> {
        let first_out = turn_offsets(g)?;
        let m = g.edge_count();
        let turns = first_out[m] as usize;
        let mut arc_target = vec![0u32; turns];
        arc_chunks(&mut arc_target, &first_out)
            .into_par_iter()
            .for_each(|(start, chunk)| {
                let mut at = 0;
                for e in start..(start + EDGE_CHUNK).min(m) {
                    let head = g.edge_target[e] as usize;
                    let out = g.first_out[head]..g.first_out[head + 1];
                    let len = out.len();
                    for (slot, f) in chunk[at..at + len].iter_mut().zip(out) {
                        *slot = f;
                    }
                    at += len;
                }
            });
        // Counting sort of the turns by the edge they enter, stable in turn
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

    /// The turn graph as a [`CchGraph`] (vertices: edges; edges: turns).
    pub fn graph(&self) -> CchGraph<'_> {
        CchGraph {
            first_out: &self.first_out,
            edge_target: &self.arc_target,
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

    /// Per edge its rank.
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

/// Per edge, where its turns start (`edge_count + 1` entries): prefix sums
/// of its target's out-degree. `None` past 32-bit turn ids.
pub fn turn_offsets(g: &CchGraph<'_>) -> Option<Vec<u32>> {
    let m = g.edge_count();
    let mut first = Vec::with_capacity(m + 1);
    first.push(0u32);
    let mut total = 0u64;
    for e in 0..m {
        let head = g.edge_target[e] as usize;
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

/// Per edge of `g`, its rank in the turn graph, from `node_rank` (node →
/// rank). Ties (the edges between two nodes) go by edge id.
pub fn derived_ranks(g: &CchGraph<'_>, node_rank: &[u32], order: DerivedOrder) -> Vec<u32> {
    let m = g.edge_count();
    let n = g.node_count();
    let mut keys = Vec::with_capacity(m);
    for u in 0..n {
        for e in g.first_out[u]..g.first_out[u + 1] {
            let (tail, head) = (node_rank[u], node_rank[g.edge_target[e as usize] as usize]);
            let (first, second) = match order {
                DerivedOrder::Head => (head, tail),
                DerivedOrder::Tail => (tail, head),
            };
            keys.push(((u64::from(first) << 32) | u64::from(second), e));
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
            edge_target: &edge_target,
            lone_in_edge: &lone_in_edge,
            lone_in_present: &lone_in_present,
        };
        let t = TurnGraph::build(&g).expect("small");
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
        let ranks = derived_ranks(&g, &[0, 1, 2, 3], DerivedOrder::Head);
        let arcs = crate::cch::CchArcs::build(&t.graph(), Some(&ranks)).expect("a topology");
        assert!(crate::cch::CustomizationArrays::build(&t.graph(), &arcs).is_some());
    }
}
