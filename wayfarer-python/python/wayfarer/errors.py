"""The exceptions Wayfarer raises.

Every one is a :class:`WayfarerError` carrying the engine's error ``code``
(``"no_path"``, ``"no_candidate"``, ``"request_too_large"``, ...) and the
whole error object as ``details``: the same ``{"code", "message", ...}`` the
C library returns, with the search's ``diagnostics`` and the failed leg's
``segmentIndex`` for routes and the ``relaxation`` for ``sar_unavailable``.

The classes follow the C library's status codes:

- :class:`InvalidRequestError` (also a ``ValueError``): a request that does
  not parse or breaks a limit (``invalid_argument``, ``invalid_request``,
  ``request_too_large``, ``invalid_overlay_set``).
- :class:`PackageError`: the package could not be opened or verified
  (``not_found``, ``io``, ``invalid_package``, ``outdated_package``,
  ``package_too_new``, ``unsupported``).
- :class:`RouteError`: a valid request with no answer (``no_candidate``,
  ``no_path``, ``disconnected``, ``no_match``, ...).
- :class:`CancelledError`: stopped by a ``CancelToken`` (``cancelled``), and
  its subclass :class:`DeadlineExceededError` (also a ``TimeoutError``):
  stopped by a ``timeout`` (``deadline_exceeded``).
- :class:`CompileError`: a compile failed (``failed``): unreadable input, no
  space, ...
- :class:`InternalError`: a bug in the library.

A request that is answered may still draw warnings (a key the request type
doesn't know, a snake_case alias of a camelCase key, a deprecated value):
each is issued as a :class:`WayfarerWarning` through :mod:`warnings`, so the
usual filters apply (``warnings.simplefilter("error", WayfarerWarning)``
turns them into errors).
"""

from __future__ import annotations

import warnings
from collections.abc import Iterable, Mapping
from typing import Any

__all__ = [
    "CancelledError",
    "CompileError",
    "DeadlineExceededError",
    "InternalError",
    "InvalidRequestError",
    "PackageError",
    "RouteError",
    "WayfarerError",
    "WayfarerWarning",
]


class WayfarerError(Exception):
    """A failed Wayfarer call.

    Attributes:
        message: What went wrong, in English.
        code: The engine's error code, a snake_case string.
        details: The whole error object (``code``, ``message`` and any
            ``diagnostics``, ``segmentIndex`` or ``relaxation``).
    """

    def __init__(
        self,
        message: str,
        code: str = "internal",
        details: dict[str, Any] | None = None,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.code = code
        self.details: dict[str, Any] = (
            details if details is not None else {"code": code, "message": message}
        )

    def __reduce__(self) -> tuple[Any, ...]:
        return (type(self), (self.message, self.code, self.details))

    def __repr__(self) -> str:
        return f"{type(self).__name__}({self.message!r}, code={self.code!r})"


class InvalidRequestError(WayfarerError, ValueError):
    """The request does not parse, or breaks a limit."""


class PackageError(WayfarerError):
    """The routing package could not be opened or verified."""


class RouteError(WayfarerError):
    """The request was valid but has no answer (no road nearby, no path)."""


class CancelledError(WayfarerError):
    """The request was cancelled through its ``CancelToken``."""


class DeadlineExceededError(CancelledError, TimeoutError):
    """The request's ``timeout`` passed before it finished."""


class CompileError(WayfarerError):
    """The compile failed: the input could not be read or the output written."""


class InternalError(WayfarerError):
    """A bug in the library."""


class WayfarerWarning(UserWarning):
    """A warning a request drew: the engine answered it, but a later release
    may reject it.

    Attributes:
        code: ``"unknown_key"``, ``"alias"`` or ``"deprecated"``.
        path: Where in the request (``"options.colour"``).
        details: The whole warning object (``code``, ``path``, ``message``).
    """

    def __init__(
        self,
        message: str,
        code: str = "",
        path: str = "",
        details: dict[str, Any] | None = None,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.code = code
        self.path = path
        self.details: dict[str, Any] = (
            details if details is not None else {"code": code, "path": path, "message": message}
        )


def _warn(items: Iterable[Mapping[str, Any]]) -> None:
    """Issues a request's warnings (called by the native module)."""
    for item in items:
        message = str(item.get("message", ""))
        code = str(item.get("code", ""))
        path = str(item.get("path", ""))
        text = f"{path}: {message}" if path else message
        # The native method has no frame, so level 2 is its caller.
        warnings.warn(WayfarerWarning(text, code, path, dict(item)), stacklevel=2)
