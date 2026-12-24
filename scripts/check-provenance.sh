#!/usr/bin/env bash
# Formora is MIT and its code is written from public behavior, not from the source
# code of other products. Reject source files that carry another product's notice.
set -euo pipefail
cd "$(dirname "$0")/.."

pattern='SPDX-License-Identifier: *(A?GPL|LGPL|MPL)|Blender (Authors|Foundation)|NaN Holding|Epic Games, Inc'

found="$(git grep --untracked -lE "$pattern" -- '*.rs' '*.wgsl' '*.c' '*.cc' '*.cpp' '*.h' '*.hh' '*.hpp' '*.py' || true)"
if [ -n "$found" ]; then
  echo "These files carry a notice of another product. Write them again from public behavior:" >&2
  echo "$found" >&2
  exit 1
fi
echo "provenance: no foreign notices"
