//! The fields of a package's edges, as format 3 packs them
//! (`docs/design/packed-edges.md`) or as an array per field (format 2, and
//! format-3 packages written before the packing).
//!
//! Packed, an edge takes 6.4 bytes instead of 15 and 4 per cost column. A
//! block of [`BLOCK_EDGES`] edges is one cache line: a base node, and per
//! edge its target from that base, its twin from the edge itself, and its
//! class. A class is a combination of access, flags, road rank, junction
//! byte and inferred speed, and per cost column of a pace: an edge's
//! duration is its length times it, to the last bit. A country has some
//! thousands of classes. What doesn't fit is listed aside: targets and
//! twins too far away, and durations no pace gives.

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::format::{EdgeAccess, MAX_PROFILE_SLOTS, NO_TWIN, ProfileMasks};

/// Edges in a block of [`crate::format::Section::EdgeBlocks`].
pub const BLOCK_EDGES: usize = 10;

/// A target or twin listed aside ([`PackedEdges::far_target`],
/// [`PackedEdges::far_twin`]).
const FAR: i16 = i16::MIN;
/// An edge without a twin.
const LONE: i16 = i16::MIN + 1;

/// The most classes a package's edges may have to be packed.
pub const MAX_CLASSES: usize = 1 << 16;

/// [`BLOCK_EDGES`] edges, the last block's rest zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C)]
pub struct EdgeBlock {
    /// The node the block's targets count from.
    base: u32,
    /// Target - base, or [`FAR`].
    target: [i16; BLOCK_EDGES],
    /// Twin - edge, [`LONE`] or [`FAR`].
    twin: [i16; BLOCK_EDGES],
    class: [u16; BLOCK_EDGES],
}

/// A package's packed edge fields.
#[derive(Debug, Clone, Copy)]
pub struct PackedEdges<'g> {
    pub edge_count: usize,
    pub column_count: usize,
    pub blocks: &'g [EdgeBlock],
    /// The targets too far for their block, as `[edge, target]`, by edge.
    pub far_target: &'g [[u32; 2]],
    /// The twins too far for their block, as `[edge, twin]`, by edge.
    pub far_twin: &'g [[u32; 2]],
    /// Per class its [`ClassFields`].
    pub class_fields: &'g [u64],
    /// Per class and cost column (a class's columns together) the seconds a
    /// metre takes; infinite where the column can't use the edge, NaN where
    /// `exact_duration` has the edges' durations.
    pub class_pace: &'g [f64],
    /// The durations no pace gives, as `[column, edge, f32 bits]`, in that
    /// order.
    pub exact_duration: &'g [[u32; 3]],
}

/// A class's fields, packed: the access word in bits 0-15, the inferred
/// speed in 16-31, the flags in 32-39, the road rank in 40-47 and the
/// junction byte in 48-55. Bits 56-63 are zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassFields(pub u64);

impl ClassFields {
    fn new(access: EdgeAccess, speed: u16, flags: u8, rank: u8, junction: u8) -> Self {
        Self(
            u64::from(access.0)
                | u64::from(speed) << 16
                | u64::from(flags) << 32
                | u64::from(rank) << 40
                | u64::from(junction) << 48,
        )
    }

    #[inline]
    pub fn access(self) -> EdgeAccess {
        EdgeAccess(self.0 as u16)
    }

    #[inline]
    pub fn inferred_speed(self) -> u16 {
        (self.0 >> 16) as u16
    }

    #[inline]
    pub fn flags(self) -> u8 {
        (self.0 >> 32) as u8
    }

    #[inline]
    pub fn road_rank(self) -> u8 {
        (self.0 >> 40) as u8
    }

    #[inline]
    pub fn junction(self) -> u8 {
        (self.0 >> 48) as u8
    }
}

/// The value listed for `edge`, [`u32::MAX`] for none (`open` checks that
/// there is one).
#[cold]
fn listed(list: &[[u32; 2]], edge: usize) -> u32 {
    list.binary_search_by_key(&edge, |row| row[0] as usize)
        .map_or(u32::MAX, |at| list[at][1])
}

/// The seconds `length` metres take at `pace`, NaN when that isn't what says
/// it ([`PackedEdges::duration_beside`]).
#[inline(always)]
fn duration_at(length: f32, pace: f64) -> f32 {
    (f64::from(length) * pace) as f32
}

