//! Integration tests for issue #165 (`0.4-07`): glTF 2.0 skin/morph/animation import & export,
//! untrusted-input hardening, deterministic binary export, and `anim.gait_generate`.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formora-gltf-anim-gait-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn formora() -> Command {
    Command::new(env!("CARGO_BIN_EXE_formora"))
}

fn run_raw(args: &[&str]) -> Output {
    formora().args(args).output().expect("formora runs")
}

fn run_json(args: &[&str]) -> (i32, Value, String) {
    let out = run_raw(args);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(out.stderr).expect("utf8 stderr");
    let val: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON stdout (exit {code}): {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    (code, val, stderr)
}

fn ops_run(project: &Path, op: &str, input: &Value) -> (i32, Value) {
    let p = project.to_str().unwrap();
    let raw = input.to_string();
    let (code, val, _) = run_json(&["ops", "run", op, "--project", p, "--input", &raw]);
    (code, val)
}

fn init_project(dir: &Path, name: &str) -> PathBuf {
    let project = dir.join(name);
    let (code, val, stderr) =
        run_json(&["project", "init", "--project", project.to_str().unwrap()]);
    assert_eq!(code, 0, "project init failed: {val}\nstderr:{stderr}");
    project
}

fn pad4(buf: &mut Vec<u8>, byte: u8) {
    while buf.len() % 4 != 0 {
        buf.push(byte);
    }
}

fn pack_glb(doc: &Value, bin: &[u8]) -> Vec<u8> {
    let mut jb = serde_json::to_vec(doc).unwrap();
    pad4(&mut jb, b' ');
    let mut bb = bin.to_vec();
    pad4(&mut bb, 0);
    let bin_chunk = if bb.is_empty() { 0 } else { 8 + bb.len() };
    let total = 12 + 8 + jb.len() + bin_chunk;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(jb.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // "JSON"
    out.extend_from_slice(&jb);
    if !bb.is_empty() {
        out.extend_from_slice(&(bb.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // "BIN\0"
        out.extend_from_slice(&bb);
    }
    out
}

/// Independent minimal raw GLB reader (does not use `formora_io`) for AC4 verification.
struct RawGlb {
    json: Value,
    bin: Vec<u8>,
}

impl RawGlb {
    fn parse(bytes: &[u8]) -> Self {
        assert!(bytes.len() >= 12, "GLB shorter than header");
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            0x4654_6C67
        );
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2);
        let total = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        assert!(total <= bytes.len());
        let mut off = 12;
        let mut json = None;
        let mut bin = Vec::new();
        while off < total {
            let clen = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
            let ctype = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
            let data = &bytes[off + 8..off + 8 + clen];
            if ctype == 0x4E4F_534A {
                json = Some(serde_json::from_slice::<Value>(data).expect("valid GLB JSON"));
            } else if ctype == 0x004E_4942 {
                bin = data.to_vec();
            }
            off += 8 + clen;
        }
        Self {
            json: json.expect("JSON chunk present"),
            bin,
        }
    }

    fn accessor_f32_vec4(&self, idx: usize) -> Vec<[f32; 4]> {
        let acc = &self.json["accessors"][idx];
        assert_eq!(acc["componentType"].as_u64(), Some(5126));
        assert_eq!(acc["type"].as_str(), Some("VEC4"));
        let count = acc["count"].as_u64().unwrap() as usize;
        let bv = &self.json["bufferViews"][acc["bufferView"].as_u64().unwrap() as usize];
        let base = bv["byteOffset"].as_u64().unwrap_or(0) as usize
            + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
        let stride = bv["byteStride"].as_u64().unwrap_or(16) as usize;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let o = base + i * stride;
            let mut v = [0.0f32; 4];
            for (k, slot) in v.iter_mut().enumerate() {
                *slot = f32::from_le_bytes(self.bin[o + k * 4..o + k * 4 + 4].try_into().unwrap());
            }
            out.push(v);
        }
        out
    }
}

/// Clean-room minimal glTF 2.0 `SimpleSkin` fixture (2 joints, 1 skinned quad strip, 1 rotation animation).
fn build_simple_skin_glb() -> Vec<u8> {
    let mut bin = Vec::new();
    let push_bytes = |b: &mut Vec<u8>, data: &[u8]| -> (usize, usize) {
        pad4(b, 0);
        let off = b.len();
        b.extend_from_slice(data);
        (off, data.len())
    };

    // 4 vertices in Y-up (two stacked triangles forming a tall strip from y=0 to y=1).
    let positions: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
    ];
    let pos_bytes: Vec<u8> = positions
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let (pos_off, pos_len) = push_bytes(&mut bin, &pos_bytes);

    let indices: [u16; 6] = [0, 1, 2, 1, 3, 2];
    let idx_bytes: Vec<u8> = indices.iter().flat_map(|v| v.to_le_bytes()).collect();
    let (idx_off, idx_len) = push_bytes(&mut bin, &idx_bytes);

    let joints: [[u16; 4]; 4] = [[0, 0, 0, 0], [0, 0, 0, 0], [0, 1, 0, 0], [0, 1, 0, 0]];
    let j_bytes: Vec<u8> = joints
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let (j_off, j_len) = push_bytes(&mut bin, &j_bytes);

    let weights: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.5, 0.5, 0.0, 0.0],
        [0.5, 0.5, 0.0, 0.0],
    ];
    let w_bytes: Vec<u8> = weights
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let (w_off, w_len) = push_bytes(&mut bin, &w_bytes);

    // 2 inverse bind matrices (column-major): identity for joint 0, translate (0, -0.5, 0) for joint 1.
    let ibm: [[f32; 16]; 2] = [
        [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
        [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -0.5, 0.0, 1.0,
        ],
    ];
    let ibm_bytes: Vec<u8> = ibm.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
    let (ibm_off, ibm_len) = push_bytes(&mut bin, &ibm_bytes);

    // Animation times [0.0, 1.0] and Z-rotation [0, +45 deg] for joint 1.
    let times: [f32; 2] = [0.0, 1.0];
    let t_bytes: Vec<u8> = times.iter().flat_map(|v| v.to_le_bytes()).collect();
    let (t_off, t_len) = push_bytes(&mut bin, &t_bytes);

    let half = (45.0_f64.to_radians() * 0.5) as f32;
    let rots: [[f32; 4]; 2] = [[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, half.sin(), half.cos()]];
    let r_bytes: Vec<u8> = rots
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let (r_off, r_len) = push_bytes(&mut bin, &r_bytes);

    let doc = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0, 1]}],
        "nodes": [
            {"name": "skinned_mesh", "mesh": 0, "skin": 0},
            {"name": "bone_root", "children": [2]},
            {"name": "bone_tip", "translation": [0.0, 0.5, 0.0]}
        ],
        "skins": [{
            "name": "simple_skin",
            "inverseBindMatrices": 4,
            "joints": [1, 2]
        }],
        "meshes": [{
            "name": "strip",
            "primitives": [{
                "attributes": {
                    "POSITION": 0,
                    "JOINTS_0": 2,
                    "WEIGHTS_0": 3
                },
                "indices": 1
            }]
        }],
        "animations": [{
            "name": "bend",
            "samplers": [{
                "input": 5,
                "interpolation": "LINEAR",
                "output": 6
            }],
            "channels": [{
                "sampler": 0,
                "target": {"node": 2, "path": "rotation"}
            }]
        }],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962},
            {"buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963},
            {"buffer": 0, "byteOffset": j_off, "byteLength": j_len, "target": 34962},
            {"buffer": 0, "byteOffset": w_off, "byteLength": w_len, "target": 34962},
            {"buffer": 0, "byteOffset": ibm_off, "byteLength": ibm_len},
            {"buffer": 0, "byteOffset": t_off, "byteLength": t_len},
            {"buffer": 0, "byteOffset": r_off, "byteLength": r_len}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"},
            {"bufferView": 2, "componentType": 5123, "count": 4, "type": "VEC4"},
            {"bufferView": 3, "componentType": 5126, "count": 4, "type": "VEC4"},
            {"bufferView": 4, "componentType": 5126, "count": 2, "type": "MAT4"},
            {"bufferView": 5, "componentType": 5126, "count": 2, "type": "SCALAR", "min": [0.0], "max": [1.0]},
            {"bufferView": 6, "componentType": 5126, "count": 2, "type": "VEC4"}
        ]
    });
    pack_glb(&doc, &bin)
}

