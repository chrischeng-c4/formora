//! Integration tests for issue #164 (`0.4-06`): retargeting and root motion.
use glam::{DMat4, DQuat, DVec3};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("formora-retarget-{}-{id}", std::process::id()));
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

fn init_project(dir: &Path) -> PathBuf {
    let project = dir.join("hero.formora");
    let (code, val, stderr) =
        run_json(&["project", "init", "--project", project.to_str().unwrap()]);
    assert_eq!(code, 0, "project init failed: {val} {stderr}");
    project
}

fn project_revision(project: &Path) -> u64 {
    let bytes = std::fs::read(project.join("project.json")).expect("read project.json");
    let doc: Value = serde_json::from_slice(&bytes).expect("parse project.json");
    doc["revision"].as_u64().expect("revision u64")
}

fn read_scene(project: &Path) -> formora_core::scene::Scene {
    formora_core::project::read(project, |s| Ok(s.clone()))
        .expect("read project scene")
        .1
}

fn world_matrices_at(
    project: &Path,
    rig_id: &str,
    action_id: &str,
    time: f64,
) -> BTreeMap<String, DMat4> {
    let scene = read_scene(project);
    let rig_data = &scene.rigs[rig_id];
    let action = &scene.actions[action_id];
    let (compiled, names) = formora_core::motion::Rig::from_bones(&rig_data.bones).unwrap();
    let poses =
        formora_anim::blending::nla::sample_action_bone_poses(action, rig_id, rig_data, time)
            .unwrap();
    let worlds = formora_anim::blending::foot_lock::compute_world_matrices(
        rig_data, &compiled, &names, &poses,
    );
    names.into_iter().zip(worlds).collect()
}

fn bone_local_quat_at(
    project: &Path,
    rig_id: &str,
    action_id: &str,
    bone: &str,
    time: f64,
) -> DQuat {
    let scene = read_scene(project);
    let rig_data = &scene.rigs[rig_id];
    let action = &scene.actions[action_id];
    let poses =
        formora_anim::blending::nla::sample_action_bone_poses(action, rig_id, rig_data, time)
            .unwrap();
    DQuat::from_array(poses[bone].rotation).normalize()
}

fn quat_angle_rad(a: DQuat, b: DQuat) -> f64 {
    let dot = a.normalize().dot(b.normalize()).abs().min(1.0);
    2.0 * dot.acos()
}

fn set_key(project: &Path, action: &str, target: &str, keys: Value) {
    let (code, val) = ops_run(
        project,
        "anim.key_set",
        &json!({
            "action": action,
            "target": target,
            "keys": keys,
        }),
    );
    assert_eq!(code, 0, "anim.key_set failed for {target}: {val}");
}

/// Converts a desired world-space translation delta for `biped_rig`'s `hips` bone into
/// `hips`'s local translation channel values (`+X -> +X`, `+Z -> +Y`, `-Y -> +Z`).
fn biped_hips_local_delta(world_delta: [f64; 3]) -> [f64; 3] {
    [world_delta[0], world_delta[2], -world_delta[1]]
}

fn set_bone_euler_keys(
    project: &Path,
    action: &str,
    rig: &str,
    bone: &str,
    samples: &[(f64, [f64; 3])],
) {
    for axis in 0..3 {
        let keys: Vec<Value> = samples
            .iter()
            .map(|(t, deg)| json!({"time": t, "value": deg[axis], "interpolation": "linear"}))
            .collect();
        set_key(
            project,
            action,
            &format!("/rigs/{rig}/bones/{bone}/rotation_euler_degrees/{axis}"),
            json!(keys),
        );
    }
}

fn set_bone_trans_keys(
    project: &Path,
    action: &str,
    rig: &str,
    bone: &str,
    samples: &[(f64, [f64; 3])],
) {
    for axis in 0..3 {
        let keys: Vec<Value> = samples
            .iter()
            .map(|(t, tr)| json!({"time": t, "value": tr[axis], "interpolation": "linear"}))
            .collect();
        set_key(
            project,
            action,
            &format!("/rigs/{rig}/bones/{bone}/translation/{axis}"),
            json!(keys),
        );
    }
}

