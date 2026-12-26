// Conservative Hi-Z max-depth pyramid reduction (DirectX/wgpu depth z in [0, 1]).
// Two entry points:
// - `copy_depth_to_hiz`: copies mip 0 from a `texture_depth_2d` into `r32float` storage texture.
// - `downsample_hiz`: computes next mip taking max over 2x2 (plus border texels on odd source sizes).

struct HiZParams {
    src_size: vec2<u32>,
    dst_size: vec2<u32>,
};

@group(0) @binding(0) var<uniform> params: HiZParams;
@group(0) @binding(1) var src_depth: texture_depth_2d;
@group(0) @binding(2) var dst_hiz: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8, 1)
fn copy_depth_to_hiz(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.dst_size.x || gid.y >= params.dst_size.y) {
        return;
    }
    let sx = min(gid.x, params.src_size.x - 1u);
    let sy = min(gid.y, params.src_size.y - 1u);
    let d = textureLoad(src_depth, vec2<i32>(i32(sx), i32(sy)), 0);
    textureStore(dst_hiz, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(d, 0.0, 0.0, 1.0));
}

@group(1) @binding(0) var src_hiz: texture_2d<f32>;

@compute @workgroup_size(8, 8, 1)
fn downsample_hiz(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.dst_size.x || gid.y >= params.dst_size.y) {
        return;
    }
    let max_x = i32(params.src_size.x) - 1;
    let max_y = i32(params.src_size.y) - 1;
    let base = vec2<i32>(i32(gid.x * 2u), i32(gid.y * 2u));
    let extra_x = (params.src_size.x & 1u) != 0u && gid.x + 1u == params.dst_size.x;
    let extra_y = (params.src_size.y & 1u) != 0u && gid.y + 1u == params.dst_size.y;
    let span_x = select(2, 3, extra_x);
    let span_y = select(2, 3, extra_y);

    var m = 0.0;
    for (var dy = 0; dy < 3; dy = dy + 1) {
        if (dy >= span_y) {
            break;
        }
        let py = clamp(base.y + dy, 0, max_y);
        for (var dx = 0; dx < 3; dx = dx + 1) {
            if (dx >= span_x) {
                break;
            }
            let px = clamp(base.x + dx, 0, max_x);
            let d = textureLoad(src_hiz, vec2<i32>(px, py), 0).x;
            m = max(m, d);
        }
    }
    textureStore(dst_hiz, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(m, 0.0, 0.0, 1.0));
}
