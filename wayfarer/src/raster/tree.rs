//! The packed tree cells query timed road pieces through.
//!
//! The tree is built once per raster and read by every cell, so it is flat:
//! the pieces in the order of a Hilbert curve through their midpoints,
//! [`FANOUT`] to a leaf, and above them levels of boxes (east, north, least
//! time), [`FANOUT`] to a node, up to one root. Every array is filled in
//! parallel from the sorted order, and a node's children are looked at
//! together, one lane each.
//!
//! A query returns the minimum over every piece, whatever the tree's shape:
//! a branch is left out only where a lower bound on everything below it is
//! beyond the best found (or the reach, or the limit), and pieces that tie
//! are all looked at. The bounds are computed in `f32` and rounded down by
//! more than their own rounding and that of [`Piece::cost`] (see
//! [`Bound`]), so they hold for the computed costs and not only for exact
//! ones.

use rayon::prelude::*;

use super::OffRoad;
use super::index::{Local, Piece};
use super::keys::sort_keys;

/// Children per node and pieces per leaf.
const FANOUT: usize = 16;

/// Leaves or nodes built by one parallel task at a time.
const BUILD_CHUNK: usize = 256;

type Lanes = [f32; FANOUT];

/// Up to [`FANOUT`] pieces, one lane each. A lane without a piece lies
/// infinitely far away, so no query reaches it.
#[derive(Clone)]
struct Leaf {
    x: [Lanes; 2],
    y: [Lanes; 2],
    t: [Lanes; 2],
    facility: [u32; FANOUT],
}

impl Leaf {
    const EMPTY: Leaf = Leaf {
        x: [[f32::INFINITY; FANOUT]; 2],
        y: [[f32::INFINITY; FANOUT]; 2],
        t: [[f32::INFINITY; FANOUT]; 2],
        facility: [u32::MAX; FANOUT],
    };

    fn new(pieces: impl Iterator<Item = Piece>) -> Self {
        let mut leaf = Self::EMPTY;
        for (lane, piece) in pieces.enumerate() {
            for end in 0..2 {
                leaf.x[end][lane] = piece.x[end];
                leaf.y[end][lane] = piece.y[end];
                leaf.t[end][lane] = piece.t[end];
            }
            leaf.facility[lane] = piece.facility;
        }
        leaf
    }

    fn piece(&self, lane: usize) -> Piece {
        Piece {
            x: [self.x[0][lane], self.x[1][lane]],
            y: [self.y[0][lane], self.y[1][lane]],
            t: [self.t[0][lane], self.t[1][lane]],
            facility: self.facility[lane],
        }
    }

    /// The box of each lane's piece.
    fn boxes(&self) -> Boxes {
        let mut boxes = Boxes::EMPTY;
        for lane in 0..FANOUT {
            let [x0, x1] = [self.x[0][lane], self.x[1][lane]];
            let [y0, y1] = [self.y[0][lane], self.y[1][lane]];
            // A lane without a piece has an empty box, not one at infinity.
            let used = x0 < f32::INFINITY;
            boxes.x0[lane] = least(x0, x1);
            boxes.x1[lane] = if used {
                most(x0, x1)
            } else {
                f32::NEG_INFINITY
            };
            boxes.y0[lane] = least(y0, y1);
            boxes.y1[lane] = if used {
                most(y0, y1)
            } else {
                f32::NEG_INFINITY
            };
            boxes.t[lane] = least(self.t[0][lane], self.t[1][lane]);
        }
        boxes
    }
}

/// The boxes of up to [`FANOUT`] children, one lane each, with the least
/// time below each. A lane without a child is infinitely far away.
#[derive(Clone)]
struct Boxes {
    x0: Lanes,
    x1: Lanes,
    y0: Lanes,
    y1: Lanes,
    t: Lanes,
}

