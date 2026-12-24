struct ShadowFrame {
    light_view_proj: mat4x4<f32>,
};

struct ShadowMat {
    alpha_cutoff: vec4<f32>,
};

@group(0) @binding(0) var<uniform> frame: ShadowFrame;
@group(1) @binding(0) var base_tex: texture_2d<f32>;
@group(1) @binding(1) var base_sampler: sampler;
@group(1) @binding(2) var<uniform> mat_info: ShadowMat;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs(
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
) -> VsOut {
    var out: VsOut;
    out.clip = frame.light_view_proj * vec4<f32>(position, 1.0);
    out.uv = uv;
    return out;
}

@fragment fn fs(in: VsOut) {
    let alpha = textureSample(base_tex, base_sampler, in.uv).a * mat_info.alpha_cutoff.x;
    if mat_info.alpha_cutoff.y > 0.5 && alpha < mat_info.alpha_cutoff.z {
        discard;
    }
}
