//! Rec.709 color management transforms (`standard`, `agx`, `raw`), exposure, and white balance.
//! See `docs/color-management.md` for formulas, AgX source/license, and guarantees.
use formora_core::color_mgmt::{ColorViewSettings, DEFAULT_WHITE_BALANCE_KELVIN, ViewTransform};
use formora_core::image::linear_to_srgb;

/// Approximate CIE 1931 xy chromaticity of a Planckian / daylight illuminant at `kelvin`.
fn cct_to_xy(kelvin: f64) -> (f64, f64) {
    let t = kelvin.clamp(1667.0, 25000.0);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / (t * t * t) - 0.234_358_9e6 / (t * t) + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / (t * t * t) + 2.107_037_9e6 / (t * t) + 0.222_634_7e3 / t + 0.240_390
    };
    let y = if t <= 2222.0 {
        -1.106_381_4 * x * x * x - 1.348_110_20 * x * x + 2.185_558_32 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x * x * x - 1.374_185_93 * x * x + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x * x * x - 5.873_386_70 * x * x + 3.751_129_97 * x - 0.370_014_83
    };
    (x, y.max(1e-6))
}

/// Convert CIE xy chromaticity (with Y = 1) to linear Rec.709 RGB.
fn xy_to_linear_rec709(x: f64, y: f64) -> [f64; 3] {
    let cap_x = x / y;
    let cap_y = 1.0;
    let cap_z = (1.0 - x - y) / y;
    [
        3.240_454_2 * cap_x - 1.537_138_5 * cap_y - 0.498_531_4 * cap_z,
        -0.969_266_0 * cap_x + 1.876_010_8 * cap_y + 0.041_556_0 * cap_z,
        0.055_643_4 * cap_x - 0.204_025_9 * cap_y + 1.057_225_2 * cap_z,
    ]
}

/// Compute diagonal white-balance RGB multipliers adapting `kelvin` to D65 (`6500K`).
/// Strictly returns `[1.0, 1.0, 1.0]` at `6500.0K`.
pub fn white_balance_gains(kelvin: f64) -> [f64; 3] {
    if kelvin == DEFAULT_WHITE_BALANCE_KELVIN {
        return [1.0, 1.0, 1.0];
    }
    let (xs, ys) = cct_to_xy(kelvin);
    let (xd, yd) = cct_to_xy(DEFAULT_WHITE_BALANCE_KELVIN);
    let src = xy_to_linear_rec709(xs, ys);
    let dst = xy_to_linear_rec709(xd, yd);
    [
        (dst[0] / src[0].max(1e-6)).max(0.0),
        (dst[1] / src[1].max(1e-6)).max(0.0),
        (dst[2] / src[2].max(1e-6)).max(0.0),
    ]
}

/// Apply Troy Sobotka's AgX log + 6th-order polynomial contrast sigmoid (MIT license).
/// Source: <https://github.com/sobotka/AgX>
fn agx_default_contrast_approx(x: f64) -> f64 {
    let x2 = x * x;
    let x4 = x2 * x2;
    15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
        - 0.00232
}

/// Map a linear Rec.709 RGB triplet through AgX to display-referred sRGB `[0, 1]`.
pub fn apply_agx(rgb: [f64; 3]) -> [f64; 3] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);

    // AgX Rec.709 inset matrix (column-vector multiplication).
    let ir = 0.842_479_062_253_094 * r + 0.078_433_599_999_999_2 * g + 0.079_223_745_147_764_3 * b;
    let ig = 0.042_328_242_261_012_3 * r + 0.878_468_636_469_772 * g + 0.079_166_127_460_543_4 * b;
    let ib = 0.042_375_654_905_705_1 * r + 0.078_433_6 * g + 0.879_142_973_793_104 * b;

    const MIN_EV: f64 = -12.47393;
    const MAX_EV: f64 = 4.026069;
    let inv_range = 1.0 / (MAX_EV - MIN_EV);

    let encode_log = |v: f64| -> f64 {
        let clamped = v.max(1e-10);
        ((libm::log2(clamped) - MIN_EV) * inv_range).clamp(0.0, 1.0)
    };

    let lr = agx_default_contrast_approx(encode_log(ir));
    let lg = agx_default_contrast_approx(encode_log(ig));
    let lb = agx_default_contrast_approx(encode_log(ib));

    // AgX Rec.709 outset matrix.
    let or =
        1.196_879_005_120_17 * lr - 0.098_020_881_140_136_8 * lg - 0.099_029_744_079_720_5 * lb;
    let og =
        -0.052_896_851_757_456_2 * lr + 1.151_903_129_904_17 * lg - 0.098_961_176_844_843_3 * lb;
    let ob =
        -0.052_971_635_514_443_8 * lr - 0.098_043_450_117_124_1 * lg + 1.151_073_672_641_16 * lb;

    // Outset produces display-encoded ~2.2 values; linearize and encode via IEC 61966-2-1 sRGB.
    let to_display = |v: f64| -> f64 {
        let lin = libm::pow(v.max(0.0), 2.2);
        linear_to_srgb(lin).clamp(0.0, 1.0)
    };
    [to_display(or), to_display(og), to_display(ob)]
}

