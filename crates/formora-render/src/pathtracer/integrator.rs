//! Deterministic CPU path tracer integrator with NEE, MIS (Power Heuristic), VNDF GGX sampling,
//! Russian roulette, non-finite sample rejection, and wall-clock time-limit cancellation.
use crate::cpu_raster::{MAX_RENDER_TRIANGLES, RenderCamera};
use crate::exr_io::{ExrAovs, LinearImage};
use crate::lighting::direct::{orthonormal_basis, range_window, safe_normalize, smoothstep};
use crate::lighting::ibl::{EnvironmentCdf, EnvironmentMap};
use crate::material_graph::{BrdfParams, EvalContext, LayeredBrdf, brdf, evaluate_material};
use crate::pathtracer::bvh::Bvh;
use crate::pathtracer::rng::PathRng;
use formora_core::error::{Code, Error};
use formora_core::evaluated::EvaluatedScene;
use formora_core::lighting::{
    AreaShape, EnvironmentDef, LEGACY_INTENSITY_TO_WATTS, LightDef, LightKind,
};
use formora_core::material_graph::{GraphNode, MaterialDef};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Geometry, Material};
use formora_mesh::surfaces::Surfaces;
use glam::{DVec3, DVec4};
use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const MAX_SPP: u32 = 65_536;
pub const MAX_BOUNCES: u32 = 64;
pub const MAX_THREADS: u32 = 256;
const MIN_ALPHA: f64 = 0.002;
const RR_START_DEPTH: u32 = 3;

/// Validated path tracer configuration.
#[derive(Debug, Clone, Copy)]
pub struct PathRenderSettings {
    pub spp: u32,
    pub max_bounces: u32,
    pub seed: u64,
    pub threads: u32,
    pub clamp_indirect: Option<f64>,
    pub time_limit: Option<f64>,
}

impl Default for PathRenderSettings {
    fn default() -> Self {
        Self {
            spp: 128,
            max_bounces: 8,
            seed: 0,
            threads: 1,
            clamp_indirect: None,
            time_limit: None,
        }
    }
}

impl PathRenderSettings {
    pub fn validate(&self) -> Result<()> {
        if !(1..=MAX_SPP).contains(&self.spp) {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/spp",
                format!("spp must be in 1..={MAX_SPP}, got {}", self.spp),
            ));
        }
        if self.max_bounces > MAX_BOUNCES {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/max_bounces",
                format!(
                    "max_bounces must be in 0..={MAX_BOUNCES}, got {}",
                    self.max_bounces
                ),
            ));
        }
        if !(1..=MAX_THREADS).contains(&self.threads) {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/threads",
                format!("threads must be in 1..={MAX_THREADS}, got {}", self.threads),
            ));
        }
        if let Some(c) = self.clamp_indirect {
            if !c.is_finite() || c < 0.0 {
                return Err(Error::new(
                    Code::RenderInvalidSetting,
                    "/clamp_indirect",
                    format!("clamp_indirect must be finite and >= 0, got {c}"),
                ));
            }
        }
        if let Some(t) = self.time_limit {
            if !t.is_finite() || t <= 0.0 {
                return Err(Error::new(
                    Code::RenderInvalidSetting,
                    "/time_limit",
                    format!("time_limit must be finite and > 0, got {t}"),
                ));
            }
        }
        Ok(())
    }
}

/// Output buffers produced by [`render_path`].
#[derive(Debug, Clone)]
pub struct PathRenderOutput {
    pub image: LinearImage,
    pub aovs: ExrAovs,
    /// Linear camera-space depth in metres (`+Inf` background).
    pub depth: Vec<f32>,
    /// World-space hit position (`(0, 0, 0)` background).
    pub position: Vec<[f32; 3]>,
    /// 1-based object index (`0` background).
    pub object_id: Vec<u32>,
    /// Direct radiance component (linear Rec.709).
    pub direct: Vec<[f32; 3]>,
    /// Indirect radiance component (linear Rec.709).
    pub indirect: Vec<[f32; 3]>,
    /// Primary-hit emitted radiance component (linear Rec.709).
    pub emission: Vec<[f32; 3]>,
    /// Deterministic map from `"1"`, `"2"`, ... to `EvaluatedScene` element ID.
    pub object_ids: BTreeMap<String, String>,
    pub discarded_samples: u64,
}

#[derive(Debug, Clone)]
struct SurfaceMaterial {
    params: BrdfParams,
    emission: [f64; 3],
    /// `true` when the surface should evaluate pure Lambertian `base_color / PI`
    /// (legacy material with `metallic == 0`, or explicit graph with `ior == 1.0` and no metal/coat/sheen).
    pure_lambert: bool,
    /// Optional material graph ID when the graph depends on per-hit context (`uv`/`position`/`normal`/`vertex_color`).
    dynamic_graph_id: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct TriangleAttribs {
    normals: [DVec3; 3],
    uvs: [[f64; 2]; 3],
    colors: [[f64; 4]; 3],
    has_vertex_colors: bool,
    material_idx: Option<usize>,
    geo_normal: DVec3,
    object_id: u32,
}

enum PreparedEnvironment {
    Solid([f64; 3]),
    Map {
        map: EnvironmentMap,
        cdf: EnvironmentCdf,
    },
}

impl PreparedEnvironment {
    fn from_def(env: &EnvironmentDef, img: Option<&formora_core::image::ImageAsset>) -> Self {
        let map = crate::lighting::build_environment_map(env, img);
        if env.texture.is_none() || img.is_none() {
            let color = env.color.unwrap_or([1.0, 1.0, 1.0]);
            let s = env.strength.max(0.0);
            Self::Solid([color[0] * s, color[1] * s, color[2] * s])
        } else {
            let cdf = map.build_luminance_cdf(64, 32);
            Self::Map { map, cdf }
        }
    }

    #[inline]
    fn sample(&self, u1: f64, u2: f64) -> (DVec3, f64, [f64; 3]) {
        match self {
            Self::Solid(rad) => {
                // Exact uniform sphere sampling (solid-angle PDF = 1 / (4 * PI)).
                let z = 1.0 - 2.0 * u1;
                let r = libm::sqrt((1.0 - z * z).max(0.0));
                let phi = 2.0 * PI * u2;
                let dir = DVec3::new(r * libm::cos(phi), r * libm::sin(phi), z);
                (dir, 1.0 / (4.0 * PI), *rad)
            }
            Self::Map { cdf, .. } => cdf.sample(u1, u2),
        }
    }

