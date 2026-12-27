//! End-to-end deterministic fuzzing and adversarial tests across all 6 target families (#207):
//! 1. Project folders (`project.json`, `history/`, `assets/<sha256>`)
//! 2. Operation requests (`ops run --input`, `batch.run`, MCP stdio JSON-RPC framing & tool calls)
//! 3. Node graphs (`procedural.set_graph`/`evaluate`, `material.set_graph`)
//! 4. Import formats (D25 model package, PNG decode, plus `io.import`/`usd.import`/`fbx.import`/`alembic.import`)
//! 5. Multiplayer UDP network packets (`FMNP` v1 decode, reassembly, CRC-valid mutated payloads)
//! 6. WASM modules (`formora-plugin` sandbox inspection/execution + `plugin.install`/`plugin.inspect`)
use formora_core::call::Options;
use formora_core::error::Code;
use formora_core::image::decode_rgba8_png;
use formora_core::operation::Registry;
use formora_core::project;
use formora_game::net::protocol::{
    HEADER_LEN, MAGIC, MAX_FRAGMENT_PAYLOAD, PacketKind, crc32_ieee, decode_datagram,
    encode_datagram,
};
use formora_plugin::sandbox;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn seed_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fuzz")
}

fn read_seed(name: &str) -> Vec<u8> {
    fs::read(seed_dir().join(name)).unwrap()
}

fn formora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_formora")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-untrusted-fuzz-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn mutate(&mut self, seed: &[u8]) -> Vec<u8> {
        let mut buf = seed.to_vec();
        let rounds = 1 + self.next_usize(3);
        for _ in 0..rounds {
            match self.next_usize(5) {
                0 if !buf.is_empty() => {
                    let i = self.next_usize(buf.len());
                    buf[i] ^= 1u8 << self.next_usize(8);
                }
                1 if !buf.is_empty() => {
                    const B: [u8; 7] = [0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF, b'"'];
                    let i = self.next_usize(buf.len());
                    buf[i] = B[self.next_usize(B.len())];
                }
                2 => {
                    let n = self.next_usize(buf.len().saturating_add(1));
                    buf.truncate(n);
                }
                3 => {
                    let extra = 1 + self.next_usize(32);
                    for _ in 0..extra {
                        if buf.len() < 16 * 1024 {
                            buf.push(self.next_u64() as u8);
                        }
                    }
                }
                _ if buf.len() >= 4 => {
                    const INTS: [u32; 5] = [0, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX];
                    let off = self.next_usize(buf.len() - 3);
                    buf[off..off + 4]
                        .copy_from_slice(&INTS[self.next_usize(INTS.len())].to_le_bytes());
                }
                _ => {}
            }
        }
        buf
    }
}

fn full_registry() -> Registry {
    let mut reg = Registry::new();
    formora_core::operations::register(&mut reg).unwrap();
    formora_mesh::operations::register(&mut reg).unwrap();
    formora_render::operations::register(&mut reg).unwrap();
    formora_anim::operations::register(&mut reg).unwrap();
    formora_physics::operations::register(&mut reg).unwrap();
    formora_game::operations::register(&mut reg).unwrap();
    formora_io::operations::register(&mut reg).unwrap();
    formora_plugin::operations::register(&mut reg).unwrap();
    reg
}

fn create_project(reg: &Registry, dir: &TempDir, name: &str) -> PathBuf {
    let p = dir.0.join(name);
    let _ = project::call(reg, "project.init", json!({}), Some(&p), Options::default()).unwrap();
    p
}

fn deep_nested_array(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 2 + 1);
    for _ in 0..depth {
        s.push('[');
    }
    s.push('0');
    for _ in 0..depth {
        s.push(']');
    }
    s
}

fn deep_nested_object(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 6 + 1);
    for _ in 0..depth {
        s.push_str("{\"a\":");
    }
    s.push('0');
    for _ in 0..depth {
        s.push('}');
    }
    s
}