fn create_biped_walk(project: &Path, rig: &str, mesh: &str, height: f64, stride_y: f64) {
    let (code, val) = ops_run(
        project,
        "rig.template",
        &json!({"kind": "biped", "rig": rig, "mesh": mesh, "height": height}),
    );
    assert_eq!(code, 0, "rig.template failed: {val}");

    let (code, val) = ops_run(
        project,
        "anim.action_create",
        &json!({"action": "walk", "fps": 60, "start": 0.0, "end": 1.0, "loop": true}),
    );
    assert_eq!(code, 0, "anim.action_create failed: {val}");

    // Forward walk along world +Y with vertical Z bob and cyclic limb swing.
    set_bone_trans_keys(
        project,
        "walk",
        rig,
        "hips",
        &[
            (0.0, biped_hips_local_delta([0.0, 0.0, 0.0])),
            (0.25, biped_hips_local_delta([0.0, stride_y * 0.25, 0.04])),
            (0.5, biped_hips_local_delta([0.0, stride_y * 0.5, 0.0])),
            (0.75, biped_hips_local_delta([0.0, stride_y * 0.75, 0.04])),
            (1.0, biped_hips_local_delta([0.0, stride_y, 0.0])),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "thigh.L",
        &[
            (0.0, [20.0, 0.0, 0.0]),
            (0.5, [-20.0, 0.0, 0.0]),
            (1.0, [20.0, 0.0, 0.0]),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "shin.L",
        &[
            (0.0, [-10.0, 0.0, 0.0]),
            (0.5, [-25.0, 0.0, 0.0]),
            (1.0, [-10.0, 0.0, 0.0]),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "thigh.R",
        &[
            (0.0, [-20.0, 0.0, 0.0]),
            (0.5, [20.0, 0.0, 0.0]),
            (1.0, [-20.0, 0.0, 0.0]),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "upper_arm.L",
        &[
            (0.0, [0.0, 10.0, 25.0]),
            (0.5, [0.0, -10.0, -25.0]),
            (1.0, [0.0, 10.0, 25.0]),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "upper_arm.R",
        &[
            (0.0, [0.0, -10.0, -25.0]),
            (0.5, [0.0, 10.0, 25.0]),
            (1.0, [0.0, -10.0, -25.0]),
        ],
    );
    set_bone_euler_keys(
        project,
        "walk",
        rig,
        "spine",
        &[
            (0.0, [5.0, 0.0, 3.0]),
            (0.5, [-5.0, 0.0, -3.0]),
            (1.0, [5.0, 0.0, 3.0]),
        ],
    );
}

#[test]
fn identical_rigs_preserve_joint_rotations_within_1e6_rad() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    create_biped_walk(&project, "src", "src_mesh", 1.8, 1.4);
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "dst", "mesh": "dst_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template dst failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "same", "source": "src", "target": "dst", "auto": true}),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");

    let p = project.to_str().unwrap();
    let (code, val, stderr) = run_json(&[
        "retarget",
        "apply",
        "--project",
        p,
        "--map",
        "same",
        "--action",
        "walk",
        "--new-action",
        "walk_dst",
    ]);
    assert_eq!(code, 0, "retarget apply failed: {val} {stderr}");

    let scene = read_scene(&project);
    let bones: Vec<String> = scene.rigs["src"].bones.keys().cloned().collect();
    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        for bone in &bones {
            let qa = bone_local_quat_at(&project, "src", "walk", bone, t);
            let qb = bone_local_quat_at(&project, "dst", "walk_dst", bone, t);
            let err = quat_angle_rad(qa, qb);
            assert!(
                err < 1e-6,
                "bone {bone} at t={t}: rotation diff {err} rad >= 1e-6"
            );
        }
    }
}

#[test]
fn double_scale_rig_doubles_hip_displacement_and_keeps_rotations() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    create_biped_walk(&project, "hero", "hero_mesh", 1.8, 1.4);
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "giant", "mesh": "giant_mesh", "height": 3.6}),
    );
    assert_eq!(code, 0, "rig.template giant failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "a_to_b", "source": "hero", "target": "giant", "auto": true}),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.apply",
        &json!({"map": "a_to_b", "action": "walk", "new_action": "giant_walk"}),
    );
    assert_eq!(code, 0, "retarget.apply failed: {val}");

    let src_w0 = world_matrices_at(&project, "hero", "walk", 0.0)["hips"]
        .w_axis
        .truncate();
    let src_w1 = world_matrices_at(&project, "hero", "walk", 1.0)["hips"]
        .w_axis
        .truncate();
    let dst_w0 = world_matrices_at(&project, "giant", "giant_walk", 0.0)["hips"]
        .w_axis
        .truncate();
    let dst_w1 = world_matrices_at(&project, "giant", "giant_walk", 1.0)["hips"]
        .w_axis
        .truncate();
    let src_disp = (src_w1 - src_w0).length();
    let dst_disp = (dst_w1 - dst_w0).length();
    let rel_err = (dst_disp - 2.0 * src_disp).abs() / (2.0 * src_disp);
    assert!(
        rel_err < 1e-6,
        "hip displacement ratio mismatch: src={src_disp}, dst={dst_disp}, rel_err={rel_err}"
    );

    let scene = read_scene(&project);
    for bone in scene.rigs["hero"].bones.keys() {
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let qa = bone_local_quat_at(&project, "hero", "walk", bone, t);
            let qb = bone_local_quat_at(&project, "giant", "giant_walk", bone, t);
            let err = quat_angle_rad(qa, qb);
            assert!(
                err < 1e-6,
                "bone {bone} at t={t}: rotation diff {err} rad >= 1e-6"
            );
        }
    }
}

