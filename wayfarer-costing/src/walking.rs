//! Slopes on foot: how climbs and descents change a walker's time, from an
//! edge's elevation summary (the `elevation` attribute group,
//! [`SegmentElevation`]) and the walking pace model's slope curve
//! ([`crate::pace`]).
//!
//! # Time on an edge
//!
//! The summary holds an edge's climb and descent and the grades they happen
//! at. Its time is that of three stretches ([`slope_stretches`]): one
//! climbing, one descending and the rest on the flat, each at the flat speed
//! times the slope curve at its grade. The grade codes end at 26 %, which a
//! mountain path exceeds, so where a climb and a descent at their coded
//! grades would be longer than the edge, both are steepened until they fit.
//!
//! # What the walking profiles do with it
//!
//! `OnFoot` and `Legged` take their flat time (way type, surface, fords)
//! times [`walking_time_factor`]: the built-in curve
//! ([`DEFAULT_SLOPE_PERMILLE`]), fitted on 2,945 km of GPS tracks. It gives
//! 1.15 times the flat time up 10 %, 1.44 up 20 %, 1.23 down 20 % and 1.83
//! down 40 %. The curve is 0.8 % faster than the flat at -3 %; the profiles
//! leave that out, so an edge never takes less than its flat time. A
//! package's stored on-foot costs, which are flat, therefore bound the
//! slope-aware ones from below, and noise in the heights cannot speed up a
//! flat town.
//!
//! On steps, the flat speed is already the speed of climbing a stair, so
//! steps take the longer of that time and a footpath's time on the slope,
//! not the product.

use wayfarer_package::elevation::{SegmentElevation, grade_permille};

use crate::pace::{DEFAULT_SLOPE_PERMILLE, PaceModel};

/// The climbing and the descending part of an edge (see
/// [`slope_stretches`]); the rest of it is flat.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub struct SlopeStretches {
    /// Length climbing, m.
    pub up_m: f64,
    /// Its grade, rise over run (0 when nothing climbs).
    pub up_grade: f64,
    /// Length descending, m.
    pub down_m: f64,
    /// Its grade, a positive number (0 when nothing descends).
    pub down_grade: f64,
}

/// Splits an edge of `distance_m` into the stretches its climb and descent
/// take at the grades `elevation` gives them, in its direction of travel.
///
/// Where the two are longer than the edge together (it is steeper than its
/// grade codes say: they end at 26 %), both shrink in proportion and
/// steepen accordingly, so the heights are always kept. An edge without
/// elevation, and grades under 0.5 % (code 0), count as flat.
pub fn slope_stretches(distance_m: f64, elevation: &SegmentElevation) -> SlopeStretches {
    if !elevation.is_known() || distance_m <= 0.0 {
        return SlopeStretches::default();
    }
    let stretch = |height_dm: u16, code: u8| {
        let (height_m, grade) = (
            f64::from(height_dm) / 10.0,
            f64::from(grade_permille(code)) / 1_000.0,
        );
        if grade <= 0.0 || height_dm == 0 {
            (0.0, 0.0)
        } else {
            (height_m / grade, grade)
        }
    };
    let (up_m, up_grade) = stretch(elevation.climb_dm, elevation.rise);
    let (down_m, down_grade) = stretch(elevation.descent_dm, elevation.fall);
    let steepen = ((up_m + down_m) / distance_m).max(1.0);
    SlopeStretches {
        up_m: up_m / steepen,
        up_grade: up_grade * steepen,
        down_m: down_m / steepen,
        down_grade: down_grade * steepen,
    }
}

/// The slope curve at `grade` (rise over run) as a share of the flat speed:
/// linear between the table's 1 % steps, clamped at +-100 %.
fn slope_speed(slope_permille: &[u16], grade: f64) -> f64 {
    let at = (grade * 100.0).clamp(-100.0, 100.0) + 100.0;
    let step = (at as usize).min(slope_permille.len().saturating_sub(2));
    let (low, high) = (
        f64::from(slope_permille[step]),
        f64::from(slope_permille[step + 1]),
    );
    (low + (high - low) * (at - step as f64)) / 1_000.0
}

/// The time over an edge, as a multiple of its flat time, on a slope curve
/// whose speeds are held to at most `fastest` times the flat speed.
fn time_factor(
    slope_permille: &[u16],
    fastest: f64,
    distance_m: f64,
    elevation: &SegmentElevation,
) -> f64 {
    let slopes = slope_stretches(distance_m, elevation);
    if slopes.up_m <= 0.0 && slopes.down_m <= 0.0 {
        return 1.0;
    }
    // The time each stretch takes beyond its flat time, over the edge's.
    let extra = |length_m: f64, grade: f64| {
        length_m * (1.0 / slope_speed(slope_permille, grade).min(fastest) - 1.0)
    };
    1.0 + (extra(slopes.up_m, slopes.up_grade) + extra(slopes.down_m, -slopes.down_grade))
        / distance_m
}

