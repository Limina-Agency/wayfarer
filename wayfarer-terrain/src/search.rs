//! Least-cost search on an incident surface: 16-connected integer Dijkstra and A*, canonical
//! paths and route confidence.
//!
//! Edge cost (microseconds) of a move of length L mm through the cells it crosses (the two end
//! cells, plus the two cells a knight move passes between them):
//!
//! ```text
//! cost = round(L * sum(t) * unit_us / (n * rel(grade)))
//! ```
//!
//! with `rel` the profile's per-mille speed for the move's grade (whole percent from the heights
//! at its ends). Slope is not baked into the surface because it depends on the direction of
//! travel. A knight move needs both crossed cells passable, so a 4-connected barrier line cannot
//! be jumped. Ties are broken by cell index, so every result is deterministic.

use crate::lattice::{BLOCK, BlockId, TICKS_PER_DEG, div_round, div_round_i64};
use crate::profile::Rules;
use crate::surface::{SBlock, SRC_BASE, SRC_TEAM, Surface};
use crate::terrain::{DEM_NONE, Terrain};
use crate::{Error, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// Mean Earth radius (IUGG), mm.
pub const EARTH_R_MM: f64 = 6_371_008_800.0;

/// Ground length (mm) of `ticks` of longitude at latitude `lat` ticks.
pub fn dx_mm(lat: i64, ticks: i64) -> i64 {
    let phi = lat as f64 / TICKS_PER_DEG as f64 * core::f64::consts::PI / 180.0;
    libm::round(
        ticks as f64 / TICKS_PER_DEG as f64 * core::f64::consts::PI / 180.0
            * EARTH_R_MM
            * libm::cos(phi),
    ) as i64
}

/// Ground length (mm) of `ticks` of latitude.
pub fn dy_mm(ticks: i64) -> i64 {
    libm::round(ticks as f64 / TICKS_PER_DEG as f64 * core::f64::consts::PI / 180.0 * EARTH_R_MM)
        as i64
}

/// The 16 moves (dr, dc): 4 orthogonal, 4 diagonal, 8 knight.
pub const MOVES: [(i32, i32); 16] = [
    (0, 1),
    (1, 0),
    (0, -1),
    (-1, 0),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
    (1, 2),
    (2, 1),
    (2, -1),
    (1, -2),
    (-1, -2),
    (-2, -1),
    (-2, 1),
    (-1, 2),
];

/// The two cells a knight move passes between, relative to its start.
fn crossed(dr: i32, dc: i32) -> Option<[(i32, i32); 2]> {
    if dr.abs() == 1 && dc.abs() == 2 {
        Some([(0, dc / 2), (dr, dc / 2)])
    } else if dr.abs() == 2 && dc.abs() == 1 {
        Some([(dr / 2, 0), (dr / 2, dc)])
    } else {
        None
    }
}

/// floor(sqrt(n)), exact: the f64 estimate is corrected in u128.
fn isqrt(n: u64) -> u64 {
    let mut x = (n as f64).sqrt() as u128;
    let n = n as u128;
    while x * x > n {
        x -= 1;
    }
    while (x + 1) * (x + 1) <= n {
        x += 1;
    }
    x as u64
}

/// A surface's planes and the terrain's heights on the dense rectangle of posts its blocks span
/// (rows from the south). Posts of blocks the surface does not hold are impassable.
pub struct Grid {
    pub spacing: i64,
    /// First block row and column of the rectangle.
    pub bi0: i64,
    pub bj0: i64,
    /// Rows and columns of posts.
    pub h: usize,
    pub w: usize,
    pub dm: Vec<i32>,
    /// Per profile.
    pub t: Vec<Vec<u16>>,
    pub risk: Vec<Vec<u8>>,
    pub cert: Vec<u8>,
    /// [`SRC_BASE`], [`SRC_TEAM`], else 1 + index into the surface header's applied list.
    pub src: Vec<u8>,
    pub rules: Vec<Rules>,
    /// Per profile, the least time per metre of a passable post: what the bound of
    /// [`Graph::h`] rests on. Kept here because reading a whole plane takes longer than most
    /// searches.
    t_min: Vec<u16>,
    lengths: Lengths,
}

/// The lengths of every move on a grid, which its rows' latitudes decide.
struct Lengths {
    /// Move lengths (mm) per half-row k = 2r + dr (+2) (the move's mid-latitude) and move.
    of: Vec<[u32; 16]>,
    dy_mm: i64,
    dx_min_mm: i64,
}

impl Lengths {
    /// For `h` rows `spacing` ticks apart, the first at `lat0` ticks.
    fn new(lat0: i64, spacing: i64, h: usize) -> Lengths {
        let dy = dy_mm(spacing);
        let mut of = Vec::with_capacity(2 * h + 4);
        let mut dx_min = i64::MAX;
        for k in -2..(2 * h as i64 + 2) {
            let lat2 = lat0 * 2 + k * spacing; // half-ticks
            let dx = dx_mm(lat2 / 2, spacing);
            dx_min = dx_min.min(dx);
            let mut l = [0u32; 16];
            for (m, &(dr, dc)) in MOVES.iter().enumerate() {
                l[m] = isqrt(((dr as i64 * dy).pow(2) + (dc as i64 * dx).pow(2)) as u64) as u32;
            }
            of.push(l);
        }
        Lengths {
            of,
            dy_mm: dy,
            dx_min_mm: dx_min,
        }
    }
}

impl Grid {
    pub fn new(ter: &Terrain, s: &Surface) -> Result<Grid> {
        if s.h.terrain != ter.hash() || s.h.spacing as i64 != ter.spacing().ticks() {
            return Err(Error::invalid("the surface was not built on this terrain"));
        }
        let ids: Vec<BlockId> = s.blocks.values().map(|b| b.0).collect();
        if ids.is_empty() {
            return Err(Error::invalid("the surface has no blocks"));
        }
        let (bi0, bi1) = (
            ids.iter().map(|b| b.bi).min().unwrap() as i64,
            ids.iter().map(|b| b.bi).max().unwrap() as i64,
        );
        let (bj0, bj1) = (
            ids.iter().map(|b| b.bj).min().unwrap() as i64,
            ids.iter().map(|b| b.bj).max().unwrap() as i64,
        );
        let (h, w) = (
            (bi1 - bi0 + 1) as usize * BLOCK,
            (bj1 - bj0 + 1) as usize * BLOCK,
        );
        let n = h * w;
        let rules = s.rules();
        let np = rules.len();
        let mut g = Grid {
            spacing: ter.spacing().ticks(),
            bi0,
            bj0,
            h,
            w,
            dm: vec![0; n],
            t: vec![vec![0; n]; np],
            risk: vec![vec![255; n]; np],
            cert: vec![0; n],
            src: vec![SRC_BASE; n],
            rules,
            t_min: vec![u16::MAX; np],
            lengths: Lengths::new(
                bi0 * BLOCK as i64 * ter.spacing().ticks(),
                ter.spacing().ticks(),
                h,
            ),
        };
        let pos: BTreeMap<[u8; 32], u8> =
            s.h.applied
                .iter()
                .enumerate()
                .map(|(k, a)| (a.hash, k as u8 + 1))
                .collect();
        // The blocks by their row in the grid, each with its terrain index, first column and
        // the grid's source of every source of its own.
        let mut rows = Vec::new();
        rows.resize_with(h / BLOCK, Vec::new);
        for (id, sb) in s.blocks.values() {
            let k = ter
                .block_index(*id)
                .ok_or_else(|| Error::invalid("surface block outside the terrain"))?;
            let mut source = [None; 256];
            source[SRC_BASE as usize] = Some(SRC_BASE);
            source[SRC_TEAM as usize] = Some(SRC_TEAM);
            for (own, hash) in source[1..].iter_mut().zip(&sb.table) {
                *own = own.or(pos.get(hash).copied());
            }
            if sb.src.iter().any(|&src| source[src as usize].is_none()) {
                return Err(Error::invalid(
                    "block table names a layer the header does not",
                ));
            }
            rows[(id.bi as i64 - bi0) as usize].push(Placed {
                sb,
                k,
                column: (id.bj as i64 - bj0) as usize * BLOCK,
                source: source.map(|src| src.unwrap_or(SRC_BASE)),
            });
            for (least, prof) in g.t_min.iter_mut().zip(&sb.prof) {
                // 0 is impassable: one less than it is the largest u16.
                let low = prof
                    .t
                    .iter()
                    .fold(u16::MAX, |m, t| m.min(t.wrapping_sub(1)));
                *least = (*least).min(low.saturating_add(1));
            }
        }
        place(&mut g.dm, w, &rows, |b, to, q| {
            to.copy_from_slice(&ter.dm(b.k)[q]);
        });
        place(&mut g.cert, w, &rows, |b, to, q| {
            to.copy_from_slice(&b.sb.cert[q]);
        });
        place(&mut g.src, w, &rows, |b, to, q| {
            for (to, src) in to.iter_mut().zip(&b.sb.src[q]) {
                *to = b.source[*src as usize];
            }
        });
        for p in 0..np {
            place(&mut g.t[p], w, &rows, |b, to, q| {
                to.copy_from_slice(&b.sb.prof[p].t[q]);
            });
            place(&mut g.risk[p], w, &rows, |b, to, q| {
                to.copy_from_slice(&b.sb.prof[p].risk[q]);
            });
        }
        Ok(g)
    }

    /// The cell of global post (i, j), if it is in the rectangle.
    pub fn cell_of(&self, i: i64, j: i64) -> Option<usize> {
        let (r, c) = (i - self.bi0 * BLOCK as i64, j - self.bj0 * BLOCK as i64);
        (r >= 0 && c >= 0 && (r as usize) < self.h && (c as usize) < self.w)
            .then(|| r as usize * self.w + c as usize)
    }

    /// The global post (i, j) of a cell.
    pub fn post_of(&self, cell: usize) -> (i64, i64) {
        (
            (cell / self.w) as i64 + self.bi0 * BLOCK as i64,
            (cell % self.w) as i64 + self.bj0 * BLOCK as i64,
        )
    }

    /// The index of a profile by name.
    pub fn profile(&self, name: &str) -> Option<usize> {
        self.rules.iter().position(|r| r.p.name == name)
    }
}

/// A surface block and its place in a grid: see [`Grid::new`].
struct Placed<'s> {
    sb: &'s SBlock,
    k: usize,
    column: usize,
    source: [u8; 256],
}

