"""The QGIS plugin: the Processing provider, the routing panel and settings."""

import os

from qgis.core import QgsApplication
from qgis.PyQt.QtCore import QCoreApplication, Qt
from qgis.PyQt.QtGui import QIcon
from qgis.PyQt.QtWidgets import QAction

from .processing.provider import WayfarerProvider

PLUGIN_DIR = os.path.dirname(os.path.abspath(__file__))
MENU = "&Wayfarer"


def plugin_icon():
    return QIcon(os.path.join(PLUGIN_DIR, "icons", "wayfarer.svg"))


def tr(text):
    return QCoreApplication.translate("Wayfarer", text)


COMPILE_FROM_EXTRACT = "wayfarer:compile_package"
COMPILE_FROM_LAYERS = "wayfarer:compile_from_layers"


def compile_dialog_parameters(algorithm, layers):
    """Starting values for a compile dialog: for the layers tool, the chosen
    line and polygon layers as roads and the first point layer as barriers."""
    from qgis.core import QgsVectorLayer, QgsWkbTypes

    params = {}
    if algorithm != COMPILE_FROM_LAYERS:
        return params
    roads = []
    for layer in layers:
        if not isinstance(layer, QgsVectorLayer):
            continue
        kind = layer.geometryType()
        if kind in (QgsWkbTypes.LineGeometry, QgsWkbTypes.PolygonGeometry):
            roads.append(layer)
        elif kind == QgsWkbTypes.PointGeometry and "NODES" not in params:
            params["NODES"] = layer
    if roads:
        params["ROADS"] = roads
    return params


def open_compile_dialog(iface, algorithm):
    """Opens a compile tool's dialog, filled from the layers selected in the
    Layers panel (else the active layer). Returns its results, or None."""
    import processing

    layers = []
    view = getattr(iface, "layerTreeView", None)
    if view is not None and view() is not None:
        layers = list(view().selectedLayers())
    if not layers and hasattr(iface, "activeLayer") and iface.activeLayer() is not None:
        layers = [iface.activeLayer()]
    return processing.execAlgorithmDialog(algorithm, compile_dialog_parameters(algorithm, layers))


class WayfarerPlugin:
    def __init__(self, iface):
        self.iface = iface
        self.provider = None
        self.dock = None
        self.actions = []
        self.toolbar = None
        self.translator = None
        self._install_translator()

    def _install_translator(self):
        """Loads i18n/wayfarer_<locale>.qm when there is one."""
        from qgis.core import QgsSettings
        from qgis.PyQt.QtCore import QTranslator

        locale = (QgsSettings().value("locale/userLocale", "") or "")[:2]
        path = os.path.join(PLUGIN_DIR, "i18n", "wayfarer_{}.qm".format(locale))
        if locale and os.path.exists(path):
            self.translator = QTranslator()
            if self.translator.load(path):
                QCoreApplication.installTranslator(self.translator)

    def initProcessing(self):  # noqa: N802 (QGIS's name)
        self.provider = WayfarerProvider()
        QgsApplication.processingRegistry().addProvider(self.provider)

    def initGui(self):  # noqa: N802 (QGIS's name)
        self.initProcessing()
        self.toolbar = self.iface.addToolBar(tr("Wayfarer"))
        self.toolbar.setObjectName("WayfarerToolbar")
        panel = QAction(plugin_icon(), tr("Wayfarer routing panel"), self.iface.mainWindow())
        panel.setCheckable(True)
        panel.triggered.connect(self.toggle_dock)
        self.panel_action = panel
        settings = QAction(tr("Wayfarer settings…"), self.iface.mainWindow())
        settings.triggered.connect(self.show_settings)
        tools = QAction(tr("Wayfarer Processing tools"), self.iface.mainWindow())
        tools.triggered.connect(self.show_toolbox)
        from_extract = QAction(tr("Compile routing package from OSM extract…"), self.iface.mainWindow())
        from_extract.triggered.connect(lambda: self.compile(COMPILE_FROM_EXTRACT))
        from_layers = QAction(tr("Compile routing package from edited road layers…"), self.iface.mainWindow())
        from_layers.triggered.connect(lambda: self.compile(COMPILE_FROM_LAYERS))
        for action in (panel, from_extract, from_layers, tools, settings):
            self.iface.addPluginToMenu(MENU, action)
            self.actions.append(action)
        self.toolbar.addAction(panel)

    def unload(self):
        if self.dock is not None:
            self.dock.shutdown()
            self.iface.removeDockWidget(self.dock)
            self.dock.deleteLater()
            self.dock = None
        for action in self.actions:
            self.iface.removePluginMenu(MENU, action)
        self.actions = []
        if self.toolbar is not None:
            self.toolbar.deleteLater()
            self.toolbar = None
        if self.provider is not None:
            QgsApplication.processingRegistry().removeProvider(self.provider)
            self.provider = None
        if self.translator is not None:
            QCoreApplication.removeTranslator(self.translator)
            self.translator = None
        from . import engine

        engine.PACKAGES.close_all()

    def toggle_dock(self, checked=True):
        if self.dock is None:
            from .gui.route_dock import RouteDock

            self.dock = RouteDock(self.iface)
            self.iface.addDockWidget(Qt.RightDockWidgetArea, self.dock)
            self.dock.visibilityChanged.connect(self.panel_action.setChecked)
        self.dock.setVisible(bool(checked))

    def compile(self, algorithm):
        open_compile_dialog(self.iface, algorithm)
        if self.dock is not None:
            self.dock.reload_package_path()

    def show_settings(self):
        from .gui.settings_dialog import SettingsDialog

        dialog = SettingsDialog(self.iface.mainWindow())
        if dialog.exec_() and self.dock is not None:
            self.dock.reload_package_path()

    def show_toolbox(self):
        """Shows the Processing toolbox filtered to the Wayfarer tools."""
        from qgis.PyQt.QtWidgets import QDockWidget

        toolbox = self.iface.mainWindow().findChild(QDockWidget, "ProcessingToolbox")
        if toolbox is None:
            return
        toolbox.setVisible(True)
        toolbox.raise_()
        search = getattr(toolbox, "searchBox", None)
        if search is not None:
            search.setText("wayfarer")
