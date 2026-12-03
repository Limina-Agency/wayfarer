//! The `elevation` attribute group: climb, descent and grades per shared info, sampled from
//! a terrain file ([`wayfarer_package::elevation`] has the stored record).
//!
//! The rules, all integer arithmetic but the haversine lengths and the kernel table, which
//! use `libm` (the same bits on every target), so the record doesn't depend on the target
//! or the thread count:
//!
//! 1. **Samples.** Each shared info's E7 shape (as the package stores it) is cut into steps
//!    of at most [`STEP_DM`] (30 m) per segment, the vertices kept. A sample's height is the
//!    bilinear mean of the four lattice posts around it, in decimetres, with posts that have
//!    no height left out and the weights renormalised. A shared info with a sample outside
//!    the terrain (or with no post around it) is unknown
//!    ([`SegmentElevation::UNKNOWN`]).
//! 2. **Chains.** The shared infos of one OSM way are chained end to end along their shapes,
//!    so smoothing reaches past short pieces; an unknown piece splits a chain.
//! 3. **Bridges, tunnels and ferries** are straight between their ends, before smoothing
//!    and again after it: a DEM gives the valley under a bridge and the hill over a tunnel.
//! 4. **Smoothing.** Local linear regression with Gaussian weights along the chain (the
//!    Gaussian mean inside a chain; near its ends the fitted line keeps grades instead of
//!    flattening them), its σ set by road class ([`sigma_m`]): 100 m on motorways and
//!    primary roads down to 25 m on tracks and paths.
//!    Engineered roads don't follow every bump of a 30 m DEM, and without it embankments,
//!    cuts and the hillside beside a road read as grades no motorway has.
//! 5. **No node tie-in.** Ways that meet at a node keep their own smoothed heights there,
//!    which differ by a few decimetres where their σ differ. Shifting every piece to one node
//!    height (tried: the highest road class's) adds 14 % of false climb on Małopolskie, so a
//!    route's climb is the sum of its pieces' climbs and heights at junctions are not unified.
//!    An elevation profile in results will need its own rule.
//! 6. **Record.** Climb and descent are the sums of the rises and falls between samples.
//!    The rise grade is Σ Δh·g / Σ Δh over the rising steps (likewise the fall grade); max
//!    up and max down are the steepest grades over any [`WINDOW_DM`] (100 m) of the shared
//!    info, or its net grade when it is shorter.

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use wayfarer_package::RoadType;
use wayfarer_package::elevation::{MAX_DM, SegmentElevation, grade_code};
use wayfarer_terrain::lattice::{BlockId, div_round};
use wayfarer_terrain::terrain::TerrainHeights;

/// The version of these rules, recorded in the package metadata
/// ([`wayfarer_package::format::ElevationSource::sampler_version`]).
pub const ELEVATION_SAMPLER_VERSION: u32 = 1;
/// The longest step between two samples, in decimetres.
pub const STEP_DM: i64 = 300;
/// The window of the max grades, in decimetres.
pub const WINDOW_DM: i64 = 1_000;
/// Kernel weights are in units of 2^-16.
const KERNEL_ONE: f64 = 65_536.0;

/// What the sampler reads of one shared info.
pub(crate) struct SegmentFacts {
    pub way: i64,
    /// The nodes at the shape's first and last point.
    pub nodes: (u32, u32),
    pub road_type: RoadType,
    /// A bridge, tunnel or ferry: straight between its ends.
    pub level: bool,
}

/// The shared infos the sampler reads, by package index.
pub(crate) trait Segments: Sync {
    fn count(&self) -> usize;
    fn facts(&self, shared: usize) -> SegmentFacts;
    /// The shape in E7 (latitude, longitude), along its stored direction.
    fn shape(&self, shared: usize, out: &mut Vec<(i32, i32)>);
}

/// The records, and what the compile report says about them.
pub(crate) struct ElevationOutput {
    pub records: Vec<SegmentElevation>,
    pub unknown_count: usize,
    /// Σ climb over all shared infos, in decimetres.
    pub climb_dm: u64,
    pub sample_count: u64,
    pub terrain_blocks_kept: usize,
    pub hash: [u8; 32],
    pub spacing_ticks: u32,
    pub sources: String,
}

