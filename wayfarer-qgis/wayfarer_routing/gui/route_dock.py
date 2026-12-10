"""The routing panel: click points on the map, get a route or service area.

Each click adds a point; with two or more a route is computed at once
(origin, waypoints, destination), with turn-by-turn instructions. In service
area mode each click is an origin. Requests run in a background task, so
the map stays responsive. Results go to memory layers in a "Wayfarer" group
that each new result replaces; "Keep" copies the current result to a layer
of its own.
"""

import datetime

from qgis.core import (
    QgsCoordinateTransform,
    QgsFeature,
    QgsFeatureRequest,
    QgsField,
    QgsGeometry,
    QgsMapLayerProxyModel,
    QgsProject,
    QgsTask,
    QgsApplication,
    QgsVectorLayer,
    QgsWkbTypes,
)
from qgis.gui import QgsDockWidget, QgsFileWidget, QgsMapLayerComboBox, QgsMapToolEmitPoint, QgsRubberBand
from qgis.PyQt.QtCore import QDateTime, Qt, QVariant, pyqtSignal
from qgis.PyQt.QtGui import QColor
from qgis.PyQt.QtWidgets import (
    QCheckBox,
    QComboBox,
    QDateTimeEdit,
    QFormLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QMenu,
    QPushButton,
    QSpinBox,
    QTabWidget,
    QToolButton,
    QVBoxLayout,
    QWidget,
)

from .. import engine, geo, native, traffic
from ..plugin import COMPILE_FROM_EXTRACT, COMPILE_FROM_LAYERS, open_compile_dialog, tr

GROUP_NAME = "Wayfarer"
ROUTE_LAYER = "Wayfarer route"
AREA_LAYER = "Wayfarer service area"


def format_distance(metres):
    if metres is None:
        return ""
    if metres >= 1000:
        return "{:.1f} km".format(metres / 1000.0)
    return "{:.0f} m".format(metres)


