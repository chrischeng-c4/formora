//! Feedback operations: `measure.*` and `validate.run`. See `docs/feedback.md`.
use crate::{DiagnosticCode, PolygonTriangle, tessellate_valid};
use formora_core::error::{Code, Error, did_you_mean, quoted};
use formora_core::evaluated::{Element, EvaluatedScene};
use formora_core::json::pointer;
use formora_core::mesh::MeshAsset;
use formora_core::operation::{
    Operation, QueryContext, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{EntityKind, Geometry, Scene};
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of problems returned by `validate.run`.
pub const MAX_PROBLEMS: usize = 1000;

/// Minimum triangle area in m² before a triangle is flagged as degenerate.
const DEGENERATE_AREA_EPS: f64 = 1e-12;
/// Minimum signed volume magnitude in m³ for inverted normal detection.
const INVERTED_VOLUME_EPS: f64 = 1e-12;
/// Tolerance for 2D UV interior overlap separation.
const UV_OVERLAP_EPS: f64 = 1e-9;

pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let box_a = || {
        (
            "scene.create",
            json!({"id": "floor", "kind": "cube", "size": [4, 3, 0.1]}),
        )
    };
    let box_b = || {
        (
            "scene.create",
            json!({"id": "wall", "kind": "cube", "size": [4, 0.2, 2.5], "translation": [0, 1.5, 1.25]}),
        )
    };
    for operation in [
        Operation::query(
            "measure.bounds",
            "Compute the world-space axis-aligned bounding box of entities",
            measure_bounds,
        )
        .example_after([box_a()], json!({"ids": ["floor"]})),
        Operation::query(
            "measure.distance",
            "Measure exact f64 distance between two entities or two 3D points",
            measure_distance,
        )
        .example_after(
            [box_a(), box_b()],
            json!({"from": "floor", "to": "wall", "mode": "bounds"}),
        )
        .example(json!({"points": [[0, 0, 0], [3, 4, 0]]})),
        Operation::query(
            "measure.angle",
            "Measure the angle between three 3D points or two entity axes",
            measure_angle,
        )
        .example(json!({"points": [[1, 0, 0], [0, 0, 0], [0, 1, 0]]})),
        Operation::query(
            "measure.mesh",
            "Measure world-space surface area, volume, counts and Euler characteristic of meshes",
            measure_mesh,
        )
        .example_after([box_a()], json!({"ids": ["floor"]})),
        Operation::query(
            "validate.run",
            "Validate scene references, mesh topology, normals, UVs and budgets",
            validate_run,
        )
        .unchecked()
        .example_after([box_a()], json!({"max_triangles": 100000})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared helpers ----

fn unknown_element(evaluated: &EvaluatedScene, path: &str, id: &str) -> Error {
    let hint = did_you_mean(id, evaluated.elements.keys().map(String::as_str));
    Error::new(
        Code::EntityNotFound,
        path,
        format!("entity {} does not exist", quoted(id)),
    )
    .hint(hint)
}

fn cube_quads(size: [f64; 3]) -> [[DVec3; 4]; 6] {
    let (x, y, z) = (size[0] / 2.0, size[1] / 2.0, size[2] / 2.0);
    [
        [
            DVec3::new(-x, -y, z),
            DVec3::new(x, -y, z),
            DVec3::new(x, y, z),
            DVec3::new(-x, y, z),
        ],
        [
            DVec3::new(-x, y, -z),
            DVec3::new(x, y, -z),
            DVec3::new(x, -y, -z),
            DVec3::new(-x, -y, -z),
        ],
        [
            DVec3::new(x, -y, -z),
            DVec3::new(x, y, -z),
            DVec3::new(x, y, z),
            DVec3::new(x, -y, z),
        ],
        [
            DVec3::new(-x, y, -z),
            DVec3::new(-x, -y, -z),
            DVec3::new(-x, -y, z),
            DVec3::new(-x, y, z),
        ],
        [
            DVec3::new(x, y, -z),
            DVec3::new(-x, y, -z),
            DVec3::new(-x, y, z),
            DVec3::new(x, y, z),
        ],
        [
            DVec3::new(-x, -y, -z),
            DVec3::new(x, -y, -z),
            DVec3::new(x, -y, z),
            DVec3::new(-x, -y, z),
        ],
    ]
}

fn plane_quad(size: [f64; 2]) -> [DVec3; 4] {
    let (x, y) = (size[0] / 2.0, size[1] / 2.0);
    [
        DVec3::new(-x, -y, 0.0),
        DVec3::new(x, -y, 0.0),
        DVec3::new(x, y, 0.0),
        DVec3::new(-x, y, 0.0),
    ]
}

fn canonical_edge<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str, bool) {
    if a <= b { (a, b, true) } else { (b, a, false) }
}

fn vec3_length(v: DVec3) -> f64 {
    libm::sqrt(v.x * v.x + v.y * v.y + v.z * v.z)
}

fn triangle_area_and_signed_volume(a: DVec3, b: DVec3, c: DVec3) -> (f64, f64) {
    let area = 0.5 * vec3_length((b - a).cross(c - a));
    let signed_vol = a.dot(b.cross(c)) / 6.0;
    (area, signed_vol)
}

// ---- measure.bounds ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeasureBounds {
    /// Entity or element IDs to include. Omit to measure all visible elements with geometry.
    ids: Option<Vec<String>>,
}

#[derive(Serialize, JsonSchema)]
struct BoundsResult {
    /// Measured element IDs.
    ids: Vec<String>,
    /// Lowest world-space corner in metres, or null if no element has geometry.
    min: Option<[f64; 3]>,
    /// Highest world-space corner in metres, or null if no element has geometry.
    max: Option<[f64; 3]>,
    /// Extent along X, Y, Z in metres, or null if no element has geometry.
    size: Option<[f64; 3]>,
    /// Center point in metres, or null if no element has geometry.
    center: Option<[f64; 3]>,
}

fn measure_bounds(cx: &mut QueryContext, input: MeasureBounds) -> Result<BoundsResult> {
    let evaluated = cx.registry().evaluate(cx.scene()?)?;
    let target_ids: Vec<String> = match input.ids {
        Some(ids) => {
            if ids.is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/ids",
                    "ids must not be empty",
                ));
            }
            for (i, id) in ids.iter().enumerate() {
                if !evaluated.elements.contains_key(id) {
                    return Err(unknown_element(&evaluated, &format!("/ids/{i}"), id));
                }
            }
            ids
        }
        None => evaluated
            .elements
            .iter()
            .filter(|(id, elem)| elem.visible && !id.contains('/'))
            .map(|(id, _)| id.clone())
            .collect(),
    };

    let mut combined: Option<(DVec3, DVec3)> = None;
    for id in &target_ids {
        if let Some([low, high]) = evaluated.world_bounds(id)? {
            let low = DVec3::from_array(low);
            let high = DVec3::from_array(high);
            combined = Some(match combined {
                Some((c_low, c_high)) => (c_low.min(low), c_high.max(high)),
                None => (low, high),
            });
        }
    }

    let (min, max, size, center) = match combined {
        Some((low, high)) => (
            Some(low.to_array()),
            Some(high.to_array()),
            Some((high - low).to_array()),
            Some(((low + high) * 0.5).to_array()),
        ),
        None => (None, None, None, None),
    };

    Ok(BoundsResult {
        ids: target_ids,
        min,
        max,
        size,
        center,
    })
}

