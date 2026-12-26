//! Multi-layer AOV render pass extraction and real-time CPU float rasterizer.
//! See `docs/color-management.md` for layer names, channel layouts, and engine support.
pub mod color;

use crate::cpu_raster::{RenderCamera, RenderEngine, RenderPass, RenderScene};
use crate::exr_io::{ExrChannelData, ExrLayer, MultiLayerExr};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use glam::{DVec3, DVec4};
use std::collections::BTreeMap;

/// Validate that every requested pass is supported by `engine`.
pub fn validate_passes_for_engine(passes: &[RenderPass], engine: RenderEngine) -> Result<()> {
    if passes.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/passes",
            "passes must list at least one render pass",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for &pass in passes {
        if !seen.insert(pass.as_str()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/passes",
                format!("duplicate pass \"{}\"", pass.as_str()),
            )
            .hint("list each render pass at most once"));
        }
        let supported = match engine {
            RenderEngine::Path => !matches!(pass, RenderPass::Unlit | RenderPass::Wireframe),
            RenderEngine::Cpu | RenderEngine::Gpu | RenderEngine::Auto => !matches!(
                pass,
                RenderPass::Direct | RenderPass::Indirect | RenderPass::Emission
            ),
        };
        if !supported {
            return Err(Error::new(
                Code::RenderPassUnsupported,
                "/passes",
                format!(
                    "pass \"{}\" is not supported by engine \"{}\"",
                    pass.as_str(),
                    engine_name(engine)
                ),
            )
            .hint(if engine == RenderEngine::Path {
                "use color, depth, normal, albedo, object_id, position, direct, indirect, or emission"
            } else {
                "use --engine path for direct, indirect, and emission passes"
            }));
        }
    }
    Ok(())
}

fn engine_name(engine: RenderEngine) -> &'static str {
    match engine {
        RenderEngine::Auto => "auto",
        RenderEngine::Cpu => "cpu",
        RenderEngine::Gpu => "gpu",
        RenderEngine::Path => "path",
    }
}

/// Build an ordered `1..=N` object ID lookup table matching `render_scene.object_ids`.
pub fn build_numeric_object_ids(
    scene: &RenderScene,
) -> (BTreeMap<[u8; 3], u32>, BTreeMap<String, String>) {
    let mut rgb_to_idx = BTreeMap::new();
    let mut id_table = BTreeMap::new();
    // Deterministic order: sort by element ID (matching prepare_scene assignment).
    let mut entries: Vec<(&String, &String)> = scene.object_ids.iter().collect();
    entries.sort_by(|a, b| a.1.cmp(b.1));
    for (i, (hex, elem_id)) in entries.into_iter().enumerate() {
        let idx = (i + 1) as u32;
        if let Some(rgb) = parse_hex_rgb(hex) {
            rgb_to_idx.insert(rgb, idx);
        }
        id_table.insert(idx.to_string(), elem_id.clone());
    }
    (rgb_to_idx, id_table)
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    Some([r, g, b])
}

#[derive(Clone, Copy)]
struct FloatClipVert {
    clip: DVec4,
    world_pos: DVec3,
    world_normal: DVec3,
    color: [f32; 4],
    z_cam: f64,
}

fn lerp_fvert(a: FloatClipVert, b: FloatClipVert, t: f64) -> FloatClipVert {
    let s = t as f32;
    FloatClipVert {
        clip: a.clip + (b.clip - a.clip) * t,
        world_pos: a.world_pos + (b.world_pos - a.world_pos) * t,
        world_normal: a.world_normal + (b.world_normal - a.world_normal) * t,
        color: [
            a.color[0] + (b.color[0] - a.color[0]) * s,
            a.color[1] + (b.color[1] - a.color[1]) * s,
            a.color[2] + (b.color[2] - a.color[2]) * s,
            a.color[3] + (b.color[3] - a.color[3]) * s,
        ],
        z_cam: a.z_cam + (b.z_cam - a.z_cam) * t,
    }
}

