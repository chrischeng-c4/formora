# Fuzzing and adversarial testing

Formora treats all external files, CLI/MCP requests, node graphs, network datagrams, and WebAssembly modules as untrusted input.
Issue #207 adds **no new operations**; it defines the deterministic fuzzing harness, compact seed corpus, resource bounds, and regression reproducers run in CI.

## Goals and invariants

Every target must satisfy the following invariants under malformed, truncated, oversized, deeply nested, or mutated input:

1. **No panics or unwinding.** Parsers, validators, evaluators, decoders, and sandboxed runners return explicit errors with stable error codes instead of panicking on integer overflow, slice indexing, UTF-8 boundaries, or `unwrap()`.
2. **Bounded memory.** Declared counts, dimensions, string lengths, compressed payload sizes, and nesting depths are validated **before** allocating buffers (`Vec::with_capacity`, image buffers, zlib/ZIP expansion, WASM linear memory).
3. **Bounded time.** Every CI fuzz target runs a fixed, deterministic mutation count with explicit iteration, fuel, frame, and packet limits.
4. **Determinism.** Mutation sequences use a fixed-seed `SplitMix64` PRNG and ordered collections (`BTreeMap`/`BTreeSet`). No external fuzzing crates or `unsafe` code are used.

## Target families

| Family | Entry points covered | Primary error codes expected on bad input |
|---|---|---|
| Project folders | `project.json`, `history/` journal steps, `assets/<sha256>` blobs, `project.info`, `project.open`, `scene.diagnose` | `project.corrupt`, `project.not_found`, `project.io`, `scene.invalid`, `limit.exceeded` |
| Operation requests | `ops run --input`, `batch.run`, MCP stdio JSON-RPC framing & tool calls (`ops_search`, `ops_describe`, `ops_run`, `ops_batch`, `project_query`, `render`) | `input.invalid`, `input.unknown_field`, `op.not_found`, `limit.exceeded`, JSON-RPC `-32700`/`-32600`/`-32602` |
| Node graphs | `procedural.set_graph` / `procedural.evaluate` and `material.set_graph` (cycles, unknown nodes, bad links, non-finite values, deep nesting, huge repeat counts) | `procedural.invalid_graph`, `procedural.cycle`, `procedural.unknown_node`, `procedural.type_mismatch`, `procedural.limit_exceeded`, `material.invalid_graph`, `material.cycle`, `material.type_mismatch`, `input.invalid` |
| Import formats | `io.import`, `io.inspect`, `model_package.import`, `usd.import`, `usd.inspect`, `fbx.import`, `alembic.import`, PNG decoding (`formora_core::image::decode_rgba8_png`) | `io.invalid_file`, `io.unsupported`, `io.limit_exceeded`, `model.invalid_package`, `model.unsupported_schema`, `usd.parse_error`, `usd.unsafe_path`, `usd.unsupported_format`, `fbx.parse_error`, `fbx.unsupported_format`, `alembic.parse_error`, `alembic.unsupported_format`, `paint.invalid_value`, `paint.limit_exceeded`, `limit.exceeded` |
| Multiplayer UDP packets | `formora_game::net::protocol::decode_datagram`, reassembly buffer, server/client packet handling (`FMNP` v1, 24-byte header, IEEE CRC-32, fragmentation) | `DropReason::*` (zero panics, dropped silently with counters) |
| WASM modules | `formora_plugin::sandbox::inspect_module_bytes` / `plugin.install` / `plugin.inspect` / runtime execution (forbidden imports, oversized memory pages, missing ABI exports, traps, fuel bombs, huge outputs) | `plugin.invalid_module`, `plugin.forbidden_import`, `plugin.memory_limit`, `plugin.too_large`, `plugin.trap`, `plugin.fuel_exhausted`, `plugin.output_limit`, `plugin.invalid_manifest` |

## Coordinate units, axes, and limits

