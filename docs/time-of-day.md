# Time-of-day speeds

Wayfarer's packages store one speed per road and profile. A **traffic speeds**
document changes those speeds per request: rules that select roads and give
them a speed, or a factor of the speed the profile would otherwise drive,
optionally only in weekly time bands. With a departure time, the same package
answers a weekday 08:00 question and a Sunday noon question differently, which
is what a peak-hour accessibility study needs. Nothing is recompiled.

The document applies to route, matrix, nearest, trip and isochrone requests
(area isochrones too), from Rust, from the C ABI (inline in the request JSON)
and from the `wayfarer` command line (`--speeds FILE --depart-at TIME`).

## A peak versus off-peak study

Say a health authority wants to know how many residents reach a hospital
within 15 minutes by car in the morning peak, compared with mid-morning.

1. Write the speeds. Here, arterials run at 45 % of their speed on weekday
   mornings and 60 % in the evening, and the ring road inside a polygon is
   capped at 20 km/h in the morning peak (`peak.csv`):

   ```csv
   id,road_class,factor,speed_kph,days,start,end
   am-arterials,primary;secondary,0.45,,Mo-Fr,07:00,09:30
   pm-arterials,primary;secondary,0.6,,Mo-Fr,15:30,18:30
   ```

   and, for the polygon, the JSON form (`peak.json`):

   ```json
   {
     "format": "wayfarer-traffic-speeds", "formatVersion": 1,
     "name": "Kraków weekday peaks",
     "rules": [
       { "id": "am-arterials", "roadClasses": ["primary", "secondary"], "factor": 0.45,
         "times": [{ "days": "Mo-Fr", "start": "07:00", "end": "09:30" }] },
       { "id": "pm-arterials", "roadClasses": ["primary", "secondary"], "factor": 0.6,
         "times": [{ "days": "Mo-Fr", "start": "15:30", "end": "18:30" }] },
       { "id": "old-town-ring", "speedKph": 20,
         "geometry": { "kind": "polygon", "points": [
           { "lat": 50.0665, "lng": 19.9290 }, { "lat": 50.0665, "lng": 19.9445 },
           { "lat": 50.0545, "lng": 19.9445 }, { "lat": 50.0545, "lng": 19.9290 }] },
         "times": [{ "days": "Mo-Fr", "start": "07:00", "end": "09:30" }] }
     ]
   }
   ```

2. Run the same question at two times. `--depart-at` without an offset is
   local time in the package's time zone (packages compiled with
   `--country` or `--time-zone` have one; others are UTC):

   ```sh
   wayfarer isochrone malopolskie.mrt --origins hospitals.geojson --each \
       --minutes 15 --speeds peak.json --depart-at 2026-12-08T08:00 \
       -o catchment-peak.geojson
   wayfarer isochrone malopolskie.mrt --origins hospitals.geojson --each \
       --minutes 15 --speeds peak.json --depart-at 2026-12-08T11:00 \
       -o catchment-offpeak.geojson
   ```

   Each run reports the binding and the rules that hold on stderr:

   ```text
   traffic speeds: 3 rules on 41210 edges (peak.json)
   traffic speeds: 2 of 3 rules hold at the departure for wheeled (am-arterials, old-town-ring)
   ```

3. Compare. In QGIS, intersect each catchment layer with a population grid,
   or difference the two layers to map what the peak takes away. For travel
   times between fixed places, `wayfarer matrix --sources homes.csv
   --targets hospitals.csv --speeds peak.json --depart-at … -o times.csv`
   writes one row per pair at each time.

The same document can go into every request of a study: bind it once
(`RoutingEngine::bind_traffic_speeds`) and pass the bound document, so a
thousand-row matrix or a batch of isochrones resolves the rules' roads once.

## The document

| Field | Meaning |
|---|---|
| `format`, `formatVersion` | Optional: `"wayfarer-traffic-speeds"` and `1` when present. |
| `name` | A label for reports. |
| `datasetHash` | The package that the rules' `edgeIds` name. On another package they are not applied (and are reported). Absent: edge ids apply on any package. |
| `rules` | The rules, in order (up to 200,000; up to 2,000,000 edge and way ids in all). |

A rule:

| Field | Meaning |
|---|---|
| `id` | A label for reports. |
| `roadClasses` | Edges of these road classes: `motorway`, `primary`, `secondary`, `tertiary`, `residential`, `track`, `path`, `other` (as the package classifies them: trunk roads are `motorway`, unclassified and service roads `residential`). |
| `highways` | Edges whose OSM `highway` value is one of these (`trunk`, `primary_link`, …): finer than the road classes. |
| `geometry` | `{"kind": "point" \| "line" \| "polygon", "points": [{"lat", "lng"}], "projectionDistanceM"}`: the edges an overlay with this geometry would cover (a polygon: the edges inside or crossing it; a line or point: the edges within `projectionDistanceM`, default 20 m). |
| `edgeIds` | These package edges (see `datasetHash`). |
| `osmWayIds` | Edges on these OSM ways. Way ids survive recompiles; edges the compiler joined from several ways name no way and can't be selected so. |
| `direction` | `forward` or `backward`: only edges running along (or against) their OSM way's drawing direction, for one-directional congestion. Default `both`. |
| `speedKph` | The speed on the selected edges, above 0 and at most 300 km/h. |
| `factor` | The speed as a factor of the profile's own speed on each edge, above 0 and at most 10 (0.5 halves it; above 1 speeds it up, never past 300 km/h). Exactly one of `speedKph` and `factor`. |
| `profiles` | The profiles the rule applies to. Default: the motor vehicles (`default`, `wheeled`, `tracked`, `emergency`, `truck`); walkers and cyclists keep their speeds. |
| `times` | Time bands `{"days", "start", "end"}`; absent or empty: always. |

