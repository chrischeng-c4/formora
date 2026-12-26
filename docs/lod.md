# Cluster LOD

Formora builds crack-free, view-dependent cluster Level-of-Detail (LOD) DAG assets from static
manifold triangle meshes and performs deterministic CPU cut selection and software rasterization.

Conventions: metres, right-handed axes, **Z up**, `f64` positions and error metrics, `f32`
attribute normals/UVs inside the binary asset, `libm` for transcendental math, and deterministic
ordering independent of thread count.

## Operations

- `lod.build` (`formora lod build`): build a content-addressed `FORLOD\0` cluster DAG asset from a
  mesh asset without modifying the source mesh.
- `lod.info` (`formora lod info`): report per-level cluster count, triangle count, error bounds,
  and DAG monotonicity for an existing LOD asset.
- `lod.cut` (`formora lod cut`): select a crack-free cluster cut for a view and projected pixel
  error threshold, report topological checks (`boundary_edges`, `non_manifold_edges`,
  `euler_characteristic`), and optionally compare against full-resolution level 0 using the CPU
  rasterizer.

### `lod.build`

```sh
formora lod build --project scene.formora --mesh statue --cluster-triangles 128 --threads 8
```

| Field | Default | Meaning |
|---|---|---|
| `mesh` | required | Existing mesh asset ID (base mesh is never modified) |
| `cluster_triangles` | `128` | Maximum triangles per cluster, integer in `32..=256` |
| `threads` | `1` | Deterministic worker count hint (`1..=64`); output SHA-256 is identical for any value |

Result fields:

| Field | Meaning |
|---|---|
| `mesh` | Mesh asset ID |
| `asset` | 64-character lowercase SHA-256 hex digest of the stored `FORLOD\0` asset |
| `source_mesh_asset` | SHA-256 hex digest of the source mesh asset when built |
| `cluster_triangles` | Configured maximum triangles per cluster |
| `threads` | Requested thread count |
| `levels` | Number of DAG levels (`>= 1`) |
| `clusters` | Total clusters across all levels |
| `base_triangles` | Level-0 triangle count |
| `max_cluster_triangles` | Maximum triangle count observed in any cluster (`<= cluster_triangles`) |
| `monotonic_violations` | Count of parent-child edges violating `parent_error >= child_error` (`0`) |
| `level_summaries` | Per-level `{ level, clusters, triangles, min_error, max_error }` |

### `lod.info`

```sh
formora lod info --project scene.formora --mesh statue
```

| Field | Default | Meaning |
|---|---|---|
| `mesh` | required | Mesh asset ID with an existing LOD asset |

Returns the same summary fields as `lod.build` (without `threads`) plus `bounds` (`[min, max]` in
metres). Returns `lod.stale` if the source mesh asset hash changed after `lod.build`.

### `lod.cut`

```sh
formora lod cut --project scene.formora --mesh statue --view camera:main --pixel-error 1.0
```

| Field | Default | Meaning |
|---|---|---|
| `mesh` | required | Mesh asset ID with an existing LOD asset |
| `view` | active camera, or `front` | `front`, `back`, `left`, `right`, `top`, `bottom`, `iso`, or `camera:<id>` |
| `pixel_error` | `1.0` | Maximum allowed projected screen-space error in pixels (`>= 0.0`, finite) |
| `width` | `1024` | Viewport width in pixels (`16..=8192`) |
| `height` | `1024` | Viewport height in pixels (`16..=8192`) |
| `entity` | auto | Optional entity ID whose world transform positions the mesh (defaults to first visible entity referencing `mesh`, or identity) |
| `compare_full_res` | `false` | Rasterize both the selected cut and level 0 in memory via the CPU rasterizer and report silhouette mismatch pixels, silhouette perimeter pixels, and mean normal angle difference in degrees |

Result fields:

| Field | Meaning |
|---|---|
| `mesh` | Mesh asset ID |
| `view` | Resolved view name |
| `pixel_error` | Requested pixel error threshold |
| `width`, `height` | Viewport dimensions in pixels |
| `selected_clusters` | Number of clusters in the cut |
| `cluster_ids` | Sorted ascending list of selected cluster indices |
| `total_triangles` | Sum of triangles in selected clusters |
| `base_triangles` | Total level-0 triangles |
| `triangle_ratio` | `total_triangles / base_triangles` |
| `vertices`, `edges`, `faces` | Welded cut mesh counts |
| `boundary_edges` | Number of undirected edges with exactly 1 incident triangle |
| `non_manifold_edges` | Number of undirected edges with more than 2 incident triangles |
| `euler_characteristic` | `vertices - edges + faces` |
| `levels_used` | Sorted map from DAG level string to selected cluster count |
| `projected_span_px` | Projected bounding-sphere diameter in pixels |
| `comparison` | Present when `compare_full_res` is `true`: `{ silhouette_mismatch_pixels, silhouette_perimeter_pixels, mean_normal_angle_degrees, width, height }` |

