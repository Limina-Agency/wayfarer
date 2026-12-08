"""wayfarer.geo, skipped without the `geo` extra."""

from __future__ import annotations

import math

import pytest

gpd = pytest.importorskip("geopandas")
shapely = pytest.importorskip("shapely")
pd = pytest.importorskip("pandas")

import wayfarer  # noqa: E402
import wayfarer.geo as wg  # noqa: E402

from .conftest import CASINO, FONTVIEILLE, OFFSHORE, PORT  # noqa: E402


def frame(points, **columns):
    return gpd.GeoDataFrame(
        columns,
        geometry=[shapely.Point(lng, lat) for lat, lng in points],
        crs="EPSG:4326",
    )


@pytest.fixture
def places():
    return frame([CASINO, PORT, FONTVIEILLE], name=["casino", "port", "fontvieille"])


def test_isochrones_keep_the_input_columns(engine, places) -> None:
    result = wg.isochrones(engine, places, minutes=[10, 5], profile="on_foot")
    assert isinstance(result, gpd.GeoDataFrame)
    assert result.crs.to_epsg() == 4326
    assert list(result.columns) == ["name", "minutes", "geometry"]
    assert list(result["name"]) == [
        "casino",
        "casino",
        "port",
        "port",
        "fontvieille",
        "fontvieille",
    ]
    assert list(result["minutes"]) == [5.0, 10.0] * 3
    assert set(result.geom_type) == {"MultiPolygon"}
    small, large = result.geometry.iloc[0], result.geometry.iloc[1]
    assert large.area > small.area
    assert large.contains(shapely.Point(CASINO[1], CASINO[0]))


def test_isochrones_reproject_other_crs(engine, places) -> None:
    projected = wg.isochrones(engine, places.to_crs("EPSG:3857"), minutes=[5])
    direct = wg.isochrones(engine, places, minutes=[5])
    assert projected.crs.to_epsg() == 4326
    for a, b in zip(projected.geometry, direct.geometry):
        assert a.symmetric_difference(b).area < 0.05 * b.area


def test_isochrones_from_areas_and_distances(engine) -> None:
    park = shapely.Point(CASINO[1], CASINO[0]).buffer(0.0008)
    areas = gpd.GeoDataFrame({"site": ["park"]}, geometry=[park], crs=4326)
    result = wg.isochrones(engine, areas, minutes=[5], distances_m=[300])
    assert list(result.columns) == ["site", "minutes", "distanceM", "geometry"]
    assert result["minutes"].iloc[0] == 5.0 and math.isnan(result["distanceM"].iloc[0])
    assert result["distanceM"].iloc[1] == 300.0 and math.isnan(result["minutes"].iloc[1])


def test_isochrones_errors(engine) -> None:
    offshore = frame([CASINO, OFFSHORE], id=[1, 2])
    with pytest.raises(wayfarer.RouteError):
        wg.isochrones(engine, offshore, minutes=[5])
    result = wg.isochrones(engine, offshore, minutes=[5], errors="ignore")
    assert result["error"].isna().tolist() == [True, False]
    assert result["error"].iloc[1] == "no_candidate"
    assert result.geometry.iloc[1] is None
    with pytest.raises(TypeError):
        wg.isochrones(engine, [CASINO], minutes=[5])


def test_matrix_long_format(engine, places) -> None:
    hospitals = frame([FONTVIEILLE, OFFSHORE], hospital=["h1", "h2"])
    result = wg.matrix(engine, places, hospitals, origin_id="name", destination_id="hospital")
    assert list(result.columns) == ["originId", "destinationId", "durationS", "distanceM"]
    assert len(result) == 6
    assert list(result["originId"]) == [
        "casino",
        "casino",
        "port",
        "port",
        "fontvieille",
        "fontvieille",
    ]
    row = result[(result.originId == "fontvieille") & (result.destinationId == "h1")].iloc[0]
    assert row.durationS == 0
    assert result[result.destinationId == "h2"]["durationS"].isna().all()
    expected = engine.matrix_points([CASINO], [FONTVIEILLE])["cells"][0]["durationS"]
    assert result["durationS"].iloc[0] == pytest.approx(expected)


def test_matrix_defaults_to_index_and_square(engine, places) -> None:
    result = wg.matrix(engine, places.set_index("name"))
    assert len(result) == 9
    assert set(result["originId"]) == {"casino", "port", "fontvieille"}


