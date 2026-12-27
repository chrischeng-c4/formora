// Indirect draw shader for cluster LOD geometry.
// Matches `core/unified.wgsl` vertex attributes and pass encodings.

struct Uniforms {
    view_projection: mat4x4<f32>,
    view: mat4x4<f32>,
    eye: vec4<f32>,
    params: vec4<f32>,     // x: near, y: far, z: pass_mode, w: light_count
    light_dir: vec4<f32>,
};

struct Light {
    position: vec4<f32>,
    color: vec4<f32>,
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

fn unit3(v: vec3<f32>) -> vec3<f32> {
    return v * inverseSqrt(max(dot(v, v), 1e-12));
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
        return vec4<f32>(in.color.rgb, 1.0);
    }
    if (mode == 2u) {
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
        return vec4<f32>(clamp(n * 0.5 + 0.5, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }
    if (mode == 4u) {
        return vec4<f32>(in.object_rgb, 1.0);
    }
    if (mode == 5u) {
        let d = fwidth(in.bary);
        let edge = min(min(in.bary.x / max(d.x, 1e-6), in.bary.y / max(d.y, 1e-6)), in.bary.z / max(d.z, 1e-6));
        if (edge <= 1.0) {
            return vec4<f32>(235.0 / 255.0, 240.0 / 255.0, 248.0 / 255.0, 1.0);
        }
        return vec4<f32>(28.0 / 255.0, 32.0 / 255.0, 40.0 / 255.0, 1.0);
    }
    let light_count = u32(uniforms.params.w + 0.5);
    if (light_count == 0u) {
        let ndl = max(dot(n, unit3(uniforms.light_dir.xyz)), 0.0);
        return vec4<f32>(in.color.rgb * (0.25 + 0.75 * ndl), 1.0);
    }
    var rgb = in.color.rgb * 0.18;
    for (var i = 0u; i < light_count; i = i + 1u) {
        let to_l = lights[i].position.xyz - in.world_pos;
        let dist_sq = dot(to_l, to_l);
        let l_dir = unit3(to_l);
        let ndl = max(dot(n, l_dir), 0.0);
        let atten = lights[i].color.w / (1.0 + 0.02 * dist_sq);
        rgb = rgb + in.color.rgb * ndl * lights[i].color.rgb * atten;
    }
    return vec4<f32>(rgb, 1.0);
}
