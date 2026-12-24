#!/usr/bin/env python3
"""Check that every locked dependency has a permissive licence. See docs/provenance.md."""
import sys


def allowed(expression: str) -> bool:
    """Whether the SPDX expression permits use under the permitted licences."""
    raise NotImplementedError


def main(argv: list[str]) -> int:
    print('check-licenses: not implemented', file=sys.stderr)
    return 70


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
