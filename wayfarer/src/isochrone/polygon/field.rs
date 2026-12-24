//! The field a bucket's polygon is drawn from, lowered line by line.
//!
//! A node's value is the least over every point splatted near it, so lines
//! may be drawn in any order and by any number of threads. Edges come in
//! chunks that lie close together (shared infos are numbered along the
//! roads' places), so each chunk is drawn on a *patch*: a copy of the nodes
//! it may reach, small enough to stay in a processor's own cache, whose
//! values then lower the field's.
//!
//! Edges come first. They all have the same reach, so while they are drawn a
//! node holds the least *square* of its distance to one, and the root is
//! taken once per node instead of once per point ([`Field::measure`]):
//! rounded square roots and differences never fall as their argument grows,
//! so the least value is the value of the least square, bit for bit. A
//! bucket's fragments, whose reach varies, are drawn on the values.
//!
//! Most of a bucket's roads lie far inside the area they make, where their
//! exact distances no longer matter: [`super::rings`] reads the values of
//! nodes in cells with a node inside (at most zero) and one outside, and of
//! any other node only its side. Values only fall, so once a node and the
//! eight around it are inside it is *settled*: whatever is drawn later, its
//! value is not read. Points that reach no other node are passed over
//! ([`Settled`]). A chunk's lines are drawn in batches, an even sample of
//! them first, and what is settled is worked out anew between them.

use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;

use super::{Grid, distance};

/// Polylines on the grid's plane, several to one allocation.
#[derive(Debug, Default)]
pub(super) struct Lines {
    pub(super) points: Vec<(f64, f64)>,
    /// Each point's walk-in reach, metres; empty when every point has the
    /// grid's whole spread.
    pub(super) reach: Vec<f64>,
    pub(super) lines: Vec<Line>,
    /// The nodes each line may reach, once [`Self::place`]d.
    boxes: Vec<NodeBox>,
}

/// One polyline: a range of [`Lines::points`], not empty, run backwards when
/// `reversed`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Line {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) reversed: bool,
}

/// The nodes `least` to `most`, a column and a row each.
#[derive(Debug, Clone, Copy)]
struct NodeBox {
    least: (u32, u32),
    most: (u32, u32),
}

impl NodeBox {
    fn join(self, other: Self) -> Self {
        Self {
            least: (
                self.least.0.min(other.least.0),
                self.least.1.min(other.least.1),
            ),
            most: (self.most.0.max(other.most.0), self.most.1.max(other.most.1)),
        }
    }

    fn columns(&self) -> usize {
        (self.most.0 - self.least.0) as usize + 1
    }

    fn rows(&self) -> usize {
        (self.most.1 - self.least.1) as usize + 1
    }
}

impl Lines {
    /// Notes which nodes of `grid` each line may reach.
    pub(super) fn place(&mut self, grid: &Grid) {
        // A little more than the reach, for rounding: a point between two
        // vertices may come out beyond both by its last bits.
        let window = grid.spread + grid.cell * (1.0 + 1e-6);
        let outside = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        self.boxes = self
            .lines
            .iter()
            .map(|line| {
                let [x0, y0, x1, y1] = self.points[line.start as usize..line.end as usize]
                    .iter()
                    .fold(outside, |[x0, y0, x1, y1], (x, y)| {
                        [x0.min(*x), y0.min(*y), x1.max(*x), y1.max(*y)]
                    });
                let (i0, j0) = grid.cell_of(x0 - window, y0 - window);
                let (i1, j1) = grid.cell_of(x1 + window, y1 + window);
                NodeBox {
                    least: (i0 as u32, j0 as u32),
                    most: (i1 as u32, j1 as u32),
                }
            })
            .collect();
    }
}