impl PackedEdges<'_> {
    #[inline(always)]
    fn at(&self, edge: usize) -> (&EdgeBlock, usize) {
        (&self.blocks[edge / BLOCK_EDGES], edge % BLOCK_EDGES)
    }

    #[inline(always)]
    pub fn target(&self, edge: usize) -> u32 {
        let (block, at) = self.at(edge);
        self.target_in(block, at, edge)
    }

    #[inline(always)]
    pub fn twin(&self, edge: usize) -> u32 {
        let (block, at) = self.at(edge);
        self.twin_in(block, at, edge)
    }

    /// `edge`'s target and twin, for one look at its block.
    #[inline(always)]
    pub fn target_and_twin(&self, edge: usize) -> (u32, u32) {
        let (block, at) = self.at(edge);
        (
            self.target_in(block, at, edge),
            self.twin_in(block, at, edge),
        )
    }

    #[inline(always)]
    fn target_in(&self, block: &EdgeBlock, at: usize, edge: usize) -> u32 {
        match block.target[at] {
            FAR => listed(self.far_target, edge),
            delta => block.base.wrapping_add_signed(i32::from(delta)),
        }
    }

    #[inline(always)]
    fn twin_in(&self, block: &EdgeBlock, at: usize, edge: usize) -> u32 {
        match block.twin[at] {
            FAR => listed(self.far_twin, edge),
            LONE => NO_TWIN,
            delta => (edge as u32).wrapping_add_signed(i32::from(delta)),
        }
    }

    #[inline(always)]
    fn class(&self, edge: usize) -> usize {
        let (block, at) = self.at(edge);
        usize::from(block.class[at])
    }

    #[inline(always)]
    pub fn fields(&self, edge: usize) -> ClassFields {
        ClassFields(self.class_fields[self.class(edge)])
    }

    /// The duration of `edge`, `length` metres long, in cost column
    /// `column`.
    #[inline(always)]
    pub fn duration(&self, column: usize, edge: usize, length: f32) -> f32 {
        let duration = duration_at(
            length,
            self.class_pace[self.class(edge) * self.column_count + column],
        );
        // One test for both of the rare cases: which roads a column can't
        // use (an infinite pace) is hard to predict.
        if duration.is_nan() {
            return self.duration_beside(column, edge);
        }
        duration
    }

    /// The duration of an edge without length its column can't use, or of
    /// one with a listed duration.
    #[cold]
    fn duration_beside(&self, column: usize, edge: usize) -> f32 {
        self.exact_duration
            .binary_search_by_key(&(column, edge), |row| (row[0] as usize, row[1] as usize))
            .map_or(f32::INFINITY, |at| {
                f32::from_bits(self.exact_duration[at][2])
            })
    }

    /// Whether the classes are sound: known fields (as `fields_ok` checks
    /// them) and no negative pace. What every open checks, before any edge
    /// ([`Self::check_edges`]).
    pub fn check_classes(&self, fields_ok: impl Fn(ClassFields) -> bool) -> bool {
        self.class_fields.len() <= MAX_CLASSES
            && self
                .class_fields
                .iter()
                .all(|fields| fields >> 56 == 0 && fields_ok(ClassFields(*fields)))
            && self
                .class_pace
                .iter()
                .all(|pace| pace.is_nan() || *pace >= 0.0)
    }

    /// Whether the lists beside the blocks are sorted and within the
    /// package.
    pub fn check_lists(&self, node_count: usize) -> bool {
        let sorted = |list: &[[u32; 2]], below: usize| {
            list.windows(2).all(|pair| pair[0][0] < pair[1][0])
                && list
                    .iter()
                    .all(|row| (row[0] as usize) < self.edge_count && (row[1] as usize) < below)
        };
        let key = |row: &[u32; 3]| (row[0], row[1]);
        sorted(self.far_target, node_count)
            && sorted(self.far_twin, self.edge_count)
            && self
                .exact_duration
                .windows(2)
                .all(|pair| key(&pair[0]) < key(&pair[1]))
            && self.exact_duration.iter().all(|row| {
                (row[0] as usize) < self.column_count
                    && (row[1] as usize) < self.edge_count
                    && f32::from_bits(row[2]) >= 0.0
            })
    }

    /// Whether `edges` have targets below `node_count`, a class, and an
    /// entry in the lists where they need one. Twins are checked with the
    /// nodes they join.
    pub fn check_edges(&self, edges: std::ops::Range<usize>, node_count: usize) -> bool {
        let exact = self.class_pace.iter().any(|pace| pace.is_nan());
        edges.into_par_iter().with_min_len(1 << 16).all(|edge| {
            let class = self.class(edge);
            (self.target(edge) as usize) < node_count
                && class < self.class_fields.len()
                && (!exact
                    || (0..self.column_count).all(|column| {
                        !self.class_pace[class * self.column_count + column].is_nan()
                            || self
                                .exact_duration
                                .binary_search_by_key(&(column, edge), |row| {
                                    (row[0] as usize, row[1] as usize)
                                })
                                .is_ok()
                    }))
        })
    }

    /// The blocks that hold `edges`.
    pub fn blocks_of(edges: std::ops::Range<usize>) -> std::ops::Range<usize> {
        if edges.is_empty() {
            return 0..0;
        }
        edges.start / BLOCK_EDGES..edges.end.div_ceil(BLOCK_EDGES)
    }
}

