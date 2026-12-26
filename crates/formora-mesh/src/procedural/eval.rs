//! Deterministic evaluator for validated procedural node graphs.
use super::fields::{ElementCtx, FieldExpr, FieldValue};
use super::nodes::{ValidatedGraph, validate_graph};
use super::noise;
use crate::boolean::{self, Mode as BoolMode};
use crate::triangulate;
use crate::uv::math::{add3, cross3, face_normal_unit, norm3, normalize3, sub3};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{
    AttributeType, Domain, MAX_FACES as MESH_MAX_FACES, MAX_VERTICES, Mesh, Value as Attr,
};
use formora_core::operation::Result;
use formora_core::procedural::{
    MAX_FACES, MAX_INSTANCES, MAX_REPEAT_ITERATIONS, NodeDef, ProceduralGraph, SocketType,
    sha256_hex,
};
use glam::{DMat4, DQuat, DVec3, EulerRot};
use serde_json::Value;
use std::collections::BTreeMap;

/// A single point in a point cloud domain.
#[derive(Debug, Clone)]
pub struct PointData {
    pub position: [f64; 3],
    pub normal: [f64; 3],
    pub attrs: BTreeMap<String, FieldValue>,
}

/// A single instanced prototype placement.
#[derive(Debug, Clone)]
pub struct InstanceData {
    pub prototype: usize,
    pub transform: DMat4,
    pub attrs: BTreeMap<String, FieldValue>,
}

/// Full geometry payload flowing through `Geometry` sockets.
#[derive(Debug, Clone, Default)]
pub struct GeometryData {
    pub mesh: Option<Mesh>,
    pub points: Vec<PointData>,
    pub prototypes: Vec<Mesh>,
    pub instances: Vec<InstanceData>,
}

impl GeometryData {
    pub fn from_mesh(mesh: Mesh) -> Self {
        Self {
            mesh: Some(mesh),
            ..Self::default()
        }
    }

    pub fn from_points(points: Vec<PointData>) -> Self {
        Self {
            points,
            ..Self::default()
        }
    }

    /// Computes axis-aligned world bounds `[min, max]` across mesh, points, and instances.
    pub fn bounds(&self) -> Option<[[f64; 3]; 2]> {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut any = false;
        let mut include = |p: [f64; 3]| {
            if p.iter().all(|v| v.is_finite()) {
                any = true;
                for k in 0..3 {
                    if p[k] < lo[k] {
                        lo[k] = p[k];
                    }
                    if p[k] > hi[k] {
                        hi[k] = p[k];
                    }
                }
            }
        };
        if let Some(mesh) = &self.mesh {
            for v in mesh.vertices() {
                include(mesh.position(v));
            }
        }
        for pt in &self.points {
            include(pt.position);
        }
        for inst in &self.instances {
            if let Some(proto) = self.prototypes.get(inst.prototype) {
                for v in proto.vertices() {
                    let p = inst
                        .transform
                        .transform_point3(DVec3::from_array(proto.position(v)));
                    include(p.to_array());
                }
            }
        }
        any.then_some([lo, hi])
    }

    /// Total face count including instanced prototypes (saturating to avoid overflow).
    pub fn total_faces(&self) -> u64 {
        let base = self
            .mesh
            .as_ref()
            .map_or(0_u64, |m| m.count(Domain::Face) as u64);
        let inst_faces = self.instances.iter().fold(0_u64, |acc, inst| {
            let f = self
                .prototypes
                .get(inst.prototype)
                .map_or(0_u64, |m| m.count(Domain::Face) as u64);
            acc.saturating_add(f)
        });
        base.saturating_add(inst_faces)
    }