## Asset Format (`FORLOD\0`)

Stored as a content-addressed binary file in `assets/<sha256>`, referenced by
`scene.lod_assets[mesh_id]`. `scene.lod_assets` is omitted from `project.json` when empty so
existing project files stay byte-identical.

All multi-byte integers and IEEE-754 floats are little-endian. `-0.0` is normalized to `+0.0`.
The 112-byte header starts with magic `FORLOD\0\0` (8 bytes), format version `1` (`u32`),
`cluster_triangles` (`u32`), `source_mesh_asset` (32-byte raw SHA-256), `bounds_min` (`[f64; 3]`),
`bounds_max` (`[f64; 3]`), `flags` (`u32`), `vertex_count` (`u32`), `group_count` (`u32`),
`cluster_count` (`u32`), `level_count` (`u32`), and `triangle_count` (`u32`).

The header is followed by:
1. Vertices (`position: [f64; 3]`, `normal: [f32; 3]`, `uv: [f32; 2]`).
2. Groups (`level: u32`, `error: f64`, `sphere_center: [f64; 3]`, `sphere_radius: f64`).
3. Clusters (`level: u32`, `self_group: u32`, `parent_group: u32`, `self_error: f64`,
   `self_sphere_center: [f64; 3]`, `self_sphere_radius: f64`, `parent_error: f64`,
   `parent_sphere_center: [f64; 3]`, `parent_sphere_radius: f64`, `tri_offset: u32`,
   `tri_count: u32`).
4. Triangles (`v: [u32; 3]`, `material_slot: u32` with `u32::MAX` representing `None`).

## Algorithm & Invariants

1. **Cluster partitioning**: level-0 triangles are sorted deterministically by 63-bit Z-order
   Morton code over the mesh AABB (tie-breaking by triangle index) and chunked into clusters of at
   most `cluster_triangles` triangles.
2. **Group merging & boundary-locked QEM simplification**: clusters at level `L` are grouped into
   spatially adjacent groups of up to 4 clusters. Any vertex shared across group boundaries or
   UV/normal/material seams is locked. Interior edges are collapsed using Garland-Heckbert quadric
   error metrics subject to link-condition preservation and non-flipping triangle normals. Groups
   are re-grouped differently at level `L + 1` so former boundary vertices become interior.
3. **Monotonicity & enclosing spheres**: each group's error is forced to be
   `>= max(child.self_error)` and its bounding sphere encloses all child spheres.
   `parent_error(child) = group.error` and `self_error(parent) = group.error`, with
   `parent_error = +inf` for root clusters.
4. **Watertight cut predicate**: `lod.cut` selects every cluster satisfying
   `projected_error(self) <= pixel_error < projected_error(parent)`. Because sibling clusters share
   the exact same parent group sphere and error, and enclosing spheres guarantee
   `projected_error(parent) >= projected_error(child)` for every camera position, every cut is a
   complete partition with zero holes, zero overlaps, and zero cracks.
5. **Determinism**: per-group simplification is independent and collected strictly by group index,
   producing bit-identical asset bytes and SHA-256 regardless of `--threads`.

## Limits and Errors

| Condition | Error code | Path |
|---|---|---|
| Mesh ID does not exist | `mesh.not_found` | `/mesh` |
| No LOD asset exists for mesh | `lod.not_found` | `/mesh` |
| Source mesh changed after `lod.build` | `lod.stale` | `/mesh` |
| Empty, degenerate, or non-manifold mesh | `lod.unsupported_mesh` | `/mesh` |
| Mesh exceeds `20,000,000` triangles | `lod.triangle_limit` | `/mesh` |
| `cluster_triangles` outside `32..=256`, `threads == 0` or `> 64`, negative/non-finite `pixel_error`, or invalid view/size | `input.invalid` | field pointer |
| Render viewport outside `16..=8192` | `render.size_limit` | `/width` or `/height` |
