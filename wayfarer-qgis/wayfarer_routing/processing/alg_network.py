"""The road network as the router sees it, and where routing breaks."""

import json
import os

from qgis.core import (
    QgsProcessingContext,
    QgsProcessingException,
    QgsProcessingOutputString,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFileDestination,
    QgsVectorLayer,
)

from .. import engine, geo, native
from .base import WayfarerAlgorithm

LAYERS = [
    ("edges", "Edges: every road with each profile's access, one-way, speed, time and cost"),
    ("components", "Islands: pieces of the network a profile cannot leave or reach"),
    ("unreachable", "Unreachable edges: traps (cannot leave), dead ends (cannot enter), islands"),
    ("restrictions", "Turn restrictions, with the suspect ones flagged"),
]
FORMATS = [
    ("geojson", ".geojson", "GeoJSON"),
    ("geojsonseq", ".geojsons", "GeoJSON sequence (streams; best for a whole region)"),
    ("csv", ".csv", "CSV with WKT geometry"),
]


class ExportNetwork(WayfarerAlgorithm):
    NAME = "export_network"
    DISPLAY = "Export road network and data-quality layers"
    GROUP = "network"
    HELP = (
        "Writes the package's road network as the router sees it: every edge "
        "with its OSM way, road class, speed limit and, per profile, whether "
        "it may be travelled in that direction, at what speed, time and cost. "
        "That shows why a route goes where it does.\n\n"
        "The data-quality layers list where routing breaks, for OpenStreetMap "
        "mappers and anyone auditing results: islands a profile can't leave or "
        "reach, one-way traps and dead ends, and suspect turn restrictions.\n\n"
        "Limit it to an extent for a quick look: the edges of a whole region "
        "run to gigabytes (Małopolskie: 3.3 GB of GeoJSON for all profiles). "
        "Connectivity is still worked out on the whole network. Several layers "
        "go to one file each, named after the output with -edges, -components "
        "and so on added."
    )

    LAYERS = "LAYERS"
    PROFILES = "PROFILES"
    EXTENT = "EXTENT"
    FORMAT = "FORMAT"
    OUTPUT = "OUTPUT"
    LOAD = "LOAD"
    SUMMARY = "SUMMARY"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.LAYERS,
                self.tr("Layers"),
                options=[self.tr(label) for _, label in LAYERS],
                allowMultiple=True,
                defaultValue=[0, 1, 2, 3],
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.PROFILES,
                self.tr("Profiles (none chosen: every profile the package routes)"),
                options=[self.tr(label) for _, label in engine.PROFILES],
                allowMultiple=True,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterExtent(self.EXTENT, self.tr("Only within this extent"), optional=True)
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.FORMAT, self.tr("Format"), options=[self.tr(label) for _, _, label in FORMATS], defaultValue=0
            )
        )
        self.addParameter(
            QgsProcessingParameterFileDestination(
                self.OUTPUT,
                self.tr("Output file"),
                fileFilter=self.tr("GeoJSON (*.geojson);;GeoJSON sequence (*.geojsons);;CSV (*.csv)"),
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(self.LOAD, self.tr("Open the layers when done"), defaultValue=True)
        )
        self.addOutput(QgsProcessingOutputString(self.SUMMARY, self.tr("Export summary (JSON)")))

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        if not package.can_export_network:
            raise QgsProcessingException(
                self.tr(
                    "The Wayfarer library in use has no network export "
                    "(wayfarer_export_network). Use a newer library build."
                )
            )
        layers = [LAYERS[i][0] for i in self.parameterAsEnums(parameters, self.LAYERS, context)] or ["edges"]
        profiles = [engine.PROFILE_KEYS[i] for i in self.parameterAsEnums(parameters, self.PROFILES, context)]
        fmt, extension, _ = FORMATS[self.parameterAsEnum(parameters, self.FORMAT, context)]
        if fmt == "csv" and len(layers) > 1:
            feedback.pushInfo(self.tr("CSV takes one layer per file; each layer gets its own."))
        path = self.parameterAsFileOutput(parameters, self.OUTPUT, context)
        root, ext = os.path.splitext(path)
        if ext.lower() not in (".geojson", ".geojsons", ".csv", ".json"):
            root = path
        path = root + extension
        os.makedirs(os.path.dirname(os.path.abspath(path)) or ".", exist_ok=True)
        request = {"path": path, "layers": layers, "format": fmt}
        if profiles:
            request["profiles"] = profiles
        if parameters.get(self.EXTENT) not in (None, ""):
            extent = self.parameterAsExtent(parameters, self.EXTENT, context, geo.wgs84())
            if not extent.isNull() and not extent.isEmpty():
                request["bbox"] = [
                    round(extent.xMinimum(), 7),
                    round(extent.yMinimum(), 7),
                    round(extent.xMaximum(), 7),
                    round(extent.yMaximum(), 7),
                ]
        else:
            feedback.pushInfo(self.tr("No extent: exporting the whole network, which can take a while."))
        feedback.setProgressText(self.tr("Exporting the network"))
        try:
            summary = self.call(feedback, package.export_network, request)
        except native.WayfarerError as error:
            raise QgsProcessingException(self.tr("Export failed: ") + str(error))
        for item in summary.get("layers") or []:
            feedback.pushInfo("{}: {} features, {}".format(item.get("layer"), item.get("featureCount"), item.get("path")))
        for item in summary.get("connectivity") or []:
            feedback.pushInfo(
                self.tr("{}: {} usable edges, {} islands, {} unreachable edges").format(
                    item.get("profile"),
                    item.get("usableEdgeCount"),
                    item.get("componentCount"),
                    item.get("unreachableEdgeCount"),
                )
            )
        if self.parameterAsBool(parameters, self.LOAD, context):
            for item in summary.get("layers") or []:
                if not item.get("featureCount"):
                    continue
                name = "Wayfarer {}".format(item.get("layer"))
                details = QgsProcessingContext.LayerDetails(name, context.project(), name)
                layer = QgsVectorLayer(item["path"], name, "ogr")
                if layer.isValid():
                    context.temporaryLayerStore().addMapLayer(layer)
                    context.addLayerToLoadOnCompletion(layer.id(), details)
        return {self.OUTPUT: path, self.SUMMARY: json.dumps(summary)}
