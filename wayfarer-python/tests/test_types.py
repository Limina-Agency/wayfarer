"""The TypedDicts in wayfarer.types against schema/ and the engine's results."""

from __future__ import annotations

import importlib.util
import typing
from pathlib import Path

import pytest
import wayfarer
from wayfarer import types

from .conftest import CASINO, FONTVIEILLE, PORT, REPO


def load_generator():
    path = Path(__file__).resolve().parents[1] / "scripts" / "generate_types.py"
    spec = importlib.util.spec_from_file_location("generate_types", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_types_match_the_schemas() -> None:
    generator = load_generator()
    expected = generator.generate(REPO / "schema")
    actual = Path(types.__file__).read_text(encoding="utf-8")
    assert actual == expected, (
        "wayfarer/types.py is stale: run python wayfarer-python/scripts/generate_types.py"
    )


def test_every_schema_has_a_type() -> None:
    generator = load_generator()
    for path in sorted((REPO / "schema").glob("*.json")):
        name = generator.pascal(path.stem)
        assert hasattr(types, name), name


def test_type_hints_resolve() -> None:
    for name in types.__all__:
        value = getattr(types, name)
        if isinstance(value, type) and issubclass(value, dict):
            typing.get_type_hints(value)


def keys(typed_dict: type) -> set[str]:
    return set(typing.get_type_hints(typed_dict))


def required(typed_dict: type) -> set[str]:
    return set(typed_dict.__required_keys__)


@pytest.mark.parametrize(
    ("typed_dict", "call"),
    [
        (types.RouteResult, lambda e: e.route_points([CASINO, PORT])),
        (types.MatrixResult, lambda e: e.matrix_points([CASINO], [PORT])),
        (types.NearestResult, lambda e: e.nearest_points(CASINO, [PORT, FONTVIEILLE])),
        (types.OptimizeTripResult, lambda e: e.trip_points([CASINO, PORT, FONTVIEILLE])),
        (types.IsochroneResult, lambda e: e.isochrone_point(CASINO, [5])),
        (types.SnapResult, lambda e: e.snap_point(CASINO)),
        (types.MapMatchResult, lambda e: e.match_points([CASINO, (43.7395, 7.4273)])),
        (
            types.ScenarioWorkflowResult,
            lambda e: e.scenario_nearest_points([CASINO, PORT], [FONTVIEILLE]),
        ),
        (
            types.CriticalityWorkflowResult,
            lambda e: e.criticality_points([CASINO, PORT], [FONTVIEILLE], kinds=["tunnel"]),
        ),
    ],
)
def test_results_fit_their_types(engine: wayfarer.Engine, typed_dict: type, call) -> None:
    result = call(engine)
    assert set(result) <= keys(typed_dict)
    assert required(typed_dict) <= set(result)


def test_compile_result_fits_its_type(compiled: dict) -> None:
    result = {k: v for k, v in compiled.items() if k != "progress"}
    assert set(result) <= keys(types.CompileResult)
    assert set(compiled["progress"][0]) <= keys(types.CompileProgress)


def test_requests_are_typed() -> None:
    request: types.RouteRequest = {
        "locations": [{"point": {"lat": CASINO[0], "lng": CASINO[1]}}],
        "profile": "wheeled",
    }
    assert required(types.RouteRequest) == {"locations", "profile"}
    assert request["profile"] in typing.get_args(types.MobilityProfile)
