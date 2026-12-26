struct Uniforms {
    view_projection: mat4x4<f32>,
    view: mat4x4<f32>,
    eye: vec4<f32>,        // camera world position xyz
    params: vec4<f32>,     // x: near, y: far, z: pass_mode, w: light_count
    light_dir: vec4<f32>,  // fixed directional light xyz
};

struct Light {
    position: vec4<f32>,
    color: vec4<f32>, // rgb + intensity
};

@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var<storage, read> lights: array<Light>;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) object_rgb: vec3<f32>,
    @location(4) bary: vec3<f32>,
    @location(5) z_cam: f32,
    @location(6) surface: vec2<f32>,
};

const PI: f32 = 3.141592653589793;

fn unit3(v: vec3<f32>) -> vec3<f32> {
    return v * inverseSqrt(max(dot(v, v), 1e-12));
}

fn range_window(dist: f32, range: f32) -> f32 {
    if (range <= 0.0) {
        return 1.0;
    }
    if (dist >= range) {
        return 0.0;
    }
    let r = dist / range;
    let r2 = r * r;
    let w = clamp(1.0 - r2 * r2, 0.0, 1.0);
    return w * w;
}

fn eval_lambert_directional(albedo: vec3<f32>, n: vec3<f32>, travel_dir: vec3<f32>, color: vec3<f32>, irradiance: f32, shadow: f32) -> vec3<f32> {
    let ndl = max(dot(n, -unit3(travel_dir)), 0.0);
    return (albedo / PI) * color * (irradiance * ndl * shadow);
}

fn eval_lambert_point(albedo: vec3<f32>, pos: vec3<f32>, n: vec3<f32>, light_pos: vec3<f32>, color: vec3<f32>, power: f32, range: f32, shadow: f32) -> vec3<f32> {
    let to_l = light_pos - pos;
    let dist_sq = max(dot(to_l, to_l), 1e-12);
    let dist = sqrt(dist_sq);
    let l_dir = to_l / dist;
    let ndl = max(dot(n, l_dir), 0.0);
    let intensity = power / (4.0 * PI);
    let atten = intensity * range_window(dist, range) / dist_sq;
    return (albedo / PI) * color * (atten * ndl * shadow);
}

fn shade_lit(
    world_pos: vec3<f32>,
    world_normal: vec3<f32>,
    color: vec4<f32>,
    surface: vec2<f32>,
    front: bool,
    preview_mode: bool,
) -> vec3<f32> {
    let n = select(-unit3(world_normal), unit3(world_normal), front);
    let light_count = u32(uniforms.params.w + 0.5);
    if (!preview_mode && light_count == 0u) {
        let ndl = max(dot(n, unit3(uniforms.light_dir.xyz)), 0.0);
        return color.rgb * (0.25 + 0.75 * ndl);
    }
    let view = unit3(uniforms.eye.xyz - world_pos);
    let roughness = clamp(surface.x, 0.0, 1.0);
    let metallic = clamp(surface.y, 0.0, 1.0);
    let reflection = mix(vec3<f32>(0.04), color.rgb, metallic);
    var rgb = color.rgb * 0.18;
    for (var i = 0u; i < light_count; i += 1u) {
        let to_l = lights[i].position.xyz - world_pos;
        let dist_sq = dot(to_l, to_l);
        let l_dir = unit3(to_l);
        let ndl = max(dot(n, l_dir), 0.0);
        let atten = lights[i].color.w / (1.0 + 0.02 * dist_sq);
        let illum = lights[i].color.rgb * atten;
        if (preview_mode) {
            let half_v = unit3(l_dir + view);
            let spec = pow(max(dot(n, half_v), 0.0), mix(128.0, 4.0, roughness));
            rgb += color.rgb * ndl * illum * (1.0 - metallic) + spec * reflection * illum;
        } else {
            rgb += color.rgb * ndl * illum;
        }
    }
    return rgb;
}

@vertex fn vs(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) object_rgb: vec3<f32>,
    @location(4) bary: vec3<f32>,
    @location(5) uv: vec2<f32>,
    @location(6) surface: vec2<f32>,
) -> VertexOut {
    var out: VertexOut;
    let p4 = vec4<f32>(position, 1.0);
    out.clip = uniforms.view_projection * p4;
    let view_pos = uniforms.view * p4;
    out.world_pos = position;
    out.world_normal = normal;
    out.color = color;
    out.object_rgb = object_rgb;
    out.bary = bary;
    out.z_cam = -view_pos.z;
    out.surface = surface;
    return out;
}

@fragment fn fs(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let mode = u32(uniforms.params.z + 0.5);
    if (mode == 1u) {
        // unlit: linear base color, no lighting, no tone mapping
        return vec4<f32>(in.color.rgb, 1.0);
    }
    if (mode == 2u) {
        // depth: pack 16-bit linear camera-space depth into R (high byte) and G (low byte)
        let near = uniforms.params.x;
        let far = uniforms.params.y;
        let t = clamp((in.z_cam - near) / max(far - near, 1e-6), 0.0, 1.0);
        let q = u32(round(t * 65535.0));
        let hi = f32((q >> 8u) & 255u) / 255.0;
        let lo = f32(q & 255u) / 255.0;
        return vec4<f32>(hi, lo, 0.0, 1.0);
    }
    let n = select(-unit3(in.world_normal), unit3(in.world_normal), front);
    if (mode == 3u) {
        // normal: (n + 1) / 2 in linear space
        return vec4<f32>(clamp(n * 0.5 + 0.5, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }
    if (mode == 4u) {
        // object_id: exact un-antialiased RGB
        return vec4<f32>(in.object_rgb, 1.0);
    }
    if (mode == 5u) {
        // wireframe via screen-space barycentric derivatives
        let d = fwidth(in.bary);
        let edge = min(min(in.bary.x / max(d.x, 1e-6), in.bary.y / max(d.y, 1e-6)), in.bary.z / max(d.z, 1e-6));
        if (edge <= 1.0) {
            return vec4<f32>(235.0 / 255.0, 240.0 / 255.0, 248.0 / 255.0, 1.0);
        }
        return vec4<f32>(28.0 / 255.0, 32.0 / 255.0, 40.0 / 255.0, 1.0);
    }
    // color pass: linear HDR output to Rgba16Float
    let rgb = shade_lit(in.world_pos, in.world_normal, in.color, in.surface, front, false);
    return vec4<f32>(rgb, 1.0);
}

// Entry points for `preview::Renderer` using the compact 48-byte preview vertex layout.
@vertex fn vs_preview(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) surface: vec2<f32>,
) -> VertexOut {
    var out: VertexOut;
    let p4 = vec4<f32>(position, 1.0);
    out.clip = uniforms.view_projection * p4;
    out.world_pos = position;
    out.world_normal = normal;
    out.color = color;
    out.object_rgb = vec3<f32>(0.0);
    out.bary = vec3<f32>(0.0);
    out.z_cam = 0.0;
    out.surface = surface;
    return out;
}

@fragment fn fs_preview(in: VertexOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let rgb = shade_lit(in.world_pos, in.world_normal, in.color, in.surface, front, true);
    return vec4<f32>(rgb, in.color.a);
}
