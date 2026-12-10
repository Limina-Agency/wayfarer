"""A small ctypes binding to the Wayfarer C library (libwayfarer_ffi).

It has no QGIS import, so it runs (and is tested) in any Python 3.9+. Every
request and result is the JSON the C ABI documents in ``wayfarer.h`` and
``schema/``; this module turns them into Python dicts and failures into
:class:`WayfarerError`.

Library lookup, first match wins:

1. the ``path`` given to :class:`Library`;
2. the ``WAYFARER_LIBRARY`` environment variable;
3. a library bundled with the plugin, in ``lib/<platform>/`` (see
   :func:`platform_tag`) or ``lib/`` next to this file;
4. the platform's library search path (``ctypes.util.find_library``).

The compiler calls (``compile_start``) need the library's compiler build,
and the ``sar_*`` calls its SAR build; :attr:`Library.has_compiler` and
:attr:`Library.has_sar` say whether the loaded library has them.
"""

import ctypes
import ctypes.util
import json
import os
import sys
import threading

ABI_VERSION = 1

OK = 0
INVALID_ARGUMENT = 1
PACKAGE_ERROR = 2
ROUTE_ERROR = 3
INTERNAL_ERROR = 4
CANCELLED = 5
COMPILE_ERROR = 6

_STATUS_NAMES = {
    INVALID_ARGUMENT: "invalid_argument",
    PACKAGE_ERROR: "package_error",
    ROUTE_ERROR: "route_error",
    INTERNAL_ERROR: "internal_error",
    CANCELLED: "cancelled",
    COMPILE_ERROR: "compile_error",
}


def library_file_names():
    """The file names the library has on this platform, most likely first."""
    if sys.platform.startswith("win"):
        return ["wayfarer_ffi.dll"]
    if sys.platform == "darwin":
        return ["libwayfarer_ffi.dylib"]
    return ["libwayfarer_ffi.so"]


