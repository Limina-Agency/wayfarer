//! Grades: how climbs and descents change the bicycle's and the truck's
//! time, from an edge's elevation summary (the `elevation` attribute group,
//! [`SegmentElevation`]), and the hill options that build on it.
//!
//! # Time on an edge
//!
//! The summary holds the edge's climb and descent and the grades they
//! happen at (climb-weighted, as grade codes). Its time is that of three
//! stretches: `L_up = min(L, climb / g_up)` climbing at `g_up`, `L_down =
//! min(L - L_up, descent / g_down)` descending at `g_down`, and the rest at
//! the flat speed. Against the time over a full 30 m profile, this is within
//! a few per cent per edge (`analysis/elevation.md`, section 4, summary A7).
//!
//! # Speeds by grade
//!
//! A physics model gives the speed at each of the 16 grade codes, once per
//! request ([`GradeSpeeds::for_profile`]): power against rolling resistance,
//! gravity and air drag, solved with arithmetic and square roots only, so
//! a cost is the same on every platform.
//!
//! - **Bicycle:** a rider of 90 kg with bicycle, whose power holds the
//!   cruising speed on the flat (the bicycle type's rolling resistance and
//!   drag area). Riders push harder uphill (1.2 times the flat power plus
//!   60 W: about 8 km/h up 6 % on a hybrid), keep pedalling on
//!   gentle descents and brake to 45 km/h, less on steep ones. A climb never
//!   goes faster than the flat, nor a climb and an equal descent together
//!   (so DEM noise doesn't speed up flat towns), and below 4.3 km/h the
//!   rider pushes. The
//!   speeds are ratios to the cruising speed, which scale the edge's flat
//!   speed (surface included).
//! - **Truck:** the vehicle's weight and engine power
//!   ([`TruckOptions::power_kw`]) cap its speed uphill; downhill, it holds an
//!   engine-braking speed from 90 km/h at 2 % to 30 km/h at 10 % and 15 km/h
//!   at 26 %. The road's own truck speed caps both.
//!
//! The constants are assumptions until calibrated (from GPX rides, as the
//! walking pace is).
//!
//! # Hill options
//!
//! - [`BicycleOptions::use_hills`] (0 to 1, as Valhalla's): below 1, a climb
//!   costs more than its time, so a hill-averse rider takes a flatter detour.
//! - `max_grade_pct` (bicycle and truck) closes edges steeper than it over
//!   any 100 m: uphill for a bicycle, either way for a truck.
//!
//! Both need a package with elevation; the engine refuses them otherwise.

use crate::{BicycleOptions, BicycleType, TruckOptions};
use wayfarer_package::elevation::{GRADE_CODE_PERMILLE, SegmentElevation, grade_permille};

const GRAVITY: f64 = 9.81;
const AIR_DENSITY_KG_M3: f64 = 1.2;

/// The bicycle's weight with its rider, kg.
const BICYCLE_MASS_KG: f64 = 90.0;
/// How much harder a rider pushes on a climb than on the flat: a factor
/// and a constant, since a rider soft-pedals on the flat (60 W hold a hybrid
/// at 18 km/h) but works on a climb.
const BICYCLE_CLIMB_EFFORT: f64 = 1.2;
const BICYCLE_CLIMB_EXTRA_W: f64 = 60.0;
/// The speed a rider brakes to on a descent, km/h.
const BICYCLE_DESCENT_CAP_KPH: f64 = 45.0;
/// Below this speed uphill, the rider walks the bicycle, km/h.
pub const BICYCLE_PUSH_FLOOR_KPH: f64 = 4.3;

const TRUCK_ROLLING_RESISTANCE: f64 = 0.0065;
const TRUCK_DRAG_AREA_M2: f64 = 5.5;

/// The speed at which `power_w` balances rolling resistance, gravity and
/// air drag on `grade` (rise over run), m/s: the root of `a v³ + b v = P`
/// with `a = ½ ρ CdA` and `b = m g (Crr + grade) / √(1 + grade²)`.
///
/// `a v³ + b v - P` is convex for `v > 0` and increasing wherever it is
/// positive, so Newton's method from a speed above the root falls onto it
/// monotonically; it stops when a step no longer lowers the speed.
/// Arithmetic and one square root only: the same bits everywhere.
fn speed_at_power_mps(power_w: f64, mass_kg: f64, rolling: f64, drag_m2: f64, grade: f64) -> f64 {
    let a = 0.5 * AIR_DENSITY_KG_M3 * drag_m2;
    let b = mass_kg * GRAVITY * (rolling + grade) / (1.0 + grade * grade).sqrt();
    let excess = |v: f64| a * v * v * v + b * v - power_w;
    let mut v = 1.0;
    while excess(v) <= 0.0 {
        v *= 2.0;
    }
    for _ in 0..100 {
        let next = v - excess(v) / (3.0 * a * v * v + b);
        if next >= v || next <= 0.0 {
            break;
        }
        v = next;
    }
    v
}

