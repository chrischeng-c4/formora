# Materials and Rendering

Materials use deterministic PBR properties and JSON node graphs. Textures are content-addressed assets supporting procedural generation and image imports. Rendering runs offscreen with a CPU rasterizer fallback when no GPU adapter is present.

## Core Operations

- **Materials**: `material.set`, `material.create`, `material.set_graph`, `material.instance`, `material.compile`, `material.evaluate`
- **Textures**: `texture.generate`, `texture.import`, `texture.info`, `texture.sample`
- **Rendering**: `render.info`, `render.settings`, `render.image`, `render.contact_sheet`

## Example: Material, Procedural Texture, and Contact Sheet

```bash
formora project init --project lookdev.formora
formora ops run scene.create --project lookdev.formora --input '{"id":"floor","kind":"plane","size":[6,6]}'
formora ops run scene.create --project lookdev.formora --input '{"id":"box","kind":"cube","size":[1,1,1],"translation":[0,0,0.5]}'
formora ops run material.set --project lookdev.formora --input '{"base_color":[0.75,0.22,0.16,1.0],"id":"clay","metallic":0.0,"roughness":0.8}'
formora ops run texture.generate --project lookdev.formora --input '{"id":"noise_albedo","scale":6.0,"seed":42,"size":[64,64],"type":"noise"}'
formora ops run texture.info --project lookdev.formora --input '{"id":"noise_albedo"}'
formora ops run texture.sample --project lookdev.formora --input '{"id":"noise_albedo","uv":[0.5,0.5]}'
formora ops run render.image --project lookdev.formora --input '{"engine":"cpu","height":256,"output":"front.png","view":"front","width":256}'
formora ops run render.contact_sheet --project lookdev.formora --input '{"cell_size":128,"engine":"cpu","output":"sheet.png","views":["front","right","top","iso"]}'
```

## Notes

- Use `engine: "cpu"` for deterministic CI checks without a graphics adapter.
- Use `render.info` to inspect GPU adapters and device limits on the current host.
- See [getting-started.md](getting-started.md) for basic scene setup and [performance.md](performance.md) for texture byte budgets.