/// Clean-room minimal glTF 2.0 `SimpleMorph` fixture (1 triangle, 2 morph targets, 1 weight animation).
fn build_simple_morph_glb() -> Vec<u8> {
    let mut bin = Vec::new();
    let push_bytes = |b: &mut Vec<u8>, data: &[u8]| -> (usize, usize) {
        pad4(b, 0);
        let off = b.len();
        b.extend_from_slice(data);
        (off, data.len())
    };

    let pos: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let (pos_off, pos_len) = push_bytes(
        &mut bin,
        &pos.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );

    let d0: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.5, 0.0]];
    let (d0_off, d0_len) = push_bytes(
        &mut bin,
        &d0.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );

    let d1: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.25, 0.0, 0.0], [0.0, 0.0, 0.25]];
    let (d1_off, d1_len) = push_bytes(
        &mut bin,
        &d1.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );

    let times: [f32; 3] = [0.0, 0.5, 1.0];
    let (t_off, t_len) = push_bytes(
        &mut bin,
        &times
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );

    // 3 keyframes * 2 morph targets = 6 scalar weights.
    let weights: [f32; 6] = [0.0, 0.0, 0.5, 1.0, 1.0, 0.25];
    let (w_off, w_len) = push_bytes(
        &mut bin,
        &weights
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );

    let doc = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": "morph_tri", "mesh": 0}],
        "meshes": [{
            "name": "tri",
            "weights": [0.0, 0.0],
            "extras": {"targetNames": ["tall", "wide"]},
            "primitives": [{
                "attributes": {"POSITION": 0},
                "targets": [
                    {"POSITION": 1},
                    {"POSITION": 2}
                ]
            }]
        }],
        "animations": [{
            "name": "morph_anim",
            "samplers": [{
                "input": 3,
                "interpolation": "LINEAR",
                "output": 4
            }],
            "channels": [{
                "sampler": 0,
                "target": {"node": 0, "path": "weights"}
            }]
        }],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962},
            {"buffer": 0, "byteOffset": d0_off, "byteLength": d0_len},
            {"buffer": 0, "byteOffset": d1_off, "byteLength": d1_len},
            {"buffer": 0, "byteOffset": t_off, "byteLength": t_len},
            {"buffer": 0, "byteOffset": w_off, "byteLength": w_len}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 3, "componentType": 5126, "count": 3, "type": "SCALAR", "min": [0.0], "max": [1.0]},
            {"bufferView": 4, "componentType": 5126, "count": 6, "type": "SCALAR"}
        ]
    });
    pack_glb(&doc, &bin)
}

