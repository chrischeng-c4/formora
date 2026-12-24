"""Acceptance harness behind scripts/accept.sh. The contract is in docs/acceptance.md."""

from __future__ import annotations

import contextlib
import ctypes
import json
import math
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable, Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import IO, Any

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_TIMEOUT = 60.0
STATUSES = ("passed", "failed", "skipped", "blocked")
SETTLE_SECONDS = 0.25  # without a new process before a list of them is complete
SHOWN_BYTES = 4096
OUTPUT_LIMIT = 16 * 1024 * 1024  # of each stream, for a check
NAME = re.compile(r"[a-z0-9][a-z0-9_-]*")
VERSION = re.compile(r"[0-9]+\.[0-9]+")
NO_ADAPTER = "No suitable graphics adapter found"
EXIT_USAGE = 64


@dataclass(frozen=True)
class Output:
    exit_code: int
    stdout: str
    stderr: str

    def json(self) -> Any:
        return json.loads(self.stdout)


@dataclass
class Step:
    id: str
    command: list[str]
    exit: int
    check: Callable[[Output], None] | None
    timeout: float
    needs_gpu: bool
    blocked: int | None
    hint: str | None
    input: str | None
    env: Mapping[str, str]
    status: str = ""
    seconds: float = 0.0
    reason: str | None = None
    issue: int | None = None

    def summary(self) -> dict[str, Any]:
        row: dict[str, Any] = {"id": self.id, "status": self.status, "seconds": self.seconds}
        if self.reason is not None:
            row["reason"] = self.reason
        if self.issue is not None:
            row["issue"] = self.issue
        return row


class Chain:
    """The ordered steps of one project. Chains run at the same time."""

    dir: Path

    def __init__(self, case: Case, name: str) -> None:
        self.name = name
        self.dir = case.work / name
        self.dir.mkdir()
        self.steps: list[Step] = []
        self._case = case

    def step(
        self,
        name: str,
        command: list[str],
        *,
        exit: int = 0,
        check: Callable[[Output], None] | None = None,
        timeout: float = DEFAULT_TIMEOUT,
        needs_gpu: bool = False,
        blocked: int | None = None,
        hint: str | None = None,
        input: str | None = None,
        env: Mapping[str, str] | None = None,
    ) -> None:
        step_id = f"{self.name}/{name}"
        if not NAME.fullmatch(name):
            raise ValueError(f"step name {step_id!r} does not match {NAME.pattern}")
        if any(step.id == step_id for step in self.steps):
            raise ValueError(f"step {step_id} is declared twice")
        if not (isinstance(command, list) and command and all(isinstance(a, str) for a in command)):
            raise ValueError(f"{step_id}: the command is a list of strings with at least the program")
        if not (math.isfinite(timeout) and timeout > 0):
            raise ValueError(f"{step_id}: the timeout is a number of seconds above zero")
        if blocked is not None and (type(blocked) is not int or blocked <= 0):
            raise ValueError(f"{step_id}: blocked is the number of an issue")
        step = Step(step_id, command, exit, check, timeout, needs_gpu, blocked, hint, input, env or {})
        self.steps.append(step)
        self._case.steps.append(step)


class Case:
    """What define() in acceptance/VERSION/case.py receives."""

    version: str
    root: Path
    work: Path

    def __init__(self, version: str, work: Path, binary: Path) -> None:
        self.version = version
        self.root = ROOT
        self.work = work
        self.chains: list[Chain] = []
        self.steps: list[Step] = []  # in the order of declaration, over all chains
        self._binary = str(binary)

    def chain(self, name: str) -> Chain:
        if not NAME.fullmatch(name):
            raise ValueError(f"chain name {name!r} does not match {NAME.pattern}")
        if any(chain.name == name for chain in self.chains):
            raise ValueError(f"chain {name} is declared twice")
        chain = Chain(self, name)
        self.chains.append(chain)
        return chain

    def formora(self, *args: str) -> list[str]:
        return [self._binary, *args]


# The build or the steps that run now, so that a signal to the harness can end them.
_running: set[subprocess.Popen[bytes]] = set()
_running_lock = threading.RLock()
_stopping = False
_holding = False  # the thread that holds the lock is inside _signals_wait
_held_signal: int | None = None  # a signal that arrived meanwhile, raised again after it
_print_lock = threading.Lock()