/// Fills a grid's plane, `w` posts wide, from the blocks of every block row, on every thread:
/// `copy` writes a row of a block, its posts `q`.
fn place<T: Send>(
    plane: &mut [T],
    w: usize,
    rows: &[Vec<Placed>],
    copy: impl Fn(&Placed, &mut [T], std::ops::Range<usize>) + Sync,
) {
    plane
        .par_chunks_mut(w * BLOCK)
        .zip(rows)
        .for_each(|(part, blocks)| {
            for (r, row) in part.chunks_exact_mut(w).enumerate() {
                for b in blocks {
                    let to = &mut row[b.column..b.column + BLOCK];
                    copy(b, to, r * BLOCK..(r + 1) * BLOCK);
                }
            }
        });
}

/// What a move costs (µs) before the division: `whole / part`, rounded down, and at least 1.
#[derive(Clone, Copy)]
struct Price {
    whole: u64,
    part: u64,
}

impl Price {
    /// Of a move of `l` mm between heights `from` and `to`, over `n` cells whose times per
    /// metre add up to `sum`.
    #[inline(always)]
    fn new(l: u64, sum: u64, n: u64, from: i32, to: i32, grade_rel: &[u32], unit_us: u64) -> Price {
        let g = if from == DEM_NONE || to == DEM_NONE {
            0
        } else {
            div_round_i64((to as i64 - from as i64) * 100 * 100, l as i64).clamp(-100, 100)
        };
        let rel = grade_rel[(g + 100) as usize] as u64;
        let (num, den) = (l * sum * unit_us, n * rel); // < 2^50 for valid profiles
        Price {
            whole: 2 * num + den,
            part: 2 * den,
        }
    }

    #[inline(always)]
    fn us(self) -> u64 {
        (self.whole / self.part).max(1)
    }

    /// Whether the cost is above `us`: a multiplication, where the cost takes a division.
    #[inline(always)]
    fn above(self, us: u64) -> bool {
        us < 1 << 40 && self.whole >= self.part * (us + 1)
    }
}

/// The move graph of one profile on a grid.
pub struct Graph<'a> {
    pub g: &'a Grid,
    pub rules: &'a Rules,
    pub t: &'a [u16],
    /// Move lengths (mm) per half-row k = 2r + dr (+2) (the move's mid-latitude) and move.
    pub len: &'a [[u32; 16]],
    dy_mm: i64,
    dx_min_mm: i64,
    t_min: u64,
    rel_max: u64,
}