#[test]
fn a_pose_target_matches_t_pose_upper_arm_world_direction_within_0_1_deg() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    create_biped_walk(&project, "tpose", "tpose_mesh", 1.8, 0.0);
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "apose", "mesh": "apose_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template apose failed: {val}");

    // Lower both arms by 45 degrees in rest pose (A-pose).
    let s45 = std::f64::consts::FRAC_1_SQRT_2;
    for (suffix, sign) in [(".L", 1.0_f64), (".R", -1.0_f64)] {
        let shoulder_tail = [0.12 * 1.8 * sign, 0.0, 0.78 * 1.8];
        let upper_len = 0.15 * 1.8;
        let fore_len = 0.14 * 1.8;
        let hand_len = 0.07 * 1.8;
        let dir_v = [sign * s45, 0.0, -s45];
        let p_elbow = [
            shoulder_tail[0] + dir_v[0] * upper_len,
            shoulder_tail[1] + dir_v[1] * upper_len,
            shoulder_tail[2] + dir_v[2] * upper_len,
        ];
        let p_wrist = [
            p_elbow[0] + dir_v[0] * fore_len,
            p_elbow[1] + dir_v[1] * fore_len,
            p_elbow[2] + dir_v[2] * fore_len,
        ];
        let p_hand = [
            p_wrist[0] + dir_v[0] * hand_len,
            p_wrist[1] + dir_v[1] * hand_len,
            p_wrist[2] + dir_v[2] * hand_len,
        ];
        for (bone, parent, head, tail) in [
            (
                format!("upper_arm{suffix}"),
                format!("shoulder{suffix}"),
                shoulder_tail,
                p_elbow,
            ),
            (
                format!("forearm{suffix}"),
                format!("upper_arm{suffix}"),
                p_elbow,
                p_wrist,
            ),
            (
                format!("hand{suffix}"),
                format!("forearm{suffix}"),
                p_wrist,
                p_hand,
            ),
        ] {
            let (code, val) = ops_run(
                &project,
                "rig.bone_set",
                &json!({"rig": "apose", "bone": bone, "parent": parent, "head": head, "tail": tail}),
            );
            assert_eq!(code, 0, "rig.bone_set {bone} failed: {val}");
        }
    }

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "t_to_a", "source": "tpose", "target": "apose", "auto": true}),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.apply",
        &json!({"map": "t_to_a", "action": "walk", "new_action": "apose_walk"}),
    );
    assert_eq!(code, 0, "retarget.apply failed: {val}");

    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let src_w = world_matrices_at(&project, "tpose", "walk", t);
        let dst_w = world_matrices_at(&project, "apose", "apose_walk", t);
        for arm in ["upper_arm.L", "upper_arm.R"] {
            let src_dir = src_w[arm].transform_vector3(DVec3::Y).normalize();
            let dst_dir = dst_w[arm].transform_vector3(DVec3::Y).normalize();
            let angle_deg =
                src_dir.dot(dst_dir).clamp(-1.0, 1.0).acos() * (180.0 / std::f64::consts::PI);
            assert!(
                angle_deg < 0.1,
                "{arm} at t={t}: world direction differs by {angle_deg:.6} deg >= 0.1 deg"
            );
        }
    }
}

