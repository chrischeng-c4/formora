//! Procedural mesh primitive operations (`mesh.primitive_*`). See `docs/mesh.md#primitives`.
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{
    AttributeType, Domain, MAX_CORNERS, MAX_EDGES, MAX_FACE_CORNERS as TOPO_MAX_FACE_CORNERS,
    MAX_FACES, MAX_VERTICES, Mesh, Value as Attr,
};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::scene::{Entity, EntityKind, Geometry, Transform, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::f64::consts::PI;

const MAX_FACE_CORNERS: u32 = TOPO_MAX_FACE_CORNERS as u32;
const MIN_SEGMENTS: u32 = 3;
const MAX_SEGMENTS: u32 = 4096;
const MIN_RINGS: u32 = 2;
const MAX_RINGS: u32 = 4096;
const MIN_ICO_LEVEL: u32 = 1;
const MAX_ICO_LEVEL: u32 = 8;
const MAX_PLANE_CUTS: u32 = 2000;

/// Calls [`Registry::add`] for each `mesh.primitive_*` operation.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::edit(
            "mesh.primitive_cube",
            "Create a centered axis-aligned box mesh and matching scene entity",
            primitive_cube,
        )
        .example(json!({"mesh": "seat", "size": [0.45, 0.45, 0.05]})),
        Operation::edit(
            "mesh.primitive_plane",
            "Create a centered XY plane or subdivided grid mesh and matching scene entity",
            primitive_plane,
        )
        .example(json!({"mesh": "floor", "size": [2.0, 2.0], "cuts": [4, 4]})),
        Operation::edit(
            "mesh.primitive_circle",
            "Create a centered XY circle mesh (ngon, triangle fan, or wire) and matching scene entity",
            primitive_circle,
        )
        .example(json!({"mesh": "ring", "radius": 1.0, "segments": 32, "fill": "ngon"})),
        Operation::edit(
            "mesh.primitive_cylinder",
            "Create a centered Z-up closed cylinder mesh and matching scene entity",
            primitive_cylinder,
        )
        .example(json!({"mesh": "leg", "radius": 0.025, "height": 0.45, "segments": 32})),
        Operation::edit(
            "mesh.primitive_cone",
            "Create a centered Z-up cone or frustum mesh and matching scene entity",
            primitive_cone,
        )
        .example(json!({"mesh": "cone", "radius": 1.0, "top_radius": 0.0, "height": 2.0, "segments": 32})),
        Operation::edit(
            "mesh.primitive_uv_sphere",
            "Create a centered Z-up UV sphere mesh and matching scene entity",
            primitive_uv_sphere,
        )
        .example(json!({"mesh": "ball", "radius": 1.0, "segments": 32, "rings": 16})),
        Operation::edit(
            "mesh.primitive_ico_sphere",
            "Create a centered geodesic icosphere mesh and matching scene entity",
            primitive_ico_sphere,
        )
        .example(json!({"mesh": "blob", "radius": 0.3, "level": 3})),
        Operation::edit(
            "mesh.primitive_torus",
            "Create a centered Z-up torus mesh and matching scene entity",
            primitive_torus,
        )
        .example(json!({
            "mesh": "torus",
            "major_radius": 1.0,
            "minor_radius": 0.25,
            "major_segments": 48,
            "minor_segments": 24
        })),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- common output & validation ----

#[derive(Serialize, JsonSchema)]
struct PrimitiveCreated {
    /// The mesh asset ID.
    mesh: String,
    /// The created scene entity ID (equal to `mesh`).
    entity: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
}

fn default_translation() -> [f64; 3] {
    [0.0, 0.0, 0.0]
}

fn default_cube_size() -> [f64; 3] {
    [2.0, 2.0, 2.0]
}

fn default_plane_size() -> [f64; 2] {
    [2.0, 2.0]
}

fn default_plane_cuts() -> [u32; 2] {
    [0, 0]
}

fn default_radius() -> f64 {
    1.0
}

fn default_zero() -> f64 {
    0.0
}

fn default_height() -> f64 {
    2.0
}

fn default_segments() -> u32 {
    32
}

fn default_rings() -> u32 {
    16
}

fn default_ico_level() -> u32 {
    2
}

fn default_minor_radius() -> f64 {
    0.25
}

fn default_major_segments() -> u32 {
    48
}

fn default_minor_segments() -> u32 {
    24
}