fn run_cli(args: &[&str], stdin_bytes: &[u8]) -> std::process::Output {
    let mut child = Command::new(formora_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn formora binary");
    child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
    child.wait_with_output().expect("wait formora binary")
}

// ---- Target 1: Project folders ----

#[test]
fn fuzz_project_folder_document_history_and_assets() {
    let dir = TempDir::new("proj");
    let reg = full_registry();
    let base = create_project(&reg, &dir, "base.formora");
    // Add one edit so history/ has a step file and mesh_assets is exercised.
    let _ = project::call(
        &reg,
        "mesh.primitive_cube",
        json!({"mesh": "cube"}),
        Some(&base),
        Options::default(),
    )
    .unwrap();
    let base_doc = fs::read(base.join("project.json")).unwrap();
    let mut rng = SplitMix64(0x0207_0001_0000_0001);

    // Mutate project.json 250 times
    for iter in 0..250usize {
        let p = dir.0.join(format!("p_{}.formora", iter % 4));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("assets")).unwrap();
        fs::create_dir_all(p.join("history")).unwrap();
        let mutated = if iter == 0 {
            Vec::new()
        } else {
            rng.mutate(&base_doc)
        };
        fs::write(p.join("project.json"), &mutated).unwrap();
        let _ = project::call(
            &reg,
            "project.info",
            json!({}),
            Some(&p),
            Options::default(),
        );
        let _ = project::call(
            &reg,
            "scene.diagnose",
            json!({}),
            Some(&p),
            Options::default(),
        );
    }

    // Mutate assets/<sha256> and history/ blobs
    if let Ok(entries) = fs::read_dir(base.join("assets")) {
        for entry in entries.flatten().take(4) {
            let path = entry.path();
            let orig = fs::read(&path).unwrap();
            for _ in 0..20 {
                fs::write(&path, rng.mutate(&orig)).unwrap();
                let _ = project::call(
                    &reg,
                    "scene.diagnose",
                    json!({}),
                    Some(&base),
                    Options::default(),
                );
            }
            fs::write(&path, &orig).unwrap();
        }
    }
    if let Ok(entries) = fs::read_dir(base.join("history")) {
        for entry in entries.flatten().take(4) {
            let path = entry.path();
            if path.is_file() {
                let orig = fs::read(&path).unwrap();
                for _ in 0..20 {
                    fs::write(&path, rng.mutate(&orig)).unwrap();
                    let _ = project::call(
                        &reg,
                        "project.undo",
                        json!({}),
                        Some(&base),
                        Options {
                            dry_run: true,
                            ..Options::default()
                        },
                    );
                }
                fs::write(&path, &orig).unwrap();
            }
        }
    }

    // Deeply nested JSON in project.json fails cleanly without stack overflow.
    let deep_dir = dir.0.join("deep.formora");
    fs::create_dir_all(&deep_dir).unwrap();
    for depth in [200usize, 1000, 5000] {
        for payload in [deep_nested_array(depth), deep_nested_object(depth)] {
            fs::write(deep_dir.join("project.json"), payload.as_bytes()).unwrap();
            let err = project::call(
                &reg,
                "project.info",
                json!({}),
                Some(&deep_dir),
                Options::default(),
            )
            .unwrap_err();
            assert_eq!(err.code, Code::ProjectCorrupt);
        }
    }
}

// ---- Target 2: Operation requests & MCP framing ----