    #[inline]
    fn eval(&self, dir: DVec3) -> [f64; 3] {
        match self {
            Self::Solid(rad) => *rad,
            Self::Map { map, .. } => map.sample_direction(dir),
        }
    }

    #[inline]
    fn pdf(&self, dir: DVec3) -> f64 {
        match self {
            Self::Solid(_) => 1.0 / (4.0 * PI),
            Self::Map { cdf, .. } => cdf.pdf(dir),
        }
    }
}

/// Prepared scene data ready for multi-threaded read-only path tracing.
pub struct PathTracerScene {
    positions: Vec<[DVec3; 3]>,
    attribs: Vec<TriangleAttribs>,
    bvh: Bvh,
    materials: Vec<SurfaceMaterial>,
    raw_materials: BTreeMap<String, Material>,
    raw_graphs: BTreeMap<String, MaterialDef>,
    lights: Vec<LightDef>,
    env: Option<PreparedEnvironment>,
    object_ids: BTreeMap<String, String>,
}

fn graph_is_dynamic(
    m_id: &str,
    materials: &BTreeMap<String, Material>,
    graphs: &BTreeMap<String, MaterialDef>,
) -> bool {
    let nodes_have_ctx = |nodes: &BTreeMap<String, GraphNode>| {
        nodes.values().any(|n| {
            matches!(
                n.node_type.as_str(),
                "uv" | "position" | "normal" | "vertex_color"
            )
        })
    };
    let Ok(resolved) = formora_core::material_graph::resolve_material(materials, graphs, m_id)
    else {
        return false;
    };
    nodes_have_ctx(&resolved.graph.nodes)
        || resolved
            .graph
            .functions
            .values()
            .any(|f| nodes_have_ctx(&f.nodes))
}

fn classify_pure_lambert(p: &BrdfParams) -> bool {
    p.metallic <= 1e-9 && p.ior <= 1.0 + 1e-9 && p.coat <= 1e-9 && p.sheen <= 1e-9
}

impl PathTracerScene {
    /// Extract geometry, materials, lights, and environment from an [`EvaluatedScene`]
    /// and construct the SAH BVH.
    pub fn from_evaluated(evaluated: &EvaluatedScene) -> Result<Self> {
        let mesh_scene = crate::scene::Scene {
            materials: evaluated.materials.clone(),
            mesh_assets: evaluated
                .meshes
                .iter()
                .map(|(id, m)| (id.clone(), m.mesh.clone()))
                .collect(),
            ..crate::scene::Scene::default()
        };

        for element in evaluated.elements.values() {
            if !element.visible {
                continue;
            }
            if let EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } = &element.content
            {
                mesh_scene.mesh(id)?;
            }
        }

        let mut surfaces = Surfaces::new(&mesh_scene);
        let mut total_tris = 0usize;
        for element in evaluated.elements.values() {
            if !element.visible {
                continue;
            }
            if let EntityKind::Mesh { geometry, .. } = &element.content {
                let count = surfaces
                    .triangles(geometry)
                    .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?
                    .len();
                total_tris = total_tris.saturating_add(count);
            }
        }

        if total_tris == 0 {
            return Err(Error::new(
                Code::RenderEmptyScene,
                "",
                "the scene has no visible geometry to render",
            )
            .hint("add at least one visible mesh, cube, or plane before rendering"));
        }
        if total_tris > MAX_RENDER_TRIANGLES {
            return Err(Error::new(
                Code::LimitExceeded,
                "",
                format!(
                    "the scene has {total_tris} triangles and the limit is {MAX_RENDER_TRIANGLES}"
                ),
            )
            .hint("reduce the meshes or the number of copies"));
        }

        let mut mat_map: BTreeMap<String, usize> = BTreeMap::new();
        let mut materials: Vec<SurfaceMaterial> = Vec::new();
        let mut get_mat_idx = |m_id: &str| -> usize {
            if let Some(&idx) = mat_map.get(m_id) {
                return idx;
            }
            let surf = if evaluated.material_graphs.contains_key(m_id) {
                let dynamic =
                    graph_is_dynamic(m_id, &evaluated.materials, &evaluated.material_graphs);
                let ev = evaluate_material(
                    &evaluated.materials,
                    &evaluated.material_graphs,
                    m_id,
                    &EvalContext::default(),
                );
                let (params, emission) = match ev {
                    Ok(e) => (
                        BrdfParams {
                            base_color: e.base_color,
                            metallic: e.metallic,
                            roughness: e.roughness,
                            ior: e.ior,
                            coat: e.coat,
                            coat_roughness: e.coat_roughness,
                            sheen: e.sheen,
                            transmission: e.transmission,
                        },
                        e.emission,
                    ),
                    Err(_) => (BrdfParams::default(), [0.0; 3]),
                };
                SurfaceMaterial {
                    pure_lambert: !dynamic && classify_pure_lambert(&params),
                    params,
                    emission,
                    dynamic_graph_id: dynamic.then(|| m_id.to_owned()),
                }
            } else if let Some(m) = evaluated.materials.get(m_id) {
                let params = BrdfParams {
                    base_color: [
                        m.base_color[0].clamp(0.0, 1.0),
                        m.base_color[1].clamp(0.0, 1.0),
                        m.base_color[2].clamp(0.0, 1.0),
                    ],
                    metallic: m.metallic.clamp(0.0, 1.0),
                    roughness: m.roughness.clamp(0.0, 1.0),
                    ior: 1.5,
                    coat: 0.0,
                    coat_roughness: 0.04,
                    sheen: 0.0,
                    transmission: 0.0,
                };
                // Match `lighting::render_linear_hdr` for legacy non-metallic materials.
                let pure_lambert = params.metallic <= 1e-9;
                SurfaceMaterial {
                    params,
                    emission: [0.0; 3],
                    pure_lambert,
                    dynamic_graph_id: None,
                }
            } else {
                let params = BrdfParams {
                    base_color: [0.65, 0.68, 0.72],
                    metallic: 0.0,
                    roughness: 1.0,
                    ior: 1.0,
                    ..BrdfParams::default()
                };
                SurfaceMaterial {
                    params,
                    emission: [0.0; 3],
                    pure_lambert: true,
                    dynamic_graph_id: None,
                }
            };
            let idx = materials.len();
            materials.push(surf);
            mat_map.insert(m_id.to_owned(), idx);
            idx
        };