#[test]
fn ac1_import_simple_skin_and_simple_morph() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "imp.formora");

    let skin_path = dir.path().join("simple_skin.glb");
    std::fs::write(&skin_path, build_simple_skin_glb()).unwrap();
    let (code, val) = ops_run(
        &project,
        "io.import",
        &json!({"file": skin_path.to_str().unwrap()}),
    );
    assert_eq!(code, 0, "SimpleSkin import failed: {val}");
    let rigs = val["result"]["rigs"].as_array().expect("result.rigs");
    assert_eq!(rigs.len(), 1, "expected 1 rig: {val}");
    let actions = val["result"]["actions"].as_array().expect("result.actions");
    assert_eq!(actions.len(), 1, "expected 1 action: {val}");

    // Check joint count via rig.query
    let (qcode, qval) = ops_run(
        &project,
        "rig.query",
        &json!({"rig": rigs[0].as_str().unwrap(), "select": "bones"}),
    );
    assert_eq!(qcode, 0, "rig.query failed: {qval}");
    assert_eq!(qval["result"]["bones"].as_object().unwrap().len(), 2);

    // Check animation duration via anim.query
    let (acode, aval) = ops_run(
        &project,
        "anim.query",
        &json!({"action": actions[0].as_str().unwrap()}),
    );
    assert_eq!(acode, 0, "anim.query failed: {aval}");
    let end = aval["result"]["actions"][0]["end"].as_f64().unwrap();
    assert!((end - 1.0).abs() < 1e-6, "unexpected duration {end}");

    // Import SimpleMorph into a fresh project
    let mproj = init_project(dir.path(), "morph.formora");
    let morph_path = dir.path().join("simple_morph.glb");
    std::fs::write(&morph_path, build_simple_morph_glb()).unwrap();
    let (mcode, mval) = ops_run(
        &mproj,
        "io.import",
        &json!({"file": morph_path.to_str().unwrap()}),
    );
    assert_eq!(mcode, 0, "SimpleMorph import failed: {mval}");
    let meshes = mval["result"]["meshes"].as_array().unwrap();
    let mesh_id = meshes[0].as_str().unwrap();
    let mactions = mval["result"]["actions"].as_array().unwrap();
    let maction = mactions[0].as_str().unwrap();

    let (sqcode, sqval) = ops_run(&mproj, "shapekey.query", &json!({"mesh": mesh_id}));
    assert_eq!(sqcode, 0, "shapekey.query failed: {sqval}");
    assert_eq!(sqval["result"]["keys"].as_array().unwrap().len(), 2);

    // Sample morph weight at t = 0.5 -> tall=0.5, wide=1.0
    let (scode, sval) = ops_run(
        &mproj,
        "anim.sample",
        &json!({"action": maction, "time": 0.5}),
    );
    assert_eq!(scode, 0, "anim.sample failed: {sval}");
    let vals = sval["result"]["values"].as_object().unwrap();
    let tall_ptr = format!("/shape_keys/{mesh_id}/keys/tall/value");
    let wide_ptr = format!("/shape_keys/{mesh_id}/keys/wide/value");
    assert!((vals[&tall_ptr].as_f64().unwrap() - 0.5).abs() < 1e-5);
    assert!((vals[&wide_ptr].as_f64().unwrap() - 1.0).abs() < 1e-5);
}

