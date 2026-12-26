//! Pure CPU evaluator for validated material node graphs using `libm` for determinism.
use formora_core::error::{Code, Error};
use formora_core::material_graph::{
    GraphFunction, GraphNode, MaterialDef, MaterialGraph, ParamValue, ResolvedMaterial, ValueType,
    separate_channel_index, unify_splat,
};
use formora_core::scene::Material;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Geometric surface context supplied to CPU material evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvalContext {
    pub uv: [f64; 2],
    pub position: [f64; 3],
    pub normal: [f64; 3],
    pub vertex_color: [f64; 4],
}

impl Default for EvalContext {
    fn default() -> Self {
        Self {
            uv: [0.0, 0.0],
            position: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            vertex_color: [1.0, 1.0, 1.0, 1.0],
        }
    }
}

/// Evaluated values for all 11 layered PBR material output channels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluatedMaterial {
    pub base_color: [f64; 3],
    pub metallic: f64,
    pub roughness: f64,
    pub ior: f64,
    pub normal: [f64; 3],
    pub emission: [f64; 3],
    pub opacity: f64,
    pub coat: f64,
    pub coat_roughness: f64,
    pub sheen: f64,
    pub transmission: f64,
}

#[derive(Debug, Clone, Copy)]
struct DynVal {
    ty: ValueType,
    data: [f64; 4],
}

impl DynVal {
    fn scalar(x: f64) -> Self {
        Self {
            ty: ValueType::Float,
            data: [x, x, x, x],
        }
    }

    fn from_param(p: &ParamValue) -> Self {
        match *p {
            ParamValue::Float(x) => Self::scalar(x),
            ParamValue::Vec2([x, y]) => Self {
                ty: ValueType::Vec2,
                data: [x, y, 0.0, 0.0],
            },
            ParamValue::Vec3([x, y, z]) => Self {
                ty: ValueType::Vec3,
                data: [x, y, z, 0.0],
            },
            ParamValue::Vec4(v) => Self {
                ty: ValueType::Vec4,
                data: v,
            },
        }
    }

    fn splat_to(self, target: ValueType) -> Self {
        if self.ty == ValueType::Float && target != ValueType::Float {
            let x = self.data[0];
            let mut data = [0.0; 4];
            for item in data.iter_mut().take(target.dims()) {
                *item = x;
            }
            Self { ty: target, data }
        } else {
            self
        }
    }

    fn as_f64(self) -> f64 {
        self.data[0]
    }

    fn as_vec3(self) -> [f64; 3] {
        if self.ty == ValueType::Float {
            [self.data[0], self.data[0], self.data[0]]
        } else {
            [self.data[0], self.data[1], self.data[2]]
        }
    }
}

/// Safe division matching WGSL helper `mg_div`.
#[inline]
pub fn safe_div(a: f64, b: f64) -> f64 {
    let denom = if b.abs() < 1e-6 {
        if b < 0.0 { -1e-6 } else { 1e-6 }
    } else {
        b
    };
    a / denom
}

/// Safe power matching WGSL helper `mg_pow` (clamps base >= 1e-6, uses `libm::pow`).
#[inline]
pub fn safe_pow(base: f64, exp: f64) -> f64 {
    libm::pow(base.max(1e-6), exp)
}