/// An array per edge field.
#[derive(Debug, Clone, Copy)]
pub struct WideEdges<'g> {
    pub target: &'g [u32],
    pub twin: &'g [u32],
    pub access: ProfileMasks<'g>,
    pub flags: &'g [u8],
    pub road_rank: &'g [u8],
    pub junction: &'g [u8],
    pub inferred_speed: &'g [u16],
    /// Per cost column, every edge.
    pub duration: &'g [f32],
}

impl WideEdges<'_> {
    #[inline]
    fn access(&self, edge: usize) -> EdgeAccess {
        EdgeAccess(match self.access {
            // Slot bits 0-5 and SAR bits 6-7.
            ProfileMasks::Narrow(masks) => {
                let access = u16::from(masks[edge]);
                (access & 0x3f) | (access & 0xc0) << 8
            }
            ProfileMasks::Wide(masks) => masks[edge],
        })
    }
}

/// A package's edge fields, however it stores them.
#[derive(Debug, Clone, Copy)]
pub enum EdgeFields<'g> {
    Wide(WideEdges<'g>),
    Packed(PackedEdges<'g>),
}

impl<'g> EdgeFields<'g> {
    #[inline]
    pub fn target(&self, edge: usize) -> u32 {
        match self {
            Self::Wide(wide) => wide.target[edge],
            Self::Packed(packed) => packed.target(edge),
        }
    }

    #[inline]
    pub fn twin(&self, edge: usize) -> u32 {
        match self {
            Self::Wide(wide) => wide.twin[edge],
            Self::Packed(packed) => packed.twin(edge),
        }
    }

    /// `edge`'s target and twin.
    #[inline]
    pub fn target_and_twin(&self, edge: usize) -> (u32, u32) {
        match self {
            Self::Wide(wide) => (wide.target[edge], wide.twin[edge]),
            Self::Packed(packed) => packed.target_and_twin(edge),
        }
    }

    #[inline]
    pub fn access(&self, edge: usize) -> EdgeAccess {
        match self {
            Self::Wide(wide) => wide.access(edge),
            Self::Packed(packed) => packed.fields(edge).access(),
        }
    }

    #[inline]
    pub fn flags(&self, edge: usize) -> u8 {
        match self {
            Self::Wide(wide) => wide.flags[edge],
            Self::Packed(packed) => packed.fields(edge).flags(),
        }
    }

    #[inline]
    pub fn road_rank(&self, edge: usize) -> u8 {
        match self {
            Self::Wide(wide) => wide.road_rank[edge],
            Self::Packed(packed) => packed.fields(edge).road_rank(),
        }
    }

    #[inline]
    pub fn junction(&self, edge: usize) -> u8 {
        match self {
            Self::Wide(wide) => wide.junction[edge],
            Self::Packed(packed) => packed.fields(edge).junction(),
        }
    }

    #[inline]
    pub fn inferred_speed(&self, edge: usize) -> u16 {
        match self {
            Self::Wide(wide) => wide.inferred_speed[edge],
            Self::Packed(packed) => packed.fields(edge).inferred_speed(),
        }
    }

    /// Reads the memory `edge`'s fields are in, but for its access and
    /// inferred speed and small tables, so that it is in the processor's
    /// caches. What it returns only keeps the reads from being optimized
    /// away.
    #[inline(always)]
    pub fn touch(&self, edge: usize) -> u32 {
        match self {
            Self::Wide(wide) => {
                wide.target[edge]
                    ^ wide.twin[edge]
                    ^ u32::from(wide.flags[edge])
                    ^ u32::from(wide.road_rank[edge])
                    ^ u32::from(wide.junction[edge])
            }
            Self::Packed(packed) => packed.at(edge).0.base,
        }
    }

    /// Every edge's target.
    #[inline]
    pub fn targets(&self) -> EdgeTargets<'g> {
        match self {
            Self::Wide(wide) => EdgeTargets::Wide(wide.target),
            Self::Packed(packed) => EdgeTargets::Packed(*packed),
        }
    }

    /// Cost column `column`'s durations of the edges, `length` their
    /// lengths.
    #[inline]
    pub fn durations(&self, column: usize, length: &'g [f32]) -> EdgeDurations<'g> {
        match self {
            Self::Wide(wide) => {
                let edges = length.len();
                EdgeDurations::Wide(&wide.duration[column * edges..(column + 1) * edges])
            }
            Self::Packed(packed) => EdgeDurations::Packed {
                edges: *packed,
                length,
                column,
            },
        }
    }
}

/// Every edge's target.
#[derive(Debug, Clone, Copy)]
pub enum EdgeTargets<'g> {
    Wide(&'g [u32]),
    Packed(PackedEdges<'g>),
}

impl<'g> From<&'g [u32]> for EdgeTargets<'g> {
    fn from(targets: &'g [u32]) -> Self {
        Self::Wide(targets)
    }
}

impl<'g, const N: usize> From<&'g [u32; N]> for EdgeTargets<'g> {
    fn from(targets: &'g [u32; N]) -> Self {
        Self::Wide(targets)
    }
}

