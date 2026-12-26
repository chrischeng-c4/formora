//! Clean-room layered PBR BRDF implemented from published literature:
//! - Trowbridge-Reitz / GGX NDF (Walter et al., 2007)
//! - Height-correlated Smith masking-shadowing G2 (Heitz, 2014)
//! - Multiple-scattering energy compensation (Kulla & Conty, 2017; Turquin, 2019)
//! - Energy-conserving layered clearcoat & Charlie sheen (Conty & Kulla, 2017)
//!
//! Uses `libm` transcendental functions for deterministic cross-platform evaluation.
use std::f64::consts::PI;
use std::sync::OnceLock;

const MIN_ALPHA: f64 = 0.002;
const LUT_MU: usize = 32;
const LUT_ALPHA: usize = 32;

/// Material parameters for layered PBR BRDF evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrdfParams {
    pub base_color: [f64; 3],
    pub metallic: f64,
    pub roughness: f64,
    pub ior: f64,
    pub coat: f64,
    pub coat_roughness: f64,
    pub sheen: f64,
    pub transmission: f64,
}

impl Default for BrdfParams {
    fn default() -> Self {
        Self {
            base_color: [0.5, 0.5, 0.5],
            metallic: 0.0,
            roughness: 0.5,
            ior: 1.5,
            coat: 0.0,
            coat_roughness: 0.04,
            sheen: 0.0,
            transmission: 0.0,
        }
    }
}

/// Precomputed directional-hemispherical albedo tables for GGX + height-correlated Smith G2.
struct GgxAlbedoLut {
    e: [f64; LUT_MU * LUT_ALPHA],
    e_f: [f64; LUT_MU * LUT_ALPHA],
    e_avg: [f64; LUT_ALPHA],
    e_f_avg: [f64; LUT_ALPHA],
}

fn ggx_lut() -> &'static GgxAlbedoLut {
    static LUT: OnceLock<GgxAlbedoLut> = OnceLock::new();
    LUT.get_or_init(build_ggx_lut)
}

fn build_ggx_lut() -> GgxAlbedoLut {
    let mut e = [0.0; LUT_MU * LUT_ALPHA];
    let mut e_f = [0.0; LUT_MU * LUT_ALPHA];
    let mut e_avg = [0.0; LUT_ALPHA];
    let mut e_f_avg = [0.0; LUT_ALPHA];

    let n_u1 = 32usize;
    let n_u2 = 24usize;
    let inv_n = 1.0 / ((n_u1 * n_u2) as f64);

    for ia in 0..LUT_ALPHA {
        let r = (ia as f64 + 0.5) / (LUT_ALPHA as f64);
        let alpha = (r * r).max(MIN_ALPHA);
        let mut avg = 0.0;
        let mut avg_f = 0.0;
        let mut norm_w = 0.0;

        for im in 0..LUT_MU {
            let t = (im as f64 + 0.5) / (LUT_MU as f64);
            let ndotv = (t * t).max(1e-3);
            let vx = libm::sqrt((1.0 - ndotv * ndotv).max(0.0));
            let vz = ndotv;

            // Stratified GGX VNDF importance sampling (Heitz, 2018):
            // exact even at grazing angles (ndotv -> 0) and low roughness (alpha -> 0.002).
            let mut sum_e = 0.0;
            let mut sum_ef = 0.0;
            let g1_v = 1.0 / (1.0 + smith_ggx_lambda(ndotv, alpha));
            // Transform view direction to hemisphere configuration.
            let vh_len = libm::sqrt((alpha * vx) * (alpha * vx) + vz * vz).max(1e-12);
            let vhx = (alpha * vx) / vh_len;
            let vhz = vz / vh_len;
            // Orthonormal basis: T1 = (0, 1, 0), T2 = (-vhz, 0, vhx), Vh = (vhx, 0, vhz).
            for j1 in 0..n_u1 {
                let u1 = (j1 as f64 + 0.5) / (n_u1 as f64);
                let rad = libm::sqrt(u1);
                for j2 in 0..n_u2 {
                    let u2 = (j2 as f64 + 0.5) / (n_u2 as f64);
                    let phi = 2.0 * PI * u2;
                    let tx = rad * libm::cos(phi);
                    let mut ty = rad * libm::sin(phi);
                    let s = 0.5 * (1.0 + vhz);
                    ty = (1.0 - s) * libm::sqrt((1.0 - tx * tx).max(0.0)) + s * ty;
                    let tz = libm::sqrt((1.0 - tx * tx - ty * ty).max(0.0));
                    // Basis: T1 = (0, 1, 0), T2 = (-vhz, 0, vhx), Vh = (vhx, 0, vhz).
                    let nhx = tx * 0.0 + ty * (-vhz) + tz * vhx;
                    let nhy = tx * 1.0 + ty * 0.0 + tz * 0.0;
                    let nhz = tx * 0.0 + ty * vhx + tz * vhz;
                    // Transform back to ellipsoid configuration.
                    let hx_u = alpha * nhx;
                    let hy_u = alpha * nhy;
                    let hz_u = nhz.max(0.0);
                    let hlen = libm::sqrt((hx_u * hx_u + hy_u * hy_u + hz_u * hz_u).max(1e-18));
                    let hx = hx_u / hlen;
                    let hy = hy_u / hlen;
                    let hz = hz_u / hlen;
                    let _ = hy;
                    let vdoth = vx * hx + vz * hz;
                    if vdoth <= 0.0 {
                        continue;
                    }
                    let lz = 2.0 * vdoth * hz - vz;
                    if lz <= 0.0 {
                        continue;
                    }
                    let g2 = smith_ggx_g2(ndotv, lz, alpha);
                    let w = g2 / g1_v.max(1e-12);
                    let fresnel_term = libm::pow((1.0 - vdoth).clamp(0.0, 1.0), 5.0);
                    sum_e += w;
                    sum_ef += w * fresnel_term;
                }
            }
            let e_val = (sum_e * inv_n).clamp(0.0, 1.0);
            let ef_val = (sum_ef * inv_n).clamp(0.0, e_val);
            e[ia * LUT_MU + im] = e_val;
            e_f[ia * LUT_MU + im] = ef_val;
            let weight = ndotv * t;
            avg += e_val * weight;
            avg_f += ef_val * weight;
            norm_w += weight;
        }
        e_avg[ia] = (avg / norm_w).clamp(0.0, 0.9999);
        e_f_avg[ia] = (avg_f / norm_w).clamp(0.0, e_avg[ia]);
    }

    GgxAlbedoLut {
        e,
        e_f,
        e_avg,
        e_f_avg,
    }
}

