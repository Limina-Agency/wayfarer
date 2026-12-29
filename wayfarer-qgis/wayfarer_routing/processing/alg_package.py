"""Compile a routing package from an OpenStreetMap extract, and read one."""

import json
import os
import tempfile
import time

from qgis.core import (
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingOutputString,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterMultipleLayers,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
)

from .. import engine, geo, native
from .base import WayfarerAlgorithm, tr

# Profiles a package can store a cost column for, and the attribute group
# each needs in the package.
COMPILE_PROFILES = [
    ("wheeled", "Car"),
    ("on_foot", "On foot"),
    ("bicycle", "Bicycle"),
    ("truck", "Truck"),
    ("tracked", "Tracked vehicle"),
    ("emergency", "Emergency vehicle"),
    ("legged", "Legged (pack animal)"),
]
PROFILE_GROUPS = {"bicycle": "bicycle", "truck": "truck"}


class CompilePackage(WayfarerAlgorithm):
    NAME = "compile_package"
    DISPLAY = "Compile routing package from OSM extract"
    GROUP = "package"
    HELP = (
        "Turns an OpenStreetMap extract (.osm.pbf, for example from "
        "download.geofabrik.de) into a Wayfarer routing package (routing.mrt), "
        "on this computer, with no server and no network.\n\n"
        "A region the size of Małopolskie (194 MiB) takes about 20 to 40 seconds "
        "and 0.5 GiB of memory; a country the size of Poland a few minutes and "
        "about 5 GiB. The low-memory setting trades speed for memory and never "
        "changes the package.\n\n"
        "An area layer keeps only the roads inside its polygons: a road with a "
        "node inside is kept whole. More extracts join the first one into one "
        "package, for an area across a border; where they overlap the newest is "
        "used, so download them on the same day.\n\n"
        "Stored profiles each get a cost column; other profiles still route, "
        "derived on first use. Bicycle and truck add the attribute groups they "
        "need. A terrain file (.wtr, from 'wayfarer terrain compile') adds "
        "climb and grades, which the walking, bicycle and truck profiles cost."
    )

    INPUT = "INPUT"
    MORE_INPUTS = "MORE_INPUTS"
    CLIP = "CLIP"
    OUTPUT = "OUTPUT"
    PROFILES = "PROFILES"
    COUNTRY = "COUNTRY"
    TIME_ZONE = "TIME_ZONE"
    MEMORY = "MEMORY"
    THREADS = "THREADS"
    TERRAIN = "TERRAIN"
    MAKE_DEFAULT = "MAKE_DEFAULT"
    PACKAGE_OUT = "PACKAGE_OUT"
    REPORT = "REPORT"

    def initAlgorithm(self, config=None):
        self.addParameter(
            QgsProcessingParameterFile(
                self.INPUT,
                self.tr("OpenStreetMap extract (.osm.pbf)"),
                behavior=QgsProcessingParameterFile.File,
                fileFilter=self.tr("OSM PBF extracts (*.osm.pbf *.pbf);;All files (*.*)"),
            )
        )
        self.addParameter(
            QgsProcessingParameterMultipleLayers(
                self.MORE_INPUTS,
                self.tr("More extracts to join, across a border (optional)"),
                layerType=QgsProcessing.TypeFile,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.CLIP,
                self.tr("Area to keep (polygons, optional)"),
                [QgsProcessing.TypeVectorPolygon],
                optional=True,
            )
        )
        add_compile_parameters(self)

    def processAlgorithm(self, parameters, context, feedback):
        lib = compiler_library()
        source = self.parameterAsFile(parameters, self.INPUT, context)
        output = self.parameterAsFileOutput(parameters, self.OUTPUT, context)
        if not output.lower().endswith(".mrt"):
            output += ".mrt"
        request = {"input": source, "output": output}
        request.update(compile_options(self, parameters, context))
        more = [path for path in self.parameterAsFileList(parameters, self.MORE_INPUTS, context) if path]
        if more:
            request["additionalInputs"] = more
        area = self.parameterAsSource(parameters, self.CLIP, context)
        feedback.pushInfo(self.tr("Compiling {} to {}").format(", ".join([source] + more), output))
        with tempfile.TemporaryDirectory(prefix="wayfarer-") as folder:
            if area is not None:
                transform = geo.to_wgs84_transform(area.sourceCrs(), context)
                request["clip"] = os.path.join(folder, "area.geojson")
                with open(request["clip"], "w", encoding="utf-8") as file:
                    json.dump(geo.polygons_geojson(area.getFeatures(), transform), file)
            report = run_compile(self, lib, request, feedback)
        for warning in report.get("inputWarnings") or []:
            feedback.pushWarning(warning)
        if self.parameterAsBool(parameters, self.MAKE_DEFAULT, context):
            engine.set_setting("packagePath", output)
        return {self.OUTPUT: output, self.REPORT: json.dumps(report)}


