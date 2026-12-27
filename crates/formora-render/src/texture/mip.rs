//! Linear-space 2x2 box-filter mipmap generation with normal-map renormalization.
use super::FloatImage;
use formora_core::texture::TextureColorSpace;

/// Generates a full mip chain down to `1x1` in linear space.
///
/// For `TextureColorSpace::Normal`, texels are decoded from `[0, 1]` to `[-1, 1]`,
/// averaged, renormalized to unit length, and re-encoded to `[0, 1]`.
pub fn build_mip_chain(base: FloatImage, color_space: TextureColorSpace) -> Vec<FloatImage> {
    let mut levels = Vec::new();
    levels.push(base);

    while let Some(prev) = levels.last() {
        if prev.width == 1 && prev.height == 1 {
            break;
        }
        let next_w = (prev.width / 2).max(1);
        let next_h = (prev.height / 2).max(1);
        let mut pixels = vec![0.0_f32; (next_w as usize) * (next_h as usize) * 4];

        for y in 0..next_h {
            for x in 0..next_w {
                let x0 = (x * 2).min(prev.width - 1);
                let x1 = (x * 2 + 1).min(prev.width - 1);
                let y0 = (y * 2).min(prev.height - 1);
                let y1 = (y * 2 + 1).min(prev.height - 1);

                let p00 = prev.get_pixel(x0, y0);
                let p10 = prev.get_pixel(x1, y0);
                let p01 = prev.get_pixel(x0, y1);
                let p11 = prev.get_pixel(x1, y1);

                let out = if color_space == TextureColorSpace::Normal {
                    let mut nx = 0.0_f64;
                    let mut ny = 0.0_f64;
                    let mut nz = 0.0_f64;
                    let mut a = 0.0_f64;
                    for p in [p00, p10, p01, p11] {
                        nx += f64::from(p[0]) * 2.0 - 1.0;
                        ny += f64::from(p[1]) * 2.0 - 1.0;
                        nz += f64::from(p[2]) * 2.0 - 1.0;
                        a += f64::from(p[3]);
                    }
                    let len = libm::sqrt(nx * nx + ny * ny + nz * nz);
                    if len > 1e-12 {
                        nx /= len;
                        ny /= len;
                        nz /= len;
                    } else {
                        nx = 0.0;
                        ny = 0.0;
                        nz = 1.0;
                    }
                    [
                        (nx * 0.5 + 0.5) as f32,
                        (ny * 0.5 + 0.5) as f32,
                        (nz * 0.5 + 0.5) as f32,
                        (a * 0.25) as f32,
                    ]
                } else {
                    [
                        (p00[0] + p10[0] + p01[0] + p11[0]) * 0.25,
                        (p00[1] + p10[1] + p01[1] + p11[1]) * 0.25,
                        (p00[2] + p10[2] + p01[2] + p11[2]) * 0.25,
                        (p00[3] + p10[3] + p01[3] + p11[3]) * 0.25,
                    ]
                };

                let dst = ((y as usize) * (next_w as usize) + (x as usize)) * 4;
                pixels[dst..dst + 4].copy_from_slice(&out);
            }
        }

        levels.push(FloatImage {
            width: next_w,
            height: next_h,
            pixels,
        });
    }

    levels
}
