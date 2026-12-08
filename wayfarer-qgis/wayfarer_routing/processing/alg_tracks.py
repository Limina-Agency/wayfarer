"""GPS tracks and points on the road network: map matching and snapping."""

import datetime

from qgis.core import (
    QgsFeature,
    QgsFeatureRequest,
    QgsGeometry,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsWkbTypes,
)

from .. import geo
from .base import (
    WayfarerAlgorithm,
    copy_field,
    double_field,
    fields_of,
    id_field_like,
    int_field,
    long_field,
    string_field,
)


def to_ms(value):
    """A date/time attribute (QDateTime, datetime, ISO text or epoch number)
    as UTC milliseconds, or None."""
    if value is None:
        return None
    if hasattr(value, "isNull") and value.isNull():
        return None
    if hasattr(value, "toMSecsSinceEpoch"):
        return int(value.toMSecsSinceEpoch())
    if isinstance(value, datetime.datetime):
        if value.tzinfo is None:
            value = value.replace(tzinfo=datetime.timezone.utc)
        return int(value.timestamp() * 1000)
    if isinstance(value, (int, float)):
        # Seconds or milliseconds since the epoch.
        return int(value * 1000) if value < 1e11 else int(value)
    text = str(value).strip()
    if not text:
        return None
    try:
        parsed = datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.timezone.utc)
    return int(parsed.timestamp() * 1000)


class MapMatch(WayfarerAlgorithm):
    NAME = "map_match"
    DISPLAY = "Map-match GPS tracks"
    GROUP = "tracks"
    HELP = (
        "Snaps GPS tracks to the roads they followed: fleet logs, field team "
        "tracks, survey drives. Give either a point layer (one point per fix, "
        "with a track field to tell tracks apart and an order or time field), or "
        "a line layer (each line's vertices are its fixes).\n\n"
        "Outputs the matched paths (one line per continuous stretch; a long gap "
        "or a jump starts a new one) and every fix with where it matched, how "
        "far from the road, and why a fix was rejected (outlier, no road)."
    )

    INPUT = "INPUT"
    TRACK_FIELD = "TRACK_FIELD"
    ORDER_FIELD = "ORDER_FIELD"
    TIME_FIELD = "TIME_FIELD"
    ACCURACY = "ACCURACY"
    PATHS = "PATHS"
    SAMPLES = "SAMPLES"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.INPUT,
                self.tr("GPS fixes (points) or tracks (lines)"),
                [QgsProcessing.TypeVectorPoint, QgsProcessing.TypeVectorLine],
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.TRACK_FIELD, self.tr("Track id field"), parentLayerParameterName=self.INPUT, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ORDER_FIELD, self.tr("Order field (points)"), parentLayerParameterName=self.INPUT, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.TIME_FIELD,
                self.tr("Time field (points; improves matching)"),
                parentLayerParameterName=self.INPUT,
                optional=True,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterNumber(
                self.ACCURACY,
                self.tr("GPS accuracy (m)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=1.0,
                maxValue=500.0,
                defaultValue=5.0,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.PATHS, self.tr("Matched paths"), QgsProcessing.TypeVectorLine)
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.SAMPLES, self.tr("Matched fixes"), QgsProcessing.TypeVectorPoint)
        )

    def _tracks(self, source, context, feedback, track_field, order_field, time_field):
        """The tracks as {track id: [(sample dict, original index)]}."""
        transform = geo.to_wgs84_transform(source.sourceCrs(), context)
        tracks = {}
        order = []
        if source.wkbType() and QgsWkbTypes.geometryType(source.wkbType()) == QgsWkbTypes.LineGeometry:
            for feature in source.getFeatures():
                key = geo.feature_id_value(feature, track_field)
                parts = geo.geometry_parts_wgs84(feature.geometry(), transform)
                samples = []
                for _, pts, _ in parts:
                    for p in pts:
                        samples.append({"position": geo.geo_point(p)})
                if key not in tracks:
                    tracks[key] = []
                    order.append(key)
                tracks[key].extend(samples)
            return tracks, order
        request = QgsFeatureRequest()
        sort_field = order_field or time_field
        if sort_field:
            request.addOrderBy('"{}"'.format(sort_field.replace('"', '""')), True)
        for feature in source.getFeatures(request):
            if feedback.isCanceled():
                break
            point, _ = geo.representative_point(feature.geometry())
            if point is None:
                continue
            key = feature[track_field] if track_field else None
            sample = {"position": geo.geo_point(transform.transform(point))}
            if time_field:
                ms = to_ms(feature[time_field])
                if ms is not None:
                    sample["sampledAtMs"] = ms
            if key not in tracks:
                tracks[key] = []
                order.append(key)
            tracks[key].append(sample)
        return tracks, order

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        track_field = self.parameterAsString(parameters, self.TRACK_FIELD, context) or None
        order_field = self.parameterAsString(parameters, self.ORDER_FIELD, context) or None
        time_field = self.parameterAsString(parameters, self.TIME_FIELD, context) or None
        accuracy = self.parameterAsDouble(parameters, self.ACCURACY, context)
        profile = self.profile(parameters, context)
        tracks, order = self._tracks(source, context, feedback, track_field, order_field, time_field)
        track_def = id_field_like(source, track_field, "trackId") if track_field else string_field("trackId")
        path_fields = fields_of(
            track_def,
            int_field("part"),
            int_field("firstSample"),
            int_field("lastSample"),
            int_field("matchedSamples"),
            double_field("distanceM"),
            double_field("durationS"),
            string_field("breakReason"),
        )
        sample_fields = fields_of(
            copy_field(track_def),
            int_field("sampleIndex"),
            string_field("status"),
            double_field("snapDistanceM"),
            double_field("confidence"),
            int_field("part"),
            long_field("edgeId"),
        )
        paths, paths_dest = self.sink(parameters, self.PATHS, context, path_fields, QgsWkbTypes.LineString)
        samples_sink, samples_dest = self.sink(parameters, self.SAMPLES, context, sample_fields, QgsWkbTypes.Point)
        options = {"gpsSigmaM": accuracy}
        if accuracy > 37:
            options["maxCorrelationDistanceM"] = int(min(10000, accuracy * 2))
        for number, key in enumerate(order):
            if feedback.isCanceled():
                break
            samples = tracks[key]
            if len(samples) < 2:
                feedback.pushWarning(self.tr("Track {} has fewer than two fixes.").format(key))
                continue
            request = {"samples": samples, "profile": profile, "options": options}
            result, error = self.try_call(feedback, package.map_match, request)
            if error is not None:
                feedback.pushWarning(self.tr("Track {}: {}").format(key, error))
                continue
            for part, sub in enumerate(result.get("subPaths") or []):
                feature = QgsFeature(path_fields)
                feature["trackId"] = key
                feature["part"] = part
                feature["firstSample"] = sub.get("firstSampleIndex")
                feature["lastSample"] = sub.get("lastSampleIndex")
                feature["matchedSamples"] = sub.get("matchedSampleCount")
                feature["distanceM"] = round(sub.get("distanceMeters") or 0.0, 1)
                if sub.get("durationS") is not None:
                    feature["durationS"] = round(sub["durationS"], 1)
                feature["breakReason"] = sub.get("breakReason")
                line = geo.line_geometry(sub.get("geometry") or [])
                if line is not None:
                    feature.setGeometry(line)
                self.add_feature(paths, feature)
            for sample in result.get("samples") or []:
                feature = QgsFeature(sample_fields)
                feature["trackId"] = key
                feature["sampleIndex"] = sample["sampleIndex"]
                feature["status"] = "matched"
                feature["snapDistanceM"] = round(sample.get("distanceMeters") or 0.0, 2)
                feature["confidence"] = sample.get("confidence")
                feature["part"] = sample.get("subPathIndex")
                feature["edgeId"] = sample.get("matchedEdgeId")
                feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(sample["snappedPosition"])))
                self.add_feature(samples_sink, feature)
            for sample in result.get("rejectedSamples") or []:
                feature = QgsFeature(sample_fields)
                feature["trackId"] = key
                feature["sampleIndex"] = sample["sampleIndex"]
                feature["status"] = sample.get("reason") or "rejected"
                feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(sample["rawPosition"])))
                self.add_feature(samples_sink, feature)
            feedback.pushInfo(
                self.tr("Track {}: {} of {} fixes matched.").format(
                    key, result.get("matchedSampleCount"), result.get("sampleCount")
                )
            )
            feedback.setProgress(100.0 * (number + 1) / max(1, len(order)))
        return {self.PATHS: paths_dest, self.SAMPLES: samples_dest}