/// The rolling resistance and drag area of a bicycle type with its rider.
fn bicycle_resistance(kind: BicycleType) -> (f64, f64) {
    match kind {
        BicycleType::Road => (0.004, 0.32),
        BicycleType::Hybrid => (0.006, 0.45),
        BicycleType::City => (0.008, 0.55),
        BicycleType::Mountain => (0.010, 0.50),
    }
}

/// The speed a rider brakes to on a descent of `grade`, km/h: 45 km/h to
/// 8 %, then less, down to 15 km/h.
fn bicycle_descent_cap_kph(grade: f64) -> f64 {
    if grade <= 0.08 {
        BICYCLE_DESCENT_CAP_KPH
    } else {
        (BICYCLE_DESCENT_CAP_KPH - 250.0 * (grade - 0.08)).max(15.0)
    }
}

/// The speed a truck holds on a descent of `grade` by engine braking,
/// km/h: unlimited to 2 %, then 90 km/h falling to 30 km/h at 10 % and to
/// 15 km/h at 26 %.
fn truck_descent_cap_kph(grade: f64) -> f64 {
    if grade <= 0.02 {
        f64::INFINITY
    } else if grade <= 0.10 {
        90.0 - 750.0 * (grade - 0.02)
    } else {
        (30.0 - 93.75 * (grade - 0.10)).max(15.0)
    }
}

/// Speeds by grade code for one request's bicycle or truck.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradeSpeeds {
    /// The profile reads no grades.
    None,
    /// Speed ratios to the flat, climbing and descending at each code.
    Bicycle { up: [f32; 16], down: [f32; 16] },
    /// Speed caps in km/h, climbing (engine power) and descending (engine
    /// braking) at each code.
    Truck { up: [f32; 16], down: [f32; 16] },
}

impl GradeSpeeds {
    /// The speeds of `profile` under `options` (normalized).
    pub fn for_profile(
        profile: wayfarer_package::MobilityProfile,
        options: &crate::RouteCostingOptions,
    ) -> Self {
        match profile {
            wayfarer_package::MobilityProfile::Bicycle => {
                Self::bicycle(&options.bicycle.normalized())
            }
            wayfarer_package::MobilityProfile::Truck => Self::truck(&options.truck.normalized()),
            _ => Self::None,
        }
    }

    fn bicycle(options: &BicycleOptions) -> Self {
        let (rolling, drag) = bicycle_resistance(options.bicycle_type);
        let cruise = options.cruising_speed_kph() / 3.6;
        let flat_power = cruise
            * (BICYCLE_MASS_KG * GRAVITY * rolling
                + 0.5 * AIR_DENSITY_KG_M3 * drag * cruise * cruise);
        let (mut up, mut down) = ([1.0f32; 16], [1.0f32; 16]);
        for code in 1..16 {
            let grade = f64::from(GRADE_CODE_PERMILLE[code]) / 1000.0;
            let climbing = speed_at_power_mps(
                flat_power * BICYCLE_CLIMB_EFFORT + BICYCLE_CLIMB_EXTRA_W,
                BICYCLE_MASS_KG,
                rolling,
                drag,
                grade,
            );
            up[code] = (climbing / cruise).min(1.0) as f32;
            let descending = speed_at_power_mps(flat_power, BICYCLE_MASS_KG, rolling, drag, -grade)
                .min(bicycle_descent_cap_kph(grade) / 3.6);
            // Riders work harder on climbs than on the flat, so a descent at
            // the flat power would make rolling terrain faster than the
            // flat (and 30 m DEM noise rolls every flat city). A climb and
            // an equal descent at one grade never beat the flat: the
            // descent is held to the harmonic bound `1 / (2 - 1 / up)`.
            let bound = 2.0 - 1.0 / f64::from(up[code]);
            let ratio = (descending / cruise).max(1.0);
            down[code] = if bound > 0.0 {
                ratio.min(1.0 / bound)
            } else {
                ratio
            } as f32;
        }
        Self::Bicycle { up, down }
    }

