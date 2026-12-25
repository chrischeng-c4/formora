"""scripts/verify.sh: how many lanes run at once, with which command, and what fails."""
import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipIf(os.name == "nt", "the stand-in for cargo is a POSIX script")
class Lanes(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = Path(folder.name)
        self.log = self.tmp / "calls"
        # Writes a line at its start and at its end, so that the order shows an overlap.
        self.cargo = self.tmp / "queued-cargo"
        self.cargo.write_text(
            textwrap.dedent(f"""\
                #!/bin/sh
                echo "start $1" >>"{self.log}"
                echo "$CARGO_TARGET_DIR" >>"{self.tmp}/targets"
                sleep 0.3
                echo "end $1" >>"{self.log}"
                [ "$1" != "$FAIL" ]
            """)
        )
        self.cargo.chmod(0o755)
        # The script puts the toolchain that rustup names first in PATH. With this one, a call
        # that does not use VERIFY_CARGO fails at once and never starts a real build.
        tools = self.tmp / "tools"
        tools.mkdir()
        for name, text in {"rustup": f'echo "{tools}/cargo"', "cargo": "echo not VERIFY_CARGO >&2; exit 99"}.items():
            (tools / name).write_text(f"#!/bin/sh\n{text}\n")
            (tools / name).chmod(0o755)
        self.path = f"{tools}{os.pathsep}{os.environ['PATH']}"

    def verify(self, *lanes, **environment):
        kept = {k: v for k, v in os.environ.items() if k != "CI" and not k.startswith("VERIFY_")}
        run = subprocess.run(
            ["bash", str(ROOT / "scripts/verify.sh"), *lanes],
            env=kept
            | {"PATH": self.path, "VERIFY_CARGO": str(self.cargo), "VERIFY_TARGET_ROOT": str(self.tmp / "out")}
            | environment,
            capture_output=True,
            encoding="utf-8",
            timeout=60,
        )
        return run, self.log.read_text().splitlines() if self.log.exists() else []

    def test_one_lane_at_a_time_outside_ci(self):
        run, calls = self.verify("clippy", "test")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(calls, ["start clippy", "end clippy", "start test", "end test"])

    def test_all_lanes_at_once_in_ci(self):
        _, calls = self.verify("clippy", "test", CI="true")
        self.assertEqual(sorted(calls[:2]), ["start clippy", "start test"])

    def test_the_number_of_lanes_is_a_choice(self):
        _, calls = self.verify("clippy", "test", VERIFY_LANES="2")
        self.assertEqual(sorted(calls[:2]), ["start clippy", "start test"])
        self.log.unlink()
        _, calls = self.verify("clippy", "test", CI="true", VERIFY_LANES="1")
        self.assertEqual(calls[1], "end clippy")

    def test_lanes_share_a_target_folder_unless_they_run_at_once(self):
        # A folder for each lane takes several times the space, but one folder for lanes
        # that run at once would make them wait for the same lock.
        for lanes_at_once, folders in [("1", {"shared"}), ("2", {"clippy", "test"})]:
            (self.tmp / "targets").unlink(missing_ok=True)
            self.verify("clippy", "test", VERIFY_LANES=lanes_at_once)
            used = (self.tmp / "targets").read_text().split()
            self.assertEqual({Path(folder).name for folder in used}, folders)

    def test_a_failure_does_not_stop_the_other_lanes(self):
        run, calls = self.verify("clippy", "test", FAIL="clippy")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertIn("end test", calls)
        self.assertRegex(run.stdout, r"clippy +FAILED")
        self.assertRegex(run.stdout, r"test +passed")

    def test_each_call_of_cargo_can_be_replaced(self):
        lanes = ["format", "features", "consumer_test", "consumer_clippy", "consumer_gpu"]
        run, calls = self.verify(*lanes, VERIFY_LANES="9")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(len(calls), 2 * (2 + 10 + 1 + 1 + 1))

    def test_no_lane_names_cargo_itself(self):
        # The lane `binary` runs what it builds, so a stand-in cannot take the place of cargo there.
        source = (ROOT / "scripts/verify.sh").read_text(encoding="utf-8")
        self.assertEqual(re.findall(r"^ *cargo .*|&& cargo .*", source, re.MULTILINE), [])
        self.assertIn('"$cargo" build', source)

    def test_a_wrong_number_or_name_runs_nothing(self):
        for lanes, environment in [
            (["clippy"], {"VERIFY_LANES": "0"}),
            (["clippy"], {"VERIFY_LANES": "two"}),
            (["clippy", "clipy"], {}),
            (["clippy test"], {}),
        ]:
            run, calls = self.verify(*lanes, **environment)
            self.assertEqual((run.returncode, calls), (64, []), run.stderr)


if __name__ == "__main__":
    unittest.main()
