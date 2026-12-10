"""The plugin's GUI parts with a mocked QGIS interface: loading and
unloading the plugin, and the routing panel computing a route and a
service area from points."""

import time

import pytest


class FakeIface:
    """The parts of QgisInterface the plugin calls, with a real canvas."""

    def __init__(self):
        from qgis.gui import QgsMapCanvas
        from qgis.PyQt.QtWidgets import QMainWindow

        self.window = QMainWindow()
        self.canvas = QgsMapCanvas(self.window)
        self.canvas.resize(800, 600)
        self.menus = {}

    def mainWindow(self):  # noqa: N802
        return self.window

    def mapCanvas(self):  # noqa: N802
        return self.canvas

    def addToolBar(self, name):  # noqa: N802
        return self.window.addToolBar(name)

    def addPluginToMenu(self, menu, action):  # noqa: N802
        self.menus.setdefault(menu, []).append(action)

    def removePluginMenu(self, menu, action):  # noqa: N802
        self.menus.get(menu, []).remove(action)

    def addDockWidget(self, area, dock):  # noqa: N802
        self.window.addDockWidget(area, dock)

    def removeDockWidget(self, dock):  # noqa: N802
        self.window.removeDockWidget(dock)


@pytest.fixture(scope="module")
def iface(qgis_app):
    return FakeIface()


def wait_for(condition, timeout=20.0):
    from qgis.core import QgsApplication

    end = time.time() + timeout
    while time.time() < end:
        QgsApplication.processEvents()
        if condition():
            return True
        time.sleep(0.02)
    return False


def test_plugin_loads_and_unloads(iface):
    from qgis.core import QgsApplication

    from wayfarer_routing import classFactory

    registry = QgsApplication.processingRegistry()
    if registry.providerById("wayfarer") is not None:
        registry.removeProvider("wayfarer")
    plugin = classFactory(iface)
    plugin.initGui()
    assert registry.providerById("wayfarer") is not None
    plugin.toggle_dock(True)
    assert plugin.dock is not None
    texts = [action.text() for action in iface.menus["&Wayfarer"]]
    assert len(texts) == 5
    assert any("edited road layers" in text for text in texts)
    assert any("OSM extract" in text for text in texts)
    plugin.unload()
    assert registry.providerById("wayfarer") is None
    assert iface.menus["&Wayfarer"] == []
    # Put the test session's provider back for the other modules.
    from conftest import PROVIDERS
    from wayfarer_routing.processing.provider import WayfarerProvider

    PROVIDERS.append(WayfarerProvider())
    registry.addProvider(PROVIDERS[-1])


def test_route_dock_route_and_service_area(iface, package_path, points):
    from qgis.core import QgsCoordinateReferenceSystem, QgsPointXY, QgsProject

    from wayfarer_routing.gui.route_dock import AREA_LAYER, ROUTE_LAYER, RouteDock

    iface.mapCanvas().setDestinationCrs(QgsCoordinateReferenceSystem("EPSG:4326"))
    dock = RouteDock(iface)
    dock.package.setFilePath(package_path)
    dock.alternatives.setValue(1)
    for lat, lng in (points[0], points[2]):
        dock.add_point(QgsPointXY(lng, lat))
    assert wait_for(lambda: dock.task is None and dock.last_result is not None)
    kind, result = dock.last_result
    assert kind == "route" and result["distanceM"] > 0
    route_layer = QgsProject.instance().mapLayersByName(ROUTE_LAYER)[0]
    assert route_layer.featureCount() >= 1
    assert dock.instructions.count() >= 2
    assert "km" in dock.summary.text() or " m" in dock.summary.text()

    dock.keep()
    assert any(layer.name().startswith(ROUTE_LAYER + " ") for layer in QgsProject.instance().mapLayers().values())

    dock.mode.setCurrentIndex(1)
    dock.contours.setText("2, 4")
    dock.last_result = None
    dock.recompute()
    assert wait_for(lambda: dock.task is None and dock.last_result is not None)
    kind, result = dock.last_result
    assert kind == "isochrone"
    area_layer = QgsProject.instance().mapLayersByName(AREA_LAYER)[0]
    assert area_layer.featureCount() == 2

    dock.clear()
    assert route_layer.featureCount() == 0 and not dock.points
    dock.shutdown()