/// The Gaussian σ of a road class, in metres.
pub fn sigma_m(road_type: RoadType) -> i64 {
    match road_type {
        RoadType::Motorway | RoadType::Primary => 100,
        RoadType::Secondary | RoadType::Tertiary => 60,
        RoadType::Residential => 40,
        RoadType::Track | RoadType::Path | RoadType::Other => 25,
    }
}

/// Weights of a Gaussian of σ `sigma` metres at whole metres 0..=3σ.
fn kernel(sigma: i64) -> Vec<i64> {
    (0..=3 * sigma)
        .map(|m| {
            let x = m as f64 / sigma as f64;
            (KERNEL_ONE * libm::exp(-0.5 * x * x)).round() as i64
        })
        .collect()
}

struct Kernels([Vec<i64>; 4]);

impl Kernels {
    fn new() -> Self {
        Self([kernel(100), kernel(60), kernel(40), kernel(25)])
    }
    fn of(&self, road_type: RoadType) -> &[i64] {
        match sigma_m(road_type) {
            100 => &self.0[0],
            60 => &self.0[1],
            40 => &self.0[2],
            _ => &self.0[3],
        }
    }
}

/// Lattice post coordinate of an E7 value: whole posts and the fraction in `den` units.
fn post_coord(e7: i32, spacing: i64) -> (i64, i64, i64) {
    // ticks = e7 × 432,000 / 10^7 = e7 × 27 / 625; posts = ticks / spacing.
    let num = i64::from(e7) * 27;
    let den = 625 * spacing;
    (num.div_euclid(den), num.rem_euclid(den), den)
}

/// The bilinear height at an E7 point, in decimetres.
fn height_at(terrain: &TerrainHeights, lat: i32, lng: i32) -> Option<i32> {
    let s = terrain.spacing().ticks();
    let (i0, fi, den) = post_coord(lat, s);
    let (j0, fj, _) = post_coord(lng, s);
    let (fi, fj, den) = (i128::from(fi), i128::from(fj), i128::from(den));
    let mut sum = 0i128;
    let mut weight = 0i128;
    for (di, dj, w) in [
        (0, 0, (den - fi) * (den - fj)),
        (1, 0, fi * (den - fj)),
        (0, 1, (den - fi) * fj),
        (1, 1, fi * fj),
    ] {
        if w == 0 {
            continue;
        }
        if let Some(h) = terrain.post(i0 + di, j0 + dj) {
            sum += w * i128::from(h);
            weight += w;
        }
    }
    (weight > 0).then(|| div_round(sum, weight) as i32)
}

/// The blocks a shape's bilinear lookups can touch: every block of each segment's bounding
/// box of posts, one post wider.
fn blocks_of_shape(shape: &[(i32, i32)], spacing: i64, out: &mut Vec<u64>) {
    let post = |e7: i32| post_coord(e7, spacing).0;
    let single = shape.len() == 1;
    for k in 0..shape.len().saturating_sub(usize::from(!single)) {
        let (lat0, lng0) = shape[k];
        let (lat1, lng1) = shape[if single { k } else { k + 1 }];
        let (i_lo, i_hi) = (post(lat0.min(lat1)), post(lat0.max(lat1)) + 1);
        let (j_lo, j_hi) = (post(lng0.min(lng1)), post(lng0.max(lng1)) + 1);
        let (b_lo, _) = BlockId::of_post(i_lo, j_lo);
        let (b_hi, _) = BlockId::of_post(i_hi, j_hi);
        for bi in b_lo.bi..=b_hi.bi {
            for bj in b_lo.bj..=b_hi.bj {
                out.push(BlockId { bi, bj }.key());
            }
        }
    }
}

/// Reads the terrain file, keeping the blocks the shapes touch.
pub(crate) fn read_terrain(
    bytes: &[u8],
    segments: &dyn Segments,
) -> Result<TerrainHeights, String> {
    let spacing = terrain_spacing(bytes)?;
    let keys = (0..segments.count())
        .into_par_iter()
        .fold(
            || (Vec::new(), Vec::new()),
            |(mut keys, mut shape): (Vec<u64>, Vec<(i32, i32)>), shared| {
                segments.shape(shared, &mut shape);
                blocks_of_shape(&shape, spacing, &mut keys);
                if keys.len() > 4096 {
                    keys.sort_unstable();
                    keys.dedup();
                }
                (keys, shape)
            },
        )
        .map(|(keys, _)| keys)
        .flatten_iter()
        .collect::<FxHashSet<u64>>();
    TerrainHeights::read(bytes, |block| keys.contains(&block.key()))
        .map_err(|error| format!("terrain file: {error}"))
}

