"""wayfarer.duckdb, skipped without the `duckdb` extra."""

from __future__ import annotations

import json

import pytest

duckdb = pytest.importorskip("duckdb")
pytest.importorskip("pyarrow")

import wayfarer.duckdb as wd  # noqa: E402

from .conftest import CASINO, FONTVIEILLE, OFFSHORE, PORT  # noqa: E402


@pytest.fixture
def con(engine):
    con = duckdb.connect()
    wd.register(con, engine)
    con.execute("CREATE TABLE places (id VARCHAR, lat DOUBLE, lng DOUBLE)")
    con.executemany(
        "INSERT INTO places VALUES (?, ?, ?)",
        [
            ("casino", *CASINO),
            ("port", *PORT),
            ("fontvieille", *FONTVIEILLE),
            ("sea", *OFFSHORE),
            ("nowhere", None, None),
        ],
    )
    return con


def test_register_names(engine) -> None:
    con = duckdb.connect()
    names = wd.register(con, engine, prefix="wf")
    assert names == [
        "wf_duration",
        "wf_distance",
        "wf_duration_for",
        "wf_distance_for",
        "wf_route_geojson",
    ]
    # Registering again replaces them.
    assert wd.register(con, engine, prefix="wf") == names


def test_scalar_functions(engine, con) -> None:
    rows = dict(
        con.sql(
            """
            SELECT b.id, wayfarer_duration(a.lat, a.lng, b.lat, b.lng)
            FROM places a, places b WHERE a.id = 'casino'
            """
        ).fetchall()
    )
    expected = engine.matrix_points([CASINO], [FONTVIEILLE])["cells"][0]["durationS"]
    assert rows["fontvieille"] == pytest.approx(expected)
    assert rows["casino"] == 0
    assert rows["sea"] is None
    assert rows["nowhere"] is None
    (distance,) = con.sql(
        f"SELECT wayfarer_distance({CASINO[0]}, {CASINO[1]}, {PORT[0]}, {PORT[1]})"
    ).fetchall()[0]
    assert distance > 100


def test_profile_per_row(con) -> None:
    rows = con.sql(
        f"""
        SELECT profile, wayfarer_duration_for({CASINO[0]}, {CASINO[1]},
                                              {FONTVIEILLE[0]}, {FONTVIEILLE[1]}, profile),
               wayfarer_distance_for({CASINO[0]}, {CASINO[1]},
                                     {FONTVIEILLE[0]}, {FONTVIEILLE[1]}, profile)
        FROM (VALUES ('wheeled'), ('on_foot'), (NULL)) t(profile)
        """
    ).fetchall()
    by_profile = {row[0]: row[1:] for row in rows}
    assert by_profile["on_foot"][0] > by_profile["wheeled"][0]
    assert by_profile[None] == (None, None)
    with pytest.raises(duckdb.Error):
        con.sql("SELECT wayfarer_duration_for(1.0, 2.0, 3.0, 4.0, 'hovercraft')").fetchall()


def test_route_geojson(con) -> None:
    (text,) = con.sql(
        f"SELECT wayfarer_route_geojson({CASINO[0]}, {CASINO[1]}, {PORT[0]}, {PORT[1]})"
    ).fetchall()[0]
    line = json.loads(text)
    assert line["type"] == "LineString" and len(line["coordinates"]) > 2
    (missing,) = con.sql(
        f"SELECT wayfarer_route_geojson({OFFSHORE[0]}, {OFFSHORE[1]}, {PORT[0]}, {PORT[1]})"
    ).fetchall()[0]
    assert missing is None


def test_matrix_into_a_table(engine, con) -> None:
    count = wd.matrix(
        con,
        engine,
        "SELECT * FROM places WHERE lat IS NOT NULL",
        "SELECT * FROM places WHERE id IN ('port', 'fontvieille')",
        "main.od",
    )
    assert count == 8
    columns = [row[0] for row in con.sql("DESCRIBE od").fetchall()]
    assert columns == ["originId", "destinationId", "durationS", "distanceM"]
    rows = {(o, d): (t, m) for o, d, t, m in con.sql("SELECT * FROM od").fetchall()}
    assert rows[("fontvieille", "fontvieille")] == (0.0, 0.0)
    assert rows[("sea", "port")] == (None, None)
    expected = engine.matrix_points([CASINO], [PORT])["cells"][0]
    assert rows[("casino", "port")][0] == pytest.approx(expected["durationS"])
    # NULL coordinates give NULL cells.
    assert wd.matrix(con, engine, "SELECT * FROM places", "SELECT * FROM places", "od") == 25
    nowhere = con.sql("SELECT * FROM od WHERE originId = 'nowhere'").fetchall()
    assert len(nowhere) == 5 and all(row[2] is None for row in nowhere)
    with pytest.raises(duckdb.Error):
        wd.matrix(con, engine, "SELECT * FROM places", "SELECT * FROM places", "od", replace=False)
