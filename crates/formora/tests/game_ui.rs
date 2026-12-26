//! End-to-end CLI tests for #180: declarative game UI (`ui.set`, `ui.layout`, `ui.render`),
//! `play.run` `ui.press` input action, and `robot_course` template HUD (Epic #7 Step 7).
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-game-ui-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ws = Self(dir);
        let (code, val) = ws.run(&["project", "init", "--project", "course.formora"]);
        assert_eq!(code, 0, "project init failed: {val}");
        ws
    }

    fn empty_dir(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-game-ui-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn write_json(&self, rel: &str, value: &Value) -> PathBuf {
        let p = self.path(rel);
        fs::write(&p, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        p
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .output()
            .expect("run formora");
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (exit {code}): {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, json)
    }

    fn op(&self, name: &str, input: Value) -> Value {
        let in_path = self.write_json("tmp_input.json", &input);
        let in_s = in_path.to_string_lossy();
        let (code, val) = self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "course.formora",
            "--input",
            &in_s,
        ]);
        assert_eq!(code, 0, "{name} failed (exit {code}): {val}");
        assert_eq!(val["ok"], true, "{name}: {val}");
        val
    }

    fn op_err(&self, name: &str, input: Value, expected_code: &str) -> Value {
        let in_path = self.write_json("tmp_input.json", &input);
        let in_s = in_path.to_string_lossy();
        let (code, val) = self.run(&[
            "ops",
            "run",
            name,
            "--project",
            "course.formora",
            "--input",
            &in_s,
        ]);
        assert_eq!(code, 1, "{name} expected exit 1, got {code}: {val}");
        assert_eq!(val["ok"], false, "{name}: {val}");
        assert_eq!(
            val["error"]["code"], expected_code,
            "{name} expected {expected_code}: {val}"
        );
        val
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn find_node<'a>(layout: &'a Value, id: &str) -> &'a Value {
    layout["result"]["nodes"]
        .as_array()
        .expect("nodes array")
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("node {id:?} not found in {layout}"))
}

fn decode_png(path: &std::path::Path) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).expect("open png");
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("read png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("buf size")];
    let info = reader.next_frame(&mut buf).expect("decode frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [
        pixels[idx],
        pixels[idx + 1],
        pixels[idx + 2],
        pixels[idx + 3],
    ]
}

// AC #1: Top-right anchor, margin 16, width 200 -> x=1704 at 1920x1080 (+-0.5 px);
// at 1280x720 -> width=133.33 (+-0.5 px) and x=1136 (+-0.5 px).
#[test]
fn ac1_top_right_anchor_scales_proportionally_by_height() {
    let ws = Workspace::new("ac1");
    let doc = json!({
        "id": "hud",
        "root": {
            "id": "top_panel",
            "kind": "panel",
            "anchor": "top_right",
            "margin": 16,
            "width": 200,
            "height": 80,
            "color": [0.2, 0.3, 0.4, 1.0]
        }
    });
    ws.write_json("hud.json", &doc);
    let (code, set_res) = ws.run(&[
        "ui",
        "set",
        "--project",
        "course.formora",
        "--input",
        "hud.json",
    ]);
    assert_eq!(code, 0, "{set_res}");

    let (code, layout_1080) = ws.run(&[
        "ui",
        "layout",
        "--project",
        "course.formora",
        "--id",
        "hud",
        "--width",
        "1920",
        "--height",
        "1080",
    ]);
    assert_eq!(code, 0, "{layout_1080}");
    let rect_1080 = find_node(&layout_1080, "top_panel")["rect"]
        .as_array()
        .unwrap();
    let x_1080 = rect_1080[0].as_f64().unwrap();
    let w_1080 = rect_1080[2].as_f64().unwrap();
    assert!((x_1080 - 1704.0).abs() <= 0.5, "got x={x_1080}");
    assert!((w_1080 - 200.0).abs() <= 0.5, "got w={w_1080}");

    let (code, layout_720) = ws.run(&[
        "ui",
        "layout",
        "--project",
        "course.formora",
        "--id",
        "hud",
        "--width",
        "1280",
        "--height",
        "720",
    ]);
    assert_eq!(code, 0, "{layout_720}");
    let rect_720 = find_node(&layout_720, "top_panel")["rect"]
        .as_array()
        .unwrap();
    let x_720 = rect_720[0].as_f64().unwrap();
    let w_720 = rect_720[2].as_f64().unwrap();
    assert!((w_720 - 133.333_333).abs() <= 0.5, "got w={w_720}");
    assert!((x_720 - 1136.0).abs() <= 0.5, "got x={x_720}");
}