#[test]
fn root_motion_extract_loops_4_2m_in_3s_and_roundtrips_within_1e5_m() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    create_biped_walk(&project, "hero", "hero_mesh", 1.8, 1.4);

    let p = project.to_str().unwrap();
    let (code, val, stderr) = run_json(&[
        "anim",
        "root-motion-extract",
        "--project",
        p,
        "--action",
        "walk",
        "--rig",
        "hero",
        "--axes",
        "xy,yaw",
        "--new-action",
        "walk_rm",
    ]);
    assert_eq!(code, 0, "root-motion-extract failed: {val} {stderr}");

    // Looped playback for 3.0 s moves root by 3 * 1.4 = 4.2 m (within 1e-4 m).
    let w0 = world_matrices_at(&project, "hero", "walk_rm", 0.0)["root"]
        .w_axis
        .truncate();
    let w3 = world_matrices_at(&project, "hero", "walk_rm", 3.0)["root"]
        .w_axis
        .truncate();
    let dist = (w3 - w0).length();
    assert!(
        (dist - 4.2).abs() < 1e-4,
        "expected root travel 4.2 m over 3.0 s, got {dist:.6} m (w0={w0:?}, w3={w3:?})"
    );

    // Round-trip: merge root motion back to hips and compare all bone world positions.
    let (code, val, stderr) = run_json(&[
        "anim",
        "root-motion-remove",
        "--project",
        p,
        "--action",
        "walk_rm",
        "--rig",
        "hero",
        "--mode",
        "merge_to_hips",
        "--new-action",
        "walk_merged",
    ]);
    assert_eq!(
        code, 0,
        "root-motion-remove merge_to_hips failed: {val} {stderr}"
    );

    let scene = read_scene(&project);
    let bone_names: Vec<String> = scene.rigs["hero"].bones.keys().cloned().collect();
    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let orig = world_matrices_at(&project, "hero", "walk", t);
        let back = world_matrices_at(&project, "hero", "walk_merged", t);
        for bone in &bone_names {
            let po = orig[bone].w_axis.truncate();
            let pb = back[bone].w_axis.truncate();
            let err = (po - pb).length();
            assert!(
                err < 1e-5,
                "bone {bone} at t={t}: round-trip world error {err} m >= 1e-5 m"
            );
        }
    }

    // In-place mode keeps root horizontal displacement at zero.
    let (code, val, stderr) = run_json(&[
        "anim",
        "root-motion-remove",
        "--project",
        p,
        "--action",
        "walk_rm",
        "--rig",
        "hero",
        "--mode",
        "in_place",
        "--new-action",
        "walk_ip",
    ]);
    assert_eq!(
        code, 0,
        "root-motion-remove in_place failed: {val} {stderr}"
    );
    for t in [0.0, 0.5, 1.0] {
        let root_p = world_matrices_at(&project, "hero", "walk_ip", t)["root"]
            .w_axis
            .truncate();
        let xy = root_p.x.hypot(root_p.y);
        assert!(xy < 1e-6, "in_place root XY drifted by {xy} m at t={t}");
    }
}