def compiler_library():
    """The library, refused with a clear message when it has no compiler."""
    try:
        lib = engine.library()
    except native.LibraryNotFound as error:
        raise QgsProcessingException(str(error))
    if not lib.has_compiler:
        raise QgsProcessingException(
            tr(
                "The Wayfarer library in use has no compiler. Install the plugin "
                "build that bundles the compiler, or point the plugin settings at "
                "a wayfarer-ffi-compiler library."
            )
        )
    return lib


def add_compile_parameters(alg):
    """The output, profiles and advanced compile options every compile tool
    shares; ``alg`` names them with :class:`CompilePackage`'s keys."""
    alg.addParameter(
        QgsProcessingParameterFileDestination(
            CompilePackage.OUTPUT,
            tr("Routing package"),
            fileFilter=tr("Wayfarer routing packages (*.mrt)"),
        )
    )
    alg.addParameter(
        QgsProcessingParameterEnum(
            CompilePackage.PROFILES,
            tr("Profiles to store cost columns for"),
            options=[tr(label) for _, label in COMPILE_PROFILES],
            allowMultiple=True,
            defaultValue=[0, 1],
        )
    )
    alg.addParameter(
        QgsProcessingParameterBoolean(
            CompilePackage.MAKE_DEFAULT,
            tr("Use as the default package for the Wayfarer tools"),
            defaultValue=True,
        )
    )
    advanced = [
        QgsProcessingParameterString(
            CompilePackage.COUNTRY, tr("ISO country code recorded in the package (e.g. PL)"), optional=True
        ),
        QgsProcessingParameterString(
            CompilePackage.TIME_ZONE,
            tr("Time zone for conditional restrictions (IANA, e.g. Europe/Warsaw)"),
            optional=True,
        ),
        QgsProcessingParameterEnum(
            CompilePackage.MEMORY,
            tr("Memory use"),
            options=[tr("Standard"), tr("Low (slower, same package)")],
            defaultValue=0,
        ),
        QgsProcessingParameterNumber(
            CompilePackage.THREADS,
            tr("Threads (0: all cores)"),
            type=QgsProcessingParameterNumber.Integer,
            minValue=0,
            defaultValue=0,
        ),
        QgsProcessingParameterFile(
            CompilePackage.TERRAIN,
            tr("Terrain file for climb and grades (.wtr)"),
            behavior=QgsProcessingParameterFile.File,
            fileFilter=tr("Wayfarer terrain (*.wtr)"),
            optional=True,
        ),
    ]
    for param in advanced:
        param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
        alg.addParameter(param)
    alg.addOutput(QgsProcessingOutputString(CompilePackage.REPORT, tr("Compile result (JSON)")))


def compile_options(alg, parameters, context):
    """The compile request fields from :func:`add_compile_parameters`."""
    keys = CompilePackage
    profile_indexes = alg.parameterAsEnums(parameters, keys.PROFILES, context) or [0, 1]
    profiles = [COMPILE_PROFILES[i][0] for i in profile_indexes]
    request = {"profiles": profiles}
    groups = sorted({PROFILE_GROUPS[p] for p in profiles if p in PROFILE_GROUPS})
    terrain = alg.parameterAsFile(parameters, keys.TERRAIN, context)
    if terrain:
        request["terrain"] = terrain
        groups.append("elevation")
    if groups:
        request["attributeGroups"] = groups
    country = (alg.parameterAsString(parameters, keys.COUNTRY, context) or "").strip()
    if country:
        request["country"] = country.upper()
    zone = (alg.parameterAsString(parameters, keys.TIME_ZONE, context) or "").strip()
    if zone:
        request["timeZone"] = zone
    if alg.parameterAsEnum(parameters, keys.MEMORY, context) == 1:
        request["memory"] = "low"
    threads = alg.parameterAsInt(parameters, keys.THREADS, context)
    if threads:
        request["threads"] = threads
    return request


