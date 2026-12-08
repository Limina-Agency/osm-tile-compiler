# SPDX-License-Identifier: GPL-2.0-or-later
"""The backends that run the compiler, behind one interface.

``select_backend(config)`` returns a ``CompositeBackend`` over the command
line tool and the Python wheel, whichever are present, or raises
``CompilerNotFound``. In ``auto`` mode the command line tool comes first
when it is found: it offers every job kind of its version and runs out of
QGIS's process, so neither a crash nor a cancel can take QGIS with it. A kind
the first backend lacks goes to the other.

Plain Python, no QGIS imports.
"""

from .cli import CliBackend, find_executable
from .errors import BackendError, CompilerNotFound, JobCancelled, JobError, UnsupportedKind
from .protocol import Capabilities, Progress
from .wheel import WheelBackend, load_module

__all__ = [
    "BackendConfig",
    "BackendError",
    "Capabilities",
    "CliBackend",
    "CompilerNotFound",
    "CompositeBackend",
    "JobCancelled",
    "JobError",
    "Progress",
    "UnsupportedKind",
    "WheelBackend",
    "select_backend",
]


class BackendConfig:
    """What the plugin's settings say about running the compiler."""

    def __init__(
        self, compiler_path=None, mode="auto", threads=0, temp_dir=None, sources_dir=None, command_prefix=None, env=None
    ):
        self.compiler_path = compiler_path or None
        self.mode = mode or "auto"
        self.threads = int(threads or 0)
        self.temp_dir = temp_dir or None
        self.sources_dir = sources_dir or None
        self.command_prefix = command_prefix
        self.env = env

    def key(self):
        return (self.compiler_path, self.mode, self.threads, self.temp_dir, tuple(self.command_prefix or ()))


class CompositeBackend:
    """Runs each kind with the first backend that offers it."""

    def __init__(self, backends):
        if not backends:
            raise CompilerNotFound("no compiler backend")
        self.backends = list(backends)

    @property
    def name(self):
        return "+".join(backend.name for backend in self.backends)

    @property
    def cli(self):
        """The command line backend, or None: ``serve``, ``style`` and
        ``search`` need it."""
        for backend in self.backends:
            if isinstance(backend, CliBackend):
                return backend
        return None

    @property
    def wheel(self):
        for backend in self.backends:
            if isinstance(backend, WheelBackend):
                return backend
        return None

    def describe(self):
        return "; ".join(backend.describe() for backend in self.backends)

    def capabilities(self, refresh=False):
        caps = None
        for backend in self.backends:
            current = backend.capabilities(refresh=refresh)
            caps = current if caps is None else caps.merged(current)
        return caps

    def supports(self, kind):
        return any(backend.supports(kind) for backend in self.backends)

    def backend_for(self, kind):
        for backend in self.backends:
            if backend.supports(kind):
                return backend
        first = self.backends[0]
        raise UnsupportedKind(kind, first.name, first.capabilities().version)

    def run(self, kind, request, progress=None, cancelled=None):
        return self.backend_for(kind).run(kind, request, progress=progress, cancelled=cancelled)

    def search(self, index, query, near=None, limit=10):
        wheel = self.wheel
        if wheel is not None and hasattr(wheel.module, "SearchIndex"):
            return wheel.search(index, query, near=near, limit=limit)
        if self.cli is None:
            raise UnsupportedKind("search", self.name)
        return self.cli.search(index, query, near=near, limit=limit)


_CACHE = {}


def select_backend(config, use_cache=True):
    """The backend ``config`` asks for. Raises ``CompilerNotFound`` when
    neither the command line tool nor the wheel is available."""
    key = config.key()
    if use_cache and key in _CACHE:
        return _CACHE[key]
    backends = []
    cli = None
    if config.mode in ("auto", "cli"):
        if config.command_prefix:
            cli = CliBackend(
                config.compiler_path,
                command_prefix=config.command_prefix,
                env=config.env,
                temp_dir=config.temp_dir,
                threads=config.threads,
            )
        else:
            executable = find_executable(config.compiler_path)
            if executable:
                cli = CliBackend(executable, env=config.env, temp_dir=config.temp_dir, threads=config.threads)
        if cli is not None:
            try:
                cli.capabilities()
            except BackendError:
                cli = None
    wheel = None
    if config.mode in ("auto", "wheel"):
        module = load_module()
        if module is not None:
            wheel = WheelBackend(module, threads=config.threads)
    backends = [backend for backend in (cli, wheel) if backend is not None]
    if config.mode == "wheel":
        backends = [backend for backend in (wheel, cli) if backend is not None]
    if not backends:
        if config.compiler_path:
            raise CompilerNotFound(f"osm-tile-compiler was not found at {config.compiler_path}")
        raise CompilerNotFound(
            "osm-tile-compiler was not found on PATH, and the osm_tile_compiler Python module is not installed"
        )
    backend = CompositeBackend(backends)
    _CACHE.clear()
    _CACHE[key] = backend
    return backend


def clear_cache():
    _CACHE.clear()
