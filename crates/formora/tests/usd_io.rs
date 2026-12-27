//! Acceptance tests for issue #196: `usd.import`, `usd.export` (.usda/.usdz), and `usd.inspect`.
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
            "formora-usd-io-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        path
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str], expected_exit: i32) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "args={args:?}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json ({e}): stdout={}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let p = self.path(name);
        let ans = self.json(&["project", "init", "--project", p.to_str().unwrap()], 0);
        assert_eq!(ans["ok"], true);
        p
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(rel)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Build a raw ZIP archive in memory (uncompressed STORE or arbitrary method) for negative tests.
fn build_zip(entries: &[(&str, &[u8], u16, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data, method, crc) in entries {
        let name_b = name.as_bytes();
        let lfh_offset = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn project_json(project: &Path) -> Value {
    serde_json::from_slice(&fs::read(project.join("project.json")).unwrap()).unwrap()
}

fn signed_mesh_volume(positions: &[[f64; 3]], faces: &[Vec<usize>]) -> f64 {
    let mut vol = 0.0;
    for face in faces {
        if face.len() < 3 {
            continue;
        }
        let p0 = positions[face[0]];
        for i in 1..face.len() - 1 {
            let p1 = positions[face[i]];
            let p2 = positions[face[i + 1]];
            let cross = [
                p1[1] * p2[2] - p1[2] * p2[1],
                p1[2] * p2[0] - p1[0] * p2[2],
                p1[0] * p2[1] - p1[1] * p2[0],
            ];
            vol += (p0[0] * cross[0] + p0[1] * cross[1] + p0[2] * cross[2]) / 6.0;
        }
    }
    vol.abs()
}

fn mesh_data(ws: &Workspace, project: &Path, mesh_id: &str) -> (Vec<[f64; 3]>, Vec<Vec<usize>>) {
    let ans = ws.json(
        &[
            "ops",
            "run",
            "scene.inspect",
            "--project",
            project.to_str().unwrap(),
            "--input",
            &json!({"mesh": mesh_id}).to_string(),
        ],
        0,
    );
    let asset = &ans["result"]["mesh_asset"];
    let verts_map = asset["vertices"].as_object().unwrap();
    let mut idx_by_id = BTreeMap::new();
    let mut positions = Vec::with_capacity(verts_map.len());
    for (i, (id, v)) in verts_map.iter().enumerate() {
        let a = v.as_array().unwrap();
        positions.push([
            a[0].as_f64().unwrap(),
            a[1].as_f64().unwrap(),
            a[2].as_f64().unwrap(),
        ]);
        idx_by_id.insert(id.clone(), i);
    }
    let mut faces = Vec::new();
    if let Some(tris) = asset["triangles"].as_object() {
        for t in tris.values() {
            let vs: Vec<usize> = t["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| idx_by_id[id.as_str().unwrap()])
                .collect();
            faces.push(vs);
        }
    }
    if let Some(polys) = asset["polygons"].as_object() {
        for p in polys.values() {
            let vs: Vec<usize> = p["vertices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| idx_by_id[id.as_str().unwrap()])
                .collect();
            faces.push(vs);
        }
    }
    (positions, faces)
}

fn read_usda_array_ints(text: &str, attr_name: &str) -> Vec<usize> {
    let line = text
        .lines()
        .find(|l| l.contains(attr_name) && l.contains('='))
        .unwrap_or_else(|| panic!("missing {attr_name} in:\n{text}"));
    let rhs = line.split('=').nth(1).unwrap();
    let inside = rhs.split('[').nth(1).unwrap().split(']').next().unwrap();
    if inside.trim().is_empty() {
        return Vec::new();
    }
    inside
        .split(',')
        .map(|s| s.trim().parse::<usize>().unwrap())
        .collect()
}

fn read_usda_points(text: &str) -> Vec<[f64; 3]> {
    let line = text
        .lines()
        .find(|l| l.contains("point3f[] points") && l.contains('='))
        .unwrap_or_else(|| panic!("missing points in:\n{text}"));
    let rhs = line.split('=').nth(1).unwrap();
    let inside = rhs.split('[').nth(1).unwrap().split(']').next().unwrap();
    let mut pts = Vec::new();
    for chunk in inside.split('(').skip(1) {
        let tup = chunk.split(')').next().unwrap();
        let nums: Vec<f64> = tup.split(',').map(|s| s.trim().parse().unwrap()).collect();
        assert_eq!(nums.len(), 3);
        pts.push([nums[0], nums[1], nums[2]]);
    }
    pts
}

#[test]
fn ac1_cube_units_and_up_axis_import() {
    let ws = Workspace::new();
    let proj = ws.init_project("ac1.formora");
    let cube_path = fixture("usd/cube.usda");
    let ans = ws.json(
        &[
            "usd",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            cube_path.to_str().unwrap(),
        ],
        0,
    );
    assert_eq!(ans["ok"], true);
    let meshes = ans["result"]["meshes"].as_array().unwrap();
    assert_eq!(meshes.len(), 1);
    let (pts, faces) = mesh_data(&ws, &proj, meshes[0].as_str().unwrap());
    assert_eq!(pts.len(), 8);
    assert_eq!(faces.len(), 6);

    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for p in &pts {
        for a in 0..3 {
            min[a] = min[a].min(p[a]);
            max[a] = max[a].max(p[a]);
        }
    }
    for a in 0..3 {
        let extent = max[a] - min[a];
        assert!(
            (extent - 0.02).abs() <= 0.02 * 1e-6,
            "axis {a} extent={extent}, expected 0.02"
        );
    }
    let vol = signed_mesh_volume(&pts, &faces);
    let expected = 8e-6;
    assert!(
        (vol - expected).abs() / expected <= 1e-6,
        "vol={vol}, expected {expected}"
    );

    // Defaults when metersPerUnit and upAxis are omitted: 0.01 and "Y".
    let default_proj = ws.init_project("ac1_defaults.formora");
    let omitted = ws.write(
        "defaults.usda",
        r#"#usda 1.0
def Mesh "Cube"
{
    int[] faceVertexCounts = [4, 4, 4, 4, 4, 4]
    int[] faceVertexIndices = [0, 3, 2, 1, 4, 5, 6, 7, 0, 1, 5, 4, 2, 3, 7, 6, 1, 2, 6, 5, 3, 0, 4, 7]
    point3f[] points = [(-1, -1, -1), (1, -1, -1), (1, 1, -1), (-1, 1, -1), (-1, -1, 1), (1, -1, 1), (1, 1, 1), (-1, 1, 1)]
}
"#,
    );
    let ans2 = ws.json(
        &[
            "usd",
            "import",
            "--project",
            default_proj.to_str().unwrap(),
            "--file",
            omitted.to_str().unwrap(),
        ],
        0,
    );
    let m2 = ans2["result"]["meshes"][0].as_str().unwrap();
    let (pts2, faces2) = mesh_data(&ws, &default_proj, m2);
    let vol2 = signed_mesh_volume(&pts2, &faces2);
    assert!((vol2 - expected).abs() / expected <= 1e-6, "vol2={vol2}");
}

#[test]
fn ac2_asymmetric_y_up_marker_imports_at_plus_z() {
    let ws = Workspace::new();
    let proj = ws.init_project("ac2.formora");
    let usda = ws.write(
        "marker.usda",
        r#"#usda 1.0
(
    metersPerUnit = 1
    upAxis = "Y"
)

def Xform "Root"
{
    def Xform "MarkerXform"
    {
        double3 xformOp:translate = (0, 1, 0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
    def Mesh "Spike"
    {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 1, 0), (-0.25, 0, 0), (0.25, 0, 0)]
    }
}
"#,
    );
    let ans = ws.json(
        &[
            "usd",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
        ],
        0,
    );
    let doc = project_json(&proj);
    let marker = &doc["entities"]["MarkerXform"]["transform"]["translation"];
    let mx = marker[0].as_f64().unwrap();
    let my = marker[1].as_f64().unwrap();
    let mz = marker[2].as_f64().unwrap();
    assert!((mx - 0.0).abs() <= 1e-9, "mx={mx}");
    assert!((my - 0.0).abs() <= 1e-9, "my={my}");
    assert!((mz - 1.0).abs() <= 1e-9, "mz={mz}");

    let mesh_id = ans["result"]["meshes"][0].as_str().unwrap();
    let (pts, _) = mesh_data(&ws, &proj, mesh_id);
    assert!((pts[0][0] - 0.0).abs() <= 1e-9, "p0={:?}", pts[0]);
    assert!((pts[0][1] - 0.0).abs() <= 1e-9, "p0={:?}", pts[0]);
    assert!((pts[0][2] - 1.0).abs() <= 1e-9, "p0={:?}", pts[0]);
}

#[test]
fn ac3_export_reimport_preserves_polygon_topology_and_euler() {
    let ws = Workspace::new();
    let src = ws.init_project("src.formora");
    // Mixed polygon mesh: triangle (3), quad (4), pentagon (5) — closed? Use open shell with distinct counts & check V - E + F!
    let asset = json!({
        "vertices": {
            "v0": [0.0, 0.0, 0.0],
            "v1": [1.0, 0.0, 0.0],
            "v2": [1.5, 0.8, 0.0],
            "v3": [0.5, 1.4, 0.0],
            "v4": [-0.5, 0.8, 0.0],
            "v5": [1.0, 0.0, 1.0],
            "v6": [0.0, 0.0, 1.0]
        },
        "triangles": {},
        "edges": {
            "e0": ["v0", "v1"],
            "e1": ["v1", "v2"],
            "e2": ["v2", "v3"],
            "e3": ["v3", "v4"],
            "e4": ["v4", "v0"],
            "e5": ["v0", "v6"],
            "e6": ["v6", "v5"],
            "e7": ["v5", "v1"],
            "e8": ["v4", "v6"]
        },
        "polygons": {
            "p0": {"vertices": ["v0", "v1", "v2", "v3", "v4"], "uv_layers": {}, "corner_normals": null, "normal": null, "smooth": false, "material_slot": null},
            "p1": {"vertices": ["v0", "v6", "v5", "v1"], "uv_layers": {}, "corner_normals": null, "normal": null, "smooth": false, "material_slot": null},
            "p2": {"vertices": ["v0", "v4", "v6"], "uv_layers": {}, "corner_normals": null, "normal": null, "smooth": false, "material_slot": null}
        },
        "material_slots": []
    });
    ws.json(
        &[
            "ops",
            "run",
            "mesh.set_asset",
            "--project",
            src.to_str().unwrap(),
            "--input",
            &json!({"mesh": "poly", "asset": asset}).to_string(),
        ],
        0,
    );
    ws.json(
        &[
            "ops",
            "run",
            "scene.create",
            "--project",
            src.to_str().unwrap(),
            "--input",
            &json!({"id": "shell", "kind": "mesh", "mesh": "poly"}).to_string(),
        ],
        0,
    );

    let out_usda = ws.path("shell.usda");
    ws.json(
        &[
            "usd",
            "export",
            "--project",
            src.to_str().unwrap(),
            "--output",
            out_usda.to_str().unwrap(),
        ],
        0,
    );

    let dst = ws.init_project("dst.formora");
    ws.json(
        &[
            "usd",
            "import",
            "--project",
            dst.to_str().unwrap(),
            "--file",
            out_usda.to_str().unwrap(),
        ],
        0,
    );

    let re_usda = ws.path("shell_re.usda");
    ws.json(
        &[
            "usd",
            "export",
            "--project",
            dst.to_str().unwrap(),
            "--output",
            re_usda.to_str().unwrap(),
        ],
        0,
    );

    let t1 = fs::read_to_string(&out_usda).unwrap();
    let t2 = fs::read_to_string(&re_usda).unwrap();
    let c1 = read_usda_array_ints(&t1, "faceVertexCounts");
    let c2 = read_usda_array_ints(&t2, "faceVertexCounts");
    let i1 = read_usda_array_ints(&t1, "faceVertexIndices");
    let i2 = read_usda_array_ints(&t2, "faceVertexIndices");
    let p1 = read_usda_points(&t1);
    let p2 = read_usda_points(&t2);

    assert_eq!(c1, vec![5, 4, 3]);
    assert_eq!(c1, c2);
    assert_eq!(i1, i2);
    assert_eq!(p1.len(), p2.len());
    for (a, b) in p1.iter().zip(&p2) {
        for k in 0..3 {
            assert!((a[k] - b[k]).abs() <= 1e-6, "pos mismatch: {a:?} vs {b:?}");
        }
    }

    let euler = |counts: &[usize], indices: &[usize], nv: usize| -> isize {
        let mut edges = std::collections::BTreeSet::new();
        let mut off = 0;
        for &cnt in counts {
            for k in 0..cnt {
                let u = indices[off + k];
                let v = indices[off + (k + 1) % cnt];
                edges.insert(if u < v { (u, v) } else { (v, u) });
            }
            off += cnt;
        }
        nv as isize - edges.len() as isize + counts.len() as isize
    };
    assert_eq!(euler(&c1, &i1, p1.len()), euler(&c2, &i2, p2.len()));
}

#[test]
fn ac4_repeated_exports_are_bit_identical_and_usdz_64byte_aligned() {
    let ws = Workspace::new();
    let proj = ws.init_project("ac4.formora");
    ws.json(
        &[
            "scene",
            "create",
            "--project",
            proj.to_str().unwrap(),
            "--id",
            "box",
            "--kind",
            "cube",
        ],
        0,
    );
    let before = fs::read(proj.join("project.json")).unwrap();

    let a1 = ws.path("a1.usda");
    let a2 = ws.path("a2.usda");
    let z1 = ws.path("z1.usdz");
    let z2 = ws.path("z2.usdz");
    for out in [&a1, &a2, &z1, &z2] {
        let ans = ws.json(
            &[
                "usd",
                "export",
                "--project",
                proj.to_str().unwrap(),
                "--output",
                out.to_str().unwrap(),
            ],
            0,
        );
        assert_eq!(ans["ok"], true);
    }
    assert_eq!(fs::read(&a1).unwrap(), fs::read(&a2).unwrap());
    let b1 = fs::read(&z1).unwrap();
    let b2 = fs::read(&z2).unwrap();
    assert_eq!(b1, b2);
    assert_eq!(fs::read(proj.join("project.json")).unwrap(), before);

    // Overwrite refusal on .usdz.
    let ans_exists = ws.json(
        &[
            "usd",
            "export",
            "--project",
            proj.to_str().unwrap(),
            "--output",
            z1.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(ans_exists["error"]["code"], "usd.output_exists");

    // Inspect raw ZIP local headers for AOUSD compliance.
    let mut off = 0usize;
    let mut entries = 0usize;
    while off + 30 <= b1.len()
        && u32::from_le_bytes(b1[off..off + 4].try_into().unwrap()) == 0x0403_4b50
    {
        let method = u16::from_le_bytes(b1[off + 8..off + 10].try_into().unwrap());
        let mod_time = u16::from_le_bytes(b1[off + 10..off + 12].try_into().unwrap());
        let mod_date = u16::from_le_bytes(b1[off + 12..off + 14].try_into().unwrap());
        let crc = u32::from_le_bytes(b1[off + 14..off + 18].try_into().unwrap());
        let csize = u32::from_le_bytes(b1[off + 18..off + 22].try_into().unwrap()) as usize;
        let usize_ = u32::from_le_bytes(b1[off + 22..off + 26].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(b1[off + 26..off + 28].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(b1[off + 28..off + 30].try_into().unwrap()) as usize;
        let data_offset = off + 30 + name_len + extra_len;
        assert_eq!(method, 0, "USDZ must use uncompressed STORE");
        assert_eq!(mod_time, 0, "fixed DOS time required for determinism");
        assert_eq!(mod_date, 0, "fixed DOS date required for determinism");
        assert_eq!(csize, usize_);
        assert_eq!(
            data_offset % 64,
            0,
            "data_offset {data_offset} not 64-byte aligned"
        );
        if extra_len >= 4 {
            let tag = u16::from_le_bytes(
                b1[off + 30 + name_len..off + 30 + name_len + 2]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(tag, 0x1986, "USDZ padding extra field tag must be 0x1986");
        }
        let payload = &b1[data_offset..data_offset + usize_];
        assert_eq!(crc32(payload), crc, "CRC mismatch");
        off = data_offset + usize_;
        entries += 1;
    }
    assert!(entries >= 1, "expected at least one entry in USDZ");
}

#[test]
fn ac5_usd_preview_surface_material_round_trip() {
    let ws = Workspace::new();
    let src = ws.init_project("mat_src.formora");
    let usda = ws.write(
        "mat.usda",
        r#"#usda 1.0
(
    metersPerUnit = 1
    upAxis = "Z"
)

def Scope "Materials"
{
    def Material "Glass"
    {
        token outputs:surface.connect = </Materials/Glass/Surface.outputs:surface>
        def Shader "Surface"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.2, 0.45, 0.8)
            float inputs:metallic = 0.15
            float inputs:roughness = 0.35
            float inputs:ior = 1.52
            float inputs:opacity = 0.9
            color3f inputs:emissiveColor = (0.05, 0.1, 0.0)
            token outputs:surface
        }
    }
}
"#,
    );

    ws.json(
        &[
            "usd",
            "import",
            "--project",
            src.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
        ],
        0,
    );
    let out_usda = ws.path("mat_out.usda");
    let out_usdz = ws.path("mat_out.usdz");
    ws.json(
        &[
            "usd",
            "export",
            "--project",
            src.to_str().unwrap(),
            "--output",
            out_usda.to_str().unwrap(),
        ],
        0,
    );
    ws.json(
        &[
            "usd",
            "export",
            "--project",
            src.to_str().unwrap(),
            "--output",
            out_usdz.to_str().unwrap(),
        ],
        0,
    );

    for file in [&out_usda, &out_usdz] {
        let dst = ws.init_project(&format!(
            "mat_dst_{}.formora",
            file.extension().unwrap().to_string_lossy()
        ));
        ws.json(
            &[
                "usd",
                "import",
                "--project",
                dst.to_str().unwrap(),
                "--file",
                file.to_str().unwrap(),
            ],
            0,
        );
        let doc = project_json(&dst);
        let mat = &doc["materials"]["Glass"];
        let bc = mat["base_color"].as_array().unwrap();
        assert!((bc[0].as_f64().unwrap() - 0.2).abs() <= 1e-6);
        assert!((bc[1].as_f64().unwrap() - 0.45).abs() <= 1e-6);
        assert!((bc[2].as_f64().unwrap() - 0.8).abs() <= 1e-6);
        assert!((bc[3].as_f64().unwrap() - 0.9).abs() <= 1e-6);
        assert!((mat["metallic"].as_f64().unwrap() - 0.15).abs() <= 1e-6);
        assert!((mat["roughness"].as_f64().unwrap() - 0.35).abs() <= 1e-6);

        let graph = &doc["material_graphs"]["Glass"]["graph"];
        let ior_node = graph["outputs"]["ior"].as_str().unwrap();
        let ior = graph["nodes"][ior_node]["params"]["value"]
            .as_f64()
            .unwrap();
        assert!((ior - 1.52).abs() <= 1e-6, "ior={ior}");
    }
}

#[test]
fn ac6_ten_malformed_or_truncated_inputs_fail_cleanly_without_revision_change() {
    let ws = Workspace::new();
    let proj = ws.init_project("ac6.formora");
    let before = fs::read(proj.join("project.json")).unwrap();
    let before_rev = project_json(&proj)["revision"].as_u64().unwrap();

    let deflated_zip = build_zip(&[("root.usda", b"#usda 1.0\n", 8, 0)]);
    let bad_crc_zip = build_zip(&[("root.usda", b"#usda 1.0\n", 0, 0xDEAD_BEEF)]);

    let cases: [(&str, Vec<u8>, &str); 10] = [
        (
            "truncated_header.usda",
            b"#usda".to_vec(),
            "usd.parse_error",
        ),
        (
            "unclosed_brace.usda",
            b"#usda 1.0\ndef Xform \"A\" {\n".to_vec(),
            "usd.parse_error",
        ),
        (
            "unclosed_string.usda",
            b"#usda 1.0\ndef Xform \"A {}\n".to_vec(),
            "usd.parse_error",
        ),
        (
            "bad_array.usda",
            b"#usda 1.0\ndef Mesh \"M\" { int[] faceVertexCounts = [1, 2 }\n".to_vec(),
            "usd.parse_error",
        ),
        (
            "bad_number.usda",
            b"#usda 1.0\n(\n    metersPerUnit = 0.0\n)\n".to_vec(),
            "usd.parse_error",
        ),
        (
            "invalid_utf8.usda",
            vec![0xFF, 0xFE, 0x00, 0x01],
            "usd.parse_error",
        ),
        (
            "usdc_magic.usda",
            b"PXR-USDC\x00\x08\x00\x00\x00\x00\x00\x00".to_vec(),
            "usd.unsupported_format",
        ),
        (
            "truncated.usdz",
            vec![0x50, 0x4b, 0x03, 0x04, 0x00],
            "usd.parse_error",
        ),
        ("bad_crc.usdz", bad_crc_zip, "usd.parse_error"),
        ("deflated.usdz", deflated_zip, "usd.unsupported_feature"),
    ];

    for (name, bytes, expected_code) in cases {
        let p = ws.write(name, bytes);
        let ans = ws.json(
            &[
                "usd",
                "import",
                "--project",
                proj.to_str().unwrap(),
                "--file",
                p.to_str().unwrap(),
            ],
            1,
        );
        assert_eq!(ans["ok"], false, "{name}: {ans}");
        let code = ans["error"]["code"].as_str().unwrap();
        assert!(
            code.starts_with("usd.") || code == "limit.exceeded",
            "{name}: unexpected code {code}"
        );
        assert_eq!(code, expected_code, "{name}: {ans}");
        if code == "usd.parse_error" && name.ends_with(".usda") && name != "invalid_utf8.usda" {
            let msg = ans["error"]["message"].as_str().unwrap();
            assert!(
                msg.contains("line") && msg.contains("column"),
                "{name}: parse_error must include line and column, got: {msg}"
            );
        }
    }

    assert_eq!(fs::read(proj.join("project.json")).unwrap(), before);
    assert_eq!(
        project_json(&proj)["revision"].as_u64().unwrap(),
        before_rev
    );
}

#[test]
fn ac7_usdz_unsafe_member_path_rejected_without_writing_outside() {
    let ws = Workspace::new();
    let proj = ws.init_project("ac7.formora");
    let before = fs::read(proj.join("project.json")).unwrap();
    let escape_dir = ws.path("escape_check");
    fs::create_dir_all(&escape_dir).unwrap();

    for bad_name in ["../x", "/abs/root.usda", "sub\\x.usda"] {
        let payload = b"#usda 1.0\ndef Xform \"A\" {}\n";
        let zip = build_zip(&[(bad_name, payload, 0, crc32(payload))]);
        let usdz_path = ws.write(&format!("bad_{}.usdz", bad_name.len()), zip);
        let ans = ws.json(
            &[
                "usd",
                "import",
                "--project",
                proj.to_str().unwrap(),
                "--file",
                usdz_path.to_str().unwrap(),
            ],
            1,
        );
        assert_eq!(ans["error"]["code"], "usd.unsafe_path", "{bad_name}: {ans}");
    }

    assert!(!ws.path("x").exists(), "escaped file must not exist");
    assert_eq!(fs::read_dir(&escape_dir).unwrap().count(), 0);
    assert_eq!(fs::read(proj.join("project.json")).unwrap(), before);
}

#[test]
fn epic10_step5_round_trip_entity_count_and_volume() {
    let ws = Workspace::new();
    let src = ws.init_project("game.formora");
    let p = src.to_str().unwrap();
    for (id, kind, extra) in [
        (
            "floor",
            "cube",
            json!({"size": [4.0, 4.0, 0.1], "translation": [0.0, 0.0, -0.05]}),
        ),
        (
            "table",
            "cube",
            json!({"size": [1.2, 0.8, 0.75], "translation": [0.0, 0.0, 0.375]}),
        ),
        (
            "chair",
            "cube",
            json!({"size": [0.5, 0.5, 0.9], "translation": [1.0, 0.0, 0.45]}),
        ),
        ("camera", "camera", json!({"translation": [0.0, -4.0, 1.5]})),
        ("sun", "light", json!({"translation": [2.0, -2.0, 4.0]})),
    ] {
        let mut inp = json!({"id": id, "kind": kind});
        for (k, v) in extra.as_object().unwrap() {
            inp[k] = v.clone();
        }
        ws.json(
            &[
                "ops",
                "run",
                "scene.create",
                "--project",
                p,
                "--input",
                &inp.to_string(),
            ],
            0,
        );
    }

    let expected_vol = 4.0 * 4.0 * 0.1 + 1.2 * 0.8 * 0.75 + 0.5 * 0.5 * 0.9;
    let out_usda = ws.path("game.usda");
    ws.json(
        &[
            "usd",
            "export",
            "--project",
            p,
            "--output",
            out_usda.to_str().unwrap(),
        ],
        0,
    );

    let dst = ws.init_project("game_re.formora");
    ws.json(
        &[
            "usd",
            "import",
            "--project",
            dst.to_str().unwrap(),
            "--file",
            out_usda.to_str().unwrap(),
        ],
        0,
    );
    let src_doc = project_json(&src);
    let dst_doc = project_json(&dst);
    assert_eq!(
        dst_doc["entities"].as_object().unwrap().len(),
        src_doc["entities"].as_object().unwrap().len()
    );

    let mut total_vol = 0.0;
    for entity in dst_doc["entities"].as_object().unwrap().values() {
        if entity["content"]["kind"] == "mesh" {
            let mesh_id = entity["content"]["geometry"]["id"].as_str().unwrap();
            let (pts, faces) = mesh_data(&ws, &dst, mesh_id);
            total_vol += signed_mesh_volume(&pts, &faces);
        }
    }
    assert!(
        (total_vol - expected_vol).abs() / expected_vol <= 1e-6,
        "total_vol={total_vol}, expected={expected_vol}"
    );
}

#[test]
fn usd_inspect_reports_metadata_counts_and_unsupported_items() {
    let ws = Workspace::new();
    let usda = ws.write(
        "inspect.usda",
        r#"#usda 1.0
(
    defaultPrim = "Scene"
    metersPerUnit = 0.5
    upAxis = "Y"
)

def Xform "Scene"
{
    def Scope "Materials"
    {
        def Material "Mat"
        {
            token outputs:surface.connect = </Scene/Materials/Mat/Surface.outputs:surface>
            def Shader "Surface"
            {
                uniform token info:id = "UsdPreviewSurface"
                color3f inputs:diffuseColor = (0.8, 0.2, 0.1)
                token outputs:surface
            }
        }
    }
    def Mesh "Box"
    {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(0,0,0),(1,0,0),(1,1,0),(0,1,0)]
        def GeomSubset "slot_0"
        {
            uniform token elementType = "face"
            uniform token familyName = "materialBind"
            int[] indices = [0]
            rel material:binding = </Scene/Materials/Mat>
        }
    }
    def Camera "Cam" {}
    def DistantLight "Sun" {}
    def SphereLight "Bulb" {}
    def RectLight "Panel" {}
    def DomeLight "Sky" {}
    def BasisCurves "Hair" {}
}
"#,
    );

    let ans = ws.json(&["usd", "inspect", "--file", usda.to_str().unwrap()], 0);
    assert_eq!(ans["ok"], true);
    let r = &ans["result"];
    assert_eq!(r["meters_per_unit"].as_f64().unwrap(), 0.5);
    assert_eq!(r["up_axis"], "Y");
    assert_eq!(r["meshes"], 1);
    assert_eq!(r["materials"], 1);
    assert_eq!(r["cameras"], 1);
    assert_eq!(r["lights"], 4);
    assert!(!r["unsupported"].as_array().unwrap().is_empty());
}

#[test]
fn usd_import_warns_ignored_and_strict_rejects_unsupported_feature() {
    let ws = Workspace::new();
    let usda = ws.write(
        "unsupported.usda",
        r#"#usda 1.0
def Xform "Root"
{
    def BasisCurves "Strands" {}
}
"#,
    );
    let proj_loose = ws.init_project("loose.formora");
    let ans = ws.json(
        &[
            "usd",
            "import",
            "--project",
            proj_loose.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
        ],
        0,
    );
    let warnings = ans["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "usd.ignored"
            && w["message"].as_str().unwrap().contains("/Root/Strands")),
        "{warnings:?}"
    );

    let proj_strict = ws.init_project("strict.formora");
    let before = fs::read(proj_strict.join("project.json")).unwrap();
    let err = ws.json(
        &[
            "usd",
            "import",
            "--project",
            proj_strict.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
            "--strict",
            "true",
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "usd.unsupported_feature");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("/Root/Strands")
    );
    assert_eq!(fs::read(proj_strict.join("project.json")).unwrap(), before);
}

#[test]
fn usd_limits_depth_returns_limit_exceeded() {
    let ws = Workspace::new();
    let mut s = String::from("#usda 1.0\n");
    for i in 0..70 {
        s.push_str(&format!("def Xform \"N{i}\" {{\n"));
    }
    for _ in 0..70 {
        s.push_str("}\n");
    }
    let deep = ws.write("deep.usda", s);
    let proj = ws.init_project("deep.formora");
    let err = ws.json(
        &[
            "usd",
            "import",
            "--project",
            proj.to_str().unwrap(),
            "--file",
            deep.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "limit.exceeded", "{err}");
}

#[test]
fn regression_degenerate_singular_and_nonfinite_transforms_fail_cleanly() {
    let ws = Workspace::new();
    let proj = ws.init_project("bad_xform.formora");
    let before = fs::read(proj.join("project.json")).unwrap();

    let cases = [
        (
            "zero_orient.usda",
            r#"#usda 1.0
def Xform "A" {
    quatf xformOp:orient = (0, 0, 0, 0)
    uniform token[] xformOpOrder = ["xformOp:orient"]
}
"#,
        ),
        (
            "singular_invert_scale.usda",
            r#"#usda 1.0
def Xform "A" {
    float3 xformOp:scale = (0, 0, 0)
    uniform token[] xformOpOrder = ["!invert!xformOp:scale"]
}
"#,
        ),
        (
            "inf_translate.usda",
            r#"#usda 1.0
def Xform "A" {
    double3 xformOp:translate = (inf, 0, 0)
    uniform token[] xformOpOrder = ["xformOp:translate"]
}
"#,
        ),
        (
            "nan_matrix.usda",
            r#"#usda 1.0
def Xform "A" {
    matrix4d xformOp:transform = ((nan, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1))
    uniform token[] xformOpOrder = ["xformOp:transform"]
}
"#,
        ),
    ];

    for (name, body) in cases {
        let p = ws.write(name, body);
        let err = ws.json(
            &[
                "usd",
                "import",
                "--project",
                proj.to_str().unwrap(),
                "--file",
                p.to_str().unwrap(),
            ],
            1,
        );
        assert_eq!(err["error"]["code"], "usd.parse_error", "{name}: {err}");
    }
    assert_eq!(fs::read(proj.join("project.json")).unwrap(), before);
}

#[test]
fn regression_merged_content_child_checks_unsupported_under_strict_and_loose() {
    let ws = Workspace::new();
    let usda = ws.write(
        "merged_unsupported.usda",
        r#"#usda 1.0
def Xform "Box" {
    def Mesh "Geometry" (
        references = @other.usda@
    ) {
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
    }
}
"#,
    );

    let loose = ws.init_project("merged_loose.formora");
    let ans = ws.json(
        &[
            "usd",
            "import",
            "--project",
            loose.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
        ],
        0,
    );
    let warnings = ans["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "usd.ignored"
            && w["message"].as_str().unwrap().contains("/Box/Geometry")),
        "{warnings:?}"
    );

    let strict = ws.init_project("merged_strict.formora");
    let before = fs::read(strict.join("project.json")).unwrap();
    let err = ws.json(
        &[
            "usd",
            "import",
            "--project",
            strict.to_str().unwrap(),
            "--file",
            usda.to_str().unwrap(),
            "--strict",
            "true",
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "usd.unsupported_feature", "{err}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("/Box/Geometry")
    );
    assert_eq!(fs::read(strict.join("project.json")).unwrap(), before);
}