/// Lines that lie together in memory and are drawn in one batch.
const BLOCK: usize = 16;
/// Which of every sixteen blocks each batch draws, as the first one and the
/// step to the next: a sixteenth of the lines, as many again, then twice as
/// many each time.
const BATCHES: [(usize, usize); 5] = [(0, 16), (8, 16), (4, 8), (2, 4), (1, 2)];
/// Once this many nodes per line are drawn, what is settled is worked out
/// anew: that looks at every node, a line at a few dozen.
const NODES_PER_LINE: usize = 8;
/// The most nodes of a patch (8 MB) that more than one line shares.
const PATCH_NODES: usize = 1 << 20;
/// Rows of the field one lock guards.
const LOCKED_ROWS: usize = 16;
/// Nodes measured by one parallel task at least.
const MEASURE_CHUNK: usize = 1 << 14;
/// The most nodes across a point's window at the default spread.
const NARROW: usize = 6;
/// Windows at least this many nodes across are trimmed row by row.
const WIDE: usize = 16;

/// A field being drawn.
pub(super) struct Field<'g> {
    pub(super) grid: &'g Grid,
    /// Each column's position.
    columns: Vec<f64>,
    /// Per node, the square of its distance to the nearest edge, or once
    /// `measured` its value.
    nodes: Vec<f64>,
    measured: bool,
    /// Every node's value is wanted, settled or not.
    exact: bool,
}

impl<'g> Field<'g> {
    /// A field nothing has lowered. With `exact`, every node's value is its
    /// least; without, the values of settled nodes are only known to be at
    /// most zero.
    pub(super) fn new(grid: &'g Grid, exact: bool) -> Self {
        Self {
            grid,
            columns: (0..grid.nx)
                .map(|i| grid.x0 + i as f64 * grid.cell)
                .collect(),
            nodes: vec![f64::INFINITY; grid.nx * grid.ny],
            measured: false,
            exact,
        }
    }

    /// Forgets everything drawn.
    pub(super) fn clear(&mut self) {
        self.nodes.fill(f64::INFINITY);
        self.measured = false;
    }

    /// Takes each node's distance beyond the edges' reach, capped at one
    /// cell: from here on fragments may be drawn, and no more edges.
    pub(super) fn measure(&mut self) {
        let value = self.value_of_square();
        self.nodes
            .par_iter_mut()
            .with_min_len(MEASURE_CHUNK)
            .for_each(|node| *node = value(*node));
        self.measured = true;
    }

    /// Makes this field what `edges` is once measured.
    pub(super) fn measure_from(&mut self, edges: &Self) {
        let value = edges.value_of_square();
        self.nodes
            .par_iter_mut()
            .zip(&edges.nodes)
            .with_min_len(MEASURE_CHUNK)
            .for_each(|(node, square)| *node = value(*square));
        self.measured = true;
    }

    fn value_of_square(&self) -> impl Fn(f64) -> f64 + Sync + use<> {
        let (spread, cell) = (self.grid.spread, self.grid.cell);
        move |square| {
            let value = square.sqrt() - spread;
            if value < cell { value } else { cell }
        }
    }

    /// Each node's value, row by row.
    pub(super) fn values(&self) -> &[f64] {
        debug_assert!(self.measured);
        &self.nodes
    }

    /// Lowers the field to every line of `chunks`, each [`Lines::place`]d:
    /// edges, or once measured, fragments.
    pub(super) fn draw(&mut self, chunks: impl ParallelIterator<Item = Lines>) {
        let canvas = Canvas {
            grid: self.grid,
            columns: &self.columns,
            measured: self.measured,
            exact: self.exact,
            rows: self
                .nodes
                .chunks_mut(LOCKED_ROWS * self.grid.nx)
                .map(Mutex::new)
                .collect(),
        };
        chunks.for_each_init(Patch::default, |patch, lines| {
            canvas.draw(patch, &lines, 0..lines.lines.len());
        });
    }
}

/// A field that several threads lower.
struct Canvas<'a> {
    grid: &'a Grid,
    columns: &'a [f64],
    measured: bool,
    exact: bool,
    /// The nodes, [`LOCKED_ROWS`] rows to a lock.
    rows: Vec<Mutex<&'a mut [f64]>>,
}

