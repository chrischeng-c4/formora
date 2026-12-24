@group(0) @binding(0) var ao_tex: texture_2d<f32>;
@group(0) @binding(1) var depth_tex: texture_depth_2d;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
};

@vertex fn vs(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VsOut;
    out.clip = vec4<f32>(pos[vid], 0.0, 1.0);
    return out;
}

@fragment fn fs(in: VsOut) -> @location(0) f32 {
    let dims = vec2<i32>(textureDimensions(ao_tex));
    let center = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let c_depth = textureLoad(depth_tex, center, 0);
    if c_depth <= 1e-6 {
        return 1.0;
    }

    var sum = 0.0;
    var w_sum = 0.0;
    for (var dy = -2; dy <= 2; dy += 1) {
        for (var dx = -2; dx <= 2; dx += 1) {
            let p = clamp(center + vec2<i32>(dx, dy), vec2<i32>(0), dims - vec2<i32>(1));
            let s_depth = textureLoad(depth_tex, p, 0);
            let depth_diff = abs(s_depth - c_depth) / max(c_depth, 1e-5);
            let edge_w = exp(-depth_diff * 45.0);
            let spatial_w = exp(-f32(dx * dx + dy * dy) * 0.16);
            let w = edge_w * spatial_w;
            sum += textureLoad(ao_tex, p, 0).r * w;
            w_sum += w;
        }
    }
    return sum / max(w_sum, 1e-5);
}
