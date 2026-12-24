"""Acceptance harness behind scripts/accept.sh. The contract is in docs/acceptance.md."""

from __future__ import annotations

import json
import sys
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

DEFAULT_TIMEOUT = 60.0
STATUSES = ("passed", "failed", "skipped", "blocked")


@dataclass(frozen=True)
class Output:
    exit_code: int
    stdout: str
    stderr: str

    def json(self) -> Any:
        return json.loads(self.stdout)


class Chain:
    """The ordered steps of one project. Chains run at the same time."""

    dir: Path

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
        raise NotImplementedError("Chain.step is not implemented")


class Case:
    """What define() in acceptance/VERSION/case.py receives."""

    version: str
    root: Path
    work: Path

    def chain(self, name: str) -> Chain:
        raise NotImplementedError("Case.chain is not implemented")

    def formora(self, *args: str) -> list[str]:
        raise NotImplementedError("Case.formora is not implemented")


def main(argv: list[str]) -> int:
    raise NotImplementedError("the acceptance harness is not implemented")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