// ---- measure.distance ----

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DistanceMode {
    /// Distance between world-space origins.
    #[default]
    Origin,
    /// Minimum distance between world-space bounding boxes (0 when touching or overlapping).
    Bounds,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeasureDistance {
    /// Start entity or element ID. Use together with `to`.
    from: Option<String>,
    /// End entity or element ID. Use together with `from`.
    to: Option<String>,
    /// Two 3D points `[a, b]` in metres. Do not combine with `from`/`to`.
    points: Option<[[f64; 3]; 2]>,
    /// Whether to measure between entity origins (`origin`) or world bounding boxes (`bounds`).
    #[serde(default)]
    mode: DistanceMode,
}

#[derive(Serialize, JsonSchema)]
struct DistanceResult {
    /// Exact f64 Euclidean distance in metres.
    distance: f64,
    /// Vector from `from` to `to` in metres.
    delta: [f64; 3],
    /// Closest or origin point on `from` in metres.
    from: [f64; 3],
    /// Closest or origin point on `to` in metres.
    to: [f64; 3],
}

fn resolve_origin(evaluated: &EvaluatedScene, id: &str, path: &str) -> Result<DVec3> {
    let elem = evaluated
        .elements
        .get(id)
        .ok_or_else(|| unknown_element(evaluated, path, id))?;
    Ok(elem.world_matrix().transform_point3(DVec3::ZERO))
}

fn resolve_aabb(evaluated: &EvaluatedScene, id: &str, path: &str) -> Result<(DVec3, DVec3)> {
    if !evaluated.elements.contains_key(id) {
        return Err(unknown_element(evaluated, path, id));
    }
    let Some([low, high]) = evaluated.world_bounds(id)? else {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("entity {} has no geometry for bounds distance", quoted(id)),
        ));
    };
    Ok((DVec3::from_array(low), DVec3::from_array(high)))
}

