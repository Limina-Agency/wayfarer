"""Hazard scenarios and criticality scans through the engine: a closure on
the path from the casino to Fontvieille, compared with the plain requests
the scenario stands for, and a scan that ranks a road on that path."""

from __future__ import annotations

import pytest
import wayfarer
from wayfarer import errors

from .conftest import CASINO, FONTVIEILLE, OFFSHORE, PORT

STATUSES = {"unchanged", "slower", "faster", "cut_off", "reconnected", "unreachable"}


def square(lat: float, lng: float, half_side_deg: float) -> list[dict[str, float]]:
    return [
        {"lat": lat - half_side_deg, "lng": lng - half_side_deg},
        {"lat": lat - half_side_deg, "lng": lng + half_side_deg},
        {"lat": lat + half_side_deg, "lng": lng + half_side_deg},
        {"lat": lat + half_side_deg, "lng": lng - half_side_deg},
    ]


@pytest.fixture(scope="module")
def flood(engine: wayfarer.Engine) -> list[dict]:
    """A small closed square on the middle of the route from the casino to
    Fontvieille."""
    route = engine.route_points([CASINO, FONTVIEILLE], geometry_format="geojson")
    coordinates = route["geojson"]["coordinates"]
    lng, lat = coordinates[len(coordinates) // 2]
    return [
        {
            "geometryKind": "polygon",
            "points": square(lat, lng, 0.0002),
            "policy": "no_go",
            "projectionDistanceM": 1,
        }
    ]


@pytest.fixture(scope="module")
def used_edge(engine: wayfarer.Engine) -> int:
    """An edge in the middle of the path from the casino to Fontvieille."""
    cell = engine.matrix_points([CASINO], [FONTVIEILLE])["cells"][0]
    return cell["edgeIds"][len(cell["edgeIds"]) // 2]


def test_matrix_scenario_equals_the_plain_matrices(engine: wayfarer.Engine, flood) -> None:
    points = [CASINO, PORT, FONTVIEILLE]
    result = engine.scenario_matrix_points(points, None, flood)
    assert result["apiVersion"] == 1
    assert result["kind"] == "matrix"
    assert result["overlayCount"] == 1
    assert result["overlayEdgeCount"] > 0
    assert result["overlaySets"] == []
    matrix = result["matrix"]
    assert len(matrix["cells"]) == 9
    summary = matrix["summary"]
    counts = sum(summary[f"{status}Count"] for status in ("unchanged", "slower", "faster"))
    counts += summary["cutOffCount"] + summary["reconnectedCount"] + summary["unreachableCount"]
    assert counts == 9
    cut = next(c for c in matrix["cells"] if (c["sourceIndex"], c["targetIndex"]) == (0, 2))
    assert cut["status"] in {"slower", "cut_off"}

    # Before is the plain matrix, after the plain matrix with the closure.
    before = engine.matrix_points(points)
    after = engine.matrix_points(points, overlays=flood)
    for cell, b, a in zip(matrix["cells"], before["cells"], after["cells"]):
        assert cell["status"] in STATUSES
        assert cell["before"].get("durationS") == pytest.approx(b.get("durationS"))
        assert cell["after"].get("durationS") == pytest.approx(a.get("durationS"))


def test_nearest_scenario(engine: wayfarer.Engine, flood) -> None:
    result = engine.scenario_nearest_points([CASINO, PORT], [FONTVIEILLE], flood)
    assert result["kind"] == "nearest"
    nearest = result["nearest"]
    assert nearest["summary"]["placeCount"] == 2
    casino = next(p for p in nearest["places"] if p["placeIndex"] == 0)
    assert casino["status"] in {"slower", "cut_off"}
    plain = engine.nearest_points(CASINO, [FONTVIEILLE])["hits"][0]
    assert casino["before"][0]["durationS"] == pytest.approx(plain["durationS"])
    if casino["status"] == "slower":
        assert casino["extraS"] >= 1.0

    # Only the changed places, but the summary still counts every one.
    changed = engine.scenario_nearest_points(
        [CASINO, FONTVIEILLE], [FONTVIEILLE], flood, only_changed=True
    )["nearest"]
    assert changed["summary"]["placeCount"] == 2
    assert {p["placeIndex"] for p in changed["places"]} == {0}


def test_scenario_without_overlays_changes_nothing(engine: wayfarer.Engine) -> None:
    result = engine.scenario_matrix_points([CASINO, PORT], [FONTVIEILLE])
    assert result["overlayCount"] == 0
    assert {cell["status"] for cell in result["matrix"]["cells"]} == {"unchanged"}


def test_isochrone_scenario_loses_the_closed_roads(engine: wayfarer.Engine, flood) -> None:
    result = engine.scenario_isochrone_point(
        CASINO, flood, minutes=[10], points_of_interest=[PORT, FONTVIEILLE]
    )
    isochrone = result["isochrone"]
    (contour,) = isochrone["contours"]
    assert contour["lostEdgeCount"] > 0
    assert contour["areaLostM2"] > 0
    assert contour["areaBeforeM2"] - contour["areaLostM2"] + contour["areaGainedM2"] == (
        pytest.approx(contour["areaAfterM2"], rel=0.05)
    )
    assert contour["lostPolygon"]["type"] == "MultiPolygon"
    assert len(isochrone["pointsOfInterest"]) == 2
    with pytest.raises(errors.InvalidRequestError):
        engine.scenario_isochrone_point(CASINO, flood)


def test_scenario_takes_the_full_request_and_overlay_sets(
    engine: wayfarer.Engine, flood, package
) -> None:
    casino = {"lat": CASINO[0], "lng": CASINO[1]}
    fontvieille = {"lat": FONTVIEILLE[0], "lng": FONTVIEILLE[1]}
    dataset_hash = engine.info()["datasetHash"]
    overlay_set = {
        "format": "wayfarer-overlay-set",
        "formatVersion": 1,
        "setId": "test-flood",
        "version": 1,
        "package": {"datasetHash": dataset_hash},
        "items": [
            {
                "itemId": "flood",
                "version": 1,
                "kind": "block",
                "geometry": {
                    "kind": "polygon",
                    "projectionDistanceM": 1,
                    "points": [[p["lat"], p["lng"]] for p in flood[0]["points"]],
                },
            }
        ],
    }
    request = {
        "base": {"matrix": {"sources": [casino], "targets": [fontvieille], "profile": "wheeled"}},
        "overlaySets": [overlay_set],
    }
    by_set = engine.scenario(request)
    (binding,) = by_set["overlaySets"]
    assert binding["setId"] == "test-flood"
    by_overlay = engine.scenario_matrix_points([CASINO], [FONTVIEILLE], flood)
    assert by_set["matrix"]["cells"][0]["status"] == by_overlay["matrix"]["cells"][0]["status"]
    # JSON text too.
    import json

    assert engine.scenario(json.dumps(request))["kind"] == "matrix"


def test_scenario_errors(engine: wayfarer.Engine, flood) -> None:
    with pytest.raises(errors.InvalidRequestError):
        engine.scenario({"base": {}})
    with pytest.raises(errors.InvalidRequestError):
        engine.scenario_matrix_points([CASINO], [PORT], flood, min_change_s=-1)
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.scenario(
            {
                "base": {"matrix": {"sources": [], "targets": [], "profile": "wheeled"}},
                "overlaySets": [{"format": "wayfarer-overlay-set", "formatVersion": 1}] * 17,
            }
        )
    assert raised.value.code in {"request_too_large", "invalid_argument", "invalid_request"}
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.scenario_matrix_points(
            [CASINO],
            [PORT],
            overlay_sets=[{"format": "nope", "formatVersion": 1, "setId": "x", "version": 1}],
        )
    assert raised.value.code == "invalid_overlay_set"
    token = wayfarer.CancelToken()
    token.cancel()
    with pytest.raises(errors.CancelledError):
        engine.scenario_matrix_points([CASINO], [FONTVIEILLE], flood, cancel=token)
    with pytest.raises(errors.DeadlineExceededError):
        engine.scenario_matrix_points([CASINO], [FONTVIEILLE], flood, timeout=0)


def test_scenario_and_criticality_warnings(engine: wayfarer.Engine) -> None:
    # Found beside the overlay sets, in the scenario's own fields and in the
    # base query.
    with pytest.warns(errors.WayfarerWarning):
        result = engine.scenario_matrix_points(
            [CASINO], [PORT], colour="red", overlaySets=[], options={"hue": 1}
        )
    paths = {(w["code"], w["path"]) for w in result["warnings"]}
    assert paths == {("unknown_key", "colour"), ("unknown_key", "base.matrix.options.hue")}
    with pytest.warns(errors.WayfarerWarning, match="colour"):
        scan = engine.criticality_points([CASINO], [PORT], edges=[], kinds=["bridge"], colour=1)
    assert [(w["code"], w["path"]) for w in scan["warnings"]] == [("unknown_key", "colour")]
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.scenario_matrix_points([CASINO], [PORT], apiVersion=2)
    assert raised.value.code == "unsupported_api_version"


def test_criticality_ranks_a_used_road_first(engine: wayfarer.Engine, used_edge: int) -> None:
    result = engine.criticality_points(
        origins=[CASINO], destinations=[FONTVIEILLE], edges=[used_edge]
    )
    assert result["mode"] == "matrix"
    assert result["complete"] is True
    assert result["candidateCount"] == 1
    (top,) = result["candidates"]
    assert top["rank"] == 1
    assert top["source"] == "edge"
    assert used_edge in top["edgeIds"]
    assert top["affectedPairCount"] == 1
    assert top["cutOffPairCount"] + top["changedPairCount"] >= 1
    assert top["geometry"]


def test_criticality_finds_bridges_and_tunnels(engine: wayfarer.Engine, used_edge: int) -> None:
    result = engine.criticality_points(
        [CASINO, PORT],
        [FONTVIEILLE],
        kinds=["bridge", "tunnel"],
        edges=[used_edge],
        limit=3,
        rank_by="total_extra_time",
    )
    assert result["mode"] == "nearest"
    assert result["candidateCount"] > 1
    assert len(result["candidates"]) == 3
    assert [c["rank"] for c in result["candidates"]] == [1, 2, 3]
    extra = [c["totalExtraS"] for c in result["candidates"]]
    assert extra == sorted(extra, reverse=True)
    assert {c["source"] for c in result["candidates"]} <= {"edge", "bridge", "tunnel"}
    # With no candidates given: the bridges around the trips.
    default = engine.criticality_points([CASINO, PORT], [FONTVIEILLE], limit=1)
    assert default["candidateCount"] > 0
    assert all(c["source"] == "bridge" for c in default["candidates"])
    # A box given as (min_lng, min_lat, max_lng, max_lat) far from Monaco.
    empty = engine.criticality_points([CASINO], [FONTVIEILLE], bbox=(7.0, 43.0, 7.01, 43.01))
    assert empty["candidateCount"] == 0


def test_criticality_stops_with_a_partial_result(engine: wayfarer.Engine) -> None:
    token = wayfarer.CancelToken()
    token.cancel()
    # A cancelled token stops the baseline, which fails.
    with pytest.raises(errors.CancelledError):
        engine.criticality_points([CASINO, PORT], [FONTVIEILLE], cancel=token)

    # Many candidates, each searching every pair again: a budget that lets
    # the baseline finish stops the scan part way, with what it evaluated.
    edges = sorted(
        engine.project(
            {
                "geometryKind": "point",
                "points": [{"lat": PORT[0], "lng": PORT[1]}],
                "projectionDistanceM": 2000,
            }
        )["edgeIds"]
    )[:1000]
    assert len(edges) >= 200
    points = [CASINO, PORT, FONTVIEILLE, (43.7380, 7.4240), (43.7310, 7.4200)]

    def scan(**stop: float) -> dict:
        return engine.criticality_points(
            origins=points,
            destinations=points,
            edges=edges,
            max_candidates=len(edges),
            skipUnaffectedPairs=False,
            includeGeometry=False,
            **stop,
        )

    for keyword, stopped in (("time_budget_s", "time_budget"), ("timeout", "deadline_exceeded")):
        budget = 0.001
        while True:
            try:
                result = scan(**{keyword: budget})
            except errors.CancelledError:
                # The baseline did not finish: try a longer budget.
                budget *= 2
                assert budget < 60, "the baseline never finished"
                continue
            assert not result["complete"], f"finished within {budget} s"
            assert result["stopped"] == stopped
            assert result["candidateCount"] == len(edges)
            assert result["evaluatedCandidateCount"] < len(edges)
            assert result["evaluatedCandidateCount"] + len(
                result["unevaluatedCandidateIndexes"]
            ) == len(edges)
            break


def test_criticality_errors(engine: wayfarer.Engine, used_edge: int) -> None:
    with pytest.raises(errors.InvalidRequestError):
        engine.criticality_points([CASINO], [PORT], origins=[CASINO], destinations=[PORT])
    with pytest.raises(errors.InvalidRequestError):
        engine.criticality({"places": [], "profile": "wheeled", "candidates": {}})
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.criticality_points([CASINO], [PORT], edges=[used_edge] * 3, max_candidates=2)
    assert raised.value.code == "request_too_large"
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.criticality_points(
            [CASINO], [PORT], max_candidates=wayfarer.MAX_CRITICALITY_CANDIDATES + 1
        )
    assert raised.value.code == "request_too_large"
    # A place off the road network is a trip that is never reachable.
    offshore = engine.criticality_points([OFFSHORE], [PORT], edges=[used_edge])
    assert offshore["reachablePairCount"] == 0