/// How many times its flat time an edge of `distance_m` takes on foot, for
/// its `elevation` in the direction of travel: at least 1 (see the module
/// docs), and exactly 1 without elevation or on the flat.
pub fn walking_time_factor(distance_m: f64, elevation: &SegmentElevation) -> f64 {
    time_factor(&DEFAULT_SLOPE_PERMILLE, 1.0, distance_m, elevation).max(1.0)
}

impl PaceModel {
    /// How many times its flat time an edge of `distance_m` takes under this
    /// model's slope curve, for its `elevation` in the direction of travel
    /// (see [`slope_stretches`]): the model's expected time over the edge is
    /// [`Self::duration_ms`] at no rise times this. Below 1 on the gentle
    /// descents the curve is fastest on. A model that failed
    /// [`Self::validate`] may panic.
    pub fn slope_time_factor(&self, distance_m: f64, elevation: &SegmentElevation) -> f64 {
        time_factor(&self.slope_permille, f64::INFINITY, distance_m, elevation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayfarer_package::elevation::grade_code;

    /// A record climbing `climb_m` and descending `descent_m` at the given
    /// grades (per mille).
    fn record(climb_m: u16, up: i64, descent_m: u16, down: i64) -> SegmentElevation {
        SegmentElevation {
            climb_dm: climb_m * 10,
            descent_dm: descent_m * 10,
            rise: grade_code(up),
            fall: grade_code(down),
            max_up: grade_code(up),
            max_down: grade_code(down),
        }
    }

    #[test]
    fn stretches_follow_the_coded_grades_and_keep_the_heights() {
        // 1 km: 50 m up at 10 %, 20 m down at 5 %, 100 m flat.
        let slopes = slope_stretches(1_000.0, &record(50, 100, 20, 50));
        assert_eq!((slopes.up_m, slopes.up_grade), (500.0, 0.1));
        assert_eq!((slopes.down_m, slopes.down_grade), (400.0, 0.05));
        // 400 m up in 1 km is 40 %, past the last grade code (26 %).
        let steep = slope_stretches(1_000.0, &record(400, 400, 0, 0));
        assert!((steep.up_m - 1_000.0).abs() < 1e-9, "{steep:?}");
        assert!((steep.up_grade - 0.4).abs() < 1e-12, "{steep:?}");
        // Up and down 200 m each in 1 km: both at 40 %, half the way each.
        let ridge = slope_stretches(1_000.0, &record(200, 400, 200, 400));
        assert!((ridge.up_m - 500.0).abs() < 1e-9, "{ridge:?}");
        assert!((ridge.up_m * ridge.up_grade - 200.0).abs() < 1e-9);
        assert!((ridge.down_m * ridge.down_grade - 200.0).abs() < 1e-9);
        for flat in [SegmentElevation::default(), SegmentElevation::UNKNOWN] {
            assert_eq!(slope_stretches(1_000.0, &flat), SlopeStretches::default());
        }
        assert_eq!(
            slope_stretches(0.0, &record(1, 100, 0, 0)),
            SlopeStretches::default()
        );
    }

    #[test]
    fn time_follows_the_slope_curve() {
        let climbing =
            |permille: i64, climb_m| walking_time_factor(1_000.0, &record(climb_m, permille, 0, 0));
        // The curve: 0.873 of the flat speed at +10 %, 0.696 at +20 %.
        assert!((climbing(100, 100) - 1.0 / 0.873).abs() < 1e-9);
        // 21 % is the code nearest 20 %: 210 m over the whole kilometre.
        assert!((climbing(210, 210) - 1.0 / 0.679).abs() < 1e-9);
        // 40 %, past the last code: the curve at 40 %, not at 26 %.
        let table = f64::from(DEFAULT_SLOPE_PERMILLE[140]) / 1_000.0;
        assert!((climbing(400, 400) - 1.0 / table).abs() < 1e-9);
        // Halfway up at 10 %: half the extra time.
        assert!((climbing(100, 50) - (1.0 + 0.5 * (1.0 / 0.873 - 1.0))).abs() < 1e-9);
        // Steep descents are slower than the flat too, but not as slow.
        let down = walking_time_factor(1_000.0, &record(0, 0, 210, 210));
        assert!(down > 1.2 && down < climbing(210, 210), "{down}");
    }

    #[test]
    fn a_walk_never_beats_its_flat_time() {
        for code in 0..16u8 {
            for climb_dm in [0, 1, 40, 700, 5_000, 65_534] {
                for descent_dm in [0, 1, 40, 700, 5_000, 65_534] {
                    let record = SegmentElevation {
                        climb_dm,
                        descent_dm,
                        rise: code,
                        fall: 15 - code,
                        max_up: code,
                        max_down: 15 - code,
                    };
                    for distance_m in [0.0, 0.5, 30.0, 1_234.5] {
                        let factor = walking_time_factor(distance_m, &record);
                        // At +-100 % the curve ends at a quarter of the speed.
                        assert!((1.0..4.0).contains(&factor), "{factor} {record:?}");
                    }
                }
            }
        }
        for flat in [SegmentElevation::default(), SegmentElevation::UNKNOWN] {
            assert_eq!(walking_time_factor(500.0, &flat), 1.0);
        }
        // The curve itself is fastest going gently down.
        let gentle = record(0, 0, 30, 30);
        assert_eq!(walking_time_factor(1_000.0, &gentle), 1.0);
        let model = PaceModel::default().slope_time_factor(1_000.0, &gentle);
        assert!((model - 1.0 / 1.008).abs() < 1e-9, "{model}");
    }

    #[test]
    fn the_pace_model_agrees_with_its_own_durations() {
        use crate::pace::{PacePercentile, PaceTrailClass};
        let model = PaceModel::default();
        let ms = |rise_mm| {
            model.duration_ms(
                1_000_000,
                rise_mm,
                PaceTrailClass::Path,
                PacePercentile::Expected,
            ) as f64
        };
        for (rise_m, permille) in [(100u16, 100i64), (170, 170), (300, 300)] {
            let up = model.slope_time_factor(1_000.0, &record(rise_m, permille, 0, 0));
            assert!((ms(i64::from(rise_m) * 1_000) / ms(0) - up).abs() < 1e-4);
            let down = model.slope_time_factor(1_000.0, &record(0, 0, rise_m, permille));
            assert!((ms(-i64::from(rise_m) * 1_000) / ms(0) - down).abs() < 1e-4);
        }
    }
    /// The walking profiles take the factor on paths, the longer of stair
    /// time and sloped path time on steps, and nothing on a ferry; vehicles
    /// do not read it.
    #[test]
    fn walking_profiles_apply_slopes_to_their_flat_time() {
        use crate::{CostModel, RouteCostingOptions};
        use wayfarer_package::{
            GraphViewEdge, MobilityProfile, RoadEdge, RoadNode, RoadType, SharedEdgeInfo,
        };
        let options = RouteCostingOptions::default();
        let duration = |profile, highway: &str, is_ferry, elevation| {
            CostModel::new(profile, &options).edge_duration_s(&GraphViewEdge {
                edge: RoadEdge {
                    distance_m: 100.0,
                    ..Default::default()
                },
                source: RoadNode::default(),
                target: RoadNode::default(),
                source_index: 0,
                target_index: 1,
                raw_edge_index: 0,
                shared_info: std::sync::Arc::new(SharedEdgeInfo {
                    road_type: RoadType::Path,
                    highway: Some(highway.into()),
                    is_ferry,
                    ..Default::default()
                }),
                osm_way_id: 0,
                geometry: Vec::new(),
                elevation,
            })
        };
        let gentle = record(5, 50, 0, 0);
        let steep = record(100, 260, 0, 0);
        for profile in [MobilityProfile::OnFoot, MobilityProfile::Legged] {
            let path = duration(profile, "footway", false, None);
            let steps = duration(profile, "steps", false, None);
            assert!(
                steps > path,
                "{profile:?}: {steps} s of steps, {path} s of path"
            );
            for slope in [gentle, steep] {
                let factor = walking_time_factor(100.0, &slope);
                let sloped = duration(profile, "footway", false, Some(slope));
                assert!((sloped - path * factor).abs() < 1e-9, "{profile:?}");
                let climbed = duration(profile, "steps", false, Some(slope));
                assert!((climbed - steps.max(path * factor)).abs() < 1e-9);
            }
            assert_eq!(
                duration(profile, "footway", true, Some(steep)),
                duration(profile, "footway", true, None)
            );
        }
        assert_eq!(
            duration(MobilityProfile::Wheeled, "residential", false, Some(steep)),
            duration(MobilityProfile::Wheeled, "residential", false, None)
        );
    }
}