fn measure_distance(cx: &mut QueryContext, input: MeasureDistance) -> Result<DistanceResult> {
    let has_endpoints = input.from.is_some() || input.to.is_some();
    if input.points.is_some() && has_endpoints {
        return Err(Error::new(
            Code::InputInvalid,
            "/points",
            "give either points or from/to, not both",
        ));
    }
    let (p_from, p_to) = if let Some([a, b]) = input.points {
        (DVec3::from_array(a), DVec3::from_array(b))
    } else {
        let from = input.from.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/from",
                "give either points or both from and to",
            )
        })?;
        let to = input.to.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/to",
                "give either points or both from and to",
            )
        })?;
        let evaluated = cx.registry().evaluate(cx.scene()?)?;
        match input.mode {
            DistanceMode::Origin => (
                resolve_origin(&evaluated, &from, "/from")?,
                resolve_origin(&evaluated, &to, "/to")?,
            ),
            DistanceMode::Bounds => {
                let (min_a, max_a) = resolve_aabb(&evaluated, &from, "/from")?;
                let (min_b, max_b) = resolve_aabb(&evaluated, &to, "/to")?;
                let mut pa = [0.0; 3];
                let mut pb = [0.0; 3];
                for i in 0..3 {
                    if max_a[i] < min_b[i] {
                        pa[i] = max_a[i];
                        pb[i] = min_b[i];
                    } else if max_b[i] < min_a[i] {
                        pa[i] = min_a[i];
                        pb[i] = max_b[i];
                    } else {
                        let mid = 0.5 * (min_a[i].max(min_b[i]) + max_a[i].min(max_b[i]));
                        pa[i] = mid;
                        pb[i] = mid;
                    }
                }
                (DVec3::from_array(pa), DVec3::from_array(pb))
            }
        }
    };
    let delta = p_to - p_from;
    let distance = vec3_length(delta);
    Ok(DistanceResult {
        distance,
        delta: delta.to_array(),
        from: p_from.to_array(),
        to: p_to.to_array(),
    })
}

// ---- measure.angle ----

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Axis {
    /// Local +X axis.
    #[default]
    X,
    /// Local +Y axis.
    Y,
    /// Local +Z axis.
    Z,
}

impl Axis {
    fn unit(self) -> DVec3 {
        match self {
            Self::X => DVec3::X,
            Self::Y => DVec3::Y,
            Self::Z => DVec3::Z,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeasureAngle {
    /// Three 3D points `[a, b, c]` in metres; measures the angle at vertex `b`.
    points: Option<[[f64; 3]; 3]>,
    /// First entity ID for axis-to-axis angle. Use together with `to`.
    from: Option<String>,
    /// Second entity ID for axis-to-axis angle. Use together with `from`.
    to: Option<String>,
    /// Local axis of `from` and `to` to compare in world space.
    #[serde(default)]
    axis: Axis,
}

#[derive(Serialize, JsonSchema)]
struct AngleResult {
    /// Angle in radians (0 to pi), computed deterministically with `libm`.
    radians: f64,
    /// Angle in degrees (0 to 180).
    degrees: f64,
}

fn measure_angle(cx: &mut QueryContext, input: MeasureAngle) -> Result<AngleResult> {
    let has_entities = input.from.is_some() || input.to.is_some();
    if input.points.is_some() && has_entities {
        return Err(Error::new(
            Code::InputInvalid,
            "/points",
            "give either points or from/to, not both",
        ));
    }
    let (v1, v2, p1, p2) = if let Some([a, b, c]) = input.points {
        let a = DVec3::from_array(a);
        let b = DVec3::from_array(b);
        let c = DVec3::from_array(c);
        (a - b, c - b, "/points/0", "/points/2")
    } else {
        let from_id = input.from.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/from",
                "give either points or both from and to",
            )
        })?;
        let to_id = input.to.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/to",
                "give either points or both from and to",
            )
        })?;
        let evaluated = cx.registry().evaluate(cx.scene()?)?;
        let elem_a = evaluated
            .elements
            .get(&from_id)
            .ok_or_else(|| unknown_element(&evaluated, "/from", &from_id))?;
        let elem_b = evaluated
            .elements
            .get(&to_id)
            .ok_or_else(|| unknown_element(&evaluated, "/to", &to_id))?;
        let unit = input.axis.unit();
        (
            elem_a.world_matrix().transform_vector3(unit),
            elem_b.world_matrix().transform_vector3(unit),
            "/from",
            "/to",
        )
    };
    let len1 = vec3_length(v1);
    if len1 <= 1e-15 {
        return Err(Error::new(
            Code::InputInvalid,
            p1,
            "angle vector has zero length",
        ));
    }
    let len2 = vec3_length(v2);
    if len2 <= 1e-15 {
        return Err(Error::new(
            Code::InputInvalid,
            p2,
            "angle vector has zero length",
        ));
    }
    let u = v1 / len1;
    let w = v2 / len2;
    let cross_len = vec3_length(u.cross(w));
    let dot = u.dot(w);
    let radians = libm::atan2(cross_len, dot);
    let degrees = radians * (180.0 / std::f64::consts::PI);
    Ok(AngleResult { radians, degrees })
}

// ---- measure.mesh ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeasureMesh {
    /// Entity or element IDs to measure. Omit to measure all visible mesh elements.
    ids: Option<Vec<String>>,
}