impl<'a> Graph<'a> {
    pub fn new(g: &'a Grid, prof: usize) -> Graph<'a> {
        let t = &g.t[prof];
        let t_min = g.t_min[prof] as u64;
        let rules = &g.rules[prof];
        let rel_max = *rules.p.grade_rel.iter().max().expect("201 grades") as u64;
        Graph {
            g,
            rules,
            t,
            len: &g.lengths.of,
            dy_mm: g.lengths.dy_mm,
            dx_min_mm: g.lengths.dx_min_mm,
            t_min,
            rel_max,
        }
    }

    /// Length (mm) of move `m` from row `r`.
    pub fn move_len(&self, r: usize, m: usize) -> u64 {
        self.len[(2 * r as i64 + MOVES[m].0 as i64 + 2) as usize][m] as u64
    }

    /// Cost (µs) of move `m` from cell (r, c) and the cell it reaches, or None.
    #[inline]
    pub fn cost(&self, r: usize, c: usize, m: usize) -> Option<(usize, u64)> {
        let (dr, dc) = MOVES[m];
        let (nr, nc) = (r as i64 + dr as i64, c as i64 + dc as i64);
        if nr < 0 || nc < 0 || nr >= self.g.h as i64 || nc >= self.g.w as i64 {
            return None;
        }
        let w = self.g.w;
        let (a, z) = (r * w + c, nr as usize * w + nc as usize);
        let (ta, tz) = (self.t[a] as u64, self.t[z] as u64);
        if ta == 0 || tz == 0 {
            return None;
        }
        let (mut sum, mut n) = (ta + tz, 2u64);
        if let Some(x) = crossed(dr, dc) {
            for (er, ec) in x {
                let tx = self.t
                    [(r as i64 + er as i64) as usize * w + (c as i64 + ec as i64) as usize]
                    as u64;
                if tx == 0 {
                    return None;
                }
                sum += tx;
                n += 1;
            }
        }
        let l = self.move_len(r, m);
        let price = Price::new(
            l,
            sum,
            n,
            self.g.dm[a],
            self.g.dm[z],
            &self.rules.p.grade_rel,
            self.rules.p.unit_us,
        );
        Some((z, price.us()))
    }

    /// An admissible, consistent lower bound (µs) from cell i to cell j.
    #[inline]
    pub fn h(&self, i: usize, j: usize) -> u64 {
        let w = self.g.w as i64;
        let (dr, dc) = (
            (i as i64 / w - j as i64 / w).abs(),
            (i as i64 % w - j as i64 % w).abs(),
        );
        let l = isqrt(((dr * self.dy_mm).pow(2) + (dc * self.dx_min_mm).pow(2)) as u64);
        // 0.999: room for the rounding of lengths and costs
        (l * self.t_min * self.rules.p.unit_us / self.rel_max) * 999 / 1000
    }

    /// The shortest move, mm.
    fn least_len(&self) -> i64 {
        self.dy_mm.min(self.dx_min_mm) - 1
    }

    /// A lower bound (µs) on what any move costs.
    fn least_move_us(&self) -> u64 {
        let l = self.least_len().max(0) as u64;
        l * self.t_min * self.rules.p.unit_us / self.rel_max
    }

    /// The bound of [`Graph::h`] towards cell `target`, or none where rounding could break it:
    /// a move's length loses up to 1 mm and its cost up to half a microsecond, which the 0.999
    /// has to cover on the shortest move.
    fn straight_to(&self, target: usize) -> Option<Straight> {
        let us_per_mm = (self.t_min * self.rules.p.unit_us) as f64 / self.rel_max as f64;
        let w = self.g.w;
        (self.least_len() as f64 * us_per_mm >= 1000.0 * us_per_mm + 500.0).then(|| Straight {
            target,
            r: (target / w) as i64,
            c: (target % w) as i64,
            dy: self.dy_mm as f64,
            dx: self.dx_min_mm as f64,
            us_per_mm: us_per_mm * 0.999,
        })
    }
}

/// Buckets the queue holds open: costs this many bucket widths ahead of the least open one wait
/// in a list of their own. A power of two.
const WINDOW: u64 = 1024;

/// The cells still to settle, by bucket of their key (cost, plus the bound in A*), each bucket
/// in no order. With buckets no wider than the cheapest move, a cell taken from the least open
/// bucket has its final cost, so the order within a bucket changes nothing; with wider ones a
/// cell may be taken again after a later, better cost.
struct Queue {
    buckets: Vec<Vec<u32>>,
    /// A bit per bucket that holds something.
    used: [u64; WINDOW as usize / 64],
    /// Cells beyond the window, with their keys, and the least bucket among them.
    far: Vec<(u64, u32)>,
    far_least: u64,
    shift: u32,
    /// The least open bucket: every key below it is settled.
    at: u64,
}

impl Queue {
    fn new() -> Queue {
        Queue {
            buckets: vec![Vec::new(); WINDOW as usize],
            used: [0; WINDOW as usize / 64],
            far: Vec::new(),
            far_least: u64::MAX,
            shift: 0,
            at: 0,
        }
    }

    /// Empties the queue for keys from `start` on, in buckets at most `width` wide.
    fn reset(&mut self, start: u64, width: u64) {
        for (word, used) in self.used.iter_mut().enumerate() {
            while *used != 0 {
                let bit = used.trailing_zeros() as usize;
                self.buckets[word * 64 + bit].clear();
                *used &= *used - 1;
            }
        }
        self.far.clear();
        self.far_least = u64::MAX;
        self.shift = width.max(1).ilog2();
        self.at = start >> self.shift;
    }

    #[inline]
    fn push(&mut self, key: u64, cell: u32) {
        // A key below the open bucket joins it: it is the least there is.
        let bucket = (key >> self.shift).max(self.at);
        if bucket - self.at < WINDOW {
            let slot = (bucket % WINDOW) as usize;
            self.used[slot / 64] |= 1 << (slot % 64);
            self.buckets[slot].push(cell);
        } else {
            self.far_least = self.far_least.min(bucket);
            self.far.push((key, cell));
        }
    }

    /// The next cell, from the least bucket that holds one; none from bucket `end` on.
    #[inline]
    fn pop(&mut self, end: u64) -> Option<u32> {
        loop {
            if self.at >= end {
                return None;
            }
            let slot = (self.at % WINDOW) as usize;
            if let Some(cell) = self.buckets[slot].pop() {
                return Some(cell);
            }
            self.used[slot / 64] &= !(1 << (slot % 64));
            if !self.advance() {
                return None;
            }
        }
    }

    /// The least bucket that holds something.
    fn next(&mut self) -> Option<u64> {
        let slot = (self.at % WINDOW) as usize;
        (!self.buckets[slot].is_empty() || self.advance()).then_some(self.at)
    }

