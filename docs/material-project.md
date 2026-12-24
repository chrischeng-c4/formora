# CPU material projects

Status: CPU slice A is implemented on this branch. Acceptance requires fixed-commit CI and consumer evidence.
The Rust window/GPU slice B and Swift app integration are not implemented here.

The CLI and MCP use `material_project` in the Rust library.
This module validates a complete static polygon source, resolves project resources,
and samples an image at explicit texture-space UV coordinates.
It does not render a mesh or compute a camera pixel, ray hit, or interpolated surface UV.

## Fixed profiles

| Item | Accepted value |
| --- | --- |
| Project schema | `1` |
| Project profile | `formora-base-color-image-v1` |
| Source profile | `formora-static-polygons-bb025-v1` or `formora-static-polygons-bb025-v2` |
| Declared source producer | `bb025ce17432ba0419008d0cd794222127e7ff92` |
| Image | RGB8 PNG with no transparency, animation, or embedded color metadata |
| Color declaration | Explicit `srgb` |
| Filter | `nearest` |
| Address mode | `clamp_to_edge` |

The producer field is a declaration. It is not proof that the old program ran.
The profile names and the producer value name the program that first wrote such files.
They stay as they are, so that existing projects keep loading. Formora contains none of its code.

Formora's own [scene](scene.md) and [polygon asset](polygon-assets.md) types validate the source.
This includes polygons, edges, UV layout, recipes, editing state,
integer attributes, vertex groups and weights, and transforms.
The adapter keeps the exact source bytes. It does not save a serialized replacement.
Optional fields have the defaults that those pages state.
Missing normals remain missing. Unused vertices and all material slots remain present.

A polygon or triangle with `corner_colors` other than `null` fails with `invalid_scene`.
The profiles have no vertex colors, and the render output does not read them.

Units are metres in a right-handed Z-up space. Rotations are radians,
and a quaternion array in `rotation` is x, y, z, w. UV values are texture coordinates without a unit.

## Editor context