fn invalid_param(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::MeshInvalidParameter, path, message)
}

fn check_translation(translation: [f64; 3]) -> Result<()> {
    if !translation.iter().all(|v| v.is_finite()) {
        return Err(invalid_param(
            "/translation",
            "translation components must be finite numbers",
        ));
    }
    Ok(())
}

fn check_positive(path: &str, value: f64, label: &str) -> Result<()> {
    if !value.is_finite() || value <= 0.0 {
        return Err(invalid_param(
            path,
            format!("{label} must be finite and greater than 0"),
        ));
    }
    Ok(())
}

fn check_non_negative(path: &str, value: f64, label: &str) -> Result<()> {
    if !value.is_finite() || value < 0.0 {
        return Err(invalid_param(
            path,
            format!("{label} must be finite and at least 0"),
        ));
    }
    Ok(())
}

fn check_u32_range(path: &str, value: u32, min: u32, max: u32, label: &str) -> Result<()> {
    if !(min..=max).contains(&value) {
        return Err(invalid_param(
            path,
            format!("{label} must be between {min} and {max}"),
        ));
    }
    Ok(())
}

fn check_mesh_counts(vertices: u64, edges: u64, faces: u64, corners: u64) -> Result<()> {
    if vertices > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("vertex count {vertices} exceeds limit {MAX_VERTICES}"),
        ));
    }
    if edges > MAX_EDGES as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("edge count {edges} exceeds limit {MAX_EDGES}"),
        ));
    }
    if faces > MAX_FACES as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("face count {faces} exceeds limit {MAX_FACES}"),
        ));
    }
    if corners > MAX_CORNERS as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("corner count {corners} exceeds limit {MAX_CORNERS}"),
        ));
    }
    Ok(())
}

fn check_target_ids(cx: &EditContext, mesh: &str) -> Result<()> {
    check_new_id("/mesh", mesh)?;
    if cx.scene().mesh_assets.contains_key(mesh) {
        return Err(Error::new(
            Code::MeshAlreadyExists,
            "/mesh",
            format!("mesh asset {} already exists", quoted(mesh)),
        ));
    }
    if cx.scene().entities.contains_key(mesh) {
        return Err(Error::new(
            Code::EntityExists,
            "/mesh",
            format!("entity {} already exists", quoted(mesh)),
        ));
    }
    Ok(())
}

fn mesh_build_err(error: formora_core::mesh::topology::MeshError) -> Error {
    Error::new(error.code.as_code(), "/mesh", error.message)
}

fn build_with_uvs(positions: &[[f64; 3]], faces: &[Vec<u32>], uvs: &[[f64; 2]]) -> Result<Mesh> {
    let mut mesh = Mesh::from_faces(positions, faces).map_err(mesh_build_err)?;
    mesh.add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .map_err(mesh_build_err)?;
    let mut idx = 0usize;
    for face in mesh.faces().collect::<Vec<_>>() {
        for corner in mesh.face_corners(face).collect::<Vec<_>>() {
            mesh.set_value("uv", corner, Attr::Vec2(uvs[idx]))
                .map_err(mesh_build_err)?;
            idx += 1;
        }
    }
    Ok(mesh)
}

fn commit_primitive(
    cx: &mut EditContext,
    mesh_id: String,
    mesh: Mesh,
    translation: [f64; 3],
) -> Result<PrimitiveCreated> {
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let handle = MeshHandle::from_topology(mesh, None);
    let asset = handle.id().to_string();
    let scene = cx.scene_mut();
    scene.mesh_assets.insert(mesh_id.clone(), handle);
    scene.entities.insert(
        mesh_id.clone(),
        Entity {
            name: mesh_id.clone(),
            parent: None,
            transform: Transform {
                translation,
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: mesh_id.clone(),
                },
                material: None,
            },
        },
    );
    Ok(PrimitiveCreated {
        mesh: mesh_id.clone(),
        entity: mesh_id,
        asset,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic,
    })
}

fn circle_xy(radius: f64, i: u32, segments: u32) -> (f64, f64, f64, f64) {
    let theta = 2.0 * PI * f64::from(i) / f64::from(segments);
    let c = libm::cos(theta);
    let s = libm::sin(theta);
    (radius * c, radius * s, c, s)
}