    /// Opens the next bucket that holds something; false when nothing is left.
    fn advance(&mut self) -> bool {
        let words = self.used.len();
        let from = (self.at % WINDOW) as usize;
        // The words from the open bucket's on, its own again at the end for the buckets
        // before it.
        let next = (0..=words).find_map(|k| {
            let word = (from / 64 + k) % words;
            let mut used = self.used[word];
            if k == 0 {
                used &= u64::MAX << (from % 64);
            }
            (used != 0).then(|| (word * 64) as u64 + u64::from(used.trailing_zeros()))
        });
        let near = next.map_or(u64::MAX, |slot| {
            self.at + (slot + WINDOW - from as u64) % WINDOW
        });
        if near == u64::MAX && self.far.is_empty() {
            return false;
        }
        self.at = near.min(self.far_least);
        // What the window now reaches moves into it.
        if self.far_least - self.at < WINDOW {
            self.far_least = u64::MAX;
            for (key, cell) in std::mem::take(&mut self.far) {
                self.push(key, cell);
            }
        }
        true
    }
}

/// Reusable search state.
pub struct Search {
    /// Per cell, the complement of `cost << 1 | settled`, so that 0 is a cell not reached: a new
    /// state is zero pages the system hands out as a search touches them.
    state: Vec<u64>,
    /// The cells the last run may have reached: its grid's width, and the first and last row
    /// and column. Cleared before the next run.
    touched: Option<(usize, [usize; 4])>,
    /// One per strip.
    queues: Vec<Queue>,
    pub settled: u64,
    pub pushes: u64,
}

/// The cost in a cell's state (`u64::MAX >> 1` where not reached).
#[inline(always)]
fn cost_in(state: u64) -> u64 {
    !state >> 1
}

/// What a run carries along with each cell's cost: nothing, or a tag that settles ties.
trait Tags {
    fn of(&self, cell: usize) -> u32;
    fn set(&mut self, cell: usize, tag: u32);
}

struct Untagged;

impl Tags for Untagged {
    #[inline(always)]
    fn of(&self, _: usize) -> u32 {
        0
    }
    #[inline(always)]
    fn set(&mut self, _: usize, _: u32) {}
}

impl Tags for &mut [u32] {
    #[inline(always)]
    fn of(&self, cell: usize) -> u32 {
        self[cell]
    }
    #[inline(always)]
    fn set(&mut self, cell: usize, tag: u32) {
        self[cell] = tag;
    }
}

/// Where a run may stop, and what steers it there.
trait Goal {
    /// The bound added to the cost of cell (r, c).
    fn bound(&self, r: i64, c: i64) -> u64;
    /// The cell to reach.
    fn target(&self) -> Option<usize>;
}

/// No steering: cells in order of their cost.
struct Plain(Option<usize>);

impl Goal for Plain {
    #[inline(always)]
    fn bound(&self, _: i64, _: i64) -> u64 {
        0
    }
    fn target(&self) -> Option<usize> {
        self.0
    }
}

/// A*: a lower bound on the cost to the target, from the straight line at the least time per
/// metre.
struct Straight {
    target: usize,
    r: i64,
    c: i64,
    dy: f64,
    dx: f64,
    us_per_mm: f64,
}

impl Goal for Straight {
    #[inline(always)]
    fn bound(&self, r: i64, c: i64) -> u64 {
        let (y, x) = ((r - self.r) as f64 * self.dy, (c - self.c) as f64 * self.dx);
        ((y * y + x * x).sqrt() * self.us_per_mm) as u64
    }
    fn target(&self) -> Option<usize> {
        Some(self.target)
    }
}

/// A move as the search takes it: the offsets of the cell it reaches and of the two it passes
/// between (its start, twice, for a move that passes none), and the cells its time is shared
/// over.
#[derive(Clone, Copy, Default)]
struct Step {
    to: isize,
    by: [isize; 2],
    knight: bool,
}

impl Search {
    pub fn new(n: usize) -> Self {
        Search {
            state: vec![0; n],
            touched: None,
            queues: Vec::new(),
            settled: 0,
            pushes: 0,
        }
    }

    /// Cost (µs) from the last run's source to cell i; `u64::MAX` if not reached.
    #[inline]
    pub fn d(&self, i: usize) -> u64 {
        match self.state[i] {
            0 => u64::MAX,
            state => cost_in(state),
        }
    }

    /// Dijkstra (`astar = false`) or A* to `target`; with no target, the full field. Returns the
    /// target's cost (or `Some(0)` for a full field, `None` if the target is unreachable).
    /// Every cell on a least-cost path to the target then has its final cost, so [`path`] reads
    /// the canonical path after either.
    pub fn run(
        &mut self,
        g: &Graph,
        src: usize,
        target: Option<usize>,
        astar: bool,
    ) -> Option<u64> {
        let never = || Ok::<(), std::convert::Infallible>(());
        let Ok(cost) = self.run_until(g, src, target, astar, never);
        cost
    }

    /// [`Search::run`], with `poll` called every 65,536 cells settled; its error ends the run.
    fn run_until<E>(
        &mut self,
        g: &Graph,
        src: usize,
        target: Option<usize>,
        astar: bool,
        poll: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Option<u64>, E> {
        self.clear();
        if g.t[src] == 0 {
            return Ok(None);
        }
        match target.filter(|_| astar).and_then(|t| g.straight_to(t)) {
            Some(goal) => self.spread::<false, _>(g, src, goal, MOST_US, poll)?,
            None => self.spread::<false, _>(g, src, Plain(target), MOST_US, poll)?,
        }
        Ok(match target {
            None => Some(0),
            Some(target) => Some(self.d(target)).filter(|&d| d != u64::MAX),
        })
    }

    /// Settles cells from `at` on, on this thread.
    fn spread<const REVERSE: bool, E>(
        &mut self,
        g: &Graph,
        at: usize,
        goal: impl Goal,
        limit_us: u64,
        poll: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let (w, h) = (g.g.w, g.g.h);
        if self.queues.is_empty() {
            self.queues.push(Queue::new());
        }
        let queue = &mut self.queues[0];
        let key = goal.bound((at / w) as i64, (at % w) as i64);
        queue.reset(key, g.least_move_us());
        queue.push(key, at as u32);
        let mut strip = Strip::new(g, 0..h, &mut self.state[..w * h], Untagged, queue);
        strip.offer(at, 0, 0);
        let whole = goal.target().is_none();
        let done = strip.settle::<REVERSE, E>(g, goal, limit_us, u64::MAX, poll);
        let (area, reached) = (around(strip.area, (at / w, at % w)), strip.reached);
        (self.settled, self.pushes) = (strip.settled, strip.pushes);
        if whole && done.is_ok() {
            self.settled = reached;
        }
        self.touch(g, area);
        done
    }

    /// Keeps the cells a run may have reached: those it settled and all a move away.
    fn touch(&mut self, g: &Graph, [r0, r1, c0, c1]: [usize; 4]) {
        if r0 <= r1 {
            let (h, w) = (g.g.h, g.g.w);
            let most = |at: usize, n: usize| (at + 2).min(n - 1);
            let area = [
                r0.saturating_sub(2),
                most(r1, h),
                c0.saturating_sub(2),
                most(c1, w),
            ];
            self.touched = Some((w, area));
        }
    }

    /// Forgets the last run.
    fn clear(&mut self) {
        if let Some((w, [r0, r1, c0, c1])) = self.touched.take() {
            for r in r0..=r1 {
                self.state[r * w + c0..=r * w + c1].fill(0);
            }
        }
        self.settled = 0;
        self.pushes = 0;
    }
}

/// Some whole rows of a grid with the state of their cells and the queue of those to settle:
/// what one thread searches. A search on one thread is one strip of every row.
struct Strip<'s, T> {
    /// The rows, and the first one's first cell, which `state` and `tags` start at.
    rows: std::ops::Range<usize>,
    base: usize,
    state: &'s mut [u64],
    tags: T,
    queue: &'s mut Queue,
    /// Cells of other strips a move reached, with their cost and tag.
    out: Vec<Seed>,
    /// The first and last row and column settled.
    area: [usize; 4],
    /// Cells reached, settled (again, if need be) and queued.
    reached: u64,
    settled: u64,
    pushes: u64,
}

/// No rows and columns settled.
const NOWHERE: [usize; 4] = [usize::MAX, 0, usize::MAX, 0];

fn around([r0, r1, c0, c1]: [usize; 4], (r, c): (usize, usize)) -> [usize; 4] {
    [r0.min(r), r1.max(r), c0.min(c), c1.max(c)]
}

/// Costs above half the range would not fit a state; no path comes near.
const MOST_US: u64 = (u64::MAX >> 1) - 1;

impl<'s, T: Tags> Strip<'s, T> {
    fn new(
        g: &Graph,
        rows: std::ops::Range<usize>,
        state: &'s mut [u64],
        tags: T,
        queue: &'s mut Queue,
    ) -> Self {
        Strip {
            base: rows.start * g.g.w,
            rows,
            state,
            tags,
            queue,
            out: Vec::new(),
            area: NOWHERE,
            reached: 0,
            settled: 0,
            pushes: 0,
        }
    }

