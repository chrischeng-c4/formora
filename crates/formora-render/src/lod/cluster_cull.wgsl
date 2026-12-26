// Cluster LOD GPU compute culling pass.
// Order: 1) Gribb-Hartmann frustum culling (wgpu/DX z in [0, 1])
//        2) Exact DAG LOD error cut predicate matching `lod.cut` (self_px <= pixel_error < parent_px)
//        3) Conservative two-phase Hi-Z occlusion test
//        4) Deterministic slot-indexed DrawIndirectArgs emission + commutative atomic stats

const FLAG_PARENT_INF: u32 = 1u;
const STATE_CULLED: u32 = 0u;
const STATE_DRAWN: u32 = 1u;
const STATE_PENDING_PHASE2: u32 = 2u;
const MAX_VISIBLE_CLUSTERS: u32 = 1000000u;

struct CullUniforms {
    view_projection: mat4x4<f32>,
    frustum: array<vec4<f32>, 6>,
    cam_pos: vec4<f32>,      // xyz: camera position, w: proj_y
    params: vec4<f32>,       // x: pixel_error, y: height, z: width, w: is_ortho
    counts: vec4<u32>,       // x: cluster_count, y: phase (0 or 1), z: occlusion_enabled, w: hiz_mip_count
    hiz_size: vec4<u32>,     // x: hiz_width, y: hiz_height, z: has_occluder_depth, w: reserved
};

struct ClusterDesc {
    self_sphere: vec4<f32>,   // xyz: world center, w: world radius
    parent_sphere: vec4<f32>, // xyz: world center, w: world radius
    errors: vec4<f32>,        // x: self_error_w, y: parent_error_w, z: reserved, w: reserved
    info: vec4<u32>,          // x: first_vertex, y: vertex_count, z: flags, w: tri_count
};

struct DrawIndirectArgs {
    vertex_count: u32,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
};

struct CullStats {
    clusters_drawn: atomic<u32>,
    triangles_drawn: atomic<u32>,
    overflow: atomic<u32>,
    reserved: u32,
};

@group(0) @binding(0) var<uniform> u: CullUniforms;
@group(0) @binding(1) var<storage, read> clusters: array<ClusterDesc>;
@group(0) @binding(2) var<storage, read_write> indirect_args: array<DrawIndirectArgs>;
@group(0) @binding(3) var<storage, read_write> cluster_state: array<u32>;
@group(0) @binding(4) var<storage, read_write> stats: CullStats;
@group(0) @binding(5) var hiz_tex: texture_2d<f32>;

fn sphere_in_frustum(center: vec3<f32>, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let plane = u.frustum[i];
        if (dot(plane.xyz, center) + plane.w < -radius) {
            return false;
        }
    }
    return true;
}

fn projected_error_px(error_w: f32, sphere: vec4<f32>, is_inf: bool) -> f32 {
    if (is_inf) {
        return 1e38;
    }
    if (error_w <= 0.0) {
        return 0.0;
    }
    let half_h_proj_y = (u.params.y * 0.5) * u.cam_pos.w;
    if (u.params.w > 0.5) {
        return error_w * half_h_proj_y;
    }
    let dist = length(u.cam_pos.xyz - sphere.xyz) - sphere.w;
    if (dist <= 1e-6) {
        return 1e38;
    }
    return (error_w / dist) * half_h_proj_y;
}