#[test]
fn ac2_ac3_ac4_roundtrip_determinism_and_independent_reader() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "hero.formora");

    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template failed: {val}");
    let (code, val) = ops_run(
        &project,
        "rig.bind",
        &json!({"rig": "hero", "mesh": "body", "method": "linear"}),
    );
    assert_eq!(code, 0, "rig.bind failed: {val}");
    let (code, val) = ops_run(
        &project,
        "rig.weights_auto",
        &json!({"rig": "hero", "mesh": "body", "max_influences": 4}),
    );
    assert_eq!(code, 0, "rig.weights_auto failed: {val}");

    // Create two actions: walk and run
    let (code, val) = ops_run(
        &project,
        "anim.gait_generate",
        &json!({
            "rig": "hero",
            "action": "walk",
            "stride": 1.4,
            "duration": 1.0,
            "stance": 0.6,
            "lift": 0.12,
            "heel_pitch_degrees": 15.0,
            "toe_pitch_degrees": 25.0
        }),
    );
    assert_eq!(code, 0, "gait walk failed: {val}");
    let (code, val) = ops_run(
        &project,
        "anim.gait_generate",
        &json!({
            "rig": "hero",
            "action": "run",
            "stride": 2.0,
            "duration": 0.7,
            "stance": 0.4,
            "lift": 0.2,
            "heel_pitch_degrees": 10.0,
            "toe_pitch_degrees": 30.0
        }),
    );
    assert_eq!(code, 0, "gait run failed: {val}");

    // Export twice -> AC3 byte-identical
    let glb1 = dir.path().join("hero1.glb");
    let glb2 = dir.path().join("hero2.glb");
    for out in [&glb1, &glb2] {
        let (code, val, stderr) = run_json(&[
            "io",
            "export",
            "--project",
            project.to_str().unwrap(),
            "--ids",
            "body",
            "--actions",
            "walk,run",
            "--format",
            "glb",
            "--output",
            out.to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "export failed: {val}\nstderr:{stderr}");
    }
    let bytes1 = std::fs::read(&glb1).unwrap();
    let bytes2 = std::fs::read(&glb2).unwrap();
    assert_eq!(
        bytes1, bytes2,
        "AC3: exporting twice must be byte-identical"
    );

    // AC4: independent raw GLB reader checks skins=1, animations=2, weight sum error < 1e-5
    let raw = RawGlb::parse(&bytes1);
    assert_eq!(raw.json["skins"].as_array().unwrap().len(), 1);
    assert_eq!(raw.json["animations"].as_array().unwrap().len(), 2);
    let attrs = &raw.json["meshes"][0]["primitives"][0]["attributes"];
    let w0 = raw.accessor_f32_vec4(attrs["WEIGHTS_0"].as_u64().unwrap() as usize);
    let w1 = attrs
        .get("WEIGHTS_1")
        .and_then(Value::as_u64)
        .map(|i| raw.accessor_f32_vec4(i as usize));
    for i in 0..w0.len() {
        let mut sum: f64 = w0[i].iter().map(|v| f64::from(*v)).sum();
        if let Some(ref extra) = w1 {
            sum += extra[i].iter().map(|v| f64::from(*v)).sum::<f64>();
        }
        assert!(
            (sum - 1.0).abs() < 1e-5,
            "AC4: vertex {i} weight sum {sum} not within 1e-5 of 1.0"
        );
    }

    // AC2: import into fresh project and compare deformed vertex positions across 10 timestamps
    let fresh = init_project(dir.path(), "fresh.formora");
    let (code, val) = ops_run(
        &fresh,
        "io.import",
        &json!({"file": glb1.to_str().unwrap()}),
    );
    assert_eq!(code, 0, "re-import failed: {val}");
    let rig2 = val["result"]["rigs"][0].as_str().unwrap();
    let mesh2 = val["result"]["meshes"][0].as_str().unwrap();

    for k in 0..10 {
        let t = (k as f64) / 9.0;
        // Sample original rig pose from walk action & apply to rig.query
        let (_, s1) = ops_run(
            &project,
            "anim.sample",
            &json!({"action": "walk", "time": t}),
        );
        let (_, s2) = ops_run(&fresh, "anim.sample", &json!({"action": "walk", "time": t}));
        apply_sampled_pose(&project, "hero", &s1["result"]["values"]);
        apply_sampled_pose(&fresh, rig2, &s2["result"]["values"]);

        let (c1, q1) = ops_run(
            &project,
            "rig.query",
            &json!({"rig": "hero", "mesh": "body", "select": "vertices"}),
        );
        let (c2, q2) = ops_run(
            &fresh,
            "rig.query",
            &json!({"rig": rig2, "mesh": mesh2, "select": "vertices"}),
        );
        assert_eq!(c1, 0, "orig rig.query failed: {q1}");
        assert_eq!(c2, 0, "fresh rig.query failed: {q2}");
        let v1_map = q1["result"]["vertices"].as_object().unwrap();
        let v2_map = q2["result"]["vertices"].as_object().unwrap();
        assert_eq!(v1_map.len(), v2_map.len(), "vertex count mismatch at t={t}");
        let mut max_err = 0.0_f64;
        for (p1, p2) in v1_map.values().zip(v2_map.values()) {
            let dx = p1[0].as_f64().unwrap() - p2[0].as_f64().unwrap();
            let dy = p1[1].as_f64().unwrap() - p2[1].as_f64().unwrap();
            let dz = p1[2].as_f64().unwrap() - p2[2].as_f64().unwrap();
            let d = (dx * dx + dy * dy + dz * dz).sqrt();
            if d > max_err {
                max_err = d;
            }
        }
        assert!(
            max_err < 1e-4,
            "AC2: deformed vertex max error {max_err} >= 1e-4 m at t={t}"
        );
    }
}