class SnapPoints(WayfarerAlgorithm):
    NAME = "snap_points"
    DISPLAY = "Snap points to roads"
    GROUP = "tracks"
    HELP = (
        "Moves each point to where a route for the chosen profile would start: "
        "the nearest road that profile may use, weighing distance, road class, "
        "access and how well the road connects. Points with no road within the "
        "radius are kept in place with snapped = 0. Useful to check where "
        "addresses, incidents or facilities meet the network before an analysis."
    )

    INPUT = "INPUT"
    ID_FIELD = "ID_FIELD"
    RADIUS = "RADIUS"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.INPUT, self.tr("Points"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(self.ID_FIELD, self.tr("Id field"), parentLayerParameterName=self.INPUT, optional=True)
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterNumber(
                self.RADIUS,
                self.tr("Search radius (m)"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=1,
                maxValue=10000,
                defaultValue=200,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("Snapped points"), QgsProcessing.TypeVectorPoint)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        id_field = self.parameterAsString(parameters, self.ID_FIELD, context) or None
        radius = self.parameterAsInt(parameters, self.RADIUS, context)
        profile = self.profile(parameters, context)
        points = geo.read_points(source, context, id_field, feedback)
        fields = fields_of(
            id_field_like(source, id_field, "id"),
            int_field("snapped"),
            double_field("snapDistanceM"),
            long_field("edgeId"),
            int_field("headingDeg"),
            string_field("road"),
            double_field("confidence"),
        )
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.Point)
        unsnapped = 0
        for number, (pid, point, _) in enumerate(points):
            if feedback.isCanceled():
                break
            try:
                result = package.snap({"point": point, "profile": profile, "maxDistanceM": radius, "candidateLimit": 1})
            except Exception as error:
                raise QgsProcessingException(str(error))
            feature = QgsFeature(fields)
            feature["id"] = pid
            candidates = result.get("candidates") or []
            if candidates:
                best = candidates[0]
                feature["snapped"] = 1
                feature["snapDistanceM"] = round(best["distanceM"], 2)
                feature["edgeId"] = best["edgeId"]
                feature["headingDeg"] = best.get("headingDeg")
                feature["road"] = best.get("roadGroupKey")
                feature["confidence"] = best.get("confidence")
                feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(best["snappedPoint"])))
            else:
                unsnapped += 1
                feature["snapped"] = 0
                feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(point)))
            self.add_feature(sink, feature)
            feedback.setProgress(100.0 * (number + 1) / max(1, len(points)))
        if unsnapped:
            feedback.pushWarning(self.tr("{} points have no road within {} m.").format(unsnapped, radius))
        return {self.OUTPUT: dest}