impl Boxes {
    const EMPTY: Boxes = Boxes {
        x0: [f32::INFINITY; FANOUT],
        x1: [f32::NEG_INFINITY; FANOUT],
        y0: [f32::INFINITY; FANOUT],
        y1: [f32::NEG_INFINITY; FANOUT],
        t: [f32::INFINITY; FANOUT],
    };

    /// The node whose children have the lanes of `children`.
    fn over(children: impl Iterator<Item = Boxes>) -> Self {
        let mut boxes = Self::EMPTY;
        for (lane, child) in children.enumerate() {
            boxes.x0[lane] = across(&child.x0, least);
            boxes.x1[lane] = across(&child.x1, most);
            boxes.y0[lane] = across(&child.y0, least);
            boxes.y1[lane] = across(&child.y1, most);
            boxes.t[lane] = across(&child.t, least);
        }
        boxes
    }
}

#[inline(always)]
fn least(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

#[inline(always)]
fn most(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// `op` over all lanes, a quarter of them at a time.
#[inline(always)]
fn across(lanes: &Lanes, op: impl Fn(f32, f32) -> f32) -> f32 {
    let mut kept = [lanes[0], lanes[1], lanes[2], lanes[3]];
    for four in lanes[4..].as_chunks::<4>().0 {
        for lane in 0..4 {
            kept[lane] = op(kept[lane], four[lane]);
        }
    }
    op(op(kept[0], kept[1]), op(kept[2], kept[3]))
}

/// `value` in `f32`, at most `value` (which is positive).
fn below(value: f64) -> f32 {
    (value * (1.0 - RELATIVE_SLACK)) as f32
}

/// `value` in `f32`, at least `value` (which is positive).
fn above(value: f64) -> f32 {
    (value * (1.0 + RELATIVE_SLACK)) as f32
}

/// What bounds give away relative to their size: 16 times the rounding of
/// one `f32` operation, of which a bound takes fewer than ten.
const RELATIVE_SLACK: f64 = 1.0 / (1 << 20) as f64;
/// What bounds give away besides, in seconds or metres: far more than a
/// piece's cost, computed in `f64` from coordinates under a thousand
/// kilometres and times under a day, may round by.
const ABSOLUTE_SLACK: f32 = 1.0 / (1 << 10) as f32;

/// A cell and how it prices a box: lower bounds, in `f32`, on the cost of
/// any piece in a box.
struct Bound {
    x: f32,
    y: f32,
    sx: f32,
    /// How far the cell and a coordinate, both rounded to `f32`, may seem
    /// farther apart than they are.
    slack_m: f32,
    s_per_m: f32,
    /// 1 where the time counts, 0 for distances alone.
    timed: f32,
    max_m: f32,
}

impl Bound {
    fn new(extent_m: f32, local: &Local, at: [f64; 2], off_road: OffRoad, timed: bool) -> Self {
        let far = extent_m.max(at[0].abs() as f32).max(at[1].abs() as f32);
        Self {
            x: at[0] as f32,
            y: at[1] as f32,
            sx: below(local.sx),
            slack_m: far * (4.0 * f32::EPSILON),
            s_per_m: below(off_road.s_per_m),
            timed: if timed { 1.0 } else { 0.0 },
            max_m: above(off_road.max_m),
        }
    }

    /// The bound of every lane: infinite beyond the reach.
    #[inline(always)]
    fn lanes(&self, boxes: &Boxes) -> Lanes {
        const KEEP: f32 = 1.0 - RELATIVE_SLACK as f32;
        std::array::from_fn(|lane| {
            let dx = most(boxes.x0[lane] - self.x, self.x - boxes.x1[lane]);
            let dy = most(boxes.y0[lane] - self.y, self.y - boxes.y1[lane]);
            let dx = most(dx - self.slack_m, 0.0) * self.sx;
            let dy = most(dy - self.slack_m, 0.0);
            let walk = (dx * dx + dy * dy).sqrt() * KEEP;
            let bound = (walk * self.s_per_m + boxes.t[lane] * self.timed) * KEEP - ABSOLUTE_SLACK;
            if walk <= self.max_m {
                bound
            } else {
                f32::INFINITY
            }
        })
    }
}

/// A child still to be looked at.
#[derive(Clone, Copy)]
struct Entry {
    bound: f32,
    /// The levels of boxes below it: 0 for a leaf.
    level: u32,
    index: u32,
}

/// A query's stack, reused from cell to cell, and the piece the last query
/// ended on: the next cell is close by, so what that piece costs there is
/// near its minimum, and rules out most of the tree from the start.
#[derive(Default)]
pub(crate) struct Search {
    stack: Vec<Entry>,
    last: Option<(u32, u32)>,
}

/// Pieces, indexed.
pub(crate) struct Tree {
    leaves: Vec<Leaf>,
    /// The boxes of the leaves, then of those nodes, up to the root.
    levels: Vec<Vec<Boxes>>,
    /// The largest coordinate, metres.
    extent_m: f32,
}

impl Tree {
    pub(crate) fn new(pieces: &[Piece]) -> Self {
        let order = hilbert_order(pieces);
        let leaves: Vec<Leaf> = order
            .par_chunks(FANOUT)
            .with_min_len(BUILD_CHUNK)
            .map(|chunk| {
                // The low half of a key is the piece's index.
                Leaf::new(chunk.iter().map(|key| pieces[*key as u32 as usize]))
            })
            .collect();
        drop(order);
        let mut levels: Vec<Vec<Boxes>> = Vec::new();
        if !leaves.is_empty() {
            levels.push(
                leaves
                    .par_chunks(FANOUT)
                    .with_min_len(BUILD_CHUNK / FANOUT)
                    .map(|children| Boxes::over(children.iter().map(Leaf::boxes)))
                    .collect(),
            );
            while let Some(below) = levels.last()
                && below.len() > 1
            {
                let above = below
                    .chunks(FANOUT)
                    .map(|children| Boxes::over(children.iter().cloned()))
                    .collect();
                levels.push(above);
            }
        }
        // The root's box holds every piece.
        let extent_m = levels.last().map_or(0.0, |root| {
            let corners = [root[0].x0[0], root[0].x1[0], root[0].y0[0], root[0].y1[0]];
            corners.into_iter().map(f32::abs).fold(0.0, most)
        });
        Self {
            leaves,
            levels,
            extent_m,
        }
    }

    #[cfg(feature = "terrain")]
    /// Every piece, in the tree's order.
    pub(crate) fn pieces(&self) -> impl Iterator<Item = Piece> + '_ {
        self.leaves.iter().flat_map(|leaf| {
            (0..FANOUT)
                .map(|lane| leaf.piece(lane))
                .filter(|piece| piece.x[0] < f32::INFINITY)
        })
    }

    /// The least time from the cell at `at` over every piece, with the
    /// piece's facility: on a tie, the lowest facility. `None` when no
    /// piece is within the off-road reach or `limit_s`.
    pub(crate) fn fastest(
        &self,
        search: &mut Search,
        local: &Local,
        at: [f64; 2],
        off_road: OffRoad,
        limit_s: f64,
    ) -> Option<(f64, u32)> {
        let bound = Bound::new(self.extent_m, local, at, off_road, true);
        self.least(search, &bound, limit_s, |piece| {
            piece.cost(local, at, off_road)
        })
    }

    /// The true distance from `at` to the nearest piece, if one is within
    /// `max_m`.
    pub(crate) fn nearest(
        &self,
        search: &mut Search,
        local: &Local,
        at: [f64; 2],
        max_m: f64,
    ) -> Option<f64> {
        let straight = OffRoad {
            s_per_m: 1.0,
            max_m,
        };
        let bound = Bound::new(self.extent_m, local, at, straight, false);
        self.least(search, &bound, max_m, |piece| {
            Some(piece.distance(local, at))
        })
        .map(|(distance, _)| distance)
    }

    /// The least `cost` within `limit` over every piece, and the lowest
    /// facility of the pieces with that cost. `bound` bounds `cost`.
    #[inline(always)]
    fn least(
        &self,
        search: &mut Search,
        bound: &Bound,
        limit: f64,
        cost: impl Fn(&Piece) -> Option<f64>,
    ) -> Option<(f64, u32)> {
        let Search { stack, last } = search;
        // Costs above this are out: the limit, then the best cost so far.
        let mut most = above(limit);
        let mut best: Option<(f64, u32)> = None;
        let mut found = None;
        if let Some((leaf, lane)) = *last {
            let piece = self.leaves[leaf as usize].piece(lane as usize);
            if let Some(cost) = cost(&piece)
                && cost <= limit
            {
                best = Some((cost, piece.facility));
                found = *last;
                most = above(cost);
            }
        }
        stack.clear();
        if let Some(root) = self.levels.len().checked_sub(1) {
            stack.push(Entry {
                bound: f32::NEG_INFINITY,
                level: root as u32 + 1,
                index: 0,
            });
        }
        while let Some(entry) = stack.pop() {
            if entry.bound > most {
                continue;
            }
            let index = entry.index as usize;
            let Some(level) = (entry.level as usize).checked_sub(1) else {
                let leaf = &self.leaves[index];
                let bounds = bound.lanes(&leaf.boxes());
                for (lane, bound) in bounds.into_iter().enumerate() {
                    if bound > most {
                        continue;
                    }
                    let piece = leaf.piece(lane);
                    let Some(cost) = cost(&piece) else {
                        continue;
                    };
                    let better = match best {
                        None => cost <= limit,
                        Some((least, facility)) => {
                            cost < least || (cost == least && piece.facility < facility)
                        }
                    };
                    if better {
                        best = Some((cost, piece.facility));
                        found = Some((entry.index, lane as u32));
                        most = above(cost);
                    }
                }
                continue;
            };
            let bounds = bound.lanes(&self.levels[level][index]);
            // The nearest child on top.
            let from = stack.len();
            for (lane, bound) in bounds.into_iter().enumerate() {
                if bound > most {
                    continue;
                }
                let child = Entry {
                    bound,
                    level: level as u32,
                    index: (index * FANOUT + lane) as u32,
                };
                let at = stack[from..]
                    .iter()
                    .rposition(|other| other.bound >= bound)
                    .map_or(from, |other| from + other + 1);
                stack.insert(at, child);
            }
        }
        *last = found.or(*last);
        best
    }
}

/// Each piece's place on the curve (high half) with its index (low half),
/// sorted.
fn hilbert_order(pieces: &[Piece]) -> Vec<u64> {
    // Twice the midpoints, and their box.
    let middle = |piece: &Piece| [piece.x[0] + piece.x[1], piece.y[0] + piece.y[1]];
    let outside = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    let join = |a: [f32; 4], b: [f32; 4]| {
        [
            least(a[0], b[0]),
            least(a[1], b[1]),
            most(a[2], b[2]),
            most(a[3], b[3]),
        ]
    };
    let [x0, y0, x1, y1] = pieces
        .par_iter()
        .with_min_len(BUILD_CHUNK * FANOUT)
        .map(|piece| {
            let [x, y] = middle(piece);
            [x, y, x, y]
        })
        .reduce(|| outside, join);
    let side = most(x1 - x0, y1 - y0);
    let scale = if side > 0.0 { 65_535.0 / side } else { 0.0 };
    let order: Vec<u64> = pieces
        .par_iter()
        .with_min_len(BUILD_CHUNK * FANOUT)
        .enumerate()
        .map(|(index, piece)| {
            let [x, y] = middle(piece);
            let place = hilbert(((x - x0) * scale) as u32, ((y - y0) * scale) as u32);
            u64::from(place) << 32 | index as u64
        })
        .collect();
    sort_keys(order)
}

/// The place of (`x`, `y`), 16 bits each, on the Hilbert curve through their
/// square, four bits of each at a time.
fn hilbert(x: u32, y: u32) -> u32 {
    let (x, y) = (x.min(0xffff), y.min(0xffff));
    let mut place = 0;
    let mut turn = 0;
    for shift in [12, 8, 4, 0] {
        let step = HILBERT[turn][(x >> shift & 15) as usize][(y >> shift & 15) as usize];
        place = place << 8 | u32::from(step[0]);
        turn = step[1] as usize;
    }
    place
}

/// For each turn of a square and each of its 16 × 16 parts, the part's place
/// on the curve through the square and the part's own turn. A turn's bit 0
/// mirrors both axes and its bit 1 swaps them.
static HILBERT: [[[[u8; 2]; 16]; 16]; 4] = {
    let mut table = [[[[0; 2]; 16]; 16]; 4];
    let mut index = 0;
    while index < 4 * 16 * 16 {
        let (from, column, row) = (index >> 8, index >> 4 & 15, index & 15);
        let (mut turn, mut place) = (from, 0);
        let mut bit = 4;
        while bit > 0 {
            bit -= 1;
            let mirror = turn & 1;
            let (mut x, mut y) = (column >> bit & 1 ^ mirror, row >> bit & 1 ^ mirror);
            if turn & 2 != 0 {
                (x, y) = (y, x);
            }
            place = place << 2 | (3 * x) ^ y;
            // The curve enters and leaves each quadrant as it does the
            // whole square once the two low ones are turned.
            if y == 0 {
                turn ^= 2 | x;
            }
        }
        table[from][column][row] = [place as u8, turn as u8];
        index += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::*;

    const OFF_ROAD: OffRoad = OffRoad {
        s_per_m: 2.0,
        max_m: 1_000.0,
    };

    /// Even numbers in 0..1, the same in every run.
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as f64 / (1u64 << 31) as f64) as f32
        }

        fn below(&mut self, count: u32) -> u32 {
            (self.next() * count as f32) as u32
        }
    }

    /// Checks the tree's answers at `at` against a scan of every piece.
    fn check(
        pieces: &[Piece],
        tree: &Tree,
        [by_time, by_distance]: &mut [Search; 2],
        local: &Local,
        at: [f64; 2],
        off_road: OffRoad,
        limit_s: f64,
    ) {
        let fastest = pieces
            .iter()
            .filter_map(|piece| Some((piece.cost(local, at, off_road)?, piece.facility)))
            .filter(|(cost, _)| *cost <= limit_s)
            .min_by(|l, r| l.0.total_cmp(&r.0).then(l.1.cmp(&r.1)));
        assert_eq!(
            tree.fastest(by_time, local, at, off_road, limit_s),
            fastest,
            "{at:?}"
        );
        let nearest = pieces
            .iter()
            .map(|piece| piece.distance(local, at))
            .filter(|distance| *distance <= off_road.max_m)
            .min_by(f64::total_cmp);
        assert_eq!(
            tree.nearest(by_distance, local, at, off_road.max_m),
            nearest,
            "{at:?}"
        );
    }

    #[test]
    fn the_tree_finds_the_brute_force_minimum() {
        let mut numbers = Numbers(12_345);
        // Around each size that fills a leaf, a node or a level.
        for count in [0, 1, 2, 15, 16, 17, 255, 256, 257, 2_000, 4_097] {
            let pieces: Vec<Piece> = (0..count)
                .map(|facility| {
                    let mut centred = |side: f32| (numbers.next() - 0.5) * side;
                    let (x, y) = (centred(6_000.0), centred(6_000.0));
                    let (dx, dy) = (centred(200.0), centred(200.0));
                    let t = numbers.next() * 600.0;
                    Piece {
                        x: [x, x + dx],
                        y: [y, y + dy],
                        t: [t, t + numbers.next() * 60.0],
                        facility,
                    }
                })
                .collect();
            let tree = Tree::new(&pieces);
            let mut searches = Default::default();
            for query in 0..200 {
                let local = Local {
                    sx: 1.0 + f64::from(query % 5) / 10.0,
                };
                let mut place = || f64::from(numbers.next() - 0.5) * 8_000.0;
                let at = [place(), place()];
                let limit_s = f64::from(numbers.next()) * 2_000.0;
                check(&pieces, &tree, &mut searches, &local, at, OFF_ROAD, limit_s);
            }
        }
    }

    #[test]
    fn ties_go_to_the_lowest_facility() {
        // Pieces on a coarse lattice, many of them the same but for their
        // facility, some of them points, seen from lattice points along a
        // row as a raster's cells are.
        let mut numbers = Numbers(99);
        let pieces: Vec<Piece> = (0..3_000)
            .map(|_| {
                let mut lattice = |side: u32| (numbers.below(side) * 50) as f32;
                let (x, y) = (lattice(12), lattice(12));
                let (dx, dy) = (lattice(2), lattice(2));
                let t = lattice(3);
                Piece {
                    x: [x, x + dx],
                    y: [y, y + dy],
                    t: [t, t],
                    facility: numbers.below(40),
                }
            })
            .collect();
        let tree = Tree::new(&pieces);
        for off_road in [
            OFF_ROAD,
            OffRoad {
                s_per_m: 0.1,
                max_m: 75.0,
            },
        ] {
            let mut searches = Default::default();
            for y in -4..30 {
                for x in -4..30 {
                    let at = [f64::from(x) * 25.0, f64::from(y) * 25.0];
                    for limit_s in [50.0, 1_000.0] {
                        check(
                            &pieces,
                            &tree,
                            &mut searches,
                            &Local { sx: 1.0 },
                            at,
                            off_road,
                            limit_s,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bounds_hold_far_from_the_origin() {
        // Coordinates where an `f32` steps by several centimetres.
        let mut numbers = Numbers(7);
        for _ in 0..2_000 {
            let far = 700_000.0;
            let mut place = || far + numbers.next() * 40.0;
            let piece = Piece {
                x: [place(), place()],
                y: [-place(), -place()],
                t: [numbers.next() * 9.0, numbers.next() * 9.0],
                facility: 0,
            };
            let local = Local {
                sx: 1.0 + f64::from(numbers.next()),
            };
            let mut place = || f64::from(far) + f64::from(numbers.next()) * 40.0;
            let at = [place(), -place()];
            let boxes = Leaf::new(std::iter::once(piece)).boxes();
            let cost = piece.cost(&local, at, OFF_ROAD).unwrap();
            let timed = Bound::new(far, &local, at, OFF_ROAD, true).lanes(&boxes);
            assert!(f64::from(timed[0]) <= cost);
            let straight = OffRoad {
                s_per_m: 1.0,
                ..OFF_ROAD
            };
            let distance = Bound::new(far, &local, at, straight, false).lanes(&boxes);
            assert!(f64::from(distance[0]) <= piece.distance(&local, at));
            assert_eq!(timed[1], f32::INFINITY);
        }
    }

    #[test]
    fn the_curve_visits_neighbours_in_turn() {
        // The first 4,096 places fill a 64 × 64 square, each a step from
        // the last.
        let mut cells: Vec<(u32, u32, u32)> = (0..64)
            .flat_map(|x| (0..64).map(move |y| (hilbert(x, y), x, y)))
            .collect();
        cells.sort_unstable();
        for (place, pair) in cells.windows(2).enumerate() {
            let ((from, x0, y0), (to, x1, y1)) = (pair[0], pair[1]);
            assert_eq!((from, to), (place as u32, place as u32 + 1));
            assert_eq!(x0.abs_diff(x1) + y0.abs_diff(y1), 1);
        }
    }
}
