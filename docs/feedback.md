# Feedback tools: measure, validate and diff

These operations let an agent verify geometry, scene integrity, revision changes and rendered images numerically without a viewport.

Conventions match [operations](operations.md): metres, right-handed, Z up, f64 for authoring geometry, and deterministic `libm` trigonometry.

## Exit codes

| Exit code | Meaning |
|---|---|
| 0 | The operation succeeded, and (for checks) found no problems or differences (`result.passed` is `true`). |
| 1 | The operation failed (`ok` is `false`). |
| 2 | A check ran and found problems or differences (`ok` is `true` and `result.passed` is `false`). Applies to `validate.run`, `diff.revisions`, and `diff.images`. |
| 64 | The command line is wrong (`cli.usage`). |

## Measurements (`measure.*`)

All `measure.*` operations are read-only queries on the [evaluated scene](evaluated-scene.md), so collection instances and registered evaluators are included.

### `measure.bounds`

```sh
formora measure bounds --project room.formora [--ids floor,wall_north]
```

Computes the world-space axis-aligned bounding box (AABB) of the selected entities (or all visible elements with geometry when `ids` is omitted).
Returns `min`, `max`, `size` (`max - min`), and `center` (`(min + max) / 2`) in metres, or `null` for each if no selected element has geometry.

### `measure.distance`

```sh
formora measure distance --project room.formora --from wall_north --to wall_south --mode bounds
formora measure distance --project room.formora --points '[[0,0,0],[3,4,0]]'
```

Computes exact f64 Euclidean distance in metres between:
- Two entities (`from` and `to`), using either `mode: "origin"` (default, distance between world-space origins) or `mode: "bounds"` (minimum distance between world-space AABBs; `0` when touching or overlapping).
- Two 3D points (`points: [[x1, y1, z1], [x2, y2, z2]]`, or `from`/`to` as 3D coordinate arrays in JSON).

Returns `distance` (metres), `delta` (`to - from`), `from`, and `to`.
Passing `mode: "bounds"` for an entity without geometry fails with `input.invalid`.

### `measure.angle`

```sh
formora measure angle --project room.formora --points '[[1,0,0],[0,0,0],[0,1,0]]'
formora measure angle --project room.formora --from wall_north --to wall_east --axis x
```

Computes the angle in `[0, π]` radians (and `[0, 180]` degrees) using deterministic `libm::atan2`:
- Between three 3D points `points: [a, b, c]` (angle at vertex `b` between `a - b` and `c - b`).
- Between the world-space local axis (`x`, `y`, or `z`, default `x`) of two entities `from` and `to`.

Zero-length vectors fail with `input.invalid`.

### `measure.mesh`

```sh
formora measure mesh --project room.formora --ids floor
```

Computes world-transformed f64 surface area (m²), enclosed volume (m³), topological counts (`vertices`, `edges`, `faces`, `triangles`), `closed` flag, and Euler characteristic (`V - E + F`) over the selected entities (or all visible mesh elements when `ids` is omitted).

- A mesh is **closed** when it has at least one face and every undirected edge is shared by exactly two opposite half-edges (watertight orientable 2-manifold).
- When any measured mesh is not closed, `volume` is `null`, `closed` is `false`, and a `mesh.not_closed` warning is emitted for each open entity.
- For multiple closed objects, `volume` is the sum of their individual volumes (not a boolean union).

## Validation (`validate.run` / `validate`)

```sh
formora validate --project room.formora [--max-triangles 100000]
```

`validate` is a CLI alias for `validate.run`. It is an unchecked query that inspects both the authored scene and (when valid enough to evaluate) the evaluated scene.

| Code | Severity | Meaning |
|---|---|---|
| `broken_reference` | `error` | A parent, material, mesh asset, collection, door target, annotation target, or active camera refers to a missing ID. |
| `non_manifold_edge` | `error` | More than two face half-edges share an undirected edge. |
| `inconsistent_winding` | `error` | Two adjacent faces traverse a shared edge in the same direction. |
| `inverted_normals` | `error` | A closed orientable mesh has negative world-space signed volume. |
| `degenerate_triangle` | `error` | A triangle has near-zero world-space area (`<= 1e-12` m²) or a polygon fails to produce valid triangles. |
| `uv_overlap` | `warning` | Two triangles in the same UV layer have strictly overlapping 2D interiors. |
| `budget_exceeded` | `error` | Total visible triangles, vertices, or entities exceed the configured budget (`max_triangles`, `max_vertices`, `max_entities`). |

Each problem has `code`, `entity` (optional entity/element ID), `element` (specific edge, face, reference, or budget identifier), and `severity`.
At most **1000** problems are returned in `problems`; `total` records the full count and `truncated` is `true` when `total > 1000`.
When `total > 0`, `result.passed` is `false` and the CLI exits with code **2**. When `total == 0`, `result.passed` is `true` and the CLI exits with code **0**.

## Diff (`diff.*`)

### `diff.revisions`

```sh
formora diff revisions --project room.formora --from 3 --to 7
```

Reconstructs both revisions from the project's saved `history/` journal and compares them using the same structured diff format as `changes` in [operations](operations.md#changes).

- If either revision cannot be reached in the project history, fails with `history.unavailable` (exit code **1**).
- If differences exist, returns `ok: true`, `result.passed: false`, and exits with code **2**.
- If both revisions are identical, returns `ok: true`, `result.passed: true`, and exits with code **0**.

### `diff.images`

```sh
formora diff images --a before.png --b after.png --tolerance 2
```

Compares two PNG files without needing a project. Both images are decoded to 8-bit RGBA (maximum file size 64 MiB per image).

- `tolerance`: `0..=255` (default `0`). A pixel counts as different when any RGBA channel differs by strictly more than `tolerance`.
- Returns `passed`, `width`, `height`, `total_pixels`, `different_pixels`, `max_diff`, and `tolerance`.
- If the two images have different dimensions, fails with `image.size_mismatch` (exit code **1**).
- If a file cannot be read or is not a valid PNG, fails with `image.invalid` (exit code **1**).
- If `different_pixels > 0`, returns `ok: true`, `result.passed: false`, and exits with code **2**.
- If `different_pixels == 0`, returns `ok: true`, `result.passed: true`, and exits with code **0**.

## Error and warning codes

| Code | Kind | Meaning |
|---|---|---|
| `history.unavailable` | error | The requested revision is not in the project history. |
| `image.invalid` | error | The image file cannot be read or is not a valid PNG. |
| `image.size_mismatch` | error | The two images have different dimensions. |
| `mesh.not_closed` | warning | The mesh is not closed, so its volume is not defined. |
