# UV Mapping

Formora provides deterministic seam marking, unwrapping, projection, island transforms, packing, and quality checking on `formora_core::mesh::topology::Mesh`.

All 3D positions are `f64` in metres, right-handed, Z up. UV coordinates are dimensionless `f64` pairs `[u, v]` in `[0, 1] x [0, 1]`. Angles are in degrees (`_degrees`) in `[0, 180]`. All trigonometric, inverse trigonometric, and square-root functions use `libm` so results are reproducible across platforms. Ordering never depends on hash maps or threads.

UDIM tiles, pinning, and interactive live unwrapping are out of scope.

## Storage

- **Seams**: `seam` layer on `Domain::Edge` with type `AttributeType::Bool`.
- **UV coordinates**: `Domain::Corner` layer with type `AttributeType::Vec2`. The default layer name is `uv` (matching `mesh.primitive_*`). Custom names such as `uv:lightmap` are also supported.

## Operations

All six operations are defined once in `formora-mesh` and exposed through `ops run`, MCP, and generated `formora uv <action>` CLI commands.

| Operation | CLI | Effect | Purpose |
|---|---|---|---|
| `uv.mark_seam` | `formora uv mark-seam` | edit | Set or clear `seam` on selected edges |
| `uv.unwrap` | `formora uv unwrap` | edit | Unwrap seam-cut islands using `lscm` or `slim` and pack into `[0, 1]^2` |
| `uv.project` | `formora uv project` | edit | Project faces using `planar`, `box`, `cylinder`, `sphere`, or `smart` |
| `uv.transform` | `formora uv transform` | edit | Offset, rotate, and scale a UV island or face selection |
| `uv.pack` | `formora uv pack` | edit | Pack UV islands into `[0, 1]^2` with guaranteed minimum margin |
| `uv.check` | `formora uv check` | query | Report islands, overlaps, bounds, distortion, density, and degenerate faces |

### `uv.mark_seam`

Sets (`clear: false`, default) or clears (`clear: true`) the edge `bool` layer `seam`.

- `mesh`: Mesh asset ID (required).
- `select`: Edge selection (required):
  - `"hard_edges"`: manifold edges with exactly 2 distinct incident faces whose dihedral angle is `>= angle_degrees - 1e-12`.
  - `"all"`: all live edges.
  - Saved selection name on `scene.mesh_selections[mesh]` (must be `edge` domain).
  - Inline `SelectorInput` object `{ "domain": "edge", "where": { ... } }`.
  - Array of edge ID strings (`["e0", "e1"]`) or edge creation indices (`[0, 1]`).
- `angle_degrees`: Dihedral threshold for `"hard_edges"`, finite in `[0, 180]`, default `66.0`.
- `clear`: Boolean, default `false`.

Returns `{ mesh, asset, selected, changed, total_seams }`.

### `uv.unwrap`

Unwraps each connected component separated by `seam` edges and open mesh boundaries into a corner `Vec2` layer.

- `mesh`: Mesh asset ID (required).
- `method`: `"lscm"` (default) or `"slim"`.
- `layer`: Target corner `Vec2` layer name, default `"uv"`.
- `margin`: Minimum UV margin between packed islands, finite in `[0, 1)`, default `0.005`.
- `pack`: Pack unwrapped islands into `[0, 1]^2` while preserving relative 3D-to-UV scale, default `true`.
- `rotate`: Allow 90-degree island rotation during packing, default `false`.

Methods:

- **`lscm`** (Least Squares Conformal Maps, Levy et al. 2002): builds a per-triangle orthonormal 3D frame and solves the area-weighted Cauchy-Riemann least-squares equations with two maximally separated boundary UV vertices pinned. Direct Cholesky factorization is used for small systems (`<= 200` free variables) and Jacobi-preconditioned Conjugate Gradient for larger systems. Negative signed UV area is mirrored along `u` to keep positive orientation.
- **`slim`** (Scalable Locally Injective Maps, Rabinovich et al. 2017): initializes from `lscm`, normalizes area to match 3D area, then runs reweighted local-global iterations minimizing symmetric Dirichlet energy $\sigma_1^2 + \sigma_2^2 + \sigma_1^{-2} + \sigma_2^{-2}$ with flip-preventing backtracking line search.

Error checks:

- Any edge with more than 2 incident face sides, or 2 face sides with the same winding direction, fails with `uv.non_manifold`.
- Any seam-cut island with no boundary edge (a closed surface with no cut) fails with `uv.needs_seam`.