// AC #2: row with three fixed-width nodes and spacing 8 -> x advances by width + 8.
#[test]
fn ac2_row_layout_advances_x_by_width_plus_spacing() {
    let ws = Workspace::new("ac2");
    ws.op(
        "ui.set",
        json!({
            "id": "toolbar",
            "root": {
                "id": "row_box",
                "kind": "panel",
                "layout": "row",
                "spacing": 8,
                "width": 500,
                "height": 60,
                "children": [
                    {"id": "n1", "kind": "panel", "width": 100, "height": 40},
                    {"id": "n2", "kind": "panel", "width": 120, "height": 40},
                    {"id": "n3", "kind": "panel", "width": 80, "height": 40}
                ]
            }
        }),
    );
    let layout = ws.op(
        "ui.layout",
        json!({"id": "toolbar", "width": 1920, "height": 1080}),
    );
    let x1 = find_node(&layout, "n1")["rect"][0].as_f64().unwrap();
    let x2 = find_node(&layout, "n2")["rect"][0].as_f64().unwrap();
    let x3 = find_node(&layout, "n3")["rect"][0].as_f64().unwrap();
    assert!((x2 - x1 - (100.0 + 8.0)).abs() <= 1e-6, "{x1}, {x2}");
    assert!((x3 - x2 - (120.0 + 8.0)).abs() <= 1e-6, "{x2}, {x3}");
}

// Column layout also advances y by height + spacing.
#[test]
fn column_layout_advances_y_by_height_plus_spacing() {
    let ws = Workspace::new("col");
    ws.op(
        "ui.set",
        json!({
            "id": "menu",
            "root": {
                "id": "col_box",
                "kind": "panel",
                "layout": "column",
                "spacing": 10,
                "padding": [6, 6, 6, 6],
                "width": 220,
                "height": 200,
                "children": [
                    {"id": "c1", "kind": "panel", "width": 180, "height": 30},
                    {"id": "c2", "kind": "panel", "width": 180, "height": 45},
                    {"id": "c3", "kind": "panel", "width": 180, "height": 20}
                ]
            }
        }),
    );
    let layout = ws.op(
        "ui.layout",
        json!({"id": "menu", "width": 1920, "height": 1080}),
    );
    let y1 = find_node(&layout, "c1")["rect"][1].as_f64().unwrap();
    let y2 = find_node(&layout, "c2")["rect"][1].as_f64().unwrap();
    let y3 = find_node(&layout, "c3")["rect"][1].as_f64().unwrap();
    assert!((y1 - 6.0).abs() <= 1e-6, "y1={y1}");
    assert!((y2 - y1 - (30.0 + 10.0)).abs() <= 1e-6, "{y1}, {y2}");
    assert!((y3 - y2 - (45.0 + 10.0)).abs() <= 1e-6, "{y2}, {y3}");
}

