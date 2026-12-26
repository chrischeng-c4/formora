# Generative Meshes: Curves, Text, and Implicit Volumes

Status: design for [#142](https://github.com/chrischeng-c4/formora/issues/142) (`0.2-10`).

External agents can author procedural meshes from three sources:

1. **Curves** (`curve.create`, `curve.to_mesh`): poly and quadratic/cubic Bezier splines with per-point radius, tilt, closed flag, adaptive chord-error sampling, parallel-transport profile sweeping with optional end caps, and rotational spin.
2. **Text** (`text.to_mesh`): TrueType (`.ttf`) outline reading (pure safe Rust), hole-aware contour triangulation, and closed manifold extrusion.
3. **Implicit volumes** (`volume.to_mesh`): signed distance field (SDF) primitives (`sphere`, `box`, `capsule`, `torus`), CSG (`union`, `subtract`, `smooth_union`), and metaballs extracted via Marching Cubes with a strict pre-allocation `512^3` voxel guard.

All coordinates are `f64` in metres, right-handed, Z up. Floating-point math uses `libm` and iteration uses deterministic containers (`BTreeMap`/`BTreeSet`) with no unsafe code.

## Persistent Curve Data (`formora-core::curve`)

Curves are stored in `Scene.curves` keyed by curve ID (sorted, omitted when empty in `project.json`). Changes go through `delta.rs`, so revisions, `--dry-run`, `--expect-revision`, undo, and redo work identically to other scene collections.

| Field | Type | Default | Rules |
|---|---|---|---|
| `kind` | `"poly"` \| `"bezier"` | `"bezier"` | Poly connects consecutive points linearly; Bezier evaluates cubic segments using `handle_right` and next `handle_left` (quadratic if only one handle is set, or linear if neither). |
| `points` | `CurvePoint[]` | required | `2..=100_000` points. |
| `closed` | `bool` | `false` | Connects the last point back to the first point. |
| `tolerance` | `f64` | `0.001` | Adaptive chord-error tolerance in metres. Finite and `> 0.0`. |

Each `CurvePoint` has:

| Field | Type | Default | Rules |
|---|---|---|---|
| `position` | `[f64; 3]` | required | Finite position in metres. |
| `handle_left` | `[f64; 3]?` | `null` | Absolute incoming handle position (Bezier). Finite when present. |
| `handle_right` | `[f64; 3]?` | `null` | Absolute outgoing handle position (Bezier). Finite when present. |
| `radius` | `f64` | `1.0` | Per-point scale multiplier for tube/profile sweep. Finite and `>= 0.0`. |
| `tilt` | `f64` | `0.0` | Roll angle in radians around the curve tangent. Finite. |

## Operations

### `curve.create`

Effect: `edit`. CLI: `formora curve create --project P --curve ID --input rail.json`

Creates a persistent curve in `Scene.curves`.

| Field | Type | Default | Rules |
|---|---|---|---|
| `curve` | `string` | required | New scene ID (`1..=128` of `A-Z a-z 0-9 _ -`). Fails with `curve.exists` if already present. |
| `kind` | `"poly"` \| `"bezier"` | `"bezier"` | Curve interpolation kind. |
| `points` | `CurvePoint[]` | required | `2..=100_000` control points. |
| `closed` | `bool` | `false` | Whether the spline loops back to the first point. |
| `tolerance` | `f64` | `0.001` | Chord-error tolerance in metres (`> 0.0`). |

Returns: `curve`, `kind`, `points` (control point count), `sampled_points` (adaptive sample count), `closed`, `tolerance`, and `samples` (sampled positions, radii, tilts, and tangents).

### `curve.to_mesh`

Effect: `edit`. CLI:

```sh
formora curve to-mesh --project P --curve ID --mesh MESH_ID --bevel-radius 0.02 --segments 16
```

Converts a stored curve into a `Mesh` asset and matching scene entity (`entity == mesh`). Supports three modes:

1. **Tube / bevel sweep** (default when `profile` and `spin` are omitted): sweeps a circular cross-section of radius `bevel_radius` (scaled by per-point `radius`) with `segments` (`3..=4096`) sides along parallel-transport frames.
2. **Custom profile sweep** (`profile` is a 2D closed or open polyline `[[x, y], ...]` with at least 3 points for closed profiles or 2 for open): sweeps the profile in each parallel-transport frame's `(normal, binormal)` plane, rotated by per-point `tilt` and scaled by per-point `radius`.
3. **Rotational spin** (`spin` object provided): revolves the curve (or its 2D profile points) around `spin.axis` (default `[0, 0, 1]`, must be non-zero) through `spin.angle_degrees` (default `360.0`, finite, in `(0, 360]`) in `spin.steps` (`3..=4096`) steps. When `angle_degrees == 360.0` and the profile is closed, the resulting torus-like surface is stitched seamlessly without duplicate seam vertices (Euler characteristic `0`).

| Field | Type | Default | Rules |
|---|---|---|---|
| `curve` | `string` | required | Existing curve ID (`curve.not_found`). |
| `mesh` | `string` | required | New mesh asset and entity ID (`mesh.already_exists` / `entity.exists`). |
| `bevel_radius` | `f64` | `0.02` | Tube radius in metres (`> 0.0` when tube mode is used). |
| `segments` | `u32` | `16` | Radial segments for tube mode (`3..=4096`). |
| `profile` | `[f64; 2][]?` | `null` | Optional 2D cross-section profile points. |
| `cap` | `bool` | `true` | Cap open ends of a closed cross-section sweep. |
| `tolerance` | `f64?` | curve's tolerance | Optional chord-error override (`> 0.0`). |
| `spin` | `SpinOptions?` | `null` | `{ axis?: [f64; 3], origin?: [f64; 3], angle_degrees?: f64, steps?: u32 }`. |

Returns: `mesh`, `entity`, `asset`, `vertices`, `edges`, `faces`, `corners`, `euler_characteristic`.

### `text.to_mesh`

Effect: `edit`. CLI:

```sh
formora text to-mesh --project P --mesh label --text 'FORMORA' --font font.ttf --size 0.1 --extrude 0.01
```

Reads glyph outlines directly from a user-supplied TrueType `.ttf` font file (`head`, `hhea`, `hmtx`, `maxp`, `loca`, `glyf`, `cmap` format 4 and 12, simple and composite glyphs), flattens quadratic Bezier curves using chord-error tolerance, classifies outer vs. hole contours, bridges holes into simple polygons, triangulates via ear clipping, and extrudes along `+Z` from `z = 0` to `z = extrude` (when `extrude > 0`) as a closed manifold mesh with outward CCW winding.

| Field | Type | Default | Rules |
|---|---|---|---|
| `mesh` | `string` | required | New mesh asset and entity ID. |
| `text` | `string` | required | Non-empty UTF-8 string to lay out along `+X` (spaces advance without emitting geometry). |
| `font` | `string` | required | Path to a valid `.ttf` font file (`text.invalid_font` if missing/corrupt). |
| `size` | `f64` | `0.1` | Cap/em height in metres (`> 0.0`, finite). |
| `extrude` | `f64` | `0.01` | Extrusion depth along `+Z` in metres (`>= 0.0`, finite). `0.0` emits flat front faces only. |
| `tolerance` | `f64` | `0.001` | Curve flattening chord-error tolerance in metres (`> 0.0`, finite). |

Missing glyphs fail with `text.missing_glyph` naming the offending character and code point.

Returns: `mesh`, `entity`, `asset`, `vertices`, `edges`, `faces`, `corners`, `euler_characteristic`, `glyphs`.

### `volume.to_mesh`

Effect: `edit`. CLI:

```sh
formora volume to-mesh --project P --mesh organic --input blobs.json --voxel-size 0.02
```

Evaluates an implicit scalar field on a regular 3D grid covering the conservative bounding box of the field plus padding, and extracts a watertight triangle mesh via Marching Cubes (with exact canonical shared-edge vertex indexing and outward CCW winding).

Supported primitives (`shape` tree node):

- `sphere`: `{ "type": "sphere", "center": [0, 0, 0], "radius": 0.5 }`
- `box`: `{ "type": "box", "center": [0, 0, 0], "half_extents": [0.5, 0.5, 0.5] }`
- `capsule`: `{ "type": "capsule", "a": [0, 0, -0.5], "b": [0, 0, 0.5], "radius": 0.2 }`
- `torus`: `{ "type": "torus", "center": [0, 0, 0], "major_radius": 0.5, "minor_radius": 0.15 }`

Supported CSG combinators:

- `union`: `{ "type": "union", "items": [ ... ] }`
- `subtract`: `{ "type": "subtract", "a": ..., "b": ... }`
- `smooth_union`: `{ "type": "smooth_union", "k": 0.1, "items": [ ... ] }`

Supported metaballs:

- `metaballs`: `{ "type": "metaballs", "threshold": 1.0, "balls": [{ "center": [0, 0, 0], "radius": 0.5 }] }`

**Pre-allocation safety**: Grid dimensions `(nx, ny, nz)` are computed in `f64` / checked `u64` arithmetic *before* any sample buffer allocation. If any axis overflows, is `0`, or `nx * ny * nz > 512 * 512 * 512` (`134,217,728` voxels), the operation immediately fails with `volume.limit_exceeded`.

| Field | Type | Default | Rules |
|---|---|---|---|
| `mesh` | `string` | required | New mesh asset and entity ID. |
| `shape` | `VolumeNode` | required | SDF/CSG/metaball expression tree. |
| `voxel_size` | `f64` | `0.02` | Grid spacing in metres (`> 0.0`, finite). |
| `padding` | `f64?` | `2 * voxel_size` | Extra margin around inferred bounds (`>= 0.0`, finite). |
| `bounds` | `{ min: [f64; 3], max: [f64; 3] }?` | inferred | Optional explicit world-space evaluation box. |

Returns: `mesh`, `entity`, `asset`, `vertices`, `edges`, `faces`, `corners`, `euler_characteristic`, `grid` (`[nx, ny, nz]`).

## Errors

| Code | Meaning |
|---|---|
| `curve.exists` | A curve already has this ID |
| `curve.invalid` | A curve definition or parameter is invalid or out of range |
| `curve.not_found` | No curve has this ID |
| `text.invalid_font` | The TrueType font file is missing, unreadable, or malformed |
| `text.missing_glyph` | The font does not contain a glyph for a requested character |
| `volume.invalid` | An implicit volume definition or parameter is invalid or out of range |
| `volume.limit_exceeded` | The implicit volume grid exceeds the `512^3` voxel limit |

## Out of Scope

- NURBS surfaces.
- OpenVDB I/O and volumetric rendering.
- Bidirectional text and complex script shaping.
- Hair curves.
