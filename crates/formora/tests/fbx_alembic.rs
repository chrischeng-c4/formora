//! Integration tests for #197 (`0.9-03`): FBX & Alembic import/export.
//! Covers all 7 acceptance criteria:
//! 1. 2-bone skinned cylinder FBX round-trip (face indices, pos <= 1e-5, weight sum 1.0 ± 1e-6).
//! 2. Keyframe rotation 0° -> 90° round-trip (bone world matrices at frames 0, 12, 24 <= 1e-5).
//! 3. UnitScaleFactor=1 (cm) edge-100 cube imports as edge length 1.0 m ± 1e-6.
//! 4. Alembic 48-frame waving grid round-trip (48 frames, identical topology, pos <= 1e-6).
//! 5. Black-box Blender-generated FBX and Alembic fixtures match accompanying `.expected.json`.
//! 6. HDF5 Alembic -> `alembic.unsupported_format`; ASCII FBX -> `fbx.unsupported_format`.
//! 7. 100 fixed-seed bit-flipped FBX + 100 fixed-seed bit-flipped Alembic -> 0 panics, coded errors.

use formora_core::anim::{Action, Channel, Extrapolation, Interpolation, Keyframe};
use formora_core::geom_cache::{GeometryCacheDoc, GeometryCacheFrameHandle};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::motion::{Bone, Rig, RigData, SkinBinding, SkinMethod};
use formora_core::project;
use formora_core::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use formora_core::shapekey::topology_sha256;
use glam::{DMat4, DQuat, DVec3};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-fbx-abc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let proj = self.path(name);
        let out = self.run(&["project", "init", "--project", proj.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "project init failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        proj
    }

    fn call_ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {args:?}\nstdout: {text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(val["ok"], true, "{val}");
        val
    }

    fn call_err(&self, args: &[&str], expected_code: &str) -> Value {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {args:?}\nstdout: {text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        assert_eq!(val["error"]["code"], expected_code, "{val}");
        val
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn load_scene(proj: &Path) -> Scene {
    project::read(proj, |scene| Ok(scene.clone())).unwrap().1
}

/// Build a deterministic 2-bone skinned cylinder mesh with normalized weights summing to 1.0.
fn build_skinned_cylinder_scene() -> Scene {
    let mut scene = Scene::default();
    let sides = 8usize;
    let rings = 3usize; // z = 0.0, 1.0, 2.0
    let radius = 0.25_f64;

    let mut mesh = Mesh::new();
    let mut vhandles = Vec::new();
    let mut positions = Vec::new();
    for r in 0..rings {
        let z = r as f64;
        for s in 0..sides {
            let angle = (s as f64 / sides as f64) * std::f64::consts::TAU;
            let p = [radius * angle.cos(), radius * angle.sin(), z];
            vhandles.push(mesh.add_vertex(p));
            positions.push(p);
        }
    }
    for r in 0..(rings - 1) {
        for s in 0..sides {
            let s_next = (s + 1) % sides;
            let v00 = vhandles[r * sides + s];
            let v01 = vhandles[r * sides + s_next];
            let v11 = vhandles[(r + 1) * sides + s_next];
            let v10 = vhandles[(r + 1) * sides + s];
            mesh.add_face(&[v00, v01, v11, v10]).unwrap();
        }
    }
    mesh.add_layer("weight:root", Domain::Vertex, AttributeType::F64)
        .unwrap();
    mesh.add_layer("weight:tip", Domain::Vertex, AttributeType::F64)
        .unwrap();
    for (i, &vh) in vhandles.iter().enumerate() {
        let z = positions[i][2];
        let (wr, wt) = if z < 0.5 {
            (1.0, 0.0)
        } else if z < 1.5 {
            (0.5, 0.5)
        } else {
            (0.0, 1.0)
        };
        mesh.set_value("weight:root", vh, Attr::F64(wr)).unwrap();
        mesh.set_value("weight:tip", vh, Attr::F64(wt)).unwrap();
    }

    let handle = MeshHandle::from_topology(mesh, Default::default());
    let asset = handle.get().unwrap();
    let vertex_count = asset.vertices.len() as u32;
    let topo_sha = topology_sha256(asset);

    let mut bones = BTreeMap::new();
    bones.insert(
        "root".into(),
        Bone {
            parent: None,
            head: [0.0, 0.0, 0.0],
            tail: [0.0, 0.0, 1.0],
            roll: 0.0,
        },
    );
    bones.insert(
        "tip".into(),
        Bone {
            parent: Some("root".into()),
            head: [0.0, 0.0, 1.0],
            tail: [0.0, 0.0, 2.0],
            roll: 0.0,
        },
    );
    let (compiled, names) = Rig::from_bones(&bones).unwrap();
    let rest_worlds = compiled.rest_world_matrices();
    let mut inverse_bind = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        inverse_bind.insert(name.clone(), rest_worlds[i].inverse().to_cols_array_2d());
    }

    scene.rigs.insert(
        "arm_rig".into(),
        RigData {
            bones,
            pose: BTreeMap::new(),
        },
    );
    scene.mesh_assets.insert("cyl_mesh".into(), handle);
    scene.skin_bindings.insert(
        "cyl_mesh".into(),
        SkinBinding {
            rig: "arm_rig".into(),
            method: SkinMethod::Linear,
            vertex_count,
            topology_sha256: topo_sha,
            inverse_bind,
        },
    );
    scene.materials.insert(
        "mat".into(),
        Material {
            base_color: [0.2, 0.6, 0.9, 1.0],
            roughness: 0.5,
            metallic: 0.0,
        },
    );
    scene.entities.insert(
        "cyl".into(),
        Entity {
            name: "cyl".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: "cyl_mesh".into(),
                },
                material: Some("mat".into()),
            },
        },
    );

    // Keyframe rotation 0 -> 90 degrees about Z on "tip" from frame 0 to frame 24 at 24 fps (0..1s).
    let q0 = DQuat::IDENTITY.to_array();
    let q1 = DQuat::from_rotation_z(std::f64::consts::FRAC_PI_2).to_array();
    let mut channels = BTreeMap::new();
    for comp in 0..4 {
        channels.insert(
            format!("/rigs/arm_rig/bones/tip/rotation/{comp}"),
            Channel {
                extrapolation: Extrapolation::Hold,
                keys: vec![
                    Keyframe {
                        time: 0.0,
                        value: q0[comp],
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                    Keyframe {
                        time: 1.0,
                        value: q1[comp],
                        interpolation: Interpolation::Linear,
                        in_tangent: None,
                        out_tangent: None,
                    },
                ],
            },
        );
    }
    scene.actions.insert(
        "wave".into(),
        Action {
            fps: 24.0,
            start: 0.0,
            end: 1.0,
            loop_playback: false,
            channels,
            events: Vec::new(),
        },
    );
    scene
}

/// Write a tiny minimal valid binary FBX 7.4 cube with custom `UnitScaleFactor` and edge length.
fn write_synthetic_fbx_unit_cube(path: &Path, unit_scale_factor: f64, edge: f64) {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
    buf.extend_from_slice(&7400u32.to_le_bytes());

    fn push_str_prop(out: &mut Vec<u8>, s: &str) {
        out.push(b'S');
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    fn push_i32_prop(out: &mut Vec<u8>, v: i32) {
        out.push(b'I');
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push_i64_prop(out: &mut Vec<u8>, v: i64) {
        out.push(b'L');
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push_f64_prop(out: &mut Vec<u8>, v: f64) {
        out.push(b'D');
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push_f64_arr_prop(out: &mut Vec<u8>, vals: &[f64]) {
        out.push(b'd');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // raw
        out.extend_from_slice(&((vals.len() * 8) as u32).to_le_bytes());
        for &v in vals {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    fn push_i32_arr_prop(out: &mut Vec<u8>, vals: &[i32]) {
        out.push(b'i');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // raw
        out.extend_from_slice(&((vals.len() * 4) as u32).to_le_bytes());
        for &v in vals {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    fn write_node(
        buf: &mut Vec<u8>,
        name: &str,
        num_props: u32,
        props: &[u8],
        children: &dyn Fn(&mut Vec<u8>),
        has_children: bool,
    ) {
        let start = buf.len();
        buf.extend_from_slice(&0u32.to_le_bytes()); // end_offset placeholder
        buf.extend_from_slice(&num_props.to_le_bytes());
        buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
        buf.push(name.len() as u8);
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(props);
        if has_children {
            children(buf);
            buf.extend_from_slice(&[0u8; 13]);
        }
        let end = buf.len() as u32;
        buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
    }

    // GlobalSettings
    write_node(
        &mut buf,
        "GlobalSettings",
        0,
        &[],
        &|b| {
            write_node(
                b,
                "Properties70",
                0,
                &[],
                &|p| {
                    for (k, v) in [
                        ("UpAxis", 2i32),
                        ("UpAxisSign", 1),
                        ("FrontAxis", 1),
                        ("FrontAxisSign", -1),
                        ("CoordAxis", 0),
                        ("CoordAxisSign", 1),
                    ] {
                        let mut pr = Vec::new();
                        push_str_prop(&mut pr, k);
                        push_str_prop(&mut pr, "int");
                        push_str_prop(&mut pr, "Integer");
                        push_str_prop(&mut pr, "");
                        push_i32_prop(&mut pr, v);
                        write_node(p, "P", 5, &pr, &|_| {}, false);
                    }
                    let mut pr = Vec::new();
                    push_str_prop(&mut pr, "UnitScaleFactor");
                    push_str_prop(&mut pr, "double");
                    push_str_prop(&mut pr, "Number");
                    push_str_prop(&mut pr, "");
                    push_f64_prop(&mut pr, unit_scale_factor);
                    write_node(p, "P", 5, &pr, &|_| {}, false);
                },
                true,
            );
        },
        true,
    );

    // Objects
    let h = edge * 0.5;
    let verts = vec![
        -h, -h, -h, h, -h, -h, h, h, -h, -h, h, -h, -h, -h, h, h, -h, h, h, h, h, -h, h, h,
    ];
    let pvi = vec![
        0, 3, 2, -2, 4, 5, 6, -8, 0, 1, 5, -5, 1, 2, 6, -6, 2, 3, 7, -7, 3, 0, 4, -8,
    ];
    write_node(
        &mut buf,
        "Objects",
        0,
        &[],
        &|b| {
            let mut gp = Vec::new();
            push_i64_prop(&mut gp, 1001);
            push_str_prop(&mut gp, "CubeMesh\x00\x01Geometry");
            push_str_prop(&mut gp, "Mesh");
            write_node(
                b,
                "Geometry",
                3,
                &gp,
                &|g| {
                    let mut vp = Vec::new();
                    push_f64_arr_prop(&mut vp, &verts);
                    write_node(g, "Vertices", 1, &vp, &|_| {}, false);
                    let mut ip = Vec::new();
                    push_i32_arr_prop(&mut ip, &pvi);
                    write_node(g, "PolygonVertexIndex", 1, &ip, &|_| {}, false);
                },
                true,
            );
            let mut mp = Vec::new();
            push_i64_prop(&mut mp, 2001);
            push_str_prop(&mut mp, "UnitCube\x00\x01Model");
            push_str_prop(&mut mp, "Mesh");
            write_node(b, "Model", 3, &mp, &|_| {}, true);
        },
        true,
    );

    // Connections
    write_node(
        &mut buf,
        "Connections",
        0,
        &[],
        &|b| {
            let mut c1 = Vec::new();
            push_str_prop(&mut c1, "OO");
            push_i64_prop(&mut c1, 2001);
            push_i64_prop(&mut c1, 0);
            write_node(b, "C", 3, &c1, &|_| {}, false);
            let mut c2 = Vec::new();
            push_str_prop(&mut c2, "OO");
            push_i64_prop(&mut c2, 1001);
            push_i64_prop(&mut c2, 2001);
            write_node(b, "C", 3, &c2, &|_| {}, false);
        },
        true,
    );

    buf.extend_from_slice(&[0u8; 13]);
    fs::write(path, buf).unwrap();
}

/// Deterministic xorshift64 PRNG for bit-flip fuzz tests (AC 7).
struct Xorshift64(u64);
impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn flip_random_bits(base: &[u8], rng: &mut Xorshift64, flips: usize) -> Vec<u8> {
    let mut out = base.to_vec();
    if out.is_empty() {
        return out;
    }
    for _ in 0..flips {
        let idx = (rng.next_u64() as usize) % out.len();
        let bit = (rng.next_u64() % 8) as u8;
        out[idx] ^= 1u8 << bit;
    }
    out
}

fn scene_save_fresh(proj: &Path, scene: &Scene) {
    // Save directly using formora_core project helpers by writing assets & project.json.
    let assets_dir = proj.join("assets");
    fs::create_dir_all(&assets_dir).unwrap();
    for handle in scene.mesh_assets.values() {
        let bytes = handle.to_bytes().unwrap();
        let id = handle.id();
        fs::write(assets_dir.join(id.to_string()), bytes).unwrap();
    }
    for cache in scene.geometry_caches.values() {
        for frame in &cache.frames {
            if let Some(bytes) = frame.cached_bytes() {
                fs::write(assets_dir.join(frame.id().to_string()), bytes).unwrap();
            }
        }
    }
    let mut doc = serde_json::to_value(Scene {
        mesh_assets: BTreeMap::new(),
        ..scene.clone()
    })
    .unwrap();
    doc["schema_version"] = json!(project::SCHEMA_VERSION);
    if !scene.mesh_assets.is_empty() {
        let mut m = serde_json::Map::new();
        for (k, h) in &scene.mesh_assets {
            m.insert(k.clone(), json!({ "asset": h.id().to_string() }));
        }
        doc["mesh_assets"] = Value::Object(m);
    }
    let mut bytes = serde_json::to_vec_pretty(&doc).unwrap();
    bytes.push(b'\n');
    fs::write(proj.join("project.json"), bytes).unwrap();
}

#[test]
fn ac1_ac2_fbx_skinned_cylinder_and_rotation_keyframe_round_trip() {
    let ws = Workspace::new();
    let src_proj = ws.init_project("src.formora");
    let src_scene = build_skinned_cylinder_scene();
    scene_save_fresh(&src_proj, &src_scene);

    let fbx_path = ws.path("cyl.fbx");
    ws.call_ok(&[
        "fbx",
        "export",
        "--project",
        src_proj.to_str().unwrap(),
        "--output",
        fbx_path.to_str().unwrap(),
        "--animation",
        "wave",
    ]);
    assert!(fbx_path.exists());

    let dst_proj = ws.init_project("dst.formora");
    let imp = ws.call_ok(&[
        "fbx",
        "import",
        "--project",
        dst_proj.to_str().unwrap(),
        "--file",
        fbx_path.to_str().unwrap(),
    ]);
    assert!(!imp["result"]["meshes"].as_array().unwrap().is_empty());
    assert!(!imp["result"]["rigs"].as_array().unwrap().is_empty());
    assert!(!imp["result"]["actions"].as_array().unwrap().is_empty());

    let dst_scene = load_scene(&dst_proj);
    // AC 1: face indices, vertex positions within 1e-5, per-vertex weight sums 1.0 ± 1e-6.
    let src_mesh = src_scene.mesh_assets.values().next().unwrap();
    let dst_mesh = dst_scene.mesh_assets.values().next().unwrap();
    let (src_topo, _) = src_mesh.topology().unwrap();
    let (dst_topo, _) = dst_mesh.topology().unwrap();
    assert_eq!(src_topo.vertex_count(), dst_topo.vertex_count());
    assert_eq!(src_topo.face_count(), dst_topo.face_count());

    let src_verts: Vec<_> = src_topo.vertices().collect();
    let dst_verts: Vec<_> = dst_topo.vertices().collect();
    let src_v_idx: BTreeMap<_, usize> = src_verts.iter().enumerate().map(|(i, &v)| (v, i)).collect();
    let dst_v_idx: BTreeMap<_, usize> = dst_verts.iter().enumerate().map(|(i, &v)| (v, i)).collect();
    let src_faces: Vec<Vec<usize>> = src_topo
        .faces()
        .map(|f| {
            src_topo
                .face_vertices(f)
                .into_iter()
                .map(|v| src_v_idx[&v])
                .collect()
        })
        .collect();
    let dst_faces: Vec<Vec<usize>> = dst_topo
        .faces()
        .map(|f| {
            dst_topo
                .face_vertices(f)
                .into_iter()
                .map(|v| dst_v_idx[&v])
                .collect()
        })
        .collect();
    assert_eq!(src_faces, dst_faces, "face indices must match exactly");

    for (sv, dv) in src_verts.iter().zip(dst_verts.iter()) {
        let sp = src_topo.position(*sv);
        let dp = dst_topo.position(*dv);
        let err = DVec3::from_array(sp).distance(DVec3::from_array(dp));
        assert!(err <= 1e-5, "vertex pos error {err} > 1e-5: {sp:?} vs {dp:?}");
    }

    let weight_layers: Vec<String> = dst_topo
        .layers()
        .iter()
        .filter(|l| l.domain == Domain::Vertex && l.name.starts_with("weight:"))
        .map(|l| l.name.clone())
        .collect();
    assert_eq!(weight_layers.len(), 2, "expected 2 bone weight layers");
    for &dv in &dst_verts {
        let mut sum = 0.0_f64;
        for name in &weight_layers {
            if let Some(Attr::F64(w)) = dst_topo.value(name, dv) {
                sum += w;
            }
        }
        assert!(
            (sum - 1.0).abs() <= 1e-6,
            "per-vertex weight sum {sum} != 1.0 ± 1e-6"
        );
    }

    // AC 2: bone world matrices at frames 0, 12, 24 match within 1e-5.
    let src_rig_data = src_scene.rigs.values().next().unwrap();
    let dst_rig_data = dst_scene.rigs.values().next().unwrap();
    let (src_rig, src_names) = Rig::from_bones(&src_rig_data.bones).unwrap();
    let (dst_rig, dst_names) = Rig::from_bones(&dst_rig_data.bones).unwrap();
    assert_eq!(src_names, dst_names);
    let src_action = src_scene.actions.values().next().unwrap();
    let dst_action = dst_scene.actions.values().next().unwrap();
    let src_rid = src_scene.rigs.keys().next().unwrap();
    let dst_rid = dst_scene.rigs.keys().next().unwrap();

    for frame in [0usize, 12, 24] {
        let t = frame as f64 / 24.0;
        let eval_world = |rig: &Rig,
                          rname: &str,
                          rdata: &RigData,
                          action: &Action|
         -> Vec<DMat4> {
            let mut s = Scene::default();
            s.rigs.insert(rname.into(), rdata.clone());
            s.actions.insert("a".into(), action.clone());
            // Apply action sample to bone poses.
            let mut pose = rdata.pose.clone();
            for (ptr, ch) in &action.channels {
                if ch.keys.is_empty() {
                    continue;
                }
                let val = if t <= ch.keys[0].time {
                    ch.keys[0].value
                } else if t >= ch.keys[ch.keys.len() - 1].time {
                    ch.keys[ch.keys.len() - 1].value
                } else {
                    let ri = ch.keys.partition_point(|k| k.time <= t);
                    let k0 = &ch.keys[ri - 1];
                    let k1 = &ch.keys[ri];
                    let u = (t - k0.time) / (k1.time - k0.time);
                    k0.value + (k1.value - k0.value) * u
                };
                let parts: Vec<&str> = ptr.split('/').collect();
                if parts.len() == 7 && parts[1] == "rigs" && parts[3] == "bones" {
                    let b = parts[4];
                    let field = parts[5];
                    let idx: usize = parts[6].parse().unwrap();
                    let bp = pose.entry(b.into()).or_default();
                    match field {
                        "translation" => bp.translation[idx] = val,
                        "rotation" => bp.rotation[idx] = val,
                        "scale" => bp.scale[idx] = val,
                        _ => {}
                    }
                }
            }
            let local_deltas: Vec<DMat4> = src_names
                .iter()
                .map(|bname| {
                    let bp = pose.get(bname).cloned().unwrap_or_default();
                    let q = DQuat::from_array(bp.rotation).normalize();
                    DMat4::from_scale_rotation_translation(
                        DVec3::from_array(bp.scale),
                        q,
                        DVec3::from_array(bp.translation),
                    )
                })
                .collect();
            rig.posed_world_matrices_f64(&local_deltas).unwrap()
        };
        let sw = eval_world(&src_rig, src_rid, src_rig_data, src_action);
        let dw = eval_world(&dst_rig, dst_rid, dst_rig_data, dst_action);
        for (bi, (sm, dm)) in sw.iter().zip(dw.iter()).enumerate() {
            let sa = sm.to_cols_array();
            let da = dm.to_cols_array();
            for (ci, (x, y)) in sa.iter().zip(da.iter()).enumerate() {
                assert!(
                    (x - y).abs() <= 1e-5,
                    "frame {frame} bone {bi} col {ci}: {x} vs {y} (diff {})",
                    (x - y).abs()
                );
            }
        }
    }
}

#[test]
fn ac3_fbx_unit_scale_factor_cm_imports_as_one_metre_cube() {
    let ws = Workspace::new();
    let fbx = ws.path("cm_cube.fbx");
    write_synthetic_fbx_unit_cube(&fbx, 1.0, 100.0);

    let proj = ws.init_project("cm.formora");
    ws.call_ok(&[
        "fbx",
        "import",
        "--project",
        proj.to_str().unwrap(),
        "--file",
        fbx.to_str().unwrap(),
    ]);

    let scene = load_scene(&proj);
    let mesh = scene.mesh_assets.values().next().unwrap();
    let (topo, _) = mesh.topology().unwrap();
    let mut min_p = DVec3::splat(f64::INFINITY);
    let mut max_p = DVec3::splat(f64::NEG_INFINITY);
    for v in topo.vertices() {
        let p = DVec3::from_array(topo.position(v));
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }
    let size = max_p - min_p;
    for axis in 0..3 {
        assert!(
            (size[axis] - 1.0).abs() <= 1e-6,
            "axis {axis} expected 1.0 m, got {}",
            size[axis]
        );
    }
}

#[test]
fn ac4_alembic_48_frame_waving_grid_round_trip() {
    let ws = Workspace::new();
    let src_proj = ws.init_project("abc_src.formora");
    let mut scene = Scene::default();

    let n = 4usize; // 4x4 grid = 16 verts, 9 quad faces
    let build_grid = |phase: f64| -> Mesh {
        let mut m = Mesh::new();
        let mut vh = Vec::new();
        for iy in 0..n {
            for ix in 0..n {
                let x = ix as f64 * 0.25;
                let y = iy as f64 * 0.25;
                let z = 0.1 * (phase + x * 2.0 + y * 1.5).sin();
                vh.push(m.add_vertex([x, y, z]));
            }
        }
        for iy in 0..(n - 1) {
            for ix in 0..(n - 1) {
                let a = vh[iy * n + ix];
                let b = vh[iy * n + ix + 1];
                let c = vh[(iy + 1) * n + ix + 1];
                let d = vh[(iy + 1) * n + ix];
                m.add_face(&[a, b, c, d]).unwrap();
            }
        }
        m
    };

    let fps = 24.0_f64;
    let total_frames = 48usize;
    let mut frames = Vec::with_capacity(total_frames);
    let mut src_positions = Vec::with_capacity(total_frames);
    for f in 0..total_frames {
        let phase = (f as f64 / total_frames as f64) * std::f64::consts::TAU;
        let m = build_grid(phase);
        let pts: Vec<[f64; 3]> = m.vertices().map(|v| m.position(v)).collect();
        src_positions.push(pts.clone());
        let faces: Vec<Vec<u32>> = m
            .faces()
            .map(|fh| {
                let verts: Vec<_> = m.vertices().collect();
                m.face_vertices(fh)
                    .into_iter()
                    .map(|v| verts.iter().position(|&x| x == v).unwrap() as u32)
                    .collect()
            })
            .collect();
        frames.push(GeometryCacheFrameHandle::from_data(&pts, &faces).unwrap());
    }

    let first_handle = MeshHandle::from_topology(build_grid(0.0), Default::default());
    scene.mesh_assets.insert("flag_mesh".into(), first_handle);
    scene.entities.insert(
        "flag".into(),
        Entity {
            name: "flag".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: "flag_mesh".into(),
                },
                material: None,
            },
        },
    );
    scene.geometry_caches.insert(
        "flag".into(),
        GeometryCacheDoc {
            mesh: "flag_mesh".into(),
            start_time: 0.0,
            fps,
            frames,
        },
    );
    scene_save_fresh(&src_proj, &scene);

    let abc_path = ws.path("flag.abc");
    ws.call_ok(&[
        "alembic",
        "export",
        "--project",
        src_proj.to_str().unwrap(),
        "--output",
        abc_path.to_str().unwrap(),
        "--ids",
        "flag",
        "--start",
        "1",
        "--end",
        "48",
        "--fps",
        "24",
    ]);

    let dst_proj = ws.init_project("abc_dst.formora");
    ws.call_ok(&[
        "alembic",
        "import",
        "--project",
        dst_proj.to_str().unwrap(),
        "--file",
        abc_path.to_str().unwrap(),
    ]);

    let dst_scene = load_scene(&dst_proj);
    let cache = dst_scene.geometry_caches.values().next().unwrap();
    assert_eq!(cache.frames.len(), 48, "expected 48 frames");

    for (fi, fh) in cache.frames.iter().enumerate() {
        let fd = fh.get().unwrap();
        assert_eq!(fd.positions.len(), src_positions[fi].len());
        assert_eq!(fd.faces.len(), 9);
        for (sp, dp) in src_positions[fi].iter().zip(fd.positions.iter()) {
            let err = DVec3::from_array(*sp).distance(DVec3::from_array(*dp));
            assert!(
                err <= 1e-6,
                "frame {fi}: vertex pos error {err} > 1e-6: {sp:?} vs {dp:?}"
            );
        }
    }
}

#[test]
fn ac5_blackbox_blender_fbx_and_alembic_fixtures() {
    let ws = Workspace::new();
    let fixtures = Workspace::fixtures();

    // FBX black-box fixture
    let fbx_expected: Value =
        serde_json::from_slice(&fs::read(fixtures.join("fbx/blender_cube.expected.json")).unwrap())
            .unwrap();
    let fbx_proj = ws.init_project("bb_fbx.formora");
    ws.call_ok(&[
        "fbx",
        "import",
        "--project",
        fbx_proj.to_str().unwrap(),
        "--file",
        fixtures.join("fbx/blender_cube.fbx").to_str().unwrap(),
    ]);
    let fbx_scene = load_scene(&fbx_proj);
    let total_fbx_verts: usize = fbx_scene
        .mesh_assets
        .values()
        .map(|h| h.topology().unwrap().0.vertex_count())
        .sum();
    let total_fbx_faces: usize = fbx_scene
        .mesh_assets
        .values()
        .map(|h| h.topology().unwrap().0.face_count())
        .sum();
    assert_eq!(
        total_fbx_verts,
        fbx_expected["vertex_count"].as_u64().unwrap() as usize
    );
    assert_eq!(
        total_fbx_faces,
        fbx_expected["face_count"].as_u64().unwrap() as usize
    );

    // Alembic black-box fixture
    let abc_expected: Value = serde_json::from_slice(
        &fs::read(fixtures.join("alembic/blender_cube.expected.json")).unwrap(),
    )
    .unwrap();
    let abc_proj = ws.init_project("bb_abc.formora");
    ws.call_ok(&[
        "alembic",
        "import",
        "--project",
        abc_proj.to_str().unwrap(),
        "--file",
        fixtures.join("alembic/blender_cube.abc").to_str().unwrap(),
    ]);
    let abc_scene = load_scene(&abc_proj);
    let total_abc_verts: usize = abc_scene
        .mesh_assets
        .values()
        .map(|h| h.topology().unwrap().0.vertex_count())
        .sum();
    let total_abc_faces: usize = abc_scene
        .mesh_assets
        .values()
        .map(|h| h.topology().unwrap().0.face_count())
        .sum();
    assert_eq!(
        total_abc_verts,
        abc_expected["vertex_count"].as_u64().unwrap() as usize
    );
    assert_eq!(
        total_abc_faces,
        abc_expected["face_count"].as_u64().unwrap() as usize
    );
}

#[test]
fn ac6_unsupported_formats_hdf5_and_ascii_fbx() {
    let ws = Workspace::new();
    let proj = ws.init_project("unsup.formora");

    // ASCII FBX
    let ascii_fbx = ws.path("ascii.fbx");
    fs::write(
        &ascii_fbx,
        b"; FBX 7.4.0 project file\nFBXHeaderExtension:  {\n}\n",
    )
    .unwrap();
    ws.call_err(
        &[
            "fbx",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            ascii_fbx.to_str().unwrap(),
        ],
        "fbx.unsupported_format",
    );

    // HDF5 Alembic
    let hdf5_abc = ws.path("old.abc");
    fs::write(&hdf5_abc, b"\x89HDF\r\n\x1a\n\x00\x00\x00\x00").unwrap();
    ws.call_err(
        &[
            "alembic",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            hdf5_abc.to_str().unwrap(),
        ],
        "alembic.unsupported_format",
    );
}

#[test]
fn ac7_bitflip_fuzz_fbx_and_alembic_no_panics() {
    let ws = Workspace::new();
    let fixtures = Workspace::fixtures();
    let fbx_base = fs::read(fixtures.join("fbx/blender_cube.fbx")).unwrap();
    let abc_base = fs::read(fixtures.join("alembic/blender_cube.abc")).unwrap();

    let mut rng = Xorshift64(0x1970_9030_cafe_babe);
    for i in 0..100 {
        let proj = ws.init_project(&format!("fuzz_fbx_{i}.formora"));
        let mutated = flip_random_bits(&fbx_base, &mut rng, 1 + (i % 8));
        let path = ws.path(&format!("fuzz_{i}.fbx"));
        fs::write(&path, mutated).unwrap();
        let out = ws.run(&[
            "fbx",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            path.to_str().unwrap(),
        ]);
        assert!(
            matches!(out.status.code(), Some(0 | 1)),
            "fbx fuzz #{i} panicked or exited unexpectedly: {:?}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        if out.status.code() == Some(1) {
            let code = val["error"]["code"].as_str().unwrap_or("");
            assert!(!code.is_empty(), "fbx fuzz #{i} missing error code: {val}");
        }
    }

    for i in 0..100 {
        let proj = ws.init_project(&format!("fuzz_abc_{i}.formora"));
        let mutated = flip_random_bits(&abc_base, &mut rng, 1 + (i % 8));
        let path = ws.path(&format!("fuzz_{i}.abc"));
        fs::write(&path, mutated).unwrap();
        let out = ws.run(&[
            "alembic",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            path.to_str().unwrap(),
        ]);
        assert!(
            matches!(out.status.code(), Some(0 | 1)),
            "abc fuzz #{i} panicked or exited unexpectedly: {:?}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        if out.status.code() == Some(1) {
            let code = val["error"]["code"].as_str().unwrap_or("");
            assert!(!code.is_empty(), "abc fuzz #{i} missing error code: {val}");
        }
    }
}