    /// Takes in a cell of the strip at a cost, unless it has a better one; on a tie the lower
    /// tag counts. True when it did.
    #[inline(always)]
    fn offer(&mut self, cell: usize, cost: u64, tag: u32) -> bool {
        let at = cell - self.base;
        let known = self.state[at];
        let better = cost < cost_in(known) || (cost == cost_in(known) && tag < self.tags.of(at));
        if better {
            self.reached += u64::from(known == 0);
            self.state[at] = !(cost << 1);
            self.tags.set(at, tag);
        }
        better
    }

    /// Settles the queued cells, and what they reach in turn at `limit_us` at most, up to the
    /// bucket `end` or until the goal's target has its final cost. `REVERSE` walks every move
    /// towards the seeds. Calls `poll` now and then and stops with its error.
    #[inline(always)]
    fn settle<const REVERSE: bool, E>(
        &mut self,
        g: &Graph,
        goal: impl Goal,
        limit_us: u64,
        mut end: u64,
        mut poll: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let (w, h, base) = (g.g.w, g.g.h, self.base);
        let (t, dm) = (&g.t[..w * h], &g.g.dm[..w * h]);
        let rel = &g.rules.p.grade_rel[..];
        let unit = g.rules.p.unit_us;
        let rows = self.rows.clone();
        let steps: [Step; 16] = std::array::from_fn(|m| {
            let (dr, dc) = MOVES[m];
            let offset = |(r, c): (i32, i32)| r as isize * w as isize + c as isize;
            Step {
                to: offset((dr, dc)),
                by: crossed(dr, dc).map_or([0; 2], |cells| cells.map(offset)),
                knight: crossed(dr, dc).is_some(),
            }
        });
        while let Some(cell) = self.queue.pop(end) {
            let i = cell as usize;
            let state = self.state[i - base];
            if state & 1 == 0 {
                continue; // settled at this cost already
            }
            self.state[i - base] = state & !1;
            self.settled += 1;
            if self.settled.is_multiple_of(1 << 16) {
                poll()?;
            }
            let (cost, tag) = (cost_in(state), self.tags.of(i - base));
            let (r, c) = (i / w, i % w);
            self.area = around(self.area, (r, c));
            if goal.target() == Some(i) {
                // Everything whose key is not above the target's is still to settle.
                let key = cost + goal.bound(r as i64, c as i64);
                end = (key >> self.queue.shift).max(self.queue.at) + 1;
            }
            let inside = r >= rows.start + 2 && r + 2 < rows.end && c >= 2 && c + 2 < w;
            let (r, c) = (r as i64, c as i64);
            let (ti, di) = (t[i] as u64, dm[i]);
            if ti == 0 {
                continue; // a seed on impassable ground
            }
            for (m, step) in steps.iter().enumerate() {
                let (dr, dc) = MOVES[m];
                let (nr, nc) = (r + dr as i64, c + dc as i64);
                let mut ours = true;
                if !inside {
                    if nr < 0 || nc < 0 || nr >= h as i64 || nc >= w as i64 {
                        continue;
                    }
                    ours = rows.contains(&(nr as usize));
                }
                let z = i.wrapping_add_signed(step.to);
                let known = if ours {
                    cost_in(self.state[z - base])
                } else {
                    MOST_US
                };
                // A move costs at least 1, so a cell this cheap is no better off.
                if known <= cost || t[z] == 0 {
                    continue;
                }
                let (mut sum, mut cells) = (ti + t[z] as u64, 2);
                if step.knight {
                    let [a, b] = step.by.map(|by| t[i.wrapping_add_signed(by)] as u64);
                    if a == 0 || b == 0 {
                        continue;
                    }
                    sum += a + b;
                    cells = 4;
                }
                // A move and the same one walked back cross the same cells over the same
                // length: only the grade turns.
                let l = g.len[(2 * r + dr as i64 + 2) as usize][m] as u64;
                let (from, to) = if REVERSE { (dm[z], di) } else { (di, dm[z]) };
                let price = Price::new(l, sum, cells, from, to, rel, unit);
                if price.above(known - cost) {
                    continue;
                }
                let next = cost + price.us();
                if next > limit_us {
                    continue;
                }
                if !ours {
                    self.out.push(Seed {
                        cell: z,
                        cost_us: next,
                        tag,
                    });
                } else if self.offer(z, next, tag) {
                    self.queue.push(next + goal.bound(nr, nc), z as u32);
                    self.pushes += 1;
                }
            }
        }
        Ok(())
    }
}

/// Which way a [`Search::run_field`] runs: from its cell (each cell's cost is the least cost
/// from it) or to it (the least cost from each cell to it, every move costed in the direction
/// it is walked, so slopes count the way a walker meets them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toward {
    From,
    To,
}

/// A cell a field starts from: its cost there, and a tag every cell it reaches first takes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seed {
    pub cell: usize,
    pub cost_us: u64,
    pub tag: u32,
}

impl Search {
    /// The field of least costs from (`Toward::From`) or to (`Toward::To`) cell `at`, out to
    /// `limit_us`: cells whose cost is above it are left unreached (`d` = `u64::MAX`). Returns
    /// the number of cells settled. Read paths with [`path`] after `From` and with
    /// [`path_to`] after `To`.
    pub fn run_field(&mut self, g: &Graph, at: usize, toward: Toward, limit_us: u64) -> u64 {
        self.clear();
        if g.t[at] == 0 {
            return 0;
        }
        let limit = limit_us.min(MOST_US);
        let never = || Ok::<(), std::convert::Infallible>(());
        let Ok(()) = match toward {
            Toward::From => self.spread::<false, _>(g, at, Plain(None), limit, never),
            Toward::To => self.spread::<true, _>(g, at, Plain(None), limit, never),
        };
        self.settled
    }

