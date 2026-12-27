# Headless CI and software GPU

This page defines the contract for `system.info`, adapter selection in `render.info` and GPU rendering, `FORMORA_REQUIRE_GPU`, and the three-platform headless delivery workflow (`.github/workflows/headless-delivery.yml`).

## Operations

### `system.info`

Query operation that works without a project (`formora system info`).

Returns:

- `version`: crate version (`env!("CARGO_PKG_VERSION")`).
- `target`: compile-time Rust target triple matching the CI matrix (`x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-apple-darwin`, `x86_64-apple-darwin`).
- `cook_target`: matching `cook.build` target name (`linux-x86_64`, `windows-x86_64`, `macos-aarch64`, `macos-x86_64`), or `null` on unsupported hosts.
- `os`: operating system (`std::env::consts::OS`).
- `arch`: CPU architecture (`std::env::consts::ARCH`).
- `features`: sorted list of compiled Cargo features (subset of `["preview", "render"]`).
- `adapters`: non-empty list of available rendering backends. When compiled with `render`, all enumerated `wgpu` adapters are listed with `kind` set to `"hardware"` or `"software"`. Every build also includes the built-in deterministic `"cpu"` software rasterizer entry with `kind: "cpu_rasterizer"`, `backend: "Cpu"`, `device_type: "CpuRasterizer"`, and `is_software: true`.

### `render.info`

Query operation that works without a project (`formora render info [--adapter VALUE]`).

Keeps all existing fields (`adapters`, `default_engine`, `max_image_side`, `hdr_format`, `passes`) and adds:

- `requested_adapter`: resolved adapter selector string (from `--adapter`, else `FORMORA_ADAPTER`, else `"auto"`).
- `selected_adapter`: selected GPU adapter summary (`name`, `backend`, `device_type`, `is_software`, `driver`, `driver_info`), or `null` when `requested_adapter` is `"auto"` and no GPU adapter is available.
- `available_adapters`: sorted list of enumerated `wgpu` adapter names.

Each item in `adapters` also includes `is_software: bool`.

## Adapter selection

`render.info`, `render.image`, and `render.contact_sheet` accept optional `adapter` (`--adapter <value>`), falling back to the `FORMORA_ADAPTER` environment variable and finally `"auto"`. Unknown strings are accepted by the JSON schema and validated at runtime so an unavailable or unknown adapter always fails with error code `render.no_adapter` and exit code `1`.

| Selector | Behavior |
|---|---|
| `auto` (default) | Prefers hardware GPU adapters (`DiscreteGpu`, `IntegratedGpu`, `VirtualGpu`) and falls back to software `wgpu` adapters (`DeviceType::Cpu`, Mesa `lavapipe`, `llvmpipe`, `swiftshader`, D3D12 `WARP` / `Microsoft Basic Render Driver`). `render.image` / `render.contact_sheet` with `engine: auto` fall back to the CPU rasterizer if no `wgpu` adapter exists. |
| `software` | Selects only a software `wgpu` adapter. Fails with `render.no_adapter` (exit `1`) if none exists (for example on macOS Metal hosts without a software Vulkan ICD). |
| `hardware` | Selects only a non-software hardware `wgpu` adapter. Fails with `render.no_adapter` (exit `1`) if none exists. |
| `<name>` | Case-insensitive substring match against enumerated `wgpu` adapter names. Empty/whitespace strings or unmatched names fail with `render.no_adapter` (exit `1`). |

When `engine` is `auto` and a selector other than `auto` is requested (via `--adapter` or `FORMORA_ADAPTER`), Formora does not silently fall back to the CPU rasterizer: it returns `render.no_adapter` (exit `1`) if the requested GPU adapter cannot be acquired. When `engine` is `cpu`, `FORMORA_ADAPTER` is ignored unless `--adapter` is explicitly supplied, in which case an invalid or unavailable adapter still fails with `render.no_adapter` (exit `1`).

Internal GPU adapter acquisition (`UnifiedRenderer`, `PbrGpuRenderer`, `preview::Renderer`) honors `FORMORA_ADAPTER` using the same selector rules.

## `FORMORA_REQUIRE_GPU`

When `FORMORA_REQUIRE_GPU` is `"1"` (or `"true"`, case-insensitive), GPU tests must not skip when no adapter is available. They fail immediately with a message containing `render.no_adapter`, guaranteeing a skipped GPU test count of `0` in CI.

## Three-platform headless delivery workflow

`.github/workflows/headless-delivery.yml` keeps `.github/workflows/contracts.yml` (including `macos-15-intel`) unchanged and runs with Rust `1.85.0` and Python `3.12`:

| Runner | `target` | `cook_target` | Software/Hardware GPU | `FORMORA_ADAPTER` |
|---|---|---|---|---|
| `ubuntu-latest` | `x86_64-unknown-linux-gnu` | `linux-x86_64` | Mesa `lavapipe` (`mesa-vulkan-drivers`) | `software` |
| `windows-latest` | `x86_64-pc-windows-msvc` | `windows-x86_64` | D3D12 `WARP` | `software` |
| `macos-14` | `aarch64-apple-darwin` | `macos-aarch64` | Apple Silicon Metal | `hardware` |

Each matrix job:

1. Compiles with `--locked --all-features` (including `preview`, without opening a window).
2. Verifies `formora system info` (`target == matrix.target`, `len(adapters) >= 1`).
3. Verifies `formora render info` selects the platform adapter and that `--adapter nonexistent_gpu` exits `1` with `render.no_adapter`.
4. Runs `scripts/verify.sh` with `FORMORA_REQUIRE_GPU=1`.
5. Builds a deterministic project, renders a fixed-camera PNG with the platform GPU adapter, cooks with `--target linux-x86_64`, builds/verifies/runs a standalone package, and runs `scripts/accept.sh 0.9` when `acceptance/0.9/case.py` is present (failing on any non-zero exit).
6. Uploads `project.json`, `cooked/`, and `render.png` as `platform-<target>`.

The `compare` job downloads all three artifacts and runs `tools/compare_platforms.py`:

- All three `project.json` files must have identical SHA-256 digests.
- All three `cooked/` trees (relative POSIX `/` paths and file contents, including `manifest.json`) must have identical SHA-256 digests.
- Every pair of `render.png` images must share dimensions and have at most `1.0%` (`0.01`) of pixels where any channel differs by more than `8` (`|a - b| > 8`).