`authoring_context` and `object_context` hold editor state. Each one can be left out, `null` or a JSON object.
One such object can have at most 1048576 bytes as compact JSON.
In `object_context`, `states` can be left out. Otherwise it is an object, and each of its values is an object.
`states.<entity>.parent_inverse` can be left out or `null`. Otherwise it is four rows of a finite
affine matrix, and it is part of the [placement](scene.md#preserved-context).
A violation fails with `invalid_scene`. The message names the field.

## Differences from the first implementation of the profiles

A source loads, inspects, samples, imports and renders as before, with these exceptions.

| Subject | Now |
| --- | --- |
| `precision: "f32"` | Kept, but the calculation is always f64. A derived f32 position can differ by rounding. |
| Triangulation | A polygon can be split along other diagonals. Each rendered corner keeps its position and UV. A planar polygon covers the same surface. |
| Non-planar polygons | Other diagonals give another surface, with other UV values between the corners, so the rendered image can differ. This was seen with concave outlines. |
| Corners on a straight side | They render. Before, the render step failed. |
| Degenerate, crossing or partly collapsed polygons | The render error code is always `tessellation_diagnostic`. `tessellation_failed` no longer exists. |
| A quaternion rotation or delta channel of four zeros | No rotation. Before, the entity had another orientation. |
| An empty array as `authoring_context`, `object_context` or a value of `states` | Fails with `invalid_scene`. Before, it loaded. |
| `corner_colors: null` on a polygon or triangle | Loads, as if the member were left out. Before, it failed with `invalid_scene`. |
| Size limits | As for every [scene](scene.md), a polygon has at most 1024 corners and an entity at most 1024 ancestors. A larger source fails with `invalid_scene`. Before, it loaded. |
| A placement outside the f64 range | The render step fails with `invalid_transform`, also when only an empty entity is placed there. |
| Error messages | The error codes are the same. The message text for an invalid source is different. |

These are no longer checked, because inspect, sample, import and rendering do not read them:

- The member names and value types in `authoring_context` and `object_context`, other than those above.
  This includes entity IDs in `states`, `selected`, `active`, `order` and `edit_objects`.
- The primitive parameters in `recipe`, other than a text `kind`; `max_components`; and `creation_frame`.
- That `editing.history` has no repeats and agrees with the selection.

One check is stricter than the general scene format allows, and one is weaker than before.
`corner_colors` fails, as above. A generated edge name (`edge_` and 64 hexadecimal digits)
is accepted for a source with stored triangles, although it may not belong to one of their sides.

## Closure

This profile permits only empty entities and mesh entities with asset geometry.
It requires time zero, empty doors/annotations, and no active camera.
Roots must be distinct top-level entities. Their descendants must equal all entities.
All and only referenced meshes must be present.
The v1 source profile keeps its original exact material-set rule.
The v2 source profile also preserves valid material definitions with no references.
Unused palette definitions are model data, not external image resources.
Every referenced material must still exist. Material references include unused non-null mesh slots.
Validation checks every material definition, including unused ones.
Every texture binding must be used by at least one face.
Every image must be referenced by a binding.
An entity material overrides asset slots, as in the preview.
Every face using a bound material must contain its named UV layer.
Validation checks UV corner counts, finite numbers, topology, contexts,
and all references. A missing named layer returns `missing_uv` first.

The old main-only model importer remains separate.
It does not load this source profile. D25 is also outside this profile.
There is no source field removal, automatic profile upgrade, or saved triangulation.
This CPU slice adds no skeletal animation or game state interpretation.

## Project files

The [frozen schema bundle](../schemas/material-project/contracts.json) contains
`project`, `source`, `inspect_request`, `sample_request`, `import_request`, and `receipt`.
JSON Schema checks shape. Rust also checks hashes, paths, references, scene validity,
resource closure, binding use, and the supported image subset.

[project.json](../tests/fixtures/texture/project.json) is a complete example.
It binds the unchanged Ashfall panel, image, `fixture_white` material, and `uv0` layer.
The image bindings live in this new descriptor.
The `Material` type has no image field.
An old `Scene::load` call alone cannot load a texture project.

The caller supplies `expected_project_sha256` for the exact descriptor bytes.
Rust checks that hash before it trusts paths, profiles, roots, or payload hashes.
It checks raw scene and encoded PNG hashes, then uses those same verified byte buffers.
The source/profile declarations, color rules, and bindings are all bound by the descriptor hash.
Duplicate JSON keys and unknown descriptor/request fields fail.

Resolve resources from the descriptor directory, never the process working directory.
Paths use forward slashes and nonempty components.
Absolute paths, `.`/`..`, drive/UNC forms, backslashes, NUL, links,
and paths outside the project are errors.
Resource paths must be distinct and cannot use the output descriptor name `project.json`.
There is no resource search, download, or fallback image.
An existing project can move as a whole without changing its descriptor or resource bytes.

Import creates a new owned directory after validation.
It copies exact scene and PNG bytes, then writes the exact descriptor as `project.json`.
All files are synced before success. Existing output paths are never overwritten or deleted.
An I/O failure can leave an incomplete new directory.
The caller must adopt a saved result only after an `ok: true` import receipt.
Inspect and sample do not save or adopt a model.
No operation changes the open MCP scene, an active app model, or a game save.
The app host must keep its model storage separate from its save storage.

## Sampling and color

UV `(0,0)` is the bottom-left corner. Decoded PNG row zero is the top row.
For width `W` and height `H`, select:

```text
x = min(W-1, floor(clamp(u,0,1) * W))
y = min(H-1, floor((1-clamp(v,0,1)) * H))
```

Reject nonfinite coordinates. Finite coordinates outside the unit square clamp to its edge.
Queries identify an existing entity and source polygon or triangle.
They supply texture-space coordinates directly. They do not specify a location on the model.
The result includes the selected material/image, texel index, exact RGB8 with alpha 255,
and linear RGB with alpha one.
These are image texels. They do not multiply the material's base color,
apply lighting/roughness/metallic, or represent a rendered surface color.

Convert normalized sRGB component `c` to `c/12.92` when `c <= 0.04045`.
Otherwise use `((c+0.055)/1.055)^2.4`.
This follows the [pinned W3C sRGB transfer function](https://www.w3.org/TR/2026/CRD-css-color-4-20261103/#predefined-sRGB).
It is not a full display color-management or PBR contract.

The fixture has no embedded color metadata. The descriptor must declare `srgb`.
Other color spaces and embedded profiles are explicit unsupported cases in this slice.
RGB8 keeps the first slice's alpha behavior unambiguous.
RGBA, grayscale, palette, 16-bit, transparency, and animated PNG require later profiles.

| UV | Expected RGBA8 |
| --- | --- |
| `(0.25,0.25)` | `[0,0,255,255]` |
| `(0.75,0.25)` | `[255,255,0,255]` |
| `(0.25,0.75)` | `[255,0,0,255]` |
| `(0.75,0.75)` | `[0,255,0,255]` |

The saturated fixture colors cannot detect a missing transfer function.
A separate pure gray sample checks that `128/255` maps to
`0.21586050011389926`, with absolute error at most `1e-12`.
The original fixture is not changed to add gray.
CLI and MCP use the same Rust sampler. Exact source bytes and RGB8 values are required.
This is CPU consistency, not GPU or native display acceptance.
Slice B must freeze its actual camera, interior sample pixels, output color settings,
and one-code-value output tolerance before an authorized run.

## CLI and MCP

Build the CPU executable without `preview`:

```sh
cargo build --locked --no-default-features
target/debug/formora material schema
target/debug/formora material inspect --request inspect.json
target/debug/formora material sample --request sample.json
target/debug/formora material import --request import.json
```

Use `--request -` to read JSON from standard input.
With `--request`, the output is a JSON receipt. Success exits `0`; failure exits `1`.
The [operations](operations.md) `material.inspect`, `material.sample` and `material.import` take the same fields as flags,
with `file` in place of `project`, and put the receipt in `result`. So does `material schema`.
Bad CLI options or a missing request flag exit `64`.
An unreadable or malformed request file returns an `invalid_request` failure receipt.

An inspect request has `project` and `expected_project_sha256`.
An import request adds `output`, which must be a new directory.
A sample request adds a nonempty `samples` list:

```json
{
  "project": "tests/fixtures/texture/project.json",
  "expected_project_sha256": "21ed6a4ded954936347102b1b9d44c2c990aab7aaf0d21ebe1ea1ee911065f0e",
  "samples": [
    {"entity":"mesh", "face":{"kind":"polygon","id":"p0001"}, "uv":[0.25,0.25]}
  ]
}
```

Run this example from the frozen source checkout root.
The example hash binds the checked-in descriptor bytes.
Compute the hash from raw descriptor bytes, not a parsed/rewritten JSON object.
MCP names are `material_project_schema`, `material_inspect`, `material_sample`,
and `material_import`. Their request fields are the same as the CLI JSON fields.
They call the same Rust functions.

For structurally valid MCP arguments, failed operations return a failure receipt
as `structuredContent` and set `isError: true`.
Missing, wrongly typed, or unknown arguments return text with `isError: true`
and no `structuredContent`, before the operation starts.
Correctly typed arguments with an invalid hash string reach the core
and return an `invalid_request` receipt.

Success receipts state the operation, validated source/profile, source/image/project hashes,
roots, counts, and requested samples. Only import success has `saved_location`.
Failure receipts contain only version, `ok: false`, code, stage, message,
and an optional observed raw project hash. Success fields must be omitted, not set to null.
`validator_revision` hashes compiled-in source inputs: the scene, mesh, triangulation and transform
code, this module, the `Cargo.toml` files of their crates and of the workspace, and `Cargo.lock`.
The CLI and MCP entry points are not part of it: they pass the request on and print the receipt.
Its value changes when one of these files changes. Do not compare it with a fixed value.
It is not a Git commit, executable hash, or reproducible-build attestation.
Record the delivered source archive and executable identity separately.

## Fixtures and verification

[material-expected.json](../tests/fixtures/material-expected.json) records the inspect counts,
render batches and transform results of the first implementation, run as a black box.
Tests compare the current results with it. See [provenance](provenance.md) for the source rules.

The Ashfall fixture manifest remains
`5e61b47734aa27c01dd61bf93a8897746c4e9fc964d0b2ce42ed12b985d71f6a`.
The original scene remains
`c8a790703dfaad4aa061667f29830b9877252afdd13a809c0d279f0539223b29`.
The PNG remains
`71676a057ca47df88bcaa37191d0be9c2ec46eae37f882cb4ecb01140fff8607`.
The old manifest and requirements are copied as provenance, not as a new execution result.
The new descriptor is a separate file with its own hash.

Two unchanged Ashfall models test the v2 palette rule:

| Source | SHA-256 | Preserved native material definitions |
| --- | --- | --- |
| [Original crate](../tests/fixtures/texture/palette/crate.scene.json) | `1d486c74d3587046232183476c78248294cdc14343997e9f3e0f144cccccb428` | 20 |
| [Survivor v8](../tests/fixtures/texture/palette/survivor.scene.json) | `27be95cda012822751a43a1410dc52431be2919494a755beab3c26d593c3a0a2` | 26 |

Their descriptors are [crate](../tests/fixtures/texture/crate.project.json)
and [survivor](../tests/fixtures/texture/survivor.project.json).
Only the descriptors are new. The source models and palettes are not rewritten.
The crate binds `wood_grain` with `UVMap`. The survivor binds `survivor4_skin` with `uv0`.
All faces using each bound material must have that layer. Other materials stay untextured.
No UV is generated to make a positive case pass.
V1 still rejects extra material definitions. V2 still rejects invalid unused material values,
missing material references, unused external images, and unused texture bindings.

Pure memory tests check native source identity, original polygon/UV bytes, gray transfer,
quadrants, clamps, invalid hashes/profiles/paths/UV/image data, and failure receipts.
Real CLI/MCP tests check save/reopen, project relocation and nested resources,
missing images/UV, linked resources, descriptor tampering, existing output,
and preservation of an open scene/game save.
The official MCP client checks schema validity and the four quadrant samples.
Functional tests run in normal three-platform CI. They are not run as local pure units.

Passing this slice does not accept a Swift app, native window, image-rendered mesh,
original complete model set, rig, skinning, clip, socket, performance gate, or milestone.