    /// [`Search::run_field`] from many cells at once, each at its own cost: every cell gets the
    /// least cost over them, and in `tags` (one per cell of the grid) the tag of the seed it
    /// comes from, the lowest one on a tie. Entries of cells not reached are left alone. A seed
    /// on an impassable cell reaches nothing but itself. `seeds` hands every seed to the
    /// function it is given. `poll` is called every 65,536 cells settled; its error ends the
    /// run. Uses every thread of the current rayon pool; the result does not depend on how many
    /// there are.
    pub fn run_seeds<E: Send>(
        &mut self,
        g: &Graph,
        seeds: impl FnOnce(&mut dyn FnMut(Seed)),
        toward: Toward,
        limit_us: u64,
        tags: &mut [u32],
        poll: impl Fn() -> std::result::Result<(), E> + Sync,
    ) -> std::result::Result<u64, E> {
        self.clear();
        let (w, h) = (g.g.w, g.g.h);
        let limit = limit_us.min(MOST_US);
        let threads = rayon::current_num_threads();
        let strips = if threads == 1 {
            1
        } else {
            (STRIPS_PER_THREAD * threads).min(h / STRIP_ROWS).max(1)
        };
        let rows = h.div_ceil(strips);
        let strips = h.div_ceil(rows);
        if self.queues.len() < strips {
            self.queues.resize_with(strips, Queue::new);
        }
        let mut strips: Vec<Strip<&mut [u32]>> = self.state[..w * h]
            .chunks_mut(rows * w)
            .zip(tags[..w * h].chunks_mut(rows * w))
            .zip(&mut self.queues)
            .enumerate()
            .map(|(k, ((state, tags), queue))| {
                let rows = k * rows..((k + 1) * rows).min(h);
                Strip::new(g, rows, state, tags, queue)
            })
            .collect();
        // The seeds in place, and the cells they lie on, once each.
        let mut cells = Vec::new();
        let mut area = NOWHERE;
        let mut least = u64::MAX;
        seeds(&mut |seed| {
            let strip = &mut strips[seed.cell / w / rows];
            let before = strip.reached;
            if seed.cost_us <= limit && strip.offer(seed.cell, seed.cost_us, seed.tag) {
                least = least.min(seed.cost_us);
                if strip.reached > before {
                    area = around(area, (seed.cell / w, seed.cell % w));
                    cells.push(seed.cell as u32);
                }
            }
        });
        for strip in &mut strips {
            strip.queue.reset(least, g.least_move_us());
        }
        for cell in cells {
            let strip = &mut strips[cell as usize / w / rows];
            let cost = cost_in(strip.state[cell as usize - strip.base]);
            strip.queue.push(cost, cell);
        }
        // All strips as far as the same cost, then what crossed from one to another, and on.
        // What arrives late is settled again at its better cost, so the strips only decide how
        // often that happens, never the result.
        let mut done = Ok(());
        while done.is_ok()
            && let Some(at) = strips.iter_mut().filter_map(|s| s.queue.next()).min()
        {
            let end = if strips.len() == 1 {
                u64::MAX
            } else {
                at.saturating_add(STRIDE)
            };
            done = strips.par_iter_mut().try_for_each(|strip| match toward {
                Toward::From => strip.settle::<false, E>(g, Plain(None), limit, end, &poll),
                Toward::To => strip.settle::<true, E>(g, Plain(None), limit, end, &poll),
            });
            for k in 0..strips.len() {
                for seed in std::mem::take(&mut strips[k].out) {
                    let strip = &mut strips[seed.cell / w / rows];
                    if strip.offer(seed.cell, seed.cost_us, seed.tag) {
                        strip.queue.push(seed.cost_us, seed.cell as u32);
                    }
                }
            }
        }
        let (mut reached, mut pushes) = (0, 0);
        for strip in &strips {
            reached += strip.reached;
            pushes += strip.pushes;
            if strip.area[0] <= strip.area[1] {
                let [r0, r1, c0, c1] = strip.area;
                area = around(around(area, (r0, c0)), (r1, c1));
            }
        }
        drop(strips);
        self.touch(g, area);
        (self.settled, self.pushes) = (reached, pushes);
        done.map(|()| reached)
    }
}

/// Strips per thread in [`Search::run_seeds`], so that an empty part of a grid leaves no thread
/// idle, and the fewest rows a strip has.
const STRIPS_PER_THREAD: usize = 4;
const STRIP_ROWS: usize = 64;
/// Buckets the strips settle between looks at what crossed.
const STRIDE: u64 = 32;

/// The canonical path from `src` to `dst` after a [`Search::run_field`] `Toward::To` `dst`
/// reached `src`, as (from cell, move) steps in walking order: from src on, the successor v
/// with c(u, v) + d(v) = d(u), smallest cell index first.
pub fn path_to(g: &Graph, se: &Search, src: usize, dst: usize) -> Option<Vec<(usize, usize)>> {
    if se.d(src) == u64::MAX || se.d(dst) != 0 {
        return None;
    }
    let w = g.g.w;
    let mut out = Vec::new();
    let mut u = src;
    while u != dst {
        let (ur, uc) = (u / w, u % w);
        let mut best: Option<(usize, usize)> = None;
        for m in 0..16 {
            if let Some((v, c)) = g.cost(ur, uc, m)
                && se.d(v) != u64::MAX
                && se.d(v) + c == se.d(u)
                && best.is_none_or(|b| v < b.0)
            {
                best = Some((v, m));
            }
        }
        let (v, m) = best?;
        out.push((u, m));
        u = v;
    }
    Some(out)
}

/// The canonical path to `dst` after a run from `src` settled it, as (from cell, move) steps:
/// from dst back, the predecessor u with d(u) + c(u, v) = d(v), smallest cell index first.
/// Valid after any run that settled `dst`, A* included: every predecessor on a least-cost path
/// then has its final cost, and a cell that has not has a greater one, which fits no such path.
pub fn path(g: &Graph, se: &Search, src: usize, dst: usize) -> Option<Vec<(usize, usize)>> {
    if se.d(dst) == u64::MAX {
        return None;
    }
    let w = g.g.w as i64;
    let mut out = Vec::new();
    let mut v = dst;
    while v != src {
        let (vr, vc) = ((v as i64) / w, (v as i64) % w);
        let mut best: Option<(usize, usize)> = None;
        for (m, &(dr, dc)) in MOVES.iter().enumerate() {
            let (ur, uc) = (vr - dr as i64, vc - dc as i64);
            if ur < 0 || uc < 0 || ur >= g.g.h as i64 || uc >= w {
                continue;
            }
            let u = (ur * w + uc) as usize;
            let du = se.d(u);
            if du == u64::MAX {
                continue;
            }
            if let Some((_, c)) = g.cost(ur as usize, uc as usize, m)
                && du + c == se.d(v)
                && best.is_none_or(|b| u < b.0)
            {
                best = Some((u, m));
            }
        }
        let (u, m) = best?;
        out.push((u, m));
        v = u;
    }
    out.reverse();
    Some(out)
}

/// How far to trust a route (`docs/design/incident-surface.md` section 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteConf {
    pub cost_us: u64,
    pub len_mm: u64,
    /// Length-weighted mean of the fused certainty (1/255).
    pub mean_cert: u8,
    pub min_cert: u8,
    /// Share of the length on cells a layer set, and on cells the team set, per mille.
    pub layer_permille: u32,
    pub team_permille: u32,
    /// Highest risk of a cell on the route (1/255), and the share of length with any risk.
    pub max_risk: u8,
    pub risky_permille: u32,
    /// Indexes (1-based) into the header's applied list of the layers the route rests on.
    pub layers: Vec<u8>,
    /// The route touches the outermost ring of the grid: a larger AOI might give a faster route.
    pub at_edge: bool,
}

