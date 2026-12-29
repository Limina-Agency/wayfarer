//! Strongly connected components of a directed graph in CSR form, over the
//! edges a caller deems usable: the compiler marks the nodes of large
//! components with them (the correlator's reach saturation), and the
//! engine's network diagnostics find each profile's islands with them.

use crate::edges::EdgeTargets;

/// No index assigned yet.
const UNVISITED: u32 = u32::MAX;

/// The strongly connected components of the graph whose out-edges of node
/// `n` are `first_out[n]..first_out[n + 1]` with targets `targets`, keeping
/// only the edges `usable` accepts (an iterative Tarjan, so deep graphs do
/// not overflow the stack). Returns each node's component and the number of
/// components; components are numbered in the order Tarjan completes them
/// (a component's successors before it).
pub fn strongly_connected_components<'a>(
    first_out: &[u32],
    targets: impl Into<EdgeTargets<'a>>,
    usable: impl Fn(usize) -> bool,
) -> (Vec<u32>, u32) {
    let targets = targets.into();
    let node_count = first_out.len().saturating_sub(1);
    let mut index = vec![UNVISITED; node_count];
    let mut low = vec![0u32; node_count];
    let mut on_stack = vec![false; node_count];
    let mut stack = Vec::<u32>::new();
    let mut calls = Vec::<(u32, u32)>::new(); // (node, next edge to scan)
    let (mut next_index, mut component_count) = (0u32, 0u32);
    for root in 0..node_count as u32 {
        if index[root as usize] != UNVISITED {
            continue;
        }
        index[root as usize] = next_index;
        low[root as usize] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root as usize] = true;
        calls.push((root, first_out[root as usize]));
        while let Some(&(node, mut cursor)) = calls.last() {
            let end = first_out[node as usize + 1];
            let mut descended = false;
            while cursor < end {
                let edge = cursor as usize;
                cursor += 1;
                if !usable(edge) {
                    continue;
                }
                let next = targets.get(edge);
                if index[next as usize] == UNVISITED {
                    index[next as usize] = next_index;
                    low[next as usize] = next_index;
                    next_index += 1;
                    stack.push(next);
                    on_stack[next as usize] = true;
                    descended = true;
                    if let Some(top) = calls.last_mut() {
                        top.1 = cursor;
                    }
                    calls.push((next, first_out[next as usize]));
                    break;
                } else if on_stack[next as usize] {
                    low[node as usize] = low[node as usize].min(index[next as usize]);
                }
            }
            if descended {
                continue;
            }
            calls.pop();
            if let Some(&(parent, _)) = calls.last() {
                low[parent as usize] = low[parent as usize].min(low[node as usize]);
            }
            if low[node as usize] == index[node as usize] {
                // A popped member's `low` is never read again, so it holds
                // the member's component from here.
                while let Some(member) = stack.pop() {
                    on_stack[member as usize] = false;
                    low[member as usize] = component_count;
                    if member == node {
                        break;
                    }
                }
                component_count += 1;
            }
        }
    }
    (low, component_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CSR arrays of `node_count` nodes and the edges `(from, to)`, sorted
    /// by source.
    fn csr(node_count: usize, edges: &[(u32, u32)]) -> (Vec<u32>, Vec<u32>) {
        let mut sorted = edges.to_vec();
        sorted.sort_unstable();
        let mut first_out = vec![0u32; node_count + 1];
        for (from, _) in &sorted {
            first_out[*from as usize + 1] += 1;
        }
        for node in 0..node_count {
            first_out[node + 1] += first_out[node];
        }
        (first_out, sorted.iter().map(|(_, to)| *to).collect())
    }

    #[test]
    fn finds_cycles_and_one_way_spurs() {
        // 0 <-> 1 <-> 2 is one component; 2 -> 3 is a one-way spur; 4 <-> 5
        // is an island.
        let (first_out, targets) =
            csr(6, &[(0, 1), (1, 0), (1, 2), (2, 1), (2, 3), (4, 5), (5, 4)]);
        let (component, count) = strongly_connected_components(&first_out, &targets, |_| true);
        assert_eq!(count, 3);
        assert_eq!(component[0], component[1]);
        assert_eq!(component[1], component[2]);
        assert_ne!(component[2], component[3]);
        assert_eq!(component[4], component[5]);
        assert_ne!(component[4], component[0]);
        // The spur completes before the cycle it leaves.
        assert!(component[3] < component[0]);
    }

    #[test]
    fn unusable_edges_split_components() {
        let (first_out, targets) = csr(2, &[(0, 1), (1, 0)]);
        let (component, count) = strongly_connected_components(&first_out, &targets, |edge| {
            // Drop 1 -> 0 (the second edge in source order).
            edge != 1
        });
        assert_eq!(count, 2);
        assert_ne!(component[0], component[1]);
    }
}