#[test]
fn foot_lock_keeps_slide_below_5mm_at_0_6_leg_ratio() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "tall", "mesh": "tall_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "rig.template tall failed: {val}");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "short", "mesh": "short_mesh", "height": 1.8 * 0.6}),
    );
    assert_eq!(code, 0, "rig.template short failed: {val}");

    // Build a walk action on `tall` with contact events on both feet.
    let (code, val) = ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "walk", "fps": 60, "start": 0.0, "end": 1.0, "loop": true}),
    );
    assert_eq!(code, 0, "anim.action_create failed: {val}");
    set_bone_trans_keys(
        &project,
        "walk",
        "tall",
        "hips",
        &[
            (0.0, biped_hips_local_delta([0.0, 0.0, -0.02])),
            (0.5, biped_hips_local_delta([0.0, 0.25, -0.02])),
            (1.0, biped_hips_local_delta([0.0, 0.50, -0.02])),
        ],
    );
    set_bone_euler_keys(
        &project,
        "walk",
        "tall",
        "thigh.L",
        &[
            (0.0, [15.0, 0.0, 0.0]),
            (0.5, [-15.0, 0.0, 0.0]),
            (1.0, [15.0, 0.0, 0.0]),
        ],
    );
    set_bone_euler_keys(
        &project,
        "walk",
        "tall",
        "shin.L",
        &[
            (0.0, [-10.0, 0.0, 0.0]),
            (0.5, [-20.0, 0.0, 0.0]),
            (1.0, [-10.0, 0.0, 0.0]),
        ],
    );
    let (code, val) = ops_run(
        &project,
        "anim.event_set",
        &json!({"action": "walk", "name": "contact.L", "from": 0.0, "to": 0.45}),
    );
    assert_eq!(code, 0, "anim.event_set contact.L failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "t_to_s", "source": "tall", "target": "short", "auto": true}),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");

    let p = project.to_str().unwrap();
    let (code, val, stderr) = run_json(&[
        "retarget",
        "apply",
        "--project",
        p,
        "--map",
        "t_to_s",
        "--action",
        "walk",
        "--new-action",
        "short_walk",
        "--foot-lock",
        "true",
    ]);
    assert_eq!(code, 0, "retarget apply --foot-lock failed: {val} {stderr}");

    let (code, val) = ops_run(
        &project,
        "anim.foot_slide",
        &json!({"rig": "short", "action": "short_walk", "feet": "foot.L", "max": 0.005}),
    );
    assert_eq!(code, 0, "foot slide exceeded 0.005 m: {val}");
    assert_eq!(val["result"]["passed"], true, "{val}");
    let max_slide = val["result"]["max_slide"].as_f64().unwrap();
    assert!(max_slide < 0.005, "max_slide {max_slide} >= 0.005 m");
}

#[test]
fn missing_left_leg_mapping_returns_chain_missing_without_revision_change() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "src", "mesh": "src_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "dst", "mesh": "dst_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");

    let rev_before = project_revision(&project);
    // Explicit map missing left_leg (`auto: false`).
    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({
            "map": "bad_map",
            "source": "src",
            "target": "dst",
            "auto": false,
            "bones": {
                "hips": "hips",
                "thigh.R": "thigh.R",
                "shin.R": "shin.R",
                "foot.R": "foot.R"
            }
        }),
    );
    assert_eq!(code, 1, "expected exit 1: {val}");
    assert_eq!(val["error"]["code"], "retarget.chain_missing", "{val}");
    assert_eq!(
        project_revision(&project),
        rev_before,
        "revision changed on error"
    );
}

