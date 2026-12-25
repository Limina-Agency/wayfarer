"""Time of day: departure times, traffic speeds documents (JSON, CSV, layers of
speed zones), binding them once, and the keyword forms and geo helpers that
take them."""

from __future__ import annotations

import datetime as dt
import json
from pathlib import Path

import pytest
import wayfarer
from wayfarer import errors

from .conftest import CASINO, FONTVIEILLE, PORT

#: Residential streets at walking pace on weekday mornings.
CSV = "road_class,speed_kph,days,start,end\nresidential,5,Mo-Fr,07:00,09:00\n"

#: Monday 8 December 2026, 08:00 in Monaco (UTC+1): inside the band.
PEAK_UTC_MS = 1796713200000


def test_departure_ms(engine: wayfarer.Engine) -> None:
    # Local wall-clock time is in the package's zone (Europe/Monaco, CET).
    assert engine.departure_ms("2026-12-08T08:00") == PEAK_UTC_MS
    assert engine.departure_ms("2026-12-08 08:00:00") == PEAK_UTC_MS
    assert engine.departure_ms(dt.datetime(2026, 12, 8, 8, 0)) == PEAK_UTC_MS
    assert engine.departure_ms("2026-12-08T07:00Z") == PEAK_UTC_MS
    assert engine.departure_ms("2026-12-08T08:00+01:00") == PEAK_UTC_MS
    assert engine.departure_ms(dt.datetime(2026, 12, 8, 7, 0, tzinfo=dt.timezone.utc)) == (
        PEAK_UTC_MS
    )
    assert engine.departure_ms(PEAK_UTC_MS) == PEAK_UTC_MS
    # Summer time: 08:00 local in July is 06:00 UTC.
    july = engine.departure_ms("2026-07-06T08:00")
    assert july == int(dt.datetime(2026, 7, 6, 6, 0, tzinfo=dt.timezone.utc).timestamp() * 1000)
    for bad in ("tomorrow", True, 1.5):
        with pytest.raises(errors.InvalidRequestError):
            engine.departure_ms(bad)  # type: ignore[arg-type]


def test_parse_and_read_speeds(tmp_path: Path) -> None:
    document = wayfarer.parse_traffic_speeds(CSV)
    assert document["rules"] == [
        {
            "roadClasses": ["residential"],
            "speedKph": 5.0,
            "times": [{"days": "Mo-Fr", "start": "07:00", "end": "09:00"}],
        }
    ]
    as_json = tmp_path / "speeds.json"
    as_json.write_text(json.dumps(document), encoding="utf-8")
    as_csv = tmp_path / "speeds.csv"
    as_csv.write_text(CSV, encoding="utf-8")
    assert wayfarer.read_traffic_speeds(as_json) == document
    assert wayfarer.read_traffic_speeds(as_csv) == document
    with pytest.raises(errors.InvalidRequestError) as raised:
        wayfarer.parse_traffic_speeds('{"rules": [{"speedKph": 5, "colour": "red"}]}')
    assert raised.value.code == "invalid_traffic_speeds"


def test_bind_reports_what_resolved(engine: wayfarer.Engine) -> None:
    report = engine.bind_traffic_speeds(wayfarer.parse_traffic_speeds(CSV))
    assert report["complete"] is True
    assert report["hasTimeBands"] is True
    assert report["edgeCount"] > 0
    assert report["packageHash"] == engine.info()["contentHash"]
    missing = engine.bind_traffic_speeds({"rules": [{"osmWayIds": [1], "speedKph": 10}]})
    assert missing["complete"] is False
    assert missing["rules"][0]["unresolvedOsmWayIds"] == [1]


def test_speeds_slow_the_peak(engine: wayfarer.Engine, tmp_path: Path) -> None:
    speeds = wayfarer.parse_traffic_speeds(CSV)
    peak = engine.route_points([CASINO, FONTVIEILLE], depart_at=PEAK_UTC_MS, traffic_speeds=speeds)
    noon = engine.route_points(
        [CASINO, FONTVIEILLE], depart_at="2026-12-08T12:00", traffic_speeds=speeds
    )
    plain = engine.route_points([CASINO, FONTVIEILLE])
    assert peak["durationS"] > noon["durationS"]
    assert noon["durationS"] == pytest.approx(plain["durationS"])
    # A file works as well as a document.
    path = tmp_path / "speeds.csv"
    path.write_text(CSV, encoding="utf-8")
    from_file = engine.matrix_points(
        [CASINO], [FONTVIEILLE], depart_at=PEAK_UTC_MS, traffic_speeds=path
    )
    assert from_file["cells"][0]["durationS"] == pytest.approx(peak["durationS"])


def test_every_keyword_form_takes_the_time(engine: wayfarer.Engine) -> None:
    speeds = wayfarer.parse_traffic_speeds(CSV)
    timing = {"depart_at": PEAK_UTC_MS, "traffic_speeds": speeds}
    assert engine.nearest_points(CASINO, [PORT, FONTVIEILLE], **timing)["hits"]
    assert engine.trip_points([CASINO, PORT, FONTVIEILLE], **timing)["order"]
    slow = engine.isochrone_point(CASINO, [5], "wheeled", **timing)
    fast = engine.isochrone_point(CASINO, [5], "wheeled")
    assert len(slow["buckets"][0]["edgeIds"]) < len(fast["buckets"][0]["edgeIds"])
    area = [(43.738, 7.425), (43.738, 7.428), (43.736, 7.428)]
    assert engine.area_isochrone_points(area, [5], "wheeled", **timing)["buckets"]
    with pytest.raises(errors.InvalidRequestError, match="not both"):
        engine.route_points([CASINO, PORT], departure_at_ms=1, depart_at=2)