impl<'g> From<&'g Vec<u32>> for EdgeTargets<'g> {
    fn from(targets: &'g Vec<u32>) -> Self {
        Self::Wide(targets)
    }
}

impl EdgeTargets<'_> {
    #[inline]
    pub fn get(&self, edge: usize) -> u32 {
        match self {
            Self::Wide(targets) => targets[edge],
            Self::Packed(packed) => packed.target(edge),
        }
    }

    /// The number of edges.
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Wide(targets) => targets.len(),
            Self::Packed(packed) => packed.edge_count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The durations of a cost column, by edge.
#[derive(Debug, Clone, Copy)]
pub enum EdgeDurations<'g> {
    Wide(&'g [f32]),
    Packed {
        edges: PackedEdges<'g>,
        length: &'g [f32],
        column: usize,
    },
}

impl EdgeDurations<'_> {
    #[inline(always)]
    pub fn get(&self, edge: usize) -> f32 {
        match self {
            Self::Wide(durations) => durations[edge],
            Self::Packed {
                edges,
                length,
                column,
            } => edges.duration(*column, edge, length[edge]),
        }
    }

    /// Reads the memory `edge`'s duration is in, but for what
    /// [`EdgeFields::touch`] and a read of its length do.
    #[inline(always)]
    pub fn touch(&self, edge: usize) -> u32 {
        match self {
            Self::Wide(durations) => durations[edge].to_bits(),
            Self::Packed { .. } => 0,
        }
    }

    /// Whether both read the same durations of the same package.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Wide(a), Self::Wide(b)) => std::ptr::eq(*a, *b),
            (
                Self::Packed {
                    edges: a,
                    column: x,
                    ..
                },
                Self::Packed {
                    edges: b,
                    column: y,
                    ..
                },
            ) => std::ptr::eq(a.blocks, b.blocks) && x == y,
            _ => false,
        }
    }
}