impl Canvas<'_> {
    /// Draws the lines `range` of `chunk`, on one patch or, where they lie
    /// too far apart for that, on several.
    fn draw(&self, patch: &mut Patch, chunk: &Lines, range: Range<usize>) {
        let Some(at) = chunk.boxes[range.clone()]
            .iter()
            .copied()
            .reduce(NodeBox::join)
        else {
            return;
        };
        if range.len() > 1 && at.columns().saturating_mul(at.rows()) > PATCH_NODES {
            let middle = range.start + range.len() / 2;
            self.draw(patch, chunk, range.start..middle);
            self.draw(patch, chunk, middle..range.end);
            return;
        }
        patch.first = (at.least.0 as usize, at.least.1 as usize);
        patch.columns = at.columns();
        patch.nodes.clear();
        self.each_row(at, |row| patch.nodes.extend_from_slice(row));
        if self.measured {
            patch.draw::<false>(self, chunk, range);
        } else {
            patch.draw::<true>(self, chunk, range);
        }
        let mut rows = patch.nodes.chunks_exact(patch.columns);
        self.each_row(at, |row| {
            let lowered = rows.next().into_iter().flatten();
            for (node, lowered) in row.iter_mut().zip(lowered) {
                *node = if lowered < node { *lowered } else { *node };
            }
        });
    }

    /// Calls `each` with the part of each row, from south to north, that
    /// lies in `at`.
    fn each_row(&self, at: NodeBox, mut each: impl FnMut(&mut [f64])) {
        let columns = at.least.0 as usize..at.most.0 as usize + 1;
        let (first, last) = (at.least.1 as usize, at.most.1 as usize);
        for lock in first / LOCKED_ROWS..=last / LOCKED_ROWS {
            // A row is whole whatever a thread that panicked left in it.
            let mut rows = self.rows[lock]
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let before = lock * LOCKED_ROWS;
            for row in rows
                .chunks_exact_mut(self.grid.nx)
                .take(last + 1 - before)
                .skip(first.saturating_sub(before))
            {
                each(&mut row[columns.clone()]);
            }
        }
    }
}

/// A copy of a box of a field's nodes, to draw on.
#[derive(Default)]
struct Patch {
    /// The field's column and row the box starts at.
    first: (usize, usize),
    /// Nodes to a row.
    columns: usize,
    nodes: Vec<f64>,
    settled: Settled,
    /// The points of the line last drawn, and which of them were splatted.
    last: Range<usize>,
    passed: Vec<bool>,
}

impl Patch {
    /// Lowers the patch to the lines `range` of `chunk`. With `SQUARES`, it
    /// holds squares of distances and the lines are edges.
    fn draw<const SQUARES: bool>(
        &mut self,
        canvas: &Canvas<'_>,
        chunk: &Lines,
        range: Range<usize>,
    ) {
        let grid = canvas.grid;
        // At most zero, whatever a square's root rounds to.
        let inside = if SQUARES {
            grid.spread * grid.spread * (1.0 - 1e-12)
        } else {
            0.0
        };
        self.settled.clear(self.columns, self.nodes.len());
        self.last = 0..0;
        // Lines drawn since the last update: at first the whole field's.
        let mut drawn = range.len();
        for (first, step) in BATCHES {
            if !canvas.exact && drawn * NODES_PER_LINE >= self.nodes.len() {
                self.settled.update(self.columns, grid, &self.nodes, inside);
                drawn = 0;
            }
            for start in (range.start + first * BLOCK..range.end).step_by(step * BLOCK) {
                for number in start..(start + BLOCK).min(range.end) {
                    if self.settled.all(self.first, chunk.boxes[number]) {
                        continue;
                    }
                    self.draw_line::<SQUARES>(canvas, chunk, chunk.lines[number]);
                    drawn += 1;
                }
            }
        }
    }

