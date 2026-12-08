// Type-checked by scripts/wasm.sh (`tsc --noEmit --strict`) against the
// generated module's declarations: the calls take and return the schema
// types, not `any`. Never run.
import init, { Engine } from "../pkg/wayfarer_wasm.js";
import type {
  CallOptions,
  MapMatchResult,
  NearestResult,
  OptimizeTripResult,
  PackageInfo,
  RouteIsochroneRequest,
  RouteIsochroneResult,
  RouteMatrixResult,
  RouteWorkflowRequest,
  RouteWorkflowResult,
  SnapResult,
  WayfarerError,
} from "../pkg/wayfarer_wasm.js";

export async function check(bytes: Uint8Array): Promise<number> {
  await init();
  const engine = Engine.fromBytes(bytes, { memoryProfile: "mobile" });
  const info: PackageInfo = engine.info();
  const opened: string = info.datasetHash;

  const request: RouteWorkflowRequest = {
    locations: [{ point: { lat: 43.7397, lng: 7.4275 } }, { point: { lat: 43.729, lng: 7.416 } }],
    profile: "wheeled",
    geometryFormat: "geojson",
  };
  const route: RouteWorkflowResult = engine.route(request);
  const metres: number = route.distanceM;
  const fromText: RouteWorkflowResult = engine.route(JSON.stringify(request));

  const options: CallOptions = { timeoutMs: 2000 };
  const isochroneRequest: RouteIsochroneRequest = {
    origin: { lat: 43.7397, lng: 7.4275 },
    profile: "on_foot",
    contours: [{ contour: 300, metric: "time_seconds" }],
  };
  const isochrone: RouteIsochroneResult = engine.isochrone(isochroneRequest, options);
  const matrix: RouteMatrixResult = engine.matrix({
    sources: [{ lat: 43.7397, lng: 7.4275 }],
    targets: [{ lat: 43.729, lng: 7.416 }],
    profile: "wheeled",
  });
  const nearest: NearestResult = engine.nearest({
    source: { lat: 43.7397, lng: 7.4275 },
    targets: [{ lat: 43.729, lng: 7.416 }],
    k: 1,
    profile: "on_foot",
  });
  const trip: OptimizeTripResult = engine.trip({
    stops: [
      { lat: 43.7397, lng: 7.4275 },
      { lat: 43.729, lng: 7.416 },
    ],
    profile: "wheeled",
  });
  const snap: SnapResult = engine.snap({ point: { lat: 43.735, lng: 7.421 }, profile: "wheeled" });
  const matched: MapMatchResult = engine.match({
    samples: [{ position: { lat: 43.7397, lng: 7.4275 } }],
    profile: "wheeled",
  });

  // @ts-expect-error: not a mobility profile
  engine.route({ ...request, profile: "hovercraft" });
  // @ts-expect-error: a route needs its locations
  engine.route({ profile: "wheeled" });

  try {
    engine.route({ ...request, locations: [] });
  } catch (error) {
    const failure = error as WayfarerError;
    const code: string = failure.code;
    void code;
  }
  engine.free();
  void [opened, metres, fromText, isochrone, matrix, nearest, trip, snap, matched];
  return metres;
}
