"""Compile a routing package from an OpenStreetMap extract, and read one."""

import json
import os
import time

from qgis.core import (
    QgsProcessingException,
    QgsProcessingOutputString,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFile,
    QgsProcessingParameterFileDestination,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
)

from .. import engine, native
from .base import WayfarerAlgorithm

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
        "Stored profiles each get a cost column; other profiles still route, "
        "derived on first use. Bicycle and truck add the attribute groups they "
        "need. A terrain file (.wtr, from 'wayfarer terrain compile') adds "
        "climb and grades, which the bicycle and truck profiles cost."
    )

    INPUT = "INPUT"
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
            QgsProcessingParameterFileDestination(
                self.OUTPUT,
                self.tr("Routing package"),
                fileFilter=self.tr("Wayfarer routing packages (*.mrt)"),
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.PROFILES,
                self.tr("Profiles to store cost columns for"),
                options=[self.tr(label) for _, label in COMPILE_PROFILES],
                allowMultiple=True,
                defaultValue=[0, 1],
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                self.MAKE_DEFAULT,
                self.tr("Use as the default package for the Wayfarer tools"),
                defaultValue=True,
            )
        )
        advanced = [
            QgsProcessingParameterString(
                self.COUNTRY, self.tr("ISO country code recorded in the package (e.g. PL)"), optional=True
            ),
            QgsProcessingParameterString(
                self.TIME_ZONE,
                self.tr("Time zone for conditional restrictions (IANA, e.g. Europe/Warsaw)"),
                optional=True,
            ),
            QgsProcessingParameterEnum(
                self.MEMORY,
                self.tr("Memory use"),
                options=[self.tr("Standard"), self.tr("Low (slower, same package)")],
                defaultValue=0,
            ),
            QgsProcessingParameterNumber(
                self.THREADS,
                self.tr("Threads (0: all cores)"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=0,
                defaultValue=0,
            ),
            QgsProcessingParameterFile(
                self.TERRAIN,
                self.tr("Terrain file for climb and grades (.wtr)"),
                behavior=QgsProcessingParameterFile.File,
                fileFilter=self.tr("Wayfarer terrain (*.wtr)"),
                optional=True,
            ),
        ]
        for param in advanced:
            param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
            self.addParameter(param)
        self.addOutput(QgsProcessingOutputString(self.REPORT, self.tr("Compile result (JSON)")))

    def processAlgorithm(self, parameters, context, feedback):
        try:
            lib = engine.library()
        except native.LibraryNotFound as error:
            raise QgsProcessingException(str(error))
        if not lib.has_compiler:
            raise QgsProcessingException(
                self.tr(
                    "The Wayfarer library in use has no compiler. Install the plugin "
                    "build that bundles the compiler, or point the plugin settings at "
                    "a wayfarer-ffi-compiler library."
                )
            )
        source = self.parameterAsFile(parameters, self.INPUT, context)
        output = self.parameterAsFileOutput(parameters, self.OUTPUT, context)
        if not output.lower().endswith(".mrt"):
            output += ".mrt"
        profile_indexes = self.parameterAsEnums(parameters, self.PROFILES, context) or [0, 1]
        profiles = [COMPILE_PROFILES[i][0] for i in profile_indexes]
        request = {"input": source, "output": output, "profiles": profiles}
        groups = sorted({PROFILE_GROUPS[p] for p in profiles if p in PROFILE_GROUPS})
        terrain = self.parameterAsFile(parameters, self.TERRAIN, context)
        if terrain:
            request["terrain"] = terrain
            groups.append("elevation")
        if groups:
            request["attributeGroups"] = groups
        country = (self.parameterAsString(parameters, self.COUNTRY, context) or "").strip()
        if country:
            request["country"] = country.upper()
        zone = (self.parameterAsString(parameters, self.TIME_ZONE, context) or "").strip()
        if zone:
            request["timeZone"] = zone
        if self.parameterAsEnum(parameters, self.MEMORY, context) == 1:
            request["memory"] = "low"
        threads = self.parameterAsInt(parameters, self.THREADS, context)
        if threads:
            request["threads"] = threads
        os.makedirs(os.path.dirname(os.path.abspath(output)) or ".", exist_ok=True)

        feedback.pushInfo(self.tr("Compiling {} to {}").format(source, output))
        token = lib.cancel_token()
        feedback.canceled.connect(token.cancel)
        started = time.time()
        try:
            job = lib.compile_start(request, token)
            last_stage = None
            while not job.is_finished():
                progress = job.progress()
                stage = progress.get("stage")
                if stage != last_stage:
                    feedback.setProgressText(self.tr("Compiling: {}").format(stage.replace("_", " ")))
                    feedback.pushInfo(
                        "{:6.1f} s  {}".format(time.time() - started, stage.replace("_", " "))
                    )
                    last_stage = stage
                feedback.setProgress(100.0 * float(progress.get("overall") or 0.0))
                time.sleep(0.2)
            result = job.wait()
        except native.WayfarerError as error:
            if error.cancelled:
                raise QgsProcessingException(self.tr("Compile cancelled; no package was written."))
            raise QgsProcessingException(self.tr("Compile failed: ") + str(error))
        finally:
            try:
                feedback.canceled.disconnect(token.cancel)
            except TypeError:
                pass
        feedback.setProgress(100)
        feedback.pushInfo(
            self.tr("Package written in {:.1f} s: {} nodes, {} edges, {:.1f} MiB, dataset {}").format(
                time.time() - started,
                result.get("nodeCount"),
                result.get("edgeCount"),
                (result.get("byteLen") or 0) / 1048576.0,
                (result.get("datasetHash") or "")[:12],
            )
        )
        if self.parameterAsBool(parameters, self.MAKE_DEFAULT, context):
            engine.set_setting("packagePath", output)
        report = dict(result)
        report.pop("report", None)
        return {self.OUTPUT: output, self.REPORT: json.dumps(report)}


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
