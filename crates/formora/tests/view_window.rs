//! Headless acceptance tests for issue #203 (`0.9-09` inspection viewer & annotations).
//!
//! Never opens an OS window (AGENTS.md Rule 6).
use formora_core::error::{Code, Error};
use formora_core::scene::Scene;
use formora_render::view::{
    DiagnosticKind, NEAR_PLANE, ViewCamera, ViewMode, ViewOverlays, ViewSession, ViewState,
    render_diagnostic_frame, render_view_frame,
};
use serde_json::{Value, json};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-view-window-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
        cmd.args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let p = self.path(name);
        let out = self.run(&["project", "init", "--project", p.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "project init failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        p
    }

    fn create_cube(&self, project: &Path, id: &str) {
        let out = self.run(&[
            "scene",
            "create",
            "--project",
            project.to_str().unwrap(),
            "--id",
            id,
            "--kind",
            "cube",
        ]);
        assert!(
            out.status.success(),
            "scene create failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json_out(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout was not JSON ({e}):\nstdout: {text}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    assert_eq!(info.color_type, png::ColorType::Rgba);
    (info.width, info.height, buf)
}

#[test]
fn ac1_view_snapshot_1280x800_is_valid_and_bit_identical() {
    let ws = Workspace::new();
    let project = ws.init_project("room.formora");
    ws.create_cube(&project, "table");

    let out1 = ws.path("snap1.png");
    let out2 = ws.path("snap2.png");
    let r1 = ws.run(&[
        "view",
        "snapshot",
        "--project",
        project.to_str().unwrap(),
        "--width",
        "1280",
        "--height",
        "800",
        "--output",
        out1.to_str().unwrap(),
    ]);
    let r2 = ws.run(&[
        "view",
        "snapshot",
        "--project",
        project.to_str().unwrap(),
        "--width",
        "1280",
        "--height",
        "800",
        "--output",
        out2.to_str().unwrap(),
    ]);
    assert_eq!(
        r1.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&r1.stdout)
    );
    assert_eq!(
        r2.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&r2.stdout)
    );

    let j1 = json_out(&r1);
    assert_eq!(j1["ok"], true);
    assert_eq!(j1["result"]["width"], 1280);
    assert_eq!(j1["result"]["height"], 800);

    let bytes1 = fs::read(&out1).unwrap();
    let bytes2 = fs::read(&out2).unwrap();
    let (w, h, _) = decode_png_rgba(&bytes1);
    assert_eq!((w, h), (1280, 800));
    assert_eq!(
        bytes1, bytes2,
        "two snapshots with same input must be bit-identical"
    );
}

#[test]
fn ac2_object_id_mode_center_pixel_maps_to_selected_cube_id() {
    let ws = Workspace::new();
    let project = ws.init_project("pick.formora");
    ws.create_cube(&project, "target_cube");

    let state = json!({
        "mode": "object_id",
        "selected": "target_cube",
        "overlays": {
            "grid": true,
            "selection_outline": true,
            "annotations": true,
            "hud": true
        }
    });
    let state_path = ws.path("view.json");
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let out_png = ws.path("id.png");
    let res = ws.run(&[
        "view",
        "snapshot",
        "--project",
        project.to_str().unwrap(),
        "--state",
        state_path.to_str().unwrap(),
        "--width",
        "1280",
        "--height",
        "800",
        "--output",
        out_png.to_str().unwrap(),
    ]);
    assert_eq!(
        res.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&res.stdout)
    );
    let j = json_out(&res);
    let id_map = j["result"]["object_id_map"]
        .as_object()
        .expect("object_id_map must be present in object_id mode");

    let (w, h, rgba) = decode_png_rgba(&fs::read(&out_png).unwrap());
    assert_eq!((w, h), (1280, 800));
    let off = (((h / 2) * w + (w / 2)) * 4) as usize;
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        rgba[off],
        rgba[off + 1],
        rgba[off + 2]
    );
    assert_eq!(
        id_map.get(&hex).and_then(Value::as_str),
        Some("target_cube"),
        "center pixel {hex} should resolve to target_cube in {id_map:?}"
    );
}