    /// Splats points along `line` at most half a cell apart, the reach (the
    /// whole spread where none is given) interpolated between vertices.
    ///
    /// A road's other direction comes right after it, and passes the same
    /// vertices: where both directions compute a vertex's very position,
    /// the second leaves it out.
    fn draw_line<const SQUARES: bool>(&mut self, canvas: &Canvas<'_>, chunk: &Lines, line: Line) {
        let grid = canvas.grid;
        let range = line.start as usize..line.end as usize;
        let points = &chunk.points[range.clone()];
        let reach = chunk.reach.get(range.clone());
        let count = points.len();
        if !SQUARES || self.last != range {
            self.last = range;
            self.passed.clear();
            self.passed.resize(count, false);
        }
        let place = |index: usize| {
            if line.reversed {
                count - 1 - index
            } else {
                index
            }
        };
        let reach_at = |at: usize| reach.map_or(grid.spread, |reach| reach[at]);
        let half = grid.cell / 2.0;
        // The square of what is surely no more than half a cell.
        let near = half * half * (1.0 - 1e-12);
        let first = place(0);
        let (mut a, mut ar) = (points[first], reach_at(first));
        if !std::mem::replace(&mut self.passed[first], true) {
            self.splat::<SQUARES>(canvas, a, ar);
        }
        for index in 1..count {
            let at = place(index);
            let (b, br) = (points[at], reach_at(at));
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let steps = if dx * dx + dy * dy <= near {
                1
            } else {
                ceil(distance(a, b) / half).max(1)
            };
            for step in 1..steps {
                let t = step as f64 / steps as f64;
                self.splat::<SQUARES>(canvas, (a.0 + dx * t, a.1 + dy * t), ar + (br - ar) * t);
            }
            // The last step's point, which rounding may keep off the vertex.
            let end = (a.0 + dx, a.1 + dy);
            if end != b || !std::mem::replace(&mut self.passed[at], true) {
                self.splat::<SQUARES>(canvas, end, ar + (br - ar));
            }
            (a, ar) = (b, br);
        }
    }

    /// Lowers each node near `(x, y)` to its distance from the point less
    /// `reach`, or with `SQUARES` to that distance's square. Nodes more than
    /// a cell beyond the reach keep the cap.
    #[inline]
    fn splat<const SQUARES: bool>(&mut self, canvas: &Canvas<'_>, (x, y): (f64, f64), reach: f64) {
        let grid = canvas.grid;
        let window = reach + grid.cell;
        let index = |value: f64, origin: f64, count: usize| {
            ((value - origin) / grid.cell).clamp(0.0, (count - 1) as f64)
        };
        let i0 = ceil(index(x - window, grid.x0, grid.nx));
        let i1 = index(x + window, grid.x0, grid.nx) as usize;
        let j0 = ceil(index(y - window, grid.y0, grid.ny));
        let j1 = index(y + window, grid.y0, grid.ny) as usize;
        if i0 > i1 || j0 > j1 {
            return;
        }
        // The window on the patch, which holds all of it.
        let (west, south) = self.first;
        let (i0, i1, j0, j1) = (i0 - west, i1 - west, j0 - south, j1 - south);
        if self.settled.passes((i0, j0), (i1, j1)) {
            return;
        }
        let columns = &canvas.columns[west..west + self.columns];
        let rows =
            self.nodes[j0 * self.columns..(j1 + 1) * self.columns].chunks_exact_mut(self.columns);
        let up = |j: usize| grid.y0 + (south + j) as f64 * grid.cell - y;
        if SQUARES && i1 < i0 + NARROW && self.columns >= NARROW {
            // Most windows, at the default spread all: a fixed number of
            // columns, those outside the window infinitely far away.
            let first = i0.min(self.columns - NARROW);
            let mut across = [f64::INFINITY; NARROW];
            for i in i0..=i1 {
                let dx = columns[i] - x;
                across[i - first] = dx * dx;
            }
            for (j, row) in (j0..).zip(rows) {
                let dy = up(j);
                let dy2 = dy * dy;
                let nodes = row[first..].first_chunk_mut::<NARROW>();
                for (node, dx2) in nodes.into_iter().flatten().zip(&across) {
                    let square = dx2 + dy2;
                    *node = if square < *node { square } else { *node };
                }
            }
            return;
        }
        for (j, row) in (j0..).zip(rows) {
            let dy = up(j);
            let (mut i0, mut i1) = (i0, i1);
            if i1 >= i0 + WIDE {
                // Only the nodes the circle reaches, and a node more on both
                // sides, less the settled ones at both ends.
                let half = (window * window - dy * dy).max(0.0).sqrt() + grid.cell;
                i0 = i0.max((index(x - half, grid.x0, grid.nx) as usize).saturating_sub(west));
                i1 = i1.min(ceil(index(x + half, grid.x0, grid.nx)).saturating_sub(west));
                match self.settled.trim(j, i0, i1) {
                    Some(ends) => (i0, i1) = ends,
                    None => continue,
                }
            }
            for (node, column) in row[i0..=i1].iter_mut().zip(&columns[i0..=i1]) {
                let dx = *column - x;
                let square = dx * dx + dy * dy;
                let value = if SQUARES {
                    square
                } else {
                    square.sqrt() - reach
                };
                *node = if value < *node { value } else { *node };
            }
        }
    }
}

