struct GBufferFrame {
    view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> frame: GBufferFrame;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) view_normal: vec3<f32>,
};

@vertex fn vs(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
) -> VsOut {
    var out: VsOut;
    out.clip = frame.view_proj * vec4<f32>(position, 1.0);
    out.view_normal = (frame.view * vec4<f32>(normal, 0.0)).xyz;
    return out;
}

@fragment fn fs(in: VsOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let len = max(length(in.view_normal), 1e-6);
    var n = in.view_normal / len;
    if !front {
        n = -n;
    }
    return vec4<f32>(n * 0.5 + 0.5, 1.0);
}
