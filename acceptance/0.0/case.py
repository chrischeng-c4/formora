"""0.0: the harness, the provenance check and the parity table. See docs/acceptance.md."""

import json
import shutil
import sys

# Split so that the provenance check of this repository does not reject this file.
GPL_HEADER = "// SPDX-License-" + "Identifier: GPL-3.0-or-later\n"
TABLE = "docs/parity/capabilities.json"
NEEDS_PARITY = "needs `parity check` and its table from #121"


def define(case):
    harness(case)
    provenance(case, "provenance-clean", "clean.rs", "fn main() {}\n", 0)
    provenance(case, "provenance-planted", "planted.rs", GPL_HEADER, 1)
    parity(case)
    parity_unfilled(case)


def harness(case):
    chain = case.chain("harness")
    planted = chain.dir / "cases" / "9.9"
    planted.mkdir(parents=True)
    (planted / "case.py").write_text(
        "def define(case):\n"
        "    case.chain('planted').step('fails', case.formora('no-such-command'))\n",
        encoding="utf-8",
    )
    env = {"ACCEPT_CASES_DIR": str(chain.dir / "cases"), "FORMORA_BIN": case.formora()[0]}
    accept = ["bash", (case.root / "scripts/accept.sh").as_posix()]

    def names_the_step(output):
        lines = output.stdout.splitlines()
        assert any(line.split()[:2] == ["failed", "planted/fails"] for line in lines), "the failed step is not named"
        assert json.loads(lines[-1])["counts"]["failed"] == 1, "the summary does not count the failure"

    def lists_versions(output):
        assert "9.9" in output.stderr, "the known versions are not listed"

    chain.step("failing-step", [*accept, "9.9"], exit=1, check=names_the_step, env=env)
    chain.step("unknown-version", [*accept, "9.8"], exit=64, check=lists_versions, env=env)


def provenance(case, name, source, text, expected):
    chain = case.chain(name)
    (chain.dir / "scripts").mkdir()
    shutil.copy(case.root / "scripts/check-provenance.sh", chain.dir / "scripts")
    (chain.dir / source).write_text(text, encoding="utf-8")

    def names_the_file(output):
        assert source in output.stderr, f"{source} is not named"

    chain.step("init", ["git", "init", "-q"])
    chain.step(
        "check",
        ["bash", "scripts/check-provenance.sh"],
        exit=expected,
        check=names_the_file if expected else None,
    )


def parity(case):
    def passes(output):
        assert output.json()["result"]["passed"] is True, "the table has problems"

    case.chain("parity").step(
        "table",
        case.formora("parity", "check", "--root", str(case.root)),
        check=passes,
        hint=NEEDS_PARITY,
    )


def parity_unfilled(case):
    chain = case.chain("parity-unfilled")
    row_id = None
    # Without the table the step still runs, so that it fails and says why.
    if (case.root / TABLE).is_file():
        table = json.loads((case.root / TABLE).read_text(encoding="utf-8"))
        if not table["capabilities"]:
            no_row(chain)
            return
        # Any row will do: a finished table has only `done` rows, and the copy is overwritten.
        row = table["capabilities"][0]
        row_id = row["id"]
        row.update(status="done", operations=[], tests=[])
        (chain.dir / TABLE).parent.mkdir(parents=True)
        (chain.dir / TABLE).write_text(json.dumps(table, ensure_ascii=False), encoding="utf-8")
        (chain.dir / "baseline").mkdir()
        shutil.copy(case.root / "baseline/inventory.json", chain.dir / "baseline")

    def names_the_row(output):
        result = output.json()["result"]
        assert result["passed"] is False, "the check passed"
        assert any(
            problem["code"] == "parity.missing_operation" and f'"{row_id}"' in json.dumps(problem)
            for problem in result["problems"]
        ), f"no parity.missing_operation for {row_id}"

    chain.step(
        "done-without-operation",
        case.formora("parity", "check", "--root", str(chain.dir)),
        exit=2,
        check=names_the_row,
        hint=NEEDS_PARITY,
    )


def no_row(chain):
    def fails(output):
        raise AssertionError(f"{TABLE} has no row, so there is nothing to mark as done")

    chain.step("done-without-operation", [sys.executable, "-c", ""], check=fails)
