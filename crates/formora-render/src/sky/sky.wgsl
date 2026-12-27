// Clean-room single-scattering physical sky + 3D noise cloud equirectangular shader.
// Coordinate frame: right-handed Z-up (+X East, +Y North, +Z Zenith).
// References: Bruneton & Neyret (2008), Hillaire (2020).

struct SkyUniforms {
    // xyz: rayleigh scattering (/m), w: rayleigh scale height (m)
    rayleigh: vec4<f32>,
    // x: mie scattering (/m), y: mie absorption (/m), z: mie scale height (m), w: mie g
    mie: vec4<f32>,
    // xyz: ozone absorption (/m), w: turbidity
    ozone: vec4<f32>,
    // x: earth radius (m), y: atmosphere radius (m), z: sun intensity, w: sun visibility
    planet: vec4<f32>,
    // xyz: unit sun direction, w: cloud coverage (0..1)
    sun_and_coverage: vec4<f32>,
    // x: cloud altitude (m), y: cloud thickness (m), z: cloud density, w: cloud seed (u32 bits as f32)
    cloud: vec4<f32>,
    // x: wind offset x (m), y: wind offset y (m), z: fog density (/m), w: at_s (s)
    wind_and_fog: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: SkyUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

const PI: f32 = 3.141592653589793;
const TAU: f32 = 6.283185307179586;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var out: VsOut;
    // Fullscreen triangle covering [-1, 1]^2.
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn ray_sphere(origin: vec3<f32>, dir: vec3<f32>, radius: f32) -> vec2<f32> {
    let b = dot(origin, dir);
    let c = dot(origin, origin) - radius * radius;
    let disc = b * b - c;
    if (disc < 0.0) {
        return vec2<f32>(-1.0, -1.0);
    }
    let s = sqrt(disc);
    return vec2<f32>(-b - s, -b + s);
}

fn atmo_densities(h_raw: f32) -> vec3<f32> {
    let h = max(h_raw, 0.0);
    let dr = exp(-h / u.rayleigh.w);
    let dm = exp(-h / u.mie.z) * u.ozone.w;
    let do_ = max(0.0, 1.0 - abs(h - 25000.0) / 15000.0);
    return vec3<f32>(dr, dm, do_);
}

fn optical_depth(origin: vec3<f32>, dir: vec3<f32>, t_max: f32, steps: i32) -> vec3<f32> {
    if (t_max <= 0.0) {
        return vec3<f32>(0.0);
    }
    let dt = t_max / f32(steps);
    let mie_ext = u.mie.x + u.mie.y;
    var sum_r = 0.0;
    var sum_m = 0.0;
    var sum_o = 0.0;
    for (var i = 0; i < steps; i = i + 1) {
        let t = (f32(i) + 0.5) * dt;
        let p = origin + dir * t;
        let h = length(p) - u.planet.x;
        let d = atmo_densities(h);
        sum_r = sum_r + d.x;
        sum_m = sum_m + d.y;
        sum_o = sum_o + d.z;
    }
    return dt * (u.rayleigh.xyz * sum_r + vec3<f32>(mie_ext * sum_m) + u.ozone.xyz * sum_o);
}

fn hash_u32(v_in: u32) -> u32 {
    var v = v_in;
    v = (v ^ (v >> 16u)) * 0x7feb352du;
    v = (v ^ (v >> 15u)) * 0x846ca68bu;
    return v ^ (v >> 16u);
}

fn hash3(ix: i32, iy: i32, iz: i32, seed: u32) -> f32 {
    let h = hash_u32(bitcast<u32>(ix) * 0x9e3779b1u ^ bitcast<u32>(iy) * 0x85ebca77u ^ bitcast<u32>(iz) * 0xc2b2ae3du ^ seed);
    return f32(h >> 8u) * (1.0 / 16777216.0);
}

fn smooth01(t: f32) -> f32 {
    let c = clamp(t, 0.0, 1.0);
    return c * c * (3.0 - 2.0 * c);
}

fn value_noise_3d(p: vec3<f32>, seed: u32) -> f32 {
    let fp = floor(p);
    let ix = i32(fp.x);
    let iy = i32(fp.y);
    let iz = i32(fp.z);
    let f = p - fp;
    let ux = smooth01(f.x);
    let uy = smooth01(f.y);
    let uz = smooth01(f.z);

    let c000 = hash3(ix, iy, iz, seed);
    let c100 = hash3(ix + 1, iy, iz, seed);
    let c010 = hash3(ix, iy + 1, iz, seed);
    let c110 = hash3(ix + 1, iy + 1, iz, seed);
    let c001 = hash3(ix, iy, iz + 1, seed);
    let c101 = hash3(ix + 1, iy, iz + 1, seed);
    let c011 = hash3(ix, iy + 1, iz + 1, seed);
    let c111 = hash3(ix + 1, iy + 1, iz + 1, seed);

    let x00 = mix(c000, c100, ux);
    let x10 = mix(c010, c110, ux);
    let x01 = mix(c001, c101, ux);
    let x11 = mix(c011, c111, ux);
    let y0 = mix(x00, x10, uy);
    let y1 = mix(x01, x11, uy);
    return mix(y0, y1, uz);
}

fn cloud_transmittance(dir: vec3<f32>) -> f32 {
    let cov = clamp(u.sun_and_coverage.w, 0.0, 1.0);
    if (cov <= 0.0 || dir.z <= 0.0) {
        return 1.0;
    }
    let t_hit = u.cloud.x / max(dir.z, 0.02);
    let inv_scale = 1.0 / 2500.0;
    let p = vec3<f32>(
        (dir.x * t_hit - u.wind_and_fog.x) * inv_scale,
        (dir.y * t_hit - u.wind_and_fog.y) * inv_scale,
        (u.cloud.x + u.cloud.y * 0.5) * inv_scale,
    );
    let base_seed = bitcast<u32>(u.cloud.w);
    var sum = 0.0;
    var amp = 0.5;
    var freq = 1.0;
    var norm = 0.0;
    for (var o = 0u; o < 4u; o = o + 1u) {
        sum = sum + amp * value_noise_3d(p * freq, base_seed + o * 0x9e3779b9u);
        norm = norm + amp;
        freq = freq * 2.02;
        amp = amp * 0.5;
    }
    let n = clamp(sum / norm, 0.0, 1.0);
    let shaped = clamp((n - 0.25) / 0.5, 0.0, 1.0);
    let threshold = 1.0 - cov;
    let raw = clamp((shaped - threshold) / max(1.0 - threshold, 1e-4), 0.0, 1.0);
    let density_factor = smooth01(raw) * cov;
    let path_factor = min(1.0 / max(dir.z, 0.15), 4.0);
    let tau = u.cloud.z * density_factor * path_factor;
    return clamp(exp(-max(tau, 0.0)), 0.0, 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Map equirectangular UV to Z-up direction: u clockwise from North (+Y), v=0 zenith (+Z).
    let az = in.uv.x * TAU;
    let theta = in.uv.y * PI;
    let sin_t = sin(theta);
    let dir = normalize(vec3<f32>(sin_t * sin(az), sin_t * cos(az), cos(theta)));
    let sun_dir = normalize(u.sun_and_coverage.xyz);

    let re = u.planet.x;
    let ra = u.planet.y;
    let origin = vec3<f32>(0.0, 0.0, re + 1.0);
    let top_hit = ray_sphere(origin, dir, ra);
    if (top_hit.y <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let ground_hit = ray_sphere(origin, dir, re);
    let hits_ground = ground_hit.x > 0.0;
    let t_max = select(top_hit.y, ground_hit.x, hits_ground);

    let cos_theta = clamp(dot(dir, sun_dir), -1.0, 1.0);
    let phase_r = 3.0 / (16.0 * PI) * (1.0 + cos_theta * cos_theta);
    let g = u.mie.w;
    let denom = max(1.0 + g * g - 2.0 * g * cos_theta, 1e-6);
    let phase_m = (1.0 - g * g) / (4.0 * PI * denom * sqrt(denom));

    let mie_ext = u.mie.x + u.mie.y;
    let steps = 24;
    let dt = t_max / f32(steps);
    var t_view = vec3<f32>(1.0);
    var accum = vec3<f32>(0.0);

    for (var i = 0; i < steps; i = i + 1) {
        let t = (f32(i) + 0.5) * dt;
        let p = origin + dir * t;
        let h = length(p) - re;
        let d = atmo_densities(h);
        let sigma_t = u.rayleigh.xyz * d.x + vec3<f32>(mie_ext * d.y) + u.ozone.xyz * d.z;
        let step_t = exp(-sigma_t * dt);

        let sun_ground = ray_sphere(p, sun_dir, re);
        let sun_blocked = sun_ground.x > 0.0 || (sun_ground.y > 0.0 && dot(p, sun_dir) < 0.0);
        if (!sun_blocked) {
            let sun_top = ray_sphere(p, sun_dir, ra);
            if (sun_top.y > 0.0) {
                let tau_sun = optical_depth(p, sun_dir, sun_top.y, 12);
                let t_sun = exp(-tau_sun);
                let scatter = u.rayleigh.xyz * (d.x * phase_r) + vec3<f32>(u.mie.x * d.y * phase_m);
                let s_in = scatter * t_sun * (u.planet.z * u.planet.w);
                let safe_sigma = max(sigma_t, vec3<f32>(1e-12));
                let factor = select(vec3<f32>(dt), (vec3<f32>(1.0) - step_t) / safe_sigma, sigma_t > vec3<f32>(1e-12));
                accum = accum + t_view * s_in * factor;
            }
        }
        t_view = t_view * step_t;
    }

    if (hits_ground) {
        let sun_up = max(sun_dir.z, 0.0);
        accum = accum + t_view * vec3<f32>(0.08 * sun_up * u.planet.z * u.planet.w / PI);
    }

    let ct = cloud_transmittance(dir);
    if (ct < 1.0 && dir.z > 0.0) {
        let sun_lift = max(sun_dir.z, 0.0);
        let cloud_rad = (0.15 + 0.85 * sun_lift) * u.planet.z * 0.12 * (0.4 + 0.6 * u.planet.w);
        accum = accum * ct + vec3<f32>(cloud_rad * (1.0 - ct));
    }

    // Clamp cleanly to finite Rgba16Float HDR range.
    let clamped = clamp(accum, vec3<f32>(0.0), vec3<f32>(65000.0));
    return vec4<f32>(clamped, 1.0);
}