/// `value`, at least zero, rounded up. (`f64::ceil` is a call on x86-64
/// without SSE4.1.)
#[inline]
fn ceil(value: f64) -> usize {
    let floor = value as usize;
    floor + usize::from((floor as f64) < value)
}

impl Grid {
    /// The cell `(x, y)` is in, moved onto the grid when it is off it.
    #[inline]
    fn cell_of(&self, x: f64, y: f64) -> (usize, usize) {
        // A cast takes a negative value to zero.
        (
            (((x - self.x0) / self.cell) as usize).min(self.nx - 1),
            (((y - self.y0) / self.cell) as usize).min(self.ny - 1),
        )
    }
}

/// Bits by node, row by row, each row in whole words.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Bits {
    words: usize,
    bits: Vec<u64>,
}

impl Bits {
    /// The nodes of `values`, `nx` to a row, that are at most `most`.
    pub(super) fn at_most(values: &[f64], most: f64, nx: usize) -> Self {
        let mut bits = Self::default();
        bits.set_at_most(values, most, nx);
        bits
    }

    fn set_at_most(&mut self, values: &[f64], most: f64, nx: usize) {
        self.words = nx.div_ceil(64);
        self.bits.resize(values.len() / nx * self.words, 0);
        self.bits
            .par_chunks_mut(self.words)
            .zip(values.par_chunks(nx))
            .with_min_len(MEASURE_CHUNK.div_ceil(nx))
            .for_each(|(bits, row)| {
                for (word, values) in bits.iter_mut().zip(row.chunks(64)) {
                    *word = values.iter().enumerate().fold(0, |word, (bit, value)| {
                        word | u64::from(*value <= most) << bit
                    });
                }
            });
    }

    pub(super) fn row(&self, j: usize) -> &[u64] {
        &self.bits[j * self.words..(j + 1) * self.words]
    }

    /// Keeps the nodes whose eight neighbours are set too. The outermost
    /// nodes have fewer, and are not kept.
    fn keep_centres(&mut self) {
        self.keep_squares(3);
        // From a square's first node to its middle one.
        for j in (0..self.bits.len() / self.words).rev() {
            let mut carry = 0;
            for at in 0..self.words {
                let word = match j.checked_sub(1) {
                    Some(before) => self.bits[before * self.words + at],
                    None => 0,
                };
                self.bits[j * self.words + at] = word << 1 | carry;
                carry = word >> 63;
            }
        }
    }

    /// Keeps the nodes that start a square of `side` by `side` set nodes, to
    /// the east and north of them.
    fn keep_squares(&mut self, side: usize) {
        // From runs of `run` to runs of up to twice that, by moving them
        // over themselves.
        let mut run = 1;
        while run < side {
            let step = run.min(side - run);
            for row in self.bits.chunks_mut(self.words) {
                let (words, bits) = (step / 64, step % 64);
                for at in 0..row.len() {
                    let word = |at: usize| row.get(at).copied().unwrap_or(0);
                    let low = word(at + words) >> bits;
                    let high = if bits == 0 {
                        0
                    } else {
                        word(at + words + 1) << (64 - bits)
                    };
                    row[at] &= low | high;
                }
            }
            let ahead = step * self.words;
            for at in 0..self.bits.len() {
                let above = self.bits.get(at + ahead).copied().unwrap_or(0);
                self.bits[at] &= above;
            }
            run += step;
        }
    }