// AC #3: coins changes from 0 to 3 -> layout text is "金幣 3" and missing glyph emits warning.
#[test]
fn ac3_variable_binding_resolves_cjk_text_and_warns_missing_glyph() {
    let ws = Workspace::new("ac3");
    ws.op(
        "game.set_component",
        json!({"component": "variable", "name": "coins", "value": 0}),
    );
    ws.op(
        "ui.set",
        json!({
            "id": "hud",
            "root": {
                "id": "coins_label",
                "kind": "text",
                "text": "金幣 {coins}",
                "font_size": 24,
                "color": [1.0, 1.0, 1.0, 1.0]
            }
        }),
    );
    let inputs = ws.write_json(
        "coins.inputs.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 5, "action": "set_variable", "value": {"name": "coins", "value": 3}}
            ]
        }),
    );
    let inputs_s = inputs.to_string_lossy().into_owned();

    let before = ws.op(
        "ui.layout",
        json!({"id": "hud", "width": 1280, "height": 720, "at_tick": 0, "input_log": inputs_s}),
    );
    assert_eq!(find_node(&before, "coins_label")["text"], "金幣 0");
    assert!(
        before["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "ui.missing_glyph"),
        "expected ui.missing_glyph warning: {before}"
    );

    let after = ws.op(
        "ui.layout",
        json!({"id": "hud", "width": 1280, "height": 720, "at_tick": 10, "input_log": inputs_s}),
    );
    assert_eq!(find_node(&after, "coins_label")["text"], "金幣 3");

    let out_png = ws.path("coins.png");
    let rendered = ws.op(
        "ui.render",
        json!({
            "id": "hud",
            "width": 640,
            "height": 360,
            "at_tick": 10,
            "input_log": inputs_s,
            "output": out_png.to_string_lossy()
        }),
    );
    assert!(
        rendered["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "ui.missing_glyph"),
        "expected ui.missing_glyph warning on render: {rendered}"
    );
    assert!(out_png.is_file());
}

// AC #4: ui.press emits event exactly once; pressing disabled or hidden button fails with ui.not_interactable.
#[test]
fn ac4_ui_press_emits_once_and_rejects_disabled_or_hidden_buttons() {
    let ws = Workspace::new("ac4");
    ws.op(
        "ui.set",
        json!({
            "id": "menu",
            "root": {
                "id": "panel",
                "kind": "panel",
                "layout": "column",
                "width": 300,
                "height": 200,
                "children": [
                    {
                        "id": "play_btn",
                        "kind": "button",
                        "width": 200,
                        "height": 40,
                        "text": "Play",
                        "on_press": "menu.play",
                        "on_press_payload": {"slot": 1}
                    },
                    {
                        "id": "disabled_btn",
                        "kind": "button",
                        "width": 200,
                        "height": 40,
                        "text": "Disabled",
                        "enabled": false,
                        "on_press": "menu.disabled"
                    },
                    {
                        "id": "hidden_btn",
                        "kind": "button",
                        "width": 200,
                        "height": 40,
                        "text": "Hidden",
                        "visible": false,
                        "on_press": "menu.hidden"
                    }
                ]
            }
        }),
    );

    let press_ok = ws.write_json(
        "press_ok.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 3, "action": "ui.press", "value": {"ui": "menu", "node": "play_btn"}}
            ]
        }),
    );
    let run_ok = ws.op(
        "play.run",
        json!({"ticks": 10, "seed": 7, "input_log": press_ok.to_string_lossy()}),
    );
    assert_eq!(run_ok["ok"], true, "{run_ok}");
    let evs = ws.op(
        "play.events",
        json!({"ticks": 10, "seed": 7, "input_log": press_ok.to_string_lossy(), "name": "menu.play"}),
    );
    assert_eq!(evs["result"]["total_events"], 1, "{evs}");
    assert_eq!(evs["result"]["events"][0]["tick"], 3, "{evs}");
    assert_eq!(evs["result"]["events"][0]["payload"]["slot"], 1, "{evs}");

    let press_disabled = ws.write_json(
        "press_disabled.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 1, "action": "ui.press", "value": {"ui": "menu", "node": "disabled_btn"}}
            ]
        }),
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 5, "seed": 7, "input_log": press_disabled.to_string_lossy()}),
        "ui.not_interactable",
    );

    let press_hidden = ws.write_json(
        "press_hidden.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 1, "action": "ui.press", "value": {"ui": "menu", "node": "hidden_btn"}}
            ]
        }),
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 5, "seed": 7, "input_log": press_hidden.to_string_lossy()}),
        "ui.not_interactable",
    );

    let press_missing = ws.write_json(
        "press_missing.json",
        &json!({
            "schema_version": 1,
            "events": [
                {"tick": 1, "action": "ui.press", "value": {"ui": "menu", "node": "ghost"}}
            ]
        }),
    );
    ws.op_err(
        "play.run",
        json!({"ticks": 5, "seed": 7, "input_log": press_missing.to_string_lossy()}),
        "ui.unknown_node",
    );
}

// AC #5: Pure red panel PNG has center pixel (255, 0, 0, 255) and 1 px outside has alpha == 0.
#[test]
fn ac5_pure_red_panel_png_exact_pixels_and_transparent_exterior() {
    let ws = Workspace::new("ac5");
    ws.op(
        "ui.set",
        json!({
            "id": "red",
            "root": {
                "id": "red_panel",
                "kind": "panel",
                "anchor": "top_left",
                "x": 100,
                "y": 50,
                "width": 200,
                "height": 100,
                "color": [1.0, 0.0, 0.0, 1.0]
            }
        }),
    );
    let out_png = ws.path("red.png");
    let (code, rendered) = ws.run(&[
        "ui",
        "render",
        "--project",
        "course.formora",
        "--id",
        "red",
        "--width",
        "1920",
        "--height",
        "1080",
        "--output",
        &out_png.to_string_lossy(),
    ]);
    assert_eq!(code, 0, "{rendered}");
    let (w, h, pixels) = decode_png(&out_png);
    assert_eq!((w, h), (1920, 1080));
    assert_eq!(pixel(&pixels, w, 200, 100), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, w, 100, 50), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, w, 299, 149), [255, 0, 0, 255]);
    // 1 px outside on all four sides must have alpha == 0.
    assert_eq!(pixel(&pixels, w, 99, 100)[3], 0);
    assert_eq!(pixel(&pixels, w, 300, 100)[3], 0);
    assert_eq!(pixel(&pixels, w, 200, 49)[3], 0);
    assert_eq!(pixel(&pixels, w, 200, 150)[3], 0);
}