#[test]
fn fuzz_operation_requests_and_mcp_framing() {
    let dir = TempDir::new("ops");
    let reg = full_registry();
    let proj = create_project(&reg, &dir, "proj.formora");
    let op_names: Vec<String> = reg.iter().map(|o| o.name().to_owned()).collect();
    let mut rng = SplitMix64(0x0207_0002_0000_0002);

    // 250 mutated in-process operation calls (always dry-run).
    let sample_inputs: Vec<Value> = vec![
        json!({}),
        json!({"id": "x", "size": 1e308}),
        json!({"id": "\0bad", "width": -1}),
        json!({"operations": [{"operation": "batch.run", "input": {"operations": []}}]}),
        json!({"count": 999999999u64}),
        json!({"graph": {"version": 999, "nodes": [], "links": []}}),
    ];
    for i in 0..250usize {
        let name = &op_names[rng.next_usize(op_names.len())];
        let input = if i % 4 == 0 {
            json!({"__unknown": rng.next_u64(), "n": i64::MIN})
        } else {
            sample_inputs[rng.next_usize(sample_inputs.len())].clone()
        };
        let _ = project::call(
            &reg,
            name,
            input,
            Some(&proj),
            Options {
                dry_run: true,
                ..Options::default()
            },
        );
    }

    // Deeply nested JSON through real CLI binary (`ops run --input -` and `batch --input -`).
    for depth in [200usize, 1000, 5000] {
        let payload = deep_nested_array(depth);
        let out = run_cli(
            &[
                "ops",
                "run",
                "scene.diagnose",
                "--project",
                proj.to_str().unwrap(),
                "--input",
                "-",
            ],
            payload.as_bytes(),
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).expect("JSON error envelope");
        assert_eq!(v["ok"], false);

        let batch_out = run_cli(
            &["batch", "--project", proj.to_str().unwrap(), "--input", "-"],
            deep_nested_object(depth).as_bytes(),
        );
        assert_eq!(batch_out.status.code(), Some(1));
        let bv: Value = serde_json::from_slice(&batch_out.stdout).expect("JSON error envelope");
        assert_eq!(bv["ok"], false);
    }

    // MCP stdio JSON-RPC framing & tool calls: mutated lines + deep JSON nesting.
    let mcp_seed = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"ops_search\",\"arguments\":{\"query\":\"cube\"}}}";
    let mut mcp_stream = Vec::new();
    for _ in 0..120 {
        let mut line = rng.mutate(mcp_seed);
        line.retain(|&b| b != b'\n' && b != b'\r');
        mcp_stream.extend_from_slice(&line);
        mcp_stream.push(b'\n');
    }
    // Deep nested JSON-RPC request
    mcp_stream.extend_from_slice(deep_nested_object(400).as_bytes());
    mcp_stream.push(b'\n');
    // Oversized Content-Length header
    mcp_stream.extend_from_slice(b"Content-Length: 999999999999\r\n\r\n");

    let mcp_out = run_cli(&["mcp", "--project", proj.to_str().unwrap()], &mcp_stream);
    // Must exit cleanly (no SIGABRT/SIGSEGV/panic code 101).
    assert_ne!(
        mcp_out.status.code(),
        Some(101),
        "MCP panicked: {}",
        String::from_utf8_lossy(&mcp_out.stderr)
    );
}

// ---- Target 3: Procedural & material node graphs ----

#[test]
fn fuzz_procedural_and_material_node_graphs() {
    let dir = TempDir::new("graphs");
    let reg = full_registry();
    let proj = create_project(&reg, &dir, "proj.formora");
    let mut rng = SplitMix64(0x0207_0003_0000_0003);

    let proc_seed = json!({
        "graph": "g",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "grid", "type": "grid", "inputs": { "size_x": 2.0, "size_y": 2.0, "vertices_x": 2, "vertices_y": 2 } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "grid", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    });
    // Ensure seed itself is valid and evaluates cleanly.
    project::call(
        &reg,
        "procedural.set_graph",
        proc_seed.clone(),
        Some(&proj),
        Options::default(),
    )
    .expect("procedural seed must be valid");
    project::call(
        &reg,
        "procedural.evaluate",
        json!({"graph": "g"}),
        Some(&proj),
        Options::default(),
    )
    .expect("procedural seed must evaluate");

    let proc_bytes = serde_json::to_vec(&proc_seed).unwrap();
    for _ in 0..250 {
        let m = rng.mutate(&proc_bytes);
        if let Ok(v) = serde_json::from_slice::<Value>(&m) {
            let res = project::call(
                &reg,
                "procedural.set_graph",
                v,
                Some(&proj),
                Options {
                    dry_run: true,
                    ..Options::default()
                },
            );
            if let Err(err) = res {
                assert_ne!(err.code, Code::OpNotFound);
            }
        }
    }
    // Adversarial huge repeat count and cycle
    let huge_rep = project::call(
        &reg,
        "procedural.set_graph",
        json!({
            "graph": "big",
            "version": 1,
            "nodes": [
                {"id": "c", "type": "cube", "inputs": {}},
                {"id": "r", "type": "repeat", "inputs": {"iterations": u64::MAX}}
            ],
            "links": [{"from_node": "c", "from_socket": "geometry", "to_node": "r", "to_socket": "geometry"}]
        }),
        Some(&proj),
        Options::default(),
    );
    assert!(huge_rep.is_err());

    // Create material "m" first so material.set_graph exercises graph validation and compilation.
    project::call(
        &reg,
        "material.create",
        json!({"id": "m", "model": "layered"}),
        Some(&proj),
        Options::default(),
    )
    .expect("create material seed");

    let mat_seed = json!({
        "id": "m",
        "nodes": {
            "base": {"type": "constant", "params": {"value": [0.2, 0.5, 0.8]}},
            "rough": {"type": "constant", "params": {"value": 0.4}}
        },
        "outputs": {"base_color": "base", "roughness": "rough"}
    });
    project::call(
        &reg,
        "material.set_graph",
        mat_seed.clone(),
        Some(&proj),
        Options::default(),
    )
    .expect("material seed must be valid");
    project::call(
        &reg,
        "material.compile",
        json!({"id": "m"}),
        Some(&proj),
        Options::default(),
    )
    .expect("material seed must compile");

    let mat_bytes = serde_json::to_vec(&mat_seed).unwrap();
    for _ in 0..250 {
        let m = rng.mutate(&mat_bytes);
        if let Ok(v) = serde_json::from_slice::<Value>(&m) {
            let res = project::call(
                &reg,
                "material.set_graph",
                v,
                Some(&proj),
                Options {
                    dry_run: true,
                    ..Options::default()
                },
            );
            if let Err(err) = res {
                assert_ne!(err.code, Code::OpNotFound);
            }
        }
    }
    // Adversarial huge array parameter in material graph
    let big_arr: Vec<f64> = (0..1024).map(|i| i as f64).collect();
    let mat_err = project::call(
        &reg,
        "material.set_graph",
        json!({
            "id": "m",
            "nodes": {
                "base": {"type": "constant", "params": {"value": big_arr}}
            },
            "outputs": {"base_color": "base"}
        }),
        Some(&proj),
        Options::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            mat_err.code,
            Code::MaterialTypeMismatch | Code::InputInvalid
        ),
        "unexpected material error: {mat_err:?}"
    );
}