def _child_finder() -> Callable[[int], list[int]]:
    """How to list the children of a process on macOS and Linux. It does not start `ps`,
    which has taken more than ten seconds on a busy machine."""
    if sys.platform == "darwin":
        list_children = ctypes.CDLL(None).proc_listchildpids
        list_children.argtypes = (ctypes.c_int, ctypes.c_void_p, ctypes.c_int)

        def children(pid: int) -> list[int]:
            size = 256
            while True:
                pids = (ctypes.c_int * size)()
                count = list_children(pid, pids, ctypes.sizeof(pids))
                if count < size:
                    return pids[: max(count, 0)]
                size *= 2

        return children

    known: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            with contextlib.suppress(OSError):
                # pid (name) state ppid ... and the name can hold spaces and brackets.
                parent = (entry / "stat").read_text(errors="replace").rpartition(")")[2].split()[1]
                known.setdefault(int(parent), []).append(int(entry.name))
    return lambda pid: known.get(pid, [])


def _process_trees(roots: list[int]) -> list[int]:
    """The processes and their descendants, also those that left the process group."""
    children = _child_finder()
    tree = list(roots)
    for member in tree:
        tree.extend(children(member))
    return tree


def _send(send: Callable[[int, int], None], pid: int, number: int) -> None:
    # macOS answers EPERM for a group that holds only processes that have ended.
    with contextlib.suppress(ProcessLookupError, PermissionError):
        send(pid, number)


def _end_trees(roots: list[int]) -> None:
    """End processes that still run, and every process that they started."""
    if os.name == "nt":
        for pid in roots:
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(pid)], capture_output=True)
        return
    # Nobody ends before the list is complete: the children of an ended process no longer name it.
    # A stopped process starts no others, but it first completes a system call that starts one.
    # So the list is complete when a look at the end of a quiet time finds nobody new.
    stopped: list[int] = []
    quiet_until = 0.0
    while True:
        quiet = time.monotonic() >= quiet_until
        new = [member for member in _process_trees(roots) if member not in stopped]
        if quiet and not new:
            break
        for member in new:
            _send(os.kill, member, signal.SIGSTOP)
        if new:
            stopped += new
            quiet_until = time.monotonic() + SETTLE_SECONDS
        time.sleep(0.01)
    for member in stopped:
        _send(os.killpg, member, signal.SIGKILL)
        _send(os.kill, member, signal.SIGKILL)


def _tail(file: IO[bytes], keep: int) -> bytes:
    size = file.seek(0, os.SEEK_END)
    file.seek(max(0, size - keep))
    return file.read(min(size, keep))


@contextlib.contextmanager
def _signals_wait() -> Iterator[None]:
    """Hold the lock, so that a signal is handled only after this part.

    The lock alone stops the handler when another thread is here. The handler runs on the
    main thread, so when that thread is here itself, the handler sees _holding and leaves."""
    global _holding, _held_signal
    with _running_lock:
        _holding = True
        try:
            yield
        finally:
            _holding = False
            held, _held_signal = _held_signal, None
            if held is not None:
                signal.raise_signal(held)


def _start(command: list[str], **options: Any) -> subprocess.Popen[bytes]:
    """Start a process and list it as running, with no gap that a signal could fall into."""
    with _signals_wait():
        if _stopping:
            raise RuntimeError("the harness is stopping")
        process = subprocess.Popen(command, **options)
        _running.add(process)
    return process