/// Apply white balance, EV exposure, and the configured view transform to a linear RGB triplet,
/// returning quantized 8-bit display RGB bytes.
pub fn transform_rgb_to_u8(rgb: [f32; 3], settings: &ColorViewSettings) -> [u8; 3] {
    let wb = white_balance_gains(settings.white_balance_kelvin);
    let gain = if settings.exposure == 0.0 {
        1.0
    } else {
        libm::exp2(settings.exposure)
    };
    let lin = [
        f64::from(rgb[0]) * wb[0] * gain,
        f64::from(rgb[1]) * wb[1] * gain,
        f64::from(rgb[2]) * wb[2] * gain,
    ];
    let display = match settings.transform {
        ViewTransform::Standard => [
            linear_to_srgb(lin[0].clamp(0.0, 1.0)).clamp(0.0, 1.0),
            linear_to_srgb(lin[1].clamp(0.0, 1.0)).clamp(0.0, 1.0),
            linear_to_srgb(lin[2].clamp(0.0, 1.0)).clamp(0.0, 1.0),
        ],
        ViewTransform::Agx => apply_agx(lin),
        ViewTransform::Raw => [
            lin[0].clamp(0.0, 1.0),
            lin[1].clamp(0.0, 1.0),
            lin[2].clamp(0.0, 1.0),
        ],
    };
    [
        libm::round(display[0] * 255.0) as u8,
        libm::round(display[1] * 255.0) as u8,
        libm::round(display[2] * 255.0) as u8,
    ]
}

/// Convert an interleaved linear RGBA `f32` buffer to display RGBA8 using `settings`.
pub fn linear_rgba_to_display_rgba8(data: &[f32], settings: &ColorViewSettings) -> Vec<u8> {
    let pixels = data.len() / 4;
    let mut out = vec![0u8; pixels * 4];
    for i in 0..pixels {
        let s = i * 4;
        let rgb = transform_rgb_to_u8([data[s], data[s + 1], data[s + 2]], settings);
        out[s] = rgb[0];
        out[s + 1] = rgb[1];
        out[s + 2] = rgb[2];
        out[s + 3] = libm::round(f64::from(data[s + 3]).clamp(0.0, 1.0) * 255.0) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_midgrey_exposure_zero_and_plus_one() {
        let s0 = ColorViewSettings::default();
        let px0 = transform_rgb_to_u8([0.18, 0.18, 0.18], &s0);
        assert!((px0[0] as i32 - 118).abs() <= 1, "got {}", px0[0]);

        let s1 = ColorViewSettings {
            exposure: 1.0,
            ..Default::default()
        };
        let px1 = transform_rgb_to_u8([0.18, 0.18, 0.18], &s1);
        assert!((px1[0] as i32 - 162).abs() <= 1, "got {}", px1[0]);
    }

    #[test]
    fn raw_clamps_and_rounds_exact() {
        let s = ColorViewSettings {
            transform: ViewTransform::Raw,
            ..Default::default()
        };
        let px = transform_rgb_to_u8([-0.2, 0.18, 1.5], &s);
        assert_eq!(px, [0, 46, 255]);
    }

    #[test]
    fn agx_is_monotonic_and_bounded() {
        let s = ColorViewSettings {
            transform: ViewTransform::Agx,
            ..Default::default()
        };
        let dark = transform_rgb_to_u8([0.0, 0.0, 0.0], &s);
        let mid = transform_rgb_to_u8([0.18, 0.18, 0.18], &s);
        let bright = transform_rgb_to_u8([4.0, 4.0, 4.0], &s);
        assert!(dark[0] <= mid[0] && mid[0] <= bright[0]);
    }
}
