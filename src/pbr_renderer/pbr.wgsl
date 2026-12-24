struct PbrFrame {
    view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    eye_and_span: vec4<f32>,
    sun_and_intensity: vec4<f32>,
    viewport_and_ssao: vec4<f32>,
    center_and_flags: vec4<f32>,
};

struct PbrMatUniform {
    base_color: vec4<f32>,
    factors: vec4<f32>,   // x=metallic, y=roughness, z=normal_scale, w=alpha_cutoff
    emissive: vec4<f32>,  // xyz=emissive, w=flags (bit0: alphaMask, bit1: doubleSided, bit2: isWater, bit3: isGlass, bit4: isTerrain)
};

@group(0) @binding(0) var<uniform> frame: PbrFrame;
@group(0) @binding(1) var shadow_tex: texture_depth_2d;
@group(0) @binding(2) var shadow_sampler: sampler_comparison;
@group(0) @binding(3) var ao_tex: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;

@group(1) @binding(0) var base_tex: texture_2d<f32>;
@group(1) @binding(1) var base_sampler: sampler;
@group(1) @binding(2) var normal_tex: texture_2d<f32>;
@group(1) @binding(3) var mr_tex: texture_2d<f32>;
@group(1) @binding(4) var<uniform> mat_u: PbrMatUniform;
@group(1) @binding(5) var normal_sampler: sampler;
@group(1) @binding(6) var mr_sampler: sampler;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) color: vec4<f32>,
};

@vertex fn vs(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
    @location(4) color: vec4<f32>,
) -> VsOut {
    var out: VsOut;
    out.clip = frame.view_proj * vec4<f32>(position, 1.0);
    out.world_pos = position;
    out.normal = normal;
    out.uv = uv;
    out.tangent = tangent;
    out.color = color;
    return out;
}

const PI: f32 = 3.14159265;

fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = (n_dot_h * n_dot_h) * (a2 - 1.0) + 1.0;
    return a2 / max(PI * d * d, 1e-6);
}