    fn truck(options: &TruckOptions) -> Self {
        let mass = options.weight_t * 1000.0;
        let power = options.power_kw * 1000.0;
        let (mut up, mut down) = ([f32::INFINITY; 16], [f32::INFINITY; 16]);
        for code in 1..16 {
            let grade = f64::from(GRADE_CODE_PERMILLE[code]) / 1000.0;
            let climbing = speed_at_power_mps(
                power,
                mass,
                TRUCK_ROLLING_RESISTANCE,
                TRUCK_DRAG_AREA_M2,
                grade,
            );
            up[code] = (climbing * 3.6) as f32;
            down[code] = truck_descent_cap_kph(grade) as f32;
        }
        Self::Truck { up, down }
    }

    /// The time to cover `distance_m` of an edge with `elevation` (in its
    /// direction of travel) whose flat speed is `flat_kph`, s.
    pub fn duration_s(&self, distance_m: f64, flat_kph: f64, elevation: &SegmentElevation) -> f64 {
        let distance_m = distance_m.max(0.0);
        let flat_kph = flat_kph.max(1.0);
        let (up_kph, down_kph) = match self {
            Self::None => return distance_m / (flat_kph / 3.6),
            Self::Bicycle { up, down } => {
                let climb = |code: u8| {
                    (flat_kph * f64::from(up[usize::from(code)]))
                        .max(BICYCLE_PUSH_FLOOR_KPH.min(flat_kph))
                };
                let descend = |code: u8| flat_kph * f64::from(down[usize::from(code)]);
                (climb(elevation.rise), descend(elevation.fall))
            }
            Self::Truck { up, down } => (
                flat_kph.min(f64::from(up[usize::from(elevation.rise)])),
                flat_kph.min(f64::from(down[usize::from(elevation.fall)])),
            ),
        };
        let (up_m, down_m) = climb_and_descent_lengths(distance_m, elevation);
        let flat_m = distance_m - up_m - down_m;
        (flat_m / flat_kph + up_m / up_kph.max(1.0) + down_m / down_kph.max(1.0)) * 3.6
    }
}

/// The lengths of an edge that climb and that descend (`L_up`, `L_down`),
/// from its climb and descent and the grades they happen at. Grade code 0
/// (under 0.5 %) counts as flat.
pub fn climb_and_descent_lengths(distance_m: f64, elevation: &SegmentElevation) -> (f64, f64) {
    if !elevation.is_known() {
        return (0.0, 0.0);
    }
    let length = |height_dm: u16, code: u8, within: f64| {
        let grade = f64::from(grade_permille(code)) / 1000.0;
        if grade <= 0.0 || height_dm == 0 {
            0.0
        } else {
            (f64::from(height_dm) / 10.0 / grade).min(within)
        }
    };
    let up = length(elevation.climb_dm, elevation.rise, distance_m);
    let down = length(elevation.descent_dm, elevation.fall, distance_m - up);
    (up, down)
}

/// How much more than its time a climb costs a rider with `use_hills`
/// (0 avoids hills, 1 minds them no more than their time): `1 + 2 (1 -
/// use_hills) s k`, for the climbing share `s` of the edge and `k = (g /
/// 6 %)²` at its climbing grade `g`, at most 6.
pub fn bicycle_hill_factor(distance_m: f64, elevation: &SegmentElevation, use_hills: f64) -> f64 {
    let avoid = 1.0 - crate::bounded(use_hills);
    if avoid <= 0.0 || distance_m <= 0.0 {
        return 1.0;
    }
    let (up_m, _) = climb_and_descent_lengths(distance_m, elevation);
    if up_m <= 0.0 {
        return 1.0;
    }
    let grade = f64::from(grade_permille(elevation.rise)) / 60.0;
    1.0 + 2.0 * avoid * (up_m / distance_m) * (grade * grade).min(6.0)
}