    /// Whether node `(i, j)` is set.
    #[inline]
    fn get(&self, i: usize, j: usize) -> bool {
        self.bits[j * self.words + i / 64] >> (i % 64) & 1 != 0
    }
}

/// The settled nodes of a patch, as of its last update.
#[derive(Default)]
struct Settled {
    nodes: Bits,
    /// The nodes that start a square of `side` by `side` settled ones, to
    /// the east and north of them.
    squares: Bits,
    /// The nodes across a point's window, but for one whose ends both lie
    /// on nodes. 0 when nothing is known to be settled.
    side: usize,
}

impl Settled {
    /// Nothing is settled in a patch of `count` nodes, `columns` to a row.
    fn clear(&mut self, columns: usize, count: usize) {
        self.side = 0;
        self.nodes.words = columns.div_ceil(64);
        self.nodes.bits.clear();
        self.nodes
            .bits
            .resize(count / columns * self.nodes.words, 0);
    }

    /// Settles the patch's `nodes`, inside where they are at most `inside`.
    fn update(&mut self, columns: usize, grid: &Grid, nodes: &[f64], inside: f64) {
        self.side = ceil(2.0 * (grid.spread + grid.cell) / grid.cell);
        self.nodes.set_at_most(nodes, inside, columns);
        self.nodes.keep_centres();
        self.squares.clone_from(&self.nodes);
        self.squares.keep_squares(self.side);
    }

    /// Whether the patch's nodes from `(i0, j0)` to `(i1, j1)`, a point's
    /// window, are known to be settled.
    #[inline]
    fn passes(&self, (i0, j0): (usize, usize), (i1, j1): (usize, usize)) -> bool {
        i1 < i0 + self.side && j1 < j0 + self.side && self.squares.get(i0, j0)
    }

    /// Whether every node of `at` is settled, on a patch that starts at the
    /// field's node `first`.
    fn all(&self, first: (usize, usize), at: NodeBox) -> bool {
        if self.side == 0 {
            return false;
        }
        let (i0, i1) = (at.least.0 as usize - first.0, at.most.0 as usize - first.0);
        let (j0, j1) = (at.least.1 as usize - first.1, at.most.1 as usize - first.1);
        let (from, to) = (!0 << (i0 % 64), !0 >> (63 - i1 % 64));
        let (first, last) = (i0 / 64, i1 / 64);
        (j0..=j1).all(|j| {
            let row = self.nodes.row(j);
            if first == last {
                let mask = from & to;
                row[first] & mask == mask
            } else {
                row[first] & from == from
                    && row[last] & to == to
                    && row[first + 1..last].iter().all(|word| *word == !0)
            }
        })
    }

    /// The nodes `i0..=i1` of the patch's row `j` less the settled ones at
    /// both ends; `None` when all are settled.
    fn trim(&self, j: usize, i0: usize, i1: usize) -> Option<(usize, usize)> {
        let row = self.nodes.row(j);
        let open = |word: usize| !row[word];
        let mut word = i0 / 64;
        let mut bits = open(word) & (!0 << (i0 % 64));
        while bits == 0 {
            word += 1;
            if word > i1 / 64 {
                return None;
            }
            bits = open(word);
        }
        let first = word * 64 + bits.trailing_zeros() as usize;
        if first > i1 {
            return None;
        }
        let mut word = i1 / 64;
        let mut bits = open(word) & (!0 >> (63 - i1 % 64));
        while bits == 0 {
            word -= 1;
            bits = open(word);
        }
        let last = word * 64 + 63 - bits.leading_zeros() as usize;
        Some((first, last))
    }
}

#[cfg(test)]
mod tests {
    use super::super::rings;
    use super::*;
    use crate::types::{GeoPoint, RouteIsochronePolygonOptions};