#[test]
fn ac3_orbit_360_returns_within_1e9_and_zoom_clamps_above_near_plane() {
    let mut cam = ViewCamera {
        entity: None,
        target: [1.0, -2.0, 0.5],
        azimuth_degrees: 35.0,
        elevation_degrees: 22.0,
        distance: 4.0,
        fov_degrees: 50.0,
    };
    let start = cam.position();
    for _ in 0..360 {
        cam.orbit(1.0, 0.0);
    }
    let after = cam.position();
    let drift = (after - start).length();
    assert!(
        drift < 1e-9,
        "orbit 360 drift {drift} m exceeded 1e-9 m (start={start:?}, after={after:?})"
    );

    cam.zoom_by_factor(0.0001);
    assert_eq!(NEAR_PLANE, 0.01);
    assert!(
        cam.distance > NEAR_PLANE,
        "distance {} must stay strictly above near plane {}",
        cam.distance,
        NEAR_PLANE
    );
    cam.zoom_by_delta(100.0);
    assert!(
        cam.distance > NEAR_PLANE,
        "distance {} must stay strictly above near plane {}",
        cam.distance,
        NEAR_PLANE
    );
}

#[test]
fn ac4_and_ac5_session_reloads_within_1s_without_locking_cli_edits() {
    let ws = Workspace::new();
    let project = ws.init_project("live.formora");
    ws.create_cube(&project, "box_a");

    let mut session = ViewSession::open(&project, ViewState::default()).unwrap();
    let initial_rev = session.revision();
    session.orbit(45.0, 10.0);
    session.pan(0.5, -0.25);
    session.zoom_by_delta(0.5);
    let saved_camera = session.state().camera.clone();

    // AC 5: CLI scene edits must succeed with zero project.locked while session is open.
    let edit_out = ws.run(&[
        "scene",
        "create",
        "--project",
        project.to_str().unwrap(),
        "--id",
        "box_b",
        "--kind",
        "cube",
    ]);
    assert_eq!(
        edit_out.status.code(),
        Some(0),
        "CLI edit failed while ViewSession open: {}",
        String::from_utf8_lossy(&edit_out.stdout)
    );
    let edit_json = json_out(&edit_out);
    assert_eq!(edit_json["ok"], true);
    let expected_rev = edit_json["revision"].as_u64().unwrap();
    assert!(expected_rev > initial_rev);

    // AC 4: Offscreen poll picks up the new revision within < 1 s while preserving camera.
    let start = Instant::now();
    let mut reloaded = false;
    while start.elapsed() < Duration::from_secs(1) {
        if session.poll_if_due(Instant::now()) {
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(reloaded, "ViewSession did not reload within 1 second");
    assert_eq!(session.revision(), expected_rev);
    assert_eq!(session.state().camera, saved_camera);
    assert!(session.scene().entities.contains_key("box_b"));
}

#[test]
fn ac6_annotation_length_limit_revision_increment_and_list() {
    let ws = Workspace::new();
    let project = ws.init_project("notes.formora");
    ws.create_cube(&project, "chair");

    let rev_before = json_out(&ws.run(&[
        "project",
        "info",
        "--project",
        project.to_str().unwrap(),
    ]))["result"]["revision"]
        .as_u64()
        .unwrap();

    // 2,001 characters -> annotation.too_long, revision unchanged.
    let too_long = "桌".repeat(2001);
    let bad = ws.run(&[
        "annotation",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--entity",
        "chair",
        "--text",
        &too_long,
    ]);
    assert_eq!(bad.status.code(), Some(1));
    let bad_json = json_out(&bad);
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["error"]["code"], "annotation.too_long");

    let rev_after_bad = json_out(&ws.run(&[
        "project",
        "info",
        "--project",
        project.to_str().unwrap(),
    ]))["result"]["revision"]
        .as_u64()
        .unwrap();
    assert_eq!(rev_after_bad, rev_before);

    // Exactly 2,000 characters succeeds and increments revision by 1.
    let exact = "a".repeat(2000);
    let ok = ws.run(&[
        "annotation",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--entity",
        "chair",
        "--position",
        "0.5,0.2,1.0",
        "--text",
        &exact,
    ]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    let ok_json = json_out(&ok);
    assert_eq!(ok_json["revision"], rev_before + 1);

    let list_out = ws.run(&[
        "annotation",
        "list",
        "--project",
        project.to_str().unwrap(),
        "--entity",
        "chair",
    ]);
    assert_eq!(list_out.status.code(), Some(0));
    let list_json = json_out(&list_out);
    assert_eq!(list_json["result"]["total"], 1);
    assert_eq!(list_json["result"]["annotations"][0]["entity"], "chair");
    assert_eq!(list_json["result"]["annotations"][0]["text"], exact);

    let missing = ws.run(&[
        "annotation",
        "list",
        "--project",
        project.to_str().unwrap(),
        "--entity",
        "no_such",
    ]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(json_out(&missing)["error"]["code"], "entity.not_found");
}

#[test]
fn ac7_view_open_without_display_returns_view_no_display_exit_1() {
    let ws = Workspace::new();
    let project = ws.init_project("headless.formora");
    ws.create_cube(&project, "cube");

    let out = ws.run_env(
        &["view", "open", "--project", project.to_str().unwrap()],
        &[("FORMORA_NO_DISPLAY", "1")],
    );
    assert_eq!(out.status.code(), Some(1));
    let j = json_out(&out);
    assert_eq!(j["ok"], false);
    assert_eq!(j["operation"], "view.open");
    assert_eq!(j["error"]["code"], "view.no_display");
}

#[test]
fn snapshot_rejects_missing_entity_and_renders_all_modes_and_design_states() {
    let ws = Workspace::new();
    let empty = ws.init_project("empty.formora");

    // Empty project renders cleanly instead of failing.
    let empty_png = ws.path("empty.png");
    let empty_out = ws.run(&[
        "view",
        "snapshot",
        "--project",
        empty.to_str().unwrap(),
        "--width",
        "640",
        "--height",
        "400",
        "--output",
        empty_png.to_str().unwrap(),
    ]);
    assert_eq!(
        empty_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&empty_out.stdout)
    );
    assert_eq!(json_out(&empty_out)["result"]["entity_count"], 0);
    let (ew, eh, _) = decode_png_rgba(&fs::read(&empty_png).unwrap());
    assert_eq!((ew, eh), (640, 400));

    // Missing selected entity returns entity.not_found.
    let missing_sel = ws.run(&[
        "view",
        "snapshot",
        "--project",
        empty.to_str().unwrap(),
        "--state",
        r#"{"selected":"ghost"}"#,
        "--output",
        ws.path("missing.png").to_str().unwrap(),
    ]);
    assert_eq!(missing_sel.status.code(), Some(1));
    assert_eq!(json_out(&missing_sel)["error"]["code"], "entity.not_found");

    // Missing camera entity returns entity.not_found.
    let missing_cam = ws.run(&[
        "view",
        "snapshot",
        "--project",
        empty.to_str().unwrap(),
        "--state",
        r#"{"camera":{"entity":"ghost_cam"}}"#,
        "--output",
        ws.path("missing_cam.png").to_str().unwrap(),
    ]);
    assert_eq!(missing_cam.status.code(), Some(1));
    assert_eq!(json_out(&missing_cam)["error"]["code"], "entity.not_found");

    // All 4 display modes produce valid PNGs of requested dimensions.
    let project = ws.init_project("modes.formora");
    ws.create_cube(&project, "box");
    ws.run(&[
        "annotation",
        "add",
        "--project",
        project.to_str().unwrap(),
        "--entity",
        "box",
        "--position",
        "0,0,0.6",
        "--text",
        "top face",
    ]);
    for mode in ["shaded", "wireframe", "normal", "object_id"] {
        let out_file = ws.path(&format!("{mode}.png"));
        let state = format!(r#"{{"mode":"{mode}","selected":"box"}}"#);
        let res = ws.run(&[
            "view",
            "snapshot",
            "--project",
            project.to_str().unwrap(),
            "--state",
            &state,
            "--width",
            "640",
            "--height",
            "400",
            "--output",
            out_file.to_str().unwrap(),
        ]);
        assert_eq!(
            res.status.code(),
            Some(0),
            "mode {mode}: {}",
            String::from_utf8_lossy(&res.stdout)
        );
        let (w, h, _) = decode_png_rgba(&fs::read(&out_file).unwrap());
        assert_eq!((w, h), (640, 400));
    }

    // Diagnostic states (load error & no-GPU/no-display) produce valid deterministic PNGs.
    let err_frame = render_diagnostic_frame(
        "broken.formora",
        640,
        400,
        DiagnosticKind::LoadError,
        &Error::new(Code::ProjectCorrupt, "/entities/a", "invalid entity"),
    );
    let (lw, lh, _) = decode_png_rgba(&err_frame.encode_png().unwrap());
    assert_eq!((lw, lh), (640, 400));

    let gpu_frame = render_diagnostic_frame(
        "room.formora",
        640,
        400,
        DiagnosticKind::NoGpu,
        &Error::new(Code::RenderNoAdapter, "", "no graphics adapter"),
    );
    let (gw, gh, _) = decode_png_rgba(&gpu_frame.encode_png().unwrap());
    assert_eq!((gw, gh), (640, 400));

    // Shared frame renderer produces deterministic output for empty scene directly.
    let scene = Scene::default();
    let state = ViewState {
        mode: ViewMode::Shaded,
        overlays: ViewOverlays::default(),
        ..ViewState::default()
    };
    let f1 = render_view_frame("empty.formora", &scene, &state, 320, 200, false)
        .unwrap()
        .buffer
        .encode_png()
        .unwrap();
    let f2 = render_view_frame("empty.formora", &scene, &state, 320, 200, false)
        .unwrap()
        .buffer
        .encode_png()
        .unwrap();
    assert_eq!(f1, f2);
}

#[test]
fn engine_gpu_without_adapter_returns_render_no_adapter() {
    let ws = Workspace::new();
    let project = ws.init_project("gpu.formora");
    ws.create_cube(&project, "box");

    let out = ws.run(&[
        "view",
        "snapshot",
        "--project",
        project.to_str().unwrap(),
        "--engine",
        "gpu",
        "--output",
        ws.path("gpu.png").to_str().unwrap(),
    ]);
    let j = json_out(&out);
    if out.status.code() == Some(1) {
        assert_eq!(j["error"]["code"], "render.no_adapter");
    } else {
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(j["result"]["engine"], "gpu");
    }
}

#[test]
fn regression_355_grid_near_camera_plane_does_not_overflow_draw_line() {
    let scene = Scene::default();
    // Place the camera extremely close to the grid plane so projected grid endpoints
    // exceed i32::MAX / i32::MIN while clip.w remains tiny and positive.
    let state = ViewState {
        camera: ViewCamera {
            entity: None,
            target: [0.0, 0.0, 0.0],
            azimuth_degrees: 0.0,
            elevation_degrees: 0.0,
            distance: 0.02,
            fov_degrees: 50.0,
        },
        mode: ViewMode::Shaded,
        selected: None,
        overlays: ViewOverlays {
            grid: true,
            selection_outline: true,
            annotations: true,
            hud: true,
        },
    };
    let frame = render_view_frame("grid.formora", &scene, &state, 320, 200, false)
        .expect("grid near camera plane must not panic or fail");
    let (w, h, _) = decode_png_rgba(&frame.buffer.encode_png().unwrap());
    assert_eq!((w, h), (320, 200));

    // Place a huge box face at distance 5e-6 from the eye (clip.w > 1e-6) so projected
    // corner X coordinates exceed +/- 1e11 and saturate i32::MIN / i32::MAX.
    let mut big_scene = Scene::default();
    big_scene.entities.insert(
        "huge_box".into(),
        formora_core::scene::Entity {
            name: "huge_box".into(),
            parent: None,
            transform: formora_core::scene::Transform {
                translation: [0.0, 0.0, 0.0],
                ..Default::default()
            },
            content: formora_core::scene::EntityKind::Mesh {
                geometry: formora_core::scene::Geometry::Cube {
                    size: [20_000_000_000.0, 2.0, 2.0],
                },
                material: None,
            },
        },
    );
    let sel_state = ViewState {
        camera: ViewCamera {
            entity: None,
            target: [0.0, 0.0, 0.0],
            azimuth_degrees: 0.0,
            elevation_degrees: 0.0,
            distance: 1.011,
            fov_degrees: 50.0,
        },
        mode: ViewMode::Shaded,
        selected: Some("huge_box".into()),
        overlays: ViewOverlays {
            grid: true,
            selection_outline: true,
            annotations: true,
            hud: true,
        },
    };
    let frame2 = render_view_frame("huge.formora", &big_scene, &sel_state, 320, 200, false)
        .expect("selection box near camera plane must not panic");
    let (w2, h2, _) = decode_png_rgba(&frame2.buffer.encode_png().unwrap());
    assert_eq!((w2, h2), (320, 200));
}

#[test]
fn regression_355_singular_camera_entity_returns_scene_invalid() {
    let mut scene = Scene::default();
    scene.entities.insert(
        "singular_cam".into(),
        formora_core::scene::Entity {
            name: "singular_cam".into(),
            parent: None,
            transform: formora_core::scene::Transform::default(),
            content: formora_core::scene::EntityKind::Camera {
                vertical_fov_degrees: 50.0,
                near: 0.1,
                far: 100.0,
            },
        },
    );
    let mut evaluated = formora_core::operation::Registry::new()
        .evaluate(&scene)
        .unwrap();
    // Inject a singular world matrix directly on the evaluated camera element so
    // ViewCamera::to_render_camera hits the determinant guard instead of panicking.
    evaluated.elements.get_mut("singular_cam").unwrap().world = [
        [0.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let cam = ViewCamera {
        entity: Some("singular_cam".into()),
        ..ViewCamera::default()
    };
    let err = cam
        .to_render_camera(&evaluated, 320, 200, "/state/camera")
        .err()
        .expect("singular camera transform must return SceneInvalid");
    assert_eq!(err.code, Code::SceneInvalid);
    assert!(
        err.message.contains("singular"),
        "expected singular transform message, got: {}",
        err.message
    );
}
