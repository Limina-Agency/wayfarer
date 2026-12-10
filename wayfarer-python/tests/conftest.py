"""Compiles fixtures/monaco.osm.pbf once per test session with
`wayfarer.compile`, into a temporary directory, and opens it."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
import wayfarer

REPO = Path(__file__).resolve().parents[2]
MONACO_PBF = REPO / "fixtures" / "monaco.osm.pbf"
MONACO_INFO = REPO / "fixtures" / "monaco-info.json"

# Points in Monaco (lat, lng), as scripts/check.sh routes them.
CASINO = (43.7397, 7.4275)
PORT = (43.7350, 7.4210)
FONTVIEILLE = (43.7290, 7.4160)
# In the sea, far from any road.
OFFSHORE = (43.70, 7.50)


@pytest.fixture(scope="session")
def compiled(tmp_path_factory: pytest.TempPathFactory) -> dict:
    """The compile result, with its progress reports under `"progress"`."""
    out = tmp_path_factory.mktemp("monaco") / "monaco.mrt"
    reports: list[dict] = []
    result = wayfarer.compile(
        MONACO_PBF, out, country="MC", graph_id="monaco", progress=reports.append
    )
    return {**result, "progress": reports}


@pytest.fixture(scope="session")
def package(compiled: dict) -> Path:
    return Path(compiled["package"])


@pytest.fixture(scope="session")
def engine(package: Path) -> wayfarer.Engine:
    return wayfarer.Engine(package)


@pytest.fixture(scope="session")
def monaco_info() -> dict:
    return json.loads(MONACO_INFO.read_text(encoding="utf-8"))


#: The box the terrain tests compile (min_lng, min_lat, max_lng, max_lat).
TERRAIN_BBOX = (7.40, 43.72, 7.44, 43.75)


@pytest.fixture(scope="session")
def terrain(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """A terrain file over Monaco from a synthetic 1″ DEM (rolling hills,
    20 to 120 m) and the Monaco extract, by `wayfarer.compile_terrain`."""
    import math

    from .dem import write_dem

    folder = tmp_path_factory.mktemp("terrain")
    dem = folder / "dem.tif"
    write_dem(
        dem,
        7.39,
        43.76,
        216,
        180,
        1 / 3600,
        lambda r, c: 70 + 30 * math.sin(r / 20) + 20 * math.cos(c / 25),
    )
    out = folder / "monaco.wtr"
    wayfarer.compile_terrain(dem, out, TERRAIN_BBOX, osm=MONACO_PBF)
    return out
