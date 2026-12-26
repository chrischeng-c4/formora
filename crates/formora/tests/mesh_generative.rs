//! Acceptance and contract tests for #142: `curve.create`, `curve.to_mesh`,
//! `text.to_mesh`, and `volume.to_mesh`.
use formora_core::mesh::topology::{Domain, Mesh};
use formora_mesh::{queries, triangulate};
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_formora");

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "formora-mesh-gen-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn _unused_path(&self) -> &Path {
        &self.0
    }

    fn project(&self) -> PathBuf {
        self.0.join("proj.formora")
    }

    fn init_project(&self) {
        let proj = self.project();
        let proj_s = proj.to_str().unwrap();
        let out = run_cli(&["project", "init", "--project", proj_s]);
        assert!(out.0 == 0, "project init failed: {} {}", out.1, out.2);
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    fn run_ok(&self, args: &[&str]) -> Value {
        let (code, stdout, stderr) = run_cli(args);
        assert_eq!(
            code, 0,
            "command failed ({args:?}):\nstdout: {stdout}\nstderr: {stderr}"
        );
        let v: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid json stdout ({args:?}): {e}\nstdout: {stdout}"));
        assert_eq!(v["ok"], true, "expected ok=true: {v}");
        v
    }

    fn run_err(&self, args: &[&str], expected_code: &str) -> Value {
        let (code, stdout, stderr) = run_cli(args);
        assert_eq!(
            code, 1,
            "expected exit 1 ({args:?}), got {code}:\nstdout: {stdout}\nstderr: {stderr}"
        );
        let v: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(v["ok"], false, "expected ok=false: {v}");
        assert_eq!(
            v["error"]["code"], expected_code,
            "wrong error code for {args:?}: {v}"
        );
        v
    }

    fn load_mesh(&self, asset_sha: &str) -> Mesh {
        let bytes = fs::read(self.project().join("assets").join(asset_sha)).unwrap();
        Mesh::decode(&bytes).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(BIN).args(args).output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn signed_volume(mesh: &Mesh) -> f64 {
    let tri = triangulate(mesh);
    assert!(
        tri.diagnostics.is_empty(),
        "triangulation diagnostics: {:?}",
        tri.diagnostics
    );
    let mut sum = 0.0;
    for t in &tri.triangles {
        let a = mesh.position(mesh.corner_vertex(t[0]));
        let b = mesh.position(mesh.corner_vertex(t[1]));
        let c = mesh.position(mesh.corner_vertex(t[2]));
        let cross = [
            b[1] * c[2] - b[2] * c[1],
            b[2] * c[0] - b[0] * c[2],
            b[0] * c[1] - b[1] * c[0],
        ];
        sum += a[0] * cross[0] + a[1] * cross[1] + a[2] * cross[2];
    }
    sum / 6.0
}

fn non_manifold_edges(mesh: &Mesh) -> usize {
    mesh.edges()
        .filter(|&e| mesh.edge_corners(e).len() != 2)
        .count()
}

fn euler_characteristic(mesh: &Mesh) -> i64 {
    mesh.count(Domain::Vertex) as i64 - mesh.count(Domain::Edge) as i64
        + mesh.count(Domain::Face) as i64
}

// ---- Minimal valid TrueType (.ttf) generator for tests ----

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0;
    while i < data.len() {
        let mut buf = [0u8; 4];
        let end = (i + 4).min(data.len());
        buf[..end - i].copy_from_slice(&data[i..end]);
        sum = sum.wrapping_add(u32::from_be_bytes(buf));
        i += 4;
    }
    sum
}

struct GlyphDef {
    advance_width: u16,
    lsb: i16,
    contours: Vec<Vec<(i16, i16, bool)>>, // (x, y, on_curve)
}

fn encode_simple_glyph(g: &GlyphDef) -> Vec<u8> {
    if g.contours.is_empty() {
        return Vec::new();
    }
    let mut min_x = i16::MAX;
    let mut min_y = i16::MAX;
    let mut max_x = i16::MIN;
    let mut max_y = i16::MIN;
    let mut pts = Vec::new();
    let mut end_pts = Vec::new();
    for c in &g.contours {
        for &(x, y, on) in c {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            pts.push((x, y, on));
        }
        end_pts.push((pts.len() - 1) as u16);
    }
    let mut out = Vec::new();
    push_i16(&mut out, g.contours.len() as i16);
    push_i16(&mut out, min_x);
    push_i16(&mut out, min_y);
    push_i16(&mut out, max_x);
    push_i16(&mut out, max_y);
    for ep in end_pts {
        push_u16(&mut out, ep);
    }
    push_u16(&mut out, 0); // instructionLength
    // flags: 0x01 = on curve; 0x00 = full i16 deltas
    for &(_, _, on) in &pts {
        out.push(if on { 0x01 } else { 0x00 });
    }
    let mut prev_x = 0i16;
    for &(x, _, _) in &pts {
        push_i16(&mut out, x - prev_x);
        prev_x = x;
    }
    let mut prev_y = 0i16;
    for &(_, y, _) in &pts {
        push_i16(&mut out, y - prev_y);
        prev_y = y;
    }
    out
}

/// Builds a minimal valid TrueType font containing `.notdef`, `' '` (space),
/// `'O'` (square outer CCW + square inner CW hole), and `'I'` (solid bar).
fn build_test_ttf() -> Vec<u8> {
    let glyphs: Vec<(Option<char>, GlyphDef)> = vec![
        // 0: .notdef
        (
            None,
            GlyphDef {
                advance_width: 600,
                lsb: 0,
                contours: vec![],
            },
        ),
        // 1: space
        (
            Some(' '),
            GlyphDef {
                advance_width: 300,
                lsb: 0,
                contours: vec![],
            },
        ),
        // 2: 'I' (solid rectangle CCW)
        (
            Some('I'),
            GlyphDef {
                advance_width: 400,
                lsb: 100,
                contours: vec![vec![
                    (100, 0, true),
                    (300, 0, true),
                    (300, 700, true),
                    (100, 700, true),
                ]],
            },
        ),
        // 3: 'O' (outer CCW + inner CW hole)
        (
            Some('O'),
            GlyphDef {
                advance_width: 700,
                lsb: 50,
                contours: vec![
                    vec![
                        (50, 0, true),
                        (650, 0, true),
                        (650, 700, true),
                        (50, 700, true),
                    ],
                    vec![
                        (200, 150, true),
                        (200, 550, true),
                        (500, 550, true),
                        (500, 150, true),
                    ],
                ],
            },
        ),
    ];

    let num_glyphs = glyphs.len() as u16;

    // glyf & loca (long 32-bit offsets)
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for (_, g) in &glyphs {
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let encoded = encode_simple_glyph(g);
        glyf.extend_from_slice(&encoded);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

    // hmtx
    let mut hmtx = Vec::new();
    for (_, g) in &glyphs {
        push_u16(&mut hmtx, g.advance_width);
        push_i16(&mut hmtx, g.lsb);
    }

    // head (54 bytes)
    let mut head = Vec::new();
    push_u32(&mut head, 0x0001_0000); // major/minor
    push_u32(&mut head, 0x0001_0000); // fontRevision
    push_u32(&mut head, 0); // checkSumAdjustment
    push_u32(&mut head, 0x5F0F_3CF5); // magicNumber
    push_u16(&mut head, 0); // flags
    push_u16(&mut head, 1000); // unitsPerEm
    push_i32(&mut head, 0);
    push_i32(&mut head, 0); // created
    push_i32(&mut head, 0);
    push_i32(&mut head, 0); // modified
    push_i16(&mut head, 0); // xMin
    push_i16(&mut head, -200); // yMin
    push_i16(&mut head, 700); // xMax
    push_i16(&mut head, 800); // yMax
    push_u16(&mut head, 0); // macStyle
    push_u16(&mut head, 8); // lowestRecPPEM
    push_i16(&mut head, 2); // fontDirectionHint
    push_i16(&mut head, 1); // indexToLocFormat = long (u32)
    push_i16(&mut head, 0); // glyphDataFormat

    // hhea (36 bytes)
    let mut hhea = Vec::new();
    push_u32(&mut hhea, 0x0001_0000);
    push_i16(&mut hhea, 800); // ascent
    push_i16(&mut hhea, -200); // descent
    push_i16(&mut hhea, 0); // lineGap
    push_u16(&mut hhea, 700); // advanceWidthMax
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 650);
    push_i16(&mut hhea, 1);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    for _ in 0..4 {
        push_i16(&mut hhea, 0);
    }
    push_i16(&mut hhea, 0); // metricDataFormat
    push_u16(&mut hhea, num_glyphs); // numberOfHMetrics

    // maxp (version 1.0, 32 bytes)
    let mut maxp = Vec::new();
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, num_glyphs);
    for _ in 0..13 {
        push_u16(&mut maxp, 0);
    }

    // cmap format 4 (sorted code points: ' '=32, 'I'=73, 'O'=79, sentinel=0xFFFF)
    let mappings: Vec<(u16, u16)> = vec![(32, 1), (73, 2), (79, 3)];
    let mut sub = Vec::new();
    let seg_count = (mappings.len() + 1) as u16;
    let seg_count_x2 = seg_count * 2;
    let search_range = 8u16; // 2 * 2^floor(log2(4)) = 8
    let entry_selector = 2u16;
    let range_shift = seg_count_x2 - search_range;
    push_u16(&mut sub, 4); // format
    let length_pos = sub.len();
    push_u16(&mut sub, 0); // length placeholder
    push_u16(&mut sub, 0); // language
    push_u16(&mut sub, seg_count_x2);
    push_u16(&mut sub, search_range);
    push_u16(&mut sub, entry_selector);
    push_u16(&mut sub, range_shift);
    for &(cp, _) in &mappings {
        push_u16(&mut sub, cp);
    }
    push_u16(&mut sub, 0xFFFF);
    push_u16(&mut sub, 0); // reservedPad
    for &(cp, _) in &mappings {
        push_u16(&mut sub, cp);
    }
    push_u16(&mut sub, 0xFFFF);
    for &(cp, gid) in &mappings {
        push_i16(&mut sub, gid as i16 - cp as i16);
    }
    push_i16(&mut sub, 1); // sentinel delta
    for _ in 0..seg_count {
        push_u16(&mut sub, 0); // idRangeOffset
    }
    let sub_len = sub.len() as u16;
    sub[length_pos..length_pos + 2].copy_from_slice(&sub_len.to_be_bytes());

    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0); // version
    push_u16(&mut cmap, 1); // numTables
    push_u16(&mut cmap, 3); // platformID = Windows
    push_u16(&mut cmap, 1); // encodingID = Unicode BMP
    push_u32(&mut cmap, 12); // subtable offset
    cmap.extend_from_slice(&sub);

    // Assemble sfnt sorted by tag
    let tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ];

    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000); // sfntVersion
    push_u16(&mut out, num_tables);
    push_u16(&mut out, 64); // searchRange
    push_u16(&mut out, 2); // entrySelector
    push_u16(&mut out, num_tables * 16 - 64); // rangeShift

    let mut offset = (12 + tables.len() * 16) as u32;
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        push_u32(&mut out, table_checksum(data));
        push_u32(&mut out, offset);
        push_u32(&mut out, data.len() as u32);
        let padded = (data.len() + 3) & !3;
        offset += padded as u32;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

