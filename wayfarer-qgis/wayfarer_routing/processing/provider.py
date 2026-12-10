"""The Processing provider: every Wayfarer algorithm under one heading."""

from qgis.core import QgsProcessingProvider

from .alg_criticality import CriticalRoads
from .alg_layers import CompileFromLayers
from .alg_analysis import AreaReach, NearestFacilities, OdMatrix, OptimizeTrip, ServiceAreas
from .alg_network import ExportNetwork
from .alg_package import CompilePackage, PackageInfo
from .alg_raster import TravelTimeRaster
from .alg_routes import RouteThroughPoints, RoutesBetweenLayers
from .alg_sar import SarReach
from .alg_scenario import HazardImpact
from .alg_tracks import MapMatch, SnapPoints

ALGORITHMS = [
    CompilePackage,
    CompileFromLayers,
    PackageInfo,
    RouteThroughPoints,
    RoutesBetweenLayers,
    OptimizeTrip,
    OdMatrix,
    NearestFacilities,
    ServiceAreas,
    AreaReach,
    TravelTimeRaster,
    HazardImpact,
    CriticalRoads,
    MapMatch,
    SnapPoints,
    SarReach,
    ExportNetwork,
]


class WayfarerProvider(QgsProcessingProvider):
    def id(self):
        return "wayfarer"

    def name(self):
        return "Wayfarer"

    def longName(self):
        return "Wayfarer offline routing"

    def icon(self):
        from ..plugin import plugin_icon

        return plugin_icon()

    def loadAlgorithms(self):
        for algorithm in ALGORITHMS:
            self.addAlgorithm(algorithm())
