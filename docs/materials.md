# Material node graphs and layered PBR

Formora represents authored materials as deterministic JSON node graphs that validate strictly, compile to standalone WGSL for real-time rendering, and evaluate identically on the CPU for offline queries and testing.

Conventions: metres, right-handed **Z up**, **linear** RGB for all color values (`base_color`, `emission`, `vertex_color`).

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `material.create` | `edit` | Create a new layered PBR material with default constant graph |
| `material.set_graph` | `edit` | Atomically validate and replace a material's node graph |
| `material.instance` | `edit` | Create a child material overriding declared parent parameters |
| `material.compile` | `query` | Compile a material (or instance/legacy material) to deterministic WGSL and stats |
| `material.evaluate` | `query` | Evaluate all 11 output channels on the CPU at a UV and geometric context |

The existing `0.1`/`0.2` operation `material.set` (`base_color`, `roughness`, `metallic`) continues to work unchanged. Legacy materials without an explicit graph are migrated on demand into an equivalent constant layered graph (`base_color` RGB, `opacity` from alpha, `roughness`, `metallic`, and default values for all other channels).

### CLI examples

```sh
formora material create --project scene.formora --id paint --input '{"model":"layered"}'
formora ops run material.set_graph --project scene.formora --input @graph.json
formora material instance --project scene.formora --parent paint --id paint_red --input '{"params":{"tint":[0.8,0.05,0.05]}}'
formora material compile --project scene.formora --id paint
formora material evaluate --project scene.formora --id paint --uv 0.5,0.5
```

## Graph format

```json
{
  "id": "paint",
  "nodes": {
    "tint": { "type": "param", "params": { "name": "tint", "default": [0.2, 0.4, 0.8] } },
    "uv": { "type": "uv" },
    "u": { "type": "separate", "inputs": { "value": "uv" }, "params": { "channel": "x" } },
    "white": { "type": "constant", "params": { "value": [1.0, 1.0, 1.0] } },
    "color": { "type": "mix", "inputs": { "a": "tint", "b": "white", "t": "u" } }
  },
  "outputs": {
    "base_color": "color"
  },
  "functions": {
    "double": {
      "inputs": { "x": "float" },
      "nodes": {
        "two": { "type": "constant", "params": { "value": 2.0 } },
        "out": { "type": "mul", "inputs": { "a": "arg:x", "b": "two" } }
      },
      "output": "out"
    }
  }
}
```

### Value types

- `float`
- `vec2`
- `vec3`
- `vec4`

Only `float` automatically splats to a vector (`vec2`, `vec3`, or `vec4`). Any other mismatched type (for example `vec2` with `vec3`, or `vec4` connected to a `float` output) fails with `material.type_mismatch`.

### Node types

| Type | Inputs | Params | Output |
|---|---|---|---|
| `constant` | — | `value`: `float \| vec2 \| vec3 \| vec4` | Same as `value` |
| `param` | — | `name`: string, `default`: `float \| vec2 \| vec3 \| vec4` | Same as `default` |
| `uv` | — | — | `vec2` |
| `position` | — | — | `vec3` (world position, metres, Z up) |
| `normal` | — | — | `vec3` (unit world normal) |
| `vertex_color` | — | — | `vec4` (linear RGBA) |
| `add` | `a`, `b` | — | Widest of `a`, `b` (`float` splats) |
| `sub` | `a`, `b` | — | Widest of `a`, `b` (`float` splats) |
| `mul` | `a`, `b` | — | Widest of `a`, `b` (`float` splats) |
| `div` | `a`, `b` | — | Widest of `a`, `b` (`float` splats; guarded denominator `abs(b) < 1e-6 ? copysign(1e-6, b) : b`) |
| `mix` | `a`, `b`, `t` | — | Widest of `a`, `b`; `t` is `float` or matches result |
| `clamp` | `value`, `min`, `max` | — | Widest of `value`, `min`, `max` (`float` splats) |
| `pow` | `base`, `exp` | — | Widest of `base`, `exp` (`base` clamped `>= 1e-6` before `pow`) |
| `dot` | `a`, `b` | — | `float` (`float` splats to match vector) |
| `normalize` | `value` | — | Same vector type (`vec2`, `vec3`, or `vec4`; rejects `float`; safe `1e-12` length floor) |
| `separate` | `value` | `channel`: `x\|y\|z\|w\|r\|g\|b\|a` | `float` (channel must exist in vector dimension) |
| `combine` | `x`, `y`, optional `z`, optional `w` | optional `type`: `vec2\|vec3\|vec4` | `vec2`/`vec3`/`vec4` (each input must be `float`) |
| `fresnel` | `normal`, `view`, `ior` | — | `float` (Schlick Fresnel factor from `ior >= 1.0`, `normal` and `view` are `vec3`) |
| `call` | Named args matching function `inputs` | `function`: string | Function's output node type |