// ---- Acceptance Criterion 1: 1m straight line swept r=0.1, 64 segments, capped ----

#[test]
fn straight_line_sweep_volume_matches_cylinder() {
    let dir = TempDir::new("sweep");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let rail = json!({
        "kind": "poly",
        "points": [
            {"position": [0.0, 0.0, 0.0]},
            {"position": [0.0, 0.0, 1.0]}
        ],
        "closed": false
    });
    let rail_path = dir.write_file("rail.json", rail.to_string().as_bytes());
    dir.run_ok(&[
        "curve",
        "create",
        "--project",
        proj_s,
        "--curve",
        "rail",
        "--input",
        rail_path.to_str().unwrap(),
    ]);

    let resp = dir.run_ok(&[
        "curve",
        "to-mesh",
        "--project",
        proj_s,
        "--curve",
        "rail",
        "--mesh",
        "tube",
        "--bevel-radius",
        "0.1",
        "--segments",
        "64",
        "--cap",
        "true",
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(euler_characteristic(&mesh), 2);
    let expected = PI * 0.01;
    let vol = signed_volume(&mesh);
    let rel_err = (vol - expected).abs() / expected;
    assert!(
        rel_err < 0.002,
        "volume={vol} expected={expected} rel_err={rel_err}"
    );
}

// ---- Acceptance Criterion 2: 4-segment Bezier circle radius error < 0.03% ----

#[test]
fn bezier_circle_sampling_radius_error() {
    let dir = TempDir::new("bezier-circle");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let k = 4.0 * (2.0_f64.sqrt() - 1.0) / 3.0;
    let circle = json!({
        "kind": "bezier",
        "closed": true,
        "tolerance": 0.001,
        "points": [
            {"position": [1.0, 0.0, 0.0], "handle_left": [1.0, -k, 0.0], "handle_right": [1.0, k, 0.0]},
            {"position": [0.0, 1.0, 0.0], "handle_left": [k, 1.0, 0.0], "handle_right": [-k, 1.0, 0.0]},
            {"position": [-1.0, 0.0, 0.0], "handle_left": [-1.0, k, 0.0], "handle_right": [-1.0, -k, 0.0]},
            {"position": [0.0, -1.0, 0.0], "handle_left": [-k, -1.0, 0.0], "handle_right": [k, -1.0, 0.0]}
        ]
    });
    let path = dir.write_file("circle.json", circle.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "curve",
        "create",
        "--project",
        proj_s,
        "--curve",
        "circ",
        "--input",
        path.to_str().unwrap(),
    ]);
    let samples = resp["result"]["samples"].as_array().unwrap();
    assert!(
        samples.len() >= 16,
        "expected adaptive samples, got {}",
        samples.len()
    );
    for s in samples {
        let p = s["position"].as_array().unwrap();
        let x = p[0].as_f64().unwrap();
        let y = p[1].as_f64().unwrap();
        let z = p[2].as_f64().unwrap();
        let r = (x * x + y * y + z * z).sqrt();
        let err = (r - 1.0).abs();
        assert!(err < 0.0003, "sample radius={r} err={err} >= 0.03%");
    }
}

// ---- Acceptance Criterion 3: Square profile spin 360 deg -> Euler characteristic 0 ----

#[test]
fn square_profile_spin_360_euler_zero() {
    let dir = TempDir::new("spin");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let square = json!({
        "kind": "poly",
        "closed": true,
        "points": [
            {"position": [1.0, 0.0, -0.2]},
            {"position": [1.4, 0.0, -0.2]},
            {"position": [1.4, 0.0, 0.2]},
            {"position": [1.0, 0.0, 0.2]}
        ]
    });
    let sq_path = dir.write_file("sq.json", square.to_string().as_bytes());
    dir.run_ok(&[
        "curve",
        "create",
        "--project",
        proj_s,
        "--curve",
        "sq",
        "--input",
        sq_path.to_str().unwrap(),
    ]);

    let spin_input = json!({
        "curve": "sq",
        "mesh": "spun_ring",
        "spin": {
            "axis": [0.0, 0.0, 1.0],
            "angle_degrees": 360.0,
            "steps": 32
        }
    });
    let spin_path = dir.write_file("spin.json", spin_input.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "curve",
        "to-mesh",
        "--project",
        proj_s,
        "--input",
        spin_path.to_str().unwrap(),
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(euler_characteristic(&mesh), 0);
}

// ---- Acceptance Criterion 4: Custom test .ttf 'O' extruded -> Euler 0, 0 non-manifold edges ----

#[test]
fn ttf_letter_o_extruded_manifold_euler_zero() {
    let dir = TempDir::new("text-o");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();
    let font_path = dir.write_file("test.ttf", &build_test_ttf());

    let resp = dir.run_ok(&[
        "text",
        "to-mesh",
        "--project",
        proj_s,
        "--mesh",
        "letter_o",
        "--text",
        "O",
        "--font",
        font_path.to_str().unwrap(),
        "--size",
        "0.1",
        "--extrude",
        "0.02",
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(
        non_manifold_edges(&mesh),
        0,
        "expected 0 non-manifold edges"
    );
    assert_eq!(euler_characteristic(&mesh), 0, "expected Euler 0 for 'O'");
    assert!(
        signed_volume(&mesh) > 0.0,
        "expected positive outward volume"
    );
}

#[test]
fn ttf_missing_glyph_returns_error() {
    let dir = TempDir::new("text-missing");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();
    let font_path = dir.write_file("test.ttf", &build_test_ttf());

    dir.run_err(
        &[
            "text",
            "to-mesh",
            "--project",
            proj_s,
            "--mesh",
            "bad",
            "--text",
            "OZ",
            "--font",
            font_path.to_str().unwrap(),
        ],
        "text.missing_glyph",
    );
}

// ---- Acceptance Criterion 5: Radius 0.5 sphere SDF, voxel 0.02 -> volume within 1% ----

#[test]
fn volume_sphere_sdf_volume_within_one_percent() {
    let dir = TempDir::new("vol-sphere");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let blobs = json!({
        "shape": {
            "type": "sphere",
            "center": [0.0, 0.0, 0.0],
            "radius": 0.5
        }
    });
    let path = dir.write_file("sphere.json", blobs.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "volume",
        "to-mesh",
        "--project",
        proj_s,
        "--mesh",
        "ball",
        "--input",
        path.to_str().unwrap(),
        "--voxel-size",
        "0.02",
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(euler_characteristic(&mesh), 2);
    let expected = (4.0 / 3.0) * PI * 0.5_f64.powi(3);
    let vol = signed_volume(&mesh);
    let rel_err = (vol - expected).abs() / expected;
    assert!(
        rel_err < 0.01,
        "sphere volume={vol} expected={expected} rel_err={rel_err}"
    );
}

// ---- Acceptance Criterion 6: Two overlapping spheres smooth_union -> 1 part, Euler 2 ----

#[test]
fn volume_smooth_union_one_component_euler_two() {
    let dir = TempDir::new("vol-smooth");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let blobs = json!({
        "shape": {
            "type": "smooth_union",
            "k": 0.15,
            "items": [
                {"type": "sphere", "center": [-0.3, 0.0, 0.0], "radius": 0.4},
                {"type": "sphere", "center": [0.3, 0.0, 0.0], "radius": 0.4}
            ]
        }
    });
    let path = dir.write_file("blobs.json", blobs.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "volume",
        "to-mesh",
        "--project",
        proj_s,
        "--mesh",
        "organic",
        "--input",
        path.to_str().unwrap(),
        "--voxel-size",
        "0.04",
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(queries::parts(&mesh).len(), 1);
    assert_eq!(euler_characteristic(&mesh), 2);
}

// ---- Acceptance Criterion 7: voxel_size=0.000001 -> volume.limit_exceeded ----

#[test]
fn volume_tiny_voxel_size_limit_exceeded() {
    let dir = TempDir::new("vol-limit");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let blobs = json!({
        "shape": {
            "type": "sphere",
            "center": [0.0, 0.0, 0.0],
            "radius": 0.5
        }
    });
    let path = dir.write_file("sphere.json", blobs.to_string().as_bytes());
    dir.run_err(
        &[
            "volume",
            "to-mesh",
            "--project",
            proj_s,
            "--mesh",
            "too_big",
            "--input",
            path.to_str().unwrap(),
            "--voxel-size",
            "0.000001",
        ],
        "volume.limit_exceeded",
    );
}

// ---- Review #70 regression tests ----

#[test]
fn review_closed_curve_tube_sweep_positive_volume() {
    let dir = TempDir::new("rev-closed-sweep");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let k = 4.0 * (2.0_f64.sqrt() - 1.0) / 3.0;
    let circle = json!({
        "kind": "bezier",
        "closed": true,
        "tolerance": 0.01,
        "points": [
            {"position": [1.0, 0.0, 0.0], "handle_left": [1.0, -k, 0.0], "handle_right": [1.0, k, 0.0]},
            {"position": [0.0, 1.0, 0.0], "handle_left": [k, 1.0, 0.0], "handle_right": [-k, 1.0, 0.0]},
            {"position": [-1.0, 0.0, 0.0], "handle_left": [-1.0, k, 0.0], "handle_right": [-1.0, -k, 0.0]},
            {"position": [0.0, -1.0, 0.0], "handle_left": [-k, -1.0, 0.0], "handle_right": [k, -1.0, 0.0]}
        ]
    });
    let path = dir.write_file("circle.json", circle.to_string().as_bytes());
    dir.run_ok(&[
        "curve",
        "create",
        "--project",
        proj_s,
        "--curve",
        "ring",
        "--input",
        path.to_str().unwrap(),
    ]);
    let resp = dir.run_ok(&[
        "curve",
        "to-mesh",
        "--project",
        proj_s,
        "--curve",
        "ring",
        "--mesh",
        "torus_tube",
        "--bevel-radius",
        "0.15",
        "--segments",
        "16",
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(euler_characteristic(&mesh), 0);
    let vol = signed_volume(&mesh);
    assert!(
        vol > 0.0,
        "expected positive outward volume for closed curve sweep, got {vol}"
    );
}

#[test]
fn review_curve_to_mesh_rejects_spin_and_profile_together() {
    let dir = TempDir::new("rev-spin-prof");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let rail = json!({
        "kind": "poly",
        "points": [{"position": [1.0, 0.0, 0.0]}, {"position": [1.0, 0.0, 1.0]}]
    });
    let rail_path = dir.write_file("rail.json", rail.to_string().as_bytes());
    dir.run_ok(&[
        "curve",
        "create",
        "--project",
        proj_s,
        "--curve",
        "rail",
        "--input",
        rail_path.to_str().unwrap(),
    ]);

    let conflict = json!({
        "curve": "rail",
        "mesh": "bad",
        "profile": [[-0.1, -0.1], [0.1, -0.1], [0.1, 0.1]],
        "spin": {"axis": [0.0, 0.0, 1.0], "angle_degrees": 360.0, "steps": 8}
    });
    let conflict_path = dir.write_file("conflict.json", conflict.to_string().as_bytes());
    dir.run_err(
        &[
            "curve",
            "to-mesh",
            "--project",
            proj_s,
            "--input",
            conflict_path.to_str().unwrap(),
        ],
        "curve.invalid",
    );
}

#[test]
fn review_volume_thin_grid_over_512_single_axis_succeeds() {
    let dir = TempDir::new("rev-thin-grid");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    // 600 x 8 x 8 = 38,400 voxels << 512^3 (134,217,728)
    let input = json!({
        "mesh": "thin_rod",
        "voxel_size": 0.05,
        "bounds": {"min": [-15.0, -0.2, -0.2], "max": [14.95, 0.15, 0.15]},
        "shape": {
            "type": "capsule",
            "a": [-10.0, 0.0, 0.0],
            "b": [10.0, 0.0, 0.0],
            "radius": 0.08
        }
    });
    let path = dir.write_file("thin.json", input.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "volume",
        "to-mesh",
        "--project",
        proj_s,
        "--input",
        path.to_str().unwrap(),
    ]);
    let grid = resp["result"]["grid"].as_array().unwrap();
    assert!(grid[0].as_u64().unwrap() > 512);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(euler_characteristic(&mesh), 2);
}

#[test]
fn review_volume_metaballs_cluster_unclipped() {
    let dir = TempDir::new("rev-metaballs");
    dir.init_project();
    let proj = dir.project();
    let proj_s = proj.to_str().unwrap();

    let input = json!({
        "mesh": "meta",
        "voxel_size": 0.08,
        "shape": {
            "type": "metaballs",
            "threshold": 1.0,
            "balls": [
                {"center": [-0.3, 0.0, 0.0], "radius": 0.35},
                {"center": [0.3, 0.0, 0.0], "radius": 0.35},
                {"center": [0.0, 0.3, 0.0], "radius": 0.35},
                {"center": [0.0, -0.3, 0.0], "radius": 0.35}
            ]
        }
    });
    let path = dir.write_file("meta.json", input.to_string().as_bytes());
    let resp = dir.run_ok(&[
        "volume",
        "to-mesh",
        "--project",
        proj_s,
        "--input",
        path.to_str().unwrap(),
    ]);
    let sha = resp["result"]["asset"].as_str().unwrap();
    let mesh = dir.load_mesh(sha);
    assert_eq!(non_manifold_edges(&mesh), 0);
    assert_eq!(queries::parts(&mesh).len(), 1);
    assert_eq!(euler_characteristic(&mesh), 2);
}