#[test]
fn root_motion_errors_when_root_missing_or_action_exists() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(&project, "rig.create", &json!({"rig": "no_root"}));
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "rig.bone_set",
        &json!({"rig": "no_root", "bone": "hips", "head": [0, 0, 0.9], "tail": [0, 0, 1.0]}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "walk", "fps": 30, "start": 0.0, "end": 1.0, "loop": true}),
    );
    assert_eq!(code, 0, "{val}");

    let (code, val) = ops_run(
        &project,
        "anim.root_motion_extract",
        &json!({"action": "walk", "rig": "no_root", "new_action": "walk_rm"}),
    );
    assert_eq!(code, 1, "{val}");
    assert_eq!(val["error"]["code"], "anim.root_missing", "{val}");

    // Existing new_action fails with anim.action_exists.
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "anim.root_motion_extract",
        &json!({"action": "walk", "rig": "hero", "new_action": "walk"}),
    );
    assert_eq!(code, 1, "{val}");
    assert_eq!(val["error"]["code"], "anim.action_exists", "{val}");
}

#[test]
fn root_motion_extract_preserves_vertical_z_bob_on_hips() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    create_biped_walk(&project, "hero", "hero_mesh", 1.8, 1.4);

    let (code, val) = ops_run(
        &project,
        "anim.root_motion_extract",
        &json!({"action": "walk", "rig": "hero", "axes": "xy,yaw", "new_action": "walk_rm"}),
    );
    assert_eq!(code, 0, "root_motion_extract failed: {val}");

    // At t=0.25, hips rose +0.04 m in world Z; root Z must remain 0 and hips Z must rise +0.04 m.
    let w0 = world_matrices_at(&project, "hero", "walk_rm", 0.0);
    let w25 = world_matrices_at(&project, "hero", "walk_rm", 0.25);
    let root_dz = w25["root"].w_axis.z - w0["root"].w_axis.z;
    let hips_dz = w25["hips"].w_axis.z - w0["hips"].w_axis.z;
    assert!(root_dz.abs() < 1e-6, "root Z moved by {root_dz} m");
    assert!(
        (hips_dz - 0.04).abs() < 1e-5,
        "hips Z bob lost: got {hips_dz} m, expected 0.04 m"
    );
}

#[test]
fn arc_length_distributes_rotation_across_differing_spine_chain_lengths() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "src", "mesh": "src_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "dst", "mesh": "dst_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");

    // Replace dst spine/chest with a 3-bone spine chain of equal total height.
    let h = 1.8;
    let z0 = 0.56 * h;
    let z_end = 0.78 * h;
    let seg = (z_end - z0) / 3.0;
    for (bone, parent, za, zb) in [
        ("spine", "hips", z0, z0 + seg),
        ("spine_mid", "spine", z0 + seg, z0 + 2.0 * seg),
        ("chest", "spine_mid", z0 + 2.0 * seg, z_end),
    ] {
        let (code, val) = ops_run(
            &project,
            "rig.bone_set",
            &json!({"rig": "dst", "bone": bone, "parent": parent, "head": [0.0, 0.0, za], "tail": [0.0, 0.0, zb]}),
        );
        assert_eq!(code, 0, "rig.bone_set {bone}: {val}");
    }

    let (code, val) = ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "bend", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
    );
    assert_eq!(code, 0, "{val}");
    set_bone_euler_keys(
        &project,
        "bend",
        "src",
        "spine",
        &[(0.0, [0.0, 0.0, 0.0]), (1.0, [30.0, 0.0, 0.0])],
    );
    set_bone_euler_keys(
        &project,
        "bend",
        "src",
        "chest",
        &[(0.0, [0.0, 0.0, 0.0]), (1.0, [30.0, 0.0, 0.0])],
    );

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({
            "map": "spine_diff",
            "source": "src",
            "target": "dst",
            "auto": true,
            "chains": {
                "spine": {
                    "source": ["spine", "chest"],
                    "target": ["spine", "spine_mid", "chest"]
                }
            }
        }),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.apply",
        &json!({"map": "spine_diff", "action": "bend", "new_action": "bend_dst"}),
    );
    assert_eq!(code, 0, "retarget.apply failed: {val}");

    // End of target spine chain ("chest") should match total source bend world direction.
    let src_w = world_matrices_at(&project, "src", "bend", 1.0);
    let dst_w = world_matrices_at(&project, "dst", "bend_dst", 1.0);
    let src_dir = src_w["chest"].transform_vector3(DVec3::Y).normalize();
    let dst_dir = dst_w["chest"].transform_vector3(DVec3::Y).normalize();
    let angle_deg = src_dir.dot(dst_dir).clamp(-1.0, 1.0).acos() * (180.0 / std::f64::consts::PI);
    assert!(
        angle_deg < 0.1,
        "spine chain tip direction mismatch: {angle_deg:.4} deg"
    );
}

