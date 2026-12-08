"""SQL access through DuckDB (``pip install wayfarer-routing[duckdb]``).

:func:`register` adds scalar functions to a DuckDB connection, backed by an
:class:`wayfarer.Engine`::

    import duckdb, wayfarer, wayfarer.duckdb

    con = duckdb.connect()
    engine = wayfarer.Engine("malopolskie.mrt")
    wayfarer.duckdb.register(con, engine, profile="wheeled")
    con.sql('''
        SELECT s.name, h.name,
               wayfarer_duration(s.lat, s.lng, h.lat, h.lng) / 60 AS minutes
        FROM schools s, hospitals h
    ''')

The functions (``prefix`` defaults to ``wayfarer``):

- ``wayfarer_duration(lat1, lng1, lat2, lng2)``: travel time in seconds
  from the first point to the second with the registered profile.
- ``wayfarer_distance(lat1, lng1, lat2, lng2)``: travel distance in metres.
- ``wayfarer_duration_for(lat1, lng1, lat2, lng2, profile)`` and
  ``wayfarer_distance_for(...)``: the same with a profile per row
  (``'on_foot'``, ``'wheeled'``, ...). DuckDB's Python functions take no
  overloads, hence the separate names.
- ``wayfarer_route_geojson(lat1, lng1, lat2, lng2)``: the route as a
  GeoJSON LineString (text), for ``ST_GeomFromGeoJSON`` in DuckDB's spatial
  extension.

Each returns NULL where an argument is NULL or there is no path. They are
vectorised (Arrow batches of up to 2048 rows); within a batch, rows that
share an origin run as one matrix row.

:func:`matrix` runs a matrix between the points of two SQL queries into a
table.
"""

from __future__ import annotations

from collections import defaultdict
from collections.abc import Sequence
from typing import Any

try:
    import duckdb as _duckdb
    import pyarrow as pa
except ImportError as error:  # pragma: no cover - exercised without the extra
    raise ImportError(
        "wayfarer.duckdb needs duckdb, numpy and pyarrow: pip install 'wayfarer-routing[duckdb]'"
    ) from error

from . import CancelToken, Engine, RouteError

__all__ = ["matrix", "register"]

MAX_MATRIX_CELLS = 250_000


def _rows(*columns: Any) -> list[tuple[Any, ...]]:
    return list(zip(*(column.to_pylist() for column in columns)))


def _pair_costs(
    engine: Engine, rows: list[tuple[Any, ...]], default_profile: str | None
) -> tuple[list[float | None], list[float | None]]:
    """Duration and distance per row of ``(lat1, lng1, lat2, lng2[,
    profile])``; None where a value is NULL or there is no path."""
    duration: list[float | None] = [None] * len(rows)
    distance: list[float | None] = [None] * len(rows)
    by_profile: dict[str, list[int]] = defaultdict(list)
    for index, row in enumerate(rows):
        profile = default_profile if default_profile is not None else row[4]
        if profile is None or any(value is None for value in row[:4]):
            continue
        by_profile[profile].append(index)
    for profile, indices in by_profile.items():
        result = engine.pairwise(
            [(rows[i][0], rows[i][1]) for i in indices],
            [(rows[i][2], rows[i][3]) for i in indices],
            profile,
        )
        for i, seconds, metres in zip(indices, result["durationS"], result["distanceM"]):
            duration[i] = seconds
            distance[i] = metres
    return duration, distance


def register(
    con: _duckdb.DuckDBPyConnection,
    engine: Engine,
    *,
    profile: str = "wheeled",
    prefix: str = "wayfarer",
    replace: bool = True,
) -> list[str]:
    """Registers the ``<prefix>_*`` functions on ``con``, backed by
    ``engine``, with ``profile`` for the functions that take none. Returns
    the names registered. With ``replace`` (the default), functions of those
    names registered before are removed first.
    """
    double = "DOUBLE"
    varchar = "VARCHAR"
    point_pair = [double, double, double, double]

    def duration(lat1: Any, lng1: Any, lat2: Any, lng2: Any) -> Any:
        return pa.array(
            _pair_costs(engine, _rows(lat1, lng1, lat2, lng2), profile)[0], pa.float64()
        )

    def distance(lat1: Any, lng1: Any, lat2: Any, lng2: Any) -> Any:
        return pa.array(
            _pair_costs(engine, _rows(lat1, lng1, lat2, lng2), profile)[1], pa.float64()
        )

    def duration_for(lat1: Any, lng1: Any, lat2: Any, lng2: Any, profiles: Any) -> Any:
        rows = _rows(lat1, lng1, lat2, lng2, profiles)
        return pa.array(_pair_costs(engine, rows, None)[0], pa.float64())

    def distance_for(lat1: Any, lng1: Any, lat2: Any, lng2: Any, profiles: Any) -> Any:
        rows = _rows(lat1, lng1, lat2, lng2, profiles)
        return pa.array(_pair_costs(engine, rows, None)[1], pa.float64())

    def route_geojson(lat1: Any, lng1: Any, lat2: Any, lng2: Any) -> Any:
        import json

        lines: list[str | None] = []
        for row in _rows(lat1, lng1, lat2, lng2):
            if any(value is None for value in row):
                lines.append(None)
                continue
            try:
                result = engine.route(
                    {
                        "locations": [
                            {"point": {"lat": row[0], "lng": row[1]}},
                            {"point": {"lat": row[2], "lng": row[3]}},
                        ],
                        "profile": profile,
                        "geometryFormat": "geojson",
                        "include": [],
                    }
                )
            except RouteError:
                lines.append(None)
                continue
            lines.append(json.dumps(result["geojson"], separators=(",", ":")))
        return pa.array(lines, pa.string())

    functions = [
        (f"{prefix}_duration", duration, point_pair, double),
        (f"{prefix}_distance", distance, point_pair, double),
        (f"{prefix}_duration_for", duration_for, [*point_pair, varchar], double),
        (f"{prefix}_distance_for", distance_for, [*point_pair, varchar], double),
        (f"{prefix}_route_geojson", route_geojson, point_pair, varchar),
    ]
    names = []
    for name, function, parameters, return_type in functions:
        if replace:
            try:
                con.remove_function(name)
            except _duckdb.Error:
                pass
        # The stubs of some duckdb releases take only enum members for
        # `type` and `null_handling`; every release takes these strings.
        con.create_function(  # type: ignore[call-overload,unused-ignore]
            name,
            function,
            parameters,
            return_type,
            type="arrow",
            null_handling="special",
        )
        names.append(name)
    return names