/// The spacing field of a terrain file's header (bytes 8..12), read before the file is.
fn terrain_spacing(bytes: &[u8]) -> Result<i64, String> {
    let field = bytes
        .get(8..12)
        .ok_or_else(|| "terrain file: truncated header".to_string())?;
    let spacing = i64::from(u32::from_le_bytes(field.try_into().unwrap()));
    if spacing <= 0 {
        return Err("terrain file: bad spacing".into());
    }
    Ok(spacing)
}

/// One shared info's samples: distance from its start (dm) and height (dm).
#[derive(Default)]
struct Profile {
    d: Vec<i64>,
    h: Vec<i64>,
}

/// Samples a shape; `None` when a sample has no height.
fn sample(terrain: &TerrainHeights, shape: &[(i32, i32)], out: &mut Profile) -> Option<()> {
    out.d.clear();
    out.h.clear();
    let &(lat, lng) = shape.first()?;
    out.d.push(0);
    out.h.push(i64::from(height_at(terrain, lat, lng)?));
    let mut cum = 0i64;
    for pair in shape.windows(2) {
        let ((lat0, lng0), (lat1, lng1)) = (pair[0], pair[1]);
        let from = (f64::from(lat0) / 1e7, f64::from(lng0) / 1e7);
        let to = (f64::from(lat1) / 1e7, f64::from(lng1) / 1e7);
        let len_dm =
            (wayfarer_package::math::haversine_m(from, to, 6_371_008.8) * 10.0).round() as i64;
        let n = ((len_dm + STEP_DM - 1) / STEP_DM).max(1);
        let lerp = |a: i32, b: i32, k: i64| {
            i64::from(a)
                + div_round(
                    i128::from(i64::from(b) - i64::from(a)) * i128::from(k),
                    i128::from(n),
                ) as i64
        };
        for k in 1..=n {
            let (lat, lng) = (lerp(lat0, lat1, k) as i32, lerp(lng0, lng1, k) as i32);
            out.d
                .push(cum + div_round(i128::from(len_dm) * i128::from(k), i128::from(n)) as i64);
            out.h.push(i64::from(height_at(terrain, lat, lng)?));
        }
        cum += len_dm;
    }
    Some(())
}

/// Heights straight between the first and the last.
fn straighten(d: &[i64], h: &mut [i64]) {
    let (Some(&h0), Some(&h1)) = (h.first(), h.last()) else {
        return;
    };
    let (d0, len) = (d[0], d[d.len() - 1] - d[0]);
    for (x, y) in d.iter().zip(h.iter_mut()) {
        *y = if len > 0 {
            h0 + div_round(i128::from(h1 - h0) * i128::from(x - d0), i128::from(len)) as i64
        } else {
            h0
        };
    }
}

/// A run of known shared infos chained along one way, sampled and smoothed.
struct Run {
    /// Per piece: shared info, first and last sample index in `d`/`h`.
    pieces: Vec<(usize, usize, usize)>,
    d: Vec<i64>,
    h: Vec<i64>,
}