/// The pace of an edge `length` metres long that takes `duration` seconds,
/// the same for every edge of one speed but for a few: rounded to 46 bits,
/// far within what [`EdgeDurations`] needs. Infinite for a duration that is,
/// `None` for an edge that says nothing of its pace.
pub fn pace(length: f32, duration: f64) -> Option<f64> {
    if duration == f64::INFINITY {
        return Some(f64::INFINITY);
    }
    let pace = duration / f64::from(length);
    const DROPPED: u64 = 6;
    (length > 0.0 && pace.is_finite() && pace > 0.0)
        .then(|| f64::from_bits((pace.to_bits() + (1 << (DROPPED - 1))) >> DROPPED << DROPPED))
}

/// Edge fields packed by [`pack`], to be put into a package.
#[derive(Debug, Default, PartialEq)]
pub struct PackedSections {
    pub blocks: Vec<EdgeBlock>,
    pub far_target: Vec<[u32; 2]>,
    pub far_twin: Vec<[u32; 2]>,
    pub class_fields: Vec<u64>,
    pub class_pace: Vec<f64>,
    pub exact_duration: Vec<[u32; 3]>,
}

impl PackedSections {
    /// The packed fields as a package holds them.
    pub fn view(&self, edge_count: usize, column_count: usize) -> PackedEdges<'_> {
        PackedEdges {
            edge_count,
            column_count,
            blocks: &self.blocks,
            far_target: &self.far_target,
            far_twin: &self.far_twin,
            class_fields: &self.class_fields,
            class_pace: &self.class_pace,
            exact_duration: &self.exact_duration,
        }
    }
}

/// A class before it has a number: its fields, and per cost column an index
/// into the column's paces.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ClassKey {
    fields: u64,
    paces: [u16; MAX_PROFILE_SLOTS],
}

/// [`ClassKey::paces`] of a column that can't use the edge, and of an edge
/// whose duration is listed.
const UNUSABLE: u16 = u16::MAX;
const LISTED: u16 = u16::MAX - 1;

/// Edges packed as one parallel piece, whole blocks.
const PIECE_EDGES: usize = BLOCK_EDGES << 13;