#[test]
fn regression_material_param_array_length_checked_before_alloc() {
    let huge_bad: Vec<&str> = vec!["x"; 1000];
    let err = formora_core::material_graph::ParamValue::from_json(&json!(huge_bad), "/value")
        .unwrap_err();
    assert_eq!(err.code, Code::MaterialTypeMismatch);
    assert!(
        err.message.contains("array of length 1000"),
        "expected length check before inspecting/allocating vector, got: {}",
        err.message
    );
}

// ---- Target 4: D25 model package & PNG image bombs ----

#[test]
fn fuzz_d25_model_package_and_png_decoder() {
    let dir = TempDir::new("pkg-png");
    let reg = full_registry();
    let mut rng = SplitMix64(0x0207_0004_0000_0004);

    // D25 model package mutations
    let model_seed = read_seed("model_package.json");
    let manifest_bytes = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/model/manifest.json"),
    )
    .unwrap();
    for iter in 0..200usize {
        let p = dir.write(
            "m.scene.json",
            &if iter == 0 {
                Vec::new()
            } else {
                rng.mutate(&model_seed)
            },
        );
        let _ = project::call(
            &reg,
            "model_package.import",
            json!({"scene": p.to_str().unwrap()}),
            None,
            Options::default(),
        );
        let _ = dir.write("manifest.json", &manifest_bytes);
    }

    // PNG decoding mutations
    let png_seed = read_seed("pixel.png");
    assert!(decode_rgba8_png(&png_seed, "/file").is_ok());
    for iter in 0..300usize {
        let data = if iter == 0 {
            Vec::new()
        } else {
            rng.mutate(&png_seed)
        };
        let _ = decode_rgba8_png(&data, "/file");
    }

    // Crafted PNG IHDR declaring huge dimensions (u32::MAX x u32::MAX and 8193 x 1)
    for (w, h) in [(u32::MAX, u32::MAX), (100_000, 100_000), (8193, 1), (0, 1)] {
        let mut ihdr_data = Vec::new();
        ihdr_data.extend_from_slice(&w.to_be_bytes());
        ihdr_data.extend_from_slice(&h.to_be_bytes());
        ihdr_data.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = crc32_ieee(b"IHDR", &ihdr_data);
        let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        png.extend_from_slice(&(ihdr_data.len() as u32).to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&ihdr_data);
        png.extend_from_slice(&crc.to_be_bytes());
        let err = decode_rgba8_png(&png, "/file").unwrap_err();
        assert!(
            matches!(
                err.code,
                Code::PaintInvalidValue | Code::PaintLimitExceeded | Code::ImageInvalid
            ),
            "unexpected PNG error for {w}x{h}: {:?}",
            err.code
        );
    }
}

// ---- Target 5: Multiplayer UDP packets ----

