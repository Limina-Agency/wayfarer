"""Travel time to the nearest facility in every cell of a grid, as a GeoTIFF."""

import json
import math
import os

from qgis.core import (
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingOutputString,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsProcessingParameterRasterDestination,
    QgsRectangle,
)

from .. import geo
from .base import WayfarerAlgorithm

MAX_FACILITIES = 10000
# Metres per arc-second of latitude, for sizing the default extent.
ARC_SECOND_M = 30.87


class TravelTimeRaster(WayfarerAlgorithm):
    NAME = "travel_time_raster"
    DISPLAY = "Travel-time raster to the nearest facility"
    GROUP = "analysis"
    HELP = (
        "A GeoTIFF with the minutes to (or from) the nearest facility in every "
        "cell of a grid: how far each place is from an emergency department, "
        "which hospital each place should go to, how much of a district lies "
        "within 30 minutes of a staging area.\n\n"
        "Cells cover the ground between roads too: the time to the nearest "
        "road the search reached, at the off-road pace, plus the time along "
        "the roads. Cells farther than 'Off-road distance' from a reached road, "
        "or beyond the maximum time, are nodata.\n\n"
        "Bands: time (minutes), and optionally the id of the nearest facility "
        "(an allocation raster; the id field must hold whole numbers up to "
        "16,777,216, else "
        "facilities are numbered 1, 2, 3 in layer order) and the distance to "
        "the nearest road.\n\n"
        "Cells are on a fixed arc-second lattice in EPSG:4326, so rasters with "
        "the same cell size line up cell for cell. 3 arc-seconds is about 93 m "
        "north to south. The extent defaults to the facilities' extent widened "
        "by the maximum time at 60 km/h. Needs a library with "
        "wayfarer_travel_time_raster."
    )

    INPUT = "INPUT"
    ID_FIELD = "ID_FIELD"
    MAX_MINUTES = "MAX_MINUTES"
    EXTENT = "EXTENT"
    CELL = "CELL"
    DIRECTION = "DIRECTION"
    FACILITY_BAND = "FACILITY_BAND"
    ROAD_DISTANCE_BAND = "ROAD_DISTANCE_BAND"
    OFF_ROAD_M = "OFF_ROAD_M"
    OFF_ROAD_KPH = "OFF_ROAD_KPH"
    OUTPUT = "OUTPUT"
    SUMMARY = "SUMMARY"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.INPUT, self.tr("Facilities"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ID_FIELD,
                self.tr("Facility id field (whole numbers)"),
                parentLayerParameterName=self.INPUT,
                type=QgsProcessingParameterField.Numeric,
                optional=True,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterNumber(
                self.MAX_MINUTES,
                self.tr("Maximum travel time (minutes)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.1,
                maxValue=24 * 60,
                defaultValue=30,
            )
        )
        self.addParameter(
            QgsProcessingParameterExtent(self.EXTENT, self.tr("Extent (empty: around the facilities)"), optional=True)
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.CELL,
                self.tr("Cell size (arc-seconds; 3 is about 93 m north to south)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.1,
                maxValue=3600,
                defaultValue=3,
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Direction"),
                options=[self.tr("From the facilities"), self.tr("To the facilities")],
                defaultValue=1,
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                self.FACILITY_BAND, self.tr("Add a band with the nearest facility's id"), defaultValue=False
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                self.ROAD_DISTANCE_BAND, self.tr("Add a band with the distance to the nearest road"), defaultValue=False
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options(traffic=False)
        advanced = [
            QgsProcessingParameterNumber(
                self.OFF_ROAD_M,
                self.tr("Off-road distance: farthest a cell may be from a reached road (m; empty: engine default)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0,
                optional=True,
            ),
            QgsProcessingParameterNumber(
                self.OFF_ROAD_KPH,
                self.tr("Off-road pace (km/h, at most 36; empty: walking pace)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.1,
                maxValue=36,
                optional=True,
            ),
        ]
        for param in advanced:
            param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
            self.addParameter(param)
        self.addParameter(QgsProcessingParameterRasterDestination(self.OUTPUT, self.tr("Travel-time raster")))
        self.addOutput(QgsProcessingOutputString(self.SUMMARY, self.tr("Raster summary (JSON)")))

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        if not package.can_travel_time_raster:
            raise QgsProcessingException(
                self.tr(
                    "The Wayfarer library in use has no travel-time rasters "
                    "(wayfarer_travel_time_raster). Update the plugin or the library."
                )
            )
        source = self.parameterAsSource(parameters, self.INPUT, context)
        id_field = self.parameterAsString(parameters, self.ID_FIELD, context) or None
        points = geo.read_points(source, context, id_field, feedback, limit=MAX_FACILITIES)
        if not points:
            raise QgsProcessingException(self.tr("The facility layer is empty."))
        if len(points) > MAX_FACILITIES:
            raise QgsProcessingException(self.tr("At most {} facilities.").format(MAX_FACILITIES))
        facilities = []
        numbered = False
        for index, (pid, point, _) in enumerate(points):
            try:
                number = int(pid)
                if number < 0 or number > 16777216 or number != float(pid):
                    raise ValueError
            except (TypeError, ValueError):
                number = index + 1
                numbered = True
            facilities.append({"id": number, "point": point})
        if numbered and self.parameterAsBool(parameters, self.FACILITY_BAND, context):
            feedback.pushWarning(
                self.tr("Some facility ids are not whole numbers: facilities are numbered 1, 2, 3 in layer order.")
            )
            for index, facility in enumerate(facilities):
                facility["id"] = index + 1

        max_minutes = self.parameterAsDouble(parameters, self.MAX_MINUTES, context)
        cell = self.parameterAsDouble(parameters, self.CELL, context)
        extent = self.parameterAsExtent(parameters, self.EXTENT, context, geo.wgs84())
        if extent is None or extent.isNull() or extent.isEmpty():
            lats = [f["point"]["lat"] for f in facilities]
            lngs = [f["point"]["lng"] for f in facilities]
            reach_m = max_minutes * 1000.0  # 60 km/h
            pad_lat = reach_m / (ARC_SECOND_M * 3600.0)
            mid = sum(lats) / len(lats)
            pad_lng = pad_lat / max(math.cos(math.radians(mid)), 0.05)
            extent = QgsRectangle(min(lngs) - pad_lng, min(lats) - pad_lat, max(lngs) + pad_lng, max(lats) + pad_lat)
        bbox = [
            max(extent.xMinimum(), -180.0),
            max(extent.yMinimum(), -90.0),
            min(extent.xMaximum(), 180.0),
            min(extent.yMaximum(), 90.0),
        ]
        bands = ["time"]
        if self.parameterAsBool(parameters, self.FACILITY_BAND, context):
            bands.append("facility")
        if self.parameterAsBool(parameters, self.ROAD_DISTANCE_BAND, context):
            bands.append("road_distance")

        output = self.parameterAsOutputLayer(parameters, self.OUTPUT, context)
        if not output.lower().endswith((".tif", ".tiff")):
            output += ".tif"
        os.makedirs(os.path.dirname(os.path.abspath(output)) or ".", exist_ok=True)
        request = self.base_request(parameters, context, feedback)
        request.update(
            {
                "path": output,
                "facilities": facilities,
                "maxTimeS": max_minutes * 60.0,
                "grid": {"bbox": bbox, "cellArcSeconds": cell},
                "bands": bands,
                "timeUnit": "minutes",
                "direction": "reverse" if self.parameterAsEnum(parameters, self.DIRECTION, context) == 1 else "forward",
            }
        )
        off_road = {}
        distance = parameters.get(self.OFF_ROAD_M)
        if distance not in (None, ""):
            off_road["maxDistanceM"] = self.parameterAsDouble(parameters, self.OFF_ROAD_M, context)
        pace = parameters.get(self.OFF_ROAD_KPH)
        if pace not in (None, ""):
            off_road["paceMps"] = self.parameterAsDouble(parameters, self.OFF_ROAD_KPH, context) / 3.6
        if off_road:
            request["offRoad"] = off_road
        feedback.setProgressText(self.tr("Searching the network and filling the grid"))
        summary = self.must_call(feedback, package.travel_time_raster, request)
        feedback.pushInfo(
            self.tr("{} by {} cells, {} reached{}; {:.1f} MiB.").format(
                summary.get("width"),
                summary.get("height"),
                summary.get("reachedCells"),
                self.tr(" (search budget reached)") if summary.get("truncated") else "",
                (summary.get("bytes") or 0) / 1048576.0,
            )
        )
        feedback.setProgress(100)
        return {self.OUTPUT: output, self.SUMMARY: json.dumps(summary)}
