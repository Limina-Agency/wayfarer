"""Compile a routing package from road layers edited in QGIS."""

import json
import os
import tempfile
import time
import zlib

from qgis.core import (
    QgsCoordinateTransform,
    QgsFeatureRequest,
    QgsGeometry,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingOutputNumber,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsProcessingParameterVectorLayer,
    QgsWkbTypes,
)
from qgis.PyQt.QtCore import QVariant

from .. import engine, geo, osm_pbf, road_network
from .alg_package import CompilePackage, add_compile_parameters, compile_options, compiler_library, run_compile
from .base import WayfarerAlgorithm

# Fields that describe a feature, not the road: never written as tags.
DEFAULT_SKIP_FIELDS = (
    "fid,id,ogc_fid,osm_id,osm_way_id,osm_type,full_id,z_order,other_tags,type,"
    "osm_user,osm_uid,osm_version,osm_changeset,osm_timestamp,layer_name,path"
)
# Point tags that change routing, and so are worth carrying onto road nodes.
NODE_KEYS = (
    "barrier",
    "highway",
    "railway",
    "crossing",
    "ford",
    "traffic_calming",
    "traffic_signals",
    "access",
    "motor_vehicle",
    "vehicle",
    "foot",
    "bicycle",
)


def tag_value(value):
    """A field value as an OSM tag value, or None for an empty one."""
    if value is None:
        return None
    if isinstance(value, QVariant):
        if value.isNull():
            return None
        value = value.value()
    if isinstance(value, bool):
        return "yes" if value else "no"
    if isinstance(value, float):
        if value != value:  # NaN
            return None
        return str(int(value)) if value.is_integer() else repr(value)
    text = str(value).strip()
    if not text or text == "NULL":
        return None
    return text


def tag_fields(field_names, skip):
    """``(other_tags index or None, [(index, name)] of the tag fields)`` for a
    layer's fields, worked out once per layer."""
    other = field_names.index("other_tags") if "other_tags" in field_names else None
    columns = [(i, name) for i, name in enumerate(field_names) if name.lower() not in skip]
    return other, columns


def feature_tags(feature, field_names, skip, fields=None):
    """A feature's OSM tags: GDAL's ``other_tags`` first, then every other
    field, so an edited column wins over a stale ``other_tags`` entry.
    ``fields`` is :func:`tag_fields`'s answer, when the caller has it."""
    other, columns = fields or tag_fields(field_names, skip)
    values = feature.attributes()
    tags = {}
    if other is not None:
        tags.update(road_network.parse_hstore(tag_value(values[other])))
    for index, name in columns:
        value = tag_value(values[index])
        if value is None:
            tags.pop(name, None)
        else:
            tags[name] = value
    return tags


RELATION = "relation"


def _positive_int(value):
    try:
        number = int(tag_value(value))
    except (TypeError, ValueError):
        return None
    return number if number > 0 else None


def source_way_id(feature, field_names):
    """The OSM way id a feature came from, None for a feature drawn in QGIS,
    or :data:`RELATION` for an area GDAL built from a multipolygon relation
    (its 'multipolygons' layer: ``osm_id`` set, ``osm_way_id`` empty), which
    the compiler never routes on.

    GDAL's 'lines' layer and QuickOSM keep the way id in ``osm_id`` (QuickOSM
    with ``osm_type``); GDAL's 'multipolygons' layer in ``osm_way_id``."""
    if "osm_way_id" in field_names:
        way_id = _positive_int(feature["osm_way_id"])
        if way_id is not None:
            return way_id
        if "osm_id" in field_names and _positive_int(feature["osm_id"]) is not None:
            return RELATION
        return None
    if "osm_id" not in field_names:
        return None
    if "osm_type" in field_names:
        kind = tag_value(feature["osm_type"])
        if kind and kind.lower() not in ("way", "w"):
            return RELATION if kind.lower() in ("relation", "r") else None
    return _positive_int(feature["osm_id"])