    /// Deterministic SHA-256 hex digest of mesh, points, prototypes, and instance transforms.
    pub fn content_sha256(&self) -> String {
        let mut buf: Vec<u8> = Vec::with_capacity(256);
        buf.extend_from_slice(b"FORMPROC1\0");
        match &self.mesh {
            Some(mesh) => {
                buf.push(1);
                buf.extend_from_slice(&mesh.encode());
            }
            None => buf.push(0),
        }
        buf.extend_from_slice(&(self.points.len() as u64).to_le_bytes());
        for pt in &self.points {
            for c in pt.position {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            for c in pt.normal {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            hash_attrs(&mut buf, &pt.attrs);
        }
        buf.extend_from_slice(&(self.prototypes.len() as u64).to_le_bytes());
        for proto in &self.prototypes {
            let encoded = proto.encode();
            buf.extend_from_slice(&(encoded.len() as u64).to_le_bytes());
            buf.extend_from_slice(&encoded);
        }
        buf.extend_from_slice(&(self.instances.len() as u64).to_le_bytes());
        for inst in &self.instances {
            buf.extend_from_slice(&(inst.prototype as u64).to_le_bytes());
            for c in inst.transform.to_cols_array() {
                buf.extend_from_slice(&c.to_le_bytes());
            }
            hash_attrs(&mut buf, &inst.attrs);
        }
        sha256_hex(&buf)
    }
}

fn hash_attrs(buf: &mut Vec<u8>, attrs: &BTreeMap<String, FieldValue>) {
    buf.extend_from_slice(&(attrs.len() as u64).to_le_bytes());
    for (k, v) in attrs {
        buf.extend_from_slice(&(k.len() as u64).to_le_bytes());
        buf.extend_from_slice(k.as_bytes());
        match v {
            FieldValue::Float(f) => {
                buf.push(0);
                buf.extend_from_slice(&f.to_le_bytes());
            }
            FieldValue::Int(i) => {
                buf.push(1);
                buf.extend_from_slice(&i.to_le_bytes());
            }
            FieldValue::Bool(b) => {
                buf.push(2);
                buf.push(u8::from(*b));
            }
            FieldValue::Vec3(vec) => {
                buf.push(3);
                for c in vec {
                    buf.extend_from_slice(&c.to_le_bytes());
                }
            }
            FieldValue::String(s) => {
                buf.push(4);
                buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
                buf.extend_from_slice(s.as_bytes());
            }
        }
    }
}

enum RuntimeValue {
    Geometry(GeometryData),
    Field(FieldExpr),
}

impl RuntimeValue {
    fn as_geometry(&self) -> Result<&GeometryData> {
        match self {
            Self::Geometry(g) => Ok(g),
            Self::Field(_) => Err(Error::new(
                Code::ProceduralTypeMismatch,
                "",
                "expected geometry socket value",
            )),
        }
    }

    fn as_field(&self) -> Result<&FieldExpr> {
        match self {
            Self::Field(f) => Ok(f),
            Self::Geometry(_) => Err(Error::new(
                Code::ProceduralTypeMismatch,
                "",
                "expected field socket value",
            )),
        }
    }
}

/// Evaluates a procedural graph with parameter overrides merged over `inputs.<name>.default`.
pub fn evaluate_graph(
    graph: &ProceduralGraph,
    params: &BTreeMap<String, Value>,
) -> Result<GeometryData> {
    let vg = validate_graph(graph)?;
    let resolved_params = resolve_params(graph, params)?;
    let mut outputs: BTreeMap<(usize, String), RuntimeValue> = BTreeMap::new();
    let mut last_geometry: Option<GeometryData> = None;
    let mut explicit_output: Option<GeometryData> = None;

    for &idx in &vg.order {
        let node = &graph.nodes[idx];
        match node.node_type.as_str() {
            "graph_input" => {
                let name = node
                    .inputs
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (ty, val) = resolved_params.get(name).ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/name", node.id),
                        format!("missing graph input parameter {}", quoted(name)),
                    )
                })?;
                let rv = if *ty == SocketType::Geometry {
                    RuntimeValue::Geometry(GeometryData::default())
                } else {
                    RuntimeValue::Field(FieldExpr::Const(json_to_field_value(val, *ty)?))
                };
                outputs.insert((idx, "value".into()), rv);
            }
            "group_output" => {
                let geom = input_geometry(&vg, &outputs, idx, "geometry")?;
                explicit_output = Some(geom.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(geom));
            }
            "cube" => {
                let size = input_vec3(&vg, &outputs, idx, "size", [2.0, 2.0, 2.0])?;
                let g = GeometryData::from_mesh(build_cube(size)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "grid" => {
                let sx = input_f64(&vg, &outputs, idx, "size_x", 2.0)?;
                let sy = input_f64(&vg, &outputs, idx, "size_y", 2.0)?;
                let vx = input_i64(&vg, &outputs, idx, "vertices_x", 3)?;
                let vy = input_i64(&vg, &outputs, idx, "vertices_y", 3)?;
                let g = GeometryData::from_mesh(build_grid(sx, sy, vx, vy)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "plane" => {
                let sx = input_f64(&vg, &outputs, idx, "size_x", 1.0)?;
                let sy = input_f64(&vg, &outputs, idx, "size_y", 1.0)?;
                let cx = input_i64(&vg, &outputs, idx, "cuts_x", 0)?;
                let cy = input_i64(&vg, &outputs, idx, "cuts_y", 0)?;
                let g = GeometryData::from_mesh(build_plane(sx, sy, cx, cy)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "ico_sphere" => {
                let radius = input_f64(&vg, &outputs, idx, "radius", 1.0)?;
                let level = input_i64(&vg, &outputs, idx, "level", 2)?;
                let g = GeometryData::from_mesh(build_ico_sphere(radius, level)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "uv_sphere" => {
                let radius = input_f64(&vg, &outputs, idx, "radius", 1.0)?;
                let segments = input_i64(&vg, &outputs, idx, "segments", 16)?;
                let rings = input_i64(&vg, &outputs, idx, "rings", 8)?;
                let g = GeometryData::from_mesh(build_uv_sphere(radius, segments, rings)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "cylinder" => {
                let radius = input_f64(&vg, &outputs, idx, "radius", 1.0)?;
                let height = input_f64(&vg, &outputs, idx, "height", 2.0)?;
                let segments = input_i64(&vg, &outputs, idx, "segments", 16)?;
                let g = GeometryData::from_mesh(build_cylinder(radius, height, segments)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "cone" => {
                let radius = input_f64(&vg, &outputs, idx, "radius", 1.0)?;
                let top_radius = input_f64(&vg, &outputs, idx, "top_radius", 0.0)?;
                let height = input_f64(&vg, &outputs, idx, "height", 2.0)?;
                let segments = input_i64(&vg, &outputs, idx, "segments", 16)?;
                let g = GeometryData::from_mesh(build_cone(radius, top_radius, height, segments)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "line" => {
                let count = input_i64(&vg, &outputs, idx, "count", 10)?;
                let start = input_vec3(&vg, &outputs, idx, "start", [0.0, 0.0, 0.0])?;
                let end = input_vec3(&vg, &outputs, idx, "end", [0.0, 0.0, 1.0])?;
                let g = GeometryData::from_mesh(build_line(count, start, end)?);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "transform_geometry" => {
                let mut g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let t = input_vec3(&vg, &outputs, idx, "translation", [0.0, 0.0, 0.0])?;
                let r = input_vec3(&vg, &outputs, idx, "rotation", [0.0, 0.0, 0.0])?;
                let s = input_vec3(&vg, &outputs, idx, "scale", [1.0, 1.0, 1.0])?;
                let mat = compose_trs(t, r, s);
                transform_geometry(&mut g, mat)?;
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "join_geometry" => {
                let geoms = input_geometries_multi(&vg, &outputs, idx, "geometry")?;
                let g = join_geometries(&geoms)?;
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "mesh_boolean" => {
                let target = input_geometry(&vg, &outputs, idx, "target")?;
                let tool = input_geometry(&vg, &outputs, idx, "tool")?;
                let op = input_string(node, "operation", "union");
                let mode = match op.as_str() {
                    "union" => BoolMode::Union,
                    "difference" => BoolMode::Difference,
                    "intersect" => BoolMode::Intersect,
                    other => {
                        return Err(Error::new(
                            Code::ProceduralInvalidGraph,
                            format!("/nodes/{}/inputs/operation", node.id),
                            format!("unknown boolean operation {other:?}"),
                        ));
                    }
                };
                let m_target = target.mesh.as_ref().ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/target", node.id),
                        "mesh_boolean requires a mesh target",
                    )
                })?;
                let m_tool = tool.mesh.as_ref().ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/tool", node.id),
                        "mesh_boolean requires a mesh tool",
                    )
                })?;
                let out = boolean::boolean(m_target, m_tool, mode)?;
                let g = GeometryData::from_mesh(out.mesh);
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "extrude_mesh" => {
                let mut g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let scale = input_f64(&vg, &outputs, idx, "offset_scale", 1.0)?;
                if let Some(mesh) = g.mesh.take() {
                    g.mesh = Some(extrude_all_faces(&mesh, scale)?);
                }
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "subdivide_mesh" => {
                let mut g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let cuts = input_i64(&vg, &outputs, idx, "cuts", 1)?;
                if !(1..=8).contains(&cuts) {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/cuts", node.id),
                        "subdivide_mesh cuts must be between 1 and 8",
                    ));
                }
                if let Some(mesh) = g.mesh.take() {
                    g.mesh = Some(subdivide_all_faces(&mesh, cuts as usize)?);
                }
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "set_position" => {
                let mut g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let sel =
                    input_field_or_const(&vg, &outputs, idx, "selection", FieldValue::Bool(true))?;
                let pos_override = input_field_opt(&vg, &outputs, idx, "position")?;
                let offset = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "offset",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                apply_set_position(&mut g, &sel, pos_override.as_ref(), &offset)?;
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "realize_instances" => {
                let g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let (mesh, _) = realize_to_mesh(&g)?;
                let out = GeometryData::from_mesh(mesh);
                last_geometry = Some(out.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(out));
            }
            "distribute_points_on_faces" => {
                let g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let count = input_i64(&vg, &outputs, idx, "count", 100)?;
                let seed = input_i64(&vg, &outputs, idx, "seed", 0)?;
                if count < 0 {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/count", node.id),
                        "distribute_points_on_faces count must be non-negative",
                    ));
                }
                if count as u64 > MAX_INSTANCES {
                    return Err(Error::new(
                        Code::ProceduralLimitExceeded,
                        format!("/nodes/{}/inputs/count", node.id),
                        format!("point count {count} exceeds limit {MAX_INSTANCES}"),
                    ));
                }
                let points = match &g.mesh {
                    Some(mesh) => distribute_points(mesh, count as usize, seed as u64),
                    None => Vec::new(),
                };
                let out = GeometryData::from_points(points);
                last_geometry = Some(out.clone());
                outputs.insert((idx, "points".into()), RuntimeValue::Geometry(out));
            }
            "mesh_to_points" => {
                let g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let points = match &g.mesh {
                    Some(mesh) => mesh_to_points(mesh),
                    None => g.points.clone(),
                };
                let out = GeometryData::from_points(points);
                last_geometry = Some(out.clone());
                outputs.insert((idx, "points".into()), RuntimeValue::Geometry(out));
            }
            "instance_on_points" => {
                let pts_geom = input_geometry(&vg, &outputs, idx, "points")?;
                let inst_geom = input_geometry(&vg, &outputs, idx, "instance")?;
                let sel =
                    input_field_or_const(&vg, &outputs, idx, "selection", FieldValue::Bool(true))?;
                let rot = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "rotation",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                let scale = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "scale",
                    FieldValue::Vec3([1.0, 1.0, 1.0]),
                )?;
                let out = instance_on_points(&pts_geom, &inst_geom, &sel, &rot, &scale)?;
                last_geometry = Some(out.clone());
                outputs.insert((idx, "instances".into()), RuntimeValue::Geometry(out));
            }
            "translate_instances" => {
                let mut g = input_geometry(&vg, &outputs, idx, "instances")?;
                let sel =
                    input_field_or_const(&vg, &outputs, idx, "selection", FieldValue::Bool(true))?;
                let trans = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "translation",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                let inst_attrs = build_instance_attr_map(&g.instances);
                for i in 0..g.instances.len() {
                    let pos = g.instances[i].transform.w_axis.truncate().to_array();
                    let ctx = ElementCtx {
                        index: i,
                        position: pos,
                        normal: [0.0, 0.0, 1.0],
                        attrs: &inst_attrs,
                    };
                    if sel.eval(&ctx)?.as_bool() {
                        let d = trans.eval(&ctx)?.as_vec3();
                        g.instances[i].transform = DMat4::from_translation(DVec3::from_array(d))
                            * g.instances[i].transform;
                    }
                }
                last_geometry = Some(g.clone());
                outputs.insert((idx, "instances".into()), RuntimeValue::Geometry(g));
            }
            "rotate_instances" => {
                let mut g = input_geometry(&vg, &outputs, idx, "instances")?;
                let sel =
                    input_field_or_const(&vg, &outputs, idx, "selection", FieldValue::Bool(true))?;
                let rot = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "rotation",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                let inst_attrs = build_instance_attr_map(&g.instances);
                for i in 0..g.instances.len() {
                    let pos = g.instances[i].transform.w_axis.truncate().to_array();
                    let ctx = ElementCtx {
                        index: i,
                        position: pos,
                        normal: [0.0, 0.0, 1.0],
                        attrs: &inst_attrs,
                    };
                    if sel.eval(&ctx)?.as_bool() {
                        let r = rot.eval(&ctx)?.as_vec3();
                        let t = g.instances[i].transform.w_axis.truncate();
                        let rm =
                            DMat4::from_quat(DQuat::from_euler(EulerRot::XYZ, r[0], r[1], r[2]));
                        let local = DMat4::from_translation(-t) * g.instances[i].transform;
                        g.instances[i].transform = DMat4::from_translation(t) * rm * local;
                    }
                }
                last_geometry = Some(g.clone());
                outputs.insert((idx, "instances".into()), RuntimeValue::Geometry(g));
            }
            "scale_instances" => {
                let mut g = input_geometry(&vg, &outputs, idx, "instances")?;
                let sel =
                    input_field_or_const(&vg, &outputs, idx, "selection", FieldValue::Bool(true))?;
                let scale = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "scale",
                    FieldValue::Vec3([1.0, 1.0, 1.0]),
                )?;
                let inst_attrs = build_instance_attr_map(&g.instances);
                for i in 0..g.instances.len() {
                    let pos = g.instances[i].transform.w_axis.truncate().to_array();
                    let ctx = ElementCtx {
                        index: i,
                        position: pos,
                        normal: [0.0, 0.0, 1.0],
                        attrs: &inst_attrs,
                    };
                    if sel.eval(&ctx)?.as_bool() {
                        let s = scale.eval(&ctx)?.as_vec3();
                        g.instances[i].transform *= DMat4::from_scale(DVec3::from_array(s));
                    }
                }
                last_geometry = Some(g.clone());
                outputs.insert((idx, "instances".into()), RuntimeValue::Geometry(g));
            }
            "position" => {
                outputs.insert(
                    (idx, "position".into()),
                    RuntimeValue::Field(FieldExpr::Position),
                );
            }
            "normal" => {
                outputs.insert(
                    (idx, "normal".into()),
                    RuntimeValue::Field(FieldExpr::Normal),
                );
            }
            "index" => {
                outputs.insert((idx, "index".into()), RuntimeValue::Field(FieldExpr::Index));
            }
            "store_named_attribute" => {
                let mut g = input_geometry(&vg, &outputs, idx, "geometry")?;
                let name = input_string(node, "name", "");
                let domain_s = input_string(node, "domain", "vertex");
                let data_type_s = input_string(node, "data_type", "float");
                let val_expr = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "value",
                    default_field_for_type(&data_type_s),
                )?;
                store_named_attribute(&mut g, &name, &domain_s, &data_type_s, &val_expr)?;
                last_geometry = Some(g.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(g));
            }
            "named_attribute" => {
                let name = input_string(node, "name", "");
                outputs.insert(
                    (idx, "attribute".into()),
                    RuntimeValue::Field(FieldExpr::NamedAttribute { name }),
                );
            }
            "math" => {
                let op = input_string(node, "operation", "add");
                let a = input_field_or_const(&vg, &outputs, idx, "a", FieldValue::Float(0.0))?;
                let b = input_field_or_const(&vg, &outputs, idx, "b", FieldValue::Float(0.0))?;
                outputs.insert(
                    (idx, "value".into()),
                    RuntimeValue::Field(FieldExpr::Math {
                        op,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                );
            }
            "vector_math" => {
                let op = input_string(node, "operation", "add");
                let a = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "a",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                let b = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "b",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                let scale =
                    input_field_or_const(&vg, &outputs, idx, "scale", FieldValue::Float(1.0))?;
                outputs.insert(
                    (idx, "vector".into()),
                    RuntimeValue::Field(FieldExpr::VectorMath {
                        op: op.clone(),
                        a: Box::new(a.clone()),
                        b: Box::new(b.clone()),
                        scale: Box::new(scale.clone()),
                        output_scalar: false,
                    }),
                );
                outputs.insert(
                    (idx, "value".into()),
                    RuntimeValue::Field(FieldExpr::VectorMath {
                        op,
                        a: Box::new(a),
                        b: Box::new(b),
                        scale: Box::new(scale),
                        output_scalar: true,
                    }),
                );
            }
            "combine_xyz" => {
                let x = input_field_or_const(&vg, &outputs, idx, "x", FieldValue::Float(0.0))?;
                let y = input_field_or_const(&vg, &outputs, idx, "y", FieldValue::Float(0.0))?;
                let z = input_field_or_const(&vg, &outputs, idx, "z", FieldValue::Float(0.0))?;
                outputs.insert(
                    (idx, "vector".into()),
                    RuntimeValue::Field(FieldExpr::CombineXyz {
                        x: Box::new(x),
                        y: Box::new(y),
                        z: Box::new(z),
                    }),
                );
            }
            "separate_xyz" => {
                let vec = input_field_or_const(
                    &vg,
                    &outputs,
                    idx,
                    "vector",
                    FieldValue::Vec3([0.0, 0.0, 0.0]),
                )?;
                for (axis, sock) in ["x", "y", "z"].into_iter().enumerate() {
                    outputs.insert(
                        (idx, sock.into()),
                        RuntimeValue::Field(FieldExpr::SeparateXyz {
                            vector: Box::new(vec.clone()),
                            axis,
                        }),
                    );
                }
            }
            "random_value" => {
                let min = input_field_or_const(&vg, &outputs, idx, "min", FieldValue::Float(0.0))?;
                let max = input_field_or_const(&vg, &outputs, idx, "max", FieldValue::Float(1.0))?;
                let seed = input_field_or_const(&vg, &outputs, idx, "seed", FieldValue::Int(0))?;
                let id = input_field_or_const(&vg, &outputs, idx, "id", FieldValue::Int(0))?;
                outputs.insert(
                    (idx, "value".into()),
                    RuntimeValue::Field(FieldExpr::RandomValue {
                        min: Box::new(min),
                        max: Box::new(max),
                        seed: Box::new(seed),
                        id: Box::new(id),
                    }),
                );
            }
            "noise_texture" => {
                let vector = input_field_opt(&vg, &outputs, idx, "vector")?;
                let scale =
                    input_field_or_const(&vg, &outputs, idx, "scale", FieldValue::Float(1.0))?;
                let detail =
                    input_field_or_const(&vg, &outputs, idx, "detail", FieldValue::Int(2))?;
                let seed = input_field_or_const(&vg, &outputs, idx, "seed", FieldValue::Int(0))?;
                outputs.insert(
                    (idx, "fac".into()),
                    RuntimeValue::Field(FieldExpr::NoiseTexture {
                        vector: vector.map(Box::new),
                        scale: Box::new(scale),
                        detail: Box::new(detail),
                        seed: Box::new(seed),
                    }),
                );
            }
            "compare" => {
                let op = input_string(node, "operation", "greater_than");
                let a = input_field_or_const(&vg, &outputs, idx, "a", FieldValue::Float(0.0))?;
                let b = input_field_or_const(&vg, &outputs, idx, "b", FieldValue::Float(0.0))?;
                let eps =
                    input_field_or_const(&vg, &outputs, idx, "epsilon", FieldValue::Float(1e-9))?;
                outputs.insert(
                    (idx, "result".into()),
                    RuntimeValue::Field(FieldExpr::Compare {
                        op,
                        a: Box::new(a),
                        b: Box::new(b),
                        epsilon: Box::new(eps),
                    }),
                );
            }
            "switch" => {
                let dt = input_string(node, "data_type", "geometry");
                let cond =
                    input_field_or_const(&vg, &outputs, idx, "switch", FieldValue::Bool(false))?;
                if dt == "geometry" {
                    let chosen = if cond.eval_constant()?.as_bool() {
                        input_geometry(&vg, &outputs, idx, "true")?
                    } else {
                        input_geometry(&vg, &outputs, idx, "false")?
                    };
                    last_geometry = Some(chosen.clone());
                    outputs.insert((idx, "output".into()), RuntimeValue::Geometry(chosen));
                } else {
                    let wf = input_field_or_const(
                        &vg,
                        &outputs,
                        idx,
                        "false",
                        default_field_for_type(&dt),
                    )?;
                    let wt = input_field_or_const(
                        &vg,
                        &outputs,
                        idx,
                        "true",
                        default_field_for_type(&dt),
                    )?;
                    outputs.insert(
                        (idx, "output".into()),
                        RuntimeValue::Field(FieldExpr::Switch {
                            cond: Box::new(cond),
                            when_false: Box::new(wf),
                            when_true: Box::new(wt),
                        }),
                    );
                }
            }
            "repeat" => {
                let base = input_geometry(&vg, &outputs, idx, "geometry")?;
                let iterations = input_i64(&vg, &outputs, idx, "iterations", 1)?;
                if iterations < 0 {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/iterations", node.id),
                        "repeat iterations must be non-negative",
                    ));
                }
                if iterations as u64 > MAX_REPEAT_ITERATIONS {
                    return Err(Error::new(
                        Code::ProceduralLimitExceeded,
                        format!("/nodes/{}/inputs/iterations", node.id),
                        format!(
                            "repeat iterations {iterations} exceeds limit {MAX_REPEAT_ITERATIONS}"
                        ),
                    ));
                }
                let t = input_vec3(&vg, &outputs, idx, "translation", [0.0, 0.0, 0.0])?;
                let r = input_vec3(&vg, &outputs, idx, "rotation", [0.0, 0.0, 0.0])?;
                let s = input_vec3(&vg, &outputs, idx, "scale", [1.0, 1.0, 1.0])?;
                let mode = input_string(node, "mode", "transform");
                let out = run_repeat(&base, iterations as usize, t, r, s, &mode)?;
                last_geometry = Some(out.clone());
                outputs.insert((idx, "geometry".into()), RuntimeValue::Geometry(out));
            }
            other => {
                return Err(Error::new(
                    Code::ProceduralUnknownNode,
                    format!("/nodes/{}/type", node.id),
                    format!("unknown procedural node type {}", quoted(other)),
                ));
            }
        }
    }

    let result = explicit_output.or(last_geometry).unwrap_or_default();
    if result.total_faces() > MAX_FACES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!(
                "evaluated face count {} exceeds limit {MAX_FACES}",
                result.total_faces()
            ),
        ));
    }
    if result.instances.len() as u64 > MAX_INSTANCES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!(
                "evaluated instance count {} exceeds limit {MAX_INSTANCES}",
                result.instances.len()
            ),
        ));
    }
    Ok(result)
}

fn default_field_for_type(dt: &str) -> FieldValue {
    match dt {
        "int" => FieldValue::Int(0),
        "bool" => FieldValue::Bool(false),
        "vec3" => FieldValue::Vec3([0.0, 0.0, 0.0]),
        "string" => FieldValue::String(String::new()),
        _ => FieldValue::Float(0.0),
    }
}

fn resolve_params(
    graph: &ProceduralGraph,
    overrides: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, (SocketType, Value)>> {
    for name in overrides.keys() {
        if !graph.inputs.contains_key(name) {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("/params/{name}"),
                format!("unknown graph parameter {}", quoted(name)),
            ));
        }
    }
    let mut out = BTreeMap::new();
    for (name, def) in &graph.inputs {
        let val = if let Some(ov) = overrides.get(name) {
            if def.socket_type != SocketType::Geometry {
                json_to_field_value_at(ov, def.socket_type, &format!("/params/{name}"))?;
            }
            ov.clone()
        } else {
            def.default
                .clone()
                .unwrap_or_else(|| match def.socket_type {
                    SocketType::Float => Value::from(0.0),
                    SocketType::Int => Value::from(0),
                    SocketType::Bool => Value::from(false),
                    SocketType::Vec3 => serde_json::json!([0.0, 0.0, 0.0]),
                    SocketType::String => Value::from(""),
                    SocketType::Geometry => Value::Null,
                })
        };
        out.insert(name.clone(), (def.socket_type, val));
    }
    Ok(out)
}

