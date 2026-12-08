"""GeoPandas helpers: isochrones, matrices, nearest facilities, routes and map
matching on GeoDataFrames (``pip install wayfarer-routing[geo]``).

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

Only shapely, pandas and geopandas are needed: no GDAL in this module.
"""

from __future__ import annotations

import math
import os
from collections.abc import Callable, Hashable, Iterable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from typing import TYPE_CHECKING, Any, TypeVar

try:
    import geopandas as gpd
    import pandas as pd
    from shapely.geometry import LineString, shape
except ImportError as error:  # pragma: no cover - exercised without the extra
    raise ImportError(
        "wayfarer.geo needs geopandas, shapely and pandas: pip install 'wayfarer-routing[geo]'"
    ) from error

from . import CancelToken, Engine, InvalidRequestError, WayfarerError

if TYPE_CHECKING:
    from geopandas import GeoDataFrame, GeoSeries
    from pandas import DataFrame

__all__ = ["isochrones", "match", "matrix", "nearest", "routes", "to_wgs84"]

#: The engine's limits, as in `wayfarer::limits`.
MAX_MATRIX_CELLS = 250_000
MAX_NEAREST_TARGETS = 10_000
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
    reprojected to EPSG:4326. Matrices beyond the engine's 250,000 cells are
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
