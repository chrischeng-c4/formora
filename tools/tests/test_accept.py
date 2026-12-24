"""Tests of scripts/accept.sh, through its command line. The contract is in docs/acceptance.md."""

import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
# /bin/bash is Bash 3.2 on macOS, the oldest one that has to work.
BASH = "/bin/bash" if Path("/bin/bash").exists() else shutil.which("bash")
LINE = re.compile(r"^(passed|failed|skipped|blocked) +(\S+/\S+) +(\d+\.\d{2})s(?: +(.*))?$")
POSIX = unittest.skipIf(os.name == "nt", "needs an executable script as a fake program")


def py(code):
    """Source text of a step command that runs Python code."""
    return repr([sys.executable, "-c", textwrap.dedent(code)])


class Harness(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="formora-accept-test-")
        self.addCleanup(directory.cleanup)
        self.tmp = Path(directory.name).resolve()
        self.cases = self.tmp / "cases"
        self.cases.mkdir()

    def case(self, body, version="9.0"):
        folder = self.cases / version
        folder.mkdir(exist_ok=True)
        source = "def define(case):\n" + textwrap.indent(textwrap.dedent(body), "    ")
        (folder / "case.py").write_text(source, encoding="utf-8")

    def accept(self, *args, script=ROOT / "scripts/accept.sh", **env):
        environment = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("ACCEPT_") and key not in ("FORMORA_BIN", "CARGO", "CARGO_TARGET_DIR")
        }
        # Python stands in for the binary: these tests are about the harness.
        environment.update(
            ACCEPT_PYTHON=sys.executable,
            ACCEPT_CASES_DIR=str(self.cases),
            FORMORA_BIN=sys.executable,
        )
        for key, value in env.items():
            if value is None:
                environment.pop(key, None)
            else:
                environment[key] = str(value)
        return subprocess.run(
            [BASH, Path(script).as_posix(), *args],
            cwd=self.tmp,
            env=environment,
            capture_output=True,
            encoding="utf-8",
            timeout=30,
        )

    def results(self, run):
        """The summary, after checking that the step lines agree with it."""
        lines = run.stdout.splitlines()
        self.assertTrue(lines, run.stderr)
        summary = json.loads(lines[-1])
        printed = {m[2]: m[1] for m in map(LINE.match, lines) if m}
        self.assertEqual(printed, {s["id"]: s["status"] for s in summary["steps"]}, run.stdout)
        counted = {
            status: sum(s["status"] == status for s in summary["steps"])
            for status in ("passed", "failed", "skipped", "blocked")
        }
        self.assertEqual(summary["counts"], counted)
        return summary

    def statuses(self, run):
        return {s["id"]: s["status"] for s in self.results(run)["steps"]}

    def reason(self, run, step):
        return next(s for s in self.results(run)["steps"] if s["id"] == step)["reason"]

    def script(self, name, code):
        path = self.tmp / name
        path.write_text(f"#!{sys.executable}\n" + textwrap.dedent(code), encoding="utf-8")
        path.chmod(0o755)
        return path