def platform_tag():
    """This platform's folder under ``lib/``: ``linux-x86_64``,
    ``linux-aarch64``, ``windows-x86_64``, ``macos-arm64``, ..."""
    import platform

    machine = platform.machine().lower()
    machine = {"amd64": "x86_64", "x64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    if sys.platform.startswith("win"):
        system = "windows"
    elif sys.platform == "darwin":
        system = "macos"
        machine = "arm64" if machine == "aarch64" else machine
    else:
        system = "linux"
    return "{}-{}".format(system, machine)


def bundled_library_dir():
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib")


def find_library(path=None):
    """The path of the library to load, or None when there is none."""
    candidates = []
    if path:
        candidates.append(path)
    env = os.environ.get("WAYFARER_LIBRARY")
    if env:
        candidates.append(env)
    for name in library_file_names():
        candidates.append(os.path.join(bundled_library_dir(), platform_tag(), name))
        candidates.append(os.path.join(bundled_library_dir(), name))
    for candidate in candidates:
        if os.path.isdir(candidate):
            for name in library_file_names():
                inner = os.path.join(candidate, name)
                if os.path.isfile(inner):
                    return inner
        elif os.path.isfile(candidate):
            return candidate
    found = ctypes.util.find_library("wayfarer_ffi")
    return found


class WayfarerError(Exception):
    """A call that returned a status other than OK.

    ``status`` is the C status code, ``code`` the JSON error's "code" (such
    as ``no_candidate``, ``no_path`` or ``cancelled``), and ``payload`` the
    whole error object, with route failures' "diagnostics".
    """

    def __init__(self, status, payload):
        self.status = status
        self.payload = payload if isinstance(payload, dict) else {}
        self.code = self.payload.get("code") or _STATUS_NAMES.get(status, "error")
        message = self.payload.get("message") or str(payload)
        super().__init__("{}: {}".format(self.code, message))

    @property
    def cancelled(self):
        return self.status == CANCELLED


class LibraryNotFound(RuntimeError):
    pass


class Library:
    """The loaded C library. One per process is enough: see :func:`load`."""

    def __init__(self, path=None):
        resolved = find_library(path)
        if not resolved:
            raise LibraryNotFound(
                "The Wayfarer C library (libwayfarer_ffi) was not found. Set its "
                "path in the plugin settings or the WAYFARER_LIBRARY variable."
            )
        try:
            self._lib = ctypes.CDLL(resolved)
        except OSError as error:
            raise LibraryNotFound(
                "Could not load the Wayfarer C library at {}: {}".format(resolved, error)
            )
        self.path = resolved
        self._declare()
        abi = self._lib.wayfarer_abi_version()
        if abi != ABI_VERSION:
            raise LibraryNotFound(
                "The Wayfarer C library at {} has ABI {} but this plugin needs ABI {}.".format(
                    resolved, abi, ABI_VERSION
                )
            )
        self.versions = self._take_string(self._lib.wayfarer_versions(), parse=True)
        self.has_compiler = bool(self.versions.get("compiler")) and hasattr(
            self._lib, "wayfarer_compile_start"
        )
        self.has_sar = bool(self.versions.get("sar")) and hasattr(self._lib, "wayfarer_sar_reach")

    # -- declarations -----------------------------------------------------

    def _declare(self):
        lib = self._lib
        c_char_p = ctypes.c_char_p
        out = ctypes.POINTER(ctypes.c_void_p)
        lib.wayfarer_abi_version.restype = ctypes.c_uint32
        lib.wayfarer_abi_version.argtypes = []
        lib.wayfarer_versions.restype = ctypes.c_void_p
        lib.wayfarer_versions.argtypes = []
        lib.wayfarer_string_free.restype = None
        lib.wayfarer_string_free.argtypes = [ctypes.c_void_p]
        handle_out = ctypes.POINTER(ctypes.c_void_p)
        lib.wayfarer_open.restype = ctypes.c_int32
        lib.wayfarer_open.argtypes = [c_char_p, c_char_p, handle_out, out]
        if sys.platform.startswith("win") and hasattr(lib, "wayfarer_open_w"):
            lib.wayfarer_open_w.restype = ctypes.c_int32
            lib.wayfarer_open_w.argtypes = [ctypes.c_wchar_p, c_char_p, handle_out, out]
            lib.wayfarer_verify_w.restype = ctypes.c_int32
            lib.wayfarer_verify_w.argtypes = [ctypes.c_wchar_p, out]
        lib.wayfarer_close.restype = None
        lib.wayfarer_close.argtypes = [ctypes.c_void_p]
        lib.wayfarer_info.restype = ctypes.c_int32
        lib.wayfarer_info.argtypes = [ctypes.c_void_p, out]
        lib.wayfarer_verify.restype = ctypes.c_int32
        lib.wayfarer_verify.argtypes = [c_char_p, out]
        lib.wayfarer_cancel_token_new.restype = ctypes.c_void_p
        lib.wayfarer_cancel_token_new.argtypes = [ctypes.c_uint64]
        lib.wayfarer_cancel_token_cancel.restype = None
        lib.wayfarer_cancel_token_cancel.argtypes = [ctypes.c_void_p]
        lib.wayfarer_cancel_token_free.restype = None
        lib.wayfarer_cancel_token_free.argtypes = [ctypes.c_void_p]
        # Requests with a cancel token: (package, json, cancel, out).
        for name in (
            "wayfarer_route_with_cancel",
            "wayfarer_matrix_with_cancel",
            "wayfarer_isochrone_with_cancel",
            "wayfarer_area_isochrone_with_cancel",
            "wayfarer_map_match",
            "wayfarer_nearest",
            "wayfarer_optimize_trip",
            "wayfarer_sar_reach",
            "wayfarer_sar_plan_teams",
            "wayfarer_export_network",
            "wayfarer_scenario",
            "wayfarer_criticality",
            "wayfarer_travel_time_raster",
        ):
            if hasattr(lib, name):
                fn = getattr(lib, name)
                fn.restype = ctypes.c_int32
                fn.argtypes = [ctypes.c_void_p, c_char_p, ctypes.c_void_p, out]
        # Requests without one: (package, json, out).
        for name in ("wayfarer_snap", "wayfarer_project", "wayfarer_sar_coverage"):
            if hasattr(lib, name):
                fn = getattr(lib, name)
                fn.restype = ctypes.c_int32
                fn.argtypes = [ctypes.c_void_p, c_char_p, out]
        if hasattr(lib, "wayfarer_compile_start"):
            lib.wayfarer_compile_start.restype = ctypes.c_int32
            lib.wayfarer_compile_start.argtypes = [c_char_p, ctypes.c_void_p, handle_out, out]
            lib.wayfarer_compile_progress.restype = ctypes.c_int32
            lib.wayfarer_compile_progress.argtypes = [ctypes.c_void_p, out]
            lib.wayfarer_compile_is_finished.restype = ctypes.c_int32
            lib.wayfarer_compile_is_finished.argtypes = [ctypes.c_void_p]
            lib.wayfarer_compile_wait.restype = ctypes.c_int32
            lib.wayfarer_compile_wait.argtypes = [ctypes.c_void_p, out]
            lib.wayfarer_compile_free.restype = None
            lib.wayfarer_compile_free.argtypes = [ctypes.c_void_p]

    # -- helpers ----------------------------------------------------------

    def _take_string(self, pointer, parse=False):
        if not pointer:
            return {} if parse else ""
        try:
            text = ctypes.string_at(pointer).decode("utf-8")
        finally:
            self._lib.wayfarer_string_free(pointer)
        return json.loads(text) if parse else text

    def _check(self, status, out):
        payload = self._take_string(out.value, parse=False)
        try:
            data = json.loads(payload) if payload else {}
        except ValueError:
            data = {"code": "internal_error", "message": payload}
        if status != OK:
            raise WayfarerError(status, data)
        return data

    @staticmethod
    def _encode(value):
        if value is None:
            return None
        if isinstance(value, (dict, list)):
            value = json.dumps(value, separators=(",", ":"))
        return value.encode("utf-8")

    # -- calls ------------------------------------------------------------

    def open(self, path, options=None):
        """Opens a package: a :class:`Package`, with its info in ``.info``."""
        handle = ctypes.c_void_p()
        out = ctypes.c_void_p()
        opts = self._encode(options)
        if sys.platform.startswith("win") and hasattr(self._lib, "wayfarer_open_w"):
            status = self._lib.wayfarer_open_w(
                str(path), opts, ctypes.byref(handle), ctypes.byref(out)
            )
        else:
            status = self._lib.wayfarer_open(
                os.fsencode(str(path)) if not isinstance(path, bytes) else path,
                opts,
                ctypes.byref(handle),
                ctypes.byref(out),
            )
        info = self._check(status, out)
        return Package(self, handle.value, str(path), info)

    def verify(self, path):
        out = ctypes.c_void_p()
        if sys.platform.startswith("win") and hasattr(self._lib, "wayfarer_verify_w"):
            status = self._lib.wayfarer_verify_w(str(path), ctypes.byref(out))
        else:
            status = self._lib.wayfarer_verify(os.fsencode(str(path)), ctypes.byref(out))
        return self._check(status, out)

    def cancel_token(self, timeout_ms=0):
        return CancelToken(self, timeout_ms)

    def compile_start(self, request, cancel=None):
        """Starts a compile of a CompileRequest; a :class:`CompileJob`."""
        if not self.has_compiler:
            raise WayfarerError(
                INVALID_ARGUMENT,
                {
                    "code": "unsupported",
                    "message": "this build of the Wayfarer library has no compiler; "
                    "use the wayfarer-ffi-compiler build",
                },
            )
        handle = ctypes.c_void_p()
        out = ctypes.c_void_p()
        status = self._lib.wayfarer_compile_start(
            self._encode(request),
            cancel._ptr if cancel is not None else None,
            ctypes.byref(handle),
            ctypes.byref(out),
        )
        progress = self._check(status, out)
        return CompileJob(self, handle.value, progress)


class CancelToken:
    """Stops the requests it is passed to; ``cancel()`` from any thread."""

    def __init__(self, library, timeout_ms=0):
        self._library = library
        self._ptr = library._lib.wayfarer_cancel_token_new(int(timeout_ms))
        self._lock = threading.Lock()

    def cancel(self):
        with self._lock:
            if self._ptr:
                self._library._lib.wayfarer_cancel_token_cancel(self._ptr)

    def free(self):
        with self._lock:
            if self._ptr:
                self._library._lib.wayfarer_cancel_token_free(self._ptr)
                self._ptr = None

    def __del__(self):
        try:
            self.free()
        except Exception:
            pass


class CompileJob:
    """A compile running on a library thread."""

    def __init__(self, library, ptr, first_progress):
        self._library = library
        self._ptr = ptr
        self.first_progress = first_progress

    def progress(self):
        out = ctypes.c_void_p()
        status = self._library._lib.wayfarer_compile_progress(self._ptr, ctypes.byref(out))
        return self._library._check(status, out)

    def is_finished(self):
        return bool(self._library._lib.wayfarer_compile_is_finished(self._ptr))

    def wait(self):
        out = ctypes.c_void_p()
        status = self._library._lib.wayfarer_compile_wait(self._ptr, ctypes.byref(out))
        return self._library._check(status, out)

    def free(self):
        if self._ptr:
            self._library._lib.wayfarer_compile_free(self._ptr)
            self._ptr = None

    def __del__(self):
        try:
            self.free()
        except Exception:
            pass


class Package:
    """An open routing package. Requests on it may run on several threads."""

    def __init__(self, library, ptr, path, info):
        self._library = library
        self._ptr = ptr
        self.path = path
        self.info = info

    @property
    def library(self):
        return self._library

    def close(self):
        if self._ptr:
            self._library._lib.wayfarer_close(self._ptr)
            self._ptr = None

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass

    def _require_open(self):
        if not self._ptr:
            raise WayfarerError(INVALID_ARGUMENT, {"code": "closed", "message": "package is closed"})

    def _call_cancel(self, name, request, cancel):
        self._require_open()
        fn = getattr(self._library._lib, name, None)
        if fn is None:
            raise WayfarerError(
                INVALID_ARGUMENT,
                {"code": "unsupported", "message": "this build of the library has no " + name},
            )
        out = ctypes.c_void_p()
        status = fn(
            self._ptr,
            self._library._encode(request),
            cancel._ptr if cancel is not None else None,
            ctypes.byref(out),
        )
        return self._library._check(status, out)

    def _call_plain(self, name, request):
        self._require_open()
        fn = getattr(self._library._lib, name, None)
        if fn is None:
            raise WayfarerError(
                INVALID_ARGUMENT,
                {"code": "unsupported", "message": "this build of the library has no " + name},
            )
        out = ctypes.c_void_p()
        status = fn(self._ptr, self._library._encode(request), ctypes.byref(out))
        return self._library._check(status, out)

    def refresh_info(self):
        self._require_open()
        out = ctypes.c_void_p()
        status = self._library._lib.wayfarer_info(self._ptr, ctypes.byref(out))
        self.info = self._library._check(status, out)
        return self.info

    def route(self, request, cancel=None):
        return self._call_cancel("wayfarer_route_with_cancel", request, cancel)

    def matrix(self, request, cancel=None):
        return self._call_cancel("wayfarer_matrix_with_cancel", request, cancel)

    def isochrone(self, request, cancel=None):
        return self._call_cancel("wayfarer_isochrone_with_cancel", request, cancel)

    def area_isochrone(self, request, cancel=None):
        return self._call_cancel("wayfarer_area_isochrone_with_cancel", request, cancel)

    def map_match(self, request, cancel=None):
        return self._call_cancel("wayfarer_map_match", request, cancel)

    def nearest(self, request, cancel=None):
        return self._call_cancel("wayfarer_nearest", request, cancel)

    def optimize_trip(self, request, cancel=None):
        return self._call_cancel("wayfarer_optimize_trip", request, cancel)

    def snap(self, request):
        return self._call_plain("wayfarer_snap", request)

    def project(self, request):
        return self._call_plain("wayfarer_project", request)

    def export_network(self, request, cancel=None):
        """Writes the road network and data-quality layers to the request's
        "path"; a summary. Libraries without the call raise ``unsupported``."""
        return self._call_cancel("wayfarer_export_network", request, cancel)

    @property
    def can_export_network(self):
        return hasattr(self._library._lib, "wayfarer_export_network")

    def scenario(self, request, cancel=None):
        """Runs a base matrix, nearest or isochrone request without and with
        the request's overlays; the comparison. Libraries without the call
        raise ``unsupported``."""
        return self._call_cancel("wayfarer_scenario", request, cancel)

    @property
    def can_scenario(self):
        return hasattr(self._library._lib, "wayfarer_scenario")

    def criticality(self, request, cancel=None):
        """Closes each candidate road in turn and ranks them by what that
        costs the request's trips. Libraries without the call raise
        ``unsupported``."""
        return self._call_cancel("wayfarer_criticality", request, cancel)

    @property
    def can_criticality(self):
        return hasattr(self._library._lib, "wayfarer_criticality")

    def travel_time_raster(self, request, cancel=None):
        """Writes a travel-time GeoTIFF to the request's "path"; its summary.
        Libraries without the call raise ``unsupported``."""
        return self._call_cancel("wayfarer_travel_time_raster", request, cancel)

    @property
    def can_travel_time_raster(self):
        return hasattr(self._library._lib, "wayfarer_travel_time_raster")

    def sar_reach(self, request, cancel=None):
        return self._call_cancel("wayfarer_sar_reach", request, cancel)

    def sar_plan_teams(self, request, cancel=None):
        return self._call_cancel("wayfarer_sar_plan_teams", request, cancel)

    def sar_coverage(self, request):
        return self._call_plain("wayfarer_sar_coverage", request)


_LOCK = threading.Lock()
_LIBRARY = None


def load(path=None, reload=False):
    """The process's :class:`Library`, loaded on first use.

    A different ``path`` than the loaded one loads that library instead (the
    old one stays mapped: a C library can't be unloaded safely while handles
    from it may be alive).
    """
    global _LIBRARY
    with _LOCK:
        wanted = find_library(path)
        if _LIBRARY is not None and not reload and (wanted is None or wanted == _LIBRARY.path):
            return _LIBRARY
        _LIBRARY = Library(path)
        return _LIBRARY