fn clip_near_fvert(verts: [FloatClipVert; 3]) -> ([FloatClipVert; 4], usize) {
    let d = verts.map(|v| v.clip.z);
    let mut out = [verts[0]; 4];
    let mut count = 0usize;
    for i in 0..3 {
        let j = (i + 1) % 3;
        let in_i = d[i] >= 0.0;
        let in_j = d[j] >= 0.0;
        if in_i {
            out[count] = verts[i];
            count += 1;
        }
        if in_i != in_j {
            let denom = d[i] - d[j];
            let t = if denom.abs() > 1e-12 {
                (d[i] / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            out[count] = lerp_fvert(verts[i], verts[j], t);
            count += 1;
        }
    }
    (out, count)
}

fn edge_fn(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

fn is_top_left(ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    let dy = by - ay;
    dy < 0.0 || (dy == 0.0 && bx > ax)
}

/// Real-time CPU float rasterizer outputting requested AOV passes as a [`MultiLayerExr`].
/// Preserves the exact layer order of `passes`.
pub fn rasterize_aovs_cpu(
    scene: &RenderScene,
    camera: &RenderCamera,
    width: u32,
    height: u32,
    passes: &[RenderPass],
) -> (MultiLayerExr, BTreeMap<String, String>) {
    let w = width as usize;
    let h = height as usize;
    let pixels = w * h;
    let (rgb_to_idx, id_table) = build_numeric_object_ids(scene);

    let need_color = passes.contains(&RenderPass::Color);
    let need_unlit = passes.contains(&RenderPass::Unlit);
    let need_depth = passes.contains(&RenderPass::Depth);
    let need_normal = passes.contains(&RenderPass::Normal);
    let need_albedo = passes.contains(&RenderPass::Albedo);
    let need_obj = passes.contains(&RenderPass::ObjectId);
    let need_pos = passes.contains(&RenderPass::Position);
    let need_wire = passes.contains(&RenderPass::Wireframe);

    let mut depth_ndc = vec![1.0_f64; pixels];
    let mut color_r = if need_color {
        vec![0.02_f32; pixels]
    } else {
        Vec::new()
    };
    let mut color_g = if need_color {
        vec![0.025_f32; pixels]
    } else {
        Vec::new()
    };
    let mut color_b = if need_color {
        vec![0.035_f32; pixels]
    } else {
        Vec::new()
    };
    let mut color_a = if need_color {
        vec![1.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut unlit_r = if need_unlit {
        vec![0.02_f32; pixels]
    } else {
        Vec::new()
    };
    let mut unlit_g = if need_unlit {
        vec![0.025_f32; pixels]
    } else {
        Vec::new()
    };
    let mut unlit_b = if need_unlit {
        vec![0.035_f32; pixels]
    } else {
        Vec::new()
    };
    let mut unlit_a = if need_unlit {
        vec![1.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut depth_m = if need_depth {
        vec![f32::INFINITY; pixels]
    } else {
        Vec::new()
    };
    let mut nrm_x = if need_normal {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut nrm_y = if need_normal {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut nrm_z = if need_normal {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut alb_r = if need_albedo {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut alb_g = if need_albedo {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut alb_b = if need_albedo {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut obj_id = if need_obj {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut pos_x = if need_pos {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut pos_y = if need_pos {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut pos_z = if need_pos {
        vec![0.0_f32; pixels]
    } else {
        Vec::new()
    };
    let mut wire_r = if need_wire {
        vec![0.01_f32; pixels]
    } else {
        Vec::new()
    };
    let mut wire_g = if need_wire {
        vec![0.01_f32; pixels]
    } else {
        Vec::new()
    };
    let mut wire_b = if need_wire {
        vec![0.015_f32; pixels]
    } else {
        Vec::new()
    };
    let mut wire_a = if need_wire {
        vec![1.0_f32; pixels]
    } else {
        Vec::new()
    };

    let w_f = width as f64;
    let h_f = height as f64;
    let raw_dir = DVec3::new(0.4, -0.6, 0.7);
    let fixed_light = raw_dir / libm::sqrt(raw_dir.length_squared());

    let use_physical_lighting =
        need_color && (!scene.physical_lights.is_empty() || scene.environment.is_some());
    let physical_shadows = if use_physical_lighting {
        crate::lighting::shadows::build_shadow_maps(
            &scene.physical_lights,
            &scene.triangles,
            scene.bounds,
        )
    } else {
        Vec::new()
    };
    let physical_env_sh = if use_physical_lighting {
        scene.environment.as_ref().map(|env| {
            crate::lighting::build_environment_map(env, scene.environment_image.as_ref())
                .build_sh_irradiance()
        })
    } else {
        None
    };

    for tri in &scene.triangles {
        let numeric_id = rgb_to_idx.get(&tri.object_rgb).copied().unwrap_or(0) as f32;
        let cv = [0, 1, 2].map(|i| {
            let pos = tri.positions[i];
            let p4 = DVec4::new(pos.x, pos.y, pos.z, 1.0);
            let clip = camera.view_projection * p4;
            let view_pos = camera.view * p4;
            FloatClipVert {
                clip,
                world_pos: pos,
                world_normal: tri.normals[i],
                color: tri.colors[i],
                z_cam: -view_pos.z,
            }
        });
        let (clipped, count) = clip_near_fvert(cv);
        if count < 3 {
            continue;
        }
        let sub_tris: &[(usize, usize, usize)] = if count == 3 {
            &[(0, 1, 2)]
        } else {
            &[(0, 1, 2), (0, 2, 3)]
        };

        for &(i0, i1, i2) in sub_tris {
            let v0 = clipped[i0];
            let v1 = clipped[i1];
            let v2 = clipped[i2];
            if v0.clip.w <= 1e-7 || v1.clip.w <= 1e-7 || v2.clip.w <= 1e-7 {
                continue;
            }
            let inv_w = [1.0 / v0.clip.w, 1.0 / v1.clip.w, 1.0 / v2.clip.w];
            let ndc = [
                v0.clip.truncate() * inv_w[0],
                v1.clip.truncate() * inv_w[1],
                v2.clip.truncate() * inv_w[2],
            ];
            let sx = ndc.map(|p| (p.x * 0.5 + 0.5) * w_f);
            let sy = ndc.map(|p| (1.0 - (p.y * 0.5 + 0.5)) * h_f);
            let area = edge_fn(sx[0], sy[0], sx[1], sy[1], sx[2], sy[2]);
            if area.abs() < 1e-9 {
                continue;
            }
            let orient = if area > 0.0 { 1.0 } else { -1.0 };
            let abs_area = area.abs();
            let inv_area = 1.0 / abs_area;

            let min_x = libm::floor(sx[0].min(sx[1]).min(sx[2])).max(0.0) as i32;
            let max_x = libm::ceil(sx[0].max(sx[1]).max(sx[2])).min(w_f - 1.0) as i32;
            let min_y = libm::floor(sy[0].min(sy[1]).min(sy[2])).max(0.0) as i32;
            let max_y = libm::ceil(sy[0].max(sy[1]).max(sy[2])).min(h_f - 1.0) as i32;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let tl0 = is_top_left(sx[1], sy[1], sx[2], sy[2]);
            let tl1 = is_top_left(sx[2], sy[2], sx[0], sy[0]);
            let tl2 = is_top_left(sx[0], sy[0], sx[1], sy[1]);

            for py in min_y..=max_y {
                let fy = f64::from(py) + 0.5;
                for px in min_x..=max_x {
                    let fx = f64::from(px) + 0.5;
                    let e0 = orient * edge_fn(sx[1], sy[1], sx[2], sy[2], fx, fy);
                    let e1 = orient * edge_fn(sx[2], sy[2], sx[0], sy[0], fx, fy);
                    let e2 = orient * edge_fn(sx[0], sy[0], sx[1], sy[1], fx, fy);
                    let inside = (e0 > 0.0 || (e0 == 0.0 && tl0))
                        && (e1 > 0.0 || (e1 == 0.0 && tl1))
                        && (e2 > 0.0 || (e2 == 0.0 && tl2));
                    if !inside {
                        continue;
                    }
                    let b0 = e0 * inv_area;
                    let b1 = e1 * inv_area;
                    let b2 = e2 * inv_area;
                    let z_ndc = b0 * ndc[0].z + b1 * ndc[1].z + b2 * ndc[2].z;
                    let idx = (py as usize) * w + (px as usize);
                    if !(0.0..=1.0).contains(&z_ndc) || z_ndc >= depth_ndc[idx] {
                        continue;
                    }
                    depth_ndc[idx] = z_ndc;

                    let pw0 = b0 * inv_w[0];
                    let pw1 = b1 * inv_w[1];
                    let pw2 = b2 * inv_w[2];
                    let inv_pw = 1.0 / (pw0 + pw1 + pw2);
                    let c0 = pw0 * inv_pw;
                    let c1 = pw1 * inv_pw;
                    let c2 = pw2 * inv_pw;

                    if need_depth {
                        let z_cam = c0 * v0.z_cam + c1 * v1.z_cam + c2 * v2.z_cam;
                        depth_m[idx] = z_cam as f32;
                    }
                    if need_obj {
                        obj_id[idx] = numeric_id;
                    }
                    if need_pos {
                        let wp = v0.world_pos * c0 + v1.world_pos * c1 + v2.world_pos * c2;
                        pos_x[idx] = wp.x as f32;
                        pos_y[idx] = wp.y as f32;
                        pos_z[idx] = wp.z as f32;
                    }
                    if need_normal || need_color {
                        let raw_n =
                            v0.world_normal * c0 + v1.world_normal * c1 + v2.world_normal * c2;
                        let n_len = libm::sqrt(raw_n.length_squared());
                        let mut n = if n_len > 1e-12 {
                            raw_n / n_len
                        } else {
                            DVec3::Z
                        };
                        if orient < 0.0 {
                            n = -n;
                        }
                        if need_normal {
                            nrm_x[idx] = n.x as f32;
                            nrm_y[idx] = n.y as f32;
                            nrm_z[idx] = n.z as f32;
                        }
                        if need_color {
                            let base = [
                                (c0 * f64::from(v0.color[0])
                                    + c1 * f64::from(v1.color[0])
                                    + c2 * f64::from(v2.color[0]))
                                    as f32,
                                (c0 * f64::from(v0.color[1])
                                    + c1 * f64::from(v1.color[1])
                                    + c2 * f64::from(v2.color[1]))
                                    as f32,
                                (c0 * f64::from(v0.color[2])
                                    + c1 * f64::from(v1.color[2])
                                    + c2 * f64::from(v2.color[2]))
                                    as f32,
                            ];
                            let rgb = if use_physical_lighting {
                                let world_pos =
                                    v0.world_pos * c0 + v1.world_pos * c1 + v2.world_pos * c2;
                                let albedo = [
                                    f64::from(base[0].clamp(0.0, 1.0)),
                                    f64::from(base[1].clamp(0.0, 1.0)),
                                    f64::from(base[2].clamp(0.0, 1.0)),
                                ];
                                crate::lighting::shade_surface_linear(
                                    world_pos,
                                    n,
                                    albedo,
                                    &scene.physical_lights,
                                    &physical_shadows,
                                    physical_env_sh.as_ref(),
                                )
                            } else if scene.lights.is_empty() {
                                let ndl = n.dot(fixed_light).max(0.0) as f32;
                                let shade = 0.25 + 0.75 * ndl;
                                [base[0] * shade, base[1] * shade, base[2] * shade]
                            } else {
                                let world_pos =
                                    v0.world_pos * c0 + v1.world_pos * c1 + v2.world_pos * c2;
                                let mut acc = [base[0] * 0.18, base[1] * 0.18, base[2] * 0.18];
                                for light in &scene.lights {
                                    let to_l = light.position - world_pos;
                                    let dist_sq = to_l.length_squared();
                                    let dist = libm::sqrt(dist_sq).max(1e-6);
                                    let l_dir = to_l / dist;
                                    let ndl = n.dot(l_dir).max(0.0) as f32;
                                    let atten = light.intensity / (1.0 + 0.02 * (dist_sq as f32));
                                    for c in 0..3 {
                                        acc[c] += base[c] * ndl * light.color[c] * atten;
                                    }
                                }
                                acc
                            };
                            color_r[idx] = rgb[0];
                            color_g[idx] = rgb[1];
                            color_b[idx] = rgb[2];
                            color_a[idx] = 1.0;
                        }
                    }
                    if need_albedo || need_unlit {
                        let ar = (c0 * f64::from(v0.color[0])
                            + c1 * f64::from(v1.color[0])
                            + c2 * f64::from(v2.color[0])) as f32;
                        let ag = (c0 * f64::from(v0.color[1])
                            + c1 * f64::from(v1.color[1])
                            + c2 * f64::from(v2.color[1])) as f32;
                        let ab = (c0 * f64::from(v0.color[2])
                            + c1 * f64::from(v1.color[2])
                            + c2 * f64::from(v2.color[2])) as f32;
                        if need_albedo {
                            alb_r[idx] = ar;
                            alb_g[idx] = ag;
                            alb_b[idx] = ab;
                        }
                        if need_unlit {
                            unlit_r[idx] = ar;
                            unlit_g[idx] = ag;
                            unlit_b[idx] = ab;
                            unlit_a[idx] = 1.0;
                        }
                    }
                    if need_wire {
                        let d0 = e0
                            / libm::sqrt((sx[2] - sx[1]).powi(2) + (sy[2] - sy[1]).powi(2))
                                .max(1e-6);
                        let d1 = e1
                            / libm::sqrt((sx[0] - sx[2]).powi(2) + (sy[0] - sy[2]).powi(2))
                                .max(1e-6);
                        let d2 = e2
                            / libm::sqrt((sx[1] - sx[0]).powi(2) + (sy[1] - sy[0]).powi(2))
                                .max(1e-6);
                        let is_edge = d0.min(d1).min(d2) <= 1.25;
                        if is_edge {
                            wire_r[idx] = 0.85;
                            wire_g[idx] = 0.9;
                            wire_b[idx] = 0.95;
                        } else {
                            wire_r[idx] = 0.04;
                            wire_g[idx] = 0.05;
                            wire_b[idx] = 0.07;
                        }
                        wire_a[idx] = 1.0;
                    }
                }
            }
        }
    }

    let mut layers = Vec::with_capacity(passes.len());
    for &pass in passes {
        let layer = match pass {
            RenderPass::Color => ExrLayer {
                name: "color".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: color_r.clone(),
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: color_g.clone(),
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: color_b.clone(),
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: color_a.clone(),
                    },
                ],
            },
            RenderPass::Unlit => ExrLayer {
                name: "unlit".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: unlit_r.clone(),
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: unlit_g.clone(),
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: unlit_b.clone(),
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: unlit_a.clone(),
                    },
                ],
            },
            RenderPass::Depth => ExrLayer {
                name: "depth".into(),
                channels: vec![ExrChannelData {
                    name: "Z".into(),
                    data: depth_m.clone(),
                }],
            },
            RenderPass::Normal => ExrLayer {
                name: "normal".into(),
                channels: vec![
                    ExrChannelData {
                        name: "X".into(),
                        data: nrm_x.clone(),
                    },
                    ExrChannelData {
                        name: "Y".into(),
                        data: nrm_y.clone(),
                    },
                    ExrChannelData {
                        name: "Z".into(),
                        data: nrm_z.clone(),
                    },
                ],
            },
            RenderPass::Albedo => ExrLayer {
                name: "albedo".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: alb_r.clone(),
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: alb_g.clone(),
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: alb_b.clone(),
                    },
                ],
            },
            RenderPass::ObjectId => ExrLayer {
                name: "object_id".into(),
                channels: vec![ExrChannelData {
                    name: "ID".into(),
                    data: obj_id.clone(),
                }],
            },
            RenderPass::Position => ExrLayer {
                name: "position".into(),
                channels: vec![
                    ExrChannelData {
                        name: "X".into(),
                        data: pos_x.clone(),
                    },
                    ExrChannelData {
                        name: "Y".into(),
                        data: pos_y.clone(),
                    },
                    ExrChannelData {
                        name: "Z".into(),
                        data: pos_z.clone(),
                    },
                ],
            },
            RenderPass::Wireframe => ExrLayer {
                name: "wireframe".into(),
                channels: vec![
                    ExrChannelData {
                        name: "R".into(),
                        data: wire_r.clone(),
                    },
                    ExrChannelData {
                        name: "G".into(),
                        data: wire_g.clone(),
                    },
                    ExrChannelData {
                        name: "B".into(),
                        data: wire_b.clone(),
                    },
                    ExrChannelData {
                        name: "A".into(),
                        data: wire_a.clone(),
                    },
                ],
            },
            RenderPass::Direct | RenderPass::Indirect | RenderPass::Emission => unreachable!(),
        };
        layers.push(layer);
    }

    (
        MultiLayerExr {
            width,
            height,
            layers,
        },
        id_table,
    )
}
