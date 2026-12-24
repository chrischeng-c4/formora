#!/usr/bin/env bash
# Formora is MIT and its code is written from public behavior, not from the source
# code of other products. Reject source files that carry another product's notice.
set -euo pipefail
cd "$(dirname "$0")/.."

# A copyleft name anywhere in an expression counts. Long headers without an identifier
# wrap, so their patterns stop early.
spdx='SPDX-License-Identifier:(.*[^A-Za-z])?(AGPL|LGPL|GPL|MPL)'
header='GNU ((Lesser|Library|Affero) )?General|terms of the GNU|Mozilla Public'
pattern="$spdx|$header|Blender (Authors|Foundation)|NaN Holding|Epic Games, Inc"

found="$(git grep --untracked -lE "$pattern" -- '*.rs' '*.wgsl' '*.c' '*.cc' '*.cpp' '*.h' '*.hh' '*.hpp' '*.py' || true)"
if [ -n "$found" ]; then
  echo "These files carry a notice of another product. Write them again from public behavior:" >&2
  echo "$found" >&2
  exit 1
fi
echo "provenance: no foreign notices"