fn sample_lut_2d(table: &[f64; LUT_MU * LUT_ALPHA], mu: f64, roughness: f64) -> f64 {
    let t = libm::sqrt(mu.clamp(0.0, 1.0));
    let u = (t * (LUT_MU as f64) - 0.5).clamp(0.0, (LUT_MU - 1) as f64);
    let v =
        (roughness.clamp(0.0, 1.0) * (LUT_ALPHA as f64) - 0.5).clamp(0.0, (LUT_ALPHA - 1) as f64);
    let i0 = u as usize;
    let i1 = (i0 + 1).min(LUT_MU - 1);
    let j0 = v as usize;
    let j1 = (j0 + 1).min(LUT_ALPHA - 1);
    let fu = u - (i0 as f64);
    let fv = v - (j0 as f64);

    let a = table[j0 * LUT_MU + i0] * (1.0 - fu) + table[j0 * LUT_MU + i1] * fu;
    let b = table[j1 * LUT_MU + i0] * (1.0 - fu) + table[j1 * LUT_MU + i1] * fu;
    a * (1.0 - fv) + b * fv
}

fn sample_lut_1d(table: &[f64; LUT_ALPHA], roughness: f64) -> f64 {
    let v =
        (roughness.clamp(0.0, 1.0) * (LUT_ALPHA as f64) - 0.5).clamp(0.0, (LUT_ALPHA - 1) as f64);
    let j0 = v as usize;
    let j1 = (j0 + 1).min(LUT_ALPHA - 1);
    let fv = v - (j0 as f64);
    table[j0] * (1.0 - fv) + table[j1] * fv
}

/// GGX / Trowbridge-Reitz normal distribution function (Walter et al., 2007).
#[inline]
pub fn ggx_d(ndoth: f64, alpha: f64) -> f64 {
    let a2 = alpha * alpha;
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    a2 / (PI * denom * denom).max(1e-18)
}

/// Smith GGX lambda masking function (Heitz, 2014).
#[inline]
pub fn smith_ggx_lambda(ndotx: f64, alpha: f64) -> f64 {
    let m = ndotx.max(1e-5);
    let a2 = alpha * alpha;
    0.5 * (-1.0 + libm::sqrt(1.0 + a2 * (1.0 - m * m) / (m * m)))
}

