# Sculpting, Dynamic Topology, Remesh, and Multiresolution

Formora supports deterministic, data-driven sculpting on `formora_core::mesh::topology::Mesh` assets via stroke JSON documents, dynamic topology refinement (`dyntopo`), watertight voxel remeshing, vertex masking, and multi-resolution Catmull-Clark displacement hierarchies.

All coordinates are `f64` in metres, object space, right-handed, Z up. All transcendental and square-root operations use `libm` so results are reproducible across platforms. Vertex, edge, and face iteration follows deterministic mesh creation order; no result depends on hash maps or thread scheduling.

## Operations

| Operation | Effect | CLI |
|---|---|---|
| `sculpt.stroke` | `edit` | `formora sculpt stroke --project P --mesh ID --input strokes.json` |
| `sculpt.remesh` | `edit` | `formora sculpt remesh --project P --mesh ID --voxel-size M` |
| `sculpt.mask` | `edit` | `formora sculpt mask --project P --mesh ID [--select SEL \| --stroke JSON] [--mode set\|clear\|invert] [--value V]` |
| `sculpt.multires_subdivide` | `edit` | `formora sculpt multires-subdivide --project P --mesh ID` |
| `sculpt.multires_set_level` | `edit` | `formora sculpt multires-set-level --project P --mesh ID --level N` |

## `sculpt.stroke`

Applies one or more ordered sculpt strokes to a mesh asset.

Input fields:

- `mesh`: Mesh asset ID (required).
- `strokes`: Array of stroke objects (required). Each stroke has:
  - `brush`: One of `draw`, `clay`, `inflate`, `grab`, `smooth`, `flatten`, `pinch`, `crease`.
  - `points`: Non-empty array of `{ "position": [x, y, z], "pressure": p }`, where `position` is finite object-space coordinates in metres and `pressure` defaults to `1.0` in `[0.0, 1.0]`. At most **10,000** points per stroke (more fails with `sculpt.limit_exceeded`).
  - `radius`: Brush radius in metres, finite and `> 0.0`.
  - `strength`: Brush strength, finite and in `[-100.0, 100.0]` (negative values invert direction for supported brushes).
  - `spacing`: Optional dab spacing as a fraction of `radius`, finite and `> 0.0`. When omitted, each input point is applied directly as one dab.
  - `symmetry`: Optional array of mirror axes (`"x"`, `"y"`, `"z"`). Mirrored dabs evaluate against the pre-dab snapshot so mirror vertex pairs remain symmetric within `< 1e-9` m.
  - `dyntopo`: Optional dynamic topology configuration `{ "detail_size": m }` (finite, `> 0.0`). Fails with `sculpt.multires_conflict` if the mesh has a multiresolution hierarchy.

### Falloff and Masking

The radial falloff weight is fixed for every brush:

```text
w(d, r) = (1 - (d / r)^2)^2   for d < r
w(d, r) = 0                   for d >= r
```

Vertices with `d >= r` or `mask >= 1.0` are skipped without assignment so their coordinates remain bit-identical. Effective displacement weight is multiplied by `(1.0 - mask)` where `mask` is read from the vertex `f64` attribute layer `sculpt_mask` (clamped to `[0.0, 1.0]`, defaulting to `0.0` when absent).

### Brushes

- `draw`: Displaces along the dab's weighted average surface normal by `falloff * (1 - mask) * strength * pressure`.
- `clay`: Pulls vertices toward a plane offset from the weighted average surface position along the average normal by `strength * pressure`, blended by `falloff * (1 - mask)`.
- `inflate`: Displaces each vertex along its own area-weighted unit normal by `falloff * (1 - mask) * strength * pressure`.
- `grab`: Moves vertices captured around the first point of the stroke by `(p_last - p_0) * falloff * (1 - mask) * strength * pressure`.
- `smooth`: Laplacian smoothing toward the mean of each vertex's 1-ring edge neighbors from the pre-dab snapshot, scaled by `falloff * (1 - mask) * strength * pressure` (clamped to `[-1.0, 1.0]`).
- `flatten`: Projects vertices onto the dab's weighted average plane, scaled by `falloff * (1 - mask) * strength * pressure` (clamped to `[0.0, 2.0]`).
- `pinch`: Pulls vertices toward the dab center by `(center - position) * falloff * (1 - mask) * strength * pressure`.
- `crease`: Combines inward pinch toward the dab center (`0.5 * (center - position)`) with carving along `-avg_normal`, scaled by `falloff * (1 - mask) * strength * pressure`.

If no vertex is moved (and no dyntopo edge split/collapse occurred), `sculpt.stroke` succeeds with warning `sculpt.no_effect`.

### Dynamic Topology (`dyntopo`)

When `dyntopo.detail_size` is set, edges inside the brush sphere are refined to target edge lengths in `[0.4 * detail_size, 1.5 * detail_size]` m (for `detail_size = 0.02` m: `[0.008, 0.03]` m):

- Faces inside the brush area are triangulated if needed before refinement.
- Edges with midpoint inside `d < radius` and length `> 1.5 * detail_size` are split at `0.5` and adjacent faces are split into triangles, preserving manifoldness and Euler characteristic.
- Edges with both endpoints strictly inside `d < radius`, unmasked (`mask == 0.0`), and length `< 0.4 * detail_size` are collapsed only when the manifold link condition, valence check, and triangle normal orientation check pass.
- Delaunay-style interior edge flips preserve manifoldness and Euler characteristic while improving triangle quality.
- Mesh element limits (`2,000,000` faces, `8,000,000` vertices/edges/corners) are checked before allocation (`sculpt.limit_exceeded`).