// AC #6 & limits: duplicate_id, too_deep (depth 33), depth 32 ok, unknown_node, unknown_variable, invalid_size.
#[test]
fn ac6_validation_limits_and_error_codes() {
    let ws = Workspace::new("ac6");

    // Duplicate ID.
    ws.op_err(
        "ui.set",
        json!({
            "id": "dup",
            "root": {
                "id": "same",
                "kind": "panel",
                "children": [{"id": "same", "kind": "text", "text": "hi"}]
            }
        }),
        "ui.duplicate_id",
    );

    // Build nested tree of given depth (root = 1).
    let build_depth = |depth: usize| -> Value {
        let mut node = json!({"id": format!("d{depth}"), "kind": "panel"});
        for i in (1..depth).rev() {
            node = json!({"id": format!("d{i}"), "kind": "panel", "children": [node]});
        }
        node
    };

    // Depth 32 succeeds.
    ws.op("ui.set", json!({"id": "ok32", "root": build_depth(32)}));

    // Depth 33 fails with ui.too_deep.
    ws.op_err(
        "ui.set",
        json!({"id": "bad33", "root": build_depth(33)}),
        "ui.too_deep",
    );

    // 2001 nodes exceeds limit of 2000.
    let children_2000: Vec<Value> = (0..2000)
        .map(|i| json!({"id": format!("n{i}"), "kind": "panel"}))
        .collect();
    ws.op_err(
        "ui.set",
        json!({"id": "big", "root": {"id": "root", "kind": "panel", "children": children_2000}}),
        "limit.exceeded",
    );

    // Unknown node kind.
    ws.op_err(
        "ui.set",
        json!({"id": "unk", "root": {"id": "r", "kind": "slider"}}),
        "ui.unknown_node",
    );

    // Unknown variable binding.
    ws.op_err(
        "ui.set",
        json!({"id": "badvar", "root": {"id": "r", "kind": "text", "text": "HP {missing_hp}"}}),
        "ui.unknown_variable",
    );

    // Invalid viewport sizes (0 and 8193).
    ws.op_err(
        "ui.layout",
        json!({"id": "ok32", "width": 0, "height": 720}),
        "ui.invalid_size",
    );
    ws.op_err(
        "ui.layout",
        json!({"id": "ok32", "width": 8193, "height": 720}),
        "ui.invalid_size",
    );
    ws.op_err(
        "ui.render",
        json!({"id": "ok32", "width": 1280, "height": 0, "output": ws.path("x.png").to_string_lossy()}),
        "ui.invalid_size",
    );
    ws.op_err(
        "ui.render",
        json!({"id": "ok32", "width": 1280, "height": 8193, "output": ws.path("x.png").to_string_lossy()}),
        "ui.invalid_size",
    );
}