Each island is scaled so its UV area matches its 3D area before global packing, keeping texel density uniform across islands. Returns `{ mesh, layer, asset, method, islands, margin, scale, coverage }`.

### `uv.project`

Projects all faces (or a selected subset via `select`) onto a corner `Vec2` layer.

- `mesh`: Mesh asset ID (required).
- `method`: `"planar"`, `"box"`, `"cylinder"`, `"sphere"`, or `"smart"` (required).
- `layer`: Target corner `Vec2` layer name, default `"uv"`.
- `axis`: Projection axis `"x"`, `"y"`, or `"z"` (default `"z"`), used by `planar`, `cylinder`, and `sphere`.
- `angle_degrees`: Angular threshold in degrees, finite in `[0, 180]`, default `66.0`, used by `smart`.
- `margin`: Minimum UV margin between islands for `smart` packing, finite in `[0, 1)`, default `0.005`.
- `select`: Optional face `SelectorInput`.

Projection rules:

- **`planar`**: projects orthogonally along `axis` (for `z`, `(x, y)`), shifts to the origin, and scales uniformly by `1 / max(width, height)` into `[0, 1]^2`. A `1 x 1` unit square plane maps to `[0, 1]^2` with UV area `1.0` (within `1e-12`).
- **`box`**: assigns each face to its dominant unit normal axis (`+Z`, `-Z`, `+X`, `-X`, `+Y`, `-Y`, tie-broken `z`, `y`, `x`) and projects orthogonally with positive winding.
- **`cylinder`**: cylindrical coordinates `(atan2(v, u) / (2*pi) + 0.5, (h - h_min) / (h_max - h_min))` around `axis`, unwrapping per-face seam jumps where `max_u - min_u > 0.5`.
- **`sphere`**: equirectangular coordinates around `axis` with per-face seam jump unwrapping where `max_u - min_u > 0.5`.
- **`smart`**: clusters faces using the normal angle threshold `angle_degrees` (default `66.0` degrees), splits each cluster into edge-connected components, projects each island orthogonally onto its right-handed tangent plane (guaranteeing no folded triangles when `angle_degrees < 90`), and packs all islands into `[0, 1]^2` with `margin`.

Returns `{ mesh, layer, asset, method, islands, corners_modified }`.

### `uv.transform`

Applies translation, rotation, and scale in UV space to an island, a face selection, or all faces.

- `mesh`: Mesh asset ID (required).
- `layer`: Corner `Vec2` layer name, default `"uv"`.
- `island`: Deterministic 0-based UV island index (sorted by minimum face creation index). Cannot be combined with `select`.
- `select`: Optional face `SelectorInput`. Cannot be combined with `island`.
- `offset`: `[du, dv]` translation in UV units, default `[0.0, 0.0]`.
- `rotate_degrees`: Counterclockwise rotation in degrees around `pivot`, default `0.0`.
- `scale`: `[su, sv]` scale around `pivot`, default `[1.0, 1.0]`.
- `pivot`: Optional `[u, v]` center. Defaults to the UV bounding-box center of the targeted corners.

Order of transform: subtract `pivot`, scale, rotate CCW, add `pivot + offset`. Returns `{ mesh, layer, asset, islands, corners_modified }`.

### `uv.pack`

Packs UV islands into `[0, 1]^2` deterministically using shelf packing with binary search over the uniform scale factor so the exact post-scale spacing between every pair of islands is at least `margin` UV units.

- `mesh`: Mesh asset ID (required).
- `layer`: Corner `Vec2` layer name, default `"uv"`.
- `margin`: Minimum Euclidean gap between any two islands in UV units, finite in `[0, 1)`, default `0.005`.
- `rotate`: If `true`, allow 90-degree island rotation to improve packing efficiency, default `false`.

Islands are defined by edge-connected faces whose shared-edge endpoint UVs agree within `1e-9` UV units, sorted by minimum face creation index. Because the margin is enforced in post-scale UV space during binary search rather than pre-scaled, the minimum Euclidean distance between any two islands after packing is at least `margin` (within `1e-9`). If `margin` is infeasible for the number of islands, the operation fails with `input.invalid`.

Returns `{ mesh, layer, asset, islands, margin, scale, coverage, min_distance }`.

### `uv.check`

Inspects a UV layer without modifying the project.

- `mesh`: Mesh asset ID (required).
- `layer`: Corner `Vec2` layer name, default `"uv"`.