def run_compile(alg, lib, request, feedback, progress_from=0.0):
    """Runs a compile with progress and Cancel; returns its result without
    the full report. ``progress_from`` (0 to 100) is where the bar starts,
    for tools that do work of their own first."""
    output = request["output"]
    os.makedirs(os.path.dirname(os.path.abspath(output)) or ".", exist_ok=True)
    token = lib.cancel_token()
    feedback.canceled.connect(token.cancel)
    started = time.time()
    span = 100.0 - progress_from
    try:
        job = lib.compile_start(request, token)
        last_stage = None
        while not job.is_finished():
            progress = job.progress()
            stage = progress.get("stage") or ""
            if stage != last_stage:
                feedback.setProgressText(tr("Compiling: {}").format(stage.replace("_", " ")))
                feedback.pushInfo("{:6.1f} s  {}".format(time.time() - started, stage.replace("_", " ")))
                last_stage = stage
            feedback.setProgress(progress_from + span * float(progress.get("overall") or 0.0))
            time.sleep(0.2)
        result = job.wait()
    except native.WayfarerError as error:
        if error.cancelled:
            raise QgsProcessingException(tr("Compile cancelled; no package was written."))
        raise QgsProcessingException(tr("Compile failed: ") + str(error))
    finally:
        try:
            feedback.canceled.disconnect(token.cancel)
        except TypeError:
            pass
    feedback.setProgress(100)
    feedback.pushInfo(
        tr("Package written in {:.1f} s: {} nodes, {} edges, {:.1f} MiB, dataset {}").format(
            time.time() - started,
            result.get("nodeCount"),
            result.get("edgeCount"),
            (result.get("byteLen") or 0) / 1048576.0,
            (result.get("datasetHash") or "")[:12],
        )
    )
    report = dict(result)
    report.pop("report", None)
    return report


class PackageInfo(WayfarerAlgorithm):
    NAME = "package_info"
    DISPLAY = "Routing package information"
    GROUP = "package"
    HELP = (
        "Opens a routing package and reports what it holds: graph id, dataset "
        "hash (what a study should cite, and what shared closure sets bind to), "
        "node and edge counts, data quality notes and the search-and-rescue "
        "relaxations it supports. With 'Verify' it checks every section of the "
        "file against its checksum."
    )

    VERIFY = "VERIFY"
    INFO = "INFO"
    DATASET_HASH = "DATASET_HASH"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterBoolean(
                self.VERIFY, self.tr("Verify the whole file (slower)"), defaultValue=False
            )
        )
        self.addOutput(QgsProcessingOutputString(self.INFO, self.tr("Package information (JSON)")))
        self.addOutput(QgsProcessingOutputString(self.DATASET_HASH, self.tr("Dataset hash")))

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        info = package.refresh_info()
        if self.parameterAsBool(parameters, self.VERIFY, context):
            try:
                verified = engine.library().verify(package.path)
            except native.WayfarerError as error:
                raise QgsProcessingException(self.tr("Verification failed: ") + str(error))
            info["verified"] = {k: v for k, v in verified.items() if k != "sections"}
            feedback.pushInfo(self.tr("Verified: every section matches its checksum."))
        feedback.pushInfo(self.tr("Graph: {}").format(info.get("graphId")))
        feedback.pushInfo(self.tr("Dataset hash: {}").format(info.get("datasetHash")))
        feedback.pushInfo(
            self.tr("{} nodes, {} edges, format {}").format(
                info.get("nodeCount"), info.get("edgeCount"), info.get("formatVersion")
            )
        )
        quality = info.get("quality") or {}
        for reason in quality.get("reasons") or []:
            feedback.pushInfo("  - " + reason)
        return {self.INFO: json.dumps(info, indent=2), self.DATASET_HASH: info.get("datasetHash")}
