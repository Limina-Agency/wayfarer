"""GeoPandas helpers: isochrones, matrices, nearest facilities, routes, map
matching, hazard scenarios, critical roads, travel-time rasters, traffic
speed zones and the road network itself, on GeoDataFrames (``pip install
wayfarer-routing[geo]``).

Every helper takes an :class:`wayfarer.Engine` and GeoDataFrames (or
GeoSeries) of points. The engine works in WGS 84 (EPSG:4326): an input with
another CRS is reprojected to EPSG:4326 first (``to_crs``), and an input
without a CRS is taken to be EPSG:4326 already. Outputs are in EPSG:4326.

Ids: each helper names the input rows by a column you give (``id_column``,
``origin_id``, ...) or, by default, by the frame's index, so results join
back to the inputs. Column names are camelCase like the engine's JSON
(``originId``, ``durationS``, ``distanceM``).

Batches of independent requests (one isochrone per point, one route per
pair) run on a thread pool: the engine releases the GIL, so ``workers``
threads search at once (default: the CPU count). Matrices are parallel
inside the engine. ``timeout`` applies to each request; ``cancel`` (a
:class:`wayfarer.CancelToken`) stops the whole batch, and so does Ctrl-C.

Time of day: ``isochrones``, ``matrix``, ``nearest`` and ``routes`` take
``depart_at`` (when the trips leave; see :meth:`wayfarer.Engine.departure_ms`)
and ``traffic_speeds`` (a document, a JSON or CSV file of one, or
:func:`to_traffic_speeds` of a layer of speed zones). The engine binds a
document to the package once for the whole batch.

Only shapely, pandas and geopandas are needed: no GDAL in this module
(``travel_time_raster`` needs NumPy, which pandas brings).
"""

from __future__ import annotations

import math
import os
import warnings
from collections.abc import Callable, Hashable, Iterable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from typing import TYPE_CHECKING, Any, TypeVar

try:
    import geopandas as gpd
    import pandas as pd
    from shapely.geometry import LineString, MultiLineString, shape
except ImportError as error:  # pragma: no cover - exercised without the extra
    raise ImportError(
        "wayfarer.geo needs geopandas, shapely and pandas: pip install 'wayfarer-routing[geo]'"
    ) from error

from . import (
    MAX_MATRIX_CELLS,
    MAX_NEAREST_TARGETS,
    MAX_OVERLAY_POINTS,
    MAX_OVERLAYS,
    NETWORK_LAYERS,
    CancelToken,
    DepartAt,
    Engine,
    InvalidRequestError,
    TrafficSpeedsLike,
    WayfarerError,
    _traffic_document,
    _utc_offset_s,
)

if TYPE_CHECKING:
    from geopandas import GeoDataFrame, GeoSeries
    from pandas import DataFrame

__all__ = [
    "critical_roads",
    "isochrones",
    "match",
    "matrix",
    "nearest",
    "network",
    "routes",
    "scenario_isochrones",
    "scenario_matrix",
    "scenario_nearest",
    "to_overlays",
    "to_traffic_speeds",
    "to_wgs84",
    "travel_time_raster",
]

MAX_ISOCHRONE_CONTOURS = 16

WGS84 = "EPSG:4326"

T = TypeVar("T")
R = TypeVar("R")

Frame = Any  # a GeoDataFrame or GeoSeries


# ---------------------------------------------------------------------------
# Inputs


def to_wgs84(frame: Frame) -> Frame:
    """``frame`` in EPSG:4326: reprojected if it has another CRS, as it is if
    it has none (then it must already hold longitude and latitude)."""
    if not isinstance(frame, (gpd.GeoDataFrame, gpd.GeoSeries)):
        raise TypeError(f"expected a GeoDataFrame or GeoSeries, not {type(frame).__name__}")
    crs = frame.crs
    if crs is None:
        return frame
    if crs.to_epsg() == 4326:
        return frame
    return frame.to_crs(WGS84)


def _geometries(frame: Frame) -> GeoSeries:
    return frame.geometry if isinstance(frame, gpd.GeoDataFrame) else frame


def _attributes(frame: Frame) -> DataFrame:
    """The non-geometry columns of ``frame`` (none for a GeoSeries)."""
    if isinstance(frame, gpd.GeoDataFrame):
        return pd.DataFrame(frame.drop(columns=frame.geometry.name))
    return pd.DataFrame(index=frame.index)


def _ids(frame: Frame, column: str | None) -> list[Hashable]:
    """The ids of ``frame``'s rows: ``column``'s values, or the index."""
    if column is None:
        return list(frame.index)
    if not isinstance(frame, gpd.GeoDataFrame) or column not in frame.columns:
        raise KeyError(f"no column {column!r}")
    return list(frame[column])


def _point(geometry: Any) -> dict[str, float]:
    if geometry is None or geometry.is_empty:
        raise InvalidRequestError("empty geometry", "invalid_argument")
    if geometry.geom_type != "Point":
        raise InvalidRequestError(
            f"expected Point geometries, not {geometry.geom_type}", "invalid_argument"
        )
    return {"lat": float(geometry.y), "lng": float(geometry.x)}


def _points(frame: Frame) -> list[dict[str, float]]:
    return [_point(geometry) for geometry in _geometries(frame)]