fn json_to_field_value(val: &Value, expected: SocketType) -> Result<FieldValue> {
    json_to_field_value_at(val, expected, "")
}

fn json_to_field_value_at(val: &Value, expected: SocketType, path: &str) -> Result<FieldValue> {
    match expected {
        SocketType::Float => val
            .as_f64()
            .filter(|v| v.is_finite())
            .map(FieldValue::Float)
            .ok_or_else(|| Error::new(Code::ProceduralTypeMismatch, path, "expected finite float")),
        SocketType::Int => val
            .as_i64()
            .map(FieldValue::Int)
            .ok_or_else(|| Error::new(Code::ProceduralTypeMismatch, path, "expected integer")),
        SocketType::Bool => val
            .as_bool()
            .map(FieldValue::Bool)
            .ok_or_else(|| Error::new(Code::ProceduralTypeMismatch, path, "expected boolean")),
        SocketType::Vec3 => {
            let arr = val.as_array().ok_or_else(|| {
                Error::new(
                    Code::ProceduralTypeMismatch,
                    path,
                    "expected [x, y, z] vec3",
                )
            })?;
            if arr.len() != 3 {
                return Err(Error::new(
                    Code::ProceduralTypeMismatch,
                    path,
                    "expected [x, y, z] vec3",
                ));
            }
            let x = arr[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                Error::new(Code::ProceduralTypeMismatch, path, "vec3 x must be finite")
            })?;
            let y = arr[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                Error::new(Code::ProceduralTypeMismatch, path, "vec3 y must be finite")
            })?;
            let z = arr[2].as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                Error::new(Code::ProceduralTypeMismatch, path, "vec3 z must be finite")
            })?;
            Ok(FieldValue::Vec3([x, y, z]))
        }
        SocketType::String => val
            .as_str()
            .map(|s| FieldValue::String(s.to_owned()))
            .ok_or_else(|| Error::new(Code::ProceduralTypeMismatch, "", "expected string")),
        SocketType::Geometry => Err(Error::new(
            Code::ProceduralTypeMismatch,
            "",
            "geometry cannot be a literal field value",
        )),
    }
}