/// `wide` packed. `length` are the edges' lengths, `paces` the paces
/// ([`pace`]) each cost column's edges have, in any order (one that is
/// missing only costs its edges a listed duration each). `None` when the
/// edges have too many classes, or more edges need the lists than a sixteenth.
/// The same for any number of threads.
pub fn pack(wide: &WideEdges<'_>, length: &[f32], paces: &[Vec<f64>]) -> Option<PackedSections> {
    let edge_count = wide.target.len();
    let column_count = paces.len();
    let paces = paces
        .iter()
        .map(|column| {
            let mut column = column
                .iter()
                .copied()
                .filter(|pace| pace.is_finite())
                .collect::<Vec<_>>();
            column.sort_unstable_by(f64::total_cmp);
            column.dedup();
            column
        })
        .collect::<Vec<_>>();
    if column_count > MAX_PROFILE_SLOTS || paces.iter().any(|c| c.len() >= usize::from(LISTED)) {
        return None;
    }
    let key_of = |edge: usize| {
        let fields = ClassFields::new(
            wide.access(edge),
            wide.inferred_speed[edge],
            wide.flags[edge],
            wide.road_rank[edge],
            wide.junction[edge],
        );
        let mut key = ClassKey {
            fields: fields.0,
            paces: [0; MAX_PROFILE_SLOTS],
        };
        for (column, paces) in paces.iter().enumerate() {
            let duration = wide.duration[column * edge_count + edge];
            key.paces[column] = pace_index(paces, length[edge], duration);
        }
        key
    };

    // The classes, the commonest first: their rows then share cache lines.
    let pieces = edge_count.div_ceil(PIECE_EDGES);
    let edges_of = |piece: usize| piece * PIECE_EDGES..((piece + 1) * PIECE_EDGES).min(edge_count);
    let counts = (0..pieces)
        .into_par_iter()
        .map(|piece| {
            let mut counts = FxHashMap::<ClassKey, u64>::default();
            for edge in edges_of(piece) {
                *counts.entry(key_of(edge)).or_default() += 1;
            }
            counts
        })
        .reduce(FxHashMap::default, |mut a, mut b| {
            if a.len() < b.len() {
                std::mem::swap(&mut a, &mut b);
            }
            for (key, count) in b {
                *a.entry(key).or_default() += count;
            }
            a
        });
    if counts.len() > MAX_CLASSES {
        return None;
    }
    let mut classes = counts.into_iter().collect::<Vec<_>>();
    classes.sort_unstable_by_key(|(key, count)| (std::cmp::Reverse(*count), *key));
    let class_of = classes
        .iter()
        .enumerate()
        .map(|(class, (key, _))| (*key, class as u16))
        .collect::<FxHashMap<_, _>>();

    let packed = (0..pieces)
        .into_par_iter()
        .map(|piece| {
            let mut out = PackedSections::default();
            let edges = edges_of(piece);
            for start in edges.clone().step_by(BLOCK_EDGES) {
                let edges = start..(start + BLOCK_EDGES).min(edges.end);
                let mut block = EdgeBlock {
                    base: base_of(&wide.target[edges.clone()]),
                    ..EdgeBlock::default()
                };
                for (at, edge) in edges.enumerate() {
                    let (target, twin) = (wide.target[edge], wide.twin[edge]);
                    block.target[at] = near(target, block.base).unwrap_or_else(|| {
                        out.far_target.push([edge as u32, target]);
                        FAR
                    });
                    block.twin[at] = if twin == NO_TWIN {
                        LONE
                    } else {
                        near(twin, edge as u32).unwrap_or_else(|| {
                            out.far_twin.push([edge as u32, twin]);
                            FAR
                        })
                    };
                    let key = key_of(edge);
                    block.class[at] = class_of[&key];
                    for column in 0..column_count {
                        if key.paces[column] == LISTED {
                            let duration = wide.duration[column * edge_count + edge];
                            out.exact_duration.push([
                                column as u32,
                                edge as u32,
                                duration.to_bits(),
                            ]);
                        }
                    }
                }
                out.blocks.push(block);
            }
            out
        })
        .collect::<Vec<_>>();
    let mut out = PackedSections {
        class_fields: classes.iter().map(|(key, _)| key.fields).collect(),
        class_pace: classes
            .iter()
            .flat_map(|(key, _)| {
                paces
                    .iter()
                    .zip(key.paces)
                    .map(|(paces, index)| match index {
                        UNUSABLE => f64::INFINITY,
                        LISTED => f64::NAN,
                        index => paces[usize::from(index)],
                    })
            })
            .collect(),
        ..PackedSections::default()
    };
    out.blocks.reserve_exact(edge_count.div_ceil(BLOCK_EDGES));
    for piece in packed {
        out.blocks.extend(piece.blocks);
        out.far_target.extend(piece.far_target);
        out.far_twin.extend(piece.far_twin);
        out.exact_duration.extend(piece.exact_duration);
    }
    out.exact_duration.sort_unstable();
    let listed = out.far_target.len() + out.far_twin.len() + out.exact_duration.len();
    (edge_count < 1024 || listed <= edge_count / 16).then_some(out)
}

/// `value - from` where it fits a block's 16 bits.
fn near(value: u32, from: u32) -> Option<i16> {
    i16::try_from(i64::from(value) - i64::from(from))
        .ok()
        .filter(|delta| *delta > LONE)
}

/// The base that brings the most of `targets` near, more or less: their
/// median.
fn base_of(targets: &[u32]) -> u32 {
    let mut sorted = [0; BLOCK_EDGES];
    let sorted = &mut sorted[..targets.len()];
    sorted.copy_from_slice(targets);
    sorted.sort_unstable();
    sorted[targets.len() / 2]
}

/// The index of the pace among `paces` (sorted) that gives an edge `length`
/// metres long its `duration`, the nearest to the edge's own; [`LISTED`] for
/// none, [`UNUSABLE`] for an infinite duration.
fn pace_index(paces: &[f64], length: f32, duration: f32) -> u16 {
    if duration == f32::INFINITY {
        return UNUSABLE;
    }
    let own = f64::from(duration) / f64::from(length);
    let gives = |index: usize| {
        paces
            .get(index)
            .is_some_and(|pace| duration_at(length, *pace).to_bits() == duration.to_bits())
    };
    // An edge without length has no pace of its own: any gives its 0.
    let next = if own.is_finite() {
        paces.partition_point(|pace| *pace < own)
    } else {
        0
    };
    let far = |index: usize| (paces[index] - own).abs();
    let found = match next.checked_sub(1).filter(|index| gives(*index)) {
        Some(before) if gives(next) && far(next) < far(before) => Some(next),
        Some(before) => Some(before),
        None => gives(next).then_some(next),
    };
    found.map_or(LISTED, |index| index as u16)
}

