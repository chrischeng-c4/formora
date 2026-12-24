# Acceptance cases

`scripts/accept.sh VERSION` runs the end-to-end case of one version. A case operates Formora only through the
binary, as an agent does. It does not run `cargo test` or call Rust code, and it does not replace `scripts/verify.sh`.

```sh
scripts/accept.sh 0.0
FORMORA_BIN=/path/to/formora scripts/accept.sh 0.0   # use a binary that is already built
```

The script runs on Bash 3.2 (macOS) and Git Bash (Windows). The harness is `scripts/acceptlib.py`, which needs
Python 3.12 or later and only its standard library.

## Environment

| Variable | Meaning | Default |
|---|---|---|
| `FORMORA_BIN` | Binary under test. A relative path starts at the caller's directory. | built by the harness |
| `ACCEPT_PYTHON` | Python that runs the harness | the first of `python3.12`, `python3`, `python` that is 3.12 or later |
| `ACCEPT_GPU` | `0` or `1`: state whether there is a GPU, without looking for one | the harness looks |
| `ACCEPT_CASES_DIR` | Folder that holds the `VERSION/case.py` files | `acceptance/` |
| `CARGO`, `CARGO_TARGET_DIR`, `RUSTUP_TOOLCHAIN` | Used by the build | `cargo`, `/tmp/cargo-target/formora-<checkout>/accept`, `1.85.0` |

Without `FORMORA_BIN` the harness runs `cargo build --release --all-features --locked` once, before the first
step. The build log goes to standard error, and the build has no time limit. A signal that stops the harness
ends the build too.

## Results

Standard output has one line for each step, printed when the step ends:

```text
passed  provenance-clean/check 0.08s
failed  parity/table 0.02s exit code 64, expected 0 (needs `parity check` from #121)
skipped render/image 0.00s needs a GPU
blocked publish/sign 0.00s blocked by #200
```

The form is `STATUS CHAIN/STEP SECONDS [REASON]`. Seconds have two decimals. After a failed step, indented lines
show `command:`, `exit code:`, `stdout:` and `stderr:`. Each output is limited to its last 4096 bytes. Bytes that
are not UTF-8 are replaced.

A `check` gets the whole output, up to 16 MiB (16,777,216 bytes) of `stdout` and the same of `stderr`. When a step
has a `check`, ends with the expected exit code and writes more than that to one of them, it fails without calling
the check. A step without a `check` has no output limit, and the harness reads only the end of its output.

The last line of standard output is the summary, one JSON object:

```json
{"version":"0.0","passed":false,"counts":{"passed":1,"failed":1,"skipped":1,"blocked":1},"steps":[{"id":"provenance-clean/check","status":"passed","seconds":0.08},{"id":"parity/table","status":"failed","seconds":0.02,"reason":"exit code 64, expected 0"},{"id":"render/image","status":"skipped","seconds":0.0,"reason":"needs a GPU"},{"id":"publish/sign","status":"blocked","seconds":0.0,"reason":"blocked by #200","issue":200}]}
```

`steps` is in the order of declaration, so two runs list the same steps in the same order.

| Status | Meaning |
|---|---|
| `passed` | The command ended with the expected exit code and the check accepted its output |
| `failed` | Wrong exit code, rejected output, too much output for the check, timeout, or a program that cannot start |
| `skipped` | The step needs a GPU and there is none, or an earlier step of its chain did not pass |
| `blocked` | A decision of the user is missing (`blocked:user`). The step names the issue and does not run. |

When a step of a chain does not pass, the later steps of that chain do not run. After a `blocked` step they are
`blocked` with the same issue. After a `failed` or `skipped` step they are `skipped`, and the reason names that step.
A step that declares `blocked` itself is `blocked` wherever it is.

| Exit code | Meaning |
|---|---|
| 0 | No step is `failed` or `blocked`. Skipped steps are counted in the summary. |
| 1 | A step is `failed` or `blocked`, the build failed, or the case is not valid |
| 64 | Wrong command line, unknown version, a wrong environment value, or no Python 3.12 or later |
| 128 + N | Signal N (interrupt, terminate, hangup) stopped the harness. It ends the build or the running steps first and prints no summary. |

A blocked step never counts as passed, so a version with a blocked step does not exit 0.

A version is known when `VERSION/case.py` exists. For an unknown version the message on standard error lists the
known versions in numeric order (`0.2` before `0.10`), as does the message for a wrong command line. Nothing is
built.

A case that is not valid (it raises, declares no step, or breaks a limit below) runs no step. The summary then has
`"passed":false`, an `error` text and no steps.

## GPU

When a case has a step with `needs_gpu=True`, the harness looks for a GPU once: it creates the demo room and renders
an 8 by 8 pixel image with the binary. It skips the GPU steps only when that output contains
`No suitable graphics adapter found`. Any other failure leaves the steps to run, so that a broken renderer fails
and is not hidden as a skip.

## Writing a case

`acceptance/VERSION/case.py` defines `define(case)`. It declares chains and steps; the harness runs them afterwards.
A chain is the ordered steps of one project. Chains run at the same time, so they must not depend on each other.

| Member | Meaning |
|---|---|
| `case.version`, `case.root` | The version, and the repository root. A case reads from the root and never writes to it. |
| `case.work` | A new temporary folder for this run, removed at the end |
| `case.formora(*args)` | The command `[binary, *args]` |
| `case.chain(name)` | A new chain. `chain.dir` is its own folder below `case.work`, which exists at once. |
| `chain.step(name, command, ...)` | One step. It runs in `chain.dir`. |

| `step` argument | Default | Meaning |
|---|---|---|
| `command` | – | List of strings, not a shell line. The program is looked up in `PATH`. |
| `exit` | `0` | Expected exit code |
| `check` | none | Called with an `Output` (`exit_code`, `stdout`, `stderr`, `json()`) when the exit code matches and each output is at most 16 MiB. An exception fails the step, and its text is the reason. |
| `timeout` | `60.0` | Seconds, more than zero and finite |
| `needs_gpu` | `False` | Skip without a GPU |
| `blocked` | none | Number of the issue that waits for the user, a positive integer |
| `hint` | none | Added to the reason when the step fails |
| `input` | empty | Text for standard input |
| `env` | none | Variables added to the environment |

Names of chains and steps match `[a-z0-9][a-z0-9_-]*`. A chain name is unique in its case, and a step name in its
chain. At the timeout the harness ends the step's process and every process that it started. A process that a
finished step leaves running is ended too (on Windows only at a timeout). On macOS and Linux, a process that left the
step's process group and whose parent already ended is not found.

## Example

```python
def define(case):
    room = case.chain("room")
    scene = str(room.dir / "scene.json")
    room.step("init", case.formora("scene", "init", "--scene", scene, "--demo-room"))

    def has_revision(output):
        assert "revision" in output.json(), "the scene has no revision"

    room.step("inspect", case.formora("scene", "inspect", "--scene", scene), check=has_revision, timeout=10)
    room.step("render", case.formora("render", "--scene", scene, "--output", "room.png"), needs_gpu=True)
```

## Case 0.0

| Chain | Checks |
|---|---|
| `harness` | A nested run with a failing step exits 1 and names it; an unknown version exits 64 |
| `provenance-clean`, `provenance-planted` | `scripts/check-provenance.sh` passes a clean temporary git repository, and rejects one with a GPL header and names the file |
| `parity` | `formora parity check` exits 0 on the table of this repository |
| `parity-unfilled` | A copy of the table with one row set to `done` without an operation exits 2 and names the row |

The `parity` chains need the `parity check` command and table of #121. Without them these steps fail.