#[derive(Serialize, JsonSchema)]
struct MeshMeasurement {
    /// Measured element IDs.
    ids: Vec<String>,
    /// Total world-space surface area in square metres.
    area: f64,
    /// Total world-space volume in cubic metres (sum of closed meshes), or null if any mesh is not closed.
    volume: Option<f64>,
    /// True when at least one mesh was measured and every measured mesh is closed.
    closed: bool,
    /// Total vertex count.
    vertices: usize,
    /// Total unique edge count.
    edges: usize,
    /// Total face count (polygons + triangles).
    faces: usize,
    /// Total triangle count after polygon triangulation.
    triangles: usize,
    /// Euler characteristic (V - E + F).
    euler_characteristic: i64,
}

struct SingleMeshStats {
    area: f64,
    signed_volume: f64,
    closed: bool,
    vertices: usize,
    edges: usize,
    faces: usize,
    triangles: usize,
}

fn record_face_edges(asset: &MeshAsset) -> BTreeMap<(&str, &str), (usize, usize)> {
    let mut face_edges: BTreeMap<(&str, &str), (usize, usize)> = BTreeMap::new();
    for tri in asset.triangles.values() {
        for (u, v) in [
            (tri.vertices[0].as_str(), tri.vertices[1].as_str()),
            (tri.vertices[1].as_str(), tri.vertices[2].as_str()),
            (tri.vertices[2].as_str(), tri.vertices[0].as_str()),
        ] {
            let (a, b, fwd) = canonical_edge(u, v);
            let entry = face_edges.entry((a, b)).or_insert((0, 0));
            if fwd {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
    }
    for poly in asset.polygons.values() {
        let n = poly.vertices.len();
        for i in 0..n {
            let (a, b, fwd) = canonical_edge(&poly.vertices[i], &poly.vertices[(i + 1) % n]);
            let entry = face_edges.entry((a, b)).or_insert((0, 0));
            if fwd {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
    }
    face_edges
}

fn measure_asset(asset: &MeshAsset, world: DMat4) -> SingleMeshStats {
    let vertices = asset.vertices.len();
    let faces = asset.triangles.len() + asset.polygons.len();
    let face_edges = record_face_edges(asset);
    let closed = faces > 0
        && !face_edges.is_empty()
        && face_edges.values().all(|&(fwd, bwd)| fwd == 1 && bwd == 1);

    let mut all_edges: BTreeSet<(&str, &str)> = face_edges.keys().copied().collect();
    for edge in asset.edges.values() {
        let (a, b, _) = canonical_edge(&edge[0], &edge[1]);
        all_edges.insert((a, b));
    }

    let mut area = 0.0;
    let mut signed_volume = 0.0;
    let mut tri_count = 0_usize;
    let point = |id: &str| world.transform_point3(DVec3::from_array(asset.vertices[id]));

    for tri in asset.triangles.values() {
        let [a, b, c] = tri.vertices.each_ref().map(|v| point(v));
        let (ta, tv) = triangle_area_and_signed_volume(a, b, c);
        area += ta;
        signed_volume += tv;
        tri_count += 1;
    }
    let tess = tessellate_valid(asset);
    for PolygonTriangle { polygon, corners } in &tess.triangles {
        let poly = &asset.polygons[polygon];
        let [a, b, c] = corners.map(|c| point(&poly.vertices[c]));
        let (ta, tv) = triangle_area_and_signed_volume(a, b, c);
        area += ta;
        signed_volume += tv;
        tri_count += 1;
    }

    SingleMeshStats {
        area,
        signed_volume,
        closed,
        vertices,
        edges: all_edges.len(),
        faces,
        triangles: tri_count,
    }
}

fn measure_element_geometry(
    evaluated: &EvaluatedScene,
    element: &Element,
) -> Result<Option<SingleMeshStats>> {
    let EntityKind::Mesh { geometry, .. } = &element.content else {
        return Ok(None);
    };
    let world = element.world_matrix();
    match geometry {
        Geometry::Cube { size } => {
            let mut area = 0.0;
            let mut signed_volume = 0.0;
            for quad in cube_quads(*size) {
                let q = quad.map(|p| world.transform_point3(p));
                for [i, j, k] in [[0, 1, 2], [0, 2, 3]] {
                    let (ta, tv) = triangle_area_and_signed_volume(q[i], q[j], q[k]);
                    area += ta;
                    signed_volume += tv;
                }
            }
            Ok(Some(SingleMeshStats {
                area,
                signed_volume,
                closed: true,
                vertices: 8,
                edges: 12,
                faces: 6,
                triangles: 12,
            }))
        }
        Geometry::Plane { size } => {
            let q = plane_quad(*size).map(|p| world.transform_point3(p));
            let mut area = 0.0;
            for [i, j, k] in [[0, 1, 2], [0, 2, 3]] {
                let (ta, _) = triangle_area_and_signed_volume(q[i], q[j], q[k]);
                area += ta;
            }
            Ok(Some(SingleMeshStats {
                area,
                signed_volume: 0.0,
                closed: false,
                vertices: 4,
                edges: 4,
                faces: 1,
                triangles: 2,
            }))
        }
        Geometry::Asset { id } => {
            let asset = evaluated.meshes[id].mesh.get()?;
            Ok(Some(measure_asset(asset, world)))
        }
    }
}

fn measure_mesh(cx: &mut QueryContext, input: MeasureMesh) -> Result<MeshMeasurement> {
    let evaluated = cx.registry().evaluate(cx.scene()?)?;
    let mut items: Vec<(String, &Element)> = Vec::new();
    match input.ids {
        Some(ids) => {
            if ids.is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/ids",
                    "ids must not be empty",
                ));
            }
            for (i, id) in ids.iter().enumerate() {
                let elem = evaluated
                    .elements
                    .get(id)
                    .ok_or_else(|| unknown_element(&evaluated, &format!("/ids/{i}"), id))?;
                if matches!(elem.content, EntityKind::Instance { .. }) {
                    let copies = evaluated.elements.range(format!("{id}/")..format!("{id}0"));
                    for (copy_id, copy) in copies {
                        if matches!(copy.content, EntityKind::Mesh { .. }) {
                            items.push((copy_id.clone(), copy));
                        }
                    }
                } else {
                    items.push((id.clone(), elem));
                }
            }
        }
        None => {
            for (id, elem) in &evaluated.elements {
                if elem.visible && matches!(elem.content, EntityKind::Mesh { .. }) {
                    items.push((id.clone(), elem));
                }
            }
        }
    }

    let mut measured_ids = Vec::new();
    let mut total_area = 0.0;
    let mut total_volume = 0.0;
    let mut any_mesh = false;
    let mut all_closed = true;
    let mut vertices = 0_usize;
    let mut edges = 0_usize;
    let mut faces = 0_usize;
    let mut triangles = 0_usize;

    for (id, elem) in items {
        let Some(stats) = measure_element_geometry(&evaluated, elem)? else {
            continue;
        };
        measured_ids.push(id.clone());
        any_mesh = true;
        total_area += stats.area;
        vertices += stats.vertices;
        edges += stats.edges;
        faces += stats.faces;
        triangles += stats.triangles;
        if stats.closed {
            total_volume += stats.signed_volume.abs();
        } else {
            all_closed = false;
            cx.warn(Warning {
                code: Code::MeshNotClosed,
                path: pointer("/entities", &elem.entity),
                message: format!(
                    "mesh of entity {} is not closed, so volume is null",
                    quoted(&id)
                ),
            });
        }
    }

    let closed = any_mesh && all_closed;
    let volume = closed.then_some(total_volume);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    Ok(MeshMeasurement {
        ids: measured_ids,
        area: total_area,
        volume,
        closed,
        vertices,
        edges,
        faces,
        triangles,
        euler_characteristic,
    })
}

// ---- validate.run ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidateRun {
    /// Maximum allowed total visible triangles across the evaluated scene.
    max_triangles: Option<usize>,
    /// Maximum allowed total visible vertices across the evaluated scene.
    max_vertices: Option<usize>,
    /// Maximum allowed total authored entities in the scene.
    max_entities: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    BrokenReference,
    NonManifoldEdge,
    InconsistentWinding,
    InvertedNormals,
    DegenerateTriangle,
    UvOverlap,
    BudgetExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Problem {
    /// Machine-readable problem code.
    pub code: ProblemCode,
    /// Entity or element ID where the problem occurred, or null for scene-level problems.
    pub entity: Option<String>,
    /// Specific element, edge, face, reference or budget that failed.
    pub element: String,
    /// Problem severity.
    pub severity: Severity,
}

#[derive(Serialize, JsonSchema)]
struct ValidationResult {
    /// True when zero problems were found.
    passed: bool,
    /// Total number of problems found (may exceed `problems.len()` when `truncated` is true).
    total: usize,
    /// True when more than 1000 problems were found and the list was capped.
    truncated: bool,
    /// Up to 1000 validation problems in deterministic order.
    problems: Vec<Problem>,
}

struct ProblemCollector {
    problems: Vec<Problem>,
    total: usize,
}

impl ProblemCollector {
    fn new() -> Self {
        Self {
            problems: Vec::new(),
            total: 0,
        }
    }

    fn push(
        &mut self,
        code: ProblemCode,
        entity: Option<String>,
        element: String,
        severity: Severity,
    ) {
        self.total += 1;
        if self.problems.len() < MAX_PROBLEMS {
            self.problems.push(Problem {
                code,
                entity,
                element,
                severity,
            });
        }
    }

    fn is_truncated(&self) -> bool {
        self.total > MAX_PROBLEMS
    }
}

fn check_broken_references(scene: &Scene, out: &mut ProblemCollector) {
    if let Some(cam) = &scene.active_camera {
        if !scene.entities.contains_key(cam) {
            out.push(
                ProblemCode::BrokenReference,
                None,
                format!("active_camera:{cam}"),
                Severity::Error,
            );
        }
    }
    for (id, entity) in &scene.entities {
        if let Some(parent) = &entity.parent {
            if !scene.entities.contains_key(parent) {
                out.push(
                    ProblemCode::BrokenReference,
                    Some(id.clone()),
                    format!("parent:{parent}"),
                    Severity::Error,
                );
            }
        }
        match &entity.content {
            EntityKind::Mesh { geometry, material } => {
                if let Geometry::Asset { id: mesh_id } = geometry {
                    if !scene.mesh_assets.contains_key(mesh_id) {
                        out.push(
                            ProblemCode::BrokenReference,
                            Some(id.clone()),
                            format!("mesh:{mesh_id}"),
                            Severity::Error,
                        );
                    }
                }
                if let Some(mat) = material {
                    if !scene.materials.contains_key(mat) {
                        out.push(
                            ProblemCode::BrokenReference,
                            Some(id.clone()),
                            format!("material:{mat}"),
                            Severity::Error,
                        );
                    }
                }
            }
            EntityKind::Instance { collection } => {
                if !scene.collections.contains_key(collection) {
                    out.push(
                        ProblemCode::BrokenReference,
                        Some(id.clone()),
                        format!("collection:{collection}"),
                        Severity::Error,
                    );
                }
            }
            EntityKind::Empty | EntityKind::Camera { .. } | EntityKind::Light { .. } => {}
        }
    }
    for (col_id, col) in &scene.collections {
        for member in &col.entities {
            if !scene.entities.contains_key(member) {
                out.push(
                    ProblemCode::BrokenReference,
                    None,
                    format!("collection:{col_id}/entity:{member}"),
                    Severity::Error,
                );
            }
        }
    }
    for (door_id, door) in &scene.doors {
        if !scene.entities.contains_key(&door.entity) {
            out.push(
                ProblemCode::BrokenReference,
                None,
                format!("door:{door_id}/entity:{}", door.entity),
                Severity::Error,
            );
        }
    }
    for (idx, ann) in scene.annotations.iter().enumerate() {
        if let Some(ent) = &ann.entity {
            if !scene.entities.contains_key(ent) {
                out.push(
                    ProblemCode::BrokenReference,
                    None,
                    format!("annotation:{idx}/entity:{ent}"),
                    Severity::Error,
                );
            }
        }
    }
    for (mesh_id, handle) in &scene.mesh_assets {
        let Ok(asset) = handle.get() else {
            continue;
        };
        for (slot_idx, slot) in asset.material_slots.iter().enumerate() {
            if let Some(mat) = slot {
                if !scene.materials.contains_key(mat) {
                    out.push(
                        ProblemCode::BrokenReference,
                        None,
                        format!("mesh:{mesh_id}/material_slot:{slot_idx}:{mat}"),
                        Severity::Error,
                    );
                }
            }
        }
    }
}

fn uv_tri_bounds(tri: [[f64; 2]; 3]) -> ([f64; 2], [f64; 2]) {
    let min_u = tri[0][0].min(tri[1][0]).min(tri[2][0]);
    let max_u = tri[0][0].max(tri[1][0]).max(tri[2][0]);
    let min_v = tri[0][1].min(tri[1][1]).min(tri[2][1]);
    let max_v = tri[0][1].max(tri[1][1]).max(tri[2][1]);
    ([min_u, min_v], [max_u, max_v])
}

fn uv_tri_area2(tri: [[f64; 2]; 3]) -> f64 {
    let ab = [tri[1][0] - tri[0][0], tri[1][1] - tri[0][1]];
    let ac = [tri[2][0] - tri[0][0], tri[2][1] - tri[0][1]];
    (ab[0] * ac[1] - ab[1] * ac[0]).abs()
}

/// Returns true iff two 2D triangles have strictly overlapping interiors (SAT in 2D).
fn uv_triangles_overlap(a: [[f64; 2]; 3], b: [[f64; 2]; 3]) -> bool {
    let separated_by_edges = |poly: &[[f64; 2]; 3], other: &[[f64; 2]; 3]| -> bool {
        for i in 0..3 {
            let p0 = poly[i];
            let p1 = poly[(i + 1) % 3];
            let normal = [-(p1[1] - p0[1]), p1[0] - p0[0]];
            let n_len = libm::sqrt(normal[0] * normal[0] + normal[1] * normal[1]);
            if n_len <= UV_OVERLAP_EPS {
                continue;
            }
            let nx = normal[0] / n_len;
            let ny = normal[1] / n_len;
            let proj = |p: [f64; 2]| p[0] * nx + p[1] * ny;
            let (mut min_a, mut max_a) = (f64::INFINITY, f64::NEG_INFINITY);
            for &p in poly {
                let v = proj(p);
                min_a = min_a.min(v);
                max_a = max_a.max(v);
            }
            let (mut min_b, mut max_b) = (f64::INFINITY, f64::NEG_INFINITY);
            for &p in other {
                let v = proj(p);
                min_b = min_b.min(v);
                max_b = max_b.max(v);
            }
            if max_a <= min_b + UV_OVERLAP_EPS || max_b <= min_a + UV_OVERLAP_EPS {
                return true;
            }
        }
        false
    };
    !separated_by_edges(&a, &b) && !separated_by_edges(&b, &a)
}

fn validate_mesh_asset(
    entity_id: &str,
    mesh_id: &str,
    asset: &MeshAsset,
    world: DMat4,
    out: &mut ProblemCollector,
) -> (usize, usize) {
    // 1. Edge incidence for non_manifold_edge & inconsistent_winding
    let face_edges = record_face_edges(asset);

    let mut is_closed_orientable = !face_edges.is_empty();
    for (&(u, v), &(fwd, bwd)) in &face_edges {
        let total = fwd + bwd;
        if total > 2 {
            is_closed_orientable = false;
            out.push(
                ProblemCode::NonManifoldEdge,
                Some(entity_id.to_owned()),
                format!("edge:{u}-{v}"),
                Severity::Error,
            );
        } else if total == 2 && (fwd != 1 || bwd != 1) {
            is_closed_orientable = false;
            out.push(
                ProblemCode::InconsistentWinding,
                Some(entity_id.to_owned()),
                format!("edge:{u}-{v}"),
                Severity::Error,
            );
        } else if total < 2 {
            is_closed_orientable = false;
        }
    }

    // 2. Triangles: degenerate_triangle, signed volume, and UV collection
    type UvTriangle = (String, [[f64; 2]; 3]);
    let point = |id: &str| world.transform_point3(DVec3::from_array(asset.vertices[id]));
    let mut signed_volume = 0.0;
    let mut tri_count = 0_usize;
    let mut uv_layers: BTreeMap<String, Vec<UvTriangle>> = BTreeMap::new();

    for (tri_id, tri) in &asset.triangles {
        let [a, b, c] = tri.vertices.each_ref().map(|v| point(v));
        let (area, vol) = triangle_area_and_signed_volume(a, b, c);
        signed_volume += vol;
        tri_count += 1;
        if area <= DEGENERATE_AREA_EPS {
            out.push(
                ProblemCode::DegenerateTriangle,
                Some(entity_id.to_owned()),
                format!("triangle:{tri_id}"),
                Severity::Error,
            );
        }
        for (layer, uvs) in &tri.uv_layers {
            if uv_tri_area2(*uvs) > DEGENERATE_AREA_EPS {
                uv_layers
                    .entry(layer.clone())
                    .or_default()
                    .push((format!("triangle:{tri_id}"), *uvs));
            }
        }
    }

    let tess = tessellate_valid(asset);
    for diag in &tess.diagnostics {
        if matches!(
            diag.code,
            DiagnosticCode::DegeneratePolygon | DiagnosticCode::SelfIntersectingPolygon
        ) {
            out.push(
                ProblemCode::DegenerateTriangle,
                Some(entity_id.to_owned()),
                format!("polygon:{}", diag.polygon),
                Severity::Error,
            );
        }
    }
    for PolygonTriangle { polygon, corners } in &tess.triangles {
        let poly = &asset.polygons[polygon];
        let [a, b, c] = corners.map(|c| point(&poly.vertices[c]));
        let (area, vol) = triangle_area_and_signed_volume(a, b, c);
        signed_volume += vol;
        tri_count += 1;
        if area <= DEGENERATE_AREA_EPS {
            out.push(
                ProblemCode::DegenerateTriangle,
                Some(entity_id.to_owned()),
                format!("polygon:{polygon}"),
                Severity::Error,
            );
        }
        for (layer, uvs) in &poly.uv_layers {
            let tri_uv = corners.map(|c| uvs[c]);
            if uv_tri_area2(tri_uv) > DEGENERATE_AREA_EPS {
                uv_layers
                    .entry(layer.clone())
                    .or_default()
                    .push((format!("polygon:{polygon}"), tri_uv));
            }
        }
    }

    // 3. Inverted normals: closed orientable mesh with negative signed volume
    if is_closed_orientable && tri_count > 0 && signed_volume < -INVERTED_VOLUME_EPS {
        out.push(
            ProblemCode::InvertedNormals,
            Some(entity_id.to_owned()),
            format!("mesh:{mesh_id}"),
            Severity::Error,
        );
    }

    // 4. UV overlaps per UV layer
    for (layer, tris) in uv_layers {
        let bounds: Vec<_> = tris.iter().map(|(_, t)| uv_tri_bounds(*t)).collect();
        for i in 0..tris.len() {
            if out.is_truncated() {
                break;
            }
            for j in (i + 1)..tris.len() {
                let (min_a, max_a) = bounds[i];
                let (min_b, max_b) = bounds[j];
                if max_a[0] <= min_b[0] + UV_OVERLAP_EPS
                    || max_b[0] <= min_a[0] + UV_OVERLAP_EPS
                    || max_a[1] <= min_b[1] + UV_OVERLAP_EPS
                    || max_b[1] <= min_a[1] + UV_OVERLAP_EPS
                {
                    continue;
                }
                if uv_triangles_overlap(tris[i].1, tris[j].1) {
                    out.push(
                        ProblemCode::UvOverlap,
                        Some(entity_id.to_owned()),
                        format!("uv:{layer}:{}+{}", tris[i].0, tris[j].0),
                        Severity::Warning,
                    );
                    if out.is_truncated() {
                        break;
                    }
                }
            }
        }
    }

    (tri_count, asset.vertices.len())
}

fn validate_run(cx: &mut QueryContext, input: ValidateRun) -> Result<ValidationResult> {
    let scene = cx.scene()?;
    scene.read_meshes()?;
    let mut out = ProblemCollector::new();

    // Always check broken references on the authored scene first.
    check_broken_references(scene, &mut out);

    let mut total_triangles = 0_usize;
    let mut total_vertices = 0_usize;
    let mut budget_metrics: Option<formora_core::budget::SceneMetrics> = None;

    if let Ok(evaluated) = cx.registry().evaluate(scene) {
        let metrics = formora_core::budget::compute_scene_metrics(scene, &evaluated, None);
        total_triangles = usize::try_from(metrics.stats.triangles).unwrap_or(usize::MAX);
        total_vertices = usize::try_from(metrics.stats.vertices).unwrap_or(usize::MAX);
        budget_metrics = Some(metrics);
        for (elem_id, elem) in &evaluated.elements {
            let EntityKind::Mesh {
                geometry: Geometry::Asset { id: mesh_id },
                ..
            } = &elem.content
            else {
                continue;
            };
            let asset = evaluated.meshes[mesh_id].mesh.get()?;
            let _ = validate_mesh_asset(elem_id, mesh_id, asset, elem.world_matrix(), &mut out);
        }
    } else {
        // Scene failed validation (e.g. a broken_reference); still validate reachable authored
        // meshes and count visible triangles/vertices so budgets are not skipped.
        let hidden: BTreeSet<&str> = scene
            .collections
            .values()
            .filter(|col| !col.visible)
            .flat_map(|col| col.entities.iter().map(String::as_str))
            .collect();
        let worlds = formora_core::transforms::world_matrices_validated(scene).ok();
        for (ent_id, entity) in &scene.entities {
            let EntityKind::Mesh { geometry, .. } = &entity.content else {
                continue;
            };
            let visible = !hidden.contains(ent_id.as_str());
            match geometry {
                Geometry::Cube { .. } => {
                    if visible {
                        total_triangles += 12;
                        total_vertices += 8;
                    }
                }
                Geometry::Plane { .. } => {
                    if visible {
                        total_triangles += 2;
                        total_vertices += 4;
                    }
                }
                Geometry::Asset { id: mesh_id } => {
                    let Some(handle) = scene.mesh_assets.get(mesh_id) else {
                        continue;
                    };
                    let Ok(asset) = handle.get() else {
                        continue;
                    };
                    if asset.validate().is_err() {
                        out.push(
                            ProblemCode::BrokenReference,
                            Some(ent_id.clone()),
                            format!("mesh:{mesh_id}"),
                            Severity::Error,
                        );
                        continue;
                    }
                    let world = worlds
                        .as_ref()
                        .and_then(|map| map.get(ent_id).copied())
                        .unwrap_or(DMat4::IDENTITY);
                    let (tris, verts) =
                        validate_mesh_asset(ent_id, mesh_id, asset, world, &mut out);
                    if visible {
                        total_triangles += tris;
                        total_vertices += verts;
                    }
                }
            }
        }
    }

    if let Some(limit) = input.max_triangles {
        if total_triangles > limit {
            out.push(
                ProblemCode::BudgetExceeded,
                None,
                format!("triangles:{total_triangles}/{limit}"),
                Severity::Error,
            );
        }
    }
    if let Some(limit) = input.max_vertices {
        if total_vertices > limit {
            out.push(
                ProblemCode::BudgetExceeded,
                None,
                format!("vertices:{total_vertices}/{limit}"),
                Severity::Error,
            );
        }
    }
    if let Some(limit) = input.max_entities {
        let count = scene.entities.len();
        if count > limit {
            out.push(
                ProblemCode::BudgetExceeded,
                None,
                format!("entities:{count}/{limit}"),
                Severity::Error,
            );
        }
    }
    if let Some(metrics) = &budget_metrics {
        for violation in formora_core::budget::check_scene_budgets(scene, metrics) {
            let actual = match violation.actual {
                formora_core::budget::MetricValue::Count(n) => n.to_string(),
                formora_core::budget::MetricValue::Ms(ms) => ms.to_string(),
            };
            let limit = match violation.limit {
                formora_core::budget::MetricValue::Count(n) => n.to_string(),
                formora_core::budget::MetricValue::Ms(ms) => ms.to_string(),
            };
            out.push(
                ProblemCode::BudgetExceeded,
                None,
                format!(
                    "budget:{}:{}:{actual}/{limit}",
                    violation.budget, violation.metric
                ),
                Severity::Error,
            );
        }
    }

    let truncated = out.total > MAX_PROBLEMS;
    Ok(ValidationResult {
        passed: out.total == 0,
        total: out.total,
        truncated,
        problems: out.problems,
    })
}
