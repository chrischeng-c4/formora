struct PostParams {
    exposure_and_flags: vec4<f32>,
};

@group(0) @binding(0) var hdr_tex: texture_2d<f32>;
@group(0) @binding(1) var hdr_sampler: sampler;
@group(0) @binding(2) var<uniform> post: PostParams;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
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
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

// AgX is by Troy Sobotka. This 6th-order fit of its contrast curve and the two
// matrices follow Benjamin Wrensch's published "Minimal AgX" (MIT, see NOTICE).
fn agx_default_contrast_approx(x: vec3<f32>) -> vec3<f32> {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2
        - 40.14 * x4 * x
        + 31.96 * x4
        - 6.868 * x2 * x
        + 0.4298 * x2
        + 0.1191 * x
        - 0.00232;
}

fn agx_tone_map(linear_in: vec3<f32>) -> vec3<f32> {
    let agx_inset = mat3x3<f32>(
        vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
        vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
        vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104)
    );
    let agx_outset = mat3x3<f32>(
        vec3<f32>(1.19687900512017, -0.0528968517574562, -0.0529716355144438),
        vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
        vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116)
    );

    let min_ev = -12.47393;
    let max_ev = 4.026069;

    var val = agx_inset * max(linear_in, vec3<f32>(0.0));
    val = max(val, vec3<f32>(1e-10));
    val = log2(val);
    val = clamp((val - min_ev) / (max_ev - min_ev), vec3<f32>(0.0), vec3<f32>(1.0));
    val = agx_default_contrast_approx(val);
    val = clamp(agx_outset * val, vec3<f32>(0.0), vec3<f32>(1.0));

    // AgX Medium-High Contrast look punch approximation
    let luma = dot(val, vec3<f32>(0.2126, 0.7152, 0.0722));
    let sat = 1.08;
    val = clamp(vec3<f32>(luma) + sat * (val - vec3<f32>(luma)), vec3<f32>(0.0), vec3<f32>(1.0));
    return pow(val, vec3<f32>(1.06));
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
    let hdr = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    let exposed = hdr * exp2(post.exposure_and_flags.x);
    let agx_srgb = agx_tone_map(exposed);
    // Hardware Rgba8UnormSrgb/Bgra8UnormSrgb attachment encodes linear -> sRGB on store.
    return vec4<f32>(srgb_to_linear(agx_srgb), 1.0);
}