        let mut positions = Vec::with_capacity(total_tris);
        let mut attribs = Vec::with_capacity(total_tris);
        let mut lights: Vec<LightDef> = evaluated.lights.values().cloned().collect();
        let mut object_ids: BTreeMap<String, String> = BTreeMap::new();
        let mut next_obj_id = 1u32;

        for (id, element) in &evaluated.elements {
            if !element.visible {
                continue;
            }
            let world = element.world_matrix();
            match &element.content {
                EntityKind::Mesh { geometry, material } => {
                    let obj_id = next_obj_id;
                    let start_tris = positions.len();
                    let tris = surfaces
                        .triangles(geometry)
                        .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
                    let normal_matrix = world.inverse().transpose();
                    for tri in tris.iter() {
                        let pts = tri.points.map(|p| world.transform_point3(p));
                        if !pts.iter().all(|p| p.is_finite()) {
                            return Err(Error::new(
                                Code::SceneInvalid,
                                "",
                                format!("geometry exceeds render range: {id}"),
                            ));
                        }
                        let cross = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
                        let flat = safe_normalize(cross);
                        let supplied = tri.normals.map(|ns| {
                            ns.map(|n| {
                                let vn = normal_matrix.transform_vector3(DVec3::from_array(n));
                                safe_normalize(vn)
                            })
                        });
                        let authored = supplied.is_some_and(|ns| ns.iter().all(Option::is_some));
                        let Some(geo_normal) = flat.or_else(|| supplied.and_then(|ns| ns[0]))
                        else {
                            continue;
                        };
                        if flat.is_none() && !authored {
                            continue;
                        }
                        let normals =
                            [0, 1, 2].map(|i| supplied.and_then(|ns| ns[i]).unwrap_or(geo_normal));
                        let binding = material.as_deref().or(tri.material);
                        let mat_idx = binding.map(&mut get_mat_idx);
                        let uv_layers = tri.uv_layers();
                        let uvs = uv_layers
                            .values()
                            .next()
                            .copied()
                            .unwrap_or([[0.0, 0.0]; 3]);
                        let (colors, has_vertex_colors) = match tri.colors {
                            Some(cols) => (cols, true),
                            None => ([[1.0, 1.0, 1.0, 1.0]; 3], false),
                        };
                        positions.push(pts);
                        attribs.push(TriangleAttribs {
                            normals,
                            uvs,
                            colors,
                            has_vertex_colors,
                            material_idx: mat_idx,
                            geo_normal,
                            object_id: obj_id,
                        });
                    }
                    if positions.len() > start_tris {
                        object_ids.insert(obj_id.to_string(), id.clone());
                        next_obj_id += 1;
                    }
                }
                EntityKind::Light { color, intensity } => {
                    if !evaluated.lights.contains_key(id) {
                        let pos = world.transform_point3(DVec3::ZERO);
                        if pos.is_finite() {
                            lights.push(LightDef {
                                kind: LightKind::Point {
                                    power: (*intensity * LEGACY_INTENSITY_TO_WATTS).max(0.0),
                                    range: None,
                                },
                                position: pos.to_array(),
                                color: [color[0].max(0.0), color[1].max(0.0), color[2].max(0.0)],
                                cast_shadows: true,
                                shadow_bias: 0.002,
                                normal_bias: 0.015,
                                soft_shadows: false,
                                shadow_softness: 1.5,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        if positions.is_empty() {
            return Err(Error::new(
                Code::RenderEmptyScene,
                "",
                "the scene has no visible geometry to render",
            ));
        }

        let bvh = Bvh::build(&positions);
        let env = evaluated
            .environment
            .as_ref()
            .map(|e| PreparedEnvironment::from_def(e, evaluated.environment_image.as_ref()));

        Ok(Self {
            positions,
            attribs,
            bvh,
            materials,
            raw_materials: evaluated.materials.clone(),
            raw_graphs: evaluated.material_graphs.clone(),
            lights,
            env,
            object_ids,
        })
    }

    fn evaluate_hit_material(
        &self,
        attr: &TriangleAttribs,
        b0: f64,
        b1: f64,
        b2: f64,
        pos: DVec3,
        shading_n: DVec3,
    ) -> (BrdfParams, [f64; 3], bool, DVec3) {
        let vc = [0, 1, 2, 3]
            .map(|c| attr.colors[0][c] * b0 + attr.colors[1][c] * b1 + attr.colors[2][c] * b2);
        let uv = [
            attr.uvs[0][0] * b0 + attr.uvs[1][0] * b1 + attr.uvs[2][0] * b2,
            attr.uvs[0][1] * b0 + attr.uvs[1][1] * b1 + attr.uvs[2][1] * b2,
        ];
        if let Some(m_idx) = attr.material_idx {
            let mat = &self.materials[m_idx];
            if let Some(ref gid) = mat.dynamic_graph_id {
                let ctx = EvalContext {
                    uv,
                    position: pos.to_array(),
                    normal: shading_n.to_array(),
                    vertex_color: vc,
                };
                if let Ok(e) = evaluate_material(&self.raw_materials, &self.raw_graphs, gid, &ctx) {
                    let params = BrdfParams {
                        base_color: e.base_color,
                        metallic: e.metallic,
                        roughness: e.roughness,
                        ior: e.ior,
                        coat: e.coat,
                        coat_roughness: e.coat_roughness,
                        sheen: e.sheen,
                        transmission: e.transmission,
                    };
                    let n = safe_normalize(DVec3::from_array(e.normal)).unwrap_or(shading_n);
                    let pure_lambert = classify_pure_lambert(&params);
                    return (params, e.emission, pure_lambert, n);
                }
            }
            return (mat.params, mat.emission, mat.pure_lambert, shading_n);
        }

        // No material bound: use vertex color if present, otherwise neutral diffuse gray.
        let base_color = if attr.has_vertex_colors {
            [
                vc[0].clamp(0.0, 1.0),
                vc[1].clamp(0.0, 1.0),
                vc[2].clamp(0.0, 1.0),
            ]
        } else {
            [0.65, 0.68, 0.72]
        };
        let params = BrdfParams {
            base_color,
            metallic: 0.0,
            roughness: 1.0,
            ior: 1.0,
            ..BrdfParams::default()
        };
        (params, [0.0; 3], true, shading_n)
    }
}

#[inline]
fn power_heuristic(pdf_a: f64, pdf_b: f64) -> f64 {
    let a2 = pdf_a * pdf_a;
    let b2 = pdf_b * pdf_b;
    let denom = a2 + b2;
    if denom <= 0.0 { 0.0 } else { a2 / denom }
}

#[inline]
fn luminance(rgb: [f64; 3]) -> f64 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

#[inline]
fn clamp_rgb_luminance(rgb: [f64; 3], max_lum: f64) -> [f64; 3] {
    let lum = luminance(rgb);
    if lum > max_lum && lum > 0.0 {
        let s = max_lum / lum;
        [rgb[0] * s, rgb[1] * s, rgb[2] * s]
    } else {
        rgb
    }
}

/// Evaluate BSDF `f(v, l)` in tangent space where `n = (0, 0, 1)`.
#[inline]
fn eval_bsdf(params: &BrdfParams, pure_lambert: bool, v: [f64; 3], l: [f64; 3]) -> [f64; 3] {
    if v[2] <= 0.0 || l[2] <= 0.0 {
        return [0.0; 3];
    }
    if pure_lambert {
        let inv_pi = 1.0 / PI;
        [
            params.base_color[0] * inv_pi,
            params.base_color[1] * inv_pi,
            params.base_color[2] * inv_pi,
        ]
    } else {
        LayeredBrdf::evaluate(params, v, l)
    }
}

/// Compute mixture sampling weights `(w_diff, w_spec, w_coat)`.
#[inline]
fn bsdf_weights(params: &BrdfParams, pure_lambert: bool) -> (f64, f64, f64) {
    if pure_lambert {
        return (1.0, 0.0, 0.0);
    }
    let w_coat = if params.coat > 0.0 {
        (0.25 * params.coat).clamp(0.05, 0.35)
    } else {
        0.0
    };
    let spec_bias =
        (0.35 + 0.55 * params.metallic + 0.1 * (1.0 - params.roughness)).clamp(0.2, 0.9);
    let rem = 1.0 - w_coat;
    let w_spec = rem * spec_bias;
    let w_diff = rem - w_spec;
    (w_diff, w_spec, w_coat)
}

/// GGX VNDF solid-angle PDF for outgoing direction `l` given view `v` (tangent space).
#[inline]
fn pdf_ggx_vndf(v: [f64; 3], l: [f64; 3], alpha: f64) -> f64 {
    if v[2] <= 0.0 || l[2] <= 0.0 {
        return 0.0;
    }
    let hx = v[0] + l[0];
    let hy = v[1] + l[1];
    let hz = v[2] + l[2];
    let h_len = libm::sqrt((hx * hx + hy * hy + hz * hz).max(1e-18));
    let nh = (hz / h_len).clamp(0.0, 1.0);
    let d = brdf::ggx_d(nh, alpha);
    let g1_v = 1.0 / (1.0 + brdf::smith_ggx_lambda(v[2], alpha));
    (d * g1_v) / (4.0 * v[2]).max(1e-12)
}

/// Evaluate BSDF mixture PDF `p(l | v)` in tangent space.
#[inline]
fn pdf_bsdf(params: &BrdfParams, pure_lambert: bool, v: [f64; 3], l: [f64; 3]) -> f64 {
    if v[2] <= 0.0 || l[2] <= 0.0 {
        return 0.0;
    }
    if pure_lambert {
        return l[2] / PI;
    }
    let (w_diff, w_spec, w_coat) = bsdf_weights(params, false);
    let rough = params.roughness.clamp(0.0, 1.0);
    let alpha = (rough * rough).max(MIN_ALPHA);
    let mut pdf = w_diff * (l[2] / PI) + w_spec * pdf_ggx_vndf(v, l, alpha);
    if w_coat > 0.0 {
        let coat_r = params.coat_roughness.clamp(0.0, 1.0);
        let coat_alpha = (coat_r * coat_r).max(MIN_ALPHA);
        pdf += w_coat * pdf_ggx_vndf(v, l, coat_alpha);
    }
    pdf
}

/// Sample a GGX VNDF half-vector (Heitz, 2018) in tangent space.
fn sample_ggx_vndf(v: [f64; 3], alpha: f64, u1: f64, u2: f64) -> [f64; 3] {
    let vhx_u = alpha * v[0];
    let vhy_u = alpha * v[1];
    let vhz_u = v[2];
    let vh_len = libm::sqrt((vhx_u * vhx_u + vhy_u * vhy_u + vhz_u * vhz_u).max(1e-18));
    let vh = [vhx_u / vh_len, vhy_u / vh_len, vhz_u / vh_len];

    let lensq = vh[0] * vh[0] + vh[1] * vh[1];
    let t1 = if lensq > 1e-12 {
        let inv = 1.0 / libm::sqrt(lensq);
        [-vh[1] * inv, vh[0] * inv, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t2 = [
        vh[1] * t1[2] - vh[2] * t1[1],
        vh[2] * t1[0] - vh[0] * t1[2],
        vh[0] * t1[1] - vh[1] * t1[0],
    ];

    let r = libm::sqrt(u1.clamp(0.0, 1.0));
    let phi = 2.0 * PI * u2;
    let p1 = r * libm::cos(phi);
    let mut p2 = r * libm::sin(phi);
    let s = 0.5 * (1.0 + vh[2]);
    p2 = (1.0 - s) * libm::sqrt((1.0 - p1 * p1).max(0.0)) + s * p2;
    let p3 = libm::sqrt((1.0 - p1 * p1 - p2 * p2).max(0.0));

    let nh = [
        p1 * t1[0] + p2 * t2[0] + p3 * vh[0],
        p1 * t1[1] + p2 * t2[1] + p3 * vh[1],
        p1 * t1[2] + p2 * t2[2] + p3 * vh[2],
    ];
    let hx_u = alpha * nh[0];
    let hy_u = alpha * nh[1];
    let hz_u = nh[2].max(0.0);
    let h_len = libm::sqrt((hx_u * hx_u + hy_u * hy_u + hz_u * hz_u).max(1e-18));
    [hx_u / h_len, hy_u / h_len, hz_u / h_len]
}

/// Sample a cosine-weighted hemisphere direction in tangent space.
#[inline]
fn sample_cosine_hemisphere(u1: f64, u2: f64) -> [f64; 3] {
    let r = libm::sqrt(u1.clamp(0.0, 1.0));
    let phi = 2.0 * PI * u2;
    let z = libm::sqrt((1.0 - u1.clamp(0.0, 1.0)).max(0.0));
    [r * libm::cos(phi), r * libm::sin(phi), z]
}

/// Importance-sample the BSDF mixture returning `(l_tangent, pdf)`.
fn sample_bsdf(
    params: &BrdfParams,
    pure_lambert: bool,
    v: [f64; 3],
    rng: &mut PathRng,
) -> Option<([f64; 3], f64)> {
    let (w_diff, w_spec, w_coat) = bsdf_weights(params, pure_lambert);
    let choose = rng.next_f64();
    let (u1, u2) = rng.next_2d();
    let l = if choose < w_diff || pure_lambert {
        sample_cosine_hemisphere(u1, u2)
    } else if choose < w_diff + w_spec {
        let rough = params.roughness.clamp(0.0, 1.0);
        let alpha = (rough * rough).max(MIN_ALPHA);
        let h = sample_ggx_vndf(v, alpha, u1, u2);
        let vdoth = v[0] * h[0] + v[1] * h[1] + v[2] * h[2];
        if vdoth <= 0.0 {
            return None;
        }
        [
            2.0 * vdoth * h[0] - v[0],
            2.0 * vdoth * h[1] - v[1],
            2.0 * vdoth * h[2] - v[2],
        ]
    } else {
        let _ = w_coat;
        let coat_r = params.coat_roughness.clamp(0.0, 1.0);
        let coat_alpha = (coat_r * coat_r).max(MIN_ALPHA);
        let h = sample_ggx_vndf(v, coat_alpha, u1, u2);
        let vdoth = v[0] * h[0] + v[1] * h[1] + v[2] * h[2];
        if vdoth <= 0.0 {
            return None;
        }
        [
            2.0 * vdoth * h[0] - v[0],
            2.0 * vdoth * h[1] - v[1],
            2.0 * vdoth * h[2] - v[2],
        ]
    };
    if l[2] <= 0.0 {
        return None;
    }
    let pdf = pdf_bsdf(params, pure_lambert, v, l);
    if pdf <= 1e-12 || !pdf.is_finite() {
        return None;
    }
    Some((l, pdf))
}

#[inline]
fn ray_offset_eps(pos: DVec3) -> f64 {
    let scale = pos.x.abs().max(pos.y.abs()).max(pos.z.abs()).max(1.0);
    1e-5 * scale
}

#[allow(clippy::too_many_arguments)]
fn eval_direct_lights(
    scene: &PathTracerScene,
    pos: DVec3,
    geo_n: DVec3,
    shading_n: DVec3,
    tangent: DVec3,
    bitangent: DVec3,
    v_local: [f64; 3],
    params: &BrdfParams,
    pure_lambert: bool,
    rng: &mut PathRng,
) -> [f64; 3] {
    let mut sum = [0.0_f64; 3];
    let eps = ray_offset_eps(pos);
    let shadow_origin = pos + geo_n * eps;

    for light in &scene.lights {
        let color = light.color;
        let (l_dir, max_dist, irradiance) = match &light.kind {
            LightKind::Directional {
                irradiance,
                direction,
            } => {
                let Some(travel) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let l_dir = -travel;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                (
                    l_dir,
                    f64::INFINITY,
                    [
                        color[0] * *irradiance * ndotl,
                        color[1] * *irradiance * ndotl,
                        color[2] * *irradiance * ndotl,
                    ],
                )
            }
            LightKind::Point { power, range } => {
                let to_light = DVec3::from_array(light.position) - pos;
                let d_sq = to_light.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_light / d;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                let win = range_window(d, *range);
                if win <= 0.0 {
                    continue;
                }
                let e = (*power / (4.0 * PI)) * win * ndotl / d_sq;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
            LightKind::Spot {
                power,
                direction,
                spot_angle_degrees,
                inner_angle_degrees,
                range,
            } => {
                let Some(axis) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let to_light = DVec3::from_array(light.position) - pos;
                let d_sq = to_light.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_light / d;
                let ndotl = shading_n.dot(l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 {
                    continue;
                }
                let outer_half = (spot_angle_degrees * 0.5).to_radians();
                let inner_half = (inner_angle_degrees.unwrap_or(spot_angle_degrees * 0.8) * 0.5)
                    .to_radians()
                    .min(outer_half);
                let cone = smoothstep(
                    libm::cos(outer_half),
                    libm::cos(inner_half),
                    (-l_dir).dot(axis),
                );
                if cone <= 0.0 {
                    continue;
                }
                let win = range_window(d, *range);
                if win <= 0.0 {
                    continue;
                }
                let e = (*power / (4.0 * PI)) * cone * win * ndotl / d_sq;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
            LightKind::Area {
                power,
                direction,
                shape,
                width,
                height,
                range,
            } => {
                let Some(light_n) = safe_normalize(DVec3::from_array(*direction)) else {
                    continue;
                };
                let (lt, lb) = orthonormal_basis(light_n);
                let (u1, u2) = rng.next_2d();
                let center = DVec3::from_array(light.position);
                let sample_pos = match shape {
                    AreaShape::Rect => {
                        center + lt * ((u1 - 0.5) * *width) + lb * ((u2 - 0.5) * *height)
                    }
                    AreaShape::Disk => {
                        let r = *width * 0.5 * libm::sqrt(u1);
                        let phi = 2.0 * PI * u2;
                        center + lt * (r * libm::cos(phi)) + lb * (r * libm::sin(phi))
                    }
                };
                let to_sample = sample_pos - pos;
                let d_sq = to_sample.length_squared().max(1e-12);
                let d = libm::sqrt(d_sq);
                let l_dir = to_sample / d;
                let ndotl = shading_n.dot(l_dir);
                let light_cos = light_n.dot(-l_dir);
                if ndotl <= 0.0 || geo_n.dot(l_dir) <= 0.0 || light_cos <= 0.0 {
                    continue;
                }
                let win = range_window(d, *range);
                if win <= 0.0 {
                    continue;
                }
                // L_e * area = (P / (PI * area)) * area = P / PI.
                let e = (*power / PI) * ndotl * light_cos * win / d_sq;
                (
                    l_dir,
                    (d - eps * 2.0).max(0.0),
                    [color[0] * e, color[1] * e, color[2] * e],
                )
            }
        };

        if scene
            .bvh
            .occluded(&scene.positions, shadow_origin, l_dir, eps, max_dist)
        {
            continue;
        }
        let l_local = [
            l_dir.dot(tangent),
            l_dir.dot(bitangent),
            l_dir.dot(shading_n),
        ];
        let f = eval_bsdf(params, pure_lambert, v_local, l_local);
        for c in 0..3 {
            sum[c] += f[c] * irradiance[c];
        }
    }
    sum
}

/// Decomposed radiance components returned by [`trace_path`].
struct PathSample {
    direct: [f64; 3],
    indirect: [f64; 3],
    emission: [f64; 3],
    primary_albedo: [f32; 3],
}

/// Trace a single path sample and return decomposed `(direct, indirect, emission)` plus primary AOVs.
fn trace_path(
    scene: &PathTracerScene,
    mut origin: DVec3,
    mut dir: DVec3,
    settings: &PathRenderSettings,
    rng: &mut PathRng,
) -> PathSample {
    let mut direct_out = [0.0_f64; 3];
    let mut indirect_out = [0.0_f64; 3];
    let mut emission_out = [0.0_f64; 3];
    let mut throughput = [1.0_f64; 3];
    let mut primary_albedo = [0.0_f32; 3];
    let mut prev_bsdf_pdf = 0.0_f64;

    for depth in 0..=settings.max_bounces {
        let Some(hit) = scene
            .bvh
            .intersect(&scene.positions, origin, dir, 1e-6, 1e12)
        else {
            if let Some(ref env) = scene.env {
                let env_rad = env.eval(dir);
                let weight = if depth == 0 {
                    1.0
                } else {
                    let env_pdf = env.pdf(dir);
                    power_heuristic(prev_bsdf_pdf, env_pdf)
                };
                let mut contrib = [
                    throughput[0] * env_rad[0] * weight,
                    throughput[1] * env_rad[1] * weight,
                    throughput[2] * env_rad[2] * weight,
                ];
                if depth >= 1 {
                    if let Some(limit) = settings.clamp_indirect {
                        contrib = clamp_rgb_luminance(contrib, limit);
                    }
                    for c in 0..3 {
                        indirect_out[c] += contrib[c];
                    }
                } else {
                    for c in 0..3 {
                        direct_out[c] += contrib[c];
                    }
                }
            }
            break;
        };

        let attr = &scene.attribs[hit.tri_index];
        let b1 = hit.u;
        let b2 = hit.v;
        let b0 = 1.0 - b1 - b2;
        let pos = origin + dir * hit.t;

        let mut geo_n = attr.geo_normal;
        let raw_sn = attr.normals[0] * b0 + attr.normals[1] * b1 + attr.normals[2] * b2;
        let mut shading_n = safe_normalize(raw_sn).unwrap_or(geo_n);
        if geo_n.dot(-dir) < 0.0 {
            geo_n = -geo_n;
            shading_n = -shading_n;
        }
        if shading_n.dot(-dir) <= 0.0 {
            shading_n = geo_n;
        }

        let (params, emission, pure_lambert, final_n) =
            scene.evaluate_hit_material(attr, b0, b1, b2, pos, shading_n);
        let shading_n = if final_n.dot(-dir) > 0.0 {
            final_n
        } else {
            shading_n
        };

        if depth == 0 {
            primary_albedo = [
                params.base_color[0] as f32,
                params.base_color[1] as f32,
                params.base_color[2] as f32,
            ];
        }

        // Emissive contribution.
        if emission[0] > 0.0 || emission[1] > 0.0 || emission[2] > 0.0 {
            let mut em = [
                throughput[0] * emission[0],
                throughput[1] * emission[1],
                throughput[2] * emission[2],
            ];
            if depth >= 1 {
                if let Some(limit) = settings.clamp_indirect {
                    em = clamp_rgb_luminance(em, limit);
                }
                for c in 0..3 {
                    indirect_out[c] += em[c];
                }
            } else {
                for c in 0..3 {
                    emission_out[c] += em[c];
                }
            }
        }

        let (tangent, bitangent) = orthonormal_basis(shading_n);
        let wo = -dir;
        let v_local = [wo.dot(tangent), wo.dot(bitangent), wo.dot(shading_n)];
        if v_local[2] <= 0.0 {
            break;
        }

        // Next Event Estimation for physical lights.
        let mut direct = eval_direct_lights(
            scene,
            pos,
            geo_n,
            shading_n,
            tangent,
            bitangent,
            v_local,
            &params,
            pure_lambert,
            rng,
        );
        for c in 0..3 {
            direct[c] *= throughput[c];
        }
        if depth >= 1 {
            if let Some(limit) = settings.clamp_indirect {
                direct = clamp_rgb_luminance(direct, limit);
            }
            for c in 0..3 {
                indirect_out[c] += direct[c];
            }
        } else {
            for c in 0..3 {
                direct_out[c] += direct[c];
            }
        }

        // Next Event Estimation for environment lighting (combined with BSDF ray via Power Heuristic).
        let is_last = depth == settings.max_bounces;
        if let Some(ref env) = scene.env {
            let (u1, u2) = rng.next_2d();
            let (l_dir, env_pdf, env_rad) = env.sample(u1, u2);
            if env_pdf > 1e-12 && shading_n.dot(l_dir) > 0.0 && geo_n.dot(l_dir) > 0.0 {
                let eps = ray_offset_eps(pos);
                let shadow_origin = pos + geo_n * eps;
                if !scene
                    .bvh
                    .occluded(&scene.positions, shadow_origin, l_dir, eps, f64::INFINITY)
                {
                    let l_local = [
                        l_dir.dot(tangent),
                        l_dir.dot(bitangent),
                        l_dir.dot(shading_n),
                    ];
                    let f = eval_bsdf(&params, pure_lambert, v_local, l_local);
                    let w_env = if is_last {
                        // No continuation ray is traced at max_bounces, so NEE carries full weight.
                        1.0
                    } else {
                        let bpdf = pdf_bsdf(&params, pure_lambert, v_local, l_local);
                        power_heuristic(env_pdf, bpdf)
                    };
                    let scale = (l_local[2] / env_pdf) * w_env;
                    let mut env_c = [
                        throughput[0] * f[0] * env_rad[0] * scale,
                        throughput[1] * f[1] * env_rad[1] * scale,
                        throughput[2] * f[2] * env_rad[2] * scale,
                    ];
                    if depth >= 1 {
                        if let Some(limit) = settings.clamp_indirect {
                            env_c = clamp_rgb_luminance(env_c, limit);
                        }
                        for c in 0..3 {
                            indirect_out[c] += env_c[c];
                        }
                    } else {
                        for c in 0..3 {
                            direct_out[c] += env_c[c];
                        }
                    }
                }
            }
        }

        if is_last {
            break;
        }

        // Importance-sample continuation ray from BSDF.
        let Some((l_local, bpdf)) = sample_bsdf(&params, pure_lambert, v_local, rng) else {
            break;
        };
        let l_world = tangent * l_local[0] + bitangent * l_local[1] + shading_n * l_local[2];
        let Some(l_world) = safe_normalize(l_world) else {
            break;
        };
        let f = eval_bsdf(&params, pure_lambert, v_local, l_local);
        let weight = l_local[2] / bpdf;
        for c in 0..3 {
            throughput[c] *= f[c] * weight;
        }
        if throughput[0] <= 0.0 && throughput[1] <= 0.0 && throughput[2] <= 0.0 {
            break;
        }

        // Unbiased Russian roulette starting after bounce depth 3.
        if depth >= RR_START_DEPTH {
            let max_tp = throughput[0].max(throughput[1]).max(throughput[2]);
            let q = max_tp.clamp(0.05, 0.95);
            if rng.next_f64() >= q {
                break;
            }
            let inv_q = 1.0 / q;
            for c in &mut throughput {
                *c *= inv_q;
            }
        }

        prev_bsdf_pdf = bpdf;
        let eps = ray_offset_eps(pos);
        origin = pos + geo_n * eps;
        dir = l_world;
    }

    PathSample {
        direct: direct_out,
        indirect: indirect_out,
        emission: emission_out,
        primary_albedo,
    }
}

/// Render `scene` through `camera` into linear RGBA HDR + albedo/normal AOV guides.
pub fn render_path(
    scene: &PathTracerScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    settings: &PathRenderSettings,
) -> Result<PathRenderOutput> {
    settings.validate()?;
    let w = width as usize;
    let h = height as usize;
    let pixels = w
        .checked_mul(h)
        .ok_or_else(|| Error::new(Code::RenderSizeLimit, "", "image dimensions overflow"))?;
    let rgba_len = pixels
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::RenderSizeLimit, "", "image dimensions overflow"))?;

    let inv_vp = camera.view_projection.inverse();
    let deadline = settings
        .time_limit
        .map(|secs| Instant::now() + Duration::from_secs_f64(secs));
    let cancelled = AtomicBool::new(false);

    let mut rgba = vec![0.0_f32; rgba_len];
    let mut albedo_out = vec![[0.0_f32; 3]; pixels];
    let mut normal_out = vec![[0.0_f32; 3]; pixels];
    let mut depth_out = vec![f32::INFINITY; pixels];
    let mut pos_out = vec![[0.0_f32; 3]; pixels];
    let mut obj_out = vec![0u32; pixels];
    let mut direct_out = vec![[0.0_f32; 3]; pixels];
    let mut indirect_out = vec![[0.0_f32; 3]; pixels];
    let mut emission_out = vec![[0.0_f32; 3]; pixels];

    let num_threads = (settings.threads as usize).min(h).max(1);
    let rows_per_chunk = h.div_ceil(num_threads);
    let mut discarded_total = 0u64;

    {
        let mut rgba_chunks: Vec<&mut [f32]> = rgba.chunks_mut(rows_per_chunk * w * 4).collect();
        let mut albedo_chunks: Vec<&mut [[f32; 3]]> =
            albedo_out.chunks_mut(rows_per_chunk * w).collect();
        let mut normal_chunks: Vec<&mut [[f32; 3]]> =
            normal_out.chunks_mut(rows_per_chunk * w).collect();
        let mut depth_chunks: Vec<&mut [f32]> = depth_out.chunks_mut(rows_per_chunk * w).collect();
        let mut pos_chunks: Vec<&mut [[f32; 3]]> = pos_out.chunks_mut(rows_per_chunk * w).collect();
        let mut obj_chunks: Vec<&mut [u32]> = obj_out.chunks_mut(rows_per_chunk * w).collect();
        let mut dir_chunks: Vec<&mut [[f32; 3]]> =
            direct_out.chunks_mut(rows_per_chunk * w).collect();
        let mut ind_chunks: Vec<&mut [[f32; 3]]> =
            indirect_out.chunks_mut(rows_per_chunk * w).collect();
        let mut emi_chunks: Vec<&mut [[f32; 3]]> =
            emission_out.chunks_mut(rows_per_chunk * w).collect();
        let mut discarded_per_chunk = vec![0u64; rgba_chunks.len()];

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(rgba_chunks.len());
            for (chunk_idx, ((((rc, ac), (nc, dc)), ((pc, oc), (drc, inc))), (emc, disc_slot))) in
                rgba_chunks
                    .iter_mut()
                    .zip(albedo_chunks.iter_mut())
                    .zip(normal_chunks.iter_mut().zip(depth_chunks.iter_mut()))
                    .zip(
                        pos_chunks
                            .iter_mut()
                            .zip(obj_chunks.iter_mut())
                            .zip(dir_chunks.iter_mut().zip(ind_chunks.iter_mut())),
                    )
                    .zip(emi_chunks.iter_mut().zip(discarded_per_chunk.iter_mut()))
                    .enumerate()
            {
                let y_start = chunk_idx * rows_per_chunk;
                let y_count = rc.len() / (w * 4);
                let cancelled_ref = &cancelled;
                handles.push(scope.spawn(move || {
                    let mut local_discarded = 0u64;
                    let wf = width as f64;
                    let hf = height as f64;

                    for dy in 0..y_count {
                        if cancelled_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(dl) = deadline {
                            if Instant::now() >= dl {
                                cancelled_ref.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                        let y = (y_start + dy) as u32;
                        for x in 0..width {
                            let local_px = dy * w + (x as usize);
                            // Pixel-center ray for crisp geometry AOVs matching the rasterizer.
                            let c_ndc_x = ((f64::from(x) + 0.5) / wf) * 2.0 - 1.0;
                            let c_ndc_y = 1.0 - ((f64::from(y) + 0.5) / hf) * 2.0;
                            let c_near4 = inv_vp * DVec4::new(c_ndc_x, c_ndc_y, 0.0, 1.0);
                            let c_far4 = inv_vp * DVec4::new(c_ndc_x, c_ndc_y, 1.0, 1.0);
                            let c_origin = c_near4.truncate() / c_near4.w;
                            let c_target = c_far4.truncate() / c_far4.w;
                            if let Some(c_dir) = safe_normalize(c_target - c_origin) {
                                if let Some(hit) = scene.bvh.intersect(
                                    &scene.positions,
                                    c_origin,
                                    c_dir,
                                    1e-6,
                                    1e12,
                                ) {
                                    let wp = c_origin + c_dir * hit.t;
                                    let vp = camera.view * DVec4::new(wp.x, wp.y, wp.z, 1.0);
                                    dc[local_px] = (-vp.z) as f32;
                                    pc[local_px] = [wp.x as f32, wp.y as f32, wp.z as f32];
                                    let attr = &scene.attribs[hit.tri_index];
                                    oc[local_px] = attr.object_id;
                                    let b1 = hit.u;
                                    let b2 = hit.v;
                                    let b0 = 1.0 - b1 - b2;
                                    let mut geo_n = attr.geo_normal;
                                    let raw_sn = attr.normals[0] * b0
                                        + attr.normals[1] * b1
                                        + attr.normals[2] * b2;
                                    let mut sn = safe_normalize(raw_sn).unwrap_or(geo_n);
                                    if geo_n.dot(-c_dir) < 0.0 {
                                        geo_n = -geo_n;
                                        sn = -sn;
                                    }
                                    if sn.dot(-c_dir) <= 0.0 {
                                        sn = geo_n;
                                    }
                                    nc[local_px] = [sn.x as f32, sn.y as f32, sn.z as f32];
                                }
                            }

                            let mut dir_acc = [0.0_f64; 3];
                            let mut ind_acc = [0.0_f64; 3];
                            let mut emi_acc = [0.0_f64; 3];
                            let mut alb_acc = [0.0_f64; 3];
                            let mut valid = 0u32;

                            for s in 0..settings.spp {
                                if (s & 63) == 0 {
                                    if cancelled_ref.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    if let Some(dl) = deadline {
                                        if Instant::now() >= dl {
                                            cancelled_ref.store(true, Ordering::Relaxed);
                                            return;
                                        }
                                    }
                                }
                                let mut rng = PathRng::new(settings.seed, x, y, s);
                                let (jx, jy) = if settings.spp == 1 {
                                    (0.5, 0.5)
                                } else {
                                    rng.next_2d()
                                };
                                let ndc_x = ((f64::from(x) + jx) / wf) * 2.0 - 1.0;
                                let ndc_y = 1.0 - ((f64::from(y) + jy) / hf) * 2.0;
                                let p_near4 = inv_vp * DVec4::new(ndc_x, ndc_y, 0.0, 1.0);
                                let p_far4 = inv_vp * DVec4::new(ndc_x, ndc_y, 1.0, 1.0);
                                let origin = p_near4.truncate() / p_near4.w;
                                let target = p_far4.truncate() / p_far4.w;
                                let Some(dir) = safe_normalize(target - origin) else {
                                    local_discarded += 1;
                                    continue;
                                };

                                let sample = trace_path(scene, origin, dir, settings, &mut rng);
                                let finite = sample.direct.iter().all(|v| v.is_finite())
                                    && sample.indirect.iter().all(|v| v.is_finite())
                                    && sample.emission.iter().all(|v| v.is_finite());
                                if finite {
                                    for c in 0..3 {
                                        dir_acc[c] += sample.direct[c];
                                        ind_acc[c] += sample.indirect[c];
                                        emi_acc[c] += sample.emission[c];
                                        alb_acc[c] += f64::from(sample.primary_albedo[c]);
                                    }
                                    valid += 1;
                                } else {
                                    local_discarded += 1;
                                }
                            }

                            let out_off = local_px * 4;
                            if valid > 0 {
                                let inv = 1.0 / f64::from(valid);
                                let d0 = (dir_acc[0] * inv) as f32;
                                let d1 = (dir_acc[1] * inv) as f32;
                                let d2 = (dir_acc[2] * inv) as f32;
                                let i0 = (ind_acc[0] * inv) as f32;
                                let i1 = (ind_acc[1] * inv) as f32;
                                let i2 = (ind_acc[2] * inv) as f32;
                                let e0 = (emi_acc[0] * inv) as f32;
                                let e1 = (emi_acc[1] * inv) as f32;
                                let e2 = (emi_acc[2] * inv) as f32;
                                drc[local_px] = [d0, d1, d2];
                                inc[local_px] = [i0, i1, i2];
                                emc[local_px] = [e0, e1, e2];
                                rc[out_off] = d0 + i0 + e0;
                                rc[out_off + 1] = d1 + i1 + e1;
                                rc[out_off + 2] = d2 + i2 + e2;
                                rc[out_off + 3] = 1.0;
                                ac[local_px] = [
                                    (alb_acc[0] * inv) as f32,
                                    (alb_acc[1] * inv) as f32,
                                    (alb_acc[2] * inv) as f32,
                                ];
                            } else {
                                rc[out_off] = 0.0;
                                rc[out_off + 1] = 0.0;
                                rc[out_off + 2] = 0.0;
                                rc[out_off + 3] = 1.0;
                            }
                        }
                    }
                    *disc_slot = local_discarded;
                }));
            }
            for h in handles {
                let _ = h.join();
            }
        });

        for d in discarded_per_chunk {
            discarded_total += d;
        }
    }

    if cancelled.load(Ordering::Relaxed) {
        return Err(Error::new(
            Code::RenderTimeLimit,
            "",
            format!(
                "path tracer exceeded time_limit of {} seconds; no output file was written",
                settings.time_limit.unwrap_or(0.0)
            ),
        )
        .hint("increase --time-limit, reduce --spp or image size"));
    }

    Ok(PathRenderOutput {
        image: LinearImage {
            width,
            height,
            data: rgba,
        },
        aovs: ExrAovs {
            albedo: Some(albedo_out),
            normal: Some(normal_out),
        },
        depth: depth_out,
        position: pos_out,
        object_id: obj_out,
        direct: direct_out,
        indirect: indirect_out,
        emission: emission_out,
        object_ids: scene.object_ids.clone(),
        discarded_samples: discarded_total,
    })
}