/// Samples, straightens and smooths one run of pieces (all known).
fn smooth_run(
    terrain: &TerrainHeights,
    segments: &dyn Segments,
    kernels: &Kernels,
    run: &[usize],
    profile: &mut Profile,
    shape: &mut Vec<(i32, i32)>,
) -> Run {
    let mut d: Vec<i64> = Vec::new();
    let mut h: Vec<i64> = Vec::new();
    let mut pieces = Vec::with_capacity(run.len());
    let mut sigmas = Vec::new();
    let mut level = Vec::with_capacity(run.len());
    for &shared in run {
        segments.shape(shared, shape);
        let facts = segments.facts(shared);
        sample(terrain, shape, profile).expect("a run holds known pieces");
        if facts.level {
            straighten(&profile.d, &mut profile.h);
        }
        let base = d.last().copied().unwrap_or(0);
        let first = d.len().saturating_sub(1);
        let skip = usize::from(!d.is_empty());
        for k in skip..profile.d.len() {
            d.push(base + profile.d[k]);
            h.push(profile.h[k]);
            sigmas.push(facts.road_type);
        }
        if skip == 1 {
            // The joint sample belongs to both pieces; the later one's class sets its σ.
            sigmas[first] = facts.road_type;
        }
        pieces.push((shared, first, d.len() - 1));
        level.push(facts.level);
    }
    // Local linear regression with Gaussian weights along the run; each sample's own class
    // sets its σ. Inside a run it is the Gaussian mean; near a run's ends, where the window
    // is one-sided, the line keeps a climbing road climbing instead of flattening it.
    let n = d.len();
    let mut smoothed = vec![0i64; n];
    for i in 0..n {
        let weights = kernels.of(sigmas[i]);
        let reach = (weights.len() as i64 - 1) * 10;
        let lo = d.partition_point(|x| *x < d[i] - reach);
        let hi = d.partition_point(|x| *x <= d[i] + reach);
        let (mut s0, mut s1, mut s2, mut t0, mut t1) = (0i128, 0i128, 0i128, 0i128, 0i128);
        for j in lo..hi {
            let x = i128::from(d[j] - d[i]);
            let metres = ((d[j] - d[i]).abs() + 5) / 10;
            let w = i128::from(weights[metres.min(weights.len() as i64 - 1) as usize]);
            let y = i128::from(h[j]);
            s0 += w;
            s1 += w * x;
            s2 += w * x * x;
            t0 += w * y;
            t1 += w * x * y;
        }
        let det = s0 * s2 - s1 * s1;
        smoothed[i] = if det > 0 {
            div_round(s2 * t0 - s1 * t1, det) as i64
        } else {
            div_round(t0, s0) as i64
        };
    }
    for (&(_, a, b), &is_level) in pieces.iter().zip(&level) {
        if is_level && b > a {
            straighten(&d[a..=b], &mut smoothed[a..=b]);
        }
    }
    Run {
        pieces,
        d,
        h: smoothed,
    }
}

/// Chains of a way's pieces, in a fixed order: from pieces no other piece leads into, then
/// the rest, in package order; each step takes the lowest unvisited piece that starts where
/// the chain ends.
fn chains(pieces: &[usize], nodes: &[(u32, u32)]) -> Vec<Vec<usize>> {
    let mut starting: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
    let mut ends: FxHashSet<u32> = FxHashSet::default();
    for (k, _) in pieces.iter().enumerate() {
        starting.entry(nodes[k].0).or_default().push(k);
        ends.insert(nodes[k].1);
    }
    let mut visited = vec![false; pieces.len()];
    let mut out = Vec::new();
    let heads = (0..pieces.len())
        .filter(|k| !ends.contains(&nodes[*k].0))
        .chain(0..pieces.len())
        .collect::<Vec<_>>();
    for head in heads {
        if visited[head] {
            continue;
        }
        visited[head] = true;
        let mut chain = vec![pieces[head]];
        let mut at = head;
        while let Some(&next) = starting
            .get(&nodes[at].1)
            .and_then(|list| list.iter().find(|k| !visited[**k]))
        {
            visited[next] = true;
            chain.push(pieces[next]);
            at = next;
        }
        out.push(chain);
    }
    out
}

