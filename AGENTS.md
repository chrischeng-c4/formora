# Working on Formora

Formora is a Rust 3D creation suite: modeling and authoring like Blender, and a runtime like Unreal Engine.
External agents operate it through a CLI and MCP. People look at the results. There is no GUI editor.

Read [docs/architecture.md](docs/architecture.md) before you change code.
The roadmap is on GitHub: one milestone and one epic (issues #1 to #11) for each version, with sub-issues labelled `roadmap`.

## Rules

1. **Write your own code.** Do not open, copy, translate or imitate the source code of Blender, Unreal Engine or another product.
   Use public manuals, papers, format specifications, permissively licensed crates, and the output of a program that you run as a black box.
   `scripts/check-provenance.sh` rejects files with foreign notices. The project stays MIT.
2. **The CLI comes first.** A capability without an operation is not done. A window is only for looking at results.
3. **Define an operation once.** The CLI, MCP and the reference are generated from its registration. Do not add a hand-written copy to a frontend.
4. **Fail clearly.** Input is untrusted. An error has a stable code, names the field or element, and says what to do. Never panic, and never allocate from an unchecked size.
5. **Same input, same output.** Random behavior takes an explicit seed. Ordering never depends on a hash map or on threads.
6. **Test headless.** Never open a window in a test. A GPU test renders offscreen and skips with a message when there is no adapter.
7. **No bulk data in git.** Keep a small fixture or a generator. Put large evidence in a CI artifact.

## Order of the work

1. Take an issue whose dependencies are closed. The labels `order:1` to `order:5` come first, in this order. Comment that you start it.
2. Write or update the page in `docs/`. State units, axes, limits and errors.
3. If a person will see a window change, update the Claude Design canvas first and wait for the user. CLI output does not need this step.
4. Write the tests from the acceptance criteria. Run them and see them fail because the behavior is missing. Commit them.
5. Write the code. Do not weaken or remove a test to make it pass.
6. Run `scripts/verify.sh`. Every lane must pass.
7. Somebody who did not write the code reviews the diff, runs the commands with good and bad input, and looks at rendered images.
8. Merge to `main` after local verification and review, push, and check the CI run of `main`. If it is red, repair it before other work.
   CI checks a work branch on Linux and Windows only, and `main` on macOS too, because GitHub has few macOS runners.
   So run `scripts/verify.sh` on a Mac before the merge. Without a Mac, or for Intel Macs: `gh workflow run contracts.yml --ref BRANCH`.
9. Update `docs/parity/capabilities.json`, comment the evidence, and close the issue. Only the user closes milestones and sets release tags.

Commit in small steps and push the work branch after each commit, so that another agent can continue.
A progress comment says what is done and how it was checked, what is next, and what is blocked.
Mark an issue `blocked:user` when only the user can decide, and write the question in a comment.

## Commands

```sh
scripts/verify.sh              # every check, one after the other, on Rust 1.85 (VERIFY_LANES=N: N at once)
scripts/verify.sh test clippy  # some lanes
scripts/accept.sh 0.1          # the end-to-end case of a version, through the binary only
```

Build output goes to `/tmp/cargo-target`. Work in your own worktree and branch, never in the `main` checkout.

## Which model for which work

An issue has one of the labels `tier:haiku`, `tier:sonnet` and `tier:opus`. It says how difficult the work is.
Move up one tier after two failed attempts. A review uses at least the Sonnet tier.
