# Guidance: instruction keys and their parameters

Every maneuver carries text (`instruction`, `conciseInstruction`), English
unless the request's `options.language` names another language
([guidance-languages.md](guidance-languages.md)), and, for hosts that render
their own text, an `instructionKey` and string `instructionParameters`, the
same in every language. This table is the renderer contract: for each key,
the parameters a renderer may use. A parameter is present only when it has a
value. Other parameters in the map (`guidance_reason`, `significant_turn`,
`junction_*_count`, `connector_cost` and the like) are diagnostics, not part
of the contract.

## Keys

| Key | What happens | Renderer parameters |
|---|---|---|
| `route.start` | Depart | `road_name` |
| `route.continue` | Carry on where the road's name changes | `road_name`, `modifier` |
| `route.turn` | Turn | `modifier`, `road_name`, `toward`, `via` |
| `route.u_turn` | U-turn | `modifier` (`uturn`), `road_name` |
| `route.keep` | Keep to a side | `modifier`, `road_name`, `toward`, `via` |
| `route.fork` | Take a branch of a fork | `modifier`, `road_name`, `toward`, `via` |
| `route.merge` | Merge | `modifier`, `road_name`, `toward`, `via` |
| `route.ramp` | Take a ramp or an exit | `exit_number`, `road_name`, `toward`, `via` |
| `route.roundabout` | Enter a roundabout | `roundabout_exit_number`, `exit_road_name`, `toward`, `via` |
| `route.ferry` | Board a ferry (leaving it is a `route.continue` or a turn) | `road_name` (the ferry's name) |
| `route.hazard` | Hazard on the road ahead | `road_name` |
| `route.waypoint` | Arrive at a waypoint | `waypoint_index` |
| `route.destination` | Arrive | none |
| `route.ssvg_connector` | Follow an off-road connector | `dynamic_overlay_kind`, `connector_distance_m` |

## Parameters

| Parameter | Value |
|---|---|
| `road_name` | The name of the road entered |
| `modifier` | `straight`, `slight_left`, `left`, `sharp_left`, `slight_right`, `right`, `sharp_right` or `uturn`, from the turn angle: under 30° straight (slight towards its side for a keep, fork or merge), under 60° slight, under 120° plain, up to 135° sharp, beyond that `uturn` |
| `exit_number` | The exit's number: the link's `junction:ref`, or the `ref` of the motorway junction node it leaves from |
| `toward` | Where the signs point: `destination` and `destination:street`, `;`-separated, each once |
| `via` | The signed road number (`destination:ref`) |
| `roundabout_exit_number` | Which exit to take, counting the exits the profile may use |
| `exit_road_name` | The name (or ref) of the road the roundabout exit leads onto |
| `waypoint_index` | The waypoint's index among the request's locations |
| `road_type` | The class of the road entered (`motorway`, `primary`, `track`, ...) |
| `speed_limit_kph` | Its posted speed limit, rounded to km/h, when known |
| `toll`, `ferry`, `unpaved` | `true` when the road entered has tolls, is a ferry, or has an unpaved surface |

`sign_text`, `branch_text`, `destination`, `destination_ref`,
`destination_street` and `junction_ref` stay in the map for hosts that read
them. `sign_text` (and the "toward" in the English text) comes only from
destination signs, never from the road's own ref, and `branch_text` is a road
number, never an exit number.

## Concise text

`conciseInstruction` is what a maneuver leads onto, with the signs' guidance
and without the verb ("Zakopianka toward Kraków via A4" for "Turn right onto
Zakopianka toward Kraków via A4"), or the whole text when it leads onto
nothing named ("Arrive at destination").

## Navigation progress

`RouteNavigationInput::from_route` and `from_leg` fill
`shapeSegmentSpeedLimitsKph` (left out when no edge has a limit), and each
progress reports the active edge's `speedLimitKph`.
`durationToNextManeuverSeconds` is the route's expected time to the next
maneuver, beside `distanceToNextManeuverMeters`.

### Voice prompts

A progress has a `voicePrompt` when there is something to say with that
sample. Its distance from the maneuver follows the speed, so a driver on a
motorway and one in a town hear it the same time ahead:

| `stage` | Seconds ahead | At 50 km/h | At 120 km/h | On foot (5 km/h) | Say |
|---|---|---|---|---|---|
| `early` | 75 | 1,040 m | 2,500 m | 104 m | the distance, then the instruction |
| `near` | 20 | 280 m | 670 m | left out | the distance, then the instruction |
| `now` | 5 | 70 m | 170 m | 20 m | the instruction |

```json
"voicePrompt": { "stage": "near", "maneuverIndex": 4, "distanceMeters": 277.4, "thenManeuverIndex": 5 }
```

- `maneuverIndex` is the maneuver to speak of, in the input's `maneuvers`.
  `thenManeuverIndex` is the one after it, when it follows within 8 seconds:
  "Turn right, then turn left". The engine gives no text for the distance:
  its unit and rounding are the host's.
- The speed is the sample's `speedMetersPerSecond`; without one (or with a
  negative one, a receiver's "unknown") it is the route's expected speed at
  that place.
- Each prompt is given once, as long as each progress is passed back as
  `previous`: `lastVoicePrompt` carries it. It is given again when the
  position goes back more than 50 m behind the place where it was given.
- An `early` or `near` prompt is left out when the next stage would follow it
  within 8 seconds, as on foot above and when a short leg starts late.
- The start and a road that only changes its name (`route.continue`) have no
  prompts. There are none while the sample is off the route.
- `approaching_maneuver`, the status, starts at 80 m
  (`approachingManeuverDistanceMeters`), or at the `now` distance when the
  sample has a speed and that is farther: above 58 km/h.

The progress options' `voicePrompts` change all of it: `earlySeconds`,
`nearSeconds` and `nowSeconds` (0 leaves a stage out; with `nowSeconds` 0 the
status starts at its fixed distance), `gapSeconds` (the 8 seconds),
`minNowDistanceMeters` (20) and `maxEarlyDistanceMeters` (3,000). To speak
earlier on foot, for instance, pass
`{"voicePrompts": {"nowSeconds": 10, "minNowDistanceMeters": 15}}`.

## Lane markings on the approach

For a junction maneuver, join `instructionParameters.lane_approach_edge_id`
(a decimal string) to the directed `edgeId` in the same route leg. The zero-based `lane_approach_edge_index` identifies
the occurrence even when a route traverses the same edge twice. Use
that edge's `osmWayId`, when present, and `traversalDirection` to anchor
the arrows. A joined way can lack a single OSM ID. Older responses and
non-junction maneuvers can omit the anchor. Rust hosts can use
`leg.lane_approach(maneuver)` for the edge, selected tag, lanes and indexes.

The maneuver's `lanes` array follows the selected OSM tag from left to
right in the direction of travel. `turn_lanes_source` names the selected
tag and `turn_lanes` preserves its raw markings. The optional
`lane_marked_indexes` lists **all** one-based comma-separated indexes
with arrows matching this continue, turn or U-turn. Turns group slight, plain
and sharp arrows on the same side. For example, a continue
on `through|through;right|right` gives `1,2`. The entered road's
`laneCount` describes a different edge and must not size this array.

A missing group leaves the lane choice unknown. Reasons include missing
or unrecognized markings, a conflicting known count, a maneuver without
a matching arrow, and ambiguous forks or merges. The older `valid` and
`lane_guidance_lane_indexes` fields retain their broader heuristic.
Marking matches describe the immediate maneuver. Lane legality, lane
changes, and which lane connects to a later turn require separate evidence.
For successive turns display each approach independently. The legacy
`lane_connectivity_available` flag can be set by turn tags alone.