All format parsers inherit Formora's canonical conventions (metres, right-handed, Z-up, radians in files, `f64` authoring data). Key hard limits enforced before allocation:

- `project.json`: `MAX_DOCUMENT_BYTES` (64 MiB); asset blobs: `MAX_ASSET_BYTES` (1 GiB).
- Interchange files (`formora-io`): `MAX_FILE_BYTES` (512 MiB), `MAX_JSON_BYTES` (256 MiB), `MAX_NODE_DEPTH` (1024).
- Mesh topology: `MAX_VERTICES`, `MAX_FACES`, `MAX_FACE_CORNERS` (1024).
- USD: `MAX_DEPTH` (64 prim levels), `MAX_VALUE_DEPTH` (64 inline tuple/array/dict levels), `MAX_VERTICES` (2,000,000), USDZ `MAX_INPUT_BYTES` (256 MiB), `MAX_EXPANDED_BYTES` (1 GiB), `MAX_ENTRIES` (65,535).
- FBX: `MAX_NODES` (2,000,000), `MAX_ARRAY_BYTES` (256 MiB), `MAX_ARRAY_ELEMENTS` (32,000,000), `MAX_NODE_DEPTH` (1024).
- Alembic (Ogawa): `MAX_OGAWA_OBJECTS` (100,000), `MAX_NODE_DEPTH` (1024), `MAX_CACHE_FRAMES`, `MAX_CACHE_VERTICES`.
- Images (PNG): `MAX_IMAGE_DIM` (`1..=8192` px per side).
- MCP stdio messages: `MAX_MESSAGE` (16 MiB), `MAX_MCP_RENDER_SIDE` (2048 px), `MAX_MCP_PNG_BYTES` (8 MiB).
- Network (`FMNP` v1): `MAX_UDP_PAYLOAD_BYTES` (1200 bytes), `HEADER_LEN` (24 bytes), `MAX_SNAPSHOT_FRAGMENTS` (256), `MAX_REASSEMBLY_PENDING` (16).
- WASM plugins: `MAX_PLUGIN_WASM_BYTES` (16 MiB), `MAX_PLUGIN_MEMORY_BYTES` (256 MiB / 4096 pages), `MAX_PLUGIN_FUEL` (1,000,000,000), `MAX_PLUGIN_OUTPUT_BYTES` (16 MiB), `MAX_PLUGIN_OPERATIONS` (1000).
- JSON nesting: `serde_json` enforces recursion depth `128` across `project.json`, `ops run --input`, `batch.run`, `.gltf`, and MCP framing, returning a parse error rather than overflowing the call stack.

## Deterministic PRNG and mutation operators

The harness uses a pure safe-Rust `SplitMix64` PRNG initialized from an explicit `u64` seed (no OS entropy, no thread-scheduling dependencies). Each mutation picks one or more of the following operators:

1. **Bit flip**: flip 1..=8 random bits at random byte offsets.
2. **Byte flip / overwrite**: replace 1..=4 bytes with random bytes or interesting byte values (`0x00`, `0x01`, `0x7F`, `0x80`, `0xFE`, `0xFF`).
3. **Truncation**: slice the input at a random offset `0..len` (including `0`, header boundary, and `len - 1`).
4. **Extension / splice**: append random bytes or duplicate/splice slices from the seed corpus (capped at `<= 64 KiB` per case).
5. **Boundary integer injection**: overwrite 4-byte or 8-byte little-endian windows with `0`, `1`, `-1`, `i32::MIN`, `i32::MAX`, `i64::MIN`, `u32::MAX`, or `u64::MAX`.
6. **Non-finite float injection**: overwrite 4-byte or 8-byte windows with `NaN`, `+Inf`, `-Inf`, or `-0.0`, and inject `NaN`/`Infinity`/`-Infinity` tokens into text/JSON formats.
7. **Deep nesting**: construct `200` to `10,000` levels of `[[[...]]]`, `{"a":{"a":...}}`, or nested USDA `def Xform` blocks.
8. **Oversized header length injection**: craft minimal headers declaring `u32::MAX`, `u64::MAX`, or `>= 1 GiB` element counts, chunk lengths, central-directory uncompressed sizes, zlib array lengths, Ogawa stream lengths, or PNG `IHDR` dimensions.