def format_duration(seconds):
    if seconds is None:
        return ""
    minutes = int(round(seconds / 60.0))
    if minutes >= 60:
        return "{} h {:02d} min".format(minutes // 60, minutes % 60)
    return "{} min".format(max(minutes, 0 if seconds < 30 else 1))


def guidance_language():
    """QGIS's locale, for turn-by-turn text, when the library has languages
    (an unknown one falls back to English there)."""
    try:
        languages = engine.library().versions.get("guidanceLanguages")
    except native.LibraryNotFound:
        return None
    if not languages:
        return None
    from qgis.core import QgsSettings

    locale = QgsSettings().value("locale/userLocale", "") or ""
    return locale or None


class PointTool(QgsMapToolEmitPoint):
    """Left click adds a point; right click stops picking."""

    picked = pyqtSignal(object)
    finished = pyqtSignal()

    def __init__(self, canvas):
        super().__init__(canvas)
        self.setCursor(Qt.CrossCursor)

    def canvasReleaseEvent(self, event):  # noqa: N802 (Qt's name)
        if event.button() == Qt.RightButton:
            self.finished.emit()
            return
        self.picked.emit(self.toMapCoordinates(event.pos()))


class RouteDock(QgsDockWidget):
    def __init__(self, iface):
        super().__init__(tr("Wayfarer routing"))
        self.setObjectName("WayfarerRoutingDock")
        self.iface = iface
        self.canvas = iface.mapCanvas()
        self.points = []  # {"lat", "lng"}
        self.task = None
        self.last_result = None
        self.tool = PointTool(self.canvas)
        self.tool.picked.connect(self.add_point)
        self.tool.finished.connect(self.stop_picking)
        self.markers = QgsRubberBand(self.canvas, QgsWkbTypes.PointGeometry)
        self.markers.setColor(QColor(228, 87, 46))
        self.markers.setIconSize(10)
        self.markers.setIcon(QgsRubberBand.ICON_CIRCLE)
        self._build()
        self.reload_package_path()

    # -- layout -----------------------------------------------------------

    def _build(self):
        body = QWidget()
        layout = QVBoxLayout(body)
        form = QFormLayout()
        self.package = QgsFileWidget()
        self.package.setStorageMode(QgsFileWidget.GetFile)
        self.package.setFilter(tr("Wayfarer routing packages (*.mrt)"))
        self.package.fileChanged.connect(self.package_changed)
        package_row = QHBoxLayout()
        package_row.addWidget(self.package, 1)
        self.build_button = QToolButton()
        self.build_button.setText(tr("Build…"))
        self.build_button.setToolTip(tr("Compile a routing package from an OSM extract or from road layers you edited"))
        self.build_button.setPopupMode(QToolButton.InstantPopup)
        build_menu = QMenu(self.build_button)
        build_menu.addAction(tr("From OSM extract (.osm.pbf)…"), lambda: self.compile(COMPILE_FROM_EXTRACT))
        build_menu.addAction(
            tr("From road layers (selected in the Layers panel)…"), lambda: self.compile(COMPILE_FROM_LAYERS)
        )
        self.build_button.setMenu(build_menu)
        package_row.addWidget(self.build_button)
        form.addRow(tr("Package"), package_row)
        self.profile = QComboBox()
        for key, label in engine.PROFILES:
            self.profile.addItem(tr(label), key)
        self.profile.currentIndexChanged.connect(self.recompute)
        form.addRow(tr("Profile"), self.profile)
        self.mode = QComboBox()
        self.mode.addItem(tr("Route"), "route")
        self.mode.addItem(tr("Service area"), "isochrone")
        self.mode.currentIndexChanged.connect(self.mode_changed)
        form.addRow(tr("Mode"), self.mode)
        self.closures = QgsMapLayerComboBox()
        self.closures.setFilters(QgsMapLayerProxyModel.VectorLayer)
        self.closures.setAllowEmptyLayer(True)
        self.closures.setLayer(None)
        self.closures.layerChanged.connect(self.recompute)
        form.addRow(tr("Closures"), self.closures)
        self.traffic = QgsMapLayerComboBox()
        self.traffic.setFilters(QgsMapLayerProxyModel.VectorLayer)
        self.traffic.setAllowEmptyLayer(True)
        self.traffic.setLayer(None)
        self.traffic.setToolTip(
            tr(
                "A layer or table of traffic speed rules (factor or speed_kph, road_class, "
                "days, start, end); rules with times apply at the departure time"
            )
        )
        self.traffic.layerChanged.connect(self.recompute)
        form.addRow(tr("Traffic speeds"), self.traffic)
        depart = QHBoxLayout()
        self.depart_on = QCheckBox()
        self.depart_on.setToolTip(tr("Route at this local time: traffic speeds, conditional restrictions"))
        self.depart_at = QDateTimeEdit(QDateTime.currentDateTime())
        self.depart_at.setCalendarPopup(True)
        self.depart_at.setDisplayFormat("yyyy-MM-dd HH:mm")
        self.depart_at.setEnabled(False)
        self.depart_on.toggled.connect(self.depart_at.setEnabled)
        self.depart_on.toggled.connect(self.recompute)
        self.depart_at.dateTimeChanged.connect(self.recompute)
        depart.addWidget(self.depart_on)
        depart.addWidget(self.depart_at, 1)
        form.addRow(tr("Depart at"), depart)
        layout.addLayout(form)

        options = QFormLayout()
        self.alternatives = QSpinBox()
        self.alternatives.setRange(0, 3)
        self.alternatives.valueChanged.connect(self.recompute)
        options.addRow(tr("Alternatives"), self.alternatives)
        avoid = QHBoxLayout()
        self.avoid_motorways = QCheckBox(tr("Motorways"))
        self.avoid_tolls = QCheckBox(tr("Tolls"))
        self.avoid_ferries = QCheckBox(tr("Ferries"))
        for box in (self.avoid_motorways, self.avoid_tolls, self.avoid_ferries):
            box.toggled.connect(self.recompute)
            avoid.addWidget(box)
        options.addRow(tr("Avoid"), avoid)
        self.contours = QLineEdit("5, 10, 15")
        self.contours.editingFinished.connect(self.recompute)
        options.addRow(tr("Minutes"), self.contours)
        self.direction = QComboBox()
        self.direction.addItem(tr("From the points"), "forward")
        self.direction.addItem(tr("To the points"), "reverse")
        self.direction.currentIndexChanged.connect(self.recompute)
        options.addRow(tr("Direction"), self.direction)
        layout.addLayout(options)
        self.options_form = options

        buttons = QHBoxLayout()
        self.pick = QPushButton(tr("Add points on map"))
        self.pick.setCheckable(True)
        self.pick.toggled.connect(self.toggle_picking)
        clear = QPushButton(tr("Clear"))
        clear.clicked.connect(self.clear)
        reverse = QPushButton(tr("Reverse"))
        reverse.clicked.connect(self.reverse)
        keep = QPushButton(tr("Keep"))
        keep.setToolTip(tr("Copy the current result to a layer of its own"))
        keep.clicked.connect(self.keep)
        for button in (self.pick, reverse, clear, keep):
            buttons.addWidget(button)
        layout.addLayout(buttons)

        self.summary = QLabel(tr("Pick a package, then click points on the map."))
        self.summary.setWordWrap(True)
        layout.addWidget(self.summary)
        self.tabs = QTabWidget()
        self.point_list = QListWidget()
        self.instructions = QListWidget()
        self.instructions.itemClicked.connect(self.zoom_to_maneuver)
        self.tabs.addTab(self.instructions, tr("Directions"))
        self.tabs.addTab(self.point_list, tr("Points"))
        layout.addWidget(self.tabs, 1)
        self.setWidget(body)
        self.mode_changed()

    def _set_row_visible(self, form, field, visible):
        label = form.labelForField(field)
        if label is not None:
            label.setVisible(visible)
        field.setVisible(visible)

    def mode_changed(self, *args):
        route = self.mode.currentData() == "route"
        self._set_row_visible(self.options_form, self.alternatives, route)
        self._set_row_visible(self.options_form, self.contours, not route)
        self._set_row_visible(self.options_form, self.direction, not route)
        self.recompute()

    # -- package ----------------------------------------------------------

    def reload_package_path(self):
        self.package.blockSignals(True)
        self.package.setFilePath(engine.default_package_path())
        self.package.blockSignals(False)
        self.package_changed(self.package.filePath())

    def compile(self, algorithm):
        """Opens a compile tool; the package it writes becomes the panel's."""
        open_compile_dialog(self.iface, algorithm)
        self.reload_package_path()

    def package_changed(self, path):
        if not path:
            self.summary.setText(
                tr("Pick a routing package (routing.mrt), or build one from an OSM extract or edited road layers.")
            )
            return
        try:
            package = engine.open_package(path)
        except (native.WayfarerError, native.LibraryNotFound) as error:
            self.summary.setText(str(error))
            return
        engine.set_setting("packagePath", path)
        info = package.info
        self.summary.setText(
            tr("{}: {} edges. Click points on the map.").format(info.get("graphId"), info.get("edgeCount"))
        )
        self.recompute()

    # -- points -----------------------------------------------------------

    def toggle_picking(self, on):
        if on:
            self.canvas.setMapTool(self.tool)
        elif self.canvas.mapTool() is self.tool:
            self.canvas.unsetMapTool(self.tool)

    def stop_picking(self):
        self.pick.setChecked(False)

    def to_wgs84(self, point):
        transform = QgsCoordinateTransform(
            self.canvas.mapSettings().destinationCrs(), geo.wgs84(), QgsProject.instance()
        )
        return transform.transform(point)

    def from_wgs84(self):
        return QgsCoordinateTransform(geo.wgs84(), self.canvas.mapSettings().destinationCrs(), QgsProject.instance())

    def add_point(self, map_point):
        self.points.append(geo.geo_point(self.to_wgs84(map_point)))
        self.refresh_points()
        self.recompute()

    def refresh_points(self):
        self.markers.reset(QgsWkbTypes.PointGeometry)
        transform = self.from_wgs84()
        self.point_list.clear()
        route = self.mode.currentData() == "route"
        for index, point in enumerate(self.points):
            self.markers.addPoint(transform.transform(geo.qgs_point(point)), index == len(self.points) - 1)
            if route:
                label = tr("Start") if index == 0 else (tr("End") if index == len(self.points) - 1 else tr("Via"))
            else:
                label = tr("Origin")
            self.point_list.addItem(QListWidgetItem("{} {}: {:.5f}, {:.5f}".format(label, index + 1, point["lat"], point["lng"])))

    def clear(self):
        self.points = []
        self.last_result = None
        self.refresh_points()
        self.instructions.clear()
        for name in (ROUTE_LAYER, AREA_LAYER):
            layer = self._find_layer(name)
            if layer is not None:
                layer.dataProvider().truncate()
                layer.triggerRepaint()
        self.summary.setText(tr("Click points on the map."))

    def reverse(self):
        self.points.reverse()
        self.refresh_points()
        self.recompute()

    # -- requests ---------------------------------------------------------

    def _options(self):
        costing = {}
        if self.avoid_motorways.isChecked():
            costing["avoidMotorways"] = 1.0
        if self.avoid_tolls.isChecked():
            costing["avoidTolls"] = 1.0
        if self.avoid_ferries.isChecked():
            costing["avoidFerries"] = 1.0
        options = {}
        if costing:
            options["costing"] = costing
        language = guidance_language()
        if language:
            options["language"] = language
        return options

    def _overlays(self):
        layer = self.closures.currentLayer()
        if layer is None:
            return []
        return geo.overlays_from_source(layer, QgsProject.instance())

    def _traffic_speeds(self):
        layer = self.traffic.currentLayer()
        if layer is None:
            return None
        rules = geo.traffic_rules_from_source(layer, QgsProject.instance())
        return traffic.document(rules, layer.name())

    def departure_ms(self):
        if not self.depart_on.isChecked():
            return None
        return int(self.depart_at.dateTime().toMSecsSinceEpoch())

    def build_request(self):
        """The request for the current points and options, and its kind."""
        request = {"profile": self.profile.currentData()}
        options = self._options()
        overlays = self._overlays()
        if overlays:
            request["overlays"] = overlays
        departure = self.departure_ms()
        if departure is not None:
            request["departureAtMs"] = departure
        speeds = self._traffic_speeds()
        if speeds is not None:
            request["trafficSpeeds"] = speeds
        if self.mode.currentData() == "route":
            if len(self.points) < 2:
                return None, None
            request["locations"] = [{"point": p} for p in self.points[:34]]
            if self.alternatives.value() and len(self.points) == 2:
                options["alternatives"] = {"requestedAlternativeCount": self.alternatives.value()}
            if options:
                request["options"] = options
            return "route", request
        if not self.points:
            return None, None
        contours = []
        for part in self.contours.text().replace(";", ",").split(","):
            try:
                value = float(part.strip())
            except ValueError:
                continue
            if value > 0:
                contours.append(value)
        if not contours:
            contours = [10.0]
        request["origin"] = self.points[0]
        if len(self.points) > 1:
            request["origins"] = [{"point": p} for p in self.points[1:64]]
        request["contours"] = [{"contour": c * 60.0, "metric": "time_seconds"} for c in sorted(set(contours))[:16]]
        request["order"] = "time"
        request["direction"] = self.direction.currentData()
        request["polygons"] = {}
        request["includeEdgeIds"] = False
        if options:
            request["options"] = options
        return "isochrone", request

    def recompute(self, *args):
        if not hasattr(self, "summary"):
            return
        path = self.package.filePath()
        if not path:
            return
        try:
            kind, request = self.build_request()
        except Exception as error:
            self.summary.setText(str(error))
            return
        if kind is None:
            return
        try:
            package = engine.open_package(path)
        except (native.WayfarerError, native.LibraryNotFound) as error:
            self.summary.setText(str(error))
            return
        if self.task is not None:
            self.task.cancel_token.cancel()
        self.summary.setText(tr("Computing…"))
        task = RequestTask(package, kind, request)
        task.done.connect(self.show_result)
        self.task = task
        QgsApplication.taskManager().addTask(task)

    # -- results ----------------------------------------------------------

    def show_result(self, task):
        if task is not self.task:
            return
        self.task = None
        if task.error is not None:
            if getattr(task.error, "cancelled", False):
                return
            self.summary.setText(tr("No result: {}").format(task.error))
            return
        self.last_result = (task.kind, task.result)
        if task.kind == "route":
            self.show_route(task.result)
        else:
            self.show_isochrone(task.result)

    def show_route(self, result):
        layer = self._result_layer(ROUTE_LAYER, "LineString", [
            ("alternative", QVariant.Int),
            ("distanceM", QVariant.Double),
            ("durationS", QVariant.Double),
            ("minutes", QVariant.Double),
            ("cost", QVariant.Double),
        ])
        provider = layer.dataProvider()
        provider.truncate()
        variants = [result]
        alternatives = result.get("alternatives")
        if isinstance(alternatives, dict):
            variants += alternatives.get("computed") or []
        features = []
        for index, variant in reversed(list(enumerate(variants))):
            feature = QgsFeature(layer.fields())
            feature.setAttributes([
                index,
                round(variant["distanceM"], 1),
                round(variant["durationS"], 1),
                round(variant["durationS"] / 60.0, 2),
                round(variant["cost"], 2),
            ])
            line = geo.line_geometry(variant.get("geometry") or [])
            if line is not None:
                feature.setGeometry(line)
            features.append(feature)
        provider.addFeatures(features)
        layer.updateExtents()
        layer.triggerRepaint()
        text = tr("{}, {}").format(format_distance(result["distanceM"]), format_duration(result["durationS"]))
        if len(variants) > 1:
            text += tr(" ({} alternatives)").format(len(variants) - 1)
        self.summary.setText(text)
        self.instructions.clear()
        geometry = result.get("geometry") or []
        for maneuver in result.get("maneuvers") or []:
            text = maneuver.get("instruction") or maneuver.get("kind") or ""
            distance = maneuver.get("distanceM")
            if distance:
                text = "{}  ({})".format(text, format_distance(distance))
            item = QListWidgetItem(text)
            begin = maneuver.get("beginShapeIndex")
            if begin is not None and begin < len(geometry):
                item.setData(Qt.UserRole, geometry[begin])
            self.instructions.addItem(item)
        self.tabs.setCurrentWidget(self.instructions)

    def show_isochrone(self, result):
        layer = self._result_layer(AREA_LAYER, "MultiPolygon", [
            ("minutes", QVariant.Double),
            ("contour", QVariant.Double),
            ("metric", QVariant.String),
        ])
        provider = layer.dataProvider()
        provider.truncate()
        features = []
        for bucket in sorted(result.get("buckets") or [], key=lambda b: -float(b["contour"])):
            geometry = geo.multipolygon_geometry(bucket.get("polygon"))
            if geometry is None:
                continue
            feature = QgsFeature(layer.fields())
            feature.setAttributes([round(float(bucket["contour"]) / 60.0, 2), bucket["contour"], bucket["metric"]])
            feature.setGeometry(geometry)
            features.append(feature)
        provider.addFeatures(features)
        layer.updateExtents()
        layer.triggerRepaint()
        self.summary.setText(
            tr("{} contours{}").format(len(features), tr(" (search budget reached)") if result.get("truncated") else "")
        )
        self.instructions.clear()

    def zoom_to_maneuver(self, item):
        point = item.data(Qt.UserRole)
        if not point:
            return
        center = self.from_wgs84().transform(geo.qgs_point(point))
        self.canvas.setCenter(center)
        self.canvas.refresh()
        self.canvas.flashGeometries(
            [QgsGeometry.fromPointXY(center)], self.canvas.mapSettings().destinationCrs()
        )

    def _find_layer(self, name):
        for layer in QgsProject.instance().mapLayersByName(name):
            if layer.customProperty("wayfarer/result") == name:
                return layer
        return None

    def _result_layer(self, name, geometry, fields):
        layer = self._find_layer(name)
        if layer is not None:
            return layer
        layer = QgsVectorLayer("{}?crs=EPSG:4326".format(geometry), name, "memory")
        layer.dataProvider().addAttributes([QgsField(n, t) for n, t in fields])
        layer.updateFields()
        layer.setCustomProperty("wayfarer/result", name)
        if geometry == "LineString":
            symbol = layer.renderer().symbol()
            symbol.setColor(QColor(31, 78, 95))
            symbol.setWidth(1.2)
        else:
            symbol = layer.renderer().symbol()
            symbol.setColor(QColor(242, 193, 78, 90))
            layer.setOpacity(0.8)
        project = QgsProject.instance()
        project.addMapLayer(layer, False)
        root = project.layerTreeRoot()
        group = root.findGroup(GROUP_NAME) or root.insertGroup(0, GROUP_NAME)
        group.insertLayer(0, layer)
        return layer

    def keep(self):
        if self.last_result is None:
            return
        name = ROUTE_LAYER if self.last_result[0] == "route" else AREA_LAYER
        layer = self._find_layer(name)
        if layer is None:
            return
        copy = layer.materialize(QgsFeatureRequest())
        copy.setName("{} {}".format(name, datetime.datetime.now().strftime("%H:%M:%S")))
        copy.setRenderer(layer.renderer().clone())
        project = QgsProject.instance()
        project.addMapLayer(copy, False)
        root = project.layerTreeRoot()
        group = root.findGroup(GROUP_NAME) or root.insertGroup(0, GROUP_NAME)
        group.addLayer(copy)

    def shutdown(self):
        self.stop_picking()
        self.markers.reset(QgsWkbTypes.PointGeometry)
        self.canvas.scene().removeItem(self.markers)
        if self.task is not None:
            self.task.cancel_token.cancel()


class RequestTask(QgsTask):
    """Runs one request on a QGIS worker thread."""

    done = pyqtSignal(object)

    def __init__(self, package, kind, request):
        super().__init__(tr("Wayfarer {}").format(kind), QgsTask.CanCancel)
        self.package = package
        self.kind = kind
        self.request = request
        self.result = None
        self.error = None
        self.cancel_token = package.library.cancel_token()

    def run(self):
        try:
            method = self.package.route if self.kind == "route" else self.package.isochrone
            self.result = method(self.request, self.cancel_token)
        except Exception as error:  # reported in finished()
            self.error = error
        return True

    def cancel(self):
        self.cancel_token.cancel()
        super().cancel()

    def finished(self, ok):
        self.done.emit(self)
        self.cancel_token.free()
