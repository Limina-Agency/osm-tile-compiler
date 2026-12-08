# SPDX-License-Identifier: GPL-2.0-or-later
"""Errors the backends raise. Plain Python, no QGIS imports."""


class BackendError(Exception):
    """Base class of every backend failure."""


class CompilerNotFound(BackendError):
    """Neither the command line tool nor the Python wheel is available."""


class UnsupportedKind(BackendError):
    """The backend does not offer a job kind (an older compiler)."""

    def __init__(self, kind, backend_name, version=None):
        self.kind = kind
        self.backend_name = backend_name
        self.version = version
        shown = f" {version}" if version else ""
        super().__init__(
            f"The installed osm-tile-compiler{shown} ({backend_name}) does not "
            f"offer the job '{kind}'. Update the compiler to use this tool."
        )


class JobError(BackendError):
    """A job that ran and failed: ``error_kind`` is the compiler's stable id
    (``invalid_request``, ``download``, ``out_of_space``, ``failed``,
    ``cancelled``, ``internal``), ``stage`` the stage it failed in."""

    def __init__(self, message, kind=None, error_kind="failed", stage=None):
        super().__init__(message)
        self.message = message
        self.kind = kind
        self.error_kind = error_kind or "failed"
        self.stage = stage


class JobCancelled(JobError):
    """The job stopped because it was cancelled; it left no partial output."""

    def __init__(self, message="Cancelled", kind=None, stage=None):
        super().__init__(message, kind=kind, error_kind="cancelled", stage=stage)