## Per-case time and memory bounds in CI

- Default CI run: fixed iteration count (`250`–`500` mutated cases per target) inside `cargo test` in debug mode (so integer overflow checks and bounds assertions are active).
- Total suite budget: `< 30 s` wall clock, with per-case payloads capped well below memory limits (typically `<= 64 KiB` for mutated blobs and `<= 256 KiB` for crafted nesting inputs).
- Any crash, debug overflow, hang, or unchecked allocation discovered is minimized to a standalone reproducer before fixing the production code.

## Seed corpus layout (`tests/fixtures/fuzz/`)

All seed files are compact (`< 4 KiB` each), deterministic, and generated with no bulk binary data in git:

| Seed file | Format |
|---|---|
| `cube.gltf` | glTF 2.0 JSON (embedded data URI buffer) |
| `triangle.glb` | Binary glTF 2.0 (`.glb`) |
| `triangle.obj` | Wavefront OBJ (quad/triangle) |
| `simple.mtl` | Wavefront MTL companion material |
| `triangle_ascii.stl` | ASCII STL |
| `triangle_bin.stl` | Binary little-endian STL |
| `triangle_ascii.ply` | ASCII PLY |
| `triangle_bin.ply` | Binary little-endian PLY |
| `model_package.json` | D25 static model package scene document |
| `cube.usda` | OpenUSD ASCII (`.usda`) |
| `cube.usdz` | Uncompressed 64-byte-aligned `.usdz` archive |
| `mini_74.fbx` | Binary FBX 7.4 (with compressed array property) |
| `mini_75.fbx` | Binary FBX 7.5 (64-bit node offsets) |
| `mini.abc` | Ogawa Alembic (`.abc`) |
| `pixel.png` | Minimal 1×1 RGBA8 PNG |
| `mini_plugin.wasm` | Minimal ABI v1 WASM module |

## Test suites and regression reproducers

- `crates/formora-io/tests/import_fuzz.rs`: exercises every import format parser directly with the seed corpus, deterministic mutations, oversized header bombs, and deep `.gltf`/`.usda` nesting.
- `crates/formora/tests/untrusted_fuzz.rs`: exercises all 6 target families end-to-end (project folders, CLI/batch/MCP requests, procedural & material node graphs, import operations, UDP `FMNP` packets, and WASM plugins) plus deeply nested JSON and regression tests.

Regression reproducers for any bug discovered during fuzzing live under `tests/fixtures/fuzz/regressions/` (or inline minimal byte constants in the test file when `< 128` bytes), and each fix is preceded by a failing regression test commit.

Current regression reproducers:

- `regression_usdz_eocd_entry_count_exceeds_cd_size` (`crates/formora-io/tests/import_fuzz.rs`): 22-byte EOCD declaring `65,535` entries with `cd_size = 0` previously called `Vec::with_capacity(65_535)` before checking central directory size. Fixed in `crates/formora-io/src/usd/usdz.rs`.
- `regression_material_param_array_length_checked_before_alloc` (`crates/formora/tests/untrusted_fuzz.rs`): `ParamValue::from_json` previously allocated `Vec::with_capacity(arr.len())` before rejecting arrays outside length `2..=4`. Fixed in `crates/formora-core/src/material_graph.rs` using a fixed `[f64; 4]` with upfront length validation.

### Reproducing locally

```sh
cargo test --locked -p formora-io --test import_fuzz
cargo test --locked -p formora --test untrusted_fuzz
```

Every test executes identically on every run because the PRNG seeds are constants in source.
