#!/usr/bin/env python3
"""Check that every locked dependency has a permissive licence. See docs/provenance.md."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
MANIFESTS = [ROOT / 'Cargo.toml', ROOT / 'consumers/material-headless/Cargo.toml']
PERMITTED = {
    '0BSD', 'Apache-2.0', 'Apache-2.0 WITH LLVM-exception', 'BSD-2-Clause', 'BSD-3-Clause',
    'BSL-1.0', 'CC0-1.0', 'ISC', 'MIT', 'Unicode-3.0', 'Unlicense', 'Zlib',
}
OPERATORS = {'(', ')', '/', 'AND', 'OR', 'WITH'}
# Real expressions are far shorter. The limit also bounds the recursion below.
MAX_TOKENS = 100


def allowed(expression: str) -> bool:
    """Whether the SPDX expression permits use under the permitted licences."""
    tokens = re.findall(r'[()/]|[^\s()/]+', expression)
    if len(tokens) > MAX_TOKENS:
        return False
    tokens.reverse()

    def take(*wanted):
        if tokens and tokens[-1] in wanted:
            return tokens.pop()
        return None

    def name():
        if not tokens or tokens[-1] in OPERATORS:
            raise ValueError
        return tokens.pop()

    def choice():
        permitted = requirement()
        # Old manifests write OR as a slash.
        while take('OR', '/'):
            # Read the right side first: it has to be valid whatever the left side is.
            permitted = requirement() or permitted
        return permitted

    def requirement():
        permitted = term()
        while take('AND'):
            permitted = term() and permitted
        return permitted

    def term():
        if take('('):
            permitted = choice()
            if not take(')'):
                raise ValueError
            return permitted
        licence = name()
        if take('WITH'):
            licence = f'{licence} WITH {name()}'
        return licence in PERMITTED

    try:
        permitted = choice()
    except ValueError:
        return False
    return permitted and not tokens


def refused(manifest: Path, offline: bool) -> set[str]:
    """The packages of the locked graph that are not permitted, one line each."""
    command = ['cargo', 'metadata', '--format-version', '1', '--locked', '--all-features',
               '--manifest-path', str(manifest)]
    if offline:
        command.append('--offline')
    result = subprocess.run(command, capture_output=True, encoding='utf-8')
    if result.returncode != 0:
        raise OSError(result.stderr.strip())
    lines = set()
    for package in json.loads(result.stdout)['packages']:
        expression = package['license']
        if expression is None or not allowed(expression):
            shown = expression if expression is not None else 'no license expression'
            lines.add(f"{package['name']} {package['version']}: {shown}")
    return lines


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--offline', action='store_true', help='do not use the network')
    parser.add_argument('--manifest-path', action='append', type=Path, metavar='FILE')
    options = parser.parse_args(argv)
    found = set()
    for manifest in options.manifest_path or MANIFESTS:
        try:
            found |= refused(manifest, options.offline)
        except OSError as error:
            print(f'licences: cannot check {manifest}:\n{error}', file=sys.stderr)
            return 2
    if found:
        print('These packages do not have a permitted licence:', file=sys.stderr)
        print('\n'.join(sorted(found)), file=sys.stderr)
        return 1
    print('licences: every locked package is permitted')
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