def geometry_lines(geometry):
    """A line or polygon geometry as lists of points: each line part, and
    each polygon's outer ring (a road area such as a pedestrian square)."""
    if geometry is None or geometry.isEmpty():
        return [], False
    if QgsWkbTypes.isCurvedType(geometry.wkbType()):
        geometry = QgsGeometry(geometry.constGet().segmentize())
    kind = geometry.type()
    if kind == QgsWkbTypes.LineGeometry:
        if geometry.isMultipart():
            return geometry.asMultiPolyline(), False
        return [geometry.asPolyline()], False
    if kind == QgsWkbTypes.PolygonGeometry:
        polygons = geometry.asMultiPolygon() if geometry.isMultipart() else [geometry.asPolygon()]
        return [polygon[0] for polygon in polygons if polygon], True
    return [], False


class CompileFromLayers(WayfarerAlgorithm):
    NAME = "compile_from_layers"
    DISPLAY = "Compile routing package from road layers"
    GROUP = "package"
    HELP = (
        "Builds a routing package from road layers you edited in QGIS, instead "
        "of from an OpenStreetMap extract as it was downloaded.\n\n"
        "Open an .osm.pbf in QGIS (its 'lines' layer), or load roads with "
        "QuickOSM, save them to a GeoPackage and edit them: delete roads, draw "
        "new ones, change highway, maxspeed, oneway, access or any other tag. "
        "Then run this tool on the edited layer, and on any layer of new roads "
        "beside it.\n\n"
        "Tags: every field is an OSM tag (highway, maxspeed, oneway...), and "
        "GDAL's 'other_tags' column is read too; an edited column wins over "
        "other_tags. Only lines with a highway tag (or route=ferry) are roads. "
        "A layer of your own works the same way once it has a 'highway' field. "
        "Polygons with highway=pedestrian are kept as squares people cross.\n\n"
        "Junctions: lines that share a vertex are joined there; lines that "
        "cross without one are not (bridges, tunnels). Use snapping when you "
        "draw. A line end that misses another line by less than 'Join loose "
        "line ends' metres is joined to it anyway, unless one is a bridge or "
        "tunnel or on another layer.\n\n"
        "Barriers, traffic signals and crossings come from an optional point "
        "layer (the extract's 'points' layer): a point on a road vertex gives "
        "the vertex its tags.\n\n"
        "Turn restrictions and road numbers come from the original extract when "
        "you give it: they follow the roads by their osm_id. A restriction on a "
        "road you deleted, or redrew so the roads no longer meet, is dropped "
        "and counted in the log."
    )

    ROADS = "ROADS"
    NODES = "NODES"
    ORIGINAL = "ORIGINAL"
    CONNECT_ENDS = "CONNECT_ENDS"
    SKIP_FIELDS = "SKIP_FIELDS"
    PBF_OUT = "PBF_OUT"
    WAYS = "WAYS"
    RESTRICTIONS = "RESTRICTIONS"

    def initAlgorithm(self, config=None):
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                self.ROADS,
                self.tr("Road layers (lines, and polygons for pedestrian squares)"),
                layerType=QgsProcessing.TypeVectorAnyGeometry,
            )
        )
        self.addParameter(
            QgsProcessingParameterVectorLayer(
                self.NODES,
                self.tr("Barriers, signals and crossings (points, optional)"),
                types=[QgsProcessing.TypeVectorPoint],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterFile(
                self.ORIGINAL,
                self.tr("Original OSM extract, for turn restrictions and road numbers (optional)"),
                behavior=QgsProcessingParameterFile.File,
                fileFilter=self.tr("OSM PBF extracts (*.osm.pbf *.pbf);;All files (*.*)"),
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.CONNECT_ENDS,
                self.tr("Join loose line ends to a road within (m, 0: never)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.0,
                maxValue=50.0,
                defaultValue=1.0,
            )
        )
        add_compile_parameters(self)
        advanced = [
            QgsProcessingParameterString(
                self.SKIP_FIELDS,
                self.tr("Fields that are not OSM tags (comma-separated)"),
                defaultValue=DEFAULT_SKIP_FIELDS,
            ),
            QgsProcessingParameterFileDestination(
                self.PBF_OUT,
                self.tr("Keep the OSM file written for the compiler (.osm.pbf)"),
                fileFilter=self.tr("OSM PBF (*.osm.pbf)"),
                optional=True,
                createByDefault=False,
            ),
        ]
        for param in advanced:
            param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
            self.addParameter(param)
        self.addOutput(QgsProcessingOutputNumber(self.WAYS, self.tr("Roads written")))
        self.addOutput(QgsProcessingOutputNumber(self.RESTRICTIONS, self.tr("Turn restrictions kept")))

    def processAlgorithm(self, parameters, context, feedback):
        lib = compiler_library()
        layers = self.parameterAsLayerList(parameters, self.ROADS, context)
        if not layers:
            raise QgsProcessingException(self.tr("Give at least one road layer."))
        skip = {
            name.strip().lower()
            for name in (self.parameterAsString(parameters, self.SKIP_FIELDS, context) or "").split(",")
            if name.strip()
        }
        network = road_network.RoadNetwork(
            connect_ends_m=self.parameterAsDouble(parameters, self.CONNECT_ENDS, context)
        )
        started = time.time()
        total = sum(max(layer.featureCount(), 0) for layer in layers) or 1
        done = 0
        for layer in layers:
            names = [field.name() for field in layer.fields()]
            fields = tag_fields(names, skip)
            transform = QgsCoordinateTransform(layer.crs(), geo.wgs84(), context.transformContext())
            for feature in layer.getFeatures(QgsFeatureRequest()):
                if feedback.isCanceled():
                    raise QgsProcessingException(self.tr("Cancelled."))
                done += 1
                if done % 5000 == 0:
                    feedback.setProgress(20.0 * done / total)
                tags = feature_tags(feature, names, skip, fields)
                source = source_way_id(feature, names)
                if source == RELATION or not road_network.is_road(tags):
                    network.report["linesIn"] += 1
                    network.report["linesNotRoads"] += 1
                    continue
                geometry = feature.geometry()
                if geometry is None or geometry.isEmpty():
                    continue
                geometry = QgsGeometry(geometry)
                geometry.transform(transform)
                lines, is_area = geometry_lines(geometry)
                if is_area:
                    tags.setdefault("area", "yes")
                for index, line in enumerate(lines):
                    coords = [(point.x(), point.y()) for point in line]
                    network.add_line(coords, tags, source if index == 0 else None)
        report = network.report
        feedback.pushInfo(
            self.tr("{} roads from {} features ({} not roads).").format(
                report["linesIn"] - report["linesNotRoads"], report["linesIn"], report["linesNotRoads"]
            )
        )

        nodes_layer = self.parameterAsVectorLayer(parameters, self.NODES, context)
        if nodes_layer is not None:
            names = [field.name() for field in nodes_layer.fields()]
            fields = tag_fields(names, skip)
            transform = QgsCoordinateTransform(nodes_layer.crs(), geo.wgs84(), context.transformContext())
            tolerance = max(0.5, network.connect_ends_m)
            for feature in nodes_layer.getFeatures():
                tags = feature_tags(feature, names, skip, fields)
                if not any(key in tags for key in NODE_KEYS):
                    continue
                geometry = feature.geometry()
                if geometry is None or geometry.isEmpty():
                    continue
                geometry = QgsGeometry(geometry)
                geometry.transform(transform)
                points = geometry.asMultiPoint() if geometry.isMultipart() else [geometry.asPoint()]
                for point in points:
                    network.add_node_tags(point.x(), point.y(), tags, tolerance)

        original = self.parameterAsFile(parameters, self.ORIGINAL, context)
        if original:
            feedback.setProgressText(self.tr("Reading turn restrictions from the original extract"))
            try:
                network.add_relations(osm_pbf.read_relations(original, road_network.keep_relation))
                unresolved = network.unresolved_via_nodes()
                if unresolved:
                    network.add_node_locations(osm_pbf.read_node_locations(original, unresolved))
            except (OSError, ValueError, zlib.error) as error:
                raise QgsProcessingException(self.tr("Could not read {}: {}").format(original, error))
        feedback.setProgress(25)

        nodes, ways, relations, bbox = network.build()
        if not ways:
            raise QgsProcessingException(
                self.tr("No roads to compile: no line has a 'highway' field or tag with a value.")
            )
        if report["endsConnected"]:
            feedback.pushInfo(self.tr("{} loose line ends joined to a road.").format(report["endsConnected"]))
        if report["idsRenumbered"]:
            feedback.pushInfo(
                self.tr("{} lines share an osm_id with another line (split or copied) and got new ids.").format(
                    report["idsRenumbered"]
                )
            )
        if nodes_layer is not None:
            feedback.pushInfo(
                self.tr("{} points gave their tags to a road vertex; {} were on no road.").format(
                    report["nodeTagsApplied"], report["nodeTagsUnmatched"]
                )
            )
        if original:
            feedback.pushInfo(
                self.tr(
                    "{} turn restrictions and road routes kept, {} dropped "
                    "(their roads were deleted or no longer meet)."
                ).format(
                    report["relationsKept"], report["relationsDropped"]
                )
            )
            if report["relationsDropped"]:
                feedback.pushWarning(
                    self.tr("{} turn restrictions or road routes could not follow the edits.").format(
                        report["relationsDropped"]
                    )
                )
        else:
            feedback.pushInfo(
                self.tr("No original extract given: the package has no turn restrictions.")
            )

        output = self.parameterAsFileOutput(parameters, CompilePackage.OUTPUT, context)
        if not output.lower().endswith(".mrt"):
            output += ".mrt"
        keep_pbf = self.parameterAsFileOutput(parameters, self.PBF_OUT, context)
        temp_dir = None
        if keep_pbf:
            pbf_path = keep_pbf
            os.makedirs(os.path.dirname(os.path.abspath(pbf_path)) or ".", exist_ok=True)
        else:
            temp_dir = tempfile.mkdtemp(prefix="wayfarer-layers-")
            pbf_path = os.path.join(temp_dir, "roads.osm.pbf")
        try:
            osm_pbf.write_pbf(pbf_path, nodes, ways, relations, bbox)
            feedback.pushInfo(
                self.tr("Wrote {} nodes, {} ways and {} relations in {:.1f} s.").format(
                    len(nodes), len(ways), len(relations), time.time() - started
                )
            )
            feedback.setProgress(30)
            graph_id = os.path.basename(output)
            if graph_id.lower().endswith(".mrt"):
                graph_id = graph_id[:-4]
            request = {"input": pbf_path, "output": output, "graphId": graph_id or "roads"}
            request.update(compile_options(self, parameters, context))
            result = run_compile(self, lib, request, feedback, progress_from=30.0)
        finally:
            if temp_dir is not None:
                try:
                    os.remove(pbf_path)
                except OSError:
                    pass
                try:
                    os.rmdir(temp_dir)
                except OSError:
                    pass
        if self.parameterAsBool(parameters, CompilePackage.MAKE_DEFAULT, context):
            engine.set_setting("packagePath", output)
        result["layers"] = dict(report)
        outputs = {
            CompilePackage.OUTPUT: output,
            CompilePackage.REPORT: json.dumps(result),
            self.WAYS: len(ways),
            self.RESTRICTIONS: sum(
                1 for _, tags, _ in relations if tags.get("type", "").startswith("restriction")
            ),
        }
        if keep_pbf:
            outputs[self.PBF_OUT] = keep_pbf
        return outputs
