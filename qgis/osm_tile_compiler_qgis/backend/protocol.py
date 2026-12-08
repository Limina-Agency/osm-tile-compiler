# SPDX-License-Identifier: GPL-2.0-or-later
"""The worker protocol: the job envelope the compiler reads with
``--request``, the JSON lines it writes on stdout, and ``capabilities``.

Plain Python, no QGIS imports, so the tests run it with any interpreter.
"""

import json
import re

from .errors import BackendError, JobCancelled, JobError

#: The JSON-lines protocol version this plugin speaks.
PROTOCOL_VERSION = 1
#: The job envelope version (the C ABI's ``OTC_ABI_VERSION``).
ABI_VERSION = 1

#: Kinds the C ABI library has offered since 0.6, which a compiler with
#: ``capabilities`` runs through the envelope.
ABI_KINDS = (
    "compile_basemap",
    "write_style_pack",
    "fetch_sources",
    "fetch_extract",
    "extract",
    "update",
    "diff",
    "apply",
    "inspect",
    "verify",
    "verify_delta",
)


def clean(value):
    """``value`` without the ``None`` members of its objects, recursively:
    requests refuse unknown fields, and a null is not always accepted where
    a field may be left out."""
    if isinstance(value, dict):
        return {key: clean(item) for key, item in value.items() if item is not None}
    if isinstance(value, (list, tuple)):
        return [clean(item) for item in value]
    return value


def build_envelope(kind, request):
    """The envelope for ``kind`` with ``request`` (a dict)."""
    if not isinstance(kind, str) or not re.fullmatch(r"[a-z][a-z0-9_]*", kind):
        raise ValueError(f"invalid job kind {kind!r}")
    if not isinstance(request, dict):
        raise TypeError("a job request is a dict")
    return {"abiVersion": ABI_VERSION, "kind": kind, "request": clean(request)}


def write_envelope(path, kind, request):
    """Writes the envelope for ``kind`` to ``path`` as UTF-8 JSON."""
    with open(path, "w", encoding="utf-8") as file:
        json.dump(build_envelope(kind, request), file, ensure_ascii=False, indent=1)


class Progress:
    """One progress report: ``stage`` id, ``message`` fit to show,
    ``fraction`` of the stage (0..1 or None) and ``overall`` (0..1 or None)."""

    __slots__ = ("stage", "message", "fraction", "overall")

    def __init__(self, stage=None, message="", fraction=None, overall=None):
        self.stage = stage
        self.message = message or ""
        self.fraction = fraction
        self.overall = overall

    def percent(self):
        """The best estimate of the job's share done, 0..100, or None."""
        value = self.overall if self.overall is not None else self.fraction
        if value is None:
            return None
        return max(0.0, min(100.0, value * 100.0))

    def __repr__(self):
        return (
            f"Progress(stage={self.stage!r}, message={self.message!r}, "
            f"fraction={self.fraction!r}, overall={self.overall!r})"
        )

    def __eq__(self, other):
        return isinstance(other, Progress) and all(
            getattr(self, name) == getattr(other, name) for name in self.__slots__
        )


def _fraction(value):
    if value is None or isinstance(value, bool):
        return None
    try:
        value = float(value)
    except (TypeError, ValueError):
        return None
    if value != value:  # NaN
        return None
    # The old compile-only protocol called it `percent` but sent 0..1;
    # accept a real percentage too.
    if value > 1.0:
        value /= 100.0
    return max(0.0, min(1.0, value))


class Event:
    """A parsed stdout line: ``type`` is ``progress``, ``result``, ``error``
    or ``complete`` (the old compile-only protocol's end)."""

    __slots__ = ("type", "progress", "result", "error", "raw")

    def __init__(self, type_, raw, progress=None, result=None, error=None):
        self.type = type_
        self.raw = raw
        self.progress = progress
        self.result = result
        self.error = error


def parse_event(line, kind=None):
    """The event on one stdout line, or None for a line that is not one of
    the protocol's (blank, not JSON, or an unknown event). A
    ``protocolVersion`` newer than this plugin's is an error."""
    if isinstance(line, bytes):
        line = line.decode("utf-8", errors="replace")
    line = line.strip()
    if not line.startswith("{"):
        return None
    try:
        raw = json.loads(line)
    except ValueError:
        return None
    if not isinstance(raw, dict) or "event" not in raw:
        return None
    version = raw.get("protocolVersion", PROTOCOL_VERSION)
    if isinstance(version, int) and version > PROTOCOL_VERSION:
        raise BackendError(
            f"The compiler speaks worker protocol {version}; this plugin speaks "
            f"{PROTOCOL_VERSION}. Update the plugin."
        )
    name = raw.get("event")
    if name == "progress":
        fraction = raw.get("fraction", raw.get("percent"))
        return Event(
            "progress",
            raw,
            progress=Progress(
                stage=raw.get("stage"),
                message=raw.get("message") or raw.get("stage") or "",
                fraction=_fraction(fraction),
                overall=_fraction(raw.get("overall")),
            ),
        )
    if name == "result":
        result = raw.get("result")
        return Event("result", raw, result=result if result is not None else {})
    if name == "complete":
        result = {key: value for key, value in raw.items() if key not in ("event", "protocolVersion")}
        return Event("complete", raw, result=result)
    if name == "error":
        return Event("error", raw, error=error_from_event(raw, kind))
    return None