fn json_to_any_field(val: &Value) -> FieldValue {
    if let Some(b) = val.as_bool() {
        FieldValue::Bool(b)
    } else if let Some(i) = val.as_i64() {
        FieldValue::Int(i)
    } else if let Some(f) = val.as_f64() {
        FieldValue::Float(f)
    } else if let Some(arr) = val.as_array() {
        if arr.len() == 3 {
            let x = arr[0].as_f64().unwrap_or(0.0);
            let y = arr[1].as_f64().unwrap_or(0.0);
            let z = arr[2].as_f64().unwrap_or(0.0);
            return FieldValue::Vec3([x, y, z]);
        }
        FieldValue::Float(0.0)
    } else if let Some(s) = val.as_str() {
        FieldValue::String(s.to_owned())
    } else {
        FieldValue::Float(0.0)
    }
}

fn input_string(node: &NodeDef, socket: &str, default: &str) -> String {
    node.inputs
        .get(socket)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_owned()
}

fn input_field_opt(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
) -> Result<Option<FieldExpr>> {
    if let Some(links) = vg.incoming.get(&(node_idx, socket)) {
        if let Some(&link_idx) = links.first() {
            let link = &vg.graph.links[link_idx];
            let from_idx = vg.node_map[link.from_node.as_str()];
            let rv = outputs
                .get(&(from_idx, link.from_socket.clone()))
                .ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/links/{link_idx}"),
                        "missing upstream socket value",
                    )
                })?;
            return Ok(Some(rv.as_field()?.clone()));
        }
    }
    if let Some(val) = vg.graph.nodes[node_idx].inputs.get(socket) {
        return Ok(Some(FieldExpr::Const(json_to_any_field(val))));
    }
    Ok(None)
}

fn input_field_or_const(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
    default: FieldValue,
) -> Result<FieldExpr> {
    Ok(input_field_opt(vg, outputs, node_idx, socket)?.unwrap_or(FieldExpr::Const(default)))
}

fn input_f64(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
    default: f64,
) -> Result<f64> {
    let expr = input_field_or_const(vg, outputs, node_idx, socket, FieldValue::Float(default))?;
    let v = expr.eval_constant()?.as_f64();
    if !v.is_finite() {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            format!("/nodes/{}/inputs/{socket}", vg.graph.nodes[node_idx].id),
            format!("input {socket} must be finite"),
        ));
    }
    Ok(v)
}

fn input_i64(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
    default: i64,
) -> Result<i64> {
    let expr = input_field_or_const(vg, outputs, node_idx, socket, FieldValue::Int(default))?;
    Ok(expr.eval_constant()?.as_i64())
}

fn input_vec3(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
    default: [f64; 3],
) -> Result<[f64; 3]> {
    let expr = input_field_or_const(vg, outputs, node_idx, socket, FieldValue::Vec3(default))?;
    let v = expr.eval_constant()?.as_vec3();
    if !v.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            format!("/nodes/{}/inputs/{socket}", vg.graph.nodes[node_idx].id),
            format!("input {socket} must contain finite numbers"),
        ));
    }
    Ok(v)
}

fn input_geometry(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
) -> Result<GeometryData> {
    if let Some(links) = vg.incoming.get(&(node_idx, socket)) {
        if let Some(&link_idx) = links.first() {
            let link = &vg.graph.links[link_idx];
            let from_idx = vg.node_map[link.from_node.as_str()];
            let rv = outputs
                .get(&(from_idx, link.from_socket.clone()))
                .ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/links/{link_idx}"),
                        "missing upstream geometry",
                    )
                })?;
            return Ok(rv.as_geometry()?.clone());
        }
    }
    Ok(GeometryData::default())
}

fn input_geometries_multi(
    vg: &ValidatedGraph<'_>,
    outputs: &BTreeMap<(usize, String), RuntimeValue>,
    node_idx: usize,
    socket: &str,
) -> Result<Vec<GeometryData>> {
    let Some(links) = vg.incoming.get(&(node_idx, socket)) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(links.len());
    for &link_idx in links {
        let link = &vg.graph.links[link_idx];
        let from_idx = vg.node_map[link.from_node.as_str()];
        let rv = outputs
            .get(&(from_idx, link.from_socket.clone()))
            .ok_or_else(|| {
                Error::new(
                    Code::ProceduralInvalidGraph,
                    format!("/links/{link_idx}"),
                    "missing upstream geometry",
                )
            })?;
        out.push(rv.as_geometry()?.clone());
    }
    Ok(out)
}

// ---- mesh builders ----

fn mesh_err(err: formora_core::mesh::topology::MeshError) -> Error {
    Error::new(Code::ProceduralInvalidGraph, "", err.message)
}