/// Height-correlated Smith GGX masking-shadowing G2 (Heitz, 2014).
#[inline]
pub fn smith_ggx_g2(ndotv: f64, ndotl: f64, alpha: f64) -> f64 {
    1.0 / (1.0 + smith_ggx_lambda(ndotv, alpha) + smith_ggx_lambda(ndotl, alpha))
}

/// Single-scattering specular geometric term `D * G2 / (4 * NdotV * NdotL)`.
#[inline]
pub fn ggx_specular_term(ndotv: f64, ndotl: f64, ndoth: f64, alpha: f64) -> f64 {
    ggx_d(ndoth, alpha) * smith_ggx_g2(ndotv, ndotl, alpha) / (4.0 * ndotv * ndotl).max(1e-12)
}

/// Dielectric normal-incidence reflectance from index of refraction.
#[inline]
pub fn ior_to_f0(ior: f64) -> f64 {
    let eta = ior.max(1.0);
    let r = (eta - 1.0) / (eta + 1.0);
    r * r
}

/// Layered PBR BRDF evaluator with exact Kulla-Conty energy compensation and clearcoat layering.
pub struct LayeredBrdf;

impl LayeredBrdf {
    /// Evaluate `f(wi, wo)` in tangent space where `n = (0, 0, 1)`.
    /// Returns linear RGB radiance transfer (WITHOUT the `NdotL` cosine factor).
    pub fn evaluate(params: &BrdfParams, v: [f64; 3], l: [f64; 3]) -> [f64; 3] {
        let ndotv = v[2];
        let ndotl = l[2];
        if ndotv <= 0.0 || ndotl <= 0.0 {
            return [0.0, 0.0, 0.0];
        }
        let hx = v[0] + l[0];
        let hy = v[1] + l[1];
        let hz = v[2] + l[2];
        let h_len = libm::sqrt((hx * hx + hy * hy + hz * hz).max(1e-18));
        let hx = hx / h_len;
        let hy = hy / h_len;
        let hz = hz / h_len;
        let ndoth = hz.clamp(0.0, 1.0);
        let vdoth = (v[0] * hx + v[1] * hy + v[2] * hz).clamp(0.0, 1.0);

        let rough = params.roughness.clamp(0.0, 1.0);
        let alpha = (rough * rough).max(MIN_ALPHA);
        let metallic = params.metallic.clamp(0.0, 1.0);
        let lut = ggx_lut();

        let ev = sample_lut_2d(&lut.e, ndotv, rough);
        let el = sample_lut_2d(&lut.e, ndotl, rough);
        let e_avg = sample_lut_1d(&lut.e_avg, rough);
        let ef_v = sample_lut_2d(&lut.e_f, ndotv, rough);
        let ef_l = sample_lut_2d(&lut.e_f, ndotl, rough);
        let ef_avg = sample_lut_1d(&lut.e_f_avg, rough);

        let f0_dielectric = ior_to_f0(params.ior);
        let fresnel_pow = libm::pow((1.0 - vdoth).clamp(0.0, 1.0), 5.0);
        let g_spec = ggx_specular_term(ndotv, ndotl, ndoth, alpha);
        let ms_geom = ((1.0 - ev) * (1.0 - el)) / (PI * (1.0 - e_avg)).max(1e-6);

        let mut base = [0.0; 3];
        // Dielectric specular directional albedo (for reciprocal diffuse energy conservation).
        let s_v_d = (f0_dielectric * ev + (1.0 - f0_dielectric) * ef_v).clamp(0.0, 0.9999);
        let s_l_d = (f0_dielectric * el + (1.0 - f0_dielectric) * ef_l).clamp(0.0, 0.9999);
        let f_avg_d = f0_dielectric + (1.0 - f0_dielectric) / 21.0;
        let f_ms_d = (f_avg_d * f_avg_d * e_avg) / (1.0 - f_avg_d * (1.0 - e_avg)).max(1e-6);
        let spec_d_albedo_v = (s_v_d + f_ms_d * (1.0 - ev)).clamp(0.0, 1.0);
        let spec_d_albedo_l = (s_l_d + f_ms_d * (1.0 - el)).clamp(0.0, 1.0);
        let spec_d_avg =
            (f0_dielectric * e_avg + (1.0 - f0_dielectric) * ef_avg + f_ms_d * (1.0 - e_avg))
                .clamp(0.0, 0.9999);
        let diff_coupling =
            ((1.0 - spec_d_albedo_v) * (1.0 - spec_d_albedo_l)) / (1.0 - spec_d_avg).max(1e-6);
        let f_d = f0_dielectric + (1.0 - f0_dielectric) * fresnel_pow;
        let spec_dielectric = f_d * g_spec + f_ms_d * ms_geom;

        let transmission = params.transmission.clamp(0.0, 1.0);
        for (c, out_c) in base.iter_mut().enumerate() {
            let col = params.base_color[c].clamp(0.0, 1.0);
            // Dielectric lobe (diffuse + compensated specular).
            let diff = (col / PI) * (1.0 - transmission) * diff_coupling;
            let dielectric_val = diff + spec_dielectric;

            // Conductor lobe (F0 = base_color, exact Kulla-Conty multiple scattering).
            let f0_m = col;
            let f_m = f0_m + (1.0 - f0_m) * fresnel_pow;
            let f_avg_m = f0_m + (1.0 - f0_m) / 21.0;
            let f_ms_m = (f_avg_m * f_avg_m * e_avg) / (1.0 - f_avg_m * (1.0 - e_avg)).max(1e-6);
            // When f0_m = 1.0, f_ms_m = 1.0 so integral E(v) + (1 - E(v)) == 1.0 exactly.
            let metal_val = f_m * g_spec + f_ms_m * ms_geom;

            *out_c = dielectric_val * (1.0 - metallic) + metal_val * metallic;
        }

        // Charlie sheen layer (Conty & Kulla, 2017) with conservative attenuation.
        let sheen = params.sheen.clamp(0.0, 1.0);
        if sheen > 0.0 {
            let inv_r = 1.0 / 0.5_f64.max(0.07);
            let sin2h = (1.0 - ndoth * ndoth).max(0.0);
            let d_sheen = (2.0 + inv_r) * libm::pow(sin2h, inv_r * 0.5) / (2.0 * PI);
            let vis = 1.0 / (4.0 * (ndotl + ndotv - ndotl * ndotv)).max(1e-4);
            let sheen_val = (d_sheen * vis).min(1.0);
            let atten = 1.0 - sheen * 0.25;
            for c in &mut base {
                *c = *c * atten + sheen * sheen_val * 0.25;
            }
        }

        // Energy-conserving clearcoat layer (Kulla & Conty, 2017).
        let coat = params.coat.clamp(0.0, 1.0);
        if coat > 0.0 {
            let coat_r = params.coat_roughness.clamp(0.0, 1.0);
            let coat_alpha = (coat_r * coat_r).max(MIN_ALPHA);
            let f0_c = 0.04;
            let fc = f0_c + (1.0 - f0_c) * fresnel_pow;
            let gc = ggx_specular_term(ndotv, ndotl, ndoth, coat_alpha);
            let ec_v = sample_lut_2d(&lut.e, ndotv, coat_r);
            let ec_l = sample_lut_2d(&lut.e, ndotl, coat_r);
            let ec_avg = sample_lut_1d(&lut.e_avg, coat_r);
            let ecf_v = sample_lut_2d(&lut.e_f, ndotv, coat_r);
            let ecf_l = sample_lut_2d(&lut.e_f, ndotl, coat_r);

            let f_avg_c = f0_c + (1.0 - f0_c) / 21.0;
            let f_ms_c = (f_avg_c * f_avg_c * ec_avg) / (1.0 - f_avg_c * (1.0 - ec_avg)).max(1e-6);
            let ms_c = f_ms_c * ((1.0 - ec_v) * (1.0 - ec_l)) / (PI * (1.0 - ec_avg)).max(1e-6);
            let coat_brdf = fc * gc + ms_c;

            let sc_v = (f0_c * ec_v + (1.0 - f0_c) * ecf_v + f_ms_c * (1.0 - ec_v)).clamp(0.0, 1.0);
            let sc_l = (f0_c * ec_l + (1.0 - f0_c) * ecf_l + f_ms_c * (1.0 - ec_l)).clamp(0.0, 1.0);
            // Using max(sc_v, sc_l) preserves Helmholtz reciprocity and strictly guarantees
            // directional-hemispherical albedo <= 1.0 even over a sharp mirror metallic base.
            let base_atten = 1.0 - coat * sc_v.max(sc_l);

            for c in &mut base {
                *c = (*c * base_atten) + coat * coat_brdf;
            }
        }

        base
    }
}

