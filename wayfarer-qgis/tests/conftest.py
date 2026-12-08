"""Test setup: a headless QGIS with Processing and the Wayfarer provider.

Run from wayfarer-qgis/ with the system Python that has QGIS:

    WAYFARER_LIBRARY=../target/release/libwayfarer_ffi.so \
        QT_QPA_PLATFORM=offscreen python3 -m pytest tests

The native tests need only the library. The Processing tests compile the
Monaco fixture to a temporary package once per run (about a second); set
WAYFARER_TEST_PACKAGE to use another package and WAYFARER_TEST_POINTS to a
JSON list of [lat, lng] points inside it.
"""

import json
import os
import sys

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
REPO = os.path.dirname(ROOT)
sys.path.insert(0, ROOT)

# Keeps a Python reference to the registered provider, which the registry
# owns but Python would otherwise collect.
PROVIDERS = []

MONACO_PBF = os.path.join(REPO, "fixtures", "monaco.osm.pbf")
# Points on Monaco's roads: Place du Casino, Port Hercule, Fontvieille,
# the Princess Grace hospital, Moneghetti.
MONACO_POINTS = [
    (43.73906, 7.42768),
    (43.73470, 7.42110),
    (43.72960, 7.41630),
    (43.73176, 7.41361),
    (43.73700, 7.41750),
]


def qgis_available():
    import importlib

    try:
        importlib.import_module("qgis.core")
    except Exception:
        return False
    return True


@pytest.fixture(scope="session")
def library():
    from wayfarer_routing import native

    try:
        return native.load()
    except native.LibraryNotFound as error:
        pytest.skip(str(error))


@pytest.fixture(scope="session")
def package_path(library, tmp_path_factory):
    configured = os.environ.get("WAYFARER_TEST_PACKAGE")
    if configured:
        return configured
    if not library.has_compiler:
        pytest.skip("the library has no compiler and WAYFARER_TEST_PACKAGE is not set")
    out = str(tmp_path_factory.mktemp("pkg") / "monaco.mrt")
    job = library.compile_start(
        {
            "input": MONACO_PBF,
            "output": out,
            "graphId": "monaco",
            "country": "MC",
            "profiles": ["wheeled", "on_foot", "bicycle"],
            "attributeGroups": ["bicycle"],
        }
    )
    job.wait()
    return out


@pytest.fixture(scope="session")
def points():
    configured = os.environ.get("WAYFARER_TEST_POINTS")
    if configured:
        return [tuple(p) for p in json.loads(configured)]
    return MONACO_POINTS


@pytest.fixture(scope="session")
def qgis_app():
    if not qgis_available():
        pytest.skip("QGIS Python bindings are not installed")
    os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
    from qgis.core import QgsApplication

    for path in ("/usr/share/qgis/python/plugins", "/usr/lib/qgis/python/plugins"):
        if os.path.isdir(path) and path not in sys.path:
            sys.path.append(path)
    app = QgsApplication([], False)
    app.initQgis()
    from processing.core.Processing import Processing

    Processing.initialize()
    from wayfarer_routing.processing.provider import WayfarerProvider

    PROVIDERS.append(WayfarerProvider())
    QgsApplication.processingRegistry().addProvider(PROVIDERS[-1])
    yield app
    if QgsApplication.processingRegistry().providerById("wayfarer") is not None:
        QgsApplication.processingRegistry().removeProvider("wayfarer")


def point_layer(points, name="points", crs="EPSG:4326", fields=None):
    """A memory point layer; points are (lat, lng) or (lat, lng, {attrs})."""
    from qgis.core import QgsFeature, QgsField, QgsGeometry, QgsPointXY, QgsVectorLayer
    from qgis.PyQt.QtCore import QVariant

    layer = QgsVectorLayer("Point?crs={}".format(crs), name, "memory")
    names = fields or [("name", QVariant.String)]
    layer.dataProvider().addAttributes([QgsField(n, t) for n, t in names])
    layer.updateFields()
    features = []
    for index, point in enumerate(points):
        feature = QgsFeature(layer.fields())
        attrs = point[2] if len(point) > 2 else {"name": "p{}".format(index)}
        for key, value in attrs.items():
            feature[key] = value
        feature.setGeometry(QgsGeometry.fromPointXY(QgsPointXY(point[1], point[0])))
        features.append(feature)
    layer.dataProvider().addFeatures(features)
    return layer


def polygon_layer(rings, name="areas", fields=None, values=None):
    """A memory polygon layer from rings of (lat, lng)."""
    from qgis.core import QgsFeature, QgsField, QgsGeometry, QgsPointXY, QgsVectorLayer

    layer = QgsVectorLayer("Polygon?crs=EPSG:4326", name, "memory")
    if fields:
        layer.dataProvider().addAttributes([QgsField(n, t) for n, t in fields])
        layer.updateFields()
    features = []
    for index, ring in enumerate(rings):
        feature = QgsFeature(layer.fields())
        if values:
            for key, value in values[index].items():
                feature[key] = value
        feature.setGeometry(QgsGeometry.fromPolygonXY([[QgsPointXY(lng, lat) for lat, lng in ring]]))
        features.append(feature)
    layer.dataProvider().addFeatures(features)
    return layer