fn build_cube(size: [f64; 3]) -> Result<Mesh> {
    let [hx, hy, hz] = size.map(|v| v * 0.5);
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
    let faces = [
        [4_u32, 5, 6, 7],
        [3, 2, 1, 0],
        [1, 2, 6, 5],
        [3, 0, 4, 7],
        [2, 3, 7, 6],
        [0, 1, 5, 4],
    ];
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

fn build_grid(size_x: f64, size_y: f64, vx: i64, vy: i64) -> Result<Mesh> {
    if vx < 1 || vy < 1 {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "grid vertices_x and vertices_y must be >= 1",
        ));
    }
    let nx = vx as u64;
    let ny = vy as u64;
    let total_v = nx.saturating_mul(ny);
    let total_f = nx.saturating_sub(1).saturating_mul(ny.saturating_sub(1));
    if total_f > MESH_MAX_FACES as u64 || total_v > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("grid size {vx}x{vy} exceeds mesh limits"),
        ));
    }
    let mut positions = Vec::with_capacity(total_v as usize);
    for j in 0..vy {
        let y = if vy == 1 {
            0.0
        } else {
            -0.5 * size_y + size_y * (j as f64) / ((vy - 1) as f64)
        };
        for i in 0..vx {
            let x = if vx == 1 {
                0.0
            } else {
                -0.5 * size_x + size_x * (i as f64) / ((vx - 1) as f64)
            };
            positions.push([x, y, 0.0]);
        }
    }
    if vx == 1 || vy == 1 {
        let mut mesh = Mesh::default();
        let mut verts = Vec::with_capacity(positions.len());
        for p in positions {
            verts.push(mesh.add_vertex(p).map_err(mesh_err)?);
        }
        for w in verts.windows(2) {
            mesh.add_edge(w[0], w[1]).map_err(mesh_err)?;
        }
        return Ok(mesh);
    }
    let row = vx as u32;
    let mut faces = Vec::with_capacity(total_f as usize);
    for j in 0..(vy as u32 - 1) {
        for i in 0..(vx as u32 - 1) {
            let a = j * row + i;
            faces.push([a, a + 1, a + row + 1, a + row]);
        }
    }
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

fn build_plane(size_x: f64, size_y: f64, cuts_x: i64, cuts_y: i64) -> Result<Mesh> {
    if cuts_x < 0 || cuts_y < 0 {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "plane cuts must be non-negative",
        ));
    }
    let vx = cuts_x.checked_add(2).ok_or_else(|| {
        Error::new(
            Code::ProceduralLimitExceeded,
            "",
            "plane cuts_x overflows vertex count",
        )
    })?;
    let vy = cuts_y.checked_add(2).ok_or_else(|| {
        Error::new(
            Code::ProceduralLimitExceeded,
            "",
            "plane cuts_y overflows vertex count",
        )
    })?;
    build_grid(size_x, size_y, vx, vy)
}

fn build_line(count: i64, start: [f64; 3], end: [f64; 3]) -> Result<Mesh> {
    if count < 1 {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "line count must be >= 1",
        ));
    }
    if count as u64 > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("line count {count} exceeds vertex limit"),
        ));
    }
    let mut mesh = Mesh::default();
    let mut verts = Vec::with_capacity(count as usize);
    let denom = if count > 1 { (count - 1) as f64 } else { 1.0 };
    for i in 0..count {
        let t = (i as f64) / denom;
        let p = [
            start[0] + (end[0] - start[0]) * t,
            start[1] + (end[1] - start[1]) * t,
            start[2] + (end[2] - start[2]) * t,
        ];
        verts.push(mesh.add_vertex(p).map_err(mesh_err)?);
    }
    for w in verts.windows(2) {
        mesh.add_edge(w[0], w[1]).map_err(mesh_err)?;
    }
    Ok(mesh)
}

fn build_ico_sphere(radius: f64, level: i64) -> Result<Mesh> {
    if !(1..=6).contains(&level) {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "ico_sphere level must be between 1 and 6",
        ));
    }
    let phi = (1.0 + libm::sqrt(5.0)) * 0.5;
    let mut positions: Vec<[f64; 3]> = [
        [-1.0, phi, 0.0],
        [1.0, phi, 0.0],
        [-1.0, -phi, 0.0],
        [1.0, -phi, 0.0],
        [0.0, -1.0, phi],
        [0.0, 1.0, phi],
        [0.0, -1.0, -phi],
        [0.0, 1.0, -phi],
        [phi, 0.0, -1.0],
        [phi, 0.0, 1.0],
        [-phi, 0.0, -1.0],
        [-phi, 0.0, 1.0],
    ]
    .into_iter()
    .map(|p| {
        let n = normalize3(p).unwrap_or([0.0, 0.0, 1.0]);
        [n[0] * radius, n[1] * radius, n[2] * radius]
    })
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
    for _ in 1..level {
        let mut mid_cache: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut next_tris = Vec::with_capacity(tris.len() * 4);
        let mut midpoint = |a: u32, b: u32| -> u32 {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&idx) = mid_cache.get(&key) {
                return idx;
            }
            let pa = positions[a as usize];
            let pb = positions[b as usize];
            let m = normalize3([pa[0] + pb[0], pa[1] + pb[1], pa[2] + pb[2]])
                .unwrap_or([0.0, 0.0, 1.0]);
            let idx = positions.len() as u32;
            positions.push([m[0] * radius, m[1] * radius, m[2] * radius]);
            mid_cache.insert(key, idx);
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
    Mesh::from_faces(&positions, &tris).map_err(mesh_err)
}

fn build_uv_sphere(radius: f64, segments: i64, rings: i64) -> Result<Mesh> {
    if segments < 3 || rings < 2 || segments > 1024 || rings > 1024 {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "uv_sphere segments must be 3..=1024 and rings 2..=1024",
        ));
    }
    let seg = segments as u32;
    let rng = rings as u32;
    let mut positions = Vec::with_capacity((2 + (rng - 1) * seg) as usize);
    positions.push([0.0, 0.0, radius]);
    for r in 1..rng {
        let theta = std::f64::consts::PI * (r as f64) / (rng as f64);
        let z = radius * libm::cos(theta);
        let ring_r = radius * libm::sin(theta);
        for s in 0..seg {
            let phi = 2.0 * std::f64::consts::PI * (s as f64) / (seg as f64);
            positions.push([ring_r * libm::cos(phi), ring_r * libm::sin(phi), z]);
        }
    }
    let south = positions.len() as u32;
    positions.push([0.0, 0.0, -radius]);
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity((rng * seg) as usize);
    for s in 0..seg {
        let next = (s + 1) % seg;
        faces.push(vec![0, 1 + s, 1 + next]);
    }
    for r in 0..(rng - 2) {
        let a_start = 1 + r * seg;
        let b_start = a_start + seg;
        for s in 0..seg {
            let next = (s + 1) % seg;
            faces.push(vec![
                a_start + s,
                b_start + s,
                b_start + next,
                a_start + next,
            ]);
        }
    }
    let last_start = 1 + (rng - 2) * seg;
    for s in 0..seg {
        let next = (s + 1) % seg;
        faces.push(vec![last_start + s, south, last_start + next]);
    }
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

fn build_cylinder(radius: f64, height: f64, segments: i64) -> Result<Mesh> {
    build_cone(radius, radius, height, segments)
}

fn build_cone(radius: f64, top_radius: f64, height: f64, segments: i64) -> Result<Mesh> {
    if !(3..=1024).contains(&segments) {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "",
            "cylinder/cone segments must be 3..=1024",
        ));
    }
    let n = segments as u32;
    let hz = height * 0.5;
    let mut positions = Vec::new();
    let mut faces: Vec<Vec<u32>> = Vec::new();
    if top_radius <= 0.0 {
        for i in 0..n {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            positions.push([radius * libm::cos(a), radius * libm::sin(a), -hz]);
        }
        let apex = n;
        positions.push([0.0, 0.0, hz]);
        for i in 0..n {
            let next = (i + 1) % n;
            faces.push(vec![i, next, apex]);
        }
        faces.push((0..n).rev().collect());
    } else if radius <= 0.0 {
        for i in 0..n {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            positions.push([top_radius * libm::cos(a), top_radius * libm::sin(a), hz]);
        }
        let apex = n;
        positions.push([0.0, 0.0, -hz]);
        for i in 0..n {
            let next = (i + 1) % n;
            faces.push(vec![next, i, apex]);
        }
        faces.push((0..n).collect());
    } else {
        for i in 0..n {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            positions.push([radius * libm::cos(a), radius * libm::sin(a), -hz]);
        }
        for i in 0..n {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
            positions.push([top_radius * libm::cos(a), top_radius * libm::sin(a), hz]);
        }
        for i in 0..n {
            let next = (i + 1) % n;
            faces.push(vec![i, next, n + next, n + i]);
        }
        faces.push((0..n).rev().collect());
        faces.push((0..n).map(|i| n + i).collect());
    }
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