def _without_none(values: Mapping[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in values.items() if value is not None}


def _map(
    function: Callable[[T], R],
    items: Sequence[T],
    workers: int | None,
) -> list[R]:
    """``function`` over ``items`` on up to ``workers`` threads, in order."""
    if workers is None:
        workers = min(32, os.cpu_count() or 1)
    if workers <= 1 or len(items) <= 1:
        return [function(item) for item in items]
    pool = ThreadPoolExecutor(max_workers=min(workers, len(items)))
    try:
        return list(pool.map(function, items))
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def _batch_token(cancel: CancelToken | None) -> tuple[CancelToken, bool]:
    """The token a batch's requests share: the caller's, or one of its own
    (which an interrupted batch cancels)."""
    if cancel is not None:
        return cancel, False
    return CancelToken(), True


class _Batch:
    """Cancels a batch's own token if the batch is interrupted (Ctrl-C or an
    error), so the requests still running on other threads stop."""

    def __init__(self, cancel: CancelToken | None) -> None:
        self.token, self.owned = _batch_token(cancel)

    def __enter__(self) -> CancelToken:
        return self.token

    def __exit__(self, kind: object, *rest: object) -> None:
        if kind is not None and self.owned:
            self.token.cancel()


def _failure(error: WayfarerError, errors: str) -> str:
    if errors == "raise":
        raise error
    return error.code


def _check_errors(errors: str) -> None:
    if errors not in ("raise", "ignore"):
        raise ValueError(f'errors must be "raise" or "ignore", not {errors!r}')


def _timing(
    engine: Engine,
    depart_at: DepartAt | None,
    traffic_speeds: TrafficSpeedsLike | None,
    options: Mapping[str, Any] | None,
) -> dict[str, Any]:
    """A request's ``departureAtMs`` and ``trafficSpeeds``, where given. A
    file of traffic speeds is read once for the whole batch, and the engine
    binds the document to the package once."""
    fields: dict[str, Any] = {}
    if depart_at is not None:
        fields["departureAtMs"] = engine.departure_ms(depart_at, _utc_offset_s(options))
    if traffic_speeds is not None:
        fields["trafficSpeeds"] = _traffic_document(traffic_speeds)
    return fields


def _nan(value: float | None) -> float:
    return math.nan if value is None else float(value)


# ---------------------------------------------------------------------------
# Isochrones


def isochrones(
    engine: Engine,
    points: Frame,
    minutes: Iterable[float] | None = (5, 10, 15),
    profile: str = "on_foot",
    *,
    distances_m: Iterable[float] | None = None,
    direction: str = "forward",
    polygons: Mapping[str, Any] | None = None,
    overlays: Sequence[Mapping[str, Any]] | None = None,
    options: Mapping[str, Any] | None = None,
    depart_at: DepartAt | None = None,
    traffic_speeds: TrafficSpeedsLike | None = None,
    workers: int | None = None,
    errors: str = "raise",
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """Isochrone polygons around each row of ``points``.

    Returns a GeoDataFrame with one row per input row and contour, smallest
    contour first: the input's columns (its id column among them), then
    ``minutes`` (time contours) and/or ``distanceM`` (distance contours,
    from ``distances_m``), and the contour's (Multi)Polygon, in EPSG:4326.

    Point rows get a point isochrone; Polygon rows an area isochrone (the
    area is the origin: "everything within 15 minutes of this park").
    ``points`` in another CRS is reprojected to EPSG:4326 first.

    ``direction="reverse"`` measures travel to the origin ("from where can
    people get here in 15 minutes"). ``polygons`` sets the polygon options
    (``resolutionM``, ``spreadM``, ``denoise``). ``errors="ignore"`` keeps a
    row whose request failed with an empty geometry and the error code in
    an ``error`` column instead of raising.
    """
    _check_errors(errors)
    points = to_wgs84(points)
    contours: list[dict[str, Any]] = [
        {"contour": float(m) * 60.0, "metric": "time_seconds"} for m in (minutes or [])
    ] + [{"contour": float(d), "metric": "distance_m"} for d in (distances_m or [])]
    if not contours:
        raise InvalidRequestError("give minutes or distances_m", "invalid_argument")
    if len(contours) > MAX_ISOCHRONE_CONTOURS:
        raise InvalidRequestError(f"at most {MAX_ISOCHRONE_CONTOURS} contours", "request_too_large")
    contours.sort(key=lambda c: (c["metric"] != "time_seconds", c["contour"]))
    common = _without_none(
        {
            "profile": profile,
            "contours": contours,
            "direction": direction,
            "polygons": dict(polygons or {}),
            "overlays": list(overlays) if overlays is not None else None,
            "options": dict(options) if options is not None else None,
            **_timing(engine, depart_at, traffic_speeds, options),
        }
    )

    with _Batch(cancel) as token:

        def one(geometry: Any) -> list[Any] | str:
            request = dict(common)
            try:
                if geometry is not None and geometry.geom_type == "Polygon":
                    request["area"] = [
                        {"lat": y, "lng": x} for x, y in geometry.exterior.coords[:-1]
                    ]
                    result: Mapping[str, Any] = engine.area_isochrone(
                        request, timeout=timeout, cancel=token
                    )
                else:
                    request["origin"] = _point(geometry)
                    result = engine.isochrone(request, timeout=timeout, cancel=token)
            except WayfarerError as error:
                return _failure(error, errors)
            return [bucket.get("polygon") for bucket in result["buckets"]]

        outcomes = _map(one, list(_geometries(points)), workers)

    attributes = _attributes(points)
    has_time = any(c["metric"] == "time_seconds" for c in contours)
    has_distance = any(c["metric"] == "distance_m" for c in contours)
    rows: list[dict[Any, Any]] = []
    geometries: list[Any] = []
    failed = False
    for (_, record), outcome in zip(attributes.iterrows(), outcomes):
        for index, contour in enumerate(contours):
            row = record.to_dict()
            if has_time:
                row["minutes"] = (
                    contour["contour"] / 60.0 if contour["metric"] == "time_seconds" else math.nan
                )
            if has_distance:
                row["distanceM"] = (
                    contour["contour"] if contour["metric"] == "distance_m" else math.nan
                )
            if isinstance(outcome, str):
                failed = True
                row["error"] = outcome
                geometries.append(None)
            else:
                row["error"] = None
                polygon = outcome[index] if index < len(outcome) else None
                geometries.append(shape(polygon) if polygon else None)
            rows.append(row)
    frame = pd.DataFrame(rows, columns=_columns(attributes, rows))
    if not failed:
        frame = frame.drop(columns="error")
    return gpd.GeoDataFrame(frame, geometry=geometries, crs=WGS84)


def _columns(attributes: DataFrame, rows: list[dict[Any, Any]]) -> list[Any]:
    columns = list(attributes.columns)
    for row in rows[:1]:
        columns += [column for column in row if column not in columns]
    if not rows:
        columns += ["error"]
    return columns


# ---------------------------------------------------------------------------
# Matrices


def matrix(
    engine: Engine,
    origins: Frame,
    destinations: Frame | None = None,
    profile: str = "wheeled",
    *,
    origin_id: str | None = None,
    destination_id: str | None = None,
    overlays: Sequence[Mapping[str, Any]] | None = None,
    options: Mapping[str, Any] | None = None,
    depart_at: DepartAt | None = None,
    traffic_speeds: TrafficSpeedsLike | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> DataFrame:
    """The travel time and distance from every origin to every destination
    (``destinations`` defaults to ``origins``), as a long-format DataFrame
    with columns ``originId``, ``destinationId``, ``durationS`` and
    ``distanceM``: one row per pair, origins in input order, destinations in
    input order within each. An unreachable pair has NaN duration and
    distance.

    The ids are the ``origin_id`` / ``destination_id`` columns' values, or
    the frames' index. Point geometries only; inputs in another CRS are
    reprojected to EPSG:4326. Matrices beyond the engine's ``MAX_MATRIX_CELLS`` are
    split into several requests (``timeout`` applies to each).
    """
    origins = to_wgs84(origins)
    destinations = origins if destinations is None else to_wgs84(destinations)
    sources = _points(origins)
    targets = _points(destinations)
    source_ids = _ids(origins, origin_id)
    target_ids = _ids(destinations, destination_id)
    duration = [math.nan] * (len(sources) * len(targets))
    distance = [math.nan] * (len(sources) * len(targets))
    extra = _without_none(
        {
            "overlays": list(overlays) if overlays is not None else None,
            "options": dict(options) if options is not None else None,
            **_timing(engine, depart_at, traffic_speeds, options),
        }
    )
    target_step = min(max(len(targets), 1), MAX_MATRIX_CELLS)
    source_step = max(1, MAX_MATRIX_CELLS // target_step)
    with _Batch(cancel) as token:
        for s0 in range(0, len(sources), source_step):
            for t0 in range(0, len(targets), target_step):
                request = {
                    "sources": sources[s0 : s0 + source_step],
                    "targets": targets[t0 : t0 + target_step],
                    "profile": profile,
                    "includeEdgeIds": False,
                    **extra,
                }
                result = engine.matrix(request, timeout=timeout, cancel=token)
                for cell in result["cells"]:
                    at = (s0 + cell["sourceIndex"]) * len(targets) + t0 + cell["targetIndex"]
                    duration[at] = _nan(cell.get("durationS"))
                    distance[at] = _nan(cell.get("distanceM"))
    return pd.DataFrame(
        {
            "originId": [i for i in source_ids for _ in target_ids],
            "destinationId": target_ids * len(source_ids),
            "durationS": duration,
            "distanceM": distance,
        }
    )


# ---------------------------------------------------------------------------
# Nearest facilities


def nearest(
    engine: Engine,
    sources: Frame,
    facilities: Frame,
    k: int = 1,
    profile: str = "wheeled",
    *,
    source_id: str | None = None,
    facility_id: str | None = None,
    direction: str = "from_source",
    overlays: Sequence[Mapping[str, Any]] | None = None,
    options: Mapping[str, Any] | None = None,
    depart_at: DepartAt | None = None,
    traffic_speeds: TrafficSpeedsLike | None = None,
    workers: int | None = None,
    errors: str = "raise",
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> DataFrame:
    """The ``k`` facilities cheapest to reach from each source, by the
    profile's cost (close to travel time), as a DataFrame with columns
    ``sourceId``, ``facilityId``, ``rank`` (1 for the nearest),
    ``durationS``, ``distanceM`` and ``cost``. ``direction="to_source"``
    ranks by travel from the facility to the source instead (ambulance
    stations to incidents).

    A source with fewer than ``k`` reachable facilities has fewer rows.
    More than 10,000 facilities run as several requests per source, merged
    by cost. ``errors="ignore"`` skips a source whose request failed (off
    the road network, say) instead of raising. Inputs in another CRS are
    reprojected to EPSG:4326.
    """
    _check_errors(errors)
    if k < 1:
        raise InvalidRequestError("k must be at least 1", "invalid_argument")
    sources = to_wgs84(sources)
    facilities = to_wgs84(facilities)
    origin_points = _points(sources)
    targets = _points(facilities)
    source_ids = _ids(sources, source_id)
    target_ids = _ids(facilities, facility_id)
    extra = _without_none(
        {
            "overlays": list(overlays) if overlays is not None else None,
            "options": dict(options) if options is not None else None,
            **_timing(engine, depart_at, traffic_speeds, options),
        }
    )

    with _Batch(cancel) as token:

        def one(source: dict[str, float]) -> list[dict[str, Any]]:
            hits: list[dict[str, Any]] = []
            try:
                for t0 in range(0, len(targets), MAX_NEAREST_TARGETS):
                    chunk = targets[t0 : t0 + MAX_NEAREST_TARGETS]
                    request = {
                        "source": source,
                        "targets": chunk,
                        "k": min(k, len(chunk)),
                        "profile": profile,
                        "direction": direction,
                        "includeEdgeIds": False,
                        **extra,
                    }
                    result = engine.nearest(request, timeout=timeout, cancel=token)
                    for hit in result["hits"]:
                        hits.append({**hit, "targetIndex": t0 + hit["targetIndex"]})
            except WayfarerError as error:
                _failure(error, errors)
                return []
            hits.sort(key=lambda hit: (hit["cost"], hit["targetIndex"]))
            return hits[:k]

        outcomes = _map(one, origin_points, workers) if targets else []

    rows = [
        {
            "sourceId": source_ids[index],
            "facilityId": target_ids[hit["targetIndex"]],
            "rank": rank,
            "durationS": _nan(hit.get("durationS")),
            "distanceM": _nan(hit.get("distanceM")),
            "cost": _nan(hit.get("cost")),
        }
        for index, hits in enumerate(outcomes)
        for rank, hit in enumerate(hits, start=1)
    ]
    return pd.DataFrame(
        rows,
        columns=["sourceId", "facilityId", "rank", "durationS", "distanceM", "cost"],
    )


# ---------------------------------------------------------------------------
# Routes


def routes(
    engine: Engine,
    origins: Frame,
    destinations: Frame,
    profile: str = "wheeled",
    *,
    origin_id: str | None = None,
    destination_id: str | None = None,
    overlays: Sequence[Mapping[str, Any]] | None = None,
    options: Mapping[str, Any] | None = None,
    depart_at: DepartAt | None = None,
    traffic_speeds: TrafficSpeedsLike | None = None,
    workers: int | None = None,
    errors: str = "raise",
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """The route from each origin to the destination in the same row
    position (pairs, not a matrix; the frames must have the same length), as
    a GeoDataFrame of LineStrings with columns ``originId``,
    ``destinationId``, ``distanceM``, ``durationS`` and ``cost``, in
    EPSG:4326.

    ``errors="ignore"`` keeps a pair without a route as a row with an empty
    geometry and the error code in an ``error`` column. Inputs in another
    CRS are reprojected to EPSG:4326.
    """
    _check_errors(errors)
    origins = to_wgs84(origins)
    destinations = to_wgs84(destinations)
    if len(origins) != len(destinations):
        raise InvalidRequestError(
            f"origins ({len(origins)}) and destinations ({len(destinations)}) differ in length",
            "invalid_argument",
        )
    pairs = list(zip(_points(origins), _points(destinations)))
    extra = _without_none(
        {
            "overlays": list(overlays) if overlays is not None else None,
            "options": dict(options) if options is not None else None,
            **_timing(engine, depart_at, traffic_speeds, options),
        }
    )

    with _Batch(cancel) as token:

        def one(pair: tuple[dict[str, float], dict[str, float]]) -> Mapping[str, Any] | str:
            request = {
                "locations": [{"point": pair[0]}, {"point": pair[1]}],
                "profile": profile,
                "geometryFormat": "geojson",
                "include": [],
                **extra,
            }
            try:
                return engine.route(request, timeout=timeout, cancel=token)
            except WayfarerError as error:
                return _failure(error, errors)

        outcomes = _map(one, pairs, workers)

    rows: list[dict[str, Any]] = []
    geometries: list[Any] = []
    failed = False
    for origin, destination, outcome in zip(
        _ids(origins, origin_id), _ids(destinations, destination_id), outcomes
    ):
        if isinstance(outcome, str):
            failed = True
            rows.append(
                {
                    "originId": origin,
                    "destinationId": destination,
                    "distanceM": math.nan,
                    "durationS": math.nan,
                    "cost": math.nan,
                    "error": outcome,
                }
            )
            geometries.append(None)
            continue
        rows.append(
            {
                "originId": origin,
                "destinationId": destination,
                "distanceM": _nan(outcome.get("distanceM")),
                "durationS": _nan(outcome.get("durationS")),
                "cost": _nan(outcome.get("cost")),
                "error": None,
            }
        )
        geometries.append(_route_line(outcome))
    frame = pd.DataFrame(
        rows,
        columns=["originId", "destinationId", "distanceM", "durationS", "cost", "error"],
    )
    if not failed:
        frame = frame.drop(columns="error")
    return gpd.GeoDataFrame(frame, geometry=geometries, crs=WGS84)


def _route_line(result: Mapping[str, Any]) -> Any:
    """A route's line; a route that doesn't move (origin and destination on
    one spot) is a line of two equal points, so the column stays
    LineStrings."""
    geojson = result.get("geojson")
    if geojson:
        coords = [tuple(c) for c in geojson.get("coordinates", [])]
    else:
        coords = [(p["lng"], p["lat"]) for p in result.get("geometry") or []]
    return _line(coords)


def _line(coords: list[tuple[float, ...]]) -> Any:
    if not coords:
        return None
    if len(coords) == 1:
        coords = coords * 2
    return LineString(coords)


# ---------------------------------------------------------------------------
# Map matching


def match(
    engine: Engine,
    track: Frame,
    profile: str = "wheeled",
    *,
    track_id: str | None = None,
    time_column: str | None = None,
    accuracy_column: str | None = None,
    options: Mapping[str, Any] | None = None,
    workers: int | None = None,
    errors: str = "raise",
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """Matches GPS tracks onto the roads.

    ``track`` is either a GeoDataFrame of Points, the samples in order (one
    track, or one per value of the ``track_id`` column), or a GeoDataFrame
    of LineStrings, one track per row with its vertices as the samples.
    ``time_column`` holds each sample's time (datetimes, or Unix
    milliseconds) and ``accuracy_column`` its accuracy radius in metres;
    both help the matcher and apply to Point tracks.

    Returns a GeoDataFrame with one row per matched stretch (a track breaks
    where samples could not be joined): the track's id (``trackId``, the
    ``track_id`` value or the LineString row's index), ``subPathIndex``,
    ``firstSampleIndex``, ``lastSampleIndex``, ``matchedSampleCount``,
    ``distanceM`` and the matched LineString, in EPSG:4326. Inputs in
    another CRS are reprojected to EPSG:4326. ``errors="ignore"`` skips a
    track that matches nothing instead of raising.
    """
    _check_errors(errors)
    track = to_wgs84(track)
    geometries = _geometries(track)
    tracks: list[tuple[Hashable, list[dict[str, Any]]]] = []
    if len(geometries) and all(g is not None and g.geom_type == "LineString" for g in geometries):
        for key, line in zip(track.index, geometries):
            samples = [{"position": {"lat": y, "lng": x}} for x, y, *_ in line.coords]
            tracks.append((key, samples))
    else:
        frame = track if isinstance(track, gpd.GeoDataFrame) else gpd.GeoDataFrame(geometry=track)
        groups: Iterable[tuple[Hashable, Any]] = (
            frame.groupby(track_id, sort=False) if track_id is not None else [(None, frame)]
        )
        for key, group in groups:
            samples = []
            times = _times_ms(group[time_column]) if time_column else None
            for row_index, geometry in enumerate(group.geometry):
                sample: dict[str, Any] = {"position": _point(geometry)}
                if times is not None and times[row_index] is not None:
                    sample["sampledAtMs"] = times[row_index]
                if accuracy_column is not None:
                    accuracy = group[accuracy_column].iloc[row_index]
                    if accuracy is not None and not pd.isna(accuracy):
                        sample["accuracyMeters"] = float(accuracy)
                samples.append(sample)
            tracks.append((key, samples))

    with _Batch(cancel) as token:

        def one(samples: list[dict[str, Any]]) -> Mapping[str, Any] | None:
            request: dict[str, Any] = {"samples": samples, "profile": profile}
            if options is not None:
                request["options"] = dict(options)
            try:
                return engine.match(request, timeout=timeout, cancel=token)
            except WayfarerError as error:
                _failure(error, errors)
                return None

        outcomes = _map(one, [samples for _, samples in tracks], workers)

    rows: list[dict[str, Any]] = []
    lines: list[Any] = []
    for (key, _), result in zip(tracks, outcomes):
        if result is None:
            continue
        for index, sub_path in enumerate(result.get("subPaths", [])):
            points = sub_path.get("geometry") or []
            rows.append(
                {
                    "trackId": key,
                    "subPathIndex": index,
                    "firstSampleIndex": sub_path.get("firstSampleIndex"),
                    "lastSampleIndex": sub_path.get("lastSampleIndex"),
                    "matchedSampleCount": sub_path.get("matchedSampleCount"),
                    "distanceM": _nan(sub_path.get("distanceMeters")),
                }
            )
            lines.append(_line([(p["lng"], p["lat"]) for p in points]))
    frame = pd.DataFrame(
        rows,
        columns=[
            "trackId",
            "subPathIndex",
            "firstSampleIndex",
            "lastSampleIndex",
            "matchedSampleCount",
            "distanceM",
        ],
    )
    return gpd.GeoDataFrame(frame, geometry=lines, crs=WGS84)


def _times_ms(column: Any) -> list[int | None]:
    """A column of datetimes or numbers as Unix milliseconds."""
    if pd.api.types.is_datetime64_any_dtype(column):
        times = pd.to_datetime(column, utc=True)
        epoch = pd.Timestamp(0, tz="UTC")
        return [
            None if pd.isna(t) else int((t - epoch) // pd.Timedelta(milliseconds=1)) for t in times
        ]
    return [None if pd.isna(t) else int(t) for t in column]


# ---------------------------------------------------------------------------
# Hazard scenarios

#: The projection distance of a line or point overlay (and a candidate) when
#: none is given, as the CLI's closure layers and the QGIS plugin use: enough
#: to cover the road a line is drawn along. A polygon covers the roads inside
#: it whatever the distance.
DEFAULT_PROJECTION_M = 20

OVERLAY_POLICIES = ("no_go", "slow_go", "warning", "discount", "open")

#: How a hazard is given: a GeoDataFrame or GeoSeries of polygons, lines or
#: points (see :func:`to_overlays`), or overlay dicts.
Hazard = Any


def _parts(geometry: Any) -> list[tuple[str, list[tuple[float, float]], int]]:
    """``geometry``'s parts as ``(geometryKind, (lng, lat) coordinates,
    dropped holes)``: one per point, line or polygon (each part of a Multi*
    or collection); a polygon is its exterior ring, unclosed."""
    if geometry is None or geometry.is_empty:
        return []
    kind = geometry.geom_type
    if kind == "Point":
        return [("point", [(geometry.x, geometry.y)], 0)]
    if kind in ("LineString", "LinearRing"):
        return [("line", [(x, y) for x, y, *_ in geometry.coords], 0)]
    if kind == "Polygon":
        ring = [(x, y) for x, y, *_ in geometry.exterior.coords]
        if len(ring) > 1 and ring[0] == ring[-1]:
            ring = ring[:-1]
        return [("polygon", ring, len(geometry.interiors))]
    if hasattr(geometry, "geoms"):
        return [part for member in geometry.geoms for part in _parts(member)]
    raise InvalidRequestError(f"unsupported geometry {kind}", "invalid_argument")


def _geo_points(coords: Iterable[tuple[float, float]]) -> list[dict[str, float]]:
    return [{"lat": float(y), "lng": float(x)} for x, y in coords]


def _row_value(record: Mapping[Any, Any], names: Sequence[str]) -> Any:
    """The first of ``names`` that ``record`` has a value for."""
    for name in names:
        if name in record:
            value = record[name]
            if value is None or (isinstance(value, str) and not value.strip()):
                continue
            if not isinstance(value, (str, list, tuple)) and pd.isna(value):
                continue
            return value
    return None


def to_overlays(
    frame: Frame,
    policy: str = "no_go",
    *,
    projection_m: int | None = None,
    cost_multiplier: float | None = None,
    speed_kph: float | None = None,
    profiles: Sequence[str] | None = None,
) -> list[dict[str, Any]]:
    """A layer of polygons, lines or points (a flood extent, a fire
    perimeter, closed bridges) as the engine's overlays, the way the CLI's
    ``--closures`` and the QGIS plugin read one.

    Each point, line and polygon (each part of a Multi* geometry) becomes
    one overlay. A polygon covers the roads inside its exterior ring (holes
    are dropped, with a warning: the roads in them are covered too); a line
    or point covers the roads within ``projection_m`` metres (default 20).
    A row's ``policy``, ``costMultiplier``, ``speedKph``,
    ``projectionDistanceM`` and ``profiles`` columns (or their snake_case
    names) override the keywords for that row. ``frame`` in another CRS is
    reprojected to EPSG:4326 first.
    """
    frame = to_wgs84(frame)
    attributes = _attributes(frame)
    overlays: list[dict[str, Any]] = []
    holes = 0
    points = 0
    for (_, record), geometry in zip(attributes.iterrows(), _geometries(frame)):
        row = record.to_dict()
        row_policy = str(_row_value(row, ["policy"]) or policy).strip().lower()
        if row_policy not in OVERLAY_POLICIES:
            raise InvalidRequestError(
                f"policy {row_policy!r} is not one of {', '.join(OVERLAY_POLICIES)}",
                "invalid_argument",
            )
        distance = _row_value(row, ["projectionDistanceM", "projection_distance_m"])
        if distance is None:
            distance = projection_m if projection_m is not None else DEFAULT_PROJECTION_M
        multiplier = _row_value(row, ["costMultiplier", "cost_multiplier"])
        if multiplier is None:
            multiplier = cost_multiplier
        speed = _row_value(row, ["speedKph", "speed_kph"])
        if speed is None:
            speed = speed_kph
        row_profiles = _row_value(row, ["profiles"])
        if row_profiles is None:
            row_profiles = profiles
        if isinstance(row_profiles, str):
            row_profiles = [name.strip() for name in row_profiles.split(",") if name.strip()]
        for kind, coords, dropped in _parts(geometry):
            holes += dropped
            overlay: dict[str, Any] = {
                "geometryKind": kind,
                "points": _geo_points(coords),
                "policy": row_policy,
                "projectionDistanceM": int(round(float(distance))),
            }
            if multiplier is not None:
                overlay["costMultiplier"] = float(multiplier)
            if speed is not None:
                overlay["speedKph"] = float(speed)
            if row_profiles:
                overlay["profiles"] = list(row_profiles)
            points += len(coords)
            overlays.append(overlay)
    if holes:
        warnings.warn(
            f"{holes} polygon hole(s) dropped: an overlay polygon covers the roads inside "
            "its exterior ring, holes included",
            stacklevel=2,
        )
    if len(overlays) > MAX_OVERLAYS:
        raise InvalidRequestError(
            f"the layer makes {len(overlays)} overlays, more than a request takes "
            f"({MAX_OVERLAYS}): dissolve it into fewer features first (frame.dissolve())",
            "request_too_large",
        )
    if points > MAX_OVERLAY_POINTS:
        raise InvalidRequestError(
            f"the layer has {points} points, more than a request takes "
            f"({MAX_OVERLAY_POINTS}): simplify it first (frame.simplify(...))",
            "request_too_large",
        )
    return overlays


def _hazard(hazard: Hazard, policy: str, projection_m: int | None) -> list[dict[str, Any]]:
    """A hazard as overlays: a layer through :func:`to_overlays`, overlay
    dicts as they are."""
    if hazard is None:
        return []
    if isinstance(hazard, (gpd.GeoDataFrame, gpd.GeoSeries)):
        return to_overlays(hazard, policy, projection_m=projection_m)
    return [dict(overlay) for overlay in hazard]


def _merge_summaries(summaries: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    """Several chunks' scenario summaries as one: counts and totals add up,
    maxima take the largest, means are the totals over ``comparedCount``."""
    merged: dict[str, Any] = {}
    for summary in summaries:
        for key, value in summary.items():
            if key.startswith("mean"):
                continue
            if key.startswith("max"):
                if value is not None:
                    current = merged.get(key)
                    merged[key] = value if current is None else max(current, value)
                else:
                    merged.setdefault(key, None)
            else:
                merged[key] = merged.get(key, 0) + value
    for summary in summaries[:1]:
        for key in summary:
            if key.startswith("mean"):
                total = merged.get("total" + key[len("mean") :])
                compared = merged.get("comparedCount") or 0
                merged[key] = total / compared if compared and total is not None else None
    return merged


def _check_reached(edge_count: int) -> None:
    if edge_count == 0:
        warnings.warn(
            "the hazard reaches no road of the network (overlayEdgeCount is 0): "
            "check its extent and CRS",
            stacklevel=3,
        )


SCENARIO_PLACE_COLUMNS = [
    "status",
    "beforeFacilityId",
    "afterFacilityId",
    "beforeDurationS",
    "afterDurationS",
    "extraS",
    "beforeDistanceM",
    "afterDistanceM",
    "facilityChanged",
]


def scenario_nearest(
    engine: Engine,
    places: Frame,
    facilities: Frame,
    hazard: Hazard,
    profile: str = "wheeled",
    *,
    facility_id: str | None = None,
    direction: str = "from_source",
    policy: str = "no_go",
    projection_m: int | None = None,
    overlay_sets: Sequence[Mapping[str, Any]] | None = None,
    standing: Hazard = None,
    min_change_s: float | None = None,
    options: Mapping[str, Any] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """What ``hazard`` does to each place's nearest facility: who loses
    their nearest hospital, and how much longer the drive takes.

    ``hazard`` is a layer of polygons, lines or points (a flood extent; see
    :func:`to_overlays` for its ``policy`` and other columns, and
    ``policy`` / ``projection_m`` for the defaults) or a list of overlay
    dicts; ``overlay_sets`` are overlay set documents whose items join it.
    ``standing`` (the same forms) holds in both runs: the roads already
    closed.

    Returns ``places`` (its columns and Points, in EPSG:4326) with, per
    place: ``status`` (``unchanged``, ``slower``, ``faster``, ``cut_off``,
    ``reconnected`` or ``unreachable``), ``beforeFacilityId`` and
    ``afterFacilityId`` (the ``facility_id`` column's values or the
    facilities' index; None where none is reachable), ``beforeDurationS``,
    ``afterDurationS``, ``extraS`` (after minus before, NaN unless both are
    reachable), ``beforeDistanceM``, ``afterDistanceM`` and
    ``facilityChanged``. Nearest means cheapest by the profile's route cost.
    ``direction="to_source"`` measures travel from the facilities to each
    place (ambulances). A change below ``min_change_s`` (default 1 s) counts
    as unchanged.

    ``frame.attrs`` holds the merged ``summary`` (counts per status, total,
    mean and worst extra time), ``overlayCount``, ``overlayEdgeCount`` and
    ``overlaySets``. A hazard that reaches no road draws a warning. Places
    beyond ``MAX_MATRIX_CELLS`` places by facilities run as several
    scenarios (``timeout`` applies to each).
    """
    places = to_wgs84(places)
    facilities = to_wgs84(facilities)
    place_points = _points(places)
    facility_points = _points(facilities)
    facility_ids = _ids(facilities, facility_id)
    if not facility_points:
        raise InvalidRequestError("no facilities", "invalid_argument")
    overlays = _hazard(hazard, policy, projection_m)
    base_overlays = _hazard(standing, policy, projection_m)
    step = max(1, MAX_MATRIX_CELLS // len(facility_points))
    by_place: list[Mapping[str, Any] | None] = [None] * len(place_points)
    summaries: list[Mapping[str, Any]] = []
    edge_count = 0
    sets: list[Any] = []
    with _Batch(cancel) as token:
        for p0 in range(0, len(place_points), step):
            result: Mapping[str, Any] = engine.scenario_nearest_points(
                place_points[p0 : p0 + step],
                facility_points,
                overlays,
                profile=profile,
                direction=direction,
                overlay_sets=overlay_sets,
                min_change_s=min_change_s,
                base_overlays=base_overlays,
                options=options,
                timeout=timeout,
                cancel=token,
            )
            edge_count = max(edge_count, result.get("overlayEdgeCount") or 0)
            sets = list(result.get("overlaySets") or [])
            nearest = result["nearest"]
            summaries.append(nearest["summary"])
            for place in nearest["places"]:
                by_place[p0 + place["placeIndex"]] = place
    rows = []
    for place in by_place:
        place = place or {}
        before = (place.get("before") or [None])[0]
        after = (place.get("after") or [None])[0]
        rows.append(
            {
                "status": place.get("status", "unreachable"),
                "beforeFacilityId": (
                    facility_ids[before["facilityIndex"]] if before is not None else None
                ),
                "afterFacilityId": (
                    facility_ids[after["facilityIndex"]] if after is not None else None
                ),
                "beforeDurationS": _nan(before.get("durationS") if before else None),
                "afterDurationS": _nan(after.get("durationS") if after else None),
                "extraS": _nan(place.get("extraS")),
                "beforeDistanceM": _nan(before.get("distanceM") if before else None),
                "afterDistanceM": _nan(after.get("distanceM") if after else None),
                "facilityChanged": bool(place.get("facilityChanged", False)),
            }
        )
    attributes = _attributes(places).reset_index(drop=True)
    added = pd.DataFrame(rows, columns=SCENARIO_PLACE_COLUMNS)
    frame = gpd.GeoDataFrame(
        pd.concat([attributes, added], axis=1),
        geometry=list(_geometries(places)),
        crs=WGS84,
    )
    frame.index = places.index
    frame.attrs.update(
        {
            "summary": _merge_summaries(summaries),
            "overlayCount": len(overlays),
            "overlayEdgeCount": edge_count,
            "overlaySets": sets,
        }
    )
    _check_reached(edge_count)
    return frame


def scenario_matrix(
    engine: Engine,
    origins: Frame,
    destinations: Frame | None,
    hazard: Hazard,
    profile: str = "wheeled",
    *,
    origin_id: str | None = None,
    destination_id: str | None = None,
    policy: str = "no_go",
    projection_m: int | None = None,
    overlay_sets: Sequence[Mapping[str, Any]] | None = None,
    standing: Hazard = None,
    min_change_s: float | None = None,
    options: Mapping[str, Any] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> DataFrame:
    """Travel from every origin to every destination (``destinations``
    ``None``: the origins) without and with ``hazard``, as a long-format
    DataFrame: ``originId``, ``destinationId``, ``status``,
    ``beforeDurationS``, ``afterDurationS``, ``deltaS``,
    ``beforeDistanceM``, ``afterDistanceM`` and ``deltaDistanceM`` (NaN
    where a side is unreachable), one row per pair in input order.

    ``hazard``, ``standing``, ``overlay_sets`` and ``min_change_s`` are as
    for :func:`scenario_nearest`; ``frame.attrs`` holds the merged
    ``summary``, ``overlayCount``, ``overlayEdgeCount`` and
    ``overlaySets``. Matrices beyond ``MAX_MATRIX_CELLS`` run as several
    scenarios.
    """
    origins = to_wgs84(origins)
    destinations = origins if destinations is None else to_wgs84(destinations)
    sources = _points(origins)
    targets = _points(destinations)
    source_ids = _ids(origins, origin_id)
    target_ids = _ids(destinations, destination_id)
    overlays = _hazard(hazard, policy, projection_m)
    base_overlays = _hazard(standing, policy, projection_m)
    cells = len(sources) * len(targets)
    status = ["unreachable"] * cells
    columns = {
        name: [math.nan] * cells
        for name in (
            "beforeDurationS",
            "afterDurationS",
            "deltaS",
            "beforeDistanceM",
            "afterDistanceM",
            "deltaDistanceM",
        )
    }
    target_step = min(max(len(targets), 1), MAX_MATRIX_CELLS)
    source_step = max(1, MAX_MATRIX_CELLS // target_step)
    summaries: list[Mapping[str, Any]] = []
    edge_count = 0
    sets: list[Any] = []
    with _Batch(cancel) as token:
        for s0 in range(0, len(sources), source_step):
            for t0 in range(0, len(targets), target_step):
                result: Mapping[str, Any] = engine.scenario_matrix_points(
                    sources[s0 : s0 + source_step],
                    targets[t0 : t0 + target_step],
                    overlays,
                    profile=profile,
                    overlay_sets=overlay_sets,
                    min_change_s=min_change_s,
                    base_overlays=base_overlays,
                    options=options,
                    include_edge_ids=False,
                    timeout=timeout,
                    cancel=token,
                )
                edge_count = max(edge_count, result.get("overlayEdgeCount") or 0)
                sets = list(result.get("overlaySets") or [])
                summaries.append(result["matrix"]["summary"])
                for cell in result["matrix"]["cells"]:
                    at = (s0 + cell["sourceIndex"]) * len(targets) + t0 + cell["targetIndex"]
                    before = cell.get("before") or {}
                    after = cell.get("after") or {}
                    status[at] = cell["status"]
                    columns["beforeDurationS"][at] = _nan(before.get("durationS"))
                    columns["afterDurationS"][at] = _nan(after.get("durationS"))
                    columns["deltaS"][at] = _nan(cell.get("deltaS"))
                    columns["beforeDistanceM"][at] = _nan(before.get("distanceM"))
                    columns["afterDistanceM"][at] = _nan(after.get("distanceM"))
                    columns["deltaDistanceM"][at] = _nan(cell.get("deltaDistanceM"))
    frame = pd.DataFrame(
        {
            "originId": [i for i in source_ids for _ in target_ids],
            "destinationId": target_ids * len(source_ids),
            "status": status,
            **columns,
        }
    )
    frame.attrs.update(
        {
            "summary": _merge_summaries(summaries),
            "overlayCount": len(overlays),
            "overlayEdgeCount": edge_count,
            "overlaySets": sets,
        }
    )
    _check_reached(edge_count)
    return frame


SCENARIO_PARTS = ("before", "after", "lost", "gained")


def scenario_isochrones(
    engine: Engine,
    points: Frame,
    hazard: Hazard,
    minutes: Iterable[float] | None = (15,),
    profile: str = "on_foot",
    *,
    distances_m: Iterable[float] | None = None,
    direction: str = "forward",
    polygons: Mapping[str, Any] | None = None,
    policy: str = "no_go",
    projection_m: int | None = None,
    overlay_sets: Sequence[Mapping[str, Any]] | None = None,
    standing: Hazard = None,
    options: Mapping[str, Any] | None = None,
    workers: int | None = None,
    errors: str = "raise",
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """The catchment around each point without and with ``hazard``: which
    area a station or school loses.

    Returns a GeoDataFrame with four rows per input row and contour, smallest
    contour first: the input's columns, ``minutes`` and/or ``distanceM``,
    ``part`` (``before``, ``after``, ``lost``, ``gained``), ``areaM2``,
    ``lostEdgeCount``, ``gainedEdgeCount`` and the part's (Multi)Polygon
    (None where it is empty), in EPSG:4326. All four are drawn on one grid,
    so before minus lost plus gained is after.

    ``hazard``, ``standing`` and ``overlay_sets`` are as for
    :func:`scenario_nearest`; ``polygons`` sets the polygon options
    (``resolutionM``, ``spreadM``, ``denoise``). Each point runs as its own
    scenario, on up to ``workers`` threads. ``errors="ignore"`` keeps a
    point whose scenario failed as rows with empty geometry and the error
    code in an ``error`` column instead of raising. For points of interest
    (who falls out of the contour), use
    :meth:`wayfarer.Engine.scenario_isochrone_point`.
    """
    _check_errors(errors)
    points = to_wgs84(points)
    minute_list = sorted(float(m) for m in (minutes or []))
    distance_list = sorted(float(d) for d in (distances_m or []))
    contours = [(m, "time_seconds") for m in minute_list] + [
        (d, "distance_m") for d in distance_list
    ]
    if not contours:
        raise InvalidRequestError("give minutes or distances_m", "invalid_argument")
    if len(contours) > MAX_ISOCHRONE_CONTOURS:
        raise InvalidRequestError(f"at most {MAX_ISOCHRONE_CONTOURS} contours", "request_too_large")
    overlays = _hazard(hazard, policy, projection_m)
    base_overlays = _hazard(standing, policy, projection_m)

    with _Batch(cancel) as token:

        def one(geometry: Any) -> Mapping[str, Any] | str:
            try:
                return engine.scenario_isochrone_point(
                    _point(geometry),
                    overlays,
                    minute_list,
                    profile,
                    distances_m=distance_list,
                    direction=direction,
                    polygons=dict(polygons or {}),
                    overlay_sets=overlay_sets,
                    base_overlays=base_overlays,
                    options=options,
                    include_edge_ids=False,
                    timeout=timeout,
                    cancel=token,
                )
            except WayfarerError as error:
                return _failure(error, errors)

        outcomes = _map(one, list(_geometries(points)), workers)

    attributes = _attributes(points)
    has_time = bool(minute_list)
    has_distance = bool(distance_list)
    rows: list[dict[Any, Any]] = []
    geometries: list[Any] = []
    failed = False
    edge_count = 0
    for (_, record), outcome in zip(attributes.iterrows(), outcomes):
        if not isinstance(outcome, str):
            edge_count = max(edge_count, outcome.get("overlayEdgeCount") or 0)
        for index, (value, metric) in enumerate(contours):
            for part in SCENARIO_PARTS:
                row = record.to_dict()
                if has_time:
                    row["minutes"] = value if metric == "time_seconds" else math.nan
                if has_distance:
                    row["distanceM"] = value if metric == "distance_m" else math.nan
                row["part"] = part
                if isinstance(outcome, str):
                    failed = True
                    row.update(
                        {
                            "areaM2": math.nan,
                            "lostEdgeCount": None,
                            "gainedEdgeCount": None,
                            "error": outcome,
                        }
                    )
                    geometries.append(None)
                    rows.append(row)
                    continue
                isochrone = outcome["isochrone"]
                contour = isochrone["contours"][index]
                if part in ("before", "after"):
                    buckets = (isochrone.get(part) or {}).get("buckets") or []
                    polygon = buckets[index].get("polygon") if index < len(buckets) else None
                else:
                    polygon = contour.get(f"{part}Polygon")
                area_key = f"area{part.capitalize()}M2"
                row.update(
                    {
                        "areaM2": _nan(contour.get(area_key)),
                        "lostEdgeCount": contour.get("lostEdgeCount"),
                        "gainedEdgeCount": contour.get("gainedEdgeCount"),
                        "error": None,
                    }
                )
                drawn = shape(polygon) if polygon else None
                geometries.append(drawn if drawn is not None and not drawn.is_empty else None)
                rows.append(row)
    frame = pd.DataFrame(rows, columns=_columns(attributes, rows))
    if not failed and "error" in frame.columns:
        frame = frame.drop(columns="error")
    result = gpd.GeoDataFrame(frame, geometry=geometries, crs=WGS84)
    result.attrs.update({"overlayCount": len(overlays), "overlayEdgeCount": edge_count})
    if any(not isinstance(outcome, str) for outcome in outcomes):
        _check_reached(edge_count)
    return result


# ---------------------------------------------------------------------------
# Critical roads


def _candidate_geometries(
    frame: Frame, id_column: str | None, distance_m: int
) -> list[dict[str, Any]]:
    """A layer of candidate roads (lines, polygons or points) as geometry
    candidates, one per part, named by ``id_column`` or the index (``id/2``
    for a Multi* geometry's second part)."""
    frame = to_wgs84(frame)
    candidates: list[dict[str, Any]] = []
    holes = 0
    for name, geometry in zip(_ids(frame, id_column), _geometries(frame)):
        parts = _parts(geometry)
        for number, (kind, coords, dropped) in enumerate(parts, start=1):
            holes += dropped
            candidates.append(
                {
                    "id": str(name) if len(parts) == 1 else f"{name}/{number}",
                    "geometryKind": kind,
                    "points": _geo_points(coords),
                    "projectionDistanceM": int(distance_m),
                }
            )
    if holes:
        warnings.warn(
            f"{holes} polygon hole(s) dropped: a candidate polygon closes every road inside "
            "its exterior ring",
            stacklevel=3,
        )
    return candidates


def _bbox(bbox: Any) -> Sequence[float] | None:
    """A box as ``(min_lng, min_lat, max_lng, max_lat)``: as given, or a
    frame's total bounds in EPSG:4326."""
    if bbox is None:
        return None
    if isinstance(bbox, (gpd.GeoDataFrame, gpd.GeoSeries)):
        return [float(v) for v in to_wgs84(bbox).total_bounds]
    if hasattr(bbox, "bounds") and not isinstance(bbox, (list, tuple)):
        return [float(v) for v in bbox.bounds]
    return [float(v) for v in bbox]


CRITICAL_ROAD_COLUMNS = [
    "rank",
    "candidateIndex",
    "candidateId",
    "source",
    "osmWayId",
    "name",
    "edgeCount",
    "affectedPairCount",
    "cutOffPairCount",
    "changedPairCount",
    "totalExtraS",
    "worstExtraS",
    "totalExtraDistanceM",
    "facilityChangedCount",
]


def critical_roads(
    engine: Engine,
    places: Frame,
    facilities: Frame,
    profile: str = "wheeled",
    *,
    trips: str = "nearest",
    direction: str = "from_source",
    kinds: Sequence[str] | None = None,
    bbox: Any = None,
    candidates: Frame | None = None,
    candidate_id: str | None = None,
    candidate_distance_m: int = DEFAULT_PROJECTION_M,
    edges: Iterable[int] | None = None,
    osm_way_ids: Iterable[int] | None = None,
    standing: Hazard = None,
    policy: str = "no_go",
    projection_m: int | None = None,
    overlay_sets: Sequence[Mapping[str, Any]] | None = None,
    rank_by: str | None = None,
    limit: int | None = None,
    max_candidates: int | None = None,
    time_budget_s: float | None = None,
    min_change_s: float | None = None,
    options: Mapping[str, Any] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame:
    """Which bridge, tunnel or road, if it failed, would hurt most: closes
    candidates one at a time and ranks them by what each closure costs the
    trips.

    Trips: with ``trips="nearest"`` (the default) each of ``places`` to its
    nearest of ``facilities`` (``direction`` as for :func:`nearest`); with
    ``trips="matrix"`` every place to every facility (origins and
    destinations).

    Candidates: every one of ``kinds`` (``"bridge"``, ``"tunnel"``,
    ``"ford"``) inside ``bbox`` (``(min_lng, min_lat, max_lng, max_lat)`` in
    EPSG:4326, a shapely geometry's bounds or a frame's total bounds;
    default: the trips with about 2 km around them), one per OSM way; the
    features of ``candidates`` (a layer of lines, polygons or points, one
    candidate per part, closing the roads within ``candidate_distance_m``,
    named by ``candidate_id`` or the index); ``edges``; ``osm_way_ids``.
    With no candidates given, every bridge around the trips; with a layer
    and no ``kinds``, only the layer.

    ``standing`` (a layer or overlay dicts, as a hazard for
    :func:`scenario_nearest`) and ``overlay_sets`` are standing conditions,
    in the baseline and every candidate's run: "which bridge matters most
    once the flood is in".

    Returns a GeoDataFrame of the ranked candidates' roads
    ((Multi)LineStrings, EPSG:4326), most critical first, at most
    ``limit``: ``rank``, ``candidateIndex``, ``candidateId`` (a layer
    candidate's name), ``source`` (``bridge``, ``tunnel``, ``ford``,
    ``geometry``, ``edge``, ``osm_way``), ``osmWayId``, ``name``,
    ``edgeCount``, ``affectedPairCount``, ``cutOffPairCount``,
    ``changedPairCount``, ``totalExtraS``, ``worstExtraS``,
    ``totalExtraDistanceM`` and ``facilityChangedCount``. ``rank_by`` is
    ``"cut_off"`` (trips cut off, then total extra time; the default),
    ``"total_extra_time"`` or ``"worst_extra_time"``.

    ``time_budget_s``, ``timeout`` and ``cancel`` stop the scan with the
    candidates evaluated so far, with a warning; ``frame.attrs`` says how
    far it got (``complete``, ``stopped``, ``candidateCount``,
    ``evaluatedCandidateCount``, ``unevaluatedCandidateIndexes``) and over
    which trips (``mode``, ``pairCount``, ``reachablePairCount``,
    ``recomputedCellCount``, ``skippedPairCount``, ``overlaySets``).
    """
    if trips not in ("nearest", "matrix"):
        raise ValueError(f'trips must be "nearest" or "matrix", not {trips!r}')
    places = to_wgs84(places)
    facilities = to_wgs84(facilities)
    from_points = _points(places)
    to_points = _points(facilities)
    geometries = (
        _candidate_geometries(candidates, candidate_id, candidate_distance_m)
        if candidates is not None
        else None
    )
    trip_args: dict[str, Any] = (
        {"places": from_points, "facilities": to_points, "direction": direction}
        if trips == "nearest"
        else {"origins": from_points, "destinations": to_points}
    )
    result = engine.criticality_points(
        profile=profile,
        kinds=kinds,
        bbox=_bbox(bbox),
        edges=edges,
        osm_way_ids=osm_way_ids,
        geometries=geometries,
        overlays=_hazard(standing, policy, projection_m),
        overlay_sets=overlay_sets,
        rank_by=rank_by,
        limit=limit,
        max_candidates=max_candidates,
        time_budget_s=time_budget_s,
        min_change_s=min_change_s,
        options=options,
        timeout=timeout,
        cancel=cancel,
        **trip_args,
    )
    rows: list[dict[str, Any]] = []
    lines: list[Any] = []
    for impact in result.get("candidates") or []:
        rows.append(
            {
                "rank": impact.get("rank"),
                "candidateIndex": impact.get("candidateIndex"),
                "candidateId": impact.get("id"),
                "source": impact.get("source"),
                "osmWayId": impact.get("osmWayId"),
                "name": impact.get("name"),
                "edgeCount": len(impact.get("edgeIds") or []),
                "affectedPairCount": impact.get("affectedPairCount"),
                "cutOffPairCount": impact.get("cutOffPairCount"),
                "changedPairCount": impact.get("changedPairCount"),
                "totalExtraS": _nan(impact.get("totalExtraS")),
                "worstExtraS": _nan(impact.get("worstExtraS")),
                "totalExtraDistanceM": _nan(impact.get("totalExtraDistanceM")),
                "facilityChangedCount": impact.get("facilityChangedCount"),
            }
        )
        lines.append(_lines(impact.get("geometry") or []))
    table = pd.DataFrame(rows, columns=CRITICAL_ROAD_COLUMNS)
    table["osmWayId"] = table["osmWayId"].astype("Int64")
    frame = gpd.GeoDataFrame(table, geometry=lines, crs=WGS84)
    frame.attrs.update(
        {
            key: result.get(key)
            for key in (
                "mode",
                "pairCount",
                "reachablePairCount",
                "candidateCount",
                "evaluatedCandidateCount",
                "complete",
                "stopped",
                "recomputedCellCount",
                "skippedPairCount",
            )
        }
    )
    frame.attrs["unevaluatedCandidateIndexes"] = list(
        result.get("unevaluatedCandidateIndexes") or []
    )
    frame.attrs["overlaySets"] = list(result.get("overlaySets") or [])
    if not result.get("complete", True):
        warnings.warn(
            f"the scan stopped ({result.get('stopped')}) after "
            f"{result.get('evaluatedCandidateCount')} of {result.get('candidateCount')} "
            "candidates: the ranking covers the evaluated ones only",
            stacklevel=2,
        )
    return frame


def _lines(parts: Sequence[Sequence[Any]]) -> Any:
    """A candidate's roads (lines of points) as a LineString, a
    MultiLineString when they don't join, or None."""
    coords = [[(p["lng"], p["lat"]) for p in line] for line in parts if len(line) >= 2]
    if not coords:
        return None
    if len(coords) == 1:
        return LineString(coords[0])
    return MultiLineString(coords)


# ---------------------------------------------------------------------------
# The road network


def network(
    engine: Engine,
    layers: str | Sequence[str] = "edges",
    *,
    profiles: Sequence[str] | None = None,
    bbox: Any = None,
    costing: Mapping[str, Any] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> GeoDataFrame | dict[str, GeoDataFrame]:
    """The package's road network as GeoDataFrames in EPSG:4326, as
    ``wayfarer export`` writes it (``docs/network-export.md``): what the
    engine routes on, for mapping, QA and joining back to your own data.

    ``layers``: ``"edges"`` (one row per directed edge: ``edgeId``,
    ``osmWayId``, ``roadClass``, ``highway``, ``name``, ``lengthM``, flags,
    and per profile ``<profile>Access``, ``…Oneway``, ``…SpeedKph``,
    ``…DurationS`` and ``…Cost``), ``"components"`` (islands a profile can't
    leave or reach), ``"unreachable"`` (edges outside a profile's largest
    component), ``"restrictions"`` (turn restrictions, flagged where they
    look inconsistent) or ``"all"``. One layer gives a GeoDataFrame; several
    give a dict of them by layer name.

    ``bbox`` keeps what lies in an area: ``(min_lng, min_lat, max_lng,
    max_lat)``, or a GeoDataFrame, GeoSeries or shapely geometry (by its
    bounds). Connectivity is still worked out on the whole network.
    ``costing`` is a route request's ``costing``. For a whole country,
    write a file instead: ``engine.network_layers(path=...)``.
    """
    names = [layers] if isinstance(layers, str) else list(layers)
    if "all" in names:
        names = list(NETWORK_LAYERS)
    result = engine.network_layers(
        names,
        profiles=profiles,
        bbox=_bbox(bbox),
        costing=costing,
        timeout=timeout,
        cancel=cancel,
    )
    features = result["collection"]["features"]
    frames: dict[str, GeoDataFrame] = {}
    for name in names:
        chosen = (
            features
            if len(names) == 1
            else [f for f in features if f["properties"].get("networkLayer") == name]
        )
        frame = gpd.GeoDataFrame.from_features(chosen, crs=WGS84)
        if "networkLayer" in frame.columns:
            frame = frame.drop(columns="networkLayer")
        if frame.empty and frame.geometry.name not in frame.columns:
            frame = gpd.GeoDataFrame(geometry=[], crs=WGS84)
        frames[name] = frame
    return frames[names[0]] if len(names) == 1 else frames


# ---------------------------------------------------------------------------
# Traffic speeds

TRAFFIC_RULE_COLUMNS = {
    "id": ["id", "ruleId", "rule_id"],
    "speedKph": ["speedKph", "speed_kph"],
    "factor": ["factor"],
    "direction": ["direction"],
    "profiles": ["profiles"],
    "roadClasses": ["roadClasses", "road_classes", "roadClass", "road_class"],
    "highways": ["highways", "highway"],
    "osmWayIds": ["osmWayIds", "osm_way_ids", "osmWayId", "osm_way_id"],
    "days": ["days"],
    "start": ["start"],
    "end": ["end"],
    "projectionDistanceM": ["projectionDistanceM", "projection_distance_m"],
}


def _listed(value: Any) -> list[Any]:
    """A cell that may list several values (``a;b``, ``a|b``, ``a,b`` or a
    list) as a list."""
    if isinstance(value, (list, tuple)):
        return list(value)
    if isinstance(value, str):
        for separator in (";", "|", ","):
            if separator in value:
                return [part.strip() for part in value.split(separator) if part.strip()]
        return [value.strip()]
    return [value]


def to_traffic_speeds(
    frame: Frame,
    *,
    speed_kph: float | None = None,
    factor: float | None = None,
    profiles: Sequence[str] | None = None,
    times: Sequence[Mapping[str, str]] | None = None,
    projection_m: int | None = None,
    name: str | None = None,
) -> dict[str, Any]:
    """A layer of speed zones (polygons, lines or points: a school zone, a
    congested corridor, roadworks) as a traffic speeds document
    (``docs/time-of-day.md``), one rule per feature part, in row order (a
    later rule wins where rules overlap).

    A polygon selects the roads inside or crossing it; a line or point the
    roads within ``projection_m`` metres (default 20). Each row's columns
    override the keywords: ``speedKph`` or ``factor`` (exactly one per
    rule), ``profiles``, ``direction`` (``forward``/``backward``),
    ``roadClasses``, ``highways`` and ``osmWayIds`` (further selectors: a
    rule needs all to match), ``days``, ``start`` and ``end`` (one time band,
    ``Mo-Fr``, ``07:00``, ``09:00``; or ``times`` for every rule),
    ``projectionDistanceM`` and ``id`` (snake_case names work too). Rows
    without geometry use only their other selectors. ``frame`` in another
    CRS is reprojected to EPSG:4326 first.

    Pass the document as ``traffic_speeds=`` to a request or helper, bind it
    once with :meth:`wayfarer.Engine.bind_traffic_speeds` to see what it
    selected, or save it as JSON for ``wayfarer route --speeds``.
    """
    frame = to_wgs84(frame)
    attributes = _attributes(frame)
    rules: list[dict[str, Any]] = []
    for (_, record), geometry in zip(attributes.iterrows(), _geometries(frame)):
        row = record.to_dict()
        values = {key: _row_value(row, names) for key, names in TRAFFIC_RULE_COLUMNS.items()}
        rule: dict[str, Any] = {}
        if values["id"] is not None:
            rule["id"] = str(values["id"])
        speed = values["speedKph"] if values["speedKph"] is not None else speed_kph
        scale = values["factor"] if values["factor"] is not None else factor
        if values["speedKph"] is not None and values["factor"] is None:
            scale = None
        if values["factor"] is not None and values["speedKph"] is None:
            speed = None
        if (speed is None) == (scale is None):
            raise InvalidRequestError(
                "each speed zone needs exactly one of speedKph and factor "
                "(a column, or speed_kph= / factor=)",
                "invalid_argument",
            )
        if speed is not None:
            rule["speedKph"] = float(speed)
        else:
            rule["factor"] = float(scale)  # type: ignore[arg-type]
        row_profiles = values["profiles"] if values["profiles"] is not None else profiles
        if row_profiles:
            rule["profiles"] = [str(p) for p in _listed(row_profiles)]
        if values["direction"] is not None:
            rule["direction"] = str(values["direction"]).strip().lower()
        if values["roadClasses"] is not None:
            rule["roadClasses"] = [str(v) for v in _listed(values["roadClasses"])]
        if values["highways"] is not None:
            rule["highways"] = [str(v) for v in _listed(values["highways"])]
        if values["osmWayIds"] is not None:
            rule["osmWayIds"] = [int(v) for v in _listed(values["osmWayIds"])]
        if values["start"] is not None or values["end"] is not None:
            if values["start"] is None or values["end"] is None:
                raise InvalidRequestError(
                    "a time band needs both start and end", "invalid_argument"
                )
            band = {"start": str(values["start"]), "end": str(values["end"])}
            if values["days"] is not None:
                band["days"] = str(values["days"])
            rule["times"] = [band]
        elif times:
            rule["times"] = [dict(band) for band in times]
        distance = values["projectionDistanceM"]
        if distance is None:
            distance = projection_m if projection_m is not None else DEFAULT_PROJECTION_M
        parts = _parts(geometry)
        if not parts:
            rules.append(rule)
            continue
        for index, (kind, coords, _) in enumerate(parts):
            part_rule = dict(rule)
            if "id" in part_rule and len(parts) > 1:
                part_rule["id"] = f"{part_rule['id']}#{index + 1}"
            part_rule["geometry"] = {
                "kind": kind,
                "points": _geo_points(coords),
                "projectionDistanceM": int(round(float(distance))),
            }
            rules.append(part_rule)
    document: dict[str, Any] = {"rules": rules}
    if name is not None:
        document["name"] = name
    return document


# ---------------------------------------------------------------------------
# Travel-time rasters


def travel_time_raster(
    engine: Engine,
    facilities: Frame,
    max_minutes: float,
    bbox: Any = None,
    profile: str = "wheeled",
    *,
    facility_id: str | None = None,
    cell_arcsec: float = 3.0,
    bands: Sequence[str] | None = None,
    direction: str = "forward",
    margin_m: float | None = None,
    off_road: Mapping[str, Any] | None = None,
    overlays: Sequence[Mapping[str, Any]] | None = None,
    options: Mapping[str, Any] | None = None,
    depart_at: DepartAt | None = None,
    path: str | os.PathLike[str] | None = None,
    terrain: str | os.PathLike[str] | None = None,
    compress: bool = True,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> dict[str, Any]:
    """A travel-time raster from a layer of facilities (health posts, fire
    stations): minutes to the nearest one for every cell, over the roads
    and the ground between them (``docs/travel-time-rasters.md``).

    ``bbox`` is the area: ``(min_lng, min_lat, max_lng, max_lat)``, or a
    GeoDataFrame, GeoSeries or shapely geometry (by its bounds); by default
    the facilities' bounds widened by ``margin_m`` (default: the distance
    at 60 km/h in ``max_minutes``, at most 50 km). ``facility_id`` names an
    integer column for the ``"facility"`` band (default: each row's
    position); ``bands``, ``direction``, ``off_road`` and ``terrain`` are as
    for :meth:`wayfarer.Engine.raster_points`.

    With ``path``, writes a GeoTIFF (EPSG:4326) and returns its summary.
    Without, the summary carries ``"values"``: a NumPy array of shape
    ``(bands, height, width)`` with NaN for nodata, and ``"transform"``, the
    affine transform (``rasterio.Affine(*result["transform"])``).
    """
    facilities = to_wgs84(facilities)
    points = _points(facilities)
    ids = None
    if facility_id is not None:
        ids = [int(v) for v in _ids(facilities, facility_id)]  # type: ignore[call-overload]
    area: Sequence[float] | None = _bbox(bbox)
    if area is None:
        if not points:
            raise InvalidRequestError("no facilities", "invalid_argument")
        margin = margin_m if margin_m is not None else min(50_000.0, max_minutes * 1000.0)
        lats = [p["lat"] for p in points]
        lngs = [p["lng"] for p in points]
        dlat = margin / 111_195.0
        dlng = dlat / max(0.01, math.cos(math.radians(min(85.0, max(abs(v) for v in lats)))))
        area = [
            max(-180.0, min(lngs) - dlng),
            max(-90.0, min(lats) - dlat),
            min(180.0, max(lngs) + dlng),
            min(90.0, max(lats) + dlat),
        ]
    result = dict(
        engine.raster_points(
            [(p["lat"], p["lng"]) for p in points],
            max_minutes,
            area,
            profile,
            cell_arcsec=cell_arcsec,
            bands=bands,
            direction=direction,
            facility_ids=ids,
            off_road=off_road,
            overlays=overlays,
            options=options,
            depart_at=depart_at,
            path=path,
            terrain=terrain,
            compress=compress,
            timeout=timeout,
            cancel=cancel,
        )
    )
    if path is None:
        from . import raster_array, raster_transform

        result["values"] = raster_array(result)
        result["transform"] = raster_transform(result)
        del result["samples"]
    return result