Inside a function's `nodes`, inputs reference function parameters using `"arg:<name>"`.
Texture nodes are introduced in a later version (`0.3-03`).

### Output channels

All output channels are optional; omitted channels use the defaults below.

| Channel | Type | Units / range | Default |
|---|---|---|---|
| `base_color` | `vec3` (or `float` splatted) | linear RGB | `[0.5, 0.5, 0.5]` |
| `metallic` | `float` | `0..=1` (clamped on eval) | `0.0` |
| `roughness` | `float` | `0..=1` (clamped on eval) | `0.5` |
| `ior` | `float` | `>= 1.0` (clamped on eval) | `1.5` |
| `normal` | `vec3` | unit vector (normalized on eval) | context `normal` |
| `emission` | `vec3` (or `float` splatted) | linear RGB | `[0.0, 0.0, 0.0]` |
| `opacity` | `float` | `0..=1` (clamped on eval) | `1.0` |
| `coat` | `float` | `0..=1` (clamped on eval) | `0.0` |
| `coat_roughness` | `float` | `0..=1` (clamped on eval) | `0.04` |
| `sheen` | `float` | `0..=1` (clamped on eval) | `0.0` |
| `transmission` | `float` | `0..=1` (clamped on eval) | `0.0` |

## Layered PBR shading model

The BRDF is implemented clean-room from published PBR literature:

- **GGX / Trowbridge-Reitz NDF** (Walter et al., 2007, *Microfacet Models for Refraction through Rough Surfaces*).
- **Height-correlated Smith masking-shadowing** $G_2$ (Heitz, 2014, *Understanding the Masking-Shadowing Function in Microfacet-Based BRDFs*).
- **Multiple-scattering energy compensation** (Kulla & Conty, 2017, *Revisiting Physically Based Shading at Imageworks*; Turquin, 2019, *Practical multiple scattering compensation for microfacet models*).
  - A conductor with `metallic = 1` and `F0 = 1` preserves white-furnace directional-hemispherical albedo in `1.00 ± 0.03` across roughness `[0.1, 0.5, 1.0]`.
  - A dielectric uses reciprocal energy-conserving coupling between the specular lobe (with Fresnel from `ior`) and the Lambertian diffuse base so white-furnace albedo stays in `1.00 ± 0.03`.
- **Energy-conserving clearcoat layer** (Kulla & Conty, 2017): a dielectric GGX lobe (`F0 = 0.04`, `coat_roughness`) sits above the base and symmetrically attenuates the base layer by $(1 - S_{\text{coat}}(\mu_o))(1 - S_{\text{coat}}(\mu_i)) / (1 - S_{\text{coat,avg}})$ blended by `coat`, keeping total directional albedo `<= 1.01` at every viewing angle.
- **Sheen** (Conty & Kulla, 2017 Charlie NDF) and **transmission** (energy-conserving blend with diffuse for non-metals) are included as layered terms.

## Determinism

- All maps use `BTreeMap` and topological sorting uses deterministic lexicographical tie-breaking (`BTreeSet`), never hash maps or thread scheduling.
- Permuting JSON keys in the input graph produces byte-identical WGSL from `material.compile`.
- CPU evaluation uses `libm` math functions so results are reproducible across platforms.

## Limits and errors

| Limit | Value | Error code |
|---|---|---|
| Nodes per graph or per function | `256` | `material.limit_exceeded` |
| Function call depth | `8` | `material.limit_exceeded` |

| Condition | Error code | Path |
|---|---|---|
| Cycle in node dependencies, function calls, or instance parents | `material.graph_cycle` | `/nodes/<id>`, `/functions/<fn>`, or `/parent` |
| Incompatible input/output/parameter type | `material.type_mismatch` | `/nodes/<id>`, `/outputs/<channel>`, or `/params/<name>` |
| Unknown node type | `material.unknown_node` | `/nodes/<id>/type` or `/functions/<fn>/nodes/<id>/type` |
| Missing required input or reference to nonexistent node | `material.missing_input` | `/nodes/<id>/inputs/<slot>` or `/outputs/<channel>` |
| Instance overrides a parameter not declared by its parent | `material.unknown_parameter` | `/params/<name>` |
| Node count > 256 or function call depth > 8 | `material.limit_exceeded` | `/nodes`, `/functions/<fn>/nodes`, or `/nodes/<id>` |
| Material ID already exists (`create`/`instance`) | `material.exists` | `/id` |
| Material or parent ID does not exist | `material.not_found` | `/id` or `/parent` |

Failing calls exit with code `1` and leave the project revision unchanged.

## Non-goals (out of scope for 0.3-02)

- Subsurface scattering, hair, anisotropy
- Custom user-written WGSL nodes
- Displacement and tessellation
- Decals
- Texture nodes (added in `0.3-03`)
