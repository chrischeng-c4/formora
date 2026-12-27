---
name: formora
description: Operate Formora headlessly through its CLI or MCP server to create, edit, inspect, validate, render, profile, merge, and package 3D projects.
---

# Formora Agent Workflow

Formora is a Rust 3D creation suite and runtime designed for agents. Every capability is registered once and exposed through both the CLI (`formora <domain> <verb>` / `formora ops run`) and MCP (`ops_search`, `ops_describe`, `ops_run`, `ops_batch`, `project_query`, `render`).

## Standard Loop

1. **Discover**: Search for relevant operations instead of guessing names.
   - CLI: `formora ops list --search "<keyword>" --limit 20`
   - MCP: `ops_search`
2. **Inspect**: Read the exact JSON Schema, units, defaults, and examples before calling an edit.
   - CLI: `formora ops describe <operation>`
   - MCP: `ops_describe`
3. **Mutate Atomically**: Apply single edits with `formora ops run` or group related changes into one atomic transaction with `formora batch` / MCP `ops_batch`. Use `--dry-run` to preview `changes` and `--expect-revision N` to avoid overwriting concurrent edits.
4. **Verify**: Check the result quantitatively and visually after mutating:
   - Structure: `scene.query` / MCP `project_query`
   - Geometry: `measure.bounds`, `measure.mesh`, `measure.distance`
   - Integrity: `validate.run` (exit `2` on issues), `asset.check`, `rig.validate`
   - Visual: `render.image` or `render.contact_sheet` (use `engine: "cpu"` without a GPU) / MCP `render`
   - Cost & delivery: `budget.check`, `profile.compare`, `package.verify`

## Topic Guides

Read a guide directly from disk or through the binary (`formora guide show --topic <name>` / MCP `ops_run` with `guide.show`):

- [Getting Started](../../docs/guide/getting-started.md) — `getting-started`
- [Modeling](../../docs/guide/modeling.md) — `modeling`
- [Materials and Rendering](../../docs/guide/materials-rendering.md) — `materials-rendering`
- [Animation](../../docs/guide/animation.md) — `animation`
- [Games](../../docs/guide/games.md) — `games`
- [Asset Libraries](../../docs/guide/assets.md) — `assets`
- [Interchange](../../docs/guide/interchange.md) — `interchange`
- [Diff and Merge](../../docs/guide/merging.md) — `merging`
- [Cooking and Packaging](../../docs/guide/packaging.md) — `packaging`
- [Profiling and Budgets](../../docs/guide/performance.md) — `performance`

## Canonical Docs

- [Architecture](../../docs/architecture.md)
- [Operations](../../docs/operations.md)
- [Generated Operation Reference](../../docs/reference/operations.md)