fn apply_sampled_pose(project: &Path, rig: &str, values: &Value) {
    let map = values.as_object().unwrap();
    let mut bones: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let prefix = format!("/rigs/{rig}/bones/");
    for k in map.keys() {
        if let Some(rest) = k.strip_prefix(&prefix) {
            if let Some(bone) = rest.split('/').next() {
                bones.insert(bone.to_owned());
            }
        }
    }
    let mut bones_payload = serde_json::Map::new();
    for bone in bones {
        let mut entry = json!({});
        let base = format!("{prefix}{bone}");
        if map.contains_key(&format!("{base}/translation/0")) {
            entry["translation"] = json!([
                map.get(&format!("{base}/translation/0"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                map.get(&format!("{base}/translation/1"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                map.get(&format!("{base}/translation/2"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            ]);
        }
        if map.contains_key(&format!("{base}/rotation/0")) {
            entry["rotation"] = json!([
                map.get(&format!("{base}/rotation/0"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                map.get(&format!("{base}/rotation/1"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                map.get(&format!("{base}/rotation/2"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                map.get(&format!("{base}/rotation/3"))
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0),
            ]);
        }
        bones_payload.insert(bone, entry);
    }
    let (code, val) = ops_run(
        project,
        "rig.pose_set",
        &json!({"rig": rig, "bones": bones_payload}),
    );
    assert_eq!(code, 0, "rig.pose_set failed: {val}");
}

#[test]
fn ac5_truncated_glb_rejected_without_changing_project() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "safe.formora");
    let full = build_simple_skin_glb();
    let half = &full[..full.len() / 2];
    let bad_path = dir.path().join("half.glb");
    std::fs::write(&bad_path, half).unwrap();

    let before = std::fs::read_to_string(project.join("project.json")).unwrap();
    let (code, val) = ops_run(
        &project,
        "io.import",
        &json!({"file": bad_path.to_str().unwrap()}),
    );
    assert_eq!(code, 1, "expected exit code 1: {val}");
    assert_eq!(val["error"]["code"], "io.invalid_file");
    let after = std::fs::read_to_string(project.join("project.json")).unwrap();
    assert_eq!(
        before, after,
        "project must remain unchanged on failed import"
    );
}

#[test]
fn ac6_ac7_ac8_gait_generate_slide_loop_and_validation() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "gait.formora");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template failed: {val}");

    // AC8: --stance 1.0 fails with anim.gait_invalid
    let (code, val, _) = run_json(&[
        "anim",
        "gait-generate",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--action",
        "bad_walk",
        "--stride",
        "1.4",
        "--duration",
        "1.0",
        "--stance",
        "1.0",
        "--lift",
        "0.12",
        "--heel-pitch-degrees",
        "15",
        "--toe-pitch-degrees",
        "25",
    ]);
    assert_eq!(code, 1, "expected exit code 1 for stance=1.0: {val}");
    assert_eq!(val["error"]["code"], "anim.gait_invalid");

    // Valid gait generation
    let (code, val, stderr) = run_json(&[
        "anim",
        "gait-generate",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--action",
        "walk",
        "--stride",
        "1.4",
        "--duration",
        "1.0",
        "--stance",
        "0.6",
        "--lift",
        "0.12",
        "--heel-pitch-degrees",
        "15",
        "--toe-pitch-degrees",
        "25",
    ]);
    assert_eq!(code, 0, "gait-generate failed: {val}\nstderr:{stderr}");

    // AC7: joint rotations at t=0 and t=duration differ by < 1e-6 rad
    let (_, s0) = ops_run(
        &project,
        "anim.sample",
        &json!({"action": "walk", "time": 0.0}),
    );
    let (_, s1) = ops_run(
        &project,
        "anim.sample",
        &json!({"action": "walk", "time": 1.0}),
    );
    let m0 = s0["result"]["values"].as_object().unwrap();
    let m1 = s1["result"]["values"].as_object().unwrap();
    for bone in ["thigh.L", "shin.L", "foot.L", "thigh.R", "shin.R", "foot.R"] {
        let base = format!("/rigs/hero/bones/{bone}/rotation");
        let q0 = [
            m0[&format!("{base}/0")].as_f64().unwrap(),
            m0[&format!("{base}/1")].as_f64().unwrap(),
            m0[&format!("{base}/2")].as_f64().unwrap(),
            m0[&format!("{base}/3")].as_f64().unwrap(),
        ];
        let q1 = [
            m1[&format!("{base}/0")].as_f64().unwrap(),
            m1[&format!("{base}/1")].as_f64().unwrap(),
            m1[&format!("{base}/2")].as_f64().unwrap(),
            m1[&format!("{base}/3")].as_f64().unwrap(),
        ];
        let dot = (q0[0] * q1[0] + q0[1] * q1[1] + q0[2] * q1[2] + q0[3] * q1[3])
            .abs()
            .min(1.0);
        let angle = 2.0 * dot.acos();
        assert!(
            angle < 1e-6,
            "AC7: bone {bone} loop rotation mismatch {angle} rad >= 1e-6"
        );
    }

    // AC6: horizontal foot slide during contact interval (accounting for 1.4 m forward travel per cycle).
    // In Formora's biped template, forward is -Y, so body world Y at time t is -(stride / duration) * t.
    let doc: Value =
        serde_json::from_str(&std::fs::read_to_string(project.join("project.json")).unwrap())
            .unwrap();
    let events = doc["actions"]["walk"]["events"]
        .as_array()
        .expect("walk events");
    let contact_l = events
        .iter()
        .find(|e| e["name"] == "contact.L")
        .expect("contact.L event");
    let from = contact_l["from"].as_f64().unwrap();
    let to = contact_l["to"].as_f64().unwrap();
    assert!(
        (to - from - 0.6).abs() < 1e-6,
        "contact.L span should be 0.6s"
    );

    let mut anchor: Option<[f64; 2]> = None;
    let mut max_slide = 0.0_f64;
    for s in 0..=20 {
        let t = from + (to - from) * (s as f64 / 20.0);
        let (_, sval) = ops_run(
            &project,
            "anim.sample",
            &json!({"action": "walk", "time": t}),
        );
        apply_sampled_pose(&project, "hero", &sval["result"]["values"]);
        let (qcode, qval) = ops_run(
            &project,
            "rig.query",
            &json!({"rig": "hero", "select": "bones"}),
        );
        assert_eq!(qcode, 0, "rig.query failed: {qval}");
        let foot = &qval["result"]["bones"]["foot.L"];
        let wm = foot["world_matrix"].as_array().unwrap();
        let fx = wm[3][0].as_f64().unwrap();
        let fy = wm[3][1].as_f64().unwrap() - 1.4 * t;
        match anchor {
            None => anchor = Some([fx, fy]),
            Some([ax, ay]) => {
                let slide = ((fx - ax).powi(2) + (fy - ay).powi(2)).sqrt();
                if slide > max_slide {
                    max_slide = slide;
                }
            }
        }
    }
    assert!(
        max_slide < 0.005,
        "AC6: max horizontal foot slide {max_slide} m >= 0.005 m"
    );
}

#[test]
fn export_bakes_drivers_with_io_baked_warning() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "drv.formora");
    ops_run(
        &project,
        "scene.create",
        &json!({"id": "mover", "kind": "cube"}),
    );
    ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "bob", "fps": 30, "start": 0.0, "end": 1.0, "loop": true}),
    );
    ops_run(
        &project,
        "anim.key_set",
        &json!({
            "action": "bob",
            "target": "/entities/mover/translation/0",
            "keys": [
                {"time": 0.0, "value": 0.0, "interpolation": "linear"},
                {"time": 1.0, "value": 1.0, "interpolation": "linear"}
            ]
        }),
    );
    ops_run(
        &project,
        "anim.driver_set",
        &json!({
            "target": "/entities/mover/translation/2",
            "expression": "x * 0.5",
            "variables": {"x": "/entities/mover/translation/0"}
        }),
    );
    let out = dir.path().join("drv.glb");
    let (code, val) = ops_run(
        &project,
        "io.export",
        &json!({
            "output": out.to_str().unwrap(),
            "ids": ["mover"],
            "actions": ["bob"],
            "format": "glb"
        }),
    );
    assert_eq!(code, 0, "export failed: {val}");
    let warnings = val["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "io.baked"),
        "expected io.baked warning: {val}"
    );

    // Regression (#202): verify the driven /entities/mover/translation/2 = x * 0.5
    // actually baked to Formora z = 0.5 (glTF y = 0.5) at t = 1.0 inside drv.glb.
    let fresh = init_project(dir.path(), "drv_imp.formora");
    let (icode, ival) = ops_run(&fresh, "io.import", &json!({"file": out.to_str().unwrap()}));
    assert_eq!(icode, 0, "drv.glb re-import failed: {ival}");
    let eid = ival["result"]["entities"][0].as_str().unwrap();
    let act = ival["result"]["actions"][0].as_str().unwrap();
    let (scode, sval) = ops_run(&fresh, "anim.sample", &json!({"action": act, "time": 1.0}));
    assert_eq!(scode, 0, "anim.sample failed: {sval}");
    let vals = sval["result"]["values"].as_object().unwrap();
    let x_ptr = format!("/entities/{eid}/translation/0");
    let z_ptr = format!("/entities/{eid}/translation/2");
    assert!(
        (vals[&x_ptr].as_f64().unwrap() - 1.0).abs() < 1e-4,
        "expected x=1.0 at t=1.0, got {vals:?}"
    );
    assert!(
        (vals[&z_ptr].as_f64().unwrap() - 0.5).abs() < 1e-4,
        "expected driven z=0.5 at t=1.0, got {vals:?}"
    );
}

#[test]
fn regression_mismatched_morph_weights_animation_rejected() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "badmorph.formora");

    // 1 triangle, 2 morph targets, but weights animation only has 1 scalar per keyframe (3 total).
    let mut bin = Vec::new();
    let push_bytes = |b: &mut Vec<u8>, data: &[u8]| -> (usize, usize) {
        pad4(b, 0);
        let off = b.len();
        b.extend_from_slice(data);
        (off, data.len())
    };
    let pos: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let (pos_off, pos_len) = push_bytes(
        &mut bin,
        &pos.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let d0: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.5, 0.0]];
    let (d0_off, d0_len) = push_bytes(
        &mut bin,
        &d0.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let d1: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.25, 0.0, 0.0], [0.0, 0.0, 0.25]];
    let (d1_off, d1_len) = push_bytes(
        &mut bin,
        &d1.iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let times: [f32; 3] = [0.0, 0.5, 1.0];
    let (t_off, t_len) = push_bytes(
        &mut bin,
        &times
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    // Deliberately wrong: only 3 scalars instead of 3 * 2 = 6.
    let weights: [f32; 3] = [0.0, 0.5, 1.0];
    let (w_off, w_len) = push_bytes(
        &mut bin,
        &weights
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let doc = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": "morph_tri", "mesh": 0}],
        "meshes": [{
            "name": "tri",
            "weights": [0.0, 0.0],
            "extras": {"targetNames": ["tall", "wide"]},
            "primitives": [{
                "attributes": {"POSITION": 0},
                "targets": [{"POSITION": 1}, {"POSITION": 2}]
            }]
        }],
        "animations": [{
            "name": "bad_morph_anim",
            "samplers": [{"input": 3, "interpolation": "LINEAR", "output": 4}],
            "channels": [{"sampler": 0, "target": {"node": 0, "path": "weights"}}]
        }],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962},
            {"buffer": 0, "byteOffset": d0_off, "byteLength": d0_len},
            {"buffer": 0, "byteOffset": d1_off, "byteLength": d1_len},
            {"buffer": 0, "byteOffset": t_off, "byteLength": t_len},
            {"buffer": 0, "byteOffset": w_off, "byteLength": w_len}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 3, "componentType": 5126, "count": 3, "type": "SCALAR", "min": [0.0], "max": [1.0]},
            {"bufferView": 4, "componentType": 5126, "count": 3, "type": "SCALAR"}
        ]
    });
    let glb_path = dir.path().join("bad_morph_weights.glb");
    std::fs::write(&glb_path, pack_glb(&doc, &bin)).unwrap();
    let (code, val) = ops_run(
        &project,
        "io.import",
        &json!({"file": glb_path.to_str().unwrap()}),
    );
    assert_eq!(
        code, 1,
        "expected exit code 1 for mismatched morph weights: {val}"
    );
    assert_eq!(val["error"]["code"], "io.invalid_file");
}