The selectors of one rule must all match (primary roads *inside* the polygon),
and a rule needs at least one. Unknown keys are refused, so a misspelled
selector can't silently select every road.

**Time bands.** `days` are OSM weekdays: `Mo-Fr`, `Sa,Su`, `Mo,We-Fr`,
`Fr-Mo` (absent: every day). `start` and `end` are `HH:MM` local time
(`end` may be `24:00`). A band whose end is not after its start runs past
midnight, and its days are the days it *starts* on: `Fr 22:00-02:00` holds on
Saturday at 01:00, not on Friday at 01:00. Times are local in the package's
time zone, daylight saving time included.

**Precedence.** Of the rules that hold for an edge at the evaluation time,
the last one in the document sets its speed, so a specific rule after a
general one is its exception. Where the request already sets a speed on the
edge (an overlay with `speedKph`, `options.edgeSpeedOverrides`), the slower
of the two stands.

**Factors** scale the speed the request would drive on the edge without any
overlay: the profile's speed under the request's costing options, with
conditional speed limits at the evaluation time. Turn and junction costs that
depend on speed follow the new speed.

### CSV form

One rule per row, a header naming the columns in any order:
`id`, `road_class`, `highway`, `edge_id`, `osm_way_id`, `direction`,
`speed_kph`, `factor`, `profiles`, `days`, `start`, `end`. A cell may list
several values separated by `;` or `|`; a cell in double quotes may hold
commas. Blank lines and lines starting with `#` are skipped. Each row has at
most one time band (repeat the row for more). Geometry selectors need the
JSON form. A historical speed file by way and hour is one row per way and
band:

```csv
osm_way_id,direction,speed_kph,days,start,end
24683957,forward,18,Mo-Fr,07:00,08:00
24683957,forward,24,Mo-Fr,08:00,09:00
```

`wayfarer --speeds` reads a `.csv` file as CSV and a `.json` file as JSON
(any other name by its first character). From Rust: `TrafficSpeeds::from_csv`
and `TrafficSpeeds::from_json`; the JSON Schema is
`schema/traffic-speeds.json`.

## The departure time

A request is evaluated at **one time** (a route can have one per leg, below):
`departureAtMs` (UTC milliseconds), or `options.costing.conditionalRestrictionEvalAtMs` when that is set. Overlay
windows, conditional restrictions (`no @ (Mo-Fr 07:00-09:00)`) and traffic
speeds all follow it. A document with time bands and a request without a time
is refused (`invalid_request`): the engine never reads the clock, so a host
passes the current time for "now".

On the command line, `--depart-at` takes ISO 8601: `2026-12-08T08:00` (or
`2026-12-08 08:00:00`) is local time in the package's zone, and
`2026-12-08T07:00Z` or `2026-12-08T08:00+01:00` an instant. From Rust,
`RoutingEngine::utc_ms_from_local_ms` converts a local wall-clock time to
UTC; a local time that a daylight saving switch skips is read in standard
time, and one that happens twice is the earlier.

### Another local time

A package has one time zone. For a trip in the other zone of an extract that
spans two, the request sets its own: `options.utcOffsetS`, the offset east of
UTC in seconds (7200 for UTC+2, at most a day either way). Conditional
restrictions and time bands are then read at that offset instead of in the
package's zone, for the whole request, and daylight saving time is the
host's to include. It works on every request with `options`. On the command
line it is `--utc-offset +02:00`, and a `--depart-at` without an offset is
read in it too. It moves no instant: `departureAtMs` and overlay windows
stay UTC.

### A departure per leg

A route with stops can wait at them. `legDeparturesAtMs` has one entry per
leg, a UTC time or `null`, and each leg's overlay windows, conditional
restrictions and traffic speeds are evaluated when that leg leaves:

```json
{
  "locations": [
    { "point": { "lat": 50.0614, "lng": 19.9366 } },
    { "point": { "lat": 50.0470, "lng": 19.9450 } },
    { "point": { "lat": 50.0790, "lng": 19.9100 } }
  ],
  "profile": "wheeled",
  "departureAtMs": 1796713200000,
  "legDeparturesAtMs": [null, 1796724000000]
}
```

- A leg leaves at its time, or when the leg before it arrives if that is
  later. `null` leaves on arrival; for the first leg it is `departureAtMs`,
  and a time there takes `departureAtMs`'s place. `[null, null]` is a trip
  without stops whose legs each meet the conditions of their own departure.
