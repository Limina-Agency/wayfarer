//! The off-road leg over an incident surface (feature `terrain`).
//!
//! FEAT-X12's joint road-and-surface search has not landed, so a raster on a
//! terrain runs its own one-way version: the network search first, then one
//! multi-source Dijkstra over the surface's walker profile, seeded at every
//! lattice post a reached road piece crosses where a walker may leave the
//! road ([`TerrainPricer::exit_allowed`]). A seed's cost is the network time
//! at the point of the piece nearest the post, plus the walk from there to
//! the post at the post's own time per metre, plus the walker's switch
//! cost. Moves are costed in the direction they are walked: away from the
//! road for a forward raster, towards it in reverse. Paths never rejoin the
//! network, and the search stops at the cut-off. Integer microseconds and a
//! fixed tie order make the field the same on every platform.

use wayfarer_package::MobilityProfile;
use wayfarer_terrain::fuse;
use wayfarer_terrain::lattice::{TICKS_PER_DEG, div_round_i64, ticks_of_deg};
use wayfarer_terrain::search::{Graph, Search, Seed, Toward};

use super::RasterError;
use super::index::Frame;
use super::tree::Tree;
use crate::cancellation::RouteCancellation;
use crate::portals::TerrainPricer;

/// The least time from (or to) the network at each post of the surface.
pub(crate) struct Field {
    spacing: i64,
    grid: std::sync::Arc<wayfarer_terrain::search::Grid>,
    prof: usize,
    unit_us: u64,
    /// The search the field ran: microseconds per post.
    search: Search,
    facility: Vec<u32>,
}

impl Field {
    pub(crate) fn build(
        pricer: &TerrainPricer,
        index: &Tree,
        frame: &Frame,
        reverse: bool,
        max_time_s: f64,
        cancellation: &RouteCancellation,
    ) -> Result<Field, RasterError> {
        let grid = pricer.grid().clone();
        let prof = pricer
            .profile_index(MobilityProfile::OnFoot)
            .ok_or_else(|| RasterError::Terrain("the surface has no walker profile".into()))?;
        let class = pricer.walker;
        let graph = Graph::new(&grid, prof);
        let spacing = grid.spacing;
        let unit_us = grid.rules[prof].p.unit_us;
        let n = grid.h * grid.w;
        let mut facility = vec![u32::MAX; n];
        let limit_us = (max_time_s * 1e6).round() as u64;
        let switch_us = (class.switch_cost_s * 1e6).round() as u64;
        let per_m_us = |cell: usize| grid.t[prof][cell] as f64 * unit_us as f64;

        // Seeds: each post a piece crosses, at the piece's best point.
        let seeds = |seed: &mut dyn FnMut(Seed)| {
            for piece in index.pieces() {
                let ends =
                    [0, 1].map(|k| frame.degrees([f64::from(piece.x[k]), f64::from(piece.y[k])]));
                let ticks = |(lat, lng): (f64, f64)| Some((ticks_of_deg(lat)?, ticks_of_deg(lng)?));
                let (Some(a), Some(b)) = (ticks(ends[0]), ticks(ends[1])) else {
                    continue;
                };
                fuse::supercover_ticks(a, b, spacing, &mut |i, j| {
                    let Some(cell) = grid.cell_of(i, j) else {
                        return;
                    };
                    if !pricer.exit_allowed(prof, &class, cell) {
                        return;
                    }
                    let post = [
                        (i * spacing) as f64 / TICKS_PER_DEG as f64,
                        (j * spacing) as f64 / TICKS_PER_DEG as f64,
                    ];
                    let at = frame.point(post[0], post[1]);
                    let local = frame.row(post[0]);
                    let (ax, ay) = (
                        (f64::from(piece.x[0]) - at[0]) * local.sx,
                        f64::from(piece.y[0]) - at[1],
                    );
                    let (bx, by) = (
                        (f64::from(piece.x[1]) - at[0]) * local.sx,
                        f64::from(piece.y[1]) - at[1],
                    );
                    let (ux, uy) = (bx - ax, by - ay);
                    let length2 = ux * ux + uy * uy;
                    let s = if length2 > 0.0 {
                        (-(ax * ux + ay * uy) / length2).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let (px, py) = (ax + s * ux, ay + s * uy);
                    let walk_m = (px * px + py * py).sqrt();
                    let road_s =
                        f64::from(piece.t[0]) + (f64::from(piece.t[1]) - f64::from(piece.t[0])) * s;
                    let cost = (road_s * 1e6).round() as u64
                        + switch_us
                        + (walk_m * per_m_us(cell)).round() as u64;
                    if cost <= limit_us {
                        seed(Seed {
                            cell,
                            cost_us: cost,
                            tag: piece.facility,
                        });
                    }
                });
            }
        };

        // One search from every seed, ties by facility.
        let toward = if reverse { Toward::To } else { Toward::From };
        let mut search = Search::new(n);
        search.run_seeds(&graph, seeds, toward, limit_us, &mut facility, || {
            cancellation.check()
        })?;
        cancellation.check()?;
        Ok(Field {
            spacing,
            grid,
            prof,
            unit_us,
            search,
            facility,
        })
    }

    /// The time (seconds) and facility at the post nearest a cell's centre,
    /// plus the walk from the centre to the post: `Some(None)` where the
    /// field does not reach, `None` off the surface.
    #[allow(clippy::option_option)]
    pub(crate) fn sample(&self, lat: f64, lng: f64) -> Option<Option<(f64, u32)>> {
        let (lat_t, lng_t) = (ticks_of_deg(lat)?, ticks_of_deg(lng)?);
        let (i, j) = (
            div_round_i64(lat_t, self.spacing),
            div_round_i64(lng_t, self.spacing),
        );
        let cell = self.grid.cell_of(i, j)?;
        let time_us = self.search.d(cell);
        if time_us == u64::MAX {
            // Beyond the cut-off, or impassable ground (water, a closed
            // area): no time, but on the surface.
            return Some(None);
        }
        let post = (
            (i * self.spacing) as f64 / TICKS_PER_DEG as f64,
            (j * self.spacing) as f64 / TICKS_PER_DEG as f64,
        );
        let offset_m = wayfarer_package::math::haversine_m((lat, lng), post, 6_371_000.0);
        let per_m_us = self.grid.t[self.prof][cell] as f64 * self.unit_us as f64;
        let time_s = (time_us as f64 + (offset_m * per_m_us).round()) / 1e6;
        Some(Some((time_s, self.facility[cell])))
    }
}