def test_leg_departures_and_utc_offsets(engine: wayfarer.Engine) -> None:
    speeds = wayfarer.parse_traffic_speeds(CSV)
    stops = [CASINO, FONTVIEILLE, CASINO]
    peak = engine.route_points(stops, depart_at="2026-12-08T08:00", traffic_speeds=speeds)
    assert "legTimes" not in peak
    waited = engine.route_points(
        stops,
        depart_at="2026-12-08T08:00",
        leg_departures=[None, "2026-12-08T12:00"],
        traffic_speeds=speeds,
    )
    first, second = waited["legTimes"]
    assert first["departureAtMs"] == engine.departure_ms("2026-12-08T08:00")
    assert second["departureAtMs"] == engine.departure_ms("2026-12-08T12:00")
    assert first["arrivalAtMs"] < second["departureAtMs"]
    assert waited["durationS"] < peak["durationS"]

    # 08:00 at UTC-5 is 14:00 in Monaco: in the band only at that offset.
    options = {"utcOffsetS": -18_000}
    assert engine.departure_ms("2026-12-08T08:00", -18_000) == engine.departure_ms(
        "2026-12-08T14:00"
    )
    elsewhere = engine.route_points(
        stops, options=options, depart_at="2026-12-08T08:00", traffic_speeds=speeds
    )
    assert elsewhere["durationS"] == peak["durationS"]
    noon = engine.route_points(stops, depart_at="2026-12-08T14:00", traffic_speeds=speeds)
    assert noon["durationS"] < peak["durationS"]


def test_time_bands_need_a_time(engine: wayfarer.Engine) -> None:
    with pytest.raises(errors.InvalidRequestError):
        engine.route_points(
            [CASINO, FONTVIEILLE], traffic_speeds=wayfarer.parse_traffic_speeds(CSV)
        )


# ---------------------------------------------------------------------------
# GeoDataFrames

geo = pytest.importorskip("wayfarer.geo")


def zones():
    import geopandas as gpd
    from shapely.geometry import LineString, box

    return gpd.GeoDataFrame(
        {
            "id": ["harbour", "corniche"],
            "speedKph": [8.0, None],
            "factor": [None, 0.5],
            "days": ["Mo-Fr", None],
            "start": ["07:00", None],
            "end": ["09:00", None],
            "profiles": [None, "wheeled;truck"],
        },
        geometry=[
            box(7.415, 43.728, 7.430, 43.740),
            LineString([(7.4275, 43.7397), (7.4210, 43.7350)]),
        ],
        crs=4326,
    )


def test_to_traffic_speeds() -> None:
    document = geo.to_traffic_speeds(zones(), name="study")
    assert document["name"] == "study"
    harbour, corniche = document["rules"]
    assert harbour["id"] == "harbour" and harbour["speedKph"] == 8.0 and "factor" not in harbour
    assert harbour["geometry"]["kind"] == "polygon"
    assert harbour["times"] == [{"start": "07:00", "end": "09:00", "days": "Mo-Fr"}]
    assert corniche["factor"] == 0.5 and "speedKph" not in corniche
    assert corniche["geometry"] == {
        "kind": "line",
        "points": [{"lat": 43.7397, "lng": 7.4275}, {"lat": 43.735, "lng": 7.421}],
        "projectionDistanceM": 20,
    }
    assert corniche["profiles"] == ["wheeled", "truck"]
    assert "times" not in corniche
    # The document is one the engine takes.
    assert wayfarer.parse_traffic_speeds(json.dumps(document)) is not None


def test_to_traffic_speeds_needs_one_speed() -> None:
    frame = zones()
    with pytest.raises(errors.InvalidRequestError, match="exactly one"):
        geo.to_traffic_speeds(frame.assign(speedKph=None, factor=None))
    # A keyword fills rows that set neither.
    document = geo.to_traffic_speeds(frame.assign(speedKph=None, factor=None), speed_kph=12)
    assert {rule["speedKph"] for rule in document["rules"]} == {12.0}


def test_geo_helpers_take_the_time(engine: wayfarer.Engine) -> None:
    import geopandas as gpd
    from shapely.geometry import Point

    points = gpd.GeoDataFrame(
        geometry=[Point(CASINO[1], CASINO[0]), Point(FONTVIEILLE[1], FONTVIEILLE[0])], crs=4326
    )
    speeds = geo.to_traffic_speeds(zones())
    peak = geo.matrix(engine, points, depart_at="2026-12-08T08:00", traffic_speeds=speeds)
    noon = geo.matrix(engine, points, depart_at="2026-12-08T12:00", traffic_speeds=speeds)
    assert peak["durationS"].sum() > noon["durationS"].sum()
    routes = geo.routes(
        engine, points.iloc[:1], points.iloc[1:], depart_at=PEAK_UTC_MS, traffic_speeds=speeds
    )
    assert routes["durationS"].iloc[0] == pytest.approx(peak["durationS"].iloc[1])
    assert len(geo.nearest(engine, points.iloc[:1], points.iloc[1:], depart_at=PEAK_UTC_MS)) == 1
    assert len(geo.isochrones(engine, points.iloc[:1], [5], depart_at=PEAK_UTC_MS)) == 1
