# Source and dependency rules

Formora is MIT. Its code is written from public behavior, not from the source code of other products.
The `provenance` lane of `scripts/verify.sh` runs both checks below, and CI runs the same script.

## Source notices

`scripts/check-provenance.sh` reads tracked files, and untracked files that Git does not ignore,
with the extensions `.rs`, `.wgsl`, `.c`, `.cc`, `.cpp`, `.h`, `.hh`, `.hpp` and `.py`.
A file fails when it has one of these. No path is excepted.

- GPL, LGPL, AGPL or MPL anywhere on an SPDX identifier line, also as one side of an `OR`.
- The name of a GNU General Public License or of the Mozilla Public License, as in their standard
  header texts, also when the header wraps after `GNU ... General` or `Mozilla Public`.
- A notice of the authors of Blender or of Epic Games.

Exit code 0: no file has a notice. Exit code 1: standard error lists the files.

## Dependency licences

```sh
python3 scripts/check-licenses.py [--offline] [--manifest-path FILE]...
```

Without `--manifest-path` it checks `Cargo.toml` and `consumers/material-headless/Cargo.toml`.
For each one it reads `cargo metadata --locked`, so it needs a current `Cargo.lock`.
`--offline` forbids network access. The registry cache must then hold the locked crates.

Every package needs an SPDX `license` expression that permits its use under these licences:

`0BSD`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`, `BSD-3-Clause`,
`BSL-1.0`, `CC0-1.0`, `ISC`, `MIT`, `Unicode-3.0`, `Unlicense`, `Zlib`

With `OR`, one side must be permitted. With `AND`, both sides must be permitted.
`AND` binds more strongly than `OR`, and parentheses group. A `/` in old manifests means `OR`.
Any other licence or exception name is not permitted. A package with only `license-file`,
without a licence, or with an expression that cannot be read fails.
Formora's own packages follow the same rule and declare `license = "MIT"`.

| Exit code | Meaning |
| --- | --- |
| 0 | Every package is permitted |
| 1 | Standard error lists each refused package as `name version: expression` |
| 2 | The check could not run: a missing lock file, a missing crate offline, or a wrong option |

Example: a dependency `somecrate` 1.0.0 with `license = "GPL-3.0-only"` gives exit code 1 and the line
`somecrate 1.0.0: GPL-3.0-only`. With `license = "GPL-3.0-only OR MIT"` it passes.
