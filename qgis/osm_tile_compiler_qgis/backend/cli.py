# SPDX-License-Identifier: GPL-2.0-or-later
"""The command line backend: runs the ``osm-tile-compiler`` the user
installed, as an external tool, with an argument list (never a shell).

A compiler with ``capabilities`` runs every job through the worker
envelope (``--parent-stdin --request <envelope.json>``) and reports JSON
lines; closing its stdin cancels. An older one runs the kinds it has as
commands with ``--json``; a cancel then stops it as Ctrl-C would.

Plain Python, no QGIS imports: Processing runs it on its worker thread and
the tests on any interpreter.
"""

import json
import os
import queue
import re
import shutil

# The compiler is an external tool run with an argument list.
import subprocess  # nosec B404
import sys
import tempfile
import threading
import time

from . import jobs
from .errors import BackendError, JobCancelled, JobError, UnsupportedKind
from .protocol import Capabilities, Progress, parse_event, parse_version, write_envelope

EXECUTABLE_NAME = "osm-tile-compiler"
#: How long a cancelled worker gets to clean up before it is stopped.
CANCEL_GRACE_SECONDS = 15.0
#: Lines of stderr kept for error messages.
STDERR_TAIL = 40


def _popen_options():
    options = {}
    if sys.platform == "win32":
        # No console window flashing up for each job.
        options["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    return options


def find_executable(configured=None):
    """The compiler to run: ``configured`` (a file, or a directory holding
    it) when set, else the one on PATH or in Cargo's bin directory; None
    when there is none."""
    names = [EXECUTABLE_NAME + ".exe", EXECUTABLE_NAME] if sys.platform == "win32" else [EXECUTABLE_NAME]
    if configured:
        configured = os.path.expanduser(str(configured).strip())
        if os.path.isdir(configured):
            for name in names:
                candidate = os.path.join(configured, name)
                if os.path.isfile(candidate):
                    return candidate
            return None
        if os.path.isfile(configured):
            return configured
        return None
    found = shutil.which(EXECUTABLE_NAME)
    if found:
        return found
    cargo_bin = os.path.join(os.path.expanduser("~"), ".cargo", "bin")
    for name in names:
        candidate = os.path.join(cargo_bin, name)
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


class _Lines(threading.Thread):
    """Reads a pipe line by line into a queue (``None`` at its end)."""

    def __init__(self, stream, sink):
        super().__init__(daemon=True)
        self.stream = stream
        self.sink = sink

    def run(self):
        try:
            for line in iter(self.stream.readline, b""):
                self.sink.put(line.decode("utf-8", errors="replace"))
        except (OSError, ValueError):
            pass
        finally:
            self.sink.put(None)


class CliBackend:
    """Runs jobs with the compiler at ``executable``.

    ``command_prefix`` goes before the compiler's own arguments (the tests
    run a fake compiler as ``[sys.executable, "fake_cli.py"]``)."""

    name = "cli"

    def __init__(self, executable, command_prefix=None, env=None, temp_dir=None, threads=None):
        self.executable = executable
        self.command = list(command_prefix or []) + ([executable] if executable else [])
        if not self.command:
            raise BackendError("no compiler executable given")
        self.env = env
        self.temp_dir = temp_dir or None
        self.threads = threads or None
        self._capabilities = None
        self._lock = threading.Lock()

    def __repr__(self):
        return f"CliBackend({self.command!r})"

    # ------------------------------------------------------------------
    # What it offers

    def describe(self):
        caps = self.capabilities()
        mode = "command line, old protocol" if caps.legacy else "command line"
        return f"osm-tile-compiler {caps.version} ({mode}: {self.executable})"

    def capabilities(self, refresh=False):
        with self._lock:
            if self._capabilities is None or refresh:
                self._capabilities = self._read_capabilities()
            return self._capabilities

    def _read_capabilities(self):
        try:
            completed = self._run_quick(["capabilities", "--json"], timeout=30)
        except OSError as error:
            raise BackendError(f"Cannot run {self.executable}: {error}") from error
        if completed.returncode == 0:
            try:
                return Capabilities.from_json(completed.stdout.decode("utf-8", errors="replace"))
            except (ValueError, BackendError):
                pass
        # 0.6 and older: no `capabilities`, no job envelope.
        version = ""
        try:
            completed = self._run_quick(["--version"], timeout=30)
            version_text = completed.stdout.decode("utf-8", errors="replace")
            if parse_version(version_text) != (0, 0, 0):
                version = ".".join(str(part) for part in parse_version(version_text))
        except OSError as error:
            raise BackendError(f"Cannot run {self.executable}: {error}") from error
        return Capabilities(
            version=version,
            job_kinds=jobs.LEGACY_KINDS,
            tile_formats=("mvt", "mlt"),
            schemas=("openmaptiles", "shortbread"),
            output_formats=("pmtiles", "mbtiles"),
            legacy=True,
        )

    def supports(self, kind):
        return self.capabilities().supports(kind)

    # ------------------------------------------------------------------
    # Processes

    def _run_quick(self, args, timeout=60):
        # Argument list, no shell.
        return subprocess.run(  # nosec B603
            self.command + list(args),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self.env,
            timeout=timeout,
            check=False,
            **_popen_options(),
        )

    def _scratch(self):
        base = self.temp_dir if self.temp_dir and os.path.isdir(self.temp_dir) else None
        return tempfile.mkdtemp(prefix="otc-job-", dir=base)

    def run(self, kind, request, progress=None, cancelled=None):
        """Runs job ``kind`` with ``request``; returns its result (a dict).
        ``progress`` gets each ``Progress``; ``cancelled()`` returning True
        stops the job, which then raises ``JobCancelled``."""
        caps = self.capabilities()
        if not caps.supports(kind):
            raise UnsupportedKind(kind, "command line", caps.version)
        request = dict(request)
        if self.threads and kind in ("compile_basemap", "update", "compile_data_layers") and "threads" not in request:
            request["threads"] = int(self.threads)
        scratch = self._scratch()
        try:
            if caps.legacy:
                if "geofabrikArea" not in request and kind == "compile_basemap" and not request.get("inputPbf"):
                    raise JobError("No input extract given", kind=kind, error_kind="invalid_request")
                args = jobs.legacy_argv(kind, request, scratch)
                return self._run_legacy(kind, request, args, progress, cancelled)
            request.pop("geofabrikArea", None)
            request.pop("downloadDir", None)
            # compile_basemap's request has no search index (the command
            # line's --search-index): write it after, with `search-index`.
            search_index = bool(request.pop("searchIndex", False)) if kind == "compile_basemap" else False
            envelope = os.path.join(scratch, "request.json")
            write_envelope(envelope, kind, request)
            result = self._run_envelope(kind, ["--parent-stdin", "--request", envelope], progress, cancelled)
            if search_index:
                if progress is not None:
                    progress(Progress(stage="search_index", message="Writing the search index"))
                index = self._run_legacy(
                    "search_index", {}, ["search-index", request["output"], "--json"], progress, cancelled
                )
                result = dict(result, searchIndex=index)
            return result
        finally:
            shutil.rmtree(scratch, ignore_errors=True)

    def _start(self, args, stdin):
        try:
            # Argument list, no shell.
            return subprocess.Popen(  # nosec B603
                self.command + list(args),
                stdin=stdin,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=self.env,
                **_popen_options(),
            )
        except OSError as error:
            raise BackendError(f"Cannot run {self.executable}: {error}") from error

    def _run_envelope(self, kind, args, progress, cancelled):
        process = self._start(args, subprocess.PIPE)
        events = queue.Queue()
        errors = queue.Queue()
        _Lines(process.stdout, events).start()
        stderr_reader = _Lines(process.stderr, errors)
        stderr_reader.start()
        stderr_tail = []
        result = None
        failure = None
        cancel_sent_at = None
        stdout_open = True
        while True:
            if cancel_sent_at is None and cancelled is not None and cancelled():
                cancel_sent_at = time.monotonic()
                self._close_stdin(process)
            if cancel_sent_at is not None and time.monotonic() - cancel_sent_at > CANCEL_GRACE_SECONDS:
                process.kill()
            self._drain(errors, stderr_tail)
            if not stdout_open:
                if process.poll() is not None:
                    break
                time.sleep(0.05)
                continue
            try:
                line = events.get(timeout=0.1)
            except queue.Empty:
                continue
            if line is None:
                stdout_open = False
                continue
            try:
                event = parse_event(line, kind)
            except BackendError as error:
                failure = error
                self._close_stdin(process)
                continue
            if event is None:
                continue
            if event.type == "progress" and progress is not None:
                progress(event.progress)
            elif event.type in ("result", "complete"):
                result = event.result
            elif event.type == "error":
                failure = event.error
        stderr_reader.join(timeout=2)
        self._drain(errors, stderr_tail)
        self._close_stdin(process)
        if failure is not None:
            if cancel_sent_at is not None and not isinstance(failure, JobCancelled):
                raise JobCancelled(failure.message if isinstance(failure, JobError) else str(failure), kind=kind)
            raise failure
        if cancel_sent_at is not None and result is None:
            raise JobCancelled(kind=kind)
        if process.returncode != 0 or result is None:
            raise JobError(
                self._failure_message(process.returncode, stderr_tail),
                kind=kind,
                error_kind="failed",
            )
        return result

    def _run_legacy(self, kind, request, args, progress, cancelled):
        process = self._start(args, subprocess.DEVNULL)
        lines = queue.Queue()
        stdout_lines = queue.Queue()
        stdout_reader = _Lines(process.stdout, stdout_lines)
        stdout_reader.start()
        stderr_reader = _Lines(process.stderr, lines)
        stderr_reader.start()
        stderr_tail = []
        stopped_at = None
        stderr_open = True
        while True:
            if stopped_at is None and cancelled is not None and cancelled():
                stopped_at = time.monotonic()
                # SIGTERM: the command cancels and cleans up as on Ctrl-C.
                process.terminate()
            if stopped_at is not None and time.monotonic() - stopped_at > CANCEL_GRACE_SECONDS:
                process.kill()
            if not stderr_open:
                if process.poll() is not None:
                    break
                time.sleep(0.05)
                continue
            try:
                line = lines.get(timeout=0.1)
            except queue.Empty:
                continue
            if line is None:
                stderr_open = False
                continue
            text = _plain(line)
            if not text:
                continue
            stderr_tail.append(text)
            del stderr_tail[:-STDERR_TAIL]
            if progress is not None:
                progress(Progress(stage=None, message=text, fraction=_percent_in(text)))
        stdout_reader.join(timeout=5)
        stdout_text = []
        while True:
            try:
                item = stdout_lines.get_nowait()
            except queue.Empty:
                break
            if item is not None:
                stdout_text.append(item)
        if stopped_at is not None:
            raise JobCancelled(kind=kind)
        if process.returncode != 0:
            raise JobError(self._failure_message(process.returncode, stderr_tail), kind=kind)
        return jobs.legacy_result(kind, request, "".join(stdout_text))

    @staticmethod
    def _close_stdin(process):
        try:
            if process.stdin and not process.stdin.closed:
                process.stdin.close()
        except OSError:
            pass

    @staticmethod
    def _drain(source, tail):
        while True:
            try:
                line = source.get_nowait()
            except queue.Empty:
                return
            if line is None:
                continue
            text = _plain(line)
            if text:
                tail.append(text)
                del tail[:-STDERR_TAIL]

    def _failure_message(self, returncode, stderr_tail):
        detail = "\n".join(stderr_tail[-8:]).strip()
        if detail:
            return detail
        return f"osm-tile-compiler exited with status {returncode}"

    # ------------------------------------------------------------------
    # Commands that are not jobs

    def command_output(self, args, timeout=120):
        """stdout of a short command; raises ``JobError`` on failure."""
        try:
            completed = self._run_quick(args, timeout=timeout)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise BackendError(f"Cannot run {self.executable}: {error}") from error
        if completed.returncode != 0:
            message = completed.stderr.decode("utf-8", errors="replace").strip()
            raise JobError(message or f"{args[0]} failed with status {completed.returncode}", kind=args[0])
        return completed.stdout.decode("utf-8", errors="replace")

    def style(self, archive_url, style_format="maplibre", sar=False, tile_format=None):
        """The style for an archive: QGIS QML text (``style_format="qml"``,
        newer compilers) or the MapLibre style JSON as a dict."""
        args = ["style", archive_url]
        if sar:
            args.append("--sar")
        if tile_format and tile_format != "mvt":
            args += ["--tile-format", tile_format]
        if style_format == "qml":
            text = self.command_output(args + ["--format", "qml"])
            if "<qgis" not in text[:2000]:
                raise JobError("style --format qml did not print a QGIS style", kind="style")
            return text
        return json.loads(self.command_output(args))

    def search(self, index, query, near=None, limit=10, timeout=20):
        """Hits from ``search`` (a list of dicts)."""
        words = [word for word in str(query).split() if word]
        if not words:
            return []
        args = ["search", str(index)] + words + ["--json", "--limit", str(int(limit))]
        if near is not None:
            args += ["--near", repr(float(near[0])), repr(float(near[1]))]
        try:
            text = self.command_output(args, timeout=timeout)
        except JobError as error:
            if "Nothing found" in error.message:
                return []
            raise
        text = text.strip()
        if not text:
            return []
        hits = json.loads(text)
        if isinstance(hits, dict):
            hits = hits.get("hits", [])
        return list(hits)

    def start_serve(self, archives, host="127.0.0.1", port=0, style_pack=None, mlt_as_mvt=False):
        """Starts ``serve``; returns a ``ServeProcess`` once it listens."""
        args = ["serve"] + [str(path) for path in archives] + ["--host", host, "--port", str(int(port))]
        if style_pack:
            args += ["--style-pack", str(style_pack)]
        if mlt_as_mvt:
            args.append("--mlt-as-mvt")
        return ServeProcess(self._start(args, subprocess.PIPE))


_ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def _plain(line):
    """A stderr line without terminal escapes and carriage-return redraws."""
    text = _ANSI.sub("", line).rstrip("\r\n")
    if "\r" in text:
        text = text.rsplit("\r", 1)[-1]
    return text.strip()


def _percent_in(text):
    match = re.search(r"(\d{1,3}(?:\.\d+)?)\s?%", text)
    if not match:
        return None
    value = float(match.group(1))
    return value / 100.0 if 0 <= value <= 100 else None


class ServeProcess:
    """A running ``serve``. ``url`` is where this machine reaches it,
    ``lan_url`` where other devices do (with ``--host 0.0.0.0``)."""

    def __init__(self, process, timeout=20.0):
        self.process = process
        self.url = None
        self.lan_url = None
        self.lines = []
        self._lines = queue.Queue()
        _Lines(process.stderr, self._lines).start()
        _Lines(process.stdout, self._lines).start()
        deadline = time.monotonic() + timeout
        ended = 0
        while self.url is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                self.stop()
                raise BackendError("serve did not start listening in time")
            try:
                line = self._lines.get(timeout=min(remaining, 0.2))
            except queue.Empty:
                if process.poll() is not None and ended >= 2:
                    break
                continue
            if line is None:
                ended += 1
                if ended >= 2:
                    break
                continue
            self._read(line)
        if self.url is None:
            self.stop()
            detail = "\n".join(self.lines[-5:])
            raise BackendError(f"serve stopped: {detail}" if detail else "serve stopped")
        threading.Thread(target=self._pump, daemon=True).start()

    def _read(self, line):
        text = _plain(line)
        if not text:
            return
        self.lines.append(text)
        del self.lines[:-STDERR_TAIL]
        match = re.search(r"Listening on (https?://\S+?)/?(?:;|\s|$)", text)
        if match:
            self.url = match.group(1).rstrip("/")
        match = re.search(r"Other devices: (https?://\S+?)/?(?:;|\s|$)", text)
        if match:
            self.lan_url = match.group(1).rstrip("/")

    def _pump(self):
        while True:
            line = self._lines.get()
            if line is None:
                if self.process.poll() is not None:
                    return
                continue
            self._read(line)

    def running(self):
        return self.process.poll() is None

    def stop(self):
        if self.process.poll() is None:
            try:
                if self.process.stdin:
                    self.process.stdin.close()
            except OSError:
                pass
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