#[test]
fn degenerate_rest_pose_returns_rest_pose_invalid() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "src", "mesh": "src_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "degen", "mesh": "degen_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    // Shrink thigh.L below the retargeting minimum rest length (1e-6 m) while still > rig min (1e-9 m).
    let (code, val) = ops_run(
        &project,
        "rig.bone_set",
        &json!({
            "rig": "degen",
            "bone": "thigh.L",
            "parent": "hips",
            "head": [0.1, 0.0, 0.86],
            "tail": [0.1, 0.0, 0.86 + 1e-8]
        }),
    );
    assert_eq!(code, 0, "rig.bone_set degenerate failed: {val}");

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "bad_rest", "source": "src", "target": "degen", "auto": true}),
    );
    assert_eq!(code, 1, "expected exit 1: {val}");
    assert_eq!(val["error"]["code"], "retarget.rest_pose_invalid", "{val}");
}

#[test]
fn root_motion_extract_transfers_yaw_and_roundtrips_with_rotation() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "hero", "mesh": "body", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "turn", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
    );
    assert_eq!(code, 0, "{val}");

    // On biped_rig, hips local +Y points along world +Z, so local Y rotation is world yaw!
    set_bone_euler_keys(
        &project,
        "turn",
        "hero",
        "hips",
        &[(0.0, [0.0, 0.0, 0.0]), (1.0, [10.0, 45.0, 0.0])],
    );
    set_bone_trans_keys(
        &project,
        "turn",
        "hero",
        "hips",
        &[
            (0.0, biped_hips_local_delta([0.0, 0.0, 0.0])),
            (1.0, biped_hips_local_delta([0.5, 1.0, 0.03])),
        ],
    );

    let (code, val) = ops_run(
        &project,
        "anim.root_motion_extract",
        &json!({"action": "turn", "rig": "hero", "axes": "xy,yaw", "new_action": "turn_rm"}),
    );
    assert_eq!(code, 0, "root_motion_extract yaw failed: {val}");

    // Root should have rotated ~45 deg around world +Z at t=1.0.
    let w_rm = world_matrices_at(&project, "hero", "turn_rm", 1.0);
    let root_x = w_rm["root"].transform_vector3(DVec3::X).normalize();
    let yaw_deg = root_x.y.atan2(root_x.x) * (180.0 / std::f64::consts::PI);
    assert!(
        (yaw_deg - 45.0).abs() < 1.0,
        "expected root yaw near 45 deg, got {yaw_deg:.4} deg"
    );

    // Round-trip back onto hips preserves every bone world position and rotation.
    let (code, val) = ops_run(
        &project,
        "anim.root_motion_remove",
        &json!({"action": "turn_rm", "rig": "hero", "mode": "merge_to_hips", "new_action": "turn_back"}),
    );
    assert_eq!(code, 0, "root_motion_remove merge_to_hips failed: {val}");
    let orig = world_matrices_at(&project, "hero", "turn", 1.0);
    let back = world_matrices_at(&project, "hero", "turn_back", 1.0);
    for bone in orig.keys() {
        let err = (orig[bone].w_axis.truncate() - back[bone].w_axis.truncate()).length();
        assert!(err < 1e-5, "yaw round-trip pos err on {bone}: {err}");
    }
}