/// The record of one piece's smoothed profile.
fn record(d: &[i64], shifted: &[i64]) -> SegmentElevation {
    let len = d[d.len() - 1] - d[0];
    let (mut climb, mut descent) = (0i64, 0i64);
    let (mut rise_sum, mut fall_sum) = (0i128, 0i128);
    for k in 1..shifted.len() {
        let (dh, dd) = (shifted[k] - shifted[k - 1], d[k] - d[k - 1]);
        if dh > 0 {
            climb += dh;
            if dd > 0 {
                rise_sum += div_round(i128::from(dh) * i128::from(dh) * 1000, i128::from(dd));
            }
        } else if dh < 0 {
            descent -= dh;
            if dd > 0 {
                fall_sum += div_round(i128::from(dh) * i128::from(dh) * 1000, i128::from(dd));
            }
        }
    }
    let mean = |sum: i128, total: i64| {
        if total > 0 {
            div_round(sum, i128::from(total)) as i64
        } else {
            0
        }
    };
    let (mut max_up, mut max_down) = (0i64, 0i64);
    if len <= WINDOW_DM {
        if len > 0 {
            let g = div_round(
                i128::from(shifted[shifted.len() - 1] - shifted[0]) * 1000,
                i128::from(len),
            ) as i64;
            max_up = g.max(0);
            max_down = (-g).max(0);
        }
    } else {
        let mut j = 0;
        for i in 0..d.len() {
            while j < d.len() && d[j] - d[i] < WINDOW_DM {
                j += 1;
            }
            if j == d.len() {
                break;
            }
            let g = div_round(
                i128::from(shifted[j] - shifted[i]) * 1000,
                i128::from(d[j] - d[i]),
            ) as i64;
            max_up = max_up.max(g);
            max_down = max_down.max(-g);
        }
    }
    let saturate = |dm: i64| dm.clamp(0, i64::from(MAX_DM)) as u16;
    SegmentElevation {
        climb_dm: saturate(climb),
        descent_dm: saturate(descent),
        rise: grade_code(mean(rise_sum, climb)),
        fall: grade_code(mean(fall_sum, descent)),
        max_up: grade_code(max_up),
        max_down: grade_code(max_down),
    }
}