/// Replace non-finite values with `0.0` so CPU evaluation never emits JSON `null`.
#[inline]
fn sanitize_f64(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

/// Safe normalize matching WGSL helper `mg_normalize` (uses `libm::sqrt`).
#[inline]
fn safe_normalize_array(data: [f64; 4], dims: usize) -> [f64; 4] {
    let mut cleaned = [0.0; 4];
    let mut len_sq = 0.0;
    for (dst, &src) in cleaned.iter_mut().zip(data.iter()).take(dims) {
        let c = sanitize_f64(src);
        *dst = c;
        len_sq += c * c;
    }
    if !len_sq.is_finite() || len_sq <= 1e-12 {
        return if dims == 3 {
            [0.0, 0.0, 1.0, 0.0]
        } else {
            let mut out = [0.0; 4];
            out[0] = 1.0;
            out
        };
    }
    let inv = 1.0 / libm::sqrt(len_sq);
    let mut out = [0.0; 4];
    for (dst, &src) in out.iter_mut().zip(cleaned.iter()).take(dims) {
        *dst = sanitize_f64(src * inv);
    }
    out
}

/// Safe Schlick Fresnel matching WGSL helper `mg_fresnel`.
#[inline]
pub fn schlick_fresnel_ior(n: [f64; 3], v: [f64; 3], ior: f64) -> f64 {
    let n_u = safe_normalize_array([n[0], n[1], n[2], 0.0], 3);
    let v_u = safe_normalize_array([v[0], v[1], v[2], 0.0], 3);
    let ndotv = (n_u[0] * v_u[0] + n_u[1] * v_u[1] + n_u[2] * v_u[2]).clamp(0.0, 1.0);
    let eta = ior.max(1.0);
    let r = (eta - 1.0) / (eta + 1.0);
    let f0 = r * r;
    f0 + (1.0 - f0) * libm::pow((1.0 - ndotv).clamp(0.0, 1.0), 5.0)
}

/// Resolve and evaluate a material by ID at `ctx` with no scene texture bindings.
pub fn evaluate_material(
    materials: &BTreeMap<String, Material>,
    graphs: &BTreeMap<String, MaterialDef>,
    id: &str,
    ctx: &EvalContext,
) -> Result<EvaluatedMaterial, Error> {
    let empty_textures = BTreeMap::new();
    evaluate_material_with_textures(materials, graphs, &empty_textures, id, ctx)
}

/// Resolve and evaluate a material by ID at `ctx`, sampling referenced `scene.textures`.
pub fn evaluate_material_with_textures(
    materials: &BTreeMap<String, Material>,
    graphs: &BTreeMap<String, MaterialDef>,
    textures: &BTreeMap<String, formora_core::texture::TextureAsset>,
    id: &str,
    ctx: &EvalContext,
) -> Result<EvaluatedMaterial, Error> {
    let resolved = formora_core::material_graph::resolve_material(materials, graphs, id)?;
    evaluate_graph_with_textures(&resolved, textures, ctx)
}

/// Evaluate an already-resolved material graph on the CPU with no scene texture bindings.
pub fn evaluate_graph(
    resolved: &ResolvedMaterial,
    ctx: &EvalContext,
) -> Result<EvaluatedMaterial, Error> {
    let empty_textures = BTreeMap::new();
    evaluate_graph_with_textures(resolved, &empty_textures, ctx)
}

/// Evaluate an already-resolved material graph on the CPU with scene texture bindings.
pub fn evaluate_graph_with_textures(
    resolved: &ResolvedMaterial,
    textures: &BTreeMap<String, formora_core::texture::TextureAsset>,
    ctx: &EvalContext,
) -> Result<EvaluatedMaterial, Error> {
    let empty_args = BTreeMap::new();
    let root_vals = eval_scope(
        &resolved.graph,
        &resolved.graph.nodes,
        &resolved.validated.root.order,
        &empty_args,
        &resolved.validated,
        &resolved.params,
        textures,
        ctx,
    )?;

    let get_opt = |id: &Option<String>| -> Option<DynVal> {
        id.as_ref().and_then(|nid| root_vals.get(nid).copied())
    };

    let base_color = get_opt(&resolved.graph.outputs.base_color)
        .map_or([0.5, 0.5, 0.5], DynVal::as_vec3)
        .map(sanitize_f64);
    let metallic =
        sanitize_f64(get_opt(&resolved.graph.outputs.metallic).map_or(0.0, DynVal::as_f64))
            .clamp(0.0, 1.0);
    let roughness =
        sanitize_f64(get_opt(&resolved.graph.outputs.roughness).map_or(0.5, DynVal::as_f64))
            .clamp(0.0, 1.0);
    let ior =
        sanitize_f64(get_opt(&resolved.graph.outputs.ior).map_or(1.5, DynVal::as_f64)).max(1.0);
    let normal_raw = get_opt(&resolved.graph.outputs.normal)
        .map_or(ctx.normal, DynVal::as_vec3)
        .map(sanitize_f64);
    let n_arr = safe_normalize_array([normal_raw[0], normal_raw[1], normal_raw[2], 0.0], 3);
    let emission = get_opt(&resolved.graph.outputs.emission)
        .map_or([0.0, 0.0, 0.0], DynVal::as_vec3)
        .map(sanitize_f64);
    let opacity =
        sanitize_f64(get_opt(&resolved.graph.outputs.opacity).map_or(1.0, DynVal::as_f64))
            .clamp(0.0, 1.0);
    let coat = sanitize_f64(get_opt(&resolved.graph.outputs.coat).map_or(0.0, DynVal::as_f64))
        .clamp(0.0, 1.0);
    let coat_roughness =
        sanitize_f64(get_opt(&resolved.graph.outputs.coat_roughness).map_or(0.04, DynVal::as_f64))
            .clamp(0.0, 1.0);
    let sheen = sanitize_f64(get_opt(&resolved.graph.outputs.sheen).map_or(0.0, DynVal::as_f64))
        .clamp(0.0, 1.0);
    let transmission =
        sanitize_f64(get_opt(&resolved.graph.outputs.transmission).map_or(0.0, DynVal::as_f64))
            .clamp(0.0, 1.0);

    Ok(EvaluatedMaterial {
        base_color,
        metallic,
        roughness,
        ior,
        normal: [n_arr[0], n_arr[1], n_arr[2]],
        emission,
        opacity,
        coat,
        coat_roughness,
        sheen,
        transmission,
    })
}

#[allow(clippy::too_many_arguments)]
fn eval_scope(
    graph: &MaterialGraph,
    nodes: &BTreeMap<String, GraphNode>,
    order: &[String],
    fn_args: &BTreeMap<String, DynVal>,
    validated: &formora_core::material_graph::ValidatedGraph,
    params: &BTreeMap<String, ParamValue>,
    textures: &BTreeMap<String, formora_core::texture::TextureAsset>,
    ctx: &EvalContext,
) -> Result<BTreeMap<String, DynVal>, Error> {
    let mut vals: BTreeMap<String, DynVal> = BTreeMap::new();
    let get_input =
        |vals: &BTreeMap<String, DynVal>, node: &GraphNode, slot: &str| -> Result<DynVal, Error> {
            let target = node.inputs.get(slot).ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    format!("/inputs/{slot}"),
                    format!("missing input \"{slot}\""),
                )
            })?;
            if let Some(arg) = target.strip_prefix("arg:") {
                fn_args.get(arg).copied().ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("/inputs/{slot}"),
                        format!("missing function arg \"{arg}\""),
                    )
                })
            } else {
                vals.get(target).copied().ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("/inputs/{slot}"),
                        format!("missing node \"{target}\""),
                    )
                })
            }
        };

    for id in order {
        let node = &nodes[id];
        let val = match node.node_type.as_str() {
            "constant" => {
                let raw = node.params.get("value").ok_or_else(|| {
                    Error::new(Code::MaterialMissingInput, id, "missing constant value")
                })?;
                DynVal::from_param(&ParamValue::from_json(raw, id)?)
            }
            "param" => {
                let name = node
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(Code::MaterialMissingInput, id, "missing param name")
                    })?;
                let pval = params.get(name).ok_or_else(|| {
                    Error::new(Code::MaterialUnknownParameter, id, "missing param value")
                })?;
                DynVal::from_param(pval)
            }
            "uv" => DynVal {
                ty: ValueType::Vec2,
                data: [ctx.uv[0], ctx.uv[1], 0.0, 0.0],
            },
            "position" => DynVal {
                ty: ValueType::Vec3,
                data: [ctx.position[0], ctx.position[1], ctx.position[2], 0.0],
            },
            "normal" => DynVal {
                ty: ValueType::Vec3,
                data: [ctx.normal[0], ctx.normal[1], ctx.normal[2], 0.0],
            },
            "vertex_color" => DynVal {
                ty: ValueType::Vec4,
                data: ctx.vertex_color,
            },
            "add" | "sub" | "mul" | "div" | "pow" => {
                let (s0, s1) = if node.node_type == "pow" {
                    ("base", "exp")
                } else {
                    ("a", "b")
                };
                let a = get_input(&vals, node, s0)?;
                let b = get_input(&vals, node, s1)?;
                let ty = unify_splat(a.ty, b.ty).ok_or_else(|| {
                    Error::new(Code::MaterialTypeMismatch, id, "incompatible binary types")
                })?;
                let a = a.splat_to(ty);
                let b = b.splat_to(ty);
                let mut data = [0.0; 4];
                for (i, slot) in data.iter_mut().enumerate().take(ty.dims()) {
                    *slot = match node.node_type.as_str() {
                        "add" => a.data[i] + b.data[i],
                        "sub" => a.data[i] - b.data[i],
                        "mul" => a.data[i] * b.data[i],
                        "div" => safe_div(a.data[i], b.data[i]),
                        "pow" => safe_pow(a.data[i], b.data[i]),
                        _ => unreachable!(),
                    };
                }
                DynVal { ty, data }
            }
            "mix" => {
                let a = get_input(&vals, node, "a")?;
                let b = get_input(&vals, node, "b")?;
                let t = get_input(&vals, node, "t")?;
                let ab = unify_splat(a.ty, b.ty).ok_or_else(|| {
                    Error::new(Code::MaterialTypeMismatch, id, "mix type mismatch")
                })?;
                let ty = unify_splat(ab, t.ty)
                    .ok_or_else(|| Error::new(Code::MaterialTypeMismatch, id, "mix t mismatch"))?;
                let a = a.splat_to(ty);
                let b = b.splat_to(ty);
                let t = t.splat_to(ty);
                let mut data = [0.0; 4];
                for (i, slot) in data.iter_mut().enumerate().take(ty.dims()) {
                    *slot = a.data[i] * (1.0 - t.data[i]) + b.data[i] * t.data[i];
                }
                DynVal { ty, data }
            }
            "clamp" => {
                let v = get_input(&vals, node, "value")?;
                let lo = get_input(&vals, node, "min")?;
                let hi = get_input(&vals, node, "max")?;
                let r0 = unify_splat(v.ty, lo.ty).ok_or_else(|| {
                    Error::new(Code::MaterialTypeMismatch, id, "clamp type mismatch")
                })?;
                let ty = unify_splat(r0, hi.ty).ok_or_else(|| {
                    Error::new(Code::MaterialTypeMismatch, id, "clamp type mismatch")
                })?;
                let v = v.splat_to(ty);
                let lo = lo.splat_to(ty);
                let hi = hi.splat_to(ty);
                let mut data = [0.0; 4];
                for (i, slot) in data.iter_mut().enumerate().take(ty.dims()) {
                    let upper = lo.data[i].max(hi.data[i]);
                    *slot = v.data[i].clamp(lo.data[i], upper);
                }
                DynVal { ty, data }
            }
            "dot" => {
                let a = get_input(&vals, node, "a")?;
                let b = get_input(&vals, node, "b")?;
                let ty = unify_splat(a.ty, b.ty).ok_or_else(|| {
                    Error::new(Code::MaterialTypeMismatch, id, "dot type mismatch")
                })?;
                let a = a.splat_to(ty);
                let b = b.splat_to(ty);
                let mut sum = 0.0;
                for i in 0..ty.dims() {
                    sum += a.data[i] * b.data[i];
                }
                DynVal::scalar(sum)
            }
            "normalize" => {
                let v = get_input(&vals, node, "value")?;
                let data = safe_normalize_array(v.data, v.ty.dims());
                DynVal { ty: v.ty, data }
            }
            "separate" => {
                let v = get_input(&vals, node, "value")?;
                let ch = node
                    .params
                    .get("channel")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::new(Code::MaterialMissingInput, id, "missing channel"))?;
                let idx = separate_channel_index(ch)
                    .ok_or_else(|| Error::new(Code::InputInvalid, id, "invalid channel"))?;
                DynVal::scalar(v.data[idx])
            }
            "combine" => {
                let x = get_input(&vals, node, "x")?.as_f64();
                let y = get_input(&vals, node, "y")?.as_f64();
                match (node.inputs.contains_key("z"), node.inputs.contains_key("w")) {
                    (false, false) => DynVal {
                        ty: ValueType::Vec2,
                        data: [x, y, 0.0, 0.0],
                    },
                    (true, false) => {
                        let z = get_input(&vals, node, "z")?.as_f64();
                        DynVal {
                            ty: ValueType::Vec3,
                            data: [x, y, z, 0.0],
                        }
                    }
                    (true, true) => {
                        let z = get_input(&vals, node, "z")?.as_f64();
                        let w = get_input(&vals, node, "w")?.as_f64();
                        DynVal {
                            ty: ValueType::Vec4,
                            data: [x, y, z, w],
                        }
                    }
                    (false, true) => {
                        return Err(Error::new(Code::MaterialMissingInput, id, "missing z"));
                    }
                }
            }
            "fresnel" => {
                let n = get_input(&vals, node, "normal")?.as_vec3();
                let v = get_input(&vals, node, "view")?.as_vec3();
                let ior = get_input(&vals, node, "ior")?.as_f64();
                DynVal::scalar(schlick_fresnel_ior(n, v, ior))
            }
            "texture" => {
                let uv = if node.inputs.contains_key("uv") {
                    let v = get_input(&vals, node, "uv")?;
                    [v.data[0], v.data[1]]
                } else {
                    ctx.uv
                };
                let tex_id = node
                    .params
                    .get("texture")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("/nodes/{id}/params/texture"),
                            "texture node requires string parameter \"texture\"",
                        )
                    })?;
                let asset = textures.get(tex_id).ok_or_else(|| {
                    Error::new(
                        Code::TextureNotFound,
                        format!("/nodes/{id}/params/texture"),
                        format!("texture \"{tex_id}\" does not exist"),
                    )
                })?;
                let tiles = crate::texture::decode_texture_tiles(
                    asset,
                    &format!("/nodes/{id}/params/texture"),
                )?;
                let (_, rgba) = crate::texture::sample::sample_udim(
                    &tiles,
                    uv,
                    0,
                    None,
                    asset.filter,
                    asset.wrap,
                );
                DynVal {
                    ty: ValueType::Vec4,
                    data: rgba,
                }
            }
            "noise" | "fbm" | "voronoi" | "checker" | "gradient" => {
                let uv = if node.inputs.contains_key("uv") {
                    let v = get_input(&vals, node, "uv")?;
                    [v.data[0], v.data[1]]
                } else {
                    ctx.uv
                };
                let default_scale = if node.node_type == "gradient" {
                    1.0
                } else {
                    4.0
                };
                let scale = node
                    .params
                    .get("scale")
                    .and_then(Value::as_f64)
                    .unwrap_or(default_scale);
                let seed = node.params.get("seed").and_then(Value::as_u64).unwrap_or(0);
                let octaves = node
                    .params
                    .get("octaves")
                    .and_then(Value::as_u64)
                    .unwrap_or(4) as u32;
                let lacunarity = node
                    .params
                    .get("lacunarity")
                    .and_then(Value::as_f64)
                    .unwrap_or(2.0);
                let gain = node
                    .params
                    .get("gain")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.5);
                let read_color = |key: &str, default: [f64; 4]| -> [f64; 4] {
                    node.params
                        .get(key)
                        .and_then(|v| ParamValue::from_json(v, key).ok())
                        .map(|p| match p {
                            ParamValue::Float(x) => [x, x, x, 1.0],
                            ParamValue::Vec2([x, y]) => [x, y, 0.0, 1.0],
                            ParamValue::Vec3([x, y, z]) => [x, y, z, 1.0],
                            ParamValue::Vec4(c) => c,
                        })
                        .unwrap_or(default)
                };
                let color_a = read_color("color_a", [0.0, 0.0, 0.0, 1.0]);
                let color_b = read_color("color_b", [1.0, 1.0, 1.0, 1.0]);
                match node.node_type.as_str() {
                    "noise" => DynVal::scalar(crate::texture::procedural::noise2(uv, scale, seed)),
                    "fbm" => DynVal::scalar(crate::texture::procedural::fbm2(
                        uv, scale, octaves, lacunarity, gain, seed,
                    )),
                    "voronoi" => {
                        DynVal::scalar(crate::texture::procedural::voronoi2(uv, scale, seed))
                    }
                    "checker" => {
                        let t = crate::texture::procedural::checker2(uv, scale);
                        DynVal {
                            ty: ValueType::Vec4,
                            data: [
                                color_a[0] + (color_b[0] - color_a[0]) * t,
                                color_a[1] + (color_b[1] - color_a[1]) * t,
                                color_a[2] + (color_b[2] - color_a[2]) * t,
                                color_a[3] + (color_b[3] - color_a[3]) * t,
                            ],
                        }
                    }
                    _ => {
                        let t = crate::texture::procedural::gradient2(uv, scale);
                        DynVal {
                            ty: ValueType::Vec4,
                            data: [
                                color_a[0] + (color_b[0] - color_a[0]) * t,
                                color_a[1] + (color_b[1] - color_a[1]) * t,
                                color_a[2] + (color_b[2] - color_a[2]) * t,
                                color_a[3] + (color_b[3] - color_a[3]) * t,
                            ],
                        }
                    }
                }
            }
            "call" => {
                let target = node
                    .params
                    .get("function")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(Code::MaterialMissingInput, id, "missing function name")
                    })?;
                let func: &GraphFunction = &graph.functions[target];
                let mut call_args = BTreeMap::new();
                for (arg_name, &expected_ty) in &func.inputs {
                    let arg_val = get_input(&vals, node, arg_name)?.splat_to(expected_ty);
                    call_args.insert(arg_name.clone(), arg_val);
                }
                let fn_vals = eval_scope(
                    graph,
                    &func.nodes,
                    &validated.functions[target].order,
                    &call_args,
                    validated,
                    params,
                    textures,
                    ctx,
                )?;
                if let Some(arg) = func.output.strip_prefix("arg:") {
                    call_args[arg]
                } else {
                    fn_vals[&func.output]
                }
            }
            other => {
                return Err(Error::new(
                    Code::MaterialUnknownNode,
                    id,
                    format!("unknown node type \"{other}\""),
                ));
            }
        };
        vals.insert(
            id.clone(),
            DynVal {
                ty: val.ty,
                data: val.data.map(sanitize_f64),
            },
        );
    }
    Ok(vals)
}