class Steps(Harness):
    def test_passing_case_prints_each_step_and_a_summary_and_exits_0(self):
        self.case(f"""
            chain = case.chain('a')
            chain.step('one', {py('print(1)')})
            chain.step('two', case.formora('-c', 'print(2)'))
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        summary = self.results(run)
        self.assertEqual((summary["version"], summary["passed"]), ("9.0", True))
        self.assertEqual([s["id"] for s in summary["steps"]], ["a/one", "a/two"])
        for step in summary["steps"]:
            self.assertGreaterEqual(step["seconds"], 0)

    def test_failed_step_exits_1_and_shows_name_command_exit_code_and_output(self):
        self.case(f"""
            chain = case.chain('a')
            chain.step('breaks', {py("import sys; print('out-text'); print('err-text', file=sys.stderr); sys.exit(3)")}, hint='see issue 7')
            chain.step('after', {py('pass')})
            case.chain('b').step('independent', {py('pass')})
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertEqual(
            self.statuses(run), {"a/breaks": "failed", "a/after": "skipped", "b/independent": "passed"}
        )
        self.assertFalse(self.results(run)["passed"])
        for text in ("command:", sys.executable, "exit code: 3", "stdout:", "out-text", "stderr:", "err-text"):
            self.assertIn(text, run.stdout)
        self.assertIn("see issue 7", self.reason(run, "a/breaks"))
        self.assertIn("a/breaks", self.reason(run, "a/after"))

    def test_expected_exit_code_and_check_decide_the_result(self):
        self.case(f"""
            def is_two(output):
                assert output.json()['n'] == 2, 'n is not two'
            case.chain('expected').step('exit', {py('raise SystemExit(2)')}, exit=2)
            case.chain('good').step('check', {py("print('{\"n\": 2}')")}, check=is_two)
            case.chain('bad').step('check', {py("print('{\"n\": 3}')")}, check=is_two)
            case.chain('text').step('check', {py("print('not json')")}, check=is_two)
            case.chain('zero').step('exit', {py('pass')}, exit=2)
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertEqual(
            self.statuses(run),
            {
                "expected/exit": "passed",
                "good/check": "passed",
                "bad/check": "failed",
                "text/check": "failed",
                "zero/exit": "failed",
            },
        )
        self.assertIn("n is not two", self.reason(run, "bad/check"))

    def test_program_that_cannot_start_fails_the_step(self):
        self.case("case.chain('a').step('missing', ['formora-no-such-program'])")
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertIn("formora-no-such-program", self.reason(run, "a/missing"))

    def test_steps_of_a_chain_run_in_order_in_one_temporary_folder(self):
        mark = self.tmp / "folders"
        self.case(f"""
            chain = case.chain('a')
            (chain.dir / 'declared').write_text('d')
            chain.step('write', {py("open('declared'); open('made', 'w').write('1')")})
            chain.step('read', {py(f"import os; open('made'); open({str(mark)!r}, 'w').write(os.getcwd() + chr(10) + os.path.abspath(os.pardir))")})
            case.chain('b').step('separate', {py("import os; assert not os.path.exists('made')")})
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        folder, work = map(Path, mark.read_text().splitlines())
        self.assertFalse(folder.is_relative_to(ROOT))
        self.assertFalse(folder.exists(), "the temporary folder stays")
        self.assertFalse(work.exists())

    def test_chains_run_at_the_same_time(self):
        def meet(mine, other):
            return py(f"""
                import pathlib, time
                pathlib.Path({str(self.tmp / mine)!r}).touch()
                while not pathlib.Path({str(self.tmp / other)!r}).exists():
                    time.sleep(0.01)
            """)

        self.case(f"""
            case.chain('a').step('meet', {meet('a', 'b')}, timeout=10)
            case.chain('b').step('meet', {meet('b', 'a')}, timeout=10)
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_summary_lists_steps_in_declaration_order(self):
        self.case(f"""
            case.chain('slow').step('s', {py('import time; time.sleep(0.5)')})
            case.chain('fast').step('s', {py('pass')})
        """)
        run = self.accept("9.0")
        self.assertEqual([s["id"] for s in self.results(run)["steps"]], ["slow/s", "fast/s"])

    def test_input_and_env_reach_the_command_and_stdin_is_otherwise_empty(self):
        read = py("import os, sys; print(sys.stdin.read() + os.environ.get('EXTRA', '-'))")
        self.case(f"""
            def equals(text):
                def check(output):
                    assert output.stdout.strip() == text, output.stdout
                return check
            chain = case.chain('a')
            chain.step('given', {read}, input='in-', env={{'EXTRA': 'env'}}, check=equals('in-env'))
            chain.step('empty', {read}, check=equals('-'))
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_long_and_non_utf8_output_is_cut_to_its_end(self):
        noisy = py("""
            import sys
            sys.stdout.buffer.write(b'HEAD' + b'x' * 1000000 + bytes([255, 254]) + b'TAIL')
            sys.exit(1)
        """)
        self.case(f"case.chain('a').step('noisy', {noisy})")
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn("TAIL", run.stdout)
        self.assertNotIn("HEADx", run.stdout)  # the command line itself holds "HEAD"
        self.assertLess(len(run.stdout), 20000)

    def test_output_over_the_limit_fails_a_step_with_a_check(self):
        mark = self.tmp / "checked"
        limit = 16 * 1024 * 1024

        def writes(stream, size):
            return py(f"import sys; sys.{stream}.buffer.write(b'x' * {size})")

        self.case(f"""
            def check(output):
                open({str(mark)!r}, 'w').close()
            case.chain('out').step('s', {writes('stdout', limit + 1)}, check=check)
            case.chain('err').step('s', {writes('stderr', limit + 1)}, check=check)
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertEqual(self.statuses(run), {"out/s": "failed", "err/s": "failed"})
        for stream in ("out", "err"):
            self.assertIn(f"std{stream} is larger than 16 MiB", self.reason(run, f"{stream}/s"))
        self.assertFalse(mark.exists(), "the check got cut output")
        self.assertLess(len(run.stdout), 20000)

        self.case(f"""
            def whole(output):
                assert len(output.stdout) == {limit}, len(output.stdout)
            case.chain('at').step('s', {writes('stdout', limit)}, check=whole)
            case.chain('unchecked').step('s', {writes('stdout', limit + 1)})
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout[-2000:] + run.stderr)

    @POSIX
    def test_large_output_is_not_read_into_memory(self):
        noisy = py("""
            import sys
            for stream in (sys.stdout, sys.stderr):
                for _ in range(64):
                    stream.buffer.write(b'x' * 1048576)
            sys.exit(1)
        """)
        # The case runs inside the harness, so it can measure the harness.
        self.case(f"""
            import resource, sys
            def peak():
                unit = 1 if sys.platform == 'darwin' else 1024
                return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * unit
            before = peak()
            def small(output):
                assert peak() - before < 32 * 1048576, f'the harness grew by {{peak() - before}} bytes'
            chain = case.chain('a')
            chain.step('noisy', {noisy}, exit=1)
            chain.step('measure', {py('pass')}, check=small)
        """)
        run = self.accept("9.0")
        self.assertEqual(self.statuses(run), {"a/noisy": "passed", "a/measure": "passed"}, run.stdout[-2000:])


class Timeouts(Harness):
    def spawner(self, beats, then):
        """A command that starts a child which adds to the file `beats` while it lives."""
        child = textwrap.dedent(f"""
            import time
            for _ in range(200):
                with open({str(beats)!r}, 'a') as file:
                    file.write('.')
                time.sleep(0.1)
        """)
        return py(f"""
            import subprocess, sys, time
            subprocess.Popen([sys.executable, '-c', {child!r}])
            {then}
        """)

    def assert_ended(self, beats):
        # Not "it was too slow to do something": on a busy machine the harness needs seconds too.
        time.sleep(0.5)
        before = beats.stat().st_size if beats.exists() else 0
        time.sleep(1)
        after = beats.stat().st_size if beats.exists() else 0
        self.assertEqual(before, after, "a process of the step still runs")

    def test_timeout_ends_the_whole_process_tree_and_fails_the_step(self):
        beats = self.tmp / "beats"
        self.case(f"""
            chain = case.chain('a')
            chain.step('hangs', {self.spawner(beats, 'time.sleep(20)')}, timeout=0.4)
            chain.step('after', {py('pass')})
        """)
        started = time.monotonic()
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertLess(time.monotonic() - started, 10)
        self.assertEqual(self.statuses(run), {"a/hangs": "failed", "a/after": "skipped"})
        self.assertIn("timed out after 0.4", self.reason(run, "a/hangs"))
        self.assert_ended(beats)

    @POSIX
    def test_process_left_by_a_finished_step_is_ended(self):
        beats = self.tmp / "beats"
        self.case(f"case.chain('a').step('leaves', {self.spawner(beats, 'pass')})")
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assert_ended(beats)

    @POSIX
    def test_timeout_ends_a_process_that_left_the_group(self):
        beats = self.tmp / "beats"
        hangs = self.spawner(beats, "time.sleep(20)").replace("])\\n", "], start_new_session=True)\\n")
        self.assertIn("start_new_session", hangs)
        self.case(f"case.chain('a').step('hangs', {hangs}, timeout=0.4)")
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assert_ended(beats)

    @POSIX
    def test_ending_a_tree_needs_no_other_program(self):
        # `ps` once took over ten seconds on a busy machine. The harness then knew only the
        # step itself and left the process that had its own session.
        beats = self.tmp / "beats"
        tools = self.tmp / "tools"
        tools.mkdir()
        (tools / "ps").write_text("#!/bin/sh\nexec sleep 30\n")
        (tools / "ps").chmod(0o755)
        hangs = self.spawner(beats, "time.sleep(20)").replace("])\\n", "], start_new_session=True)\\n")
        self.case(f"case.chain('a').step('hangs', {hangs}, timeout=0.4)")
        started = time.monotonic()
        run = self.accept("9.0", PATH=f"{tools}{os.pathsep}{os.environ['PATH']}")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertLess(time.monotonic() - started, 8)
        self.assert_ended(beats)

    @POSIX
    def test_timeout_ends_a_process_that_keeps_starting_others(self):
        # A process that starts between the list and the end of its parent is on no list.
        folder = self.tmp / "many"
        folder.mkdir()
        self.case(f"""
            case.chain('a').step('hangs', {py(f"""
                import subprocess, time
                beat = 'i=0; while [ $i -lt 25 ]; do echo >>"$0"; sleep 0.2; i=$((i+1)); done'
                for number in range(150):
                    subprocess.Popen(['/bin/sh', '-c', beat, {str(folder)!r} + '/' + str(number)], start_new_session=True)
                    time.sleep(0.02)
                time.sleep(20)
            """)}, timeout=2)
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        time.sleep(0.5)
        before = {file.name: file.stat().st_size for file in folder.iterdir()}
        self.assertGreater(len(before), 3)
        time.sleep(1)
        after = {file.name: file.stat().st_size for file in folder.iterdir()}
        self.assertEqual(before, after, "a process of the step still runs")

    @POSIX
    def test_signal_to_the_harness_ends_the_running_steps(self):
        beats = self.tmp / "beats"
        started = self.tmp / "started"
        self.case(f"""
            case.chain('a').step('hangs', {self.spawner(beats, f"open({str(started)!r}, 'w').close(); time.sleep(20)")})
        """)
        environment = dict(
            os.environ, ACCEPT_PYTHON=sys.executable, ACCEPT_CASES_DIR=str(self.cases), FORMORA_BIN=sys.executable
        )
        with subprocess.Popen(
            [BASH, str(ROOT / "scripts/accept.sh"), "9.0"], env=environment, stdout=subprocess.DEVNULL
        ) as harness:
            deadline = time.monotonic() + 10
            while not started.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            harness.send_signal(signal.SIGTERM)
            self.assertEqual(harness.wait(10), 128 + signal.SIGTERM)
        self.assert_ended(beats)

    # Runs a step in this process. The step starts a process with its own session and hangs.
    # Arguments: a name for the test to use, and the file for the ID of that process.
    ONE_STEP = f"""
        import os, signal, sys, threading, time
        from pathlib import Path

        sys.path.insert(0, {str(ROOT / "scripts")!r})
        import acceptlib

        name, pidfile = sys.argv[1], Path(sys.argv[2])
        STEP = '; '.join([
            'import os, subprocess, sys, time',
            'child = subprocess.Popen(["sleep", "60"], start_new_session=True)',
            'open(sys.argv[1] + ".part", "w").write(str(child.pid))',
            'os.rename(sys.argv[1] + ".part", sys.argv[1])',
            'time.sleep(60)',
        ])

        def step(timeout):
            command = [sys.executable, "-c", STEP, str(pidfile)]
            acceptlib._execute(command, pidfile.parent, {{}}, None, timeout, 1024)
    """

    def assert_one_step_ends(self, code, exit_code, names=("step",)):
        script = self.tmp / "one_step.py"
        script.write_text(textwrap.dedent(self.ONE_STEP) + textwrap.dedent(code), encoding="utf-8")
        runs = [
            subprocess.Popen([sys.executable, str(script), name, str(self.tmp / f"{name}.pid")]) for name in names
        ]
        for name, run in zip(names, runs, strict=True):
            with self.subTest(name):
                self.assertEqual(run.wait(30), exit_code)
                pid = int((self.tmp / f"{name}.pid").read_text())
                deadline = time.monotonic() + 3
                try:
                    while time.monotonic() < deadline:
                        os.kill(pid, 0)
                        time.sleep(0.05)
                    os.kill(pid, signal.SIGKILL)  # do not leave it behind when the test fails
                    self.fail("the process that left the group survived")
                except ProcessLookupError:
                    pass

    @POSIX
    def test_timeout_ends_a_process_that_is_listed_late(self):
        # A process can be inside the system call that starts another one when the signal to
        # stop arrives. Measured on a busy Mac: the new process was listed 4 ms later.
        self.assert_one_step_ends(
            """
            find = acceptlib._child_finder
            first = None

            def late_finder():
                global first
                first = first or time.monotonic()
                return find() if time.monotonic() - first > 0.05 else lambda pid: []

            acceptlib._child_finder = late_finder
            if name == "harness is held up":  # for longer than it waits for a new process
                sleep = time.sleep
                time.sleep = lambda seconds: sleep(max(seconds, 0.4))
            step(4)
            """,
            0,
            ("harness runs", "harness is held up"),
        )

    @POSIX
    def test_signal_while_a_tree_ends_does_not_cut_that(self):
        # The signal arrives when the step has ended and the process that left its group has not.
        # That process no longer has a parent in the tree, so nobody could find it later.
        self.assert_one_step_ends(
            """
            real_kill = os.kill
            signalled = False

            def racing_kill(pid, number):
                global signalled
                real_kill(pid, number)
                if number == signal.SIGKILL and not signalled:
                    signalled = True
                    time.sleep(0.3)  # until the system has ended the step
                    real_kill(os.getpid(), signal.SIGTERM)
                    time.sleep(0.5)

            os.kill = racing_kill
            acceptlib._stop_on_signal(pidfile.with_suffix(".work"))
            if name == "main thread":
                step(4)
            elif name == "other thread":
                threading.Thread(target=step, args=(4,), daemon=True).start()
            else:
                threading.Thread(target=step, args=(60,), daemon=True).start()
                while not pidfile.exists():
                    time.sleep(0.01)
                signal.raise_signal(signal.SIGTERM)
            time.sleep(20)
            """,
            128 + signal.SIGTERM,
            ("main thread", "other thread", "second signal"),
        )

    @POSIX
    def test_signal_while_a_step_starts_ends_that_step(self):
        # The signal arrives inside Popen, before the process is in the set of running ones.
        # The step runs on this thread, because a signal handler always runs on the main thread.
        pidfile = self.tmp / "pid"
        script = self.tmp / "race.py"
        script.write_text(
            textwrap.dedent(f"""
                import signal, subprocess, sys
                from pathlib import Path

                sys.path.insert(0, {str(ROOT / "scripts")!r})
                import acceptlib

                COMMAND = ["sleep", "60"]
                RealPopen = subprocess.Popen

                class RacingPopen(RealPopen):
                    def __init__(self, command, *args, **kwargs):
                        super().__init__(command, *args, **kwargs)
                        if command == COMMAND:
                            Path({str(pidfile)!r}).write_text(str(self.pid))
                            signal.raise_signal(signal.SIGTERM)

                subprocess.Popen = RacingPopen
                acceptlib._stop_on_signal(Path({str(self.tmp / "work")!r}))
                acceptlib._execute(COMMAND, Path({str(self.tmp)!r}), {{}}, None, 60, 1024)
            """),
            encoding="utf-8",
        )
        run = subprocess.run([sys.executable, str(script)], capture_output=True, encoding="utf-8", timeout=30)
        self.assertEqual(run.returncode, 128 + signal.SIGTERM, run.stdout + run.stderr)
        pid = int(pidfile.read_text())
        deadline = time.monotonic() + 5
        try:
            while True:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                self.assertLess(time.monotonic(), deadline, "the process of the step survived")
                time.sleep(0.05)
        finally:
            try:
                os.kill(pid, signal.SIGKILL)  # do not leave it behind when the test fails
            except ProcessLookupError:
                pass


class NotRun(Harness):
    def test_gpu_steps_are_skipped_and_counted_without_a_gpu(self):
        mark = self.tmp / "ran"
        touch = py(f"open({str(mark)!r}, 'w').close()")
        self.case(f"""
            chain = case.chain('a')
            chain.step('render', {touch}, needs_gpu=True)
            chain.step('compare', {touch})
            case.chain('b').step('cpu', {py('pass')})
        """)
        run = self.accept("9.0", ACCEPT_GPU="0")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(self.statuses(run), {"a/render": "skipped", "a/compare": "skipped", "b/cpu": "passed"})
        self.assertEqual(self.results(run)["counts"]["skipped"], 2)
        self.assertIn("GPU", self.reason(run, "a/render"))
        self.assertFalse(mark.exists())

        run = self.accept("9.0", ACCEPT_GPU="1")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(set(self.statuses(run).values()), {"passed"})
        self.assertTrue(mark.exists())

    def test_blocked_step_names_the_issue_and_does_not_pass(self):
        mark = self.tmp / "ran"
        touch = py(f"open({str(mark)!r}, 'w').close()")
        self.case(f"""
            chain = case.chain('a')
            chain.step('sign', {touch}, blocked=200)
            chain.step('ship', {touch})
            case.chain('b').step('other', {py('pass')})
        """)
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertEqual(self.statuses(run), {"a/sign": "blocked", "a/ship": "blocked", "b/other": "passed"})
        summary = self.results(run)
        self.assertFalse(summary["passed"])
        self.assertEqual([s.get("issue") for s in summary["steps"]], [200, 200, None])
        self.assertIn("#200", self.reason(run, "a/sign"))
        self.assertFalse(mark.exists())

    def test_blocked_step_after_a_skipped_step_stays_blocked(self):
        self.case(f"""
            chain = case.chain('a')
            chain.step('render', {py('pass')}, needs_gpu=True)
            chain.step('sign', {py('pass')}, blocked=200)
        """)
        run = self.accept("9.0", ACCEPT_GPU="0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertEqual(self.statuses(run), {"a/render": "skipped", "a/sign": "blocked"})

    def test_wrong_gpu_value_is_a_usage_error(self):
        self.case(f"case.chain('a').step('s', {py('pass')})")
        run = self.accept("9.0", ACCEPT_GPU="yes")
        self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
        self.assertIn("ACCEPT_GPU", run.stderr)

    @POSIX
    def test_harness_looks_for_a_gpu_with_the_binary(self):
        self.case("case.chain('a').step('render', case.formora('use-gpu'), needs_gpu=True)")
        for message, status in (
            ("", "passed"),
            ("No suitable graphics adapter found; none", "skipped"),
            # A broken renderer must not look like a missing GPU.
            ("shader did not compile", "passed"),
        ):
            with self.subTest(message=message):
                binary = self.script(
                    "formora",
                    f"""
                    import json, sys
                    message = {message!r}
                    if sys.argv[1] == 'render' and message:
                        print(json.dumps({{'error': message}}))
                        sys.exit(1)
                    """,
                )
                run = self.accept("9.0", FORMORA_BIN=binary)
                self.assertEqual(self.statuses(run), {"a/render": status}, run.stdout)

    @POSIX
    def test_no_gpu_search_without_a_gpu_step(self):
        log = self.tmp / "calls"
        binary = self.script("formora", f"import sys\nopen({str(log)!r}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n")
        self.case("case.chain('a').step('s', case.formora('only-call'))")
        run = self.accept("9.0", FORMORA_BIN=binary)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(log.read_text(), "only-call\n")


class CommandLine(Harness):
    def test_unknown_version_exits_64_and_lists_known_versions_in_numeric_order(self):
        for version in ("0.10", "0.2", "0.0"):
            self.case(f"case.chain('a').step('s', {py('pass')})", version)
        (self.cases / "0.3").mkdir()
        run = self.accept("7.7")
        self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
        self.assertEqual(re.findall(r"\b0\.\d+", run.stderr), ["0.0", "0.2", "0.10"])

    def test_wrong_command_lines_exit_64(self):
        self.case(f"case.chain('a').step('s', {py('pass')})")
        for args in ((), ("9.0", "9.0"), ("../cases/9.0",), ("",), ("--help-me",), ("9.0/",)):
            with self.subTest(args=args):
                run = self.accept(*args)
                self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
                self.assertIn("9.0", run.stderr)

    def test_invalid_case_runs_nothing_and_exits_1(self):
        mark = self.tmp / "ran"
        touch = py(f"open({str(mark)!r}, 'w').close()")
        first = f"chain = case.chain('a')\nchain.step('first', {touch})\n"
        for label, body in {
            "raises": first + "raise RuntimeError('boom')",
            "no step": "case.chain('a')",
            "duplicate chain": first + "case.chain('a')",
            "duplicate step": first + f"chain.step('first', {touch})",
            "space in step name": first + f"chain.step('two words', {touch})",
            "slash in chain name": first + "case.chain('x/y')",
            "empty command": first + "chain.step('s', [])",
            "shell line": first + "chain.step('s', 'echo hello')",
            "zero timeout": first + f"chain.step('s', {touch}, timeout=0)",
            "endless timeout": first + f"chain.step('s', {touch}, timeout=float('inf'))",
            "blocked without number": first + f"chain.step('s', {touch}, blocked=True)",
        }.items():
            with self.subTest(label):
                self.case(body)
                run = self.accept("9.0")
                self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
                summary = self.results(run)
                self.assertEqual((summary["passed"], summary["steps"]), (False, []))
                self.assertTrue(summary["error"])
                self.assertFalse(mark.exists())

    def test_syntax_error_in_a_case_exits_1(self):
        self.case("this is not python")
        run = self.accept("9.0")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertTrue(self.results(run)["error"])

    def test_missing_binary_is_a_usage_error(self):
        self.case(f"case.chain('a').step('s', {py('pass')})")
        run = self.accept("9.0", FORMORA_BIN=self.tmp / "nothing")
        self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
        self.assertIn("FORMORA_BIN", run.stderr)

    def test_python_that_cannot_run_the_harness_is_a_usage_error(self):
        self.case(f"case.chain('a').step('s', {py('pass')})")
        run = self.accept("9.0", ACCEPT_PYTHON=self.tmp / "no-python")
        self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
        self.assertIn("ACCEPT_PYTHON", run.stderr)

    @POSIX
    def test_relative_binary_path_starts_at_the_caller(self):
        self.script("formora", "print('mine')\n")
        self.case("case.chain('a').step('s', case.formora())")
        run = self.accept("9.0", FORMORA_BIN="./formora")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)


@POSIX
class Build(Harness):
    def cargo(self, exit_code=0):
        log = self.tmp / "cargo.log"
        cargo = self.script(
            "cargo",
            f"""
            import json, os, pathlib, sys
            with open({str(log)!r}, 'a') as out:
                out.write(json.dumps(sys.argv[1:]) + '\\n')
            print('build-log-line')
            if {exit_code}:
                sys.exit({exit_code})
            binary = pathlib.Path(os.environ['CARGO_TARGET_DIR'], 'release', 'formora')
            binary.parent.mkdir(parents=True)
            binary.write_text('#!{sys.executable}\\n')
            binary.chmod(0o755)
            """,
        )
        return cargo, log

    def build(self, version, cargo):
        return self.accept(version, FORMORA_BIN=None, CARGO=cargo, CARGO_TARGET_DIR=self.tmp / "target")

    def test_binary_is_built_once_in_release_with_all_features(self):
        cargo, log = self.cargo()
        self.case("""
            case.chain('a').step('s', case.formora())
            case.chain('b').step('s', case.formora())
        """)
        run = self.build("9.0", cargo)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][0], "build")
        for flag in ("--release", "--all-features", "--locked"):
            self.assertIn(flag, calls[0])
        self.assertNotIn("build-log-line", run.stdout)
        self.assertIn("build-log-line", run.stderr)

    def test_failed_build_exits_1_and_runs_no_step(self):
        cargo, _log = self.cargo(exit_code=101)
        self.case("case.chain('a').step('s', case.formora())")
        run = self.build("9.0", cargo)
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        summary = self.results(run)
        self.assertEqual((summary["passed"], summary["steps"]), (False, []))
        self.assertIn("build", summary["error"])

    def test_build_without_cargo_or_without_a_binary_exits_1(self):
        self.case("case.chain('a').step('s', case.formora())")
        for cargo, message in (
            (self.tmp / "no-cargo", "cannot start"),
            (self.script("idle", ""), "made no"),
        ):
            with self.subTest(message):
                run = self.build("9.0", cargo)
                self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
                self.assertIn(message, self.results(run)["error"])

    def test_unknown_version_builds_nothing(self):
        cargo, log = self.cargo()
        run = self.build("7.7", cargo)
        self.assertEqual(run.returncode, 64, run.stdout + run.stderr)
        self.assertFalse(log.exists())

    def signalled_build(self, number):
        """Start a build that hangs, signal the harness, and return what the build left."""
        mark = self.tmp / f"survived-{number}"
        started = self.tmp / f"started-{number}"
        child = f"import time; time.sleep(1); open({str(mark)!r}, 'w').close()"
        cargo = self.script(
            "cargo",
            f"""
            import os, subprocess, sys, time
            subprocess.Popen([sys.executable, '-c', {child!r}])
            with open({str(started)!r} + '.part', 'w') as out:
                out.write(f'{{os.getpid()}} {{os.getpgrp()}}')
            os.rename({str(started)!r} + '.part', {str(started)!r})
            time.sleep(20)
            """,
        )
        self.case("case.chain('a').step('s', case.formora())")
        environment = dict(
            os.environ,
            ACCEPT_PYTHON=sys.executable,
            ACCEPT_CASES_DIR=str(self.cases),
            CARGO=str(cargo),
            CARGO_TARGET_DIR=str(self.tmp / "target"),
        )
        environment.pop("FORMORA_BIN", None)
        with subprocess.Popen(
            [BASH, str(ROOT / "scripts/accept.sh"), "9.0"],
            env=environment,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        ) as harness:
            deadline = time.monotonic() + 10
            while not started.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            pid, group = map(int, started.read_text().split())
            harness.send_signal(number)
            self.assertEqual(harness.wait(10), 128 + number)
        time.sleep(1.5)
        try:
            os.kill(pid, signal.SIGKILL)  # do not leave it behind when the test fails
            alive = True
        except ProcessLookupError:
            alive = False
        return harness.pid, group, alive, mark.exists()

    def test_signal_to_the_harness_ends_the_build(self):
        for number in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(number=number):
                harness, group, alive, child_ran = self.signalled_build(number)
                self.assertFalse(alive, "cargo survived")
                self.assertFalse(child_ran, "a process of the build survived")
                # Ctrl-C goes to the process group of the terminal: cargo has to stay in it.
                self.assertEqual(group, harness)


@POSIX
class CaseZero(Harness):
    """The real 0.0 case on a small copy of the repository, with a stand-in binary."""

    PARITY = """
        import json, pathlib, sys
        args = sys.argv[1:]
        if args[:3] != ['parity', 'check', '--root']:
            print('Usage: formora ...', file=sys.stderr)
            sys.exit(64)
        table = json.loads(pathlib.Path(args[3], 'docs/parity/capabilities.json').read_text())
        problems = [{'code': 'parity.missing_operation', 'id': row['id']}
                    for row in table['capabilities'] if row['status'] == 'done' and not row['operations']]
        print(json.dumps({'ok': True, 'result': {'passed': not problems, 'problems': problems}}))
        sys.exit(2 if problems else 0)
    """

    def setUp(self):
        super().setUp()
        self.repo = self.tmp / "repo"
        for name in ("scripts/accept.sh", "scripts/acceptlib.py", "scripts/check-provenance.sh", "acceptance/0.0/case.py"):
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, self.repo / name)
        (self.repo / "docs/parity").mkdir(parents=True)
        (self.repo / "docs/parity/capabilities.json").write_text(
            json.dumps({"capabilities": [{"id": "core.sample", "status": "missing", "operations": [], "tests": []}]})
        )
        (self.repo / "baseline").mkdir()
        (self.repo / "baseline/inventory.json").write_text("{}")

    def files(self):
        return {path: path.read_bytes() for path in self.repo.rglob("*") if path.is_file()}

    def run_case(self, binary):
        return self.accept("0.0", script=self.repo / "scripts/accept.sh", ACCEPT_CASES_DIR=None, FORMORA_BIN=binary)

    def test_passes_with_a_parity_command_and_leaves_the_repository_alone(self):
        before = self.files()
        run = self.run_case(self.script("formora", self.PARITY))
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(
            self.statuses(run),
            {
                "harness/failing-step": "passed",
                "harness/unknown-version": "passed",
                "provenance-clean/init": "passed",
                "provenance-clean/check": "passed",
                "provenance-planted/init": "passed",
                "provenance-planted/check": "passed",
                "parity/table": "passed",
                "parity-unfilled/done-without-operation": "passed",
            },
        )
        self.assertEqual(self.files(), before)

    def table(self, rows):
        (self.repo / "docs/parity/capabilities.json").write_text(json.dumps({"capabilities": rows}))

    def test_passes_when_every_row_of_the_table_is_done(self):
        self.table([{"id": "core.sample", "status": "done", "operations": ["core.sample"], "tests": ["t"]}])
        run = self.run_case(self.script("formora", self.PARITY))
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(self.statuses(run)["parity-unfilled/done-without-operation"], "passed")

    def test_empty_table_fails_the_step_and_says_why(self):
        self.table([])
        run = self.run_case(self.script("formora", self.PARITY))
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertEqual(self.statuses(run)["parity-unfilled/done-without-operation"], "failed")
        self.assertIn("has no row", self.reason(run, "parity-unfilled/done-without-operation"))

    def test_fails_clearly_without_the_parity_command(self):
        run = self.run_case(self.script("formora", "import sys\nsys.exit(64)\n"))
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        failed = {s["id"]: s["reason"] for s in self.results(run)["steps"] if s["status"] != "passed"}
        self.assertEqual(set(failed), {"parity/table", "parity-unfilled/done-without-operation"})
        for reason in failed.values():
            self.assertIn("#121", reason)


if __name__ == "__main__":
    unittest.main()