// ---- geometry operators ----

fn compose_trs(translation: [f64; 3], rotation: [f64; 3], scale: [f64; 3]) -> DMat4 {
    let q = DQuat::from_euler(EulerRot::XYZ, rotation[0], rotation[1], rotation[2]);
    DMat4::from_scale_rotation_translation(
        DVec3::from_array(scale),
        q,
        DVec3::from_array(translation),
    )
}

fn transform_geometry(g: &mut GeometryData, mat: DMat4) -> Result<()> {
    if let Some(mesh) = &mut g.mesh {
        let verts: Vec<_> = mesh.vertices().collect();
        for v in verts {
            let p = mat.transform_point3(DVec3::from_array(mesh.position(v)));
            mesh.set_position(v, p.to_array()).map_err(mesh_err)?;
        }
    }
    for pt in &mut g.points {
        pt.position = mat
            .transform_point3(DVec3::from_array(pt.position))
            .to_array();
    }
    for inst in &mut g.instances {
        inst.transform = mat * inst.transform;
    }
    Ok(())
}

fn join_geometries(geoms: &[GeometryData]) -> Result<GeometryData> {
    let mut out = GeometryData::default();
    let mut mesh_parts: Vec<&Mesh> = Vec::new();
    let mut total_inst = 0_u64;
    let mut total_points = 0_u64;
    for g in geoms {
        if let Some(m) = &g.mesh {
            mesh_parts.push(m);
        }
        total_inst = total_inst.saturating_add(g.instances.len() as u64);
        total_points = total_points.saturating_add(g.points.len() as u64);
    }
    if total_inst > MAX_INSTANCES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("joined instance count {total_inst} exceeds limit {MAX_INSTANCES}"),
        ));
    }
    if total_points > MAX_INSTANCES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("joined point count {total_points} exceeds limit {MAX_INSTANCES}"),
        ));
    }
    match mesh_parts.len().cmp(&1) {
        std::cmp::Ordering::Equal => out.mesh = Some(mesh_parts[0].clone()),
        std::cmp::Ordering::Greater => out.mesh = Some(merge_meshes(&mesh_parts)?),
        std::cmp::Ordering::Less => {}
    }
    for g in geoms {
        out.points.extend(g.points.iter().cloned());
        let proto_offset = out.prototypes.len();
        out.prototypes.extend(g.prototypes.iter().cloned());
        for inst in &g.instances {
            out.instances.push(InstanceData {
                prototype: inst.prototype + proto_offset,
                transform: inst.transform,
                attrs: inst.attrs.clone(),
            });
        }
    }
    Ok(out)
}

fn merge_meshes(parts: &[&Mesh]) -> Result<Mesh> {
    let mut total_v = 0_u64;
    let mut total_f = 0_u64;
    for m in parts {
        total_v = total_v.saturating_add(m.count(Domain::Vertex) as u64);
        total_f = total_f.saturating_add(m.count(Domain::Face) as u64);
    }
    if total_f > MESH_MAX_FACES as u64 || total_v > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("merged mesh ({total_v} vertices, {total_f} faces) exceeds limits"),
        ));
    }
    let mut positions: Vec<[f64; 3]> = Vec::with_capacity(total_v as usize);
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity(total_f as usize);
    for m in parts {
        let mut vmap = BTreeMap::new();
        for v in m.vertices() {
            let idx = positions.len() as u32;
            vmap.insert(v.index(), idx);
            positions.push(m.position(v));
        }
        for f in m.faces() {
            let loop_idx: Vec<u32> = m
                .face_corners(f)
                .map(|c| vmap[&m.corner_vertex(c).index()])
                .collect();
            faces.push(loop_idx);
        }
    }
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

/// Realizes a `GeometryData` (base mesh + all instances) into one concrete `Mesh` and instance count.
pub fn realize_to_mesh(g: &GeometryData) -> Result<(Mesh, usize)> {
    if g.instances.is_empty() {
        if let Some(base) = &g.mesh {
            return Ok((base.clone(), 0));
        }
    }
    let base_v = g
        .mesh
        .as_ref()
        .map_or(0_u64, |m| m.count(Domain::Vertex) as u64);
    let base_f = g
        .mesh
        .as_ref()
        .map_or(0_u64, |m| m.count(Domain::Face) as u64);
    let mut total_v = base_v;
    let mut total_f = base_f;
    for inst in &g.instances {
        if let Some(proto) = g.prototypes.get(inst.prototype) {
            total_v = total_v.saturating_add(proto.count(Domain::Vertex) as u64);
            total_f = total_f.saturating_add(proto.count(Domain::Face) as u64);
        }
    }
    if total_f > MESH_MAX_FACES as u64 || total_v > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!("realized mesh ({total_v} vertices, {total_f} faces) exceeds limits"),
        ));
    }
    let mut positions: Vec<[f64; 3]> = Vec::with_capacity(total_v as usize);
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity(total_f as usize);

    let mut append_mesh = |mesh: &Mesh, mat: Option<DMat4>| {
        let mut vmap = BTreeMap::new();
        for v in mesh.vertices() {
            let p = match mat {
                Some(m) => m
                    .transform_point3(DVec3::from_array(mesh.position(v)))
                    .to_array(),
                None => mesh.position(v),
            };
            let idx = positions.len() as u32;
            vmap.insert(v.index(), idx);
            positions.push(p);
        }
        for f in mesh.faces() {
            let loop_idx: Vec<u32> = mesh
                .face_corners(f)
                .map(|c| vmap[&mesh.corner_vertex(c).index()])
                .collect();
            faces.push(loop_idx);
        }
    };

    if let Some(base) = &g.mesh {
        append_mesh(base, None);
    }
    for inst in &g.instances {
        if let Some(proto) = g.prototypes.get(inst.prototype) {
            append_mesh(proto, Some(inst.transform));
        }
    }
    let mesh = Mesh::from_faces(&positions, &faces).map_err(mesh_err)?;
    Ok((mesh, g.instances.len()))
}

fn extrude_all_faces(mesh: &Mesh, distance: f64) -> Result<Mesh> {
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<Vec<u32>> = Vec::new();
    let mut est_faces = 0_u64;
    let mut est_verts = 0_u64;
    for f in mesh.faces() {
        let k = mesh.face_corners(f).count() as u64;
        est_faces = est_faces.saturating_add(k.saturating_add(2));
        est_verts = est_verts.saturating_add(k.saturating_mul(2));
    }
    if est_faces > MESH_MAX_FACES as u64 || est_verts > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            "extrude_mesh output exceeds mesh limits",
        ));
    }
    for f in mesh.faces() {
        let n = face_normal_unit(mesh, f).unwrap_or([0.0, 0.0, 1.0]);
        let base_pts: Vec<[f64; 3]> = mesh
            .face_corners(f)
            .map(|c| mesh.position(mesh.corner_vertex(c)))
            .collect();
        let k = base_pts.len();
        let start = positions.len() as u32;
        for &p in &base_pts {
            positions.push(p);
        }
        let top_start = positions.len() as u32;
        for &p in &base_pts {
            positions.push([
                p[0] + n[0] * distance,
                p[1] + n[1] * distance,
                p[2] + n[2] * distance,
            ]);
        }
        // Bottom cap reversed, top cap forward, and side quads.
        faces.push((0..k as u32).rev().map(|i| start + i).collect());
        faces.push((0..k as u32).map(|i| top_start + i).collect());
        for i in 0..k as u32 {
            let next = (i + 1) % (k as u32);
            faces.push(vec![
                start + i,
                start + next,
                top_start + next,
                top_start + i,
            ]);
        }
    }
    Mesh::from_faces(&positions, &faces).map_err(mesh_err)
}