fn v_smith_ggx(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(gv + gl, 1e-6);
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    return f0 + (vec3<f32>(1.0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn fresnel_schlick_roughness(cos_theta: f32, f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    return f0 + (max(vec3<f32>(1.0 - roughness), f0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn sky_ibl_radiance(dir: vec3<f32>, sun_dir: vec3<f32>, roughness: f32) -> vec3<f32> {
    let up = clamp(dir.z * 0.5 + 0.5, 0.0, 1.0);
    let zenith = vec3<f32>(0.14, 0.30, 0.62);
    let horizon = vec3<f32>(0.42, 0.56, 0.72);
    let ground = vec3<f32>(0.08, 0.095, 0.105);

    var env = mix(ground, horizon, smoothstep(0.32, 0.54, up));
    env = mix(env, zenith, smoothstep(0.50, 0.98, up));

    let sun_align = max(dot(dir, sun_dir), 0.0);
    let spec_focus = mix(128.0, 7.0, roughness * roughness);
    let sun_lobe = pow(sun_align, spec_focus) * mix(2.4, 0.30, roughness);
    return env + vec3<f32>(1.0, 0.93, 0.80) * sun_lobe;
}

fn sample_shadow_pcf(world_pos: vec3<f32>, geom_n: vec3<f32>, sun_dir: vec3<f32>) -> f32 {
    let scene_diag = max(frame.eye_and_span.w, 1e-6);
    let n_dot_l = clamp(dot(geom_n, sun_dir), 0.0, 1.0);
    // Receiver normal-offset bias + minimal slope depth bias eliminates shadow acne and peter-panning
    let normal_offset = scene_diag * 0.00055 * (1.0 - 0.65 * n_dot_l);
    let offset_pos = world_pos + geom_n * normal_offset;

    let clip = frame.light_view_proj * vec4<f32>(offset_pos, 1.0);
    let ndc = clip.xyz / max(clip.w, 1e-6);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if any(uv < vec2<f32>(0.001)) || any(uv > vec2<f32>(0.999)) || ndc.z <= 0.0 || ndc.z >= 1.0 {
        return 1.0;
    }

    let dims = vec2<f32>(textureDimensions(shadow_tex));
    let texel = 1.0 / dims;
    let slope_bias = mix(0.00075, 0.00018, n_dot_l);
    let ref_z = clamp(ndc.z - slope_bias, 0.0, 1.0);

    // 16-tap rotated Poisson disk for smooth, penumbra-like shadow edges without banding
    var poisson = array<vec2<f32>, 16>(
        vec2<f32>(-0.94201624, -0.39906216),
        vec2<f32>(0.94558609, -0.76890725),
        vec2<f32>(-0.09418410, -0.92938870),
        vec2<f32>(0.34495938, 0.29387760),
        vec2<f32>(-0.91588581, 0.45771432),
        vec2<f32>(-0.81544232, -0.87912464),
        vec2<f32>(-0.38277543, 0.27676845),
        vec2<f32>(0.97484398, 0.75648379),
        vec2<f32>(0.44323325, -0.97511554),
        vec2<f32>(0.53742981, -0.47373420),
        vec2<f32>(-0.26496911, -0.41893023),
        vec2<f32>(0.79197514, 0.19090188),
        vec2<f32>(-0.24188840, 0.99706507),
        vec2<f32>(-0.81409955, 0.91437590),
        vec2<f32>(0.19984126, 0.78641367),
        vec2<f32>(0.14383161, -0.14100790)
    );

    let px = floor(world_pos.xy / scene_diag * 47.0);
    let ang = fract(sin(dot(px, vec2<f32>(12.9898, 78.233))) * 43758.5453) * 6.2831853;
    let c_a = cos(ang);
    let s_a = sin(ang);
    let spread = 1.65;

    var sum = 0.0;
    for (var i = 0; i < 16; i += 1) {
        let d = poisson[i];
        let rd = vec2<f32>(d.x * c_a - d.y * s_a, d.x * s_a + d.y * c_a) * texel * spread;
        sum += textureSampleCompare(shadow_tex, shadow_sampler, uv + rd, ref_z);
    }
    return sum / 16.0;
}

@fragment fn fs(in: VsOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let base_sample = textureSample(base_tex, base_sampler, in.uv);
    let flags = u32(round(mat_u.emissive.w));
    let is_alpha_mask = (flags & 1u) != 0u;
    let is_water = (flags & 4u) != 0u;
    let is_glass = (flags & 8u) != 0u;
    let is_terrain = (flags & 16u) != 0u;

    let alpha = base_sample.a * mat_u.base_color.a * in.color.a;
    if is_alpha_mask && alpha < mat_u.factors.w {
        discard;
    }

    let albedo = base_sample.rgb * mat_u.base_color.rgb * in.color.rgb;
    let mr_sample = textureSample(mr_tex, mr_sampler, in.uv);
    var metallic = clamp(mr_sample.b * mat_u.factors.x, 0.0, 1.0);
    var roughness = clamp(mr_sample.g * mat_u.factors.y, 0.045, 1.0);

    // Name-based surface hints: water and glass are smoother, terrain is rougher.
    let use_ocean_horizon = (u32(round(frame.center_and_flags.w)) & 1u) != 0u;
    let span = max(frame.eye_and_span.w, 1.0);
    if is_water {
        roughness = select(min(roughness, 0.14), 0.22, use_ocean_horizon);
        metallic = min(metallic, 0.05);
    } else if is_glass {
        roughness = min(roughness, 0.20);
    } else if is_terrain {
        roughness = max(roughness, 0.85);
    }

    // Orthonormal TBN frame & tangent-space normal mapping
    var n_geom = normalize(in.normal);
    if !front {
        n_geom = -n_geom;
    }
    var t_vec = in.tangent.xyz;
    t_vec = t_vec - n_geom * dot(n_geom, t_vec);
    let t_len = max(length(t_vec), 1e-6);
    t_vec /= t_len;
    let b_vec = cross(n_geom, t_vec) * in.tangent.w;

    let n_map = textureSample(normal_tex, normal_sampler, in.uv).xyz * 2.0 - 1.0;
    let horizon_water_smooth = select(1.0, 0.22, use_ocean_horizon && is_water);
    let n_scale = mat_u.factors.z * horizon_water_smooth;
    let n_scaled = normalize(vec3<f32>(
        n_map.x * n_scale,
        n_map.y * n_scale,
        max(n_map.z, 1e-4)
    ));
    let n = normalize(t_vec * n_scaled.x + b_vec * n_scaled.y + n_geom * n_scaled.z);

    // Geometric specular anti-aliasing (Tokuyoshi & Kaplanyan) to eliminate shimmering/Moire
    let dndx = dpdx(n);
    let dndy = dpdy(n);
    let variance = dot(dndx, dndx) + dot(dndy, dndy);
    let kernel_rough2 = min(2.0 * variance, 0.18);
    let rough_aa = sqrt(clamp(roughness * roughness + kernel_rough2, 0.002, 1.0));
    let alpha_r = rough_aa * rough_aa;

    let view = normalize(frame.eye_and_span.xyz - in.world_pos);
    let sun_dir = normalize(frame.sun_and_intensity.xyz);
    let n_dot_v = max(dot(n, view), 0.001);
    let n_dot_l = max(dot(n, sun_dir), 0.0);

    let shadow = sample_shadow_pcf(in.world_pos, n_geom, sun_dir);
    let screen_uv = clamp(in.clip.xy / max(frame.viewport_and_ssao.xy, vec2<f32>(1.0)), vec2<f32>(0.0), vec2<f32>(1.0));
    let ssao_strength = frame.viewport_and_ssao.z;
    let raw_ao = textureSampleLevel(ao_tex, linear_sampler, screen_uv, 0.0).r;
    let ao = mix(1.0, raw_ao, ssao_strength);

    // Direct Sun Irradiance (warm calibrated sunlight matching Cycles Nishita key punch)
    let sun_radiance = vec3<f32>(5.35, 4.98, 4.32) * frame.sun_and_intensity.w;
    let f0 = mix(vec3<f32>(select(0.04, 0.022, is_water)), albedo, metallic);

    var direct = vec3<f32>(0.0);
    if n_dot_l > 0.0 {
        let half_v = normalize(view + sun_dir);
        let n_dot_h = max(dot(n, half_v), 0.0);
        let v_dot_h = max(dot(view, half_v), 0.0);

        let d = d_ggx(n_dot_h, alpha_r);
        let v = v_smith_ggx(n_dot_v, n_dot_l, alpha_r);
        let f = fresnel_schlick(v_dot_h, f0);

        let specular = f * (d * v);
        let kd = (vec3<f32>(1.0) - f) * (1.0 - metallic);
        let diffuse = kd * albedo / PI;
        direct = (diffuse + specular) * sun_radiance * n_dot_l * shadow;
    }

    // Physical Hemisphere Sky + Ground Bounce Diffuse IBL & Specular Sky Reflection
    let sky_strength = frame.viewport_and_ssao.w;
    let sky_up = vec3<f32>(0.21, 0.34, 0.58) * sky_strength;
    let ground_bounce = vec3<f32>(0.085, 0.084, 0.082) * sky_strength;
    let hemi_irr = mix(ground_bounce, sky_up, n.z * 0.5 + 0.5);

    let f_env = fresnel_schlick_roughness(n_dot_v, f0, rough_aa);
    let kd_env = (vec3<f32>(1.0) - f_env) * (1.0 - metallic);
    let ambient_diffuse = kd_env * albedo * hemi_irr * ao;

    let refl_dir = reflect(-view, n);
    let env_spec = sky_ibl_radiance(vec3<f32>(refl_dir.x, refl_dir.y, max(refl_dir.z, -0.15)), sun_dir, rough_aa);
    let spec_atten = mix(1.0, 0.35, rough_aa * rough_aa) * mix(0.40, 1.0, ao);
    let spec_boost = select(select(0.60, 0.95, roughness < 0.35 || metallic > 0.4), 1.30, is_glass || is_water);
    let ambient_spec = env_spec * f_env * sky_strength * spec_atten * spec_boost;

    var color = direct + ambient_diffuse + ambient_spec + mat_u.emissive.rgb;

    // Large-scale atmospheric aerial perspective + seamless edge fade when --ocean-horizon is active
    if use_ocean_horizon {
        let cam_dist = length(frame.eye_and_span.xyz - in.world_pos);
        let haze = clamp((cam_dist / span) * 0.032, 0.0, 0.12);
        color = mix(color, vec3<f32>(0.15, 0.27, 0.42), haze);
    }
    var out_alpha = alpha;
    if use_ocean_horizon && is_water {
        // Fade baseplate radially well inside its smallest half-width so zero rectangle edges remain
        let radial = length(in.world_pos.xy - frame.center_and_flags.xy);
        let edge_fade = 1.0 - smoothstep(span * 0.14, span * 0.25, radial);
        out_alpha *= edge_fade;
    }

    return vec4<f32>(color, out_alpha);
}