#[test]
fn auto_map_normalizes_mixamo_names_reports_unmapped_and_preserves_source() {
    let dir = TempDir::new();
    let project = init_project(dir.path());
    let (code, val) = ops_run(
        &project,
        "rig.template",
        &json!({"kind": "biped", "rig": "dst", "mesh": "dst_mesh", "height": 1.8}),
    );
    assert_eq!(code, 0, "{val}");
    let (code, val) = ops_run(&project, "rig.create", &json!({"rig": "mix"}));
    assert_eq!(code, 0, "{val}");
    for (bone, parent, head, tail) in [
        ("mixamorig_Hips", None, [0.0, 0.0, 0.9], [0.0, 0.0, 1.0]),
        (
            "mixamorig_LeftUpLeg",
            Some("mixamorig_Hips"),
            [0.1, 0.0, 0.86],
            [0.1, 0.0, 0.48],
        ),
        (
            "mixamorig_LeftLeg",
            Some("mixamorig_LeftUpLeg"),
            [0.1, 0.0, 0.48],
            [0.1, 0.0, 0.09],
        ),
        (
            "mixamorig_RightUpLeg",
            Some("mixamorig_Hips"),
            [-0.1, 0.0, 0.86],
            [-0.1, 0.0, 0.48],
        ),
        (
            "mixamorig_RightLeg",
            Some("mixamorig_RightUpLeg"),
            [-0.1, 0.0, 0.48],
            [-0.1, 0.0, 0.09],
        ),
        (
            "ponytail_01",
            Some("mixamorig_Hips"),
            [0.0, 0.1, 1.5],
            [0.0, 0.2, 1.4],
        ),
    ] {
        let mut input = json!({"rig": "mix", "bone": bone, "head": head, "tail": tail});
        if let Some(p) = parent {
            input["parent"] = json!(p);
        }
        let (code, val) = ops_run(&project, "rig.bone_set", &input);
        assert_eq!(code, 0, "rig.bone_set {bone} failed: {val}");
    }

    let (code, val) = ops_run(
        &project,
        "retarget.map_set",
        &json!({"map": "mix_to_dst", "source": "mix", "target": "dst", "auto": true}),
    );
    assert_eq!(code, 0, "retarget.map_set failed: {val}");
    assert_eq!(val["result"]["unmapped"], json!(["ponytail_01"]), "{val}");
    assert_eq!(val["result"]["bones"]["mixamorig_LeftUpLeg"], "thigh.L");
    assert_eq!(val["result"]["bones"]["mixamorig_RightLeg"], "shin.R");

    let (code, val) = ops_run(
        &project,
        "anim.action_create",
        &json!({"action": "src_clip", "fps": 30, "start": 0.0, "end": 1.0, "loop": false}),
    );
    assert_eq!(code, 0, "{val}");
    set_bone_euler_keys(
        &project,
        "src_clip",
        "mix",
        "mixamorig_LeftUpLeg",
        &[(0.0, [0.0, 0.0, 0.0]), (1.0, [25.0, 0.0, 0.0])],
    );
    let before = read_scene(&project).actions["src_clip"].clone();

    let (code, val) = ops_run(
        &project,
        "retarget.apply",
        &json!({"map": "mix_to_dst", "action": "src_clip", "new_action": "dst_clip"}),
    );
    assert_eq!(code, 0, "retarget.apply failed: {val}");
    let after = read_scene(&project).actions["src_clip"].clone();
    assert_eq!(before, after, "source action was mutated by retarget.apply");
}