fn subdivide_all_faces(mesh: &Mesh, cuts: usize) -> Result<Mesh> {
    let mut cur = mesh.clone();
    for _ in 0..cuts {
        let mut positions: Vec<[f64; 3]> = Vec::new();
        let mut vmap: BTreeMap<usize, u32> = BTreeMap::new();
        for v in cur.vertices() {
            let idx = positions.len() as u32;
            vmap.insert(v.index(), idx);
            positions.push(cur.position(v));
        }
        let mut edge_mid: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        let mut get_mid = |a: u32, b: u32, positions: &mut Vec<[f64; 3]>| -> u32 {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&idx) = edge_mid.get(&key) {
                return idx;
            }
            let pa = positions[a as usize];
            let pb = positions[b as usize];
            let idx = positions.len() as u32;
            positions.push([
                0.5 * (pa[0] + pb[0]),
                0.5 * (pa[1] + pb[1]),
                0.5 * (pa[2] + pb[2]),
            ]);
            edge_mid.insert(key, idx);
            idx
        };
        let mut est_faces = 0_u64;
        for f in cur.faces() {
            est_faces = est_faces.saturating_add(cur.face_corners(f).count() as u64);
        }
        let est_verts = (cur.count(Domain::Vertex) as u64)
            .saturating_add(cur.count(Domain::Edge) as u64)
            .saturating_add(cur.count(Domain::Face) as u64);
        if est_faces > MESH_MAX_FACES as u64 || est_verts > MAX_VERTICES as u64 {
            return Err(Error::new(
                Code::ProceduralLimitExceeded,
                "",
                format!(
                    "subdivide_mesh output ({est_verts} vertices, {est_faces} faces) exceeds mesh limits"
                ),
            ));
        }
        let mut faces: Vec<Vec<u32>> = Vec::with_capacity(est_faces as usize);
        for f in cur.faces() {
            let vs: Vec<u32> = cur
                .face_corners(f)
                .map(|c| vmap[&cur.corner_vertex(c).index()])
                .collect();
            let k = vs.len();
            let mut sum = [0.0; 3];
            for &vi in &vs {
                sum = add3(sum, positions[vi as usize]);
            }
            let center = positions.len() as u32;
            positions.push([sum[0] / k as f64, sum[1] / k as f64, sum[2] / k as f64]);
            let mids: Vec<u32> = (0..k)
                .map(|i| get_mid(vs[i], vs[(i + 1) % k], &mut positions))
                .collect();
            for i in 0..k {
                let prev_mid = mids[(i + k - 1) % k];
                faces.push(vec![vs[i], mids[i], center, prev_mid]);
            }
        }
        cur = Mesh::from_faces(&positions, &faces).map_err(mesh_err)?;
    }
    Ok(cur)
}

fn vertex_normals(mesh: &Mesh) -> Vec<[f64; 3]> {
    let mut acc = vec![[0.0; 3]; mesh.places(Domain::Vertex)];
    for f in mesh.faces() {
        let n = face_normal_unit(mesh, f).unwrap_or([0.0, 0.0, 1.0]);
        for c in mesh.face_corners(f) {
            let vi = mesh.corner_vertex(c).index();
            acc[vi] = add3(acc[vi], n);
        }
    }
    acc.into_iter()
        .map(|n| normalize3(n).unwrap_or([0.0, 0.0, 1.0]))
        .collect()
}

fn mesh_attr_map(mesh: &Mesh, domain: Domain) -> BTreeMap<String, Vec<FieldValue>> {
    let mut out = BTreeMap::new();
    let count = mesh.count(domain);
    for layer in mesh.layers() {
        if layer.domain != domain {
            continue;
        }
        let mut vals = Vec::with_capacity(count);
        match domain {
            Domain::Vertex => {
                for v in mesh.vertices() {
                    if let Ok(av) = mesh.value(&layer.name, v) {
                        vals.push(attr_to_field(av));
                    }
                }
            }
            Domain::Face => {
                for f in mesh.faces() {
                    if let Ok(av) = mesh.value(&layer.name, f) {
                        vals.push(attr_to_field(av));
                    }
                }
            }
            _ => {}
        }
        if vals.len() == count {
            out.insert(layer.name.clone(), vals);
        }
    }
    out
}

fn attr_to_field(v: Attr) -> FieldValue {
    match v {
        Attr::Bool(b) => FieldValue::Bool(b),
        Attr::I64(i) => FieldValue::Int(i),
        Attr::F64(f) => FieldValue::Float(f),
        Attr::Vec2(v) => FieldValue::Vec3([v[0], v[1], 0.0]),
        Attr::Vec3(v) => FieldValue::Vec3(v),
        Attr::Vec4(v) => FieldValue::Vec3([v[0], v[1], v[2]]),
        Attr::String(s) => FieldValue::String(s),
    }
}

fn apply_set_position(
    g: &mut GeometryData,
    sel: &FieldExpr,
    pos_override: Option<&FieldExpr>,
    offset: &FieldExpr,
) -> Result<()> {
    if let Some(mesh) = &mut g.mesh {
        let norms = vertex_normals(mesh);
        let attrs = mesh_attr_map(mesh, Domain::Vertex);
        let verts: Vec<_> = mesh.vertices().collect();
        let mut updates = Vec::with_capacity(verts.len());
        for (idx, &v) in verts.iter().enumerate() {
            let p = mesh.position(v);
            let ctx = ElementCtx {
                index: idx,
                position: p,
                normal: norms[v.index()],
                attrs: &attrs,
            };
            if sel.eval(&ctx)?.as_bool() {
                let base = match pos_override {
                    Some(expr) => expr.eval(&ctx)?.as_vec3(),
                    None => p,
                };
                let off = offset.eval(&ctx)?.as_vec3();
                let next = [base[0] + off[0], base[1] + off[1], base[2] + off[2]];
                if !next.iter().all(|c| c.is_finite()) {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        "",
                        "set_position produced a non-finite coordinate",
                    ));
                }
                updates.push((v, next));
            }
        }
        for (v, next) in updates {
            mesh.set_position(v, next).map_err(mesh_err)?;
        }
    }
    if !g.points.is_empty() {
        let mut point_attrs: BTreeMap<String, Vec<FieldValue>> = BTreeMap::new();
        for (idx, pt) in g.points.iter().enumerate() {
            for (k, v) in &pt.attrs {
                point_attrs
                    .entry(k.clone())
                    .or_insert_with(|| vec![FieldValue::Float(0.0); g.points.len()])[idx] =
                    v.clone();
            }
        }
        for idx in 0..g.points.len() {
            let ctx = ElementCtx {
                index: idx,
                position: g.points[idx].position,
                normal: g.points[idx].normal,
                attrs: &point_attrs,
            };
            if sel.eval(&ctx)?.as_bool() {
                let base = match pos_override {
                    Some(expr) => expr.eval(&ctx)?.as_vec3(),
                    None => g.points[idx].position,
                };
                let off = offset.eval(&ctx)?.as_vec3();
                let next = [base[0] + off[0], base[1] + off[1], base[2] + off[2]];
                if !next.iter().all(|c| c.is_finite()) {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        "",
                        "set_position produced a non-finite point coordinate",
                    ));
                }
                g.points[idx].position = next;
            }
        }
    }
    Ok(())
}

fn distribute_points(mesh: &Mesh, count: usize, seed: u64) -> Vec<PointData> {
    if count == 0 {
        return Vec::new();
    }
    let tri = triangulate(mesh);
    if tri.triangles.is_empty() {
        return Vec::new();
    }
    struct SampleTri {
        p0: [f64; 3],
        p1: [f64; 3],
        p2: [f64; 3],
        normal: [f64; 3],
        cdf: f64,
    }
    let mut tris = Vec::with_capacity(tri.triangles.len());
    let mut total_area = 0.0;
    for [c0, c1, c2] in tri.triangles {
        let p0 = mesh.position(mesh.corner_vertex(c0));
        let p1 = mesh.position(mesh.corner_vertex(c1));
        let p2 = mesh.position(mesh.corner_vertex(c2));
        let c = cross3(sub3(p1, p0), sub3(p2, p0));
        let area = 0.5 * norm3(c);
        if area <= 0.0 {
            continue;
        }
        total_area += area;
        tris.push(SampleTri {
            p0,
            p1,
            p2,
            normal: normalize3(c).unwrap_or([0.0, 0.0, 1.0]),
            cdf: total_area,
        });
    }
    if tris.is_empty() || total_area <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let r = noise::random_unit_f64(seed, 0, i as u64, 0) * total_area;
        let idx = tris.partition_point(|t| t.cdf < r).min(tris.len() - 1);
        let t = &tris[idx];
        let mut u = noise::random_unit_f64(seed, 0, i as u64, 1);
        let mut v = noise::random_unit_f64(seed, 0, i as u64, 2);
        if u + v > 1.0 {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        let e1 = sub3(t.p1, t.p0);
        let e2 = sub3(t.p2, t.p0);
        out.push(PointData {
            position: [
                t.p0[0] + u * e1[0] + v * e2[0],
                t.p0[1] + u * e1[1] + v * e2[1],
                t.p0[2] + u * e1[2] + v * e2[2],
            ],
            normal: t.normal,
            attrs: BTreeMap::new(),
        });
    }
    out
}

fn mesh_to_points(mesh: &Mesh) -> Vec<PointData> {
    let norms = vertex_normals(mesh);
    mesh.vertices()
        .map(|v| PointData {
            position: mesh.position(v),
            normal: norms[v.index()],
            attrs: BTreeMap::new(),
        })
        .collect()
}