fn is_occluded_hiz(center: vec3<f32>, radius: f32) -> bool {
    if (u.hiz_size.z == 0u || u.counts.w == 0u) {
        return false;
    }
    let lo = center - vec3<f32>(radius);
    let hi = center + vec3<f32>(radius);

    var u_min = 1.0;
    var u_max = 0.0;
    var v_min = 1.0;
    var v_max = 0.0;
    var z_min = 1.0;

    for (var xi = 0u; xi < 2u; xi = xi + 1u) {
        for (var yi = 0u; yi < 2u; yi = yi + 1u) {
            for (var zi = 0u; zi < 2u; zi = zi + 1u) {
                let p = vec3<f32>(
                    select(lo.x, hi.x, xi != 0u),
                    select(lo.y, hi.y, yi != 0u),
                    select(lo.z, hi.z, zi != 0u),
                );
                let clip = u.view_projection * vec4<f32>(p, 1.0);
                if (clip.w <= 1e-6) {
                    // Crosses near plane or behind eye: conservatively keep visible.
                    return false;
                }
                let ndc = clip.xyz / clip.w;
                let uu = clamp(0.5 + 0.5 * ndc.x, 0.0, 1.0);
                let vv = clamp(0.5 - 0.5 * ndc.y, 0.0, 1.0);
                let zz = clamp(ndc.z, 0.0, 1.0);
                u_min = min(u_min, uu);
                u_max = max(u_max, uu);
                v_min = min(v_min, vv);
                v_max = max(v_max, vv);
                z_min = min(z_min, zz);
            }
        }
    }

    let fw = f32(u.hiz_size.x);
    let fh = f32(u.hiz_size.y);
    let span_px = max((u_max - u_min) * fw, (v_max - v_min) * fh);
    let raw_mip = u32(max(ceil(log2(max(span_px, 1.0))), 0.0));
    let mip = min(raw_mip, u.counts.w - 1u);

    let mip_w = max(u.hiz_size.x >> mip, 1u);
    let mip_h = max(u.hiz_size.y >> mip, 1u);
    // Map UVs to mip-0 pixel indices first, then shift right by `mip`, so odd-width/height
    // border texels folded into the last reduced texel are never skipped.
    let px0 = min(u32(floor(u_min * fw)), u.hiz_size.x - 1u);
    let px1 = min(u32(floor(u_max * fw)), u.hiz_size.x - 1u);
    let py0 = min(u32(floor(v_min * fh)), u.hiz_size.y - 1u);
    let py1 = min(u32(floor(v_max * fh)), u.hiz_size.y - 1u);
    let x0 = i32(min(px0 >> mip, mip_w - 1u));
    let x1 = i32(min(px1 >> mip, mip_w - 1u));
    let y0 = i32(min(py0 >> mip, mip_h - 1u));
    let y1 = i32(min(py1 >> mip, mip_h - 1u));

    var max_depth = 0.0;
    for (var py = y0; py <= y1; py = py + 1) {
        for (var px = x0; px <= x1; px = px + 1) {
            let d = textureLoad(hiz_tex, vec2<i32>(px, py), i32(mip)).x;
            max_depth = max(max_depth, d);
        }
    }
    return z_min > max_depth + 1e-5;
}

@compute @workgroup_size(64, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= u.counts.x) {
        return;
    }

    let c = clusters[idx];
    let phase = u.counts.y;
    let occlusion_on = u.counts.z != 0u;

    if (phase == 0u) {
        // Phase 1: reset slot deterministically.
        indirect_args[idx] = DrawIndirectArgs(0u, 0u, c.info.x, idx);
        cluster_state[idx] = STATE_CULLED;

        // 1. Frustum cull.
        if (!sphere_in_frustum(c.self_sphere.xyz, c.self_sphere.w)) {
            return;
        }
        // 2. DAG LOD cut predicate matching `lod.cut` exactly.
        let parent_inf = (c.info.z & FLAG_PARENT_INF) != 0u;
        let self_px = projected_error_px(c.errors.x, c.self_sphere, false);
        let parent_px = projected_error_px(c.errors.y, c.parent_sphere, parent_inf);
        if (!(self_px <= u.params.x && parent_px > u.params.x)) {
            return;
        }
        // 3. Phase 1 Hi-Z occlusion test against static occluders.
        if (occlusion_on && is_occluded_hiz(c.self_sphere.xyz, c.self_sphere.w)) {
            cluster_state[idx] = STATE_PENDING_PHASE2;
            return;
        }
        // Emit deterministic indirect draw args.
        let prev = atomicAdd(&stats.clusters_drawn, 1u);
        if (prev >= MAX_VISIBLE_CLUSTERS) {
            atomicStore(&stats.overflow, 1u);
            return;
        }
        atomicAdd(&stats.triangles_drawn, c.info.w);
        cluster_state[idx] = STATE_DRAWN;
        indirect_args[idx] = DrawIndirectArgs(c.info.y, 1u, c.info.x, idx);
    } else {
        // Phase 2: re-test only pending clusters against updated depth pyramid.
        if (cluster_state[idx] != STATE_PENDING_PHASE2) {
            indirect_args[idx] = DrawIndirectArgs(0u, 0u, c.info.x, idx);
            return;
        }
        if (occlusion_on && is_occluded_hiz(c.self_sphere.xyz, c.self_sphere.w)) {
            indirect_args[idx] = DrawIndirectArgs(0u, 0u, c.info.x, idx);
            cluster_state[idx] = STATE_CULLED;
            return;
        }
        let prev = atomicAdd(&stats.clusters_drawn, 1u);
        if (prev >= MAX_VISIBLE_CLUSTERS) {
            atomicStore(&stats.overflow, 1u);
            indirect_args[idx] = DrawIndirectArgs(0u, 0u, c.info.x, idx);
            return;
        }
        atomicAdd(&stats.triangles_drawn, c.info.w);
        cluster_state[idx] = STATE_DRAWN;
        indirect_args[idx] = DrawIndirectArgs(c.info.y, 1u, c.info.x, idx);
    }
}
