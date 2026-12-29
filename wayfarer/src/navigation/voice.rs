//! When to speak: each maneuver has up to three prompts, at distances that
//! follow the speed, so that a driver on a motorway and a walker hear them
//! the same time ahead.

use serde::{Deserialize, Serialize};

use crate::types::{RouteManeuver, RouteManeuverKind};

const DEFAULT_EARLY_S: f64 = 75.0;
const DEFAULT_NEAR_S: f64 = 20.0;
const DEFAULT_NOW_S: f64 = 5.0;
const DEFAULT_GAP_S: f64 = 8.0;
const DEFAULT_MIN_NOW_DISTANCE_M: f64 = 20.0;
const DEFAULT_MAX_EARLY_DISTANCE_M: f64 = 3_000.0;
/// A prompt is forgotten once the position is this far behind the place it
/// was given at: the stretch is travelled again. Less is position noise.
const FORGET_PROMPT_BEHIND_M: f64 = 50.0;

/// When voice prompts are due. Each stage's distance to the maneuver is the
/// speed times its seconds: the sample's own speed, or without one the
/// route's expected speed there. A stage of 0 seconds is left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct RouteVoicePromptOptions {
    /// Seconds ahead of the first prompt ("In 2 km, take the exit"): 75.
    pub early_seconds: f64,
    /// Seconds ahead of the reminder ("In 300 m, turn right"): 20.
    pub near_seconds: f64,
    /// Seconds ahead of the last prompt ("Turn right"): 5. The status is
    /// `approaching_maneuver` from this distance on too, when the sample has
    /// a speed and it is more than `approaching_maneuver_distance_meters`.
    pub now_seconds: f64,
    /// An early or near prompt is left out when the next stage would follow
    /// it sooner than this, and the maneuver after the prompted one is told
    /// with it ("then turn left") when it follows sooner: 8.
    pub gap_seconds: f64,
    /// The last prompt comes no nearer to the maneuver than this, whatever
    /// the speed: 20 m.
    pub min_now_distance_meters: f64,
    /// No prompt comes farther ahead than this: 3,000 m.
    pub max_early_distance_meters: f64,
}

wayfarer_package::with_setters!(RouteVoicePromptOptions {
    with_early_seconds(early_seconds: f64),
    with_near_seconds(near_seconds: f64),
    with_now_seconds(now_seconds: f64),
    with_gap_seconds(gap_seconds: f64),
    with_min_now_distance_meters(min_now_distance_meters: f64),
    with_max_early_distance_meters(max_early_distance_meters: f64),
});

impl Default for RouteVoicePromptOptions {
    fn default() -> Self {
        Self {
            early_seconds: DEFAULT_EARLY_S,
            near_seconds: DEFAULT_NEAR_S,
            now_seconds: DEFAULT_NOW_S,
            gap_seconds: DEFAULT_GAP_S,
            min_now_distance_meters: DEFAULT_MIN_NOW_DISTANCE_M,
            max_early_distance_meters: DEFAULT_MAX_EARLY_DISTANCE_M,
        }
    }
}

impl RouteVoicePromptOptions {
    /// The distance to a maneuver from which `stage` is due at `speed_mps`;
    /// `None` when the stage is left out.
    fn distance_m(&self, stage: RouteVoicePromptStage, speed_mps: f64) -> Option<f64> {
        let (seconds, least_m) = match stage {
            RouteVoicePromptStage::Early => (self.early_seconds, 0.0),
            RouteVoicePromptStage::Near => (self.near_seconds, 0.0),
            RouteVoicePromptStage::Now => (self.now_seconds, self.min_now_distance_meters),
        };
        (seconds > 0.0).then(|| {
            (speed_mps * seconds)
                .min(self.max_early_distance_meters)
                .max(least_m)
        })
    }

    /// The distance of the last prompt, 0 when it is left out.
    pub(super) fn now_distance_m(&self, speed_mps: f64) -> f64 {
        self.distance_m(RouteVoicePromptStage::Now, speed_mps)
            .unwrap_or(0.0)
    }