def test_matrix_splits_beyond_the_cell_limit(engine, monkeypatch, places) -> None:
    monkeypatch.setattr(wg, "MAX_MATRIX_CELLS", 2)
    split = wg.matrix(engine, places)
    monkeypatch.undo()
    whole = wg.matrix(engine, places)
    pd.testing.assert_frame_equal(split, whole)


def test_nearest(engine, places) -> None:
    facilities = frame([FONTVIEILLE, PORT, OFFSHORE], fid=["f", "p", "o"])
    result = wg.nearest(engine, places, facilities, k=2, source_id="name", facility_id="fid")
    assert list(result.columns) == [
        "sourceId",
        "facilityId",
        "rank",
        "durationS",
        "distanceM",
        "cost",
    ]
    casino = result[result.sourceId == "casino"]
    assert list(casino["rank"]) == [1, 2]
    assert list(casino["facilityId"]) == ["p", "f"]
    assert (result.groupby("sourceId")["cost"].apply(lambda s: s.is_monotonic_increasing)).all()


def test_nearest_merges_chunks(engine, monkeypatch, places) -> None:
    facilities = frame([FONTVIEILLE, PORT, CASINO], fid=["f", "p", "c"])
    whole = wg.nearest(engine, places, facilities, k=2)
    monkeypatch.setattr(wg, "MAX_NEAREST_TARGETS", 1)
    split = wg.nearest(engine, places, facilities, k=2)
    pd.testing.assert_frame_equal(split, whole)


def test_nearest_errors(engine, places) -> None:
    sources = frame([OFFSHORE, CASINO], id=["sea", "casino"])
    with pytest.raises(wayfarer.RouteError):
        wg.nearest(engine, sources, places)
    result = wg.nearest(engine, sources, places, errors="ignore")
    assert list(result["sourceId"]) == [1]


def test_routes(engine, places) -> None:
    origins = places
    destinations = frame([FONTVIEILLE, CASINO, OFFSHORE], name=["a", "b", "c"])
    with pytest.raises(wayfarer.RouteError):
        wg.routes(engine, origins, destinations)
    result = wg.routes(
        engine, origins, destinations, origin_id="name", destination_id="name", errors="ignore"
    )
    assert list(result.columns) == [
        "originId",
        "destinationId",
        "distanceM",
        "durationS",
        "cost",
        "error",
        "geometry",
    ]
    assert result["error"].isna().tolist() == [True, True, False]
    assert result["error"].iloc[2] == "no_candidate"
    assert result.geom_type.iloc[0] == "LineString"
    assert result.geometry.iloc[0].length > 0
    direct = engine.route_points([CASINO, FONTVIEILLE])
    assert result["distanceM"].iloc[0] == pytest.approx(direct["distanceM"])
    with pytest.raises(wayfarer.InvalidRequestError):
        wg.routes(engine, origins, destinations.iloc[:1])


def test_match_points_and_lines(engine) -> None:
    route = engine.route_points([CASINO, PORT])
    trace = route["geometry"][:: max(1, len(route["geometry"]) // 10)]
    samples = gpd.GeoDataFrame(
        {
            "vehicle": ["a"] * len(trace),
            "time": pd.date_range("2026-01-01", periods=len(trace), freq="5s", tz="UTC"),
            "accuracy": [5.0] * len(trace),
        },
        geometry=[shapely.Point(p["lng"], p["lat"]) for p in trace],
        crs=4326,
    )
    by_points = wg.match(
        engine, samples, track_id="vehicle", time_column="time", accuracy_column="accuracy"
    )
    assert list(by_points["trackId"].unique()) == ["a"]
    assert by_points.geom_type.iloc[0] == "LineString"
    assert by_points["distanceM"].sum() > 100
    line = shapely.LineString([(p["lng"], p["lat"]) for p in trace])
    tracks = gpd.GeoDataFrame({"vehicle": ["a"]}, geometry=[line], crs=4326).to_crs(3857)
    by_line = wg.match(engine, tracks)
    assert by_line["distanceM"].sum() == pytest.approx(by_points["distanceM"].sum(), rel=0.2)


def test_batches_stop_on_cancel(engine, places) -> None:
    token = wayfarer.CancelToken()
    token.cancel()
    with pytest.raises(wayfarer.CancelledError):
        wg.isochrones(engine, places, minutes=[5], cancel=token)
    with pytest.raises(wayfarer.CancelledError):
        wg.matrix(engine, places, cancel=token)