/// Whether an edge with `elevation` is steeper over some 100 m than
/// `max_grade_pct` allows: uphill only, or (`both_ways`, trucks) either way.
pub fn exceeds_max_grade(
    elevation: &SegmentElevation,
    max_grade_pct: f64,
    both_ways: bool,
) -> bool {
    if !elevation.is_known() {
        return false;
    }
    let limit = max_grade_pct * 10.0;
    let steeper = |code: u8| f64::from(grade_permille(code)) > limit;
    steeper(elevation.max_up) || (both_ways && steeper(elevation.max_down))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elevation(climb_dm: u16, descent_dm: u16, rise: u8, fall: u8) -> SegmentElevation {
        SegmentElevation {
            climb_dm,
            descent_dm,
            rise,
            fall,
            max_up: rise,
            max_down: fall,
        }
    }

    #[test]
    fn power_balances_the_resistances_at_the_solved_speed() {
        for grade in [-0.2, -0.05, 0.0, 0.04, 0.12, 0.26] {
            let v = speed_at_power_mps(200.0, 90.0, 0.006, 0.45, grade);
            let b = 90.0 * GRAVITY * (0.006 + grade) / (1.0 + grade * grade).sqrt();
            let power = 0.5 * AIR_DENSITY_KG_M3 * 0.45 * v * v * v + b * v;
            assert!((power - 200.0).abs() < 1e-6, "{grade}: {power}");
        }
    }

    #[test]
    fn a_bicycle_slows_on_climbs_and_speeds_up_on_descents_to_a_cap() {
        let GradeSpeeds::Bicycle { up, down } = GradeSpeeds::bicycle(&BicycleOptions::default())
        else {
            panic!()
        };
        assert_eq!((up[0], down[0]), (1.0, 1.0));
        for code in 1..16 {
            assert!(up[code] <= up[code - 1], "{up:?}");
            assert!(down[code] >= 1.0, "{down:?}");
            // An equal climb and descent never beat the flat.
            let pair = 1.0 / f64::from(up[code]) + 1.0 / f64::from(down[code]);
            assert!(pair >= 2.0 - 1e-6, "{code}: {pair}");
        }
        // A hybrid at 18 km/h: about 8 km/h up 6 %, 45 km/h down 8 %.
        let up_6 = 18.0 * f64::from(up[6]);
        assert!((6.5..10.0).contains(&up_6), "{up_6}");
        assert!((18.0 * f64::from(down[8]) - 45.0).abs() < 0.01);
        assert!(18.0 * f64::from(down[15]) < 20.0);
    }

    #[test]
    fn a_truck_crawls_up_steep_grades_and_brakes_down_them() {
        let GradeSpeeds::Truck { up, down } = GradeSpeeds::truck(&TruckOptions::default()) else {
            panic!()
        };
        // 40 t at 280 kW: about 45 km/h up 5 %.
        assert!((35.0..55.0).contains(&up[5]), "{up:?}");
        assert!(up[15] < 15.0);
        assert!((down[10] - 30.0).abs() < 1e-4);
        assert_eq!(down[1], f32::INFINITY);
        let light = GradeSpeeds::truck(&TruckOptions {
            weight_t: 12.0,
            ..TruckOptions::default()
        });
        let GradeSpeeds::Truck { up: light_up, .. } = light else {
            panic!()
        };
        assert!(light_up[5] > up[5]);
    }

    #[test]
    fn an_edge_climbs_at_its_grade_and_is_flat_elsewhere() {
        // 1 km climbing 30 m at 6 %: 500 m up, 500 m flat.
        let rising = elevation(300, 0, 6, 0);
        assert_eq!(climb_and_descent_lengths(1000.0, &rising), (500.0, 0.0));
        let speeds = GradeSpeeds::bicycle(&BicycleOptions::default());
        let GradeSpeeds::Bicycle { up, .. } = speeds else {
            panic!()
        };
        let expected = (500.0 / 18.0 + 500.0 / (18.0 * f64::from(up[6]))) * 3.6;
        assert!((speeds.duration_s(1000.0, 18.0, &rising) - expected).abs() < 1e-9);
        // Flat, unknown and profile-free edges take the flat time.
        let flat = 1000.0 / 18.0 * 3.6;
        for record in [SegmentElevation::default(), SegmentElevation::UNKNOWN] {
            assert!((speeds.duration_s(1000.0, 18.0, &record) - flat).abs() < 1e-9);
        }
        assert!((GradeSpeeds::None.duration_s(1000.0, 18.0, &rising) - flat).abs() < 1e-9);
        // The climb cannot be longer than the edge, the descent than the rest.
        let steep = elevation(900, 900, 1, 1);
        assert_eq!(climb_and_descent_lengths(1000.0, &steep), (1000.0, 0.0));
    }

    #[test]
    fn hill_aversion_and_grade_limits() {
        let rising = elevation(600, 0, 6, 0);
        assert_eq!(bicycle_hill_factor(1000.0, &rising, 1.0), 1.0);
        assert!((bicycle_hill_factor(1000.0, &rising, 0.5) - 2.0).abs() < 1e-9);
        assert!((bicycle_hill_factor(1000.0, &rising, 0.0) - 3.0).abs() < 1e-9);
        assert_eq!(
            bicycle_hill_factor(1000.0, &SegmentElevation::default(), 0.0),
            1.0
        );
        let falling = rising.reversed();
        assert!(exceeds_max_grade(&rising, 5.0, false));
        assert!(!exceeds_max_grade(&rising, 6.0, false));
        assert!(!exceeds_max_grade(&falling, 5.0, false));
        assert!(exceeds_max_grade(&falling, 5.0, true));
        assert!(!exceeds_max_grade(&SegmentElevation::UNKNOWN, 0.0, true));
    }
}