    /// Even numbers in 0..1, the same in every run.
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as f64 / (1u64 << 31) as f64
        }

        /// From `-side / 2` to `side / 2`.
        fn centred(&mut self, side: f64) -> f64 {
            (self.next() - 0.5) * side
        }
    }

    /// A grid over about 6 by 4 kilometres.
    fn grid(resolution_m: f64, spread_m: Option<f64>) -> Grid {
        let mut bounds = super::super::Bounds::default();
        bounds.add(GeoPoint::new(50.0, 20.0));
        bounds.add(GeoPoint::new(50.036, 20.084));
        let options = RouteIsochronePolygonOptions {
            resolution_m: Some(resolution_m),
            spread_m,
            ..Default::default()
        };
        Grid::over(&bounds, &options).unwrap()
    }

    /// Chunks of random roads, most of them short, in clusters, most drawn
    /// in both directions; with `varying`, fragments of any reach.
    fn roads(numbers: &mut Numbers, grid: &Grid, count: usize, varying: bool) -> Vec<Lines> {
        (0..count.div_ceil(500))
            .map(|_| {
                let mut lines = Lines::default();
                let centre = (numbers.centred(4_000.0), numbers.centred(2_500.0));
                for _ in 0..count.min(500) {
                    let start = lines.points.len() as u32;
                    let mut at = (
                        centre.0 + numbers.centred(1_500.0),
                        centre.1 + numbers.centred(1_000.0),
                    );
                    let step = if numbers.next() < 0.1 { 900.0 } else { 80.0 };
                    for _ in 0..1 + (numbers.next() * 6.0) as usize {
                        lines.points.push(at);
                        if varying {
                            lines.reach.push(numbers.next() * grid.spread);
                        }
                        at = (
                            (at.0 + numbers.centred(step)).clamp(-3_000.0, 3_000.0),
                            (at.1 + numbers.centred(step)).clamp(-2_000.0, 2_000.0),
                        );
                    }
                    let end = lines.points.len() as u32;
                    let both = !varying && numbers.next() < 0.8;
                    for reversed in [false, true].into_iter().take(1 + usize::from(both)) {
                        lines.lines.push(Line {
                            start,
                            end,
                            reversed,
                        });
                    }
                }
                lines.place(grid);
                lines
            })
            .collect()
    }

    /// Lowers `values` to `chunks` a point and a node at a time.
    fn plainly(grid: &Grid, chunks: &[Lines], values: &mut [f64]) {
        let mut splat = |(x, y): (f64, f64), reach: f64| {
            let window = reach + grid.cell;
            let index = |value: f64, origin: f64, count: usize| {
                ((value - origin) / grid.cell).clamp(0.0, (count - 1) as f64)
            };
            let i0 = index(x - window, grid.x0, grid.nx).ceil() as usize;
            let i1 = index(x + window, grid.x0, grid.nx).floor() as usize;
            let j0 = index(y - window, grid.y0, grid.ny).ceil() as usize;
            let j1 = index(y + window, grid.y0, grid.ny).floor() as usize;
            for j in j0..=j1 {
                let dy = grid.y0 + j as f64 * grid.cell - y;
                for i in i0..=i1 {
                    let dx = grid.x0 + i as f64 * grid.cell - x;
                    let value = (dx * dx + dy * dy).sqrt() - reach;
                    let node = &mut values[j * grid.nx + i];
                    if value < *node {
                        *node = value;
                    }
                }
            }
        };
        for chunk in chunks {
            for line in &chunk.lines {
                let mut points: Vec<((f64, f64), f64)> = (line.start..line.end)
                    .map(|at| {
                        let at = at as usize;
                        let reach = chunk.reach.get(at).copied().unwrap_or(grid.spread);
                        (chunk.points[at], reach)
                    })
                    .collect();
                if line.reversed {
                    points.reverse();
                }
                splat(points[0].0, points[0].1);
                for pair in points.windows(2) {
                    let ((a, ar), (b, br)) = (pair[0], pair[1]);
                    let steps = (distance(a, b) / (grid.cell / 2.0)).ceil().max(1.0) as usize;
                    for step in 1..=steps {
                        let t = step as f64 / steps as f64;
                        splat(
                            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t),
                            ar + (br - ar) * t,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_field_is_what_drawing_every_point_gives() {
        let mut numbers = Numbers(42);
        for (resolution_m, spread_m) in [
            (40.0, None),
            (12.0, None),
            (150.0, None),
            (40.0, Some(0.0)),
            (25.0, Some(400.0)),
            (30.0, Some(137.0)),
            (700.0, None),
        ] {
            let grid = grid(resolution_m, spread_m);
            for count in [3, 400, 3_000] {
                let edges = roads(&mut numbers, &grid, count, false);
                let more = roads(&mut numbers, &grid, count / 2, false);
                let fragments = roads(&mut numbers, &grid, count / 10, true);
                let mut plain = vec![grid.cell; grid.nx * grid.ny];
                plainly(&grid, &edges, &mut plain);
                plainly(&grid, &more, &mut plain);
                let mut plain_with_fragments = plain.clone();
                plainly(&grid, &fragments, &mut plain_with_fragments);

                for exact in [true, false] {
                    let context = format!("{resolution_m} {spread_m:?} {count} {exact}");
                    let mut drawn = Field::new(&grid, exact);
                    drawn.draw(copies(&edges).into_par_iter());
                    drawn.draw(copies(&more).into_par_iter());
                    let mut with_fragments = Field::new(&grid, exact);
                    with_fragments.measure_from(&drawn);
                    with_fragments.draw(copies(&fragments).into_par_iter());
                    drawn.measure();
                    for (drawn, plain) in [
                        (drawn.values(), &plain),
                        (with_fragments.values(), &plain_with_fragments),
                    ] {
                        check(&grid, drawn, plain, exact, &context);
                    }
                }
            }
        }
    }

    fn copies(chunks: &[Lines]) -> Vec<Lines> {
        chunks
            .iter()
            .map(|chunk| Lines {
                points: chunk.points.clone(),
                reach: chunk.reach.clone(),
                lines: chunk.lines.clone(),
                boxes: chunk.boxes.clone(),
            })
            .collect()
    }

    fn check(grid: &Grid, drawn: &[f64], plain: &[f64], exact: bool, context: &str) {
        let settled = |node: usize| {
            let (i, j) = (node % grid.nx, node / grid.nx);
            (j - 1..=j + 1).all(|j| (i - 1..=i + 1).all(|i| plain[j * grid.nx + i] <= 0.0))
        };
        let mut left = 0;
        for (node, (drawn, plain)) in drawn.iter().zip(plain).enumerate() {
            if drawn.to_bits() != plain.to_bits() {
                assert!(
                    !exact && *drawn <= 0.0 && settled(node),
                    "{context}: {node}"
                );
                left += 1;
            }
        }
        assert!(left < drawn.len());
        assert_eq!(
            rings(drawn, grid.nx, grid.ny),
            rings(plain, grid.nx, grid.ny),
            "{context}"
        );
    }

    #[test]
    fn bits_keep_the_squares_a_scan_finds() {
        let mut numbers = Numbers(3);
        for (nx, ny) in [(5, 4), (64, 9), (65, 70), (200, 140)] {
            // Mostly set, in blocks, so that large squares are found.
            let mut values = vec![-1.0; nx * ny];
            for _ in 0..(nx * ny / 400).max(1) {
                values[(numbers.next() * (nx * ny) as f64) as usize] = 1.0;
            }
            let set = |i: usize, j: usize| i < nx && j < ny && values[j * nx + i] <= 0.0;
            let all = Bits::at_most(&values, 0.0, nx);
            let mut centres = all.clone();
            centres.keep_centres();
            for side in [1, 2, 3, 5, 8, 13, 66] {
                let mut squares = all.clone();
                squares.keep_squares(side);
                for (i, j) in (0..ny).flat_map(|j| (0..nx).map(move |i| (i, j))) {
                    let square = (j..j + side).all(|j| (i..i + side).all(|i| set(i, j)));
                    assert_eq!(squares.get(i, j), square, "{nx} {side} {i} {j}");
                    let centre = i > 0
                        && j > 0
                        && (j - 1..=j + 1).all(|j| (i - 1..=i + 1).all(|i| set(i, j)));
                    assert_eq!(centres.get(i, j), centre, "{nx} {i} {j}");
                }
            }
        }
    }
}