    /// The stage due `distance_m` before a maneuver, if any.
    fn stage_at(&self, distance_m: f64, speed_mps: f64) -> Option<RouteVoicePromptStage> {
        // The later stage's distance, nearest the maneuver first.
        let mut later_m = None;
        for stage in [
            RouteVoicePromptStage::Now,
            RouteVoicePromptStage::Near,
            RouteVoicePromptStage::Early,
        ] {
            let Some(from_m) = self.distance_m(stage, speed_mps) else {
                continue;
            };
            if distance_m <= from_m {
                let too_soon = later_m
                    .is_some_and(|later_m| distance_m - later_m < self.gap_seconds * speed_mps);
                return (!too_soon).then_some(stage);
            }
            later_m = Some(from_m);
        }
        None
    }
}

/// How far ahead of its maneuver a voice prompt is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RouteVoicePromptStage {
    /// Well ahead: say the distance, then the instruction.
    Early,
    /// Shortly before: say the distance, then the instruction.
    Near,
    /// At the maneuver: say the instruction alone.
    Now,
}

/// A prompt to speak with this sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RouteVoicePrompt {
    pub stage: RouteVoicePromptStage,
    /// The maneuver to speak of, an index into the input's `maneuvers`.
    pub maneuver_index: usize,
    /// From the snapped position to the maneuver.
    pub distance_meters: f64,
    /// The next maneuver, when it follows this one too soon for prompts of
    /// its own: "Turn right, then turn left".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then_maneuver_index: Option<usize>,
}

/// The last prompt given on a route and where, which each progress takes
/// from the one before so that no prompt is given twice.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RouteLastVoicePrompt {
    pub stage: RouteVoicePromptStage,
    pub maneuver_index: usize,
    /// The progress's `routeFraction` when it was given.
    pub route_fraction: f64,
}

/// Where a sample is, for [`voice_prompt`].
pub(super) struct Position<'a> {
    pub(super) maneuvers: &'a [RouteManeuver],
    /// Each maneuver's distance along the route, and the seconds from it to
    /// the route's end.
    pub(super) maneuver_distances: &'a [f64],
    pub(super) maneuver_remaining_seconds: &'a [f64],
    pub(super) distance_along_m: f64,
    pub(super) total_distance_m: f64,
    pub(super) speed_mps: f64,
}

/// The prompt due at `position`, and the last one given after it.
pub(super) fn voice_prompt(
    position: &Position<'_>,
    last: Option<RouteLastVoicePrompt>,
    options: &RouteVoicePromptOptions,
) -> (Option<RouteVoicePrompt>, Option<RouteLastVoicePrompt>) {
    let last = last.filter(|last| {
        position.distance_along_m
            >= last.route_fraction * position.total_distance_m - FORGET_PROMPT_BEHIND_M
    });
    let mut ahead = (0..position.maneuvers.len()).filter(|&index| {
        is_spoken(&position.maneuvers[index])
            && position.maneuver_distances[index] > position.distance_along_m + 1.0
    });
    let Some(maneuver_index) = ahead.next() else {
        return (None, last);
    };
    let distance_meters = position.maneuver_distances[maneuver_index] - position.distance_along_m;
    let Some(stage) = options
        .stage_at(distance_meters, position.speed_mps)
        .filter(|&stage| {
            last.is_none_or(|last| (maneuver_index, stage) > (last.maneuver_index, last.stage))
        })
    else {
        return (None, last);
    };
    let then_maneuver_index = ahead.next().filter(|&then| {
        let between_m =
            position.maneuver_distances[then] - position.maneuver_distances[maneuver_index];
        let between_s = position.maneuver_remaining_seconds[maneuver_index]
            - position.maneuver_remaining_seconds[then];
        // Without durations, at the speed now.
        let between_s = if between_s > 0.0 {
            between_s
        } else {
            between_m / position.speed_mps
        };
        between_s < options.gap_seconds
    });
    (
        Some(RouteVoicePrompt {
            stage,
            maneuver_index,
            distance_meters,
            then_maneuver_index,
        }),
        Some(RouteLastVoicePrompt {
            stage,
            maneuver_index,
            route_fraction: position.distance_along_m / position.total_distance_m,
        }),
    )
}

/// Whether a maneuver is worth speaking of ahead: not the start, nor a road
/// that only changes its name.
fn is_spoken(maneuver: &RouteManeuver) -> bool {
    match maneuver.kind {
        RouteManeuverKind::Start => false,
        RouteManeuverKind::Continue => maneuver.instruction_key == "route.ferry",
        _ => true,
    }
}