def _execute(
    command: list[str], cwd: Path, env: Mapping[str, str], input: str | None, timeout: float, keep: int
) -> tuple[int | None, bytes, bytes]:
    """Run one command and return the last `keep` bytes of each output. The exit code is None after a timeout."""
    environment = {**os.environ, **env}
    if os.name == "nt":
        # CreateProcess looks in System32 before PATH, where `bash` is the one of WSL.
        found = shutil.which(command[0], path=environment.get("PATH"))
        command = [found or command[0], *command[1:]]
    # Files, not pipes: a process that the step leaves behind would hold a pipe open.
    with tempfile.TemporaryFile() as stdin, tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        stdin.write((input or "").encode())
        stdin.seek(0)
        process = _start(
            command,
            cwd=cwd,
            env=environment,
            stdin=stdin,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            exit_code: int | None = process.wait(timeout)
            if os.name != "nt":
                _send(os.killpg, process.pid, signal.SIGKILL)
        except subprocess.TimeoutExpired:
            with _signals_wait():
                _end_trees([process.pid])
            process.wait()
            exit_code = None
        finally:
            with _running_lock:
                _running.discard(process)
        return exit_code, _tail(out, keep), _tail(err, keep)


def _indent(text: str, prefix: str) -> str:
    # Indented, so that no output of a command can look like a result line.
    return "".join(f"{prefix}{line}\n" for line in text.splitlines())


def _shown(title: str, data: bytes) -> str:
    text = data[-SHOWN_BYTES:].decode(errors="replace")
    return f"  {title}:\n" + _indent(text, "    ")


def _run_step(step: Step, folder: Path) -> str:
    """Run a step and set its result. Returns the details to print after a failure."""
    started = time.monotonic()
    details = "  command:\n" + _indent(shlex.join(step.command), "    ")
    reason = None
    # One byte more than the limit shows that a check would not get all of the output.
    keep = SHOWN_BYTES if step.check is None else OUTPUT_LIMIT + 1
    try:
        exit_code, stdout, stderr = _execute(step.command, folder, step.env, step.input, step.timeout, keep)
    except (OSError, ValueError) as error:
        reason = f"cannot start {step.command[0]}: {error}"
    else:
        shown = "none" if exit_code is None else exit_code
        details += f"  exit code: {shown}\n" + _shown("stdout", stdout) + _shown("stderr", stderr)
        if exit_code is None:
            reason = f"timed out after {step.timeout:g} s"
        elif exit_code != step.exit:
            reason = f"exit code {exit_code}, expected {step.exit}"
        elif step.check is not None and max(len(stdout), len(stderr)) > OUTPUT_LIMIT:
            stream = "stdout" if len(stdout) > OUTPUT_LIMIT else "stderr"
            reason = f"{stream} is larger than {OUTPUT_LIMIT // 1048576} MiB, too much to pass to the check"
        elif step.check is not None:
            output = Output(exit_code, stdout.decode(errors="replace"), stderr.decode(errors="replace"))
            try:
                step.check(output)
            except BaseException as error:  # SystemExit would end the chain without a result
                reason = str(error) or type(error).__name__
    step.seconds = round(time.monotonic() - started, 2)
    if reason is None:
        step.status = "passed"
        return ""
    step.status = "failed"
    if step.hint:
        reason = f"{reason} ({step.hint})"
    step.reason = " ".join(reason.split())
    return details


def _report(step: Step, details: str = "") -> None:
    line = f"{step.status:<7} {step.id} {step.seconds:.2f}s"
    if step.reason:
        line += f" {step.reason}"
    with _print_lock:
        sys.stdout.write(f"{line}\n{details}")
        sys.stdout.flush()


def _run_chain(chain: Chain, gpu: bool) -> None:
    stopped: Step | None = None  # the first step that did not pass
    for step in chain.steps:
        details = ""
        # A blocked step stays blocked wherever it is: it must not turn into a skip.
        issue = step.blocked or (stopped.issue if stopped else None)
        if issue is not None:
            step.status, step.issue, step.reason = "blocked", issue, f"blocked by #{issue}"
        elif stopped is not None:
            step.status, step.reason = "skipped", f"{stopped.id} did not pass"
        elif step.needs_gpu and not gpu:
            step.status, step.reason = "skipped", "needs a GPU"
        else:
            try:
                details = _run_step(step, chain.dir)
            except Exception as error:  # every declared step needs a result
                step.status, step.reason = "failed", f"harness error: {error!r}"
        if step.status != "passed" and stopped is None:
            stopped = step
        _report(step, details)


def _has_gpu(case: Case) -> bool:
    stated = os.environ.get("ACCEPT_GPU")
    if stated:
        return stated == "1"
    folder = case.work / ".gpu-probe"  # no chain can have this name
    folder.mkdir()
    for command in (
        case.formora("scene", "init", "--scene", "scene.json", "--demo-room"),
        case.formora(
            "render", "--scene", "scene.json", "--output", "probe.png", "--width", "8", "--height", "8"
        ),
    ):
        try:
            _, stdout, stderr = _execute(command, folder, {}, None, DEFAULT_TIMEOUT, OUTPUT_LIMIT)
        except OSError:
            return True
        # Only this message means "no GPU": any other failure has to show in the steps.
        if NO_ADAPTER.encode() in stdout + stderr:
            return False
    return True


def _build(target: Path, binary: Path) -> str | None:
    """Build the binary. Returns why there is none."""
    command = [os.environ.get("CARGO") or "cargo", "build", "--release", "--all-features", "--locked"]
    environment = dict(os.environ, CARGO_TARGET_DIR=str(target))
    environment.setdefault("RUSTUP_TOOLCHAIN", "1.85.0")
    print(f"accept: {shlex.join(command)}", file=sys.stderr, flush=True)
    try:
        # Not a new session, unlike a step: Ctrl-C has to reach cargo too.
        # Standard output holds only results.
        process = _start(command, cwd=ROOT, env=environment, stdout=sys.stderr)
    except OSError as error:
        return f"the build cannot start: {error}"
    try:
        status = process.wait()
    finally:
        with _running_lock:
            _running.discard(process)
    if status != 0:
        return f"the build failed with exit code {status}"
    if not binary.is_file():
        return f"the build made no {binary}"
    return None


def _finish(version: str, steps: list[Step], error: str | None = None) -> int:
    counts = {status: sum(step.status == status for step in steps) for status in STATUSES}
    passed = error is None and not counts["failed"] and not counts["blocked"]
    summary: dict[str, Any] = {
        "version": version,
        "passed": passed,
        "counts": counts,
        "steps": [step.summary() for step in steps],
    }
    if error is not None:
        summary["error"] = error
        print(f"accept: {error}", file=sys.stderr)
    print(json.dumps(summary, separators=(",", ":")), flush=True)
    return 0 if passed else 1


def _usage(message: str) -> int:
    print(f"accept: {message}", file=sys.stderr)
    return EXIT_USAGE


def _stop_on_signal(work: Path) -> None:
    """A signal for the harness alone reaches neither the steps nor the build."""

    def stop(number: int, _frame: object) -> None:
        global _stopping, _held_signal
        with _running_lock:
            if _holding:
                _held_signal = number
                return
            if _stopping:
                return  # the first signal ends everything
            _stopping = True
            _end_trees([process.pid for process in _running])
        shutil.rmtree(work, ignore_errors=True)
        os._exit(128 + number)

    for name in ("SIGINT", "SIGTERM", "SIGHUP"):
        if hasattr(signal, name):
            signal.signal(getattr(signal, name), stop)


def main(argv: list[str]) -> int:
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")

    cases = Path(os.environ.get("ACCEPT_CASES_DIR") or ROOT / "acceptance").absolute()
    known = sorted(
        (p.parent.name for p in cases.glob("*/case.py") if VERSION.fullmatch(p.parent.name)),
        key=lambda name: tuple(map(int, name.split("."))),
    )
    if len(argv) != 1 or argv[0] not in known:
        problem = "expected one version" if len(argv) != 1 else f"unknown version {argv[0]!r}"
        return _usage(
            f"{problem}\nUsage: scripts/accept.sh VERSION\nKnown versions: {', '.join(known) or 'none'}"
        )
    version = argv[0]
    if os.environ.get("ACCEPT_GPU") not in (None, "", "0", "1"):
        return _usage("ACCEPT_GPU is 0 or 1")

    target = None
    if os.environ.get("FORMORA_BIN"):
        binary = Path(os.environ["FORMORA_BIN"]).absolute()
        if not binary.is_file():
            return _usage(f"FORMORA_BIN is not a file: {binary}")
    else:
        default = Path("/tmp/cargo-target", f"formora-{ROOT.name}", "accept")
        target = Path(os.environ.get("CARGO_TARGET_DIR") or default).absolute()
        binary = target / "release" / ("formora.exe" if os.name == "nt" else "formora")

    with tempfile.TemporaryDirectory(prefix="formora-accept-", ignore_cleanup_errors=True) as directory:
        work = Path(directory).resolve()
        _stop_on_signal(work)
        case = Case(version, work, binary)
        path = cases / version / "case.py"
        try:
            # Compiled here and not imported, which would write __pycache__ beside the case.
            namespace: dict[str, Any] = {"__name__": "case", "__file__": str(path)}
            exec(compile(path.read_bytes(), str(path), "exec"), namespace)
            namespace["define"](case)
            if not case.steps:
                raise ValueError("it declares no step")
        except Exception as error:
            return _finish(version, [], f"case {version} is not valid: {type(error).__name__}: {error}")

        if target is not None and (problem := _build(target, binary)):
            return _finish(version, [], problem)
        gpu = not any(step.needs_gpu and not step.blocked for step in case.steps) or _has_gpu(case)

        threads = [threading.Thread(target=_run_chain, args=(chain, gpu)) for chain in case.chains]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        return _finish(version, case.steps)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