Returns:

- `passed`: `true` iff `overlap_pairs == 0` and `out_of_bounds == 0`. When `passed` is `false`, stdout still has `"ok": true` and the CLI exits with **exit code 2**.
- `islands`: Number of UV islands.
- `triangles`: Total triangulated faces.
- `coverage`: Sum of unsigned UV triangle areas.
- `overlap_pairs`: Count of triangle pairs with strictly overlapping interior area (`> 1e-12`). Shared edges and shared vertices have zero intersection area and are not counted.
- `overlap_area`: Sum of pairwise intersection areas computed by Sutherland-Hodgman polygon clipping.
- `out_of_bounds`: Count of corners outside `[-1e-9, 1 + 1e-9]^2`.
- `flipped_faces`: Face IDs containing triangles with signed UV Jacobian determinant `< -1e-15`.
- `degenerate_faces`: Face IDs with 3D or UV triangle area `<= 1e-15` (reported without failing the operation).
- `area_distortion`, `max_area_distortion`: Area-weighted mean and max area distortion across non-degenerate triangles.
- `angle_distortion_degrees`, `max_angle_distortion_degrees`: Area-weighted mean and max quasi-conformal angular distortion in degrees.
- `density_mean`, `density_min`, `density_max`, `density_ratio`: Texel density statistics in UV units per metre.
- `island_stats`: Per-island summary (`index`, `faces`, `uv_area`, `area_3d`, `density`, `bounds`).

## Distortion Definitions

For each non-degenerate triangle $t$ with 3D area $A_t > 0$ and unsigned UV area $a_t > 0$:

1. Build a right-handed orthonormal 2D frame on the triangle in 3D: $(0, 0)$, $(x_1, 0)$, $(x_2, y_2)$ with $x_1 > 0, y_2 > 0$.
2. Compute the $2 \times 2$ Jacobian $J_t$ mapping local 3D coordinates to UV coordinates, with singular values $\sigma_1 \ge \sigma_2 \ge 0$:
   $$E = \frac{a+d}{2},\quad F = \frac{a-d}{2},\quad G = \frac{b+c}{2},\quad H = \frac{b-c}{2}$$
   $$Q = \sqrt{E^2 + H^2},\quad R = \sqrt{F^2 + G^2},\quad \sigma_1 = Q + R,\quad \sigma_2 = |Q - R|$$
3. Normalize by the mesh-wide texel density $s = \sqrt{(\sum a_t) / (\sum A_t)}$ so $\tilde{\sigma}_i = \sigma_i / s$.
4. **Area distortion** (scale-invariant, `0` when area-preserving):
   $$d_{\text{area}}(t) = |\tilde{\sigma}_1 \tilde{\sigma}_2 - 1| = \left|\frac{a_t / A_t}{a / A} - 1\right|$$
5. **Angle distortion** (scale-invariant, in degrees in $[0^\circ, 90^\circ]$, `0` when conformal):
   $$d_{\text{angle}}(t) = \frac{180}{\pi} \arcsin\left(\frac{\sigma_1 - \sigma_2}{\sigma_1 + \sigma_2}\right)$$

## Limits

- Inherits mesh limits from [Mesh](mesh.md#limits).
- `angle_degrees`: finite, `[0.0, 180.0]`.
- `margin`: finite, `[0.0, 1.0)`.
- `uv.transform` coordinate / offset / scale / pivot magnitude: finite, `<= 1e9`.
- UV weld tolerance: `1e-9`.
- Overlap area threshold: `1e-12`.
- Bounds tolerance: `1e-9`.
- Degenerate triangle area threshold: `1e-15`.

## Error Codes

| Code | Meaning |
|---|---|
| `uv.island_not_found` | Requested UV island index does not exist on the mesh. |
| `uv.layer_not_found` | Mesh has no corner `Vec2` layer with the requested name. |
| `uv.needs_seam` | Closed surface component has no seam or boundary edge to cut it open. |
| `uv.non_manifold` | An edge has more than two incident face sides or inconsistent winding. |
| `input.invalid` | Non-finite or out-of-range parameter, infeasible margin, or conflicting options. |
| `mesh.not_found` | Mesh asset does not exist in the project. |
| `mesh.selection_not_found` | Named selection does not exist on the mesh. |
| `mesh.invalid_selector` | Selector syntax or domain is invalid. |
| `mesh.attribute_mismatch` | Target layer already exists with a different domain or type. |