fn instance_on_points(
    pts_geom: &GeometryData,
    inst_geom: &GeometryData,
    sel: &FieldExpr,
    rot: &FieldExpr,
    scale: &FieldExpr,
) -> Result<GeometryData> {
    let points: Vec<PointData> = if !pts_geom.points.is_empty() {
        pts_geom.points.clone()
    } else if let Some(mesh) = &pts_geom.mesh {
        mesh_to_points(mesh)
    } else {
        Vec::new()
    };
    if points.len() as u64 > MAX_INSTANCES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "",
            format!(
                "instance count {} exceeds limit {MAX_INSTANCES}",
                points.len()
            ),
        ));
    }
    let Some(proto) = &inst_geom.mesh else {
        return Ok(GeometryData::default());
    };
    let mut point_attrs: BTreeMap<String, Vec<FieldValue>> = BTreeMap::new();
    for (idx, pt) in points.iter().enumerate() {
        for (k, v) in &pt.attrs {
            point_attrs
                .entry(k.clone())
                .or_insert_with(|| vec![FieldValue::Float(0.0); points.len()])[idx] = v.clone();
        }
    }
    let mut instances = Vec::with_capacity(points.len());
    for (idx, pt) in points.iter().enumerate() {
        let ctx = ElementCtx {
            index: idx,
            position: pt.position,
            normal: pt.normal,
            attrs: &point_attrs,
        };
        if sel.eval(&ctx)?.as_bool() {
            let r = rot.eval(&ctx)?.as_vec3();
            let s = scale.eval(&ctx)?.as_vec3();
            instances.push(InstanceData {
                prototype: 0,
                transform: compose_trs(pt.position, r, s),
                attrs: pt.attrs.clone(),
            });
        }
    }
    Ok(GeometryData {
        mesh: None,
        points: Vec::new(),
        prototypes: vec![proto.clone()],
        instances,
    })
}

fn build_point_attr_map(points: &[PointData]) -> BTreeMap<String, Vec<FieldValue>> {
    let mut map: BTreeMap<String, Vec<FieldValue>> = BTreeMap::new();
    for (idx, pt) in points.iter().enumerate() {
        for (k, v) in &pt.attrs {
            map.entry(k.clone())
                .or_insert_with(|| vec![FieldValue::Float(0.0); points.len()])[idx] = v.clone();
        }
    }
    map
}

fn build_instance_attr_map(instances: &[InstanceData]) -> BTreeMap<String, Vec<FieldValue>> {
    let mut map: BTreeMap<String, Vec<FieldValue>> = BTreeMap::new();
    for (idx, inst) in instances.iter().enumerate() {
        for (k, v) in &inst.attrs {
            map.entry(k.clone())
                .or_insert_with(|| vec![FieldValue::Float(0.0); instances.len()])[idx] = v.clone();
        }
    }
    map
}

fn store_named_attribute(
    g: &mut GeometryData,
    name: &str,
    domain_s: &str,
    data_type_s: &str,
    val_expr: &FieldExpr,
) -> Result<()> {
    if name.is_empty() {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "/inputs/name",
            "store_named_attribute name cannot be empty",
        ));
    }
    let attr_ty = match data_type_s {
        "float" => AttributeType::F64,
        "int" => AttributeType::I64,
        "bool" => AttributeType::Bool,
        "vec3" => AttributeType::Vec3,
        other => {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                "/inputs/data_type",
                format!("unsupported attribute data_type {other:?}"),
            ));
        }
    };
    if domain_s == "point" {
        let point_attrs = build_point_attr_map(&g.points);
        for idx in 0..g.points.len() {
            let ctx = ElementCtx {
                index: idx,
                position: g.points[idx].position,
                normal: g.points[idx].normal,
                attrs: &point_attrs,
            };
            let v = val_expr.eval(&ctx)?;
            g.points[idx].attrs.insert(name.to_owned(), v);
        }
        return Ok(());
    }
    let domain = match domain_s {
        "vertex" => Domain::Vertex,
        "face" => Domain::Face,
        other => {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                "/inputs/domain",
                format!("unsupported attribute domain {other:?}"),
            ));
        }
    };
    if let Some(mesh) = &mut g.mesh {
        let existing = mesh.layers().iter().find(|l| l.name == name).cloned();
        if existing.is_none() {
            mesh.add_layer(name, domain, attr_ty).map_err(mesh_err)?;
        }
        let attrs = mesh_attr_map(mesh, domain);
        match domain {
            Domain::Vertex => {
                let norms = vertex_normals(mesh);
                let verts: Vec<_> = mesh.vertices().collect();
                for (idx, v) in verts.into_iter().enumerate() {
                    let ctx = ElementCtx {
                        index: idx,
                        position: mesh.position(v),
                        normal: norms[v.index()],
                        attrs: &attrs,
                    };
                    let av = field_to_attr(val_expr.eval(&ctx)?, attr_ty);
                    mesh.set_value(name, v, av).map_err(mesh_err)?;
                }
            }
            Domain::Face => {
                let faces: Vec<_> = mesh.faces().collect();
                for (idx, f) in faces.into_iter().enumerate() {
                    let mut csum = [0.0; 3];
                    let mut cn = 0_usize;
                    for c in mesh.face_corners(f) {
                        csum = add3(csum, mesh.position(mesh.corner_vertex(c)));
                        cn += 1;
                    }
                    let center = if cn > 0 {
                        [
                            csum[0] / cn as f64,
                            csum[1] / cn as f64,
                            csum[2] / cn as f64,
                        ]
                    } else {
                        [0.0; 3]
                    };
                    let ctx = ElementCtx {
                        index: idx,
                        position: center,
                        normal: face_normal_unit(mesh, f).unwrap_or([0.0, 0.0, 1.0]),
                        attrs: &attrs,
                    };
                    let av = field_to_attr(val_expr.eval(&ctx)?, attr_ty);
                    mesh.set_value(name, f, av).map_err(mesh_err)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn field_to_attr(v: FieldValue, ty: AttributeType) -> Attr {
    match ty {
        AttributeType::Bool => Attr::Bool(v.as_bool()),
        AttributeType::I64 => Attr::I64(v.as_i64()),
        AttributeType::F64 => Attr::F64(v.as_f64()),
        AttributeType::Vec3 => Attr::Vec3(v.as_vec3()),
        AttributeType::Vec2 => {
            let v3 = v.as_vec3();
            Attr::Vec2([v3[0], v3[1]])
        }
        AttributeType::Vec4 => {
            let v3 = v.as_vec3();
            Attr::Vec4([v3[0], v3[1], v3[2], 1.0])
        }
        AttributeType::String => Attr::String(v.as_str().to_owned()),
    }
}

fn run_repeat(
    base: &GeometryData,
    iterations: usize,
    translation: [f64; 3],
    rotation: [f64; 3],
    scale: [f64; 3],
    mode: &str,
) -> Result<GeometryData> {
    if iterations == 0 {
        return Ok(base.clone());
    }
    let step = compose_trs(translation, rotation, scale);
    match mode {
        "transform" => {
            let mut cur = base.clone();
            for _ in 0..iterations {
                transform_geometry(&mut cur, step)?;
            }
            Ok(cur)
        }
        "array" => {
            let iters = iterations as u64;
            let base_faces = base.total_faces();
            let est_faces = base_faces.saturating_mul(iters);
            if est_faces > MAX_FACES {
                return Err(Error::new(
                    Code::ProceduralLimitExceeded,
                    "",
                    format!("repeat array output ({est_faces} faces) exceeds limit {MAX_FACES}"),
                ));
            }
            let est_points = (base.points.len() as u64).saturating_mul(iters);
            if est_points > MAX_INSTANCES {
                return Err(Error::new(
                    Code::ProceduralLimitExceeded,
                    "",
                    format!(
                        "repeat array output ({est_points} points) exceeds limit {MAX_INSTANCES}"
                    ),
                ));
            }
            let est_instances = (base.instances.len() as u64).saturating_mul(iters);
            if est_instances > MAX_INSTANCES {
                return Err(Error::new(
                    Code::ProceduralLimitExceeded,
                    "",
                    format!(
                        "repeat array output ({est_instances} instances) exceeds limit {MAX_INSTANCES}"
                    ),
                ));
            }
            let est_verts = base
                .mesh
                .as_ref()
                .map_or(0_u64, |m| m.count(Domain::Vertex) as u64)
                .saturating_mul(iters);
            if est_verts > MAX_VERTICES as u64 {
                return Err(Error::new(
                    Code::ProceduralLimitExceeded,
                    "",
                    format!(
                        "repeat array output ({est_verts} vertices) exceeds limit {MAX_VERTICES}"
                    ),
                ));
            }
            let mut parts = Vec::with_capacity(iterations);
            let mut cur = base.clone();
            for _ in 0..iterations {
                parts.push(cur.clone());
                transform_geometry(&mut cur, step)?;
            }
            join_geometries(&parts)
        }
        "subdivide" => {
            let mut cur = base.clone();
            for _ in 0..iterations {
                if let Some(mesh) = cur.mesh.take() {
                    cur.mesh = Some(subdivide_all_faces(&mesh, 1)?);
                }
            }
            Ok(cur)
        }
        "extrude" => {
            let mut cur = base.clone();
            let dist = norm3(translation).max(0.1);
            for _ in 0..iterations {
                if let Some(mesh) = cur.mesh.take() {
                    cur.mesh = Some(extrude_all_faces(&mesh, dist)?);
                }
            }
            Ok(cur)
        }
        other => Err(Error::new(
            Code::ProceduralInvalidGraph,
            "/inputs/mode",
            format!("unknown repeat mode {other:?}"),
        )),
    }
}