/// Route confidence of a path: each move's length is shared equally among the cells it crosses
/// (2, or 4 for a knight move), as weights 4 L / n.
pub fn route_conf(g: &Graph, prof: usize, steps: &[(usize, usize)], cost_us: u64) -> RouteConf {
    let grid = g.g;
    let w = grid.w;
    let (mut wsum, mut csum, mut lay, mut team, mut risky, mut len) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut minc, mut maxr) = (255u8, 0u8);
    let mut layers = BTreeSet::new();
    let mut at_edge = false;
    for &(u, m) in steps {
        let (r, c) = (u / w, u % w);
        let (dr, dc) = MOVES[m];
        let l = g.move_len(r, m);
        len += l;
        let (r, c, dr, dc) = (r as i64, c as i64, dr as i64, dc as i64);
        let mut cells = vec![(r, c), (r + dr, c + dc)];
        if dr.abs() + dc.abs() == 3 {
            if dr.abs() == 1 {
                cells.extend([(r, c + dc / 2), (r + dr, c + dc / 2)]);
            } else {
                cells.extend([(r + dr / 2, c), (r + dr / 2, c + dc)]);
            }
        }
        let wt = 4 * l / cells.len() as u64;
        for (cr, cc) in cells {
            if cr == 0 || cc == 0 || cr == grid.h as i64 - 1 || cc == w as i64 - 1 {
                at_edge = true;
            }
            let i = cr as usize * w + cc as usize;
            wsum += wt;
            csum += wt * grid.cert[i] as u64;
            minc = minc.min(grid.cert[i]);
            match grid.src[i] {
                SRC_BASE => {}
                SRC_TEAM => team += wt,
                k => {
                    lay += wt;
                    layers.insert(k);
                }
            }
            let rk = grid.risk[prof][i];
            maxr = maxr.max(rk);
            if rk > 0 {
                risky += wt;
            }
        }
    }
    let pm = |x: u64| {
        if wsum == 0 {
            0
        } else {
            div_round(1000 * x as i128, wsum as i128) as u32
        }
    };
    RouteConf {
        cost_us,
        len_mm: len,
        mean_cert: if wsum == 0 {
            0
        } else {
            div_round(csum as i128, wsum as i128) as u8
        },
        min_cert: if wsum == 0 { 0 } else { minc },
        layer_permille: pm(lay),
        team_permille: pm(team),
        max_risk: maxr,
        risky_permille: pm(risky),
        layers: layers.into_iter().collect(),
        at_edge,
    }
}

/// A route between two cells: its steps and confidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub steps: Vec<(usize, usize)>,
    pub conf: RouteConf,
}

/// The passable ground connected to a route's end, looked at a little at a time while the route
/// is searched from its start. When the two are not connected, the search alone finds out only
/// once it has settled everything it can reach, which on a large area takes seconds; most ends
/// that cannot be reached lie in a far smaller area of their own. Passable cells that touch,
/// corners included, reach each other, and a knight move, which passes two passable cells,
/// joins no others.
struct Ground<'a> {
    t: &'a [u16],
    w: usize,
    h: usize,
    /// A bit per cell looked at.
    seen: Vec<u64>,
    /// Cells whose neighbours are still to be looked at.
    open: Vec<u32>,
    src: usize,
}