def test_route_dock_reports_failures(iface, package_path):
    from qgis.core import QgsPointXY

    from wayfarer_routing.gui.route_dock import RouteDock

    dock = RouteDock(iface)
    dock.package.setFilePath(package_path)
    dock.add_point(QgsPointXY(10.0, 10.0))
    dock.add_point(QgsPointXY(10.1, 10.1))
    assert wait_for(lambda: dock.task is None)
    assert "No result" in dock.summary.text()
    dock.shutdown()


def test_route_dock_directions_follow_qgis_locale(iface, package_path, points, library):
    if not library.versions.get("guidanceLanguages"):
        pytest.skip("library without guidance languages")
    from qgis.core import QgsPointXY, QgsSettings

    from wayfarer_routing.gui.route_dock import RouteDock

    settings = QgsSettings()
    old = settings.value("locale/userLocale", "")
    settings.setValue("locale/userLocale", "pl_PL")
    try:
        dock = RouteDock(iface)
        dock.package.setFilePath(package_path)
        for lat, lng in (points[0], points[2]):
            dock.add_point(QgsPointXY(lng, lat))
        assert wait_for(lambda: dock.task is None and dock.last_result is not None)
        _, result = dock.last_result
        first = result["maneuvers"][0]["instruction"]
        assert first and not first.startswith("Start on")
        dock.shutdown()
    finally:
        settings.setValue("locale/userLocale", old)


def test_compile_dialog_starts_from_the_selected_layers(iface):
    from qgis.core import QgsVectorLayer

    from wayfarer_routing.plugin import COMPILE_FROM_EXTRACT, COMPILE_FROM_LAYERS, compile_dialog_parameters

    lines = QgsVectorLayer("LineString?crs=EPSG:4326", "roads", "memory")
    squares = QgsVectorLayer("Polygon?crs=EPSG:4326", "squares", "memory")
    gates = QgsVectorLayer("Point?crs=EPSG:4326", "gates", "memory")
    params = compile_dialog_parameters(COMPILE_FROM_LAYERS, [gates, lines, squares])
    assert params == {"ROADS": [lines, squares], "NODES": gates}
    assert compile_dialog_parameters(COMPILE_FROM_EXTRACT, [lines]) == {}



def test_route_dock_traffic_speeds_at_a_departure_time(iface, package_path, points):
    from qgis.core import QgsFeature, QgsField, QgsPointXY, QgsProject, QgsVectorLayer
    from qgis.PyQt.QtCore import QDateTime, Qt, QVariant

    from wayfarer_routing.gui.route_dock import RouteDock

    rules = QgsVectorLayer("None", "peak", "memory")
    rules.dataProvider().addAttributes(
        [QgsField(name, QVariant.String) for name in ("road_class", "factor", "days", "start", "end")]
    )
    rules.updateFields()
    feature = QgsFeature(rules.fields())
    every_class = "motorway;primary;secondary;tertiary;residential;other"
    feature.setAttributes([every_class, "0.5", "Mo-Fr", "07:00", "09:30"])
    rules.dataProvider().addFeatures([feature])
    QgsProject.instance().addMapLayer(rules)

    dock = RouteDock(iface)
    dock.package.setFilePath(package_path)
    for lat, lng in (points[0], points[2]):
        dock.add_point(QgsPointXY(lng, lat))
    assert wait_for(lambda: dock.task is None and dock.last_result is not None)
    free = dock.last_result[1]["durationS"]

    dock.depart_at.setDateTime(QDateTime.fromString("2026-12-07T07:00:00Z", Qt.ISODate))
    dock.depart_on.setChecked(True)
    dock.traffic.setLayer(rules)
    kind, request = dock.build_request()
    assert request["departureAtMs"] == 1796626800000
    assert request["trafficSpeeds"]["rules"][0]["times"][0]["days"] == "Mo-Fr"
    dock.last_result = None
    dock.recompute()
    assert wait_for(lambda: dock.task is None and dock.last_result is not None), dock.summary.text()
    assert dock.last_result[1]["durationS"] > free * 1.5
    dock.shutdown()
    QgsProject.instance().removeMapLayer(rules.id())