/// The paces of a cost column's edges, gathered by threads apart
/// ([`Paces::add`]) and then together ([`Paces::merge`]).
#[derive(Debug, Default)]
pub struct Paces(FxHashSet<u64>);

impl Paces {
    pub fn add(&mut self, length: f32, duration: f64) {
        if let Some(pace) = pace(length, duration) {
            self.0.insert(pace.to_bits());
        }
    }

    pub fn merge(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    pub fn into_vec(self) -> Vec<f64> {
        self.0.into_iter().map(f64::from_bits).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edge fields to pack, an array each.
    #[derive(Default)]
    struct Fields {
        target: Vec<u32>,
        twin: Vec<u32>,
        access: Vec<u16>,
        flags: Vec<u8>,
        road_rank: Vec<u8>,
        junction: Vec<u8>,
        inferred_speed: Vec<u16>,
        duration: Vec<f32>,
        length: Vec<f32>,
        paces: Vec<Vec<f64>>,
    }

    impl Fields {
        fn wide(&self) -> WideEdges<'_> {
            WideEdges {
                target: &self.target,
                twin: &self.twin,
                access: ProfileMasks::Wide(&self.access),
                flags: &self.flags,
                road_rank: &self.road_rank,
                junction: &self.junction,
                inferred_speed: &self.inferred_speed,
                duration: &self.duration,
            }
        }

        fn pack(&self) -> Option<PackedSections> {
            pack(&self.wide(), &self.length, &self.paces)
        }
    }

    /// `edges` edges of a graph of `nodes` nodes: most ends and twins near,
    /// some far and some edges alone, of 40 speeds in two columns, some
    /// unusable, one in 500 with a duration of its own.
    fn fields(edges: usize, nodes: u32) -> Fields {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % below
        };
        let mut out = Fields::default();
        let mut paces = [Paces::default(), Paces::default()];
        let mut durations = [Vec::new(), Vec::new()];
        for edge in 0..edges as u64 {
            let near = edge * u64::from(nodes) / edges as u64;
            out.target.push(match next(100) {
                0 => next(u64::from(nodes)) as u32,
                _ => (near + next(200)).min(u64::from(nodes) - 1) as u32,
            });
            out.twin.push(match next(100) {
                0 => next(edges as u64) as u32,
                1 => NO_TWIN,
                _ => (edge + next(60)).saturating_sub(30).min(edges as u64 - 1) as u32,
            });
            // One of 200 kinds of road, as real ones share their fields.
            let kind = next(200);
            out.access.push((((kind % 4) << 14) | (kind % 8)) as u16);
            out.flags.push((kind / 3 % 4) as u8);
            out.road_rank.push((kind / 5 % 8) as u8 + 1);
            out.junction.push((kind / 7 % 3) as u8);
            out.inferred_speed.push((kind / 11 % 3) as u16 * 50);
            let length = if next(300) == 0 {
                0.0
            } else {
                next(1 << 20) as f32 / 977.0
            };
            out.length.push(length);
            for (paces, durations) in paces.iter_mut().zip(&mut durations) {
                let seconds = match next(500) {
                    0 => 1e-3 + next(1000) as f64,
                    _ if kind < 40 => f64::INFINITY,
                    _ => {
                        let speed = (5.0 + (kind % 40) as f64 * 1.7) * 1000.0 / 3600.0;
                        let seconds = f64::from(length) / speed;
                        paces.add(length, seconds);
                        seconds
                    }
                };
                durations.push(seconds as f32);
            }
        }
        out.duration = durations.concat();
        out.paces = paces.map(Paces::into_vec).to_vec();
        out
    }

    #[test]
    fn a_block_is_a_cache_line() {
        assert_eq!(size_of::<EdgeBlock>(), 64);
    }