#[test]
fn fuzz_multiplayer_udp_packets() {
    let mut rng = SplitMix64(0x0207_0005_0000_0005);
    let seed = encode_datagram(1, PacketKind::Input, 0, 1, 7, 1, b"{\"tick\":1}").unwrap();
    assert!(decode_datagram(&seed).is_ok());

    for iter in 0..500usize {
        let pkt = match iter % 4 {
            0 => rng.mutate(&seed),
            1 => {
                // Valid magic & length & CRC, mutated header fields
                let len = rng.next_usize(MAX_FRAGMENT_PAYLOAD.min(128));
                let mut p = Vec::with_capacity(HEADER_LEN + len);
                p.extend_from_slice(&MAGIC);
                p.extend_from_slice(&(rng.next_u64() as u32).to_le_bytes());
                p.push((rng.next_u64() as u8) % 16);
                p.extend_from_slice(&(rng.next_u64() as u16).to_le_bytes());
                p.extend_from_slice(&(rng.next_u64() as u16).to_le_bytes());
                p.extend_from_slice(&(rng.next_u64() as u32).to_le_bytes());
                p.extend_from_slice(&(len as u16).to_le_bytes());
                p.push(rng.next_u64() as u8);
                let body: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
                let crc = crc32_ieee(&p[..20], &body);
                p.extend_from_slice(&crc.to_le_bytes());
                p.extend_from_slice(&body);
                p
            }
            2 => Vec::new(),
            _ => (0..(rng.next_usize(1400)))
                .map(|_| rng.next_u64() as u8)
                .collect(),
        };
        let _ = decode_datagram(&pkt);
    }

    // Exercise the crate's own deterministic fuzz helper as well.
    let _ = formora_game::net::fuzz_packet_decoder(0x0207_CAFE, 500);
}

// ---- Target 6: WASM modules (plugins + sandbox traps/limits) ----

#[test]
fn fuzz_wasm_plugin_modules_and_limits() {
    let start = Instant::now();
    let mini = read_seed("mini_plugin.wasm");
    let stairs = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/plugins/stairs.wasm"),
    )
    .unwrap();
    assert!(sandbox::inspect_module_bytes(&mini).is_ok());

    let mut rng = SplitMix64(0x0207_0006_0000_0006);
    for seed in [&mini, &stairs] {
        for iter in 0..250usize {
            let m = if iter == 0 {
                Vec::new()
            } else {
                rng.mutate(seed)
            };
            let _ = sandbox::inspect_module_bytes(&m);
        }
    }

    // Crafted WASM declaring oversized memory pages (> 4096 pages = 256 MiB)
    let oversized_mem = wat::parse_str(
        r#"(module
            (memory (export "memory") 4097)
            (func (export "alloc") (param i32) (result i32) (i32.const 0))
            (func (export "run") (param i32 i32) (result i64) (i64.const 0))
        )"#,
    )
    .unwrap();
    let err = sandbox::inspect_module_bytes(&oversized_mem).unwrap_err();
    assert_eq!(err.code, Code::PluginMemoryLimit);

    // Forbidden host import
    let bad_import = wat::parse_str(
        r#"(module
            (import "env" "read_file" (func))
            (memory (export "memory") 1)
            (func (export "alloc") (param i32) (result i32) (i32.const 0))
            (func (export "run") (param i32 i32) (result i64) (i64.const 0))
        )"#,
    )
    .unwrap();
    let err = sandbox::inspect_module_bytes(&bad_import).unwrap_err();
    assert_eq!(err.code, Code::PluginForbiddenImport);

    // Trap during execution
    let trap_wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "alloc") (param i32) (result i32) (i32.const 0))
            (func (export "run") (param i32 i32) (result i64) (unreachable))
        )"#,
    )
    .unwrap();
    let err = sandbox::execute(
        "fuzz",
        "trap",
        &trap_wasm,
        &json!({}),
        0,
        &json!({}),
        &json!({}),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::PluginTrap);

    // Fuel bomb during execution
    let fuel_bomb = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "alloc") (param i32) (result i32) (i32.const 0))
            (func (export "run") (param i32 i32) (result i64)
                (loop $l (br $l))
                (i64.const 0))
        )"#,
    )
    .unwrap();
    let err = sandbox::execute(
        "fuzz",
        "fuel",
        &fuel_bomb,
        &json!({}),
        0,
        &json!({}),
        &json!({}),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::PluginFuelExhausted);

    assert!(
        start.elapsed() < Duration::from_secs(120),
        "wasm fuzz exceeded budget: {:?}",
        start.elapsed()
    );
}