## `sculpt.remesh`

Rebuilds the mesh surface as a watertight, manifold quad mesh via narrow-band signed-distance Dual Surface Nets.

- `mesh`: Mesh asset ID (required). Fails with `sculpt.multires_conflict` if the mesh has a multiresolution hierarchy.
- `voxel_size`: Grid cell edge length in metres, finite and `> 0.0` (required).
- Limits: Total grid cells are checked with checked arithmetic before allocating against a hard cap of `4,000,000` cells (`sculpt.limit_exceeded`). Output face counts are checked against `2,000,000` faces.

Output faces are wound counterclockwise outward. Signed distance in the narrow band uses closest-point angle-weighted pseudo-normals; exterior cells are flood-filled from the padded grid boundary.

## `sculpt.mask`

Writes the vertex `f64` attribute layer `sculpt_mask` (values in `[0.0, 1.0]`). The layer is persisted in native `FORMESH\0` assets and omitted when projecting to legacy `MeshAsset` documents (for example during `scene.inspect`).

- `mesh`: Mesh asset ID (required).
- `mode`: `set` (default), `clear`, or `invert`.
- `value`: Optional mask value in `[0.0, 1.0]` (default `1.0` for `set`).
- `select`: Optional `SelectorInput` (saved selection name or inline `{ "domain", "where" }`, resolved via `formora_mesh::selection::resolve_selector`). Edge and face selections map to their incident vertices.
- `stroke`: Optional `{ "points", "radius", "strength", "symmetry" }` mask brush stroke.
- `select` and `stroke` are mutually exclusive (`sculpt.invalid_value`). When both are omitted, the operation applies to all vertices.

## Multiresolution (`sculpt.multires_subdivide`, `sculpt.multires_set_level`)

Multiresolution stores a Catmull-Clark subdivision hierarchy (levels `0..=6`, maximum **6** subdivisions) on `Scene::multires`:

- The level-0 base mesh is stored as a content-addressed `FORMESH\0` asset (`assets/<sha256>`).
- Each subdivision level `1..=6` stores sparse tangent-space displacements `[dt, db, dn]` as a content-addressed `FORMULT\0` binary asset (`assets/<sha256>`).
  - Header (20 bytes): magic `b"FORMULT\0"`, version `u32 = 1`, `vertex_count: u32`, `entry_count: u32`.
  - Entries (28 bytes each, strictly ascending vertex index, non-zero, `-0.0` normalized to `+0.0`): `vertex: u32`, `dt: f64`, `db: f64`, `dn: f64`.
- At each subdivided level, every vertex computes a deterministic orthonormal tangent frame `(T, B, N)` from its smooth Catmull-Clark position, area-weighted normal, and incident edge direction.
- Editing at level `k` updates level `k`'s tangent-space displacements relative to the smooth subdivision of level `k - 1` (or updates the level-0 base mesh when `k == 0`).
- Switching levels with `sculpt.multires_set_level` flushes any position edits made to the current active level (if topology still matches), then reconstructs the target level by Catmull-Clark subdividing from level 0 and re-applying each level's tangent-space displacements in its orthonormal frame. Because `(T, B, N)` is orthonormal, detail displacement magnitudes remain invariant under base-mesh deformation (within floating-point precision, `< 1%`).
- Calling `sculpt.multires_subdivide` when `max_level == 6` fails with `sculpt.limit_exceeded`.
- Calling `sculpt.multires_set_level` with `level > max_level` fails with `sculpt.invalid_value`.
- Renaming a mesh moves its `multires` entry; deleting or replacing a mesh removes it. Full undo/redo and save/reopen preserve the hierarchy.

## Limits

| Limit | Value | Error |
|---|---|---|
| Points per stroke | `10,000` | `sculpt.limit_exceeded` |
| Dabs per stroke (after spacing) | `100,000` | `sculpt.limit_exceeded` |
| Multires subdivision levels | `6` (levels `0..=6`) | `sculpt.limit_exceeded` |
| Voxel remesh grid cells | `4,000,000` | `sculpt.limit_exceeded` |
| Output faces | `2,000,000` | `sculpt.limit_exceeded` |
| Output vertices / edges / corners | `8,000,000` | `sculpt.limit_exceeded` |
| Brush strength | `[-100.0, 100.0]` | `sculpt.invalid_value` |
| Mask value / point pressure | `[0.0, 1.0]` | `sculpt.invalid_value` |

## Errors and Warnings

| Code | Kind | Meaning |
|---|---|---|
| `sculpt.invalid_value` | Error (exit 1) | A brush, stroke, radius, strength, spacing, mask, detail size, voxel size, or multires level is invalid or out of range. |
| `sculpt.limit_exceeded` | Error (exit 1) | A stroke point count, dab count, multires level, voxel grid, or mesh element limit was exceeded. |
| `sculpt.multires_conflict` | Error (exit 1) | Dynamic topology, voxel remesh, or mismatched topology conflicts with a mesh's multiresolution hierarchy. |
| `sculpt.no_effect` | Warning | The stroke succeeded without moving any vertices or changing any edges. |
