# USD import, export, and inspection

Formora exchanges static scenes with other tools using OpenUSD ASCII (`.usda`) and uncompressed
USDZ archives (`.usdz`). See [docs/usd-export.md](usd-export.md) for the legacy `--scene` export
command and detailed instance/visibility export rules.

## Operations

| Operation | CLI | Effect | Project |
| --- | --- | --- | --- |
| `usd.import` | `formora usd import --project FOLDER --file FILE [--strict true]` | `edit` | Required |
| `usd.export` | `formora usd export --project FOLDER --output FILE [--ids a,b] [--overwrite true]` | `external` | Required |
| `usd.inspect` | `formora usd inspect --file FILE` | `query` | None |

### `usd.import`

Imports a `.usda` or `.usdz` stage into the project.

| Input | Default | Meaning |
| --- | --- | --- |
| `file` | required | Path to a `.usda` or `.usdz` file (max 256 MiB). |
| `strict` | `false` | When `true`, fail with `usd.unsupported_feature` instead of emitting `usd.ignored` warnings. |

### `usd.export`

Writes the project (or selected entity IDs and their descendants) to a `.usda` or `.usdz` file.
The project document and revision are never modified.

| Input | Default | Meaning |
| --- | --- | --- |
| `output` | required | Destination path ending in `.usda` or `.usdz`, outside the project folder. |
| `ids` | whole scene | Optional non-empty list of entity IDs to export with their descendants. |
| `overwrite` | `false` | Replace an existing output file. |

### `usd.inspect`

Reads a `.usda` or `.usdz` file without modifying any project and reports stage metadata
(`meters_per_unit`, `up_axis`, `default_prim`), prim counts, materials, cameras, lights (by type),
and unsupported prims or attributes.

| Input | Default | Meaning |
| --- | --- | --- |
| `file` | required | Path to a `.usda` or `.usdz` file (max 256 MiB). |

## Supported prims and attributes

- `Xform`: `xformOp:transform`, `xformOp:translate`, `xformOp:rotateX/Y/Z`,
  `xformOp:rotateXYZ`/`XZY`/`YXZ`/`YZX`/`ZXY`/`ZYX`, `xformOp:orient`, `xformOp:scale`,
  `xformOpOrder` (including `!invert!`).
- `Mesh`: `points`, `faceVertexCounts`, `faceVertexIndices`, `normals`,
  `primvars:st` / `texCoord2f[] primvars:*`, `primvars:displayColor`,
  `primvars:displayOpacity`. Polygons are preserved without triangulation.
- `GeomSubset`: `elementType = "face"`, `familyName = "materialBind"`, `indices`,
  `rel material:binding`.
- `Material` + `Shader` (`info:id = "UsdPreviewSurface"`): `inputs:diffuseColor`,
  `inputs:metallic`, `inputs:roughness`, `inputs:ior`, `inputs:emissiveColor`,
  `inputs:opacity`.
- `Camera`: `focalLength`, `verticalAperture`, `horizontalAperture`, `clippingRange`.
- Lights: `DistantLight`, `SphereLight`, `RectLight`, `DomeLight` (`inputs:color`,
  `inputs:intensity`).

## Units and axes

- **Import**: reads `metersPerUnit` (default `0.01` when omitted) and `upAxis` (default `"Y"` when
  omitted). Linear coordinates and translations are multiplied by `metersPerUnit`. When
  `upAxis = "Y"`, right-handed Y-up is converted to right-handed Z-up via `+90°` X rotation:
  `(x, y, z)_Yup -> (x, -z, y)_Zup` (determinant `+1`, preserving CCW polygon winding and mapping
  `+Y` to `+Z`).
- **Export**: always writes `metersPerUnit = 1` and `upAxis = "Z"`. Children are sorted
  deterministically by prim path, and floating-point formatting is fixed.

When exporting a Formora material with a layered `material_graphs` definition, `inputs:ior` and
`inputs:emissiveColor` are emitted on the `UsdPreviewSurface` shader when present. When importing,
if `inputs:ior` or `inputs:emissiveColor` is authored, Formora creates both the legacy material
entry and the matching `material_graphs` definition so PBR channels round-trip.

## USDZ container format

`.usdz` files follow the AOUSD uncompressed package layout:

- Every entry uses compression method `0` (`STORE`, uncompressed).
- Every entry's data payload starts at a byte offset divisible by `64` (`data_offset % 64 == 0`),
  padded with local-header extra field ID `0x1986` when needed.
- IEEE 802.3 CRC-32 checksums are written and verified on read.
- DOS timestamp fields are fixed to `0` so repeated exports are bit-identical.
- Archives are parsed strictly in memory; no member is extracted to disk.

## Safety limits

All limits are checked before allocating memory:

| Limit | Value | Code |
| --- | --- | --- |
| Input file size | 256 MiB (`268,435,456` bytes) | `limit.exceeded` |
| Expanded `.usdz` total bytes | 1 GiB (`1,073,741,824` bytes) | `limit.exceeded` |
| Prim hierarchy depth | 64 | `limit.exceeded` |
| Total vertices | 2,000,000 | `limit.exceeded` |

## Errors and warnings

| Code | Meaning |
| --- | --- |
| `usd.ignored` | Warning: unsupported prim or attribute ignored on import (includes prim path). |
| `usd.parse_error` | Syntax or structural error in `.usda` or `.usdz` (includes line and column for `.usda`). |
| `usd.unsafe_path` | `.usdz` member path contains `..`, leading `/`, `\`, drive prefix, NUL, or is a symlink. |
| `usd.unsupported_feature` | Unsupported prim, attribute, or compressed `.usdz` entry (returned on import with `--strict true`). |
| `usd.unsupported_format` | Unsupported file extension or binary crate (`PXR-USDC`) input. |
| `usd.output_exists` | Output file already exists and `overwrite` is not `true`. |
| `usd.output_is_source` | Output path points inside the project folder or at the source file. |
| `usd.invalid_request` | Empty `ids` list on export. |
| `usd.value_out_of_range` | Numeric value exceeds USD `float` range. |
| `usd.write_failed` | File system refused the write. |
| `limit.exceeded` | File size, expanded size, hierarchy depth, or vertex count exceeds stated limits. |
| `entity.not_found` | Export `ids` references an entity that does not exist. |
| `scene.invalid` | Scene fails validation or evaluation during export. |

## Not included

- Binary crate format (`.usdc`, `PXR-USDC`)
- Variants, payloads, and reference composition
- `UsdSkel` and time-sampled animation
- MaterialX
- Apple SDK / Quick Look loading validation