// Progress bar, ASCII text pixels, and image asset rendering.
#[test]
fn render_bar_ascii_text_and_image_asset() {
    let ws = Workspace::new("widgets");
    ws.op(
        "game.set_component",
        json!({"component": "variable", "name": "hp", "value": 50}),
    );
    let img_res = ws.op(
        "paint.image_create",
        json!({"image": "badge", "width": 4, "height": 4, "color": [0.0, 0.0, 1.0, 1.0]}),
    );
    assert_eq!(img_res["ok"], true, "{img_res}");
    ws.op(
        "ui.set",
        json!({
            "id": "widgets",
            "root": {
                "id": "root",
                "kind": "panel",
                "width": 640,
                "height": 360,
                "children": [
                    {
                        "id": "hp_bar",
                        "kind": "bar",
                        "x": 10,
                        "y": 10,
                        "width": 200,
                        "height": 20,
                        "value_variable": "hp",
                        "max_value": 100,
                        "color": [0.0, 1.0, 0.0, 1.0],
                        "background_color": [0.2, 0.2, 0.2, 1.0]
                    },
                    {
                        "id": "icon",
                        "kind": "image",
                        "x": 10,
                        "y": 40,
                        "width": 40,
                        "height": 40,
                        "image": "badge"
                    },
                    {
                        "id": "label",
                        "kind": "text",
                        "x": 10,
                        "y": 90,
                        "font_size": 32,
                        "text": "HP {hp}",
                        "color": [1.0, 1.0, 1.0, 1.0]
                    }
                ]
            }
        }),
    );
    let out_png = ws.path("widgets.png");
    let rendered = ws.op(
        "ui.render",
        json!({
            "id": "widgets",
            "width": 1920,
            "height": 1080,
            "output": out_png.to_string_lossy()
        }),
    );
    assert_eq!(rendered["warnings"], json!([]), "{rendered}");
    let (w, h, pixels) = decode_png(&out_png);
    assert_eq!((w, h), (1920, 1080));
    // First half of hp_bar is green, second half is dark gray background.
    assert_eq!(pixel(&pixels, w, 60, 20), [0, 255, 0, 255]);
    assert_eq!(pixel(&pixels, w, 160, 20), [51, 51, 51, 255]);
    // Image node is blue.
    assert_eq!(pixel(&pixels, w, 30, 60), [0, 0, 255, 255]);
    // Text region must contain lit white glyph pixels.
    let mut lit_text = 0usize;
    for y in 90..122 {
        for x in 10..150 {
            if pixel(&pixels, w, x, y) == [255, 255, 255, 255] {
                lit_text += 1;
            }
        }
    }
    assert!(lit_text > 20, "expected white text pixels, got {lit_text}");
}

// Epic #7 Step 7: robot_course template ships default "hud" UI bound to {won}.
#[test]
fn epic7_step7_robot_course_hud_layout_and_render() {
    let ws = Workspace::empty_dir("epic7");
    let inputs = ws.path("course.inputs.json");
    let (code, created) = ws.run(&[
        "game",
        "template",
        "--name",
        "robot_course",
        "--project",
        "course.formora",
        "--input-log",
        &inputs.to_string_lossy(),
    ]);
    assert_eq!(code, 0, "{created}");
    let ticks = created["result"]["recommended_ticks"].as_u64().unwrap();

    // Before winning: status does not say WIN.
    let (code, start_layout) = ws.run(&[
        "ui",
        "layout",
        "--project",
        "course.formora",
        "--id",
        "hud",
        "--width",
        "1280",
        "--height",
        "720",
        "--at-tick",
        "0",
    ]);
    assert_eq!(code, 0, "{start_layout}");
    let start_status = find_node(&start_layout, "hud_status")["text"]
        .as_str()
        .unwrap();
    assert!(!start_status.contains("WIN"), "start_status={start_status}");

    // At winning tick: status shows win text.
    let (code, end_layout) = ws.run(&[
        "ui",
        "layout",
        "--project",
        "course.formora",
        "--id",
        "hud",
        "--width",
        "1280",
        "--height",
        "720",
        "--at-tick",
        &ticks.to_string(),
        "--input-log",
        &inputs.to_string_lossy(),
    ]);
    assert_eq!(code, 0, "{end_layout}");
    let end_status = find_node(&end_layout, "hud_status")["text"]
        .as_str()
        .unwrap();
    assert!(end_status.contains("WIN"), "end_status={end_status}");

    // Render produces a 1280x720 RGBA8 PNG with zero warnings.
    let out_png = ws.path("hud.png");
    let (code, rendered) = ws.run(&[
        "ui",
        "render",
        "--project",
        "course.formora",
        "--id",
        "hud",
        "--width",
        "1280",
        "--height",
        "720",
        "--at-tick",
        &ticks.to_string(),
        "--input-log",
        &inputs.to_string_lossy(),
        "--output",
        &out_png.to_string_lossy(),
    ]);
    assert_eq!(code, 0, "{rendered}");
    assert_eq!(rendered["warnings"], json!([]), "{rendered}");
    let (w, h, _pixels) = decode_png(&out_png);
    assert_eq!((w, h), (1280, 720));
}

// Invalid custom .ttf font path fails cleanly without panicking.
#[test]
fn invalid_ttf_font_fails_cleanly() {
    let ws = Workspace::new("badttf");
    ws.op(
        "ui.set",
        json!({
            "id": "t",
            "root": {"id": "lbl", "kind": "text", "text": "Hi"}
        }),
    );
    let bad_font = ws.path("broken.ttf");
    fs::write(&bad_font, b"not a valid true type font").unwrap();
    ws.op_err(
        "ui.render",
        json!({
            "id": "t",
            "width": 320,
            "height": 180,
            "font": bad_font.to_string_lossy(),
            "output": ws.path("out.png").to_string_lossy()
        }),
        "input.invalid",
    );
}