- The result's `legTimes` has each leg's `departureAtMs` and `arrivalAtMs`.
  The route's `durationS` stays travel time alone; a wait is the gap between
  two entries.
- The list has one entry per leg, the first leg needs a time, and
  `conditionalRestrictionEvalAtMs` can't be set with it (`invalid_request`).
- Inside a leg the time stands still, as in a request without the list.
- A direct leg (`"legs": ["direct", …]`) counts with its own travel time.
  The leg after it is evaluated within seconds of the time reported: the
  direct leg is timed to the stop itself before the next leg has snapped.

On the command line, `--via-depart-at` gives the time the trip leaves each
`--via` (or each stop between the first and last of `--stops`), or
`arrival`:

```sh
wayfarer route malopolskie.mrt --from 50.0614,19.9366 --via 50.0470,19.9450 \
    --to 50.0790,19.9100 --depart-at 2026-12-08T08:00 --via-depart-at 2026-12-08T11:00
```

From Python it is `route_points(..., leg_departures=[None, "2026-12-08T11:00"])`.

From Python, every keyword form and the `wayfarer.geo` helpers take
`depart_at` (a naive `datetime` or ISO text is local time in the package's
zone) and `traffic_speeds` (a document, or a JSON or CSV file);
`wayfarer.geo.to_traffic_speeds` makes a document from a layer of speed
zones. See [the package README](../wayfarer-python/README.md#time-of-day-and-traffic-speeds).

## From Rust

```rust
use std::sync::Arc;
use wayfarer::{
    GeoPoint, MobilityProfile, RouteMatrixRequest, RoutingEngine, TrafficSpeeds,
};

let engine = RoutingEngine::open("malopolskie.mrt".as_ref())?;
let speeds = TrafficSpeeds::from_json(&std::fs::read_to_string("peak.json")?)?;
// Resolve every rule's roads once; report what did not resolve.
let bound = Arc::new(engine.bind_traffic_speeds(speeds)?);
for rule in bound.report().rules.iter().filter(|rule| !rule.is_complete()) {
    eprintln!("rule {}: {} edges, unresolved ways {:?}",
        rule.index, rule.edge_count, rule.unresolved_osm_way_ids);
}
let homes = vec![GeoPoint::new(50.0614, 19.9366), GeoPoint::new(50.0470, 19.9450)];
let hospitals = vec![GeoPoint::new(50.0790, 19.9100)];
let mut request = RouteMatrixRequest::new(homes, hospitals, MobilityProfile::Wheeled)
    .with_traffic_speeds(bound.clone());
// Tuesday 08:00 in the package's time zone (2026-12-08T08:00 on the clock).
request.departure_at_ms = Some(engine.utc_ms_from_local_ms(1_796_716_800_000));
let peak = engine.matrix(request);
```

`with_traffic_speeds` takes a `TrafficSpeeds` (bound per request) or a
`BoundTrafficSpeeds` / `Arc<BoundTrafficSpeeds>` (bound once); every request
type has it (`RouteRequest`, `RouteMatrixRequest`, `NearestRequest`,
`OptimizeTripRequest`, `RouteIsochroneRequest`, `RouteAreaIsochroneRequest`).
A document bound to one package is refused on another. In JSON (the C ABI,
`--request`) the field is `trafficSpeeds`, holding the document; reading the
request validates it.

## Exact with the CCH potentials

Traffic speeds become the request's speed overrides, which every search costs
exactly (the reference oracle checks it, in `wayfarer/src/traffic/tests.rs`).
A speed below the stored one only raises costs, so the stored metric's lower
bounds stay admissible. A speed above it (a factor above 1, or a fast
`speedKph`) is handled as a discount overlay is: the edge becomes a discount
gate of the potentials, and past 2,048 gate nodes per side the bounds are
scaled by the least cost ratio instead (a matrix of 100 searches or more
then customizes the request's own metric once). So a city-wide speed-up costs search
time, never correctness. The traffic speeds are not counted against a
request's 100,000 edge constraints, which bound what the request names
itself.

## Limits

- **One evaluation time per request, or per leg.** A leg keeps the speeds of
  its departure for its whole length; a 90-minute drive that starts at 09:00
  never meets the 09:30 change. Evaluating speeds, restrictions and overlay
  windows along the route (time-dependent routing, `FEAT-W1`) and arrive-by
  (`FEAT-W2`) are the follow-ups.
- **No live traffic feed.** Wayfarer reads the documents it is given; it
  fetches nothing. A host with a live or historical source converts it to a
  document (by OSM way, edge id or area) and passes it with each request.
- **Edge ids are per package.** Use `datasetHash`, OSM way ids or
  geometry for documents that outlive a recompile; stable edge references
  (section 5.4 of the roadmap) are not in the format yet.
- **No per-request report for inline documents.** A JSON request binds its
  document silently; selectors that resolve to nothing are skipped. Bind the
  document (`bind_traffic_speeds`, or the CLI's `--speeds`, which prints the
  report) to see them.
- **Road classes are the package's eight.** `highways` selects by OSM tag
  for finer cuts; names and refs are not selectors yet.
- Bundles (`wayfarer::regions`) take no traffic speeds, as they take no
  overlays.
