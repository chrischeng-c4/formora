# Mesh and Scene Interchange (`formora-io`)

Formora exchanges scenes and editable meshes through `crates/formora-io` (pure safe Rust, `unsafe_code = "forbid"`, no external downloads).
The three registered operations are `io.import`, `io.export`, and `io.inspect`.

## Operations

| Operation | Effect | Project | CLI |
|---|---|---|---|
| `io.import` | `edit` | required | `formora io import --project P --file PATH [--format auto\|gltf\|glb\|obj\|stl\|ply] [--up-axis auto\|y\|z] [--scale 1.0] [--prefix PREFIX]` |
| `io.export` | `external` | required | `formora io export --project P --output PATH [--format auto\|gltf\|glb\|obj\|stl\|ply] [--ids a,b] [--actions walk,run] [--bake-fps 30] [--up-axis auto\|y\|z] [--scale 1.0] [--ascii false] [--overwrite false]` |
| `io.inspect` | `query` | none | `formora io inspect --file PATH [--format auto\|gltf\|glb\|obj\|stl\|ply] [--up-axis auto\|y\|z] [--scale 1.0]` |

## Formats

| Format | Extensions | Import | Export | Notes |
|---|---|---|---|---|
| glTF 2.0 JSON | `.gltf` (+ `.bin` / data URI) | yes | yes | Node hierarchy, `POSITION`, `NORMAL`, `TEXCOORD_0`, `COLOR_0`, `JOINTS_0`/`WEIGHTS_0`, `JOINTS_1`/`WEIGHTS_1`, skins, morph targets, animations (`LINEAR`/`STEP`/`CUBICSPLINE`), basic PBR material factors. N-gons triangulated on export. |
| glTF 2.0 Binary | `.glb` | yes | yes | Single binary file with 4-byte aligned JSON (space-padded) and BIN (zero-padded) chunks. |
| Wavefront OBJ + MTL | `.obj` (+ optional `.mtl`) | yes | yes | Preserves quads and n-gons (3..=1024 corners). Supports `v`, `vt`, `vn`, `f`, `o`, `g`, `mtllib`, `usemtl`, and MTL `newmtl`/`Kd`. |
| STL | `.stl` | binary LE & ASCII | binary LE (default) or ASCII (`--ascii true`) | Binary STL has an 80-byte zero-padded header, `u32` LE triangle count, and 50 bytes per triangle (`84 + 50 * n` bytes exact). |
| PLY | `.ply` | ASCII & `binary_little_endian 1.0` | binary LE (default) or ASCII (`--ascii true`) | Preserves quads and n-gons, normals (`nx, ny, nz`), UVs (`s, t` or `u, v`), and vertex colors (`red, green, blue[, alpha]` `uchar`). |

## Units and coordinate systems

Formora uses metres, right-handed coordinates, and **Z up**.
glTF 2.0 uses metres, right-handed coordinates, and **Y up**.

The exact right-handed (`det = +1`) conversion rotates by `-90°` around `+X`:

- **Formora (Z-up) to glTF (Y-up):**
  - Position / normal: `(x, y, z) -> (x, z, -y)` (so `(0, 0, 1)` becomes `(0, 1, 0)`)
  - Quaternion `[qx, qy, qz, qw]`: `[qx, qz, -qy, qw]`
  - Scale `[sx, sy, sz]`: `[sx, sz, sy]`
- **glTF (Y-up) to Formora (Z-up):**
  - Position / normal: `(x, y, z) -> (x, -z, y)` (so `(0, 1, 0)` becomes `(0, 0, 1)`)
  - Quaternion `[qx, qy, qz, qw]`: `[qx, -qz, qy, qw]`
  - Scale `[sx, sy, sz]`: `[sx, sz, sy]`

Defaults when `--up-axis` is `auto`:

- glTF / GLB: `y` (converted to/from Formora Z-up)
- OBJ / STL / PLY: `z` (identity). Pass `--up-axis y` to apply the same right-handed conversion.

`--scale` must be finite and strictly greater than `0.0` (default `1.0`).

- On import, vertex positions and entity translations are multiplied by `scale`.
- On export, vertex positions and entity translations are multiplied by `scale`.

## Mesh attribute mapping

`formora-io` uses the canonical topology `Mesh` layer names from [mesh.md](mesh.md):

| Layer | Domain / Type | Used for |
|---|---|---|
| `uv:uv` | Corner `Vec2` | First UV layer (`TEXCOORD_0`, OBJ `vt`, PLY `s/t` or `u/v`) |
| `normal` | Corner `Vec3` | Unit-length corner normals (`NORMAL`, OBJ `vn`, PLY `nx/ny/nz`) |
| `color` | Corner `Vec4` | Linear RGBA corner colors (`COLOR_0`, PLY `red/green/blue[/alpha]`) |
| `material_slot` | Face `I64` | Material slot index into `AssetRest::material_slots` |

On GLB, glTF, and STL import, vertices with identical bit-exact positions (normalizing `-0.0` to `+0.0`) are welded so closed triangle soups form watertight manifold meshes while corner normals, UVs, and colors remain preserved on `Domain::Corner`.

## Determinism

Exporting the same project twice with the same options in any format (`gltf`, `glb`, `obj`, `stl`, `ply`) produces byte-for-byte identical files. Collections are iterated in sorted order, `-0.0` is normalized to `+0.0`, headers are zero-padded, and JSON chunks are space-padded to 4-byte boundaries.

## Limits and security

- Maximum file size: **512 MiB** (`512 * 1024 * 1024` bytes), checked from file metadata before reading and bounded with `Read::take(MAX_FILE_BYTES + 1)` (`io.limit_exceeded`).
- No unchecked allocation: GLB lengths, glTF `bufferView`/`accessor` spans, binary STL `84 + 50 * count == file_len`, and PLY element counts are validated against remaining bytes and mesh topology limits before allocating buffers.
- External URI containment: `.gltf` (`buffers[*].uri`, `images[*].uri`) and `.obj` (`mtllib`, `map_Kd`) allow `data:...;base64,...` URIs (glTF only) and relative paths that remain strictly inside the source file's parent directory. Parent traversal (`..`), absolute paths, Windows drive prefixes, remote/file URLs, and symlinks escaping the source folder fail with `io.path_escape`.
- Overwrite protection: `io.export` refuses to write inside the project folder (`input.invalid`), and refuses to overwrite an existing output file or companion `.bin`/`.mtl` file unless `--overwrite true` is passed (`io.output_exists`).
- Unsupported glTF required extensions (such as `KHR_draco_mesh_compression` or `EXT_meshopt_compression`) fail with `io.unsupported_feature`.
- Non-fatal dropped features (`skins`, `animations`, `cameras`, `morph targets`, unsupported texture types, unknown `extensionsUsed`, multi-primitive splitting, or triangulation of n-gons) are reported in `loss_report` and as operation warnings where applicable.

## Errors

| Code | Meaning |
|---|---|
| `io.baked` | Warning: non-glTF drivers, constraints, or state machines were baked to keyframes on export. |
| `io.invalid_file` | The file is absent, truncated, malformed, or breaks format rules. |
| `io.limit_exceeded` | The file exceeds the 512 MiB import size limit. |
| `io.output_exists` | The output file (or a companion `.bin`/`.mtl` file) already exists and `overwrite` was not set. |
| `io.path_escape` | An external URI or companion file path leaves the source folder. |
| `io.unsupported_feature` | The file requires an extension or feature that is not supported. |

On failure, `io.import` leaves the project unchanged and `io.export` leaves existing files unchanged.