#[test]
fn regression_e2e_04_bone_dots_events_and_gait_defaults() {
    let dir = TempDir::new();
    let project = init_project(dir.path(), "e2e.formora");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template failed: {val}");
    let (code, val) = ops_run(
        &project,
        "rig.bind",
        &json!({"rig": "hero", "mesh": "body", "method": "linear"}),
    );
    assert_eq!(code, 0, "rig.bind failed: {val}");

    // Omitting --heel-pitch-degrees / --toe-pitch-degrees uses defaults,
    // and run (stride=2.8, duration=0.7, stance=0.4) fits within widened hips_drop_z without unreachable warning.
    let (code, val, stderr) = run_json(&[
        "anim",
        "gait-generate",
        "--project",
        project.to_str().unwrap(),
        "--rig",
        "hero",
        "--action",
        "run",
        "--stride",
        "2.8",
        "--duration",
        "0.7",
        "--stance",
        "0.4",
        "--lift",
        "0.25",
    ]);
    assert_eq!(code, 0, "gait run failed: {val}\nstderr:{stderr}");
    let warnings = val["warnings"].as_array().unwrap();
    assert!(
        !warnings.iter().any(|w| w["code"] == "anim.ik_unreachable"),
        "expected zero anim.ik_unreachable warning for run stride=2.8 stance=0.4: {val}"
    );

    // Export -> import into reopened.formora must preserve rig ID "hero", bone names "foot.L"/"foot.R", and events.
    let out_glb = dir.path().join("e2e.glb");
    let (ecode, eval, _) = run_json(&[
        "io",
        "export",
        "--project",
        project.to_str().unwrap(),
        "--ids",
        "body",
        "--actions",
        "run",
        "--format",
        "glb",
        "--output",
        out_glb.to_str().unwrap(),
    ]);
    assert_eq!(ecode, 0, "export failed: {eval}");

    let reopened = init_project(dir.path(), "reopened.formora");
    let (icode, ival) = ops_run(
        &reopened,
        "io.import",
        &json!({"file": out_glb.to_str().unwrap()}),
    );
    assert_eq!(icode, 0, "re-import failed: {ival}");
    assert_eq!(ival["result"]["rigs"][0], "hero");

    let (qcode, qval) = ops_run(
        &reopened,
        "rig.query",
        &json!({"rig": "hero", "select": "bones"}),
    );
    assert_eq!(qcode, 0, "rig.query failed: {qval}");
    let bones = qval["result"]["bones"].as_object().unwrap();
    assert!(
        bones.contains_key("foot.L") && bones.contains_key("foot.R"),
        "expected foot.L and foot.R preserved, got keys: {:?}",
        bones.keys().collect::<Vec<_>>()
    );

    let rdoc: Value =
        serde_json::from_str(&std::fs::read_to_string(reopened.join("project.json")).unwrap())
            .unwrap();
    let events = rdoc["actions"]["run"]["events"]
        .as_array()
        .expect("reopened run events");
    assert!(
        events.iter().any(|e| e["name"] == "contact.L")
            && events.iter().any(|e| e["name"] == "contact.R"),
        "expected contact.L and contact.R preserved in reopened.formora: {events:?}"
    );
}