/// Samples every shared info (see the module docs).
pub(crate) fn sample_elevation(
    terrain: &TerrainHeights,
    segments: &dyn Segments,
) -> ElevationOutput {
    let count = segments.count();
    let kernels = Kernels::new();
    // Known pieces, grouped by way in package order.
    let known = (0..count)
        .into_par_iter()
        .map_init(
            || (Profile::default(), Vec::new()),
            |(profile, shape), shared| {
                segments.shape(shared, shape);
                shape.len() >= 2 && sample(terrain, shape, profile).is_some()
            },
        )
        .collect::<Vec<bool>>();
    let mut by_way = (0..count)
        .map(|shared| (segments.facts(shared).way, shared))
        .collect::<Vec<_>>();
    by_way.sort_unstable();
    let mut ways = Vec::new();
    let mut start = 0;
    for k in 1..=by_way.len() {
        if k == by_way.len() || by_way[k].0 != by_way[start].0 {
            ways.push(start..k);
            start = k;
        }
    }
    // The runs of each way: chains split at unknown pieces.
    let runs_of = |range: std::ops::Range<usize>| -> Vec<Vec<usize>> {
        let pieces = by_way[range].iter().map(|(_, s)| *s).collect::<Vec<_>>();
        let nodes = pieces
            .iter()
            .map(|s| segments.facts(*s).nodes)
            .collect::<Vec<_>>();
        let mut runs = Vec::new();
        for chain in chains(&pieces, &nodes) {
            let mut run = Vec::new();
            for shared in chain {
                if known[shared] {
                    run.push(shared);
                } else if !run.is_empty() {
                    runs.push(std::mem::take(&mut run));
                }
            }
            if !run.is_empty() {
                runs.push(run);
            }
        }
        runs
    };
    // Records.
    let mut records = vec![SegmentElevation::UNKNOWN; count];
    let computed = ways
        .par_iter()
        .map_init(
            || (Profile::default(), Vec::new()),
            |(profile, shape), range| {
                let mut out = Vec::new();
                for run in runs_of(range.clone()) {
                    let smoothed = smooth_run(terrain, segments, &kernels, &run, profile, shape);
                    for &(shared, a, b) in &smoothed.pieces {
                        out.push((
                            shared,
                            record(&smoothed.d[a..=b], &smoothed.h[a..=b]),
                            (b - a + 1) as u64,
                        ));
                    }
                }
                out
            },
        )
        .flatten_iter()
        .collect::<Vec<_>>();
    let mut climb_dm = 0u64;
    let mut sample_count = 0u64;
    for (shared, rec, samples) in computed {
        records[shared] = rec;
        climb_dm += u64::from(rec.climb_dm);
        sample_count += samples;
    }
    let unknown_count = records.iter().filter(|r| !r.is_known()).count();
    ElevationOutput {
        records,
        unknown_count,
        climb_dm,
        sample_count,
        terrain_blocks_kept: terrain.blocks().len(),
        hash: terrain.hash(),
        spacing_ticks: terrain.spacing().ticks() as u32,
        sources: terrain.sources().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayfarer_terrain::lattice::{BLOCK_POSTS, Spacing};
    use wayfarer_terrain::terrain::Terrain;

    /// 4 × 4 blocks at 1″ around 50° N, 20° E, heights from `f(i, j)` (post indexes).
    fn terrain(f: impl Fn(i64, i64) -> i32) -> TerrainHeights {
        let s = Spacing::new(120).unwrap();
        let mut blocks = Vec::new();
        for bi in 2811..2815 {
            for bj in 1124..1128 {
                blocks.push(BlockId { bi, bj });
            }
        }
        let mut dm = Vec::new();
        for b in &blocks {
            for q in 0..BLOCK_POSTS {
                dm.push(f(b.i0() + (q / 64) as i64, b.j0() + (q % 64) as i64));
            }
        }
        let n = dm.len();
        let t = Terrain::new(
            s,
            blocks,
            dm,
            vec![0; n],
            vec![0; n],
            vec![0; n],
            vec![0; n],
        )
        .unwrap();
        TerrainHeights::read(&t.write(), |_| true).unwrap()
    }

    struct Piece {
        way: i64,
        nodes: (u32, u32),
        road_type: RoadType,
        level: bool,
        shape: Vec<(i32, i32)>,
    }

    struct Pieces(Vec<Piece>);

    impl Segments for Pieces {
        fn count(&self) -> usize {
            self.0.len()
        }
        fn facts(&self, shared: usize) -> SegmentFacts {
            let p = &self.0[shared];
            SegmentFacts {
                way: p.way,
                nodes: p.nodes,
                road_type: p.road_type,
                level: p.level,
            }
        }
        fn shape(&self, shared: usize, out: &mut Vec<(i32, i32)>) {
            out.clear();
            out.extend_from_slice(&self.0[shared].shape);
        }
    }

    fn e7(deg: f64) -> i32 {
        (deg * 1e7).round() as i32
    }

    /// A straight piece from (lat0, lng) to (lat1, lng).
    fn north(way: i64, nodes: (u32, u32), lat0: f64, lat1: f64, road_type: RoadType) -> Piece {
        Piece {
            way,
            nodes,
            road_type,
            level: false,
            shape: vec![(e7(lat0), e7(20.01)), (e7(lat1), e7(20.01))],
        }
    }

    #[test]
    fn flat_ground_has_no_climb() {
        let t = terrain(|_, _| 2_500);
        let segments = Pieces(vec![north(1, (0, 1), 50.0, 50.009, RoadType::Primary)]);
        let out = sample_elevation(&t, &segments);
        assert_eq!(out.records, vec![SegmentElevation::default()]);
        assert_eq!(out.unknown_count, 0);
    }

    #[test]
    fn a_steady_grade_keeps_its_climb_and_codes_both_ways() {
        // 20 dm per post northward: 2 m per 30.87 m, a 6.5 % grade.
        let t = terrain(|i, _| 10_000 + 20 * (i - 180_000) as i32);
        for road_type in [RoadType::Motorway, RoadType::Residential, RoadType::Track] {
            let segments = Pieces(vec![
                north(1, (0, 1), 50.0, 50.009, road_type),
                north(2, (1, 0), 50.009, 50.0, road_type),
            ]);
            let out = sample_elevation(&t, &segments);
            let (up, down) = (out.records[0], out.records[1]);
            // 1,000.8 m at 6.48 %: 64.8 m.
            assert!((645..=651).contains(&up.climb_dm), "{road_type:?} {up:?}");
            assert_eq!(up.descent_dm, 0);
            assert_eq!((up.rise, up.max_up, up.fall, up.max_down), (6, 6, 0, 0));
            assert_eq!(down, up.reversed(), "{road_type:?}");
        }
    }

    #[test]
    fn short_pieces_of_one_way_are_smoothed_as_one_chain() {
        // A 6.5 % grade with a 30 m step half way: one way of ten 100 m pieces.
        let t =
            terrain(|i, _| 10_000 + 20 * (i - 180_000) as i32 + if i >= 180_016 { 300 } else { 0 });
        let step = 0.0009;
        let pieces = (0..10)
            .map(|k| {
                north(
                    7,
                    (k, k + 1),
                    50.0 + k as f64 * step,
                    50.0 + (k + 1) as f64 * step,
                    RoadType::Primary,
                )
            })
            .collect::<Vec<_>>();
        let out = sample_elevation(&t, &Pieces(pieces));
        let climbs = out.records.iter().map(|r| r.climb_dm).collect::<Vec<_>>();
        // The step spreads over the pieces around it instead of landing on one.
        let most = *climbs.iter().max().unwrap();
        assert!(most < 65 + 150, "{climbs:?}");
        assert_eq!((climbs[0], climbs[9]), (65, 65), "{climbs:?}");
        assert!(out.records.iter().all(|r| r.descent_dm == 0), "{climbs:?}");
        let total: u32 = climbs.iter().map(|c| u32::from(*c)).sum();
        assert!((900..=1_000).contains(&total), "{climbs:?}");
    }

    #[test]
    fn bridges_are_straight_between_their_ends() {
        // A 40 m deep valley between 50.003° and 50.006° N.
        let t = terrain(|i, _| {
            if (180_011..180_021).contains(&i) {
                5_000 - 400
            } else {
                5_000
            }
        });
        let mut bridge = north(3, (0, 1), 50.0025, 50.0065, RoadType::Primary);
        bridge.level = true;
        let open = north(4, (2, 3), 50.0025, 50.0065, RoadType::Primary);
        let out = sample_elevation(&t, &Pieces(vec![bridge, open]));
        assert_eq!((out.records[0].climb_dm, out.records[0].descent_dm), (0, 0));
        assert!(out.records[1].climb_dm > 100, "{:?}", out.records[1]);
    }

    #[test]
    fn pieces_outside_the_terrain_are_unknown_and_split_their_chain() {
        let t = terrain(|i, _| 10_000 + 2 * (i - 180_000) as i32);
        let segments = Pieces(vec![
            north(5, (0, 1), 50.0, 50.004, RoadType::Tertiary),
            north(5, (1, 2), 50.004, 50.5, RoadType::Tertiary),
            north(5, (2, 3), 50.5, 50.504, RoadType::Tertiary),
        ]);
        let out = sample_elevation(&t, &segments);
        assert!(out.records[0].is_known());
        assert_eq!(out.records[1], SegmentElevation::UNKNOWN);
        assert_eq!(out.records[2], SegmentElevation::UNKNOWN);
        assert_eq!(out.unknown_count, 2);
    }

    #[test]
    fn records_do_not_depend_on_the_thread_count() {
        let t = terrain(|i, j| 10_000 + ((i * 37 + j * 11) % 97) as i32 * 3 + (i - 180_000) as i32);
        let pieces = (0..40)
            .map(|k| {
                let lat = 50.0 + (k % 10) as f64 * 0.0007;
                north(
                    k / 10,
                    (k as u32, k as u32 + 1),
                    lat,
                    lat + 0.0007,
                    RoadType::Residential,
                )
            })
            .collect::<Vec<_>>();
        let segments = Pieces(pieces);
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| sample_elevation(&t, &segments).records)
        };
        assert_eq!(run(1), run(4));
    }

    #[test]
    fn only_touched_blocks_are_kept() {
        let s = Spacing::new(120).unwrap();
        let blocks = vec![
            BlockId { bi: 2812, bj: 1125 },
            BlockId { bi: 2900, bj: 1125 },
        ];
        let n = blocks.len() * BLOCK_POSTS;
        let file = Terrain::new(
            s,
            blocks,
            vec![1; n],
            vec![0; n],
            vec![0; n],
            vec![0; n],
            vec![0; n],
        )
        .unwrap()
        .write();
        let segments = Pieces(vec![north(1, (0, 1), 50.0, 50.001, RoadType::Path)]);
        let kept = read_terrain(&file, &segments).unwrap();
        assert_eq!(kept.blocks(), &[BlockId { bi: 2812, bj: 1125 }]);
        assert!(read_terrain(&file[..20], &segments).is_err());
    }
}