// ---- 1. mesh.primitive_cube ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveCube {
    /// The new mesh asset and entity ID. A new ID has 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Box extents [x, y, z] in metres. Each component must be finite and > 0.
    #[serde(default = "default_cube_size")]
    size: [f64; 3],
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_cube(cx: &mut EditContext, input: PrimitiveCube) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    for component in input.size {
        check_positive("/size", component, "size")?;
    }
    let [hx, hy, hz] = input.size.map(|v| v * 0.5);
    let positions = [
        [-hx, -hy, -hz],
        [hx, -hy, -hz],
        [hx, hy, -hz],
        [-hx, hy, -hz],
        [-hx, -hy, hz],
        [hx, -hy, hz],
        [hx, hy, hz],
        [-hx, hy, hz],
    ];
    let faces = vec![
        vec![4, 5, 6, 7], // +Z
        vec![3, 2, 1, 0], // -Z
        vec![1, 2, 6, 5], // +X
        vec![3, 0, 4, 7], // -X
        vec![2, 3, 7, 6], // +Y
        vec![0, 1, 5, 4], // -Y
    ];
    let mut uvs = Vec::with_capacity(24);
    for _ in 0..6 {
        uvs.extend_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 2. mesh.primitive_plane ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitivePlane {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Plane extents [x, y] in metres. Each component must be finite and > 0.
    #[serde(default = "default_plane_size")]
    size: [f64; 2],
    /// Interior subdivision cuts along [x, y], each from 0 to 2000.
    #[serde(default = "default_plane_cuts")]
    cuts: [u32; 2],
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_plane(cx: &mut EditContext, input: PrimitivePlane) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    for component in input.size {
        check_positive("/size", component, "size")?;
    }
    for cut in input.cuts {
        if cut > MAX_PLANE_CUTS {
            return Err(invalid_param(
                "/cuts",
                format!("cuts must be between 0 and {MAX_PLANE_CUTS}"),
            ));
        }
    }
    let [sx, sy] = input.size;
    let [cx_cuts, cy_cuts] = input.cuts;
    let nx = cx_cuts + 1;
    let ny = cy_cuts + 1;
    let nx64 = u64::from(nx);
    let ny64 = u64::from(ny);
    check_mesh_counts(
        (nx64 + 1) * (ny64 + 1),
        nx64 * (ny64 + 1) + ny64 * (nx64 + 1),
        nx64 * ny64,
        4 * nx64 * ny64,
    )?;
    let mut positions = Vec::with_capacity(((nx + 1) * (ny + 1)) as usize);
    for j in 0..=ny {
        let y = -0.5 * sy + sy * f64::from(j) / f64::from(ny);
        for i in 0..=nx {
            let x = -0.5 * sx + sx * f64::from(i) / f64::from(nx);
            positions.push([x, y, 0.0]);
        }
    }
    let row = nx + 1;
    let mut faces = Vec::with_capacity((nx * ny) as usize);
    let mut uvs = Vec::with_capacity((nx * ny * 4) as usize);
    for j in 0..ny {
        let v0 = f64::from(j) / f64::from(ny);
        let v1 = f64::from(j + 1) / f64::from(ny);
        for i in 0..nx {
            let u0 = f64::from(i) / f64::from(nx);
            let u1 = f64::from(i + 1) / f64::from(nx);
            let a = j * row + i;
            let b = a + 1;
            let c = a + row + 1;
            let d = a + row;
            faces.push(vec![a, b, c, d]);
            uvs.extend_from_slice(&[[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
        }
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 3. mesh.primitive_circle ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CircleFill {
    #[default]
    Ngon,
    TriangleFan,
    None,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveCircle {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Circle radius in metres (finite and > 0).
    #[serde(default = "default_radius")]
    radius: f64,
    /// Perimeter vertex count, from 3 to 4096 (at most 1024 when fill is ngon).
    #[serde(default = "default_segments")]
    segments: u32,
    /// Face fill mode: ngon (default), triangle_fan, or none (wire loop).
    #[serde(default)]
    fill: CircleFill,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_circle(cx: &mut EditContext, input: PrimitiveCircle) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_positive("/radius", input.radius, "radius")?;
    check_u32_range(
        "/segments",
        input.segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "segments",
    )?;
    if input.fill == CircleFill::Ngon && input.segments > MAX_FACE_CORNERS {
        return Err(invalid_param(
            "/segments",
            format!("ngon circle fill supports at most {MAX_FACE_CORNERS} segments"),
        ));
    }
    let n = input.segments;
    match input.fill {
        CircleFill::None => {
            let mut mesh = Mesh::default();
            let mut verts = Vec::with_capacity(n as usize);
            for i in 0..n {
                let (x, y, _, _) = circle_xy(input.radius, i, n);
                verts.push(mesh.add_vertex([x, y, 0.0]).map_err(mesh_build_err)?);
            }
            for i in 0..n {
                let next = (i + 1) % n;
                mesh.add_edge(verts[i as usize], verts[next as usize])
                    .map_err(mesh_build_err)?;
            }
            mesh.add_layer("uv", Domain::Corner, AttributeType::Vec2)
                .map_err(mesh_build_err)?;
            commit_primitive(cx, input.mesh, mesh, input.translation)
        }
        CircleFill::Ngon => {
            let mut positions = Vec::with_capacity(n as usize);
            let mut uvs = Vec::with_capacity(n as usize);
            for i in 0..n {
                let (x, y, c, s) = circle_xy(input.radius, i, n);
                positions.push([x, y, 0.0]);
                uvs.push([0.5 + 0.5 * c, 0.5 + 0.5 * s]);
            }
            let faces = vec![(0..n).collect()];
            let mesh = build_with_uvs(&positions, &faces, &uvs)?;
            commit_primitive(cx, input.mesh, mesh, input.translation)
        }
        CircleFill::TriangleFan => {
            let mut positions = Vec::with_capacity((n + 1) as usize);
            let mut ring_uvs = Vec::with_capacity(n as usize);
            for i in 0..n {
                let (x, y, c, s) = circle_xy(input.radius, i, n);
                positions.push([x, y, 0.0]);
                ring_uvs.push([0.5 + 0.5 * c, 0.5 + 0.5 * s]);
            }
            positions.push([0.0, 0.0, 0.0]);
            let center = n;
            let mut faces = Vec::with_capacity(n as usize);
            let mut uvs = Vec::with_capacity((n * 3) as usize);
            for i in 0..n {
                let next = (i + 1) % n;
                faces.push(vec![center, i, next]);
                uvs.extend_from_slice(&[[0.5, 0.5], ring_uvs[i as usize], ring_uvs[next as usize]]);
            }
            let mesh = build_with_uvs(&positions, &faces, &uvs)?;
            commit_primitive(cx, input.mesh, mesh, input.translation)
        }
    }
}

// ---- shared cap helpers for cylinder & cone ----

fn add_bottom_cap(
    positions: &mut Vec<[f64; 3]>,
    faces: &mut Vec<Vec<u32>>,
    uvs: &mut Vec<[f64; 2]>,
    ring_start: u32,
    n: u32,
    z: f64,
) {
    if n <= MAX_FACE_CORNERS {
        let face: Vec<u32> = (0..n).rev().map(|i| ring_start + i).collect();
        for i in (0..n).rev() {
            let (_, _, c, s) = circle_xy(1.0, i, n);
            uvs.push([0.5 + 0.5 * c, 0.5 + 0.5 * s]);
        }
        faces.push(face);
    } else {
        let center = positions.len() as u32;
        positions.push([0.0, 0.0, z]);
        for i in 0..n {
            let next = (i + 1) % n;
            let (_, _, ci, si) = circle_xy(1.0, i, n);
            let (_, _, cn, sn) = circle_xy(1.0, next, n);
            faces.push(vec![center, ring_start + next, ring_start + i]);
            uvs.extend_from_slice(&[
                [0.5, 0.5],
                [0.5 + 0.5 * cn, 0.5 + 0.5 * sn],
                [0.5 + 0.5 * ci, 0.5 + 0.5 * si],
            ]);
        }
    }
}

fn add_top_cap(
    positions: &mut Vec<[f64; 3]>,
    faces: &mut Vec<Vec<u32>>,
    uvs: &mut Vec<[f64; 2]>,
    ring_start: u32,
    n: u32,
    z: f64,
) {
    if n <= MAX_FACE_CORNERS {
        let face: Vec<u32> = (0..n).map(|i| ring_start + i).collect();
        for i in 0..n {
            let (_, _, c, s) = circle_xy(1.0, i, n);
            uvs.push([0.5 + 0.5 * c, 0.5 + 0.5 * s]);
        }
        faces.push(face);
    } else {
        let center = positions.len() as u32;
        positions.push([0.0, 0.0, z]);
        for i in 0..n {
            let next = (i + 1) % n;
            let (_, _, ci, si) = circle_xy(1.0, i, n);
            let (_, _, cn, sn) = circle_xy(1.0, next, n);
            faces.push(vec![center, ring_start + i, ring_start + next]);
            uvs.extend_from_slice(&[
                [0.5, 0.5],
                [0.5 + 0.5 * ci, 0.5 + 0.5 * si],
                [0.5 + 0.5 * cn, 0.5 + 0.5 * sn],
            ]);
        }
    }
}

fn add_frustum_sides(
    faces: &mut Vec<Vec<u32>>,
    uvs: &mut Vec<[f64; 2]>,
    bottom_start: u32,
    top_start: u32,
    n: u32,
) {
    for i in 0..n {
        let next = (i + 1) % n;
        let u0 = f64::from(i) / f64::from(n);
        let u1 = f64::from(i + 1) / f64::from(n);
        faces.push(vec![
            bottom_start + i,
            bottom_start + next,
            top_start + next,
            top_start + i,
        ]);
        uvs.extend_from_slice(&[[u0, 0.0], [u1, 0.0], [u1, 1.0], [u0, 1.0]]);
    }
}

// ---- 4. mesh.primitive_cylinder ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveCylinder {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Cylinder radius in metres (finite and > 0).
    #[serde(default = "default_radius")]
    radius: f64,
    /// Cylinder height along Z in metres (finite and > 0).
    #[serde(default = "default_height")]
    height: f64,
    /// Radial segment count, from 3 to 4096.
    #[serde(default = "default_segments")]
    segments: u32,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_cylinder(cx: &mut EditContext, input: PrimitiveCylinder) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_positive("/radius", input.radius, "radius")?;
    check_positive("/height", input.height, "height")?;
    check_u32_range(
        "/segments",
        input.segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "segments",
    )?;
    let n = input.segments;
    let hz = input.height * 0.5;
    let mut positions = Vec::with_capacity((2 * n + 2) as usize);
    for i in 0..n {
        let (x, y, _, _) = circle_xy(input.radius, i, n);
        positions.push([x, y, -hz]);
    }
    for i in 0..n {
        let (x, y, _, _) = circle_xy(input.radius, i, n);
        positions.push([x, y, hz]);
    }
    let mut faces = Vec::with_capacity((n + 2) as usize);
    let mut uvs = Vec::with_capacity((n * 6) as usize);
    add_frustum_sides(&mut faces, &mut uvs, 0, n, n);
    add_bottom_cap(&mut positions, &mut faces, &mut uvs, 0, n, -hz);
    add_top_cap(&mut positions, &mut faces, &mut uvs, n, n, hz);
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 5. mesh.primitive_cone ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveCone {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Bottom radius in metres (finite and >= 0). Cannot both be 0 with top_radius.
    #[serde(default = "default_radius")]
    radius: f64,
    /// Top radius in metres (finite and >= 0). Cannot both be 0 with radius.
    #[serde(default = "default_zero")]
    top_radius: f64,
    /// Cone height along Z in metres (finite and > 0).
    #[serde(default = "default_height")]
    height: f64,
    /// Radial segment count, from 3 to 4096.
    #[serde(default = "default_segments")]
    segments: u32,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_cone(cx: &mut EditContext, input: PrimitiveCone) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_non_negative("/radius", input.radius, "radius")?;
    check_non_negative("/top_radius", input.top_radius, "top_radius")?;
    if input.radius == 0.0 && input.top_radius == 0.0 {
        return Err(invalid_param(
            "/radius",
            "radius and top_radius cannot both be 0",
        ));
    }
    check_positive("/height", input.height, "height")?;
    check_u32_range(
        "/segments",
        input.segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "segments",
    )?;
    let n = input.segments;
    let hz = input.height * 0.5;
    let mut positions = Vec::with_capacity((2 * n + 2) as usize);
    let mut faces = Vec::with_capacity((n + 2) as usize);
    let mut uvs = Vec::with_capacity((n * 6) as usize);
    if input.top_radius == 0.0 {
        for i in 0..n {
            let (x, y, _, _) = circle_xy(input.radius, i, n);
            positions.push([x, y, -hz]);
        }
        let apex = n;
        positions.push([0.0, 0.0, hz]);
        for i in 0..n {
            let next = (i + 1) % n;
            let u0 = f64::from(i) / f64::from(n);
            let u1 = f64::from(i + 1) / f64::from(n);
            faces.push(vec![i, next, apex]);
            uvs.extend_from_slice(&[[u0, 0.0], [u1, 0.0], [0.5 * (u0 + u1), 1.0]]);
        }
        add_bottom_cap(&mut positions, &mut faces, &mut uvs, 0, n, -hz);
    } else if input.radius == 0.0 {
        for i in 0..n {
            let (x, y, _, _) = circle_xy(input.top_radius, i, n);
            positions.push([x, y, hz]);
        }
        let apex = n;
        positions.push([0.0, 0.0, -hz]);
        for i in 0..n {
            let next = (i + 1) % n;
            let u0 = f64::from(i) / f64::from(n);
            let u1 = f64::from(i + 1) / f64::from(n);
            faces.push(vec![next, i, apex]);
            uvs.extend_from_slice(&[[u1, 1.0], [u0, 1.0], [0.5 * (u0 + u1), 0.0]]);
        }
        add_top_cap(&mut positions, &mut faces, &mut uvs, 0, n, hz);
    } else {
        for i in 0..n {
            let (x, y, _, _) = circle_xy(input.radius, i, n);
            positions.push([x, y, -hz]);
        }
        for i in 0..n {
            let (x, y, _, _) = circle_xy(input.top_radius, i, n);
            positions.push([x, y, hz]);
        }
        add_frustum_sides(&mut faces, &mut uvs, 0, n, n);
        add_bottom_cap(&mut positions, &mut faces, &mut uvs, 0, n, -hz);
        add_top_cap(&mut positions, &mut faces, &mut uvs, n, n, hz);
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 6. mesh.primitive_uv_sphere ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveUvSphere {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Sphere radius in metres (finite and > 0).
    #[serde(default = "default_radius")]
    radius: f64,
    /// Longitudinal segments, from 3 to 4096.
    #[serde(default = "default_segments")]
    segments: u32,
    /// Latitudinal rings, from 2 to 4096.
    #[serde(default = "default_rings")]
    rings: u32,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_uv_sphere(cx: &mut EditContext, input: PrimitiveUvSphere) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_positive("/radius", input.radius, "radius")?;
    check_u32_range(
        "/segments",
        input.segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "segments",
    )?;
    check_u32_range("/rings", input.rings, MIN_RINGS, MAX_RINGS, "rings")?;
    let s = input.segments;
    let r_count = input.rings;
    let s64 = u64::from(s);
    let r64 = u64::from(r_count);
    check_mesh_counts(
        2 + (r64 - 1) * s64,
        s64 * (2 * r64 - 1),
        r64 * s64,
        (4 * r64 - 2) * s64,
    )?;
    let radius = input.radius;
    let mut positions = Vec::with_capacity((2 + (r_count - 1) * s) as usize);
    positions.push([0.0, 0.0, -radius]); // south pole = 0
    for ring in 1..r_count {
        let phi = -0.5 * PI + PI * f64::from(ring) / f64::from(r_count);
        let z = radius * libm::sin(phi);
        let ring_r = radius * libm::cos(phi);
        for seg in 0..s {
            let (x, y, _, _) = circle_xy(ring_r, seg, s);
            positions.push([x, y, z]);
        }
    }
    let north = positions.len() as u32;
    positions.push([0.0, 0.0, radius]);

    let ring_vertex = |ring: u32, seg: u32| 1 + (ring - 1) * s + (seg % s);
    let mut faces = Vec::with_capacity((r_count * s) as usize);
    let mut uvs = Vec::with_capacity((r_count * s * 4) as usize);

    // Bottom cap triangles
    let v1 = 1.0 / f64::from(r_count);
    for seg in 0..s {
        let u0 = f64::from(seg) / f64::from(s);
        let u1 = f64::from(seg + 1) / f64::from(s);
        faces.push(vec![0, ring_vertex(1, seg + 1), ring_vertex(1, seg)]);
        uvs.extend_from_slice(&[[0.5 * (u0 + u1), 0.0], [u1, v1], [u0, v1]]);
    }
    // Middle quads
    for ring in 1..(r_count - 1) {
        let vb = f64::from(ring) / f64::from(r_count);
        let vt = f64::from(ring + 1) / f64::from(r_count);
        for seg in 0..s {
            let u0 = f64::from(seg) / f64::from(s);
            let u1 = f64::from(seg + 1) / f64::from(s);
            faces.push(vec![
                ring_vertex(ring, seg),
                ring_vertex(ring, seg + 1),
                ring_vertex(ring + 1, seg + 1),
                ring_vertex(ring + 1, seg),
            ]);
            uvs.extend_from_slice(&[[u0, vb], [u1, vb], [u1, vt], [u0, vt]]);
        }
    }
    // Top cap triangles
    let vb = f64::from(r_count - 1) / f64::from(r_count);
    for seg in 0..s {
        let u0 = f64::from(seg) / f64::from(s);
        let u1 = f64::from(seg + 1) / f64::from(s);
        faces.push(vec![
            ring_vertex(r_count - 1, seg),
            ring_vertex(r_count - 1, seg + 1),
            north,
        ]);
        uvs.extend_from_slice(&[[u0, vb], [u1, vb], [0.5 * (u0 + u1), 1.0]]);
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 7. mesh.primitive_ico_sphere ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveIcoSphere {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Sphere radius in metres (finite and > 0).
    #[serde(default = "default_radius")]
    radius: f64,
    /// Subdivision level from 1 (base icosahedron, V=12, F=20) to 8.
    #[serde(default = "default_ico_level")]
    level: u32,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn normalize_unit(p: [f64; 3]) -> [f64; 3] {
    let len = libm::sqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2]);
    let s = 1.0 / len;
    [p[0] * s, p[1] * s, p[2] * s]
}

fn spherical_uv(unit: [f64; 3]) -> [f64; 2] {
    let u = 0.5 + libm::atan2(unit[1], unit[0]) / (2.0 * PI);
    let nz = unit[2].clamp(-1.0, 1.0);
    let v = 0.5 + libm::asin(nz) / PI;
    [u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)]
}

fn primitive_ico_sphere(
    cx: &mut EditContext,
    input: PrimitiveIcoSphere,
) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_positive("/radius", input.radius, "radius")?;
    check_u32_range("/level", input.level, MIN_ICO_LEVEL, MAX_ICO_LEVEL, "level")?;
    let r = input.radius;
    let t = (1.0 + libm::sqrt(5.0)) * 0.5;
    let mut positions: Vec<[f64; 3]> = vec![
        [-1.0, t, 0.0],
        [1.0, t, 0.0],
        [-1.0, -t, 0.0],
        [1.0, -t, 0.0],
        [0.0, -1.0, t],
        [0.0, 1.0, t],
        [0.0, -1.0, -t],
        [0.0, 1.0, -t],
        [t, 0.0, -1.0],
        [t, 0.0, 1.0],
        [-t, 0.0, -1.0],
        [-t, 0.0, 1.0],
    ]
    .into_iter()
    .map(normalize_unit)
    .collect();

    let mut tris: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];

    for _ in 1..input.level {
        let mut cache: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut next_tris = Vec::with_capacity(tris.len() * 4);
        let mut midpoint = |a: u32, b: u32| -> u32 {
            let key = (a.min(b), a.max(b));
            if let Some(&idx) = cache.get(&key) {
                return idx;
            }
            let pa = positions[a as usize];
            let pb = positions[b as usize];
            let mid = normalize_unit([
                0.5 * (pa[0] + pb[0]),
                0.5 * (pa[1] + pb[1]),
                0.5 * (pa[2] + pb[2]),
            ]);
            let idx = positions.len() as u32;
            positions.push(mid);
            cache.insert(key, idx);
            idx
        };
        for [a, b, c] in tris {
            let ab = midpoint(a, b);
            let bc = midpoint(b, c);
            let ca = midpoint(c, a);
            next_tris.push([a, ab, ca]);
            next_tris.push([b, bc, ab]);
            next_tris.push([c, ca, bc]);
            next_tris.push([ab, bc, ca]);
        }
        tris = next_tris;
    }

    let mut faces = Vec::with_capacity(tris.len());
    let mut uvs = Vec::with_capacity(tris.len() * 3);
    for [a, b, c] in tris {
        faces.push(vec![a, b, c]);
        uvs.push(spherical_uv(positions[a as usize]));
        uvs.push(spherical_uv(positions[b as usize]));
        uvs.push(spherical_uv(positions[c as usize]));
    }
    for p in &mut positions {
        *p = [p[0] * r, p[1] * r, p[2] * r];
        if !p.iter().all(|v| v.is_finite()) {
            return Err(invalid_param(
                "/radius",
                "radius produces non-finite vertex positions",
            ));
        }
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

// ---- 8. mesh.primitive_torus ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrimitiveTorus {
    /// The new mesh asset and entity ID.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Distance from origin to tube center in metres (finite and > 0).
    #[serde(default = "default_radius")]
    major_radius: f64,
    /// Tube radius in metres (finite and > 0).
    #[serde(default = "default_minor_radius")]
    minor_radius: f64,
    /// Segments around the main ring, from 3 to 4096.
    #[serde(default = "default_major_segments")]
    major_segments: u32,
    /// Segments around the tube cross-section, from 3 to 4096.
    #[serde(default = "default_minor_segments")]
    minor_segments: u32,
    /// World translation [x, y, z] in metres for the created entity.
    #[serde(default = "default_translation")]
    translation: [f64; 3],
}

fn primitive_torus(cx: &mut EditContext, input: PrimitiveTorus) -> Result<PrimitiveCreated> {
    check_target_ids(cx, &input.mesh)?;
    check_translation(input.translation)?;
    check_positive("/major_radius", input.major_radius, "major_radius")?;
    check_positive("/minor_radius", input.minor_radius, "minor_radius")?;
    check_u32_range(
        "/major_segments",
        input.major_segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "major_segments",
    )?;
    check_u32_range(
        "/minor_segments",
        input.minor_segments,
        MIN_SEGMENTS,
        MAX_SEGMENTS,
        "minor_segments",
    )?;
    let maj = input.major_segments;
    let min = input.minor_segments;
    let maj64 = u64::from(maj);
    let min64 = u64::from(min);
    check_mesh_counts(
        maj64 * min64,
        2 * maj64 * min64,
        maj64 * min64,
        4 * maj64 * min64,
    )?;
    let big_r = input.major_radius;
    let small_r = input.minor_radius;
    let mut positions = Vec::with_capacity((maj * min) as usize);
    for i in 0..maj {
        let (_, _, cu, su) = circle_xy(1.0, i, maj);
        for j in 0..min {
            let (_, _, cv, sv) = circle_xy(1.0, j, min);
            let ring_r = big_r + small_r * cv;
            positions.push([ring_r * cu, ring_r * su, small_r * sv]);
        }
    }
    let idx = |i: u32, j: u32| (i % maj) * min + (j % min);
    let mut faces = Vec::with_capacity((maj * min) as usize);
    let mut uvs = Vec::with_capacity((maj * min * 4) as usize);
    for i in 0..maj {
        let u0 = f64::from(i) / f64::from(maj);
        let u1 = f64::from(i + 1) / f64::from(maj);
        for j in 0..min {
            let v0 = f64::from(j) / f64::from(min);
            let v1 = f64::from(j + 1) / f64::from(min);
            faces.push(vec![
                idx(i, j),
                idx(i + 1, j),
                idx(i + 1, j + 1),
                idx(i, j + 1),
            ]);
            uvs.extend_from_slice(&[[u0, v0], [u1, v0], [u1, v1], [u0, v1]]);
        }
    }
    let mesh = build_with_uvs(&positions, &faces, &uvs)?;
    commit_primitive(cx, input.mesh, mesh, input.translation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_translation_rejects_non_finite_values() {
        let err = check_translation([f64::NAN, 0.0, 0.0]).unwrap_err();
        assert_eq!(err.code, Code::MeshInvalidParameter);
        assert_eq!(err.path, "/translation");
        let err = check_translation([0.0, f64::INFINITY, 0.0]).unwrap_err();
        assert_eq!(err.code, Code::MeshInvalidParameter);
        assert_eq!(err.path, "/translation");
    }

    #[test]
    fn check_mesh_counts_enforces_every_topology_limit() {
        assert!(check_mesh_counts(10, 10, 10, 10).is_ok());
        for args in [
            (MAX_VERTICES as u64 + 1, 0, 0, 0),
            (0, MAX_EDGES as u64 + 1, 0, 0),
            (0, 0, MAX_FACES as u64 + 1, 0),
            (0, 0, 0, MAX_CORNERS as u64 + 1),
        ] {
            let err = check_mesh_counts(args.0, args.1, args.2, args.3).unwrap_err();
            assert_eq!(err.code, Code::MeshLimitExceeded);
            assert_eq!(err.path, "/mesh");
        }
    }
}