/// Numerically integrate directional-hemispherical albedo `A(wo) = integral f(wi, wo) (n.wi) dwi`
/// under a uniform white environment using deterministic two-lobe stratified quadrature:
/// - Cosine-weighted hemisphere integral for diffuse / multiple-scattering lobes
/// - Exact GGX half-vector importance sampling for sharp specular lobes
pub fn directional_hemispherical_albedo(params: &BrdfParams, ndotv: f64) -> [f64; 3] {
    let ndotv = ndotv.clamp(1e-3, 1.0);
    let vx = libm::sqrt((1.0 - ndotv * ndotv).max(0.0));
    let v = [vx, 0.0, ndotv];

    // Two-strategy MIS between cosine-weighted hemisphere and GGX half-vector sampling.
    let rough = params.roughness.clamp(0.0, 1.0);
    let alpha = (rough * rough).max(MIN_ALPHA);
    let coat_r = params.coat_roughness.clamp(0.0, 1.0);
    let coat_alpha = (coat_r * coat_r).max(MIN_ALPHA);
    let coat_w = if params.coat > 0.0 { 0.25 } else { 0.0 };
    let spec_w = 0.5;
    let diff_w = 1.0 - spec_w - coat_w;

    let pdf_cos = |lz: f64| lz / PI;
    let pdf_ggx_l = |hz: f64, vdoth: f64, a: f64| ggx_d(hz, a) * hz / (4.0 * vdoth).max(1e-12);
    let pdf_mix = |lz: f64, hz: f64, vdoth: f64| {
        diff_w * pdf_cos(lz)
            + spec_w * pdf_ggx_l(hz, vdoth, alpha)
            + coat_w * pdf_ggx_l(hz, vdoth, coat_alpha)
    };

    let mut total = [0.0; 3];
    let n1 = 32usize;
    let n2 = 24usize;
    let inv_n = 1.0 / ((n1 * n2) as f64);

    // Strategy 1: cosine-weighted samples.
    for j1 in 0..n1 {
        let u1 = (j1 as f64 + 0.5) / (n1 as f64);
        let sin_t = libm::sqrt(u1);
        let cos_t = libm::sqrt((1.0 - u1).max(0.0));
        for j2 in 0..n2 {
            let u2 = (j2 as f64 + 0.5) / (n2 as f64);
            let phi = 2.0 * PI * u2;
            let l = [sin_t * libm::cos(phi), sin_t * libm::sin(phi), cos_t];
            let hx = v[0] + l[0];
            let hy = v[1] + l[1];
            let hz = v[2] + l[2];
            let hlen = libm::sqrt((hx * hx + hy * hy + hz * hz).max(1e-18));
            let hz_u = hz / hlen;
            let vdoth = (v[0] * hx + v[1] * hy + v[2] * hz) / hlen;
            let pmix = pdf_mix(cos_t, hz_u, vdoth);
            if pmix <= 1e-12 {
                continue;
            }
            let f = LayeredBrdf::evaluate(params, v, l);
            let w = diff_w * cos_t / pmix * inv_n;
            for c in 0..3 {
                total[c] += f[c] * w;
            }
        }
    }

    // Strategy 2 (base GGX) & Strategy 3 (coat GGX).
    let mut integrate_ggx = |a: f64, strat_w: f64| {
        if strat_w <= 0.0 {
            return;
        }
        let a2 = a * a;
        for j1 in 0..n1 {
            let u1 = (j1 as f64 + 0.5) / (n1 as f64);
            let cos_t2 = (1.0 - u1) / (1.0 + (a2 - 1.0) * u1);
            let cos_t = libm::sqrt(cos_t2.clamp(0.0, 1.0));
            let sin_t = libm::sqrt((1.0 - cos_t2).max(0.0));
            for j2 in 0..n2 {
                let u2 = (j2 as f64 + 0.5) / (n2 as f64);
                let phi = 2.0 * PI * u2;
                let h = [sin_t * libm::cos(phi), sin_t * libm::sin(phi), cos_t];
                let vdoth = v[0] * h[0] + v[1] * h[1] + v[2] * h[2];
                if vdoth <= 0.0 {
                    continue;
                }
                let l = [
                    2.0 * vdoth * h[0] - v[0],
                    2.0 * vdoth * h[1] - v[1],
                    2.0 * vdoth * h[2] - v[2],
                ];
                if l[2] <= 0.0 {
                    continue;
                }
                let pmix = pdf_mix(l[2], h[2], vdoth);
                if pmix <= 1e-12 {
                    continue;
                }
                let f = LayeredBrdf::evaluate(params, v, l);
                let w = strat_w * l[2] / pmix * inv_n;
                for c in 0..3 {
                    total[c] += f[c] * w;
                }
            }
        }
    };

    integrate_ggx(alpha, spec_w);
    integrate_ggx(coat_alpha, coat_w);

    total
}