def error_from_event(raw, kind=None):
    """The exception an ``error`` event (or a C ABI error object) stands for."""
    if "errorKind" in raw:
        # A worker error event: `kind` is the job's.
        error_kind = raw.get("errorKind") or "failed"
        job_kind = raw.get("kind") or kind
    else:
        # A C ABI error object: `kind` is the error's.
        error_kind = raw.get("kind") or "failed"
        job_kind = kind
    message = raw.get("message") or "The compiler failed"
    stage = raw.get("stage")
    if error_kind == "cancelled":
        return JobCancelled(message, kind=job_kind, stage=stage)
    return JobError(message, kind=job_kind, error_kind=error_kind, stage=stage)


def parse_version(text):
    """``(major, minor, patch)`` from a version string such as
    ``osm-tile-compiler 0.6.0`` or ``0.7.0-dev``; ``(0, 0, 0)`` when none."""
    match = re.search(r"(\d+)\.(\d+)(?:\.(\d+))?", text or "")
    if not match:
        return (0, 0, 0)
    return tuple(int(part or 0) for part in match.groups())


class Capabilities:
    """What a compiler offers: ``capabilities --json``'s document, or what an
    older build is known to offer (``legacy``)."""

    def __init__(
        self,
        version="",
        job_kinds=(),
        tile_formats=("mvt",),
        schemas=("openmaptiles",),
        output_formats=("pmtiles", "mbtiles"),
        protocol_version=PROTOCOL_VERSION,
        abi_version=ABI_VERSION,
        legacy=False,
        raw=None,
    ):
        self.version = version or ""
        self.job_kinds = frozenset(job_kinds)
        self.tile_formats = tuple(tile_formats)
        self.schemas = tuple(schemas)
        self.output_formats = tuple(output_formats)
        self.protocol_version = protocol_version
        self.abi_version = abi_version
        self.legacy = legacy
        self.raw = dict(raw or {})

    @classmethod
    def from_json(cls, document):
        """Reads ``capabilities --json``'s output (a str or a dict)."""
        if isinstance(document, (str, bytes)):
            document = json.loads(document)
        if not isinstance(document, dict) or "jobKinds" not in document:
            raise BackendError("capabilities output lacks jobKinds")
        return cls(
            version=str(document.get("version", "")),
            job_kinds=document.get("jobKinds") or (),
            tile_formats=document.get("tileFormats") or ("mvt",),
            schemas=document.get("schemas") or ("openmaptiles",),
            output_formats=document.get("outputFormats") or ("pmtiles", "mbtiles"),
            protocol_version=document.get("protocolVersion", PROTOCOL_VERSION),
            abi_version=document.get("abiVersion", ABI_VERSION),
            raw=document,
        )

    def supports(self, kind):
        return kind in self.job_kinds

    def supports_option(self, name):
        """Whether an option the capabilities document may list (such as
        ``serve.mltAsMvt`` or ``style.qml``) is offered. A document with no
        list of options says nothing; then an envelope-speaking compiler is
        assumed to have what shipped with the envelope."""
        options = self.raw.get("options") or self.raw.get("features")
        if isinstance(options, (list, tuple)):
            return name in options
        if isinstance(options, dict):
            return bool(options.get(name))
        return not self.legacy

    def version_tuple(self):
        return parse_version(self.version)

    def merged(self, other):
        """These capabilities and ``other``'s, as one backend offering both."""
        return Capabilities(
            version=self.version or other.version,
            job_kinds=self.job_kinds | other.job_kinds,
            tile_formats=tuple(dict.fromkeys(self.tile_formats + other.tile_formats)),
            schemas=tuple(dict.fromkeys(self.schemas + other.schemas)),
            output_formats=tuple(dict.fromkeys(self.output_formats + other.output_formats)),
            protocol_version=self.protocol_version,
            abi_version=self.abi_version,
            legacy=self.legacy and other.legacy,
            raw={**other.raw, **self.raw},
        )

    def __repr__(self):
        return f"Capabilities(version={self.version!r}, legacy={self.legacy}, " f"job_kinds={sorted(self.job_kinds)})"