def _quote(name: str) -> str:
    """A table name, dotted parts quoted as SQL identifiers."""
    return ".".join('"' + part.replace('"', '""') + '"' for part in name.split("."))


def _query_points(
    con: _duckdb.DuckDBPyConnection, sql: str, id_column: str, lat_column: str, lng_column: str
) -> tuple[list[Any], list[tuple[float, float] | None]]:
    """The ids and points of a query's rows; None for a row with a NULL
    coordinate."""
    rows = con.sql(
        f"SELECT {_quote(id_column)}, {_quote(lat_column)}, {_quote(lng_column)} "
        f"FROM ({sql}) AS wayfarer_points"
    ).fetchall()
    points = [
        None if row[1] is None or row[2] is None else (float(row[1]), float(row[2])) for row in rows
    ]
    return [row[0] for row in rows], points


def matrix(
    con: _duckdb.DuckDBPyConnection,
    engine: Engine,
    origins_sql: str,
    destinations_sql: str,
    table: str,
    *,
    profile: str = "wheeled",
    id_column: str = "id",
    lat_column: str = "lat",
    lng_column: str = "lng",
    replace: bool = True,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> int:
    """Runs the matrix from every row of ``origins_sql`` to every row of
    ``destinations_sql`` and writes it to ``table`` (created, or replaced
    with ``replace``) with columns ``originId``, ``destinationId``,
    ``durationS`` and ``distanceM`` (NULL where there is no path). Returns
    the number of rows written.

    Both queries must have the ``id_column``, ``lat_column`` and
    ``lng_column`` columns (WGS 84 degrees); a row with a NULL coordinate
    gets NULL cells. Matrices beyond the engine's 250,000 cells run as
    several requests.
    """
    origin_ids, origin_points = _query_points(con, origins_sql, id_column, lat_column, lng_column)
    target_ids, target_points = _query_points(
        con, destinations_sql, id_column, lat_column, lng_column
    )
    # Rows with a NULL coordinate keep NULL cells; the rest are routed.
    source_rows = [i for i, p in enumerate(origin_points) if p is not None]
    target_rows = [i for i, p in enumerate(target_points) if p is not None]
    sources = [_point(origin_points[i]) for i in source_rows]
    targets = [_point(target_points[i]) for i in target_rows]
    width = len(target_ids)
    duration: list[float | None] = [None] * (len(origin_ids) * width)
    distance: list[float | None] = [None] * (len(origin_ids) * width)
    target_step = min(max(len(targets), 1), MAX_MATRIX_CELLS)
    source_step = max(1, MAX_MATRIX_CELLS // target_step)
    for s0 in range(0, len(sources), source_step):
        for t0 in range(0, len(targets), target_step):
            result = engine.matrix(
                {
                    "sources": sources[s0 : s0 + source_step],
                    "targets": targets[t0 : t0 + target_step],
                    "profile": profile,
                    "includeEdgeIds": False,
                },
                timeout=timeout,
                cancel=cancel,
            )
            for cell in result["cells"]:
                row = source_rows[s0 + cell["sourceIndex"]]
                column = target_rows[t0 + cell["targetIndex"]]
                duration[row * width + column] = cell.get("durationS")
                distance[row * width + column] = cell.get("distanceM")
    data = pa.table(
        {
            "originId": _column([i for i in origin_ids for _ in target_ids]),
            "destinationId": _column(target_ids * len(origin_ids)),
            "durationS": pa.array(duration, pa.float64()),
            "distanceM": pa.array(distance, pa.float64()),
        }
    )
    view = "__wayfarer_matrix"
    con.register(view, data)
    try:
        verb = "CREATE OR REPLACE TABLE" if replace else "CREATE TABLE"
        con.execute(f"{verb} {_quote(table)} AS SELECT * FROM {view}")
    finally:
        con.unregister(view)
    return data.num_rows


def _point(point: tuple[float, float] | None) -> dict[str, float]:
    assert point is not None
    return {"lat": point[0], "lng": point[1]}


def _column(values: Sequence[Any]) -> Any:
    return pa.array(list(values))
