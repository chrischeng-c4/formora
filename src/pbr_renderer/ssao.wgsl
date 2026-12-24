struct SsaoParams {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    viewport_and_radius: vec4<f32>,
};

@group(0) @binding(0) var depth_tex: texture_depth_2d;
@group(0) @binding(1) var normal_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> params: SsaoParams;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VsOut;
    let p = pos[vid];
    out.clip = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn reconstruct_view_pos(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, (1.0 - uv.y) * 2.0 - 1.0, depth, 1.0);
    let view_h = params.inv_proj * ndc;
    return view_h.xyz / max(abs(view_h.w), 1e-6);
}

// David Hoskins, "Hash without Sine" (MIT, see NOTICE).
fn hash12(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

@fragment fn fs(in: VsOut) -> @location(0) f32 {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let px = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let depth = textureLoad(depth_tex, px, 0);
    if depth <= 1e-6 {
        return 1.0;
    }

    let pos_v = reconstruct_view_pos(in.uv, depth);
    let dist_to_cam = max(-pos_v.z, 1e-7);
    let enc_n = textureLoad(normal_tex, px, 0).xyz;
    let normal_v = normalize(enc_n * 2.0 - 1.0);

    // Scale AO radius proportionally to camera distance so small landmarks and 2 km tiles both get clean contact AO.
    let radius = clamp(dist_to_cam * 0.032, params.viewport_and_radius.z, params.viewport_and_radius.w);
    let bias = max(radius * 0.022, dist_to_cam * 0.00085);

    let rot = hash12(in.clip.xy) * 6.2831853;
    let c_r = cos(rot);
    let s_r = sin(rot);

    let up_v = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(normal_v.z) < 0.9);
    let tangent = normalize(cross(up_v, normal_v));
    let bitangent = cross(normal_v, tangent);

    var occlusion = 0.0;
    let sample_count = 16;
    for (var i = 0; i < sample_count; i += 1) {
        let fi = f32(i) + 0.5;
        let angle = fi * 2.3999632 + rot; // Golden angle spiral
        let r_frac = sqrt(fi / f32(sample_count));
        let z_dir = mix(0.22, 0.92, fract(fi * 0.6180339 + c_r * 0.1));
        let xy_scale = sqrt(max(1.0 - z_dir * z_dir, 0.0));
        let local_dir = vec3<f32>(cos(angle) * xy_scale, sin(angle) * xy_scale, z_dir);
        let sample_dir = tangent * local_dir.x + bitangent * local_dir.y + normal_v * local_dir.z;
        let sample_pos = pos_v + sample_dir * (radius * (0.15 + 0.85 * r_frac));

        let proj_h = params.proj * vec4<f32>(sample_pos, 1.0);
        if proj_h.w <= 1e-6 {
            continue;
        }
        let s_ndc = proj_h.xyz / proj_h.w;
        let s_uv = vec2<f32>(s_ndc.x * 0.5 + 0.5, 0.5 - s_ndc.y * 0.5);
        if any(s_uv < vec2<f32>(0.0)) || any(s_uv > vec2<f32>(1.0)) {
            continue;
        }

        let s_px = clamp(vec2<i32>(s_uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
        let s_depth = textureLoad(depth_tex, s_px, 0);
        if s_depth <= 1e-6 {
            continue;
        }
        let geom_v = reconstruct_view_pos(s_uv, s_depth);
        let delta = geom_v.z - (sample_pos.z + bias);
        if delta > 0.0 {
            let range_check = smoothstep(0.0, 1.0, radius / max(abs(pos_v.z - geom_v.z), 1e-7));
            occlusion += range_check * min(1.0, delta / max(radius * 0.35, 1e-7));
        }
    }

    let ao = 1.0 - clamp((occlusion / f32(sample_count)) * 1.45, 0.0, 0.82);
    return ao + (s_r * 0.0);
}
