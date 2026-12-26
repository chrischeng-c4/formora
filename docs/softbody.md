# Soft Body Simulation

`formora-physics` simulates volumetric deformable soft bodies using a clean-room Extended Position-Based Dynamics (XPBD) solver implemented directly from published papers (Müller et al., 2007; Macklin et al., 2016; Müller et al., 2020).
External agents configure closed manifold mesh entities as soft bodies with `softbody.set`, bake fixed-topology `vertex_positions` simulation cache channels with `sim.bake`, and measure deformation quality with `cloth.inspect`.
This page is the design of [#173](https://github.com/chrischeng-c4/formora/issues/173).

## Units and axes

Metres, kilograms, seconds, newtons. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Mass is in kilograms (`kg`). Volume is in cubic metres (`m³`). Kinetic energy is in joules (`J`).
Thickness is in metres (`m`, default `0.0`).
All simulation math uses `f64` with `libm` transcendental functions (`sqrt`, `ceil`, `atan2`, `pow`, `sin`, `cos`) for cross-platform determinism.

## Scene data

Authored soft-body components are stored in `Scene::softbodies: BTreeMap<String, SoftBodyConfig>`, keyed by entity ID.
Empty maps are omitted when saving, so existing `project.json` files without soft bodies stay byte-identical.

- Deleting an entity removes its soft-body entry.
- Renaming an entity moves its soft-body entry atomically.
- `physics_input_hash` in `sim_cache.rs` includes every soft-body configuration, its world transform, and its mesh asset SHA-256 hash (or primitive geometry) so changing soft-body parameters, transforms, or geometry marks existing caches stale.

| Field | Default | Range | Meaning |
|---|---|---|---|
| `stiffness` | `0.5` | `0.0..=1.0` | Normalized edge stiffness (`1.0` = zero compliance, `0.0` = softest) |
| `volume_preservation` | `1.0` | `0.0..=1.0` | Volume constraint strength (`1.0` = hard tet + global volume preservation, `0.0` = disabled) |
| `resolution` | `8` | `2..=64` | Voxel grid cells along the mesh bounding box's longest axis |
| `mass` | `1.0` | `1e-6..=1e6` | Total body mass in kilograms, distributed proportionally to tetrahedral rest volume |
| `damping` | `0.02` | `0.0..=1.0` | Linear velocity damping per frame |
| `thickness` | `0.0` | `0.0..=1.0` | Optional collision offset margin in metres |
| `substeps` | `10` | `1..=64` | XPBD substeps per frame |

## Closed manifold requirement

A soft body requires a closed, orientable 2-manifold triangle mesh with nonzero enclosed volume:

- `Geometry::Plane` is always rejected with `softbody.non_manifold`.
- Every undirected edge must be shared by exactly two triangles (no open boundary edges and no non-manifold edges with 3+ incident faces).
- Every directed half-edge must appear exactly once with its opposite present (consistent outward or inward winding).
- Degenerate triangles (repeated vertex index) and zero-volume meshes are rejected with `softbody.non_manifold`.
- Pinched non-manifold vertices whose incident triangles form more than one fan cycle are rejected with `softbody.non_manifold`.

## Solver behavior

1. **Tetrahedral lattice & surface coupling**:
   - Computes the entity's world-space AABB and divides the longest axis into `resolution` voxel cells.
   - Checks `(nx + 1) * (ny + 1) * (nz + 1)` with checked arithmetic against `100,000` **before** allocating any lattice buffers (`softbody.limit_exceeded`).
   - Keeps cells whose centers are strictly inside the closed mesh (exact signed solid-angle winding number) or whose AABB intersects a surface triangle.
   - Subdivides each active voxel cell into 5 positively oriented tetrahedra with alternating parity so neighboring cell faces share matching diagonals with no T-junctions.
   - Surface vertices coinciding with active lattice nodes (within `1e-10` m) bind directly; remaining surface vertices bind via exact barycentric coordinates of their containing or nearest tetrahedron so rest-pose reconstruction error is zero (within floating-point precision).
2. **Constraints & exact rest stability**:
   - **Edge distance**: unique sorted tetrahedral edges with exact rest lengths `L0`. Edge compliance is `(1 - stiffness)² * 1e-3`.
   - **Tetrahedral volume**: `C = V - V0` with `V = (1/6) (p1 - p0) · ((p2 - p0) × (p3 - p0))` and exact analytical gradients (`g1 = (p2 - p0) × (p3 - p0) / 6`, cyclic permutations, `g0 = -(g1 + g2 + g3)`). Enabled when `volume_preservation > 0.0`, with compliance `0.0` at `volume_preservation == 1.0` and `(1 - vp)² * 1e-2` otherwise.
   - **Global surface volume projection**: when `volume_preservation > 0.0`, projects the enclosed surface volume back toward `V0` while holding collider-contact nodes fixed so contact vertices never drop below the ground plane.
   - At rest under zero gravity and no external forces, all constraint residuals are identically `0.0` (120-frame max vertex drift `< 1e-9` m).
3. **Determinism & graph coloring**:
   - Reuses `#168` canonical sorted greedy graph coloring for edge and tetrahedral volume constraints.
   - Multi-threaded execution (`threads >= 2`) evaluates disjoint constraints within each color via `std::thread::scope` and applies deltas in deterministic index order with zero `unsafe`, zero `HashMap`.
   - Results and cache SHA-256 hashes are bit-identical regardless of thread count (`1` vs `8`).
4. **Collision**:
   - Reuses `#168`'s `ColliderObstacle` (enabled non-sensor `0.5-01` rigid-body colliders) with Coulomb tangential friction.
   - Resolves both lattice nodes and embedded surface vertices against colliders, ending each substep with a final non-penetration projection so grounded surface vertices never drop below `z = -0.001` m.
5. **Non-destructive output & exact resume**:
   - `sim.bake` writes fixed-topology surface `vertex_positions` (`FSMC` kind `2`) frames without modifying the source mesh asset.
   - Combined checkpoints (`FCPK` v2) store exact IEEE-754 `f64` lattice node positions, velocities, and simulation time for bit-identical resume.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `softbody.set` | edit | Attach, update, or remove a soft-body simulation component on a closed manifold mesh entity. |
| `cloth.inspect` | query | Extended for soft-body entities: reports `volume` (`m³`), `max_stretch_ratio`, `penetrations`, `min_collider_distance`, and `kinetic_energy` (`J`). |
| `sim.bake` | edit | Extended to bake soft-body `vertex_positions` channels deterministically with `ids` (or all entities when omitted), `threads` (`1..=64`), and exact checkpoint resume. |

```sh
formora ops run softbody.set --project wall.formora --input '{"entity":"jelly","stiffness":0.5,"volume_preservation":1.0,"resolution":8}'
formora sim bake --project wall.formora --ids jelly --start 1 --end 120 --seed 1 --threads 8
formora cloth inspect --project wall.formora --entity jelly --frame 120
```

## Limits

| Limit | Value |
|---|---|
| Internal lattice vertices per soft body | `100,000` |
| `resolution` | `2..=64` (default `8`) |
| `stiffness` | `0.0..=1.0` (default `0.5`) |
| `volume_preservation` | `0.0..=1.0` (default `1.0`) |
| `substeps` | `1..=64` (default `10`) |
| `mass` | `1e-6..=1e6` kg (default `1.0`) |
| `damping` | `0.0..=1.0` (default `0.02`) |
| `thickness` | `0.0..=1.0` m (default `0.0`) |
| Solver threads | `1..=64` (default `1`) |

## Errors

| Code | When |
|---|---|
| `softbody.invalid_value` | The entity is missing or not a mesh, or a numeric soft-body parameter is non-finite or out of range. |
| `softbody.limit_exceeded` | The tetrahedral lattice grid exceeds `100,000` internal vertices. |
| `softbody.non_manifold` | The target mesh is open (including `plane`), non-manifold, degenerate, or has zero enclosed volume. |
| `softbody.not_found` | No soft-body component exists on the requested entity (e.g. `remove: true`). |

## Not there

Tearing and plasticity, FEM muscles and fat, two-way soft-body-to-rigid-body coupling, self-collision, and GPU-accelerated solvers.