    #[test]
    fn packed_edges_read_as_the_arrays_do() {
        for (edges, nodes) in [(0, 1), (1, 1), (9, 4), (10, 4), (11, 4), (120_007, 300_000)] {
            let fields = fields(edges, nodes);
            let wide = EdgeFields::Wide(fields.wide());
            let sections = fields.pack().expect("few classes");
            let edge_fields = sections.view(edges, 2);
            assert!(edge_fields.check_classes(|_| true));
            assert!(edge_fields.check_lists(nodes as usize));
            assert!(edge_fields.check_edges(0..edges, nodes as usize));
            if edges > 100_000 {
                assert!(sections.far_target.len() > 100 && sections.far_twin.len() > 100);
                assert!((100..1000).contains(&sections.exact_duration.len()));
            }
            let packed = EdgeFields::Packed(edge_fields);
            assert_eq!(packed.targets().len(), edges);
            for edge in 0..edges {
                assert_eq!(packed.target(edge), wide.target(edge), "target {edge}");
                assert_eq!(packed.twin(edge), wide.twin(edge), "twin {edge}");
                assert_eq!(packed.target_and_twin(edge), wide.target_and_twin(edge));
                assert_eq!(packed.access(edge), wide.access(edge));
                assert_eq!(packed.flags(edge), wide.flags(edge));
                assert_eq!(packed.road_rank(edge), wide.road_rank(edge));
                assert_eq!(packed.junction(edge), wide.junction(edge));
                assert_eq!(packed.inferred_speed(edge), wide.inferred_speed(edge));
                for column in 0..2 {
                    let [a, b] = [&packed, &wide]
                        .map(|edges| edges.durations(column, &fields.length).get(edge));
                    assert_eq!(a.to_bits(), b.to_bits(), "duration {column} {edge}");
                }
            }
        }
    }
    #[test]
    fn the_same_edges_pack_the_same_on_any_thread_count() {
        let fields = fields(400_000, 200_000);
        let packed = [1, 3].map(|threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| fields.pack())
        });
        let [Some(one), Some(three)] = packed else {
            panic!("few classes");
        };
        assert_eq!(one.blocks, three.blocks);
        assert_eq!(one.far_target, three.far_target);
        assert_eq!(one.far_twin, three.far_twin);
        assert_eq!(one.class_fields, three.class_fields);
        let bits = |paces: &[f64]| paces.iter().map(|pace| pace.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&one.class_pace), bits(&three.class_pace));
        assert_eq!(one.exact_duration, three.exact_duration);
    }

    #[test]
    fn edges_of_too_many_classes_are_not_packed() {
        let mut fields = fields(MAX_CLASSES + 1, 1000);
        for (edge, speed) in fields.inferred_speed.iter_mut().enumerate() {
            *speed = edge as u16;
        }
        // The last edge's speed is the first's, its rank not.
        fields.access.fill(1);
        fields.flags.fill(0);
        fields.junction.fill(0);
        fields.road_rank.fill(1);
        fields.duration.fill(f32::INFINITY);
        assert_eq!(
            fields.pack().expect("as many as fit").class_fields.len(),
            MAX_CLASSES
        );
        fields.road_rank[MAX_CLASSES] = 2;
        assert_eq!(fields.pack(), None);
    }

    #[test]
    fn unsound_tables_and_blocks_are_refused() {
        let edges = 90_000;
        let nodes = 100_000;
        let sections = || fields(edges, nodes).pack().unwrap();
        let sound = |sections: &PackedSections| {
            let edge_fields = sections.view(edges, 2);
            edge_fields.check_classes(|_| true)
                && edge_fields.check_lists(nodes as usize)
                && edge_fields.check_edges(0..edges, nodes as usize)
        };
        assert!(sound(&sections()));
        let broken: [fn(&mut PackedSections); 11] = [
            |s| s.far_target.swap(0, 1),
            |s| s.far_target[0][1] = 100_000,
            |s| {
                s.far_target.remove(3);
            },
            |s| s.far_twin[0][1] = 90_000,
            |s| s.class_fields[0] |= 1 << 60,
            |s| s.class_pace[0] = -1.0,
            |s| {
                s.exact_duration.remove(0);
            },
            |s| s.exact_duration[0][2] = (-1f32).to_bits(),
            |s| s.exact_duration.swap(0, 1),
            |s| s.blocks[7].base = u32::MAX - 40_000,
            |s| s.blocks[7].class[3] = u16::MAX,
        ];
        for (index, damage) in broken.into_iter().enumerate() {
            let mut sections = sections();
            damage(&mut sections);
            assert!(!sound(&sections), "{index}");
        }
    }
}
