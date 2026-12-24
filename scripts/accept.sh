#!/usr/bin/env bash
# Run the end-to-end case of a version through the formora binary.
# Usage: scripts/accept.sh VERSION    (see docs/acceptance.md)
set -eu
here="$(cd "$(dirname "$0")" && pwd)"

# A name can exist and be too old, or be the Windows Store placeholder, so run it.
candidates=(python3.12 python3 python)
[ -n "${ACCEPT_PYTHON:-}" ] && candidates=("$ACCEPT_PYTHON")
for python in "${candidates[@]}"; do
  if "$python" -c 'import sys; sys.exit(sys.version_info < (3, 12))' >/dev/null 2>&1; then
    # exec: a signal for this script has to reach the harness, which ends the steps.
    exec "$python" "$here/acceptlib.py" "$@"
  fi
done
echo "accept: needs Python 3.12 or later, tried: ${candidates[*]} (set ACCEPT_PYTHON)" >&2
exit 64
