struct SkyUniform {
    inv_view_proj: mat4x4<f32>,
    eye_and_horizon: vec4<f32>,
    sun_and_flags: vec4<f32>,
    scene_center_and_span: vec4<f32>,
};

@group(0) @binding(0) var<uniform> sky: SkyUniform;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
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
    out.ndc = p;
    return out;
}

fn physical_sky_radiance(ray: vec3<f32>, sun_dir: vec3<f32>, sun_intensity: f32, sky_strength: f32) -> vec3<f32> {
    let cos_theta = clamp(ray.z, 0.0, 1.0);
    let mu = dot(ray, sun_dir);

    // Rayleigh atmospheric sky gradient matching calibrated Nishita sky look
    let zenith_col = vec3<f32>(0.095, 0.245, 0.56);
    let mid_col = vec3<f32>(0.24, 0.44, 0.72);
    let horizon_col = vec3<f32>(0.58, 0.72, 0.86);

    var sky_col = mix(horizon_col, mid_col, pow(cos_theta, 0.38));
    sky_col = mix(sky_col, zenith_col, pow(cos_theta, 0.92));

    // Mie forward scattering haze near sun
    let sun_glow = pow(max(mu, 0.0), 8.0) * vec3<f32>(0.55, 0.42, 0.26)
        + pow(max(mu, 0.0), 64.0) * vec3<f32>(1.15, 0.92, 0.65);
    let sun_disc = smoothstep(0.99945, 0.99985, mu) * vec3<f32>(14.0, 12.8, 10.5) * sun_intensity;

    return (sky_col + sun_glow * sun_intensity) * sky_strength + sun_disc;
}

// David Hoskins, "Hash without Sine" (MIT, see NOTICE).
fn hash21(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    let eye = sky.eye_and_horizon.xyz;
    // Reconstruct world-space ray cleanly using Reversed-Z far point (z = 0.02 vs 0.9)
    let p_near = sky.inv_view_proj * vec4<f32>(in.ndc, 0.9, 1.0);
    let p_far = sky.inv_view_proj * vec4<f32>(in.ndc, 0.05, 1.0);
    let w_near = p_near.xyz / max(abs(p_near.w), 1e-6);
    let w_far = p_far.xyz / max(abs(p_far.w), 1e-6);
    let ray = normalize(w_far - w_near);

    let sun_dir = normalize(sky.sun_and_flags.xyz);
    let packed_flags = u32(round(sky.sun_and_flags.w));
    let is_studio = (packed_flags & 1u) != 0u;
    let use_ocean_horizon = (packed_flags & 2u) != 0u;

    if is_studio {
        let t = smoothstep(-0.6, 0.5, ray.z);
        let col = mix(vec3<f32>(0.018, 0.028, 0.044), vec3<f32>(0.055, 0.082, 0.122), t);
        return vec4<f32>(col, 1.0);
    }

    let sky_above = physical_sky_radiance(ray, sun_dir, 0.85, 0.52);
    let ocean_z = sky.eye_and_horizon.w;

    if use_ocean_horizon && ray.z < -0.0005 && eye.z > ocean_z {
        let t_hit = (ocean_z - eye.z) / ray.z;
        let hit_xy = eye.xy + ray.xy * t_hit;
        let span = max(sky.scene_center_and_span.w, 1.0);
        let rel_dist = length(hit_xy - sky.scene_center_and_span.xy) / span;

        // Multi-scale organic ocean wave normal, attenuated with pixel distance -> ZERO Moire
        let freq = 22.0 / span;
        let n_fade = 1.0 / (1.0 + t_hit * freq * 0.35);
        let eps = 0.08 / max(freq, 1e-6);
        let uv_o = hit_xy * freq;
        let h0 = value_noise(uv_o) * 0.65 + value_noise(uv_o * 2.3 + vec2<f32>(4.1, 1.7)) * 0.35;
        let hx = value_noise((hit_xy + vec2<f32>(eps, 0.0)) * freq) * 0.65
            + value_noise((hit_xy + vec2<f32>(eps, 0.0)) * freq * 2.3 + vec2<f32>(4.1, 1.7)) * 0.35;
        let hy = value_noise((hit_xy + vec2<f32>(0.0, eps)) * freq) * 0.65
            + value_noise((hit_xy + vec2<f32>(0.0, eps)) * freq * 2.3 + vec2<f32>(4.1, 1.7)) * 0.35;
        let slope_scale = 0.014 * n_fade;
        let n_ocean = normalize(vec3<f32>((h0 - hx) * slope_scale / (eps * freq), (h0 - hy) * slope_scale / (eps * freq), 1.0));

        let view = -ray;
        let n_dot_v = max(dot(n_ocean, view), 0.02);
        let f0 = 0.022;
        let fresnel = f0 + (1.0 - f0) * pow(1.0 - n_dot_v, 5.0);

        // Deep water colour #0E3046 in linear sRGB.
        let deep_albedo = vec3<f32>(0.0044, 0.0296, 0.0612);
        let sun_ndotl = max(dot(n_ocean, sun_dir), 0.0);
        let diffuse = deep_albedo * (vec3<f32>(0.22, 0.30, 0.42) + vec3<f32>(1.45, 1.38, 1.25) * sun_ndotl);

        let refl_dir = reflect(-view, n_ocean);
        let sky_refl = physical_sky_radiance(vec3<f32>(refl_dir.x, refl_dir.y, abs(refl_dir.z)), sun_dir, 0.55, 0.42);

        // Specular GGX sun highlight calibrated to match smooth baseplate sea without glare washout
        let half_v = normalize(view + sun_dir);
        let alpha = 0.075;
        let ndh = max(dot(n_ocean, half_v), 0.0);
        let d_denom = ndh * ndh * (alpha * alpha - 1.0) + 1.0;
        let ggx = (alpha * alpha) / (3.14159265 * max(d_denom * d_denom, 1e-6));
        let sun_spec = vec3<f32>(1.75, 1.62, 1.40) * ggx * sun_ndotl * 0.075;

        let ocean_col = mix(diffuse, sky_refl, fresnel * 0.72) + sun_spec;
        let horizon_fog = smoothstep(0.9, 14.0, rel_dist);
        let col = mix(ocean_col, horizon_col_below(ray.z), horizon_fog * 0.65);
        return vec4<f32>(col, 1.0);
    }

    // Smooth atmospheric ocean haze gradient below horizon when ocean plane is off
    let horizon_mask = smoothstep(-0.30, 0.02, ray.z);
    let below_col = horizon_col_below(ray.z);
    let col = mix(below_col, sky_above, horizon_mask);
    return vec4<f32>(col, 1.0);
}

fn horizon_col_below(ray_z: f32) -> vec3<f32> {
    let t = smoothstep(-0.75, 0.0, ray_z);
    return mix(vec3<f32>(0.011, 0.032, 0.066), vec3<f32>(0.048, 0.102, 0.168), t);
}