impl<'a> Ground<'a> {
    fn around(grid: &'a Grid, prof: usize, dst: usize, src: usize) -> Ground<'a> {
        let t = &grid.t[prof][..];
        let mut ground = Ground {
            t,
            w: grid.w,
            h: grid.h,
            seen: vec![0; t.len().div_ceil(64)],
            open: Vec::new(),
            src,
        };
        ground.look(dst);
        ground
    }

    #[inline]
    fn look(&mut self, cell: usize) {
        let (word, bit) = (&mut self.seen[cell / 64], 1 << (cell % 64));
        if self.t[cell] > 0 && *word & bit == 0 {
            *word |= bit;
            self.open.push(cell as u32);
        }
    }

    /// Takes in up to `cells` more cells. True when that was all there is and the start is not
    /// in it: there is no route.
    fn cut_off(&mut self, cells: usize) -> bool {
        for _ in 0..cells {
            if self.seen[self.src / 64] >> (self.src % 64) & 1 == 1 {
                return false;
            }
            let Some(cell) = self.open.pop() else {
                return true;
            };
            let (r, c) = (cell as usize / self.w, cell as usize % self.w);
            for nr in r.saturating_sub(1)..=(r + 1).min(self.h - 1) {
                for nc in c.saturating_sub(1)..=(c + 1).min(self.w - 1) {
                    self.look(nr * self.w + nc);
                }
            }
        }
        false
    }
}

/// The least-cost route between two cells for profile `prof` (A* to the target, then the
/// canonical path), or None if unreachable on the grid.
pub fn route(grid: &Grid, prof: usize, src: usize, dst: usize) -> Option<Route> {
    let g = Graph::new(grid, prof);
    let mut ground = Ground::around(grid, prof, dst, src);
    if g.t[src] == 0 || ground.cut_off(1 << 15) {
        return None;
    }
    let mut se = Search::new(grid.h * grid.w);
    // Half as many cells looked at as settled: a twentieth of the search's time.
    let cost = se
        .run_until(&g, src, Some(dst), true, || {
            if ground.cut_off(1 << 15) {
                Err(())
            } else {
                Ok(())
            }
        })
        .ok()??;
    let steps = path(&g, &se, src, dst)?;
    let conf = route_conf(&g, prof, &steps, cost);
    Some(Route { steps, conf })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knight_needs_crossed_cells() {
        assert_eq!(crossed(1, 2), Some([(0, 1), (1, 1)]));
        assert_eq!(crossed(-2, 1), Some([(-1, 0), (-1, 1)]));
        assert_eq!(crossed(1, 1), None);
    }

    #[test]
    fn ground_lengths() {
        // 1" of latitude is about 30.9 m; of longitude at 49.25 N about 20.2 m
        assert_eq!(dy_mm(120), 30_888);
        let dx = dx_mm(49 * TICKS_PER_DEG + TICKS_PER_DEG / 4, 120);
        assert!((20_100..20_200).contains(&dx), "{dx}");
        assert_eq!(isqrt(0), 0);
        assert_eq!(isqrt(99), 9);
        assert_eq!(isqrt(u32::MAX as u64 * u32::MAX as u64), u32::MAX as u64);
    }

    /// A deterministic mixer for synthetic values.
    fn mix(x: u64) -> u64 {
        let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Rough ground of `h` by `w` posts: scattered blocks, a wall with one gap, posts so slow
    /// that one move leaves the queue's window, posts without a height, and a walled-in pocket
    /// around (20, 20).
    fn rough(seed: u64, h: usize, w: usize, rules: Rules) -> Grid {
        let n = h * w;
        let (mut t, mut dm) = (vec![0u16; n], vec![0i32; n]);
        for i in 0..n {
            let (r, c) = (i / w, i % w);
            let x = mix(seed << 32 | i as u64);
            let pocket = r.abs_diff(20).max(c.abs_diff(20));
            t[i] = match x % 100 {
                _ if pocket == 5 || pocket == 6 => 0,
                _ if r.abs_diff(h / 2) < 2 && c != w / 3 => 0,
                0..15 => 0,
                15..18 => 60_000,
                // Much ground of one speed, so that costs tie.
                18..60 => 400,
                _ => 300 + (x >> 8) as u16 % 900,
            };
            dm[i] = match (x >> 32) % 200 {
                0 => DEM_NONE,
                up => 5_000 + 20 * (r as i32 % 60) + up as i32 % 30,
            };
        }
        let t_min = *t.iter().filter(|&&t| t > 0).min().unwrap();
        Grid {
            spacing: 120,
            bi0: 2770,
            bj0: 1125,
            h,
            w,
            dm,
            t: vec![t],
            risk: vec![vec![0; n]],
            cert: vec![0; n],
            src: vec![SRC_BASE; n],
            rules: vec![rules],
            t_min: vec![t_min],
            lengths: Lengths::new(2770 * BLOCK as i64 * 120, 120, h),
        }
    }

    /// The field by its definition: a Dijkstra on a binary heap over [`Graph::cost`].
    fn reference(g: &Graph, seeds: &[Seed], toward: Toward, limit: u64) -> Vec<(u64, u32)> {
        use std::cmp::Reverse;
        let (w, h) = (g.g.w as i64, g.g.h as i64);
        let mut best = vec![(u64::MAX, u32::MAX); g.t.len()];
        let mut heap = std::collections::BinaryHeap::new();
        for s in seeds {
            if s.cost_us <= limit && (s.cost_us, s.tag) < best[s.cell] {
                best[s.cell] = (s.cost_us, s.tag);
                heap.push(Reverse((s.cost_us, s.tag, s.cell)));
            }
        }
        while let Some(Reverse((cost, tag, u))) = heap.pop() {
            if (cost, tag) != best[u] {
                continue;
            }
            let (r, c) = (u as i64 / w, u as i64 % w);
            for (m, &(dr, dc)) in MOVES.iter().enumerate() {
                let step = match toward {
                    Toward::From => g.cost(r as usize, c as usize, m),
                    Toward::To => {
                        let (vr, vc) = (r - dr as i64, c - dc as i64);
                        if vr < 0 || vc < 0 || vr >= h || vc >= w {
                            continue;
                        }
                        g.cost(vr as usize, vc as usize, m)
                            .map(|(_, us)| ((vr * w + vc) as usize, us))
                    }
                };
                if let Some((v, us)) = step
                    && cost + us <= limit
                    && (cost + us, tag) < best[v]
                {
                    best[v] = (cost + us, tag);
                    heap.push(Reverse((cost + us, tag, v)));
                }
            }
        }
        best
    }

    fn open_cell(g: &Graph, x: u64) -> usize {
        (0..)
            .map(|k| mix(x + k) as usize % g.t.len())
            .find(|&i| g.t[i] > 0)
            .unwrap()
    }

    /// One search used again and again on grids of two shapes, against the reference: whole
    /// and bounded fields both ways, and single targets with and without A*.
    #[test]
    fn searches_match_a_plain_dijkstra() {
        let mut se = Search::new(130 * 150);
        for (seed, (h, w), rules) in [
            (1, (130, 150), Rules::walker_default()),
            (2, (150, 90), Rules::vehicle()),
            (3, (130, 150), Rules::walker_default()),
        ] {
            let grid = rough(seed, h, w, rules);
            let g = Graph::new(&grid, 0);
            for k in 0..4 {
                let src = open_cell(&g, seed * 1_000 + k);
                let from = [Seed {
                    cell: src,
                    cost_us: 0,
                    tag: 0,
                }];
                let whole = reference(&g, &from, Toward::From, u64::MAX);
                let far = whole.iter().map(|b| b.0).filter(|&d| d < u64::MAX).max();
                for (toward, limit) in [
                    (Toward::From, u64::MAX),
                    (Toward::To, u64::MAX),
                    (Toward::From, far.unwrap() / 5),
                    (Toward::To, far.unwrap() / 5),
                ] {
                    let want = reference(&g, &from, toward, limit);
                    let n = se.run_field(&g, src, toward, limit);
                    assert!(
                        (0..h * w).all(|i| se.d(i) == want[i].0),
                        "{toward:?} {limit}"
                    );
                    assert_eq!(n, want.iter().filter(|b| b.0 < u64::MAX).count() as u64);
                }
                for j in 0..6 {
                    let dst = open_cell(&g, seed * 2_000 + 10 * k + j);
                    let want = Some(whole[dst].0).filter(|&d| d < u64::MAX);
                    assert_eq!(se.run(&g, src, Some(dst), false), want);
                    let steps = path(&g, &se, src, dst);
                    assert_eq!(steps.is_some(), want.is_some());
                    assert_eq!(se.run(&g, src, Some(dst), true), want);
                    assert_eq!(path(&g, &se, src, dst), steps, "A* walks the same path");
                    let route = route(&grid, 0, src, dst);
                    assert_eq!(route.as_ref().map(|r| r.conf.cost_us), want);
                    assert_eq!(route.map(|r| r.steps), steps);
                }
            }
        }
    }

    /// Many seeds, tied costs and tags, on one thread and on several: always the reference's
    /// field.
    #[test]
    fn seeds_match_on_any_number_of_threads() {
        let grid = rough(7, 700, 90, Rules::walker_default());
        let g = Graph::new(&grid, 0);
        let n = grid.h * grid.w;
        let seeds: Vec<Seed> = (0..60)
            .map(|k| Seed {
                // Impassable ones among them, and two on every third cell.
                cell: mix(k - k % 3 / 2) as usize % n,
                cost_us: mix(k) % 5 * 1_000_000,
                tag: (mix(k) >> 20) as u32 % 50,
            })
            .collect();
        for toward in [Toward::From, Toward::To] {
            for limit in [u64::MAX, 20_000_000] {
                let want = reference(&g, &seeds, toward, limit);
                let mut se = Search::new(n);
                for threads in [1, 3, 8] {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .build()
                        .unwrap();
                    let mut tags = vec![u32::MAX; n];
                    let hand = |to: &mut dyn FnMut(Seed)| seeds.iter().for_each(|&s| to(s));
                    let reached = pool
                        .install(|| {
                            se.run_seeds(&g, hand, toward, limit, &mut tags, || Ok::<(), ()>(()))
                        })
                        .unwrap();
                    assert!(
                        (0..n).all(|i| (se.d(i), tags[i]) == want[i]),
                        "{toward:?} {limit} on {threads}"
                    );
                    assert_eq!(
                        reached,
                        want.iter().filter(|b| b.0 < u64::MAX).count() as u64
                    );
                }
            }
        }
    }

    /// A walled-in end has no route, whichever end it is.
    #[test]
    fn no_route_into_a_pocket() {
        let grid = rough(4, 200, 200, Rules::walker_default());
        let g = Graph::new(&grid, 0);
        let inside = (0..25)
            .map(|k| (18 + k / 5) * 200 + 18 + k % 5)
            .find(|&i| g.t[i] > 0)
            .unwrap();
        let outside = (0..200)
            .map(|k| 60 * 200 + k)
            .find(|&i| g.t[i] > 0)
            .unwrap();
        let mut se = Search::new(200 * 200);
        for (a, b) in [(inside, outside), (outside, inside)] {
            assert_eq!(se.run(&g, a, Some(b), true), None);
            assert_eq!(route(&grid, 0, a, b), None);
        }
    }

    /// Keys far beyond the window come out in order all the same.
    #[test]
    fn queue_orders_by_bucket() {
        let mut queue = Queue::new();
        for round in 0..3u64 {
            queue.reset(round * 5_000, 16);
            let keys: Vec<u64> = (0..2_000u64)
                .map(|k| round * 5_000 + mix(k + round) % [500, 40_000, 3_000_000][k as usize % 3])
                .collect();
            for (k, &key) in keys.iter().enumerate() {
                queue.push(key, k as u32);
            }
            let mut out = Vec::new();
            while let Some(cell) = queue.pop(u64::MAX) {
                out.push(keys[cell as usize] >> 4);
            }
            let mut want: Vec<u64> = keys.iter().map(|key| key >> 4).collect();
            want.sort_unstable();
            assert_eq!(out, want);
        }
    }
}
