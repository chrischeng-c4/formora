//! Camera auto-framing (exact 8-corner `<= 0.88` NDC fit), Reversed-Z projection,
//! and texel-snapped directional sun shadow frustum.

use glam::{DMat4, DVec3, DVec4, Mat4, Vec3};

use super::RenderGlbOptions;

#[derive(Debug, Clone)]
pub struct CameraState {
    pub target: DVec3,
    pub azimuth_rad: f64,
    pub elevation_rad: f64,
    pub distance: f64,
    pub base_fit_distance: f64,
    pub lens_mm: f64,
    pub bbox_min: DVec3,
    pub bbox_max: DVec3,
    pub max_ndc_fill: f32,
}

#[derive(Debug, Clone)]
pub struct FrameMatrices {
    pub view: Mat4,
    pub proj: Mat4,
    pub view_proj: Mat4,
    pub inv_view_proj: Mat4,
    pub inv_proj: Mat4,
    pub light_view_proj: Mat4,
    pub eye: Vec3,
    pub sun_dir: Vec3,
    pub camera_distance: f32,
    pub scene_diag: f32,
    pub max_ndc_fill: f32,
}

pub fn eight_corners(bmin: DVec3, bmax: DVec3) -> [DVec3; 8] {
    [
        DVec3::new(bmin.x, bmin.y, bmin.z),
        DVec3::new(bmax.x, bmin.y, bmin.z),
        DVec3::new(bmin.x, bmax.y, bmin.z),
        DVec3::new(bmax.x, bmax.y, bmin.z),
        DVec3::new(bmin.x, bmin.y, bmax.z),
        DVec3::new(bmax.x, bmin.y, bmax.z),
        DVec3::new(bmin.x, bmax.y, bmax.z),
        DVec3::new(bmax.x, bmax.y, bmax.z),
    ]
}

/// The length that depth range, shadow map and shading distances follow, so
/// that a scene looks the same at any size. A single point has no size; one
/// metre stands in for it.
fn scene_scale(bmin: DVec3, bmax: DVec3) -> f64 {
    let diag = (bmax - bmin).length();
    if diag > 1e-6 { diag } else { 1.0 }
}

/// Near and far planes.
fn depth_range(distance: f64, diag: f64) -> (f64, f64) {
    let near = (distance * 0.005).min(diag * 0.002).max(diag * 1e-6);
    let far = (distance * 25.0).max(diag * 80.0).max(10_000.0);
    (near, far)
}

/// Exact Reversed-Z right-handed WebGPU (`z in [0, 1]`) perspective matrix (`near -> 1`, `far -> 0`).
pub fn reversed_z_perspective_rh(fov_y_rad: f64, aspect: f64, near: f64, far: f64) -> DMat4 {
    let f = 1.0 / (fov_y_rad * 0.5).tan();
    let inv_range = 1.0 / (far - near).max(1e-6);
    DMat4::from_cols(
        DVec4::new(f / aspect.max(1e-6), 0.0, 0.0, 0.0),
        DVec4::new(0.0, f, 0.0, 0.0),
        DVec4::new(0.0, 0.0, near * inv_range, -1.0),
        DVec4::new(0.0, 0.0, (far * near) * inv_range, 0.0),
    )
}

/// Forward-Z right-handed WebGPU (`z in [0, 1]`) orthographic projection for directional shadow maps.
pub fn orthographic_rh_z01(
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
    near: f64,
    far: f64,
) -> DMat4 {
    let r_l = 1.0 / (right - left).max(1e-6);
    let t_b = 1.0 / (top - bottom).max(1e-6);
    let f_n = 1.0 / (far - near).max(1e-6);
    DMat4::from_cols(
        DVec4::new(2.0 * r_l, 0.0, 0.0, 0.0),
        DVec4::new(0.0, 2.0 * t_b, 0.0, 0.0),
        DVec4::new(0.0, 0.0, -f_n, 0.0),
        DVec4::new(
            -(right + left) * r_l,
            -(top + bottom) * t_b,
            -near * f_n,
            1.0,
        ),
    )
}

impl CameraState {
    pub fn fit_from_options(bmin: [f32; 3], bmax: [f32; 3], opts: &RenderGlbOptions) -> Self {
        let min_v = DVec3::new(bmin[0] as f64, bmin[1] as f64, bmin[2] as f64);
        let max_v = DVec3::new(bmax[0] as f64, bmax[1] as f64, bmax[2] as f64);
        let target = (min_v + max_v) * 0.5;
        let az = (opts.azimuth_deg as f64).to_radians();
        let el = (opts.elevation_deg as f64).to_radians();
        let lens = (opts.lens_mm as f64).max(12.0);
        let (base_dist, max_fill) = solve_8corner_fit_distance(
            target,
            min_v,
            max_v,
            az,
            el,
            lens,
            opts.width.max(1),
            opts.height.max(1),
        );
        let dist = base_dist * (opts.dist_scale as f64).max(0.1);
        Self {
            target,
            azimuth_rad: az,
            elevation_rad: el,
            distance: dist,
            base_fit_distance: base_dist,
            lens_mm: lens,
            bbox_min: min_v,
            bbox_max: max_v,
            max_ndc_fill: max_fill,
        }
    }

    pub fn build_matrices(
        &self,
        width: u32,
        height: u32,
        sun_azim_deg: f32,
        sun_elev_deg: f32,
        shadow_res: u32,
    ) -> FrameMatrices {
        let view_dir = DVec3::new(
            self.elevation_rad.cos() * self.azimuth_rad.cos(),
            self.elevation_rad.cos() * self.azimuth_rad.sin(),
            self.elevation_rad.sin(),
        )
        .normalize();

        let eye_d = self.target + view_dir * self.distance;
        let up_ref = if view_dir.z.abs() > 0.999 {
            DVec3::Y
        } else {
            DVec3::Z
        };
        let view_d = glam::dcamera::rh::view::look_at_mat4(eye_d, self.target, up_ref);

        let aspect = (width.max(1) as f64) / (height.max(1) as f64);
        // `lens_mm` is relative to a 36 mm wide sensor, fitted horizontally.
        let tan_half_h = 18.0 / self.lens_mm.max(12.0);
        let tan_half_v = tan_half_h / aspect;
        let fov_y = 2.0 * tan_half_v.atan();

        let diag = scene_scale(self.bbox_min, self.bbox_max);
        let (near, far) = depth_range(self.distance, diag);

        let proj_d = reversed_z_perspective_rh(fov_y, aspect, near, far);
        let vp_d = proj_d * view_d;

        let corners = eight_corners(self.bbox_min, self.bbox_max);
        let mut max_ndc_fill = 0.0f32;
        for c in corners {
            let clip = vp_d * DVec4::new(c.x, c.y, c.z, 1.0);
            if clip.w.abs() > 1e-9 {
                let nx = (clip.x / clip.w).abs() as f32;
                let ny = (clip.y / clip.w).abs() as f32;
                max_ndc_fill = max_ndc_fill.max(nx).max(ny);
            }
        }

        // Direction toward the sun; the azimuth is a compass bearing from +Y.
        let s_az = (sun_azim_deg as f64).to_radians();
        let s_el = (sun_elev_deg as f64).clamp(2.0, 89.0).to_radians();
        let sun_dir_d =
            DVec3::new(s_el.cos() * s_az.sin(), s_el.cos() * s_az.cos(), s_el.sin()).normalize();

        let light_up = if sun_dir_d.z.abs() > 0.99 {
            DVec3::Y
        } else {
            DVec3::Z
        };
        let light_eye = self.target + sun_dir_d * (diag * 2.5);
        let light_view = glam::dcamera::rh::view::look_at_mat4(light_eye, self.target, light_up);

        let mut lmin = DVec3::splat(f64::INFINITY);
        let mut lmax = DVec3::splat(f64::NEG_INFINITY);
        for c in corners {
            let lc = light_view.transform_point3(c);
            lmin = lmin.min(lc);
            lmax = lmax.max(lc);
        }

        // Expand slightly and snap XY ortho bounds to shadow texels to eliminate aliasing.
        let pad_xy = (lmax.x - lmin.x).max(lmax.y - lmin.y).max(diag * 0.01) * 0.04;
        let pad_z = (lmax.z - lmin.z).max(diag) * 0.25;
        let mut min_x = lmin.x - pad_xy;
        let mut max_x = lmax.x + pad_xy;
        let mut min_y = lmin.y - pad_xy;
        let mut max_y = lmax.y + pad_xy;
        if shadow_res > 0 {
            let world_units_per_texel_x = (max_x - min_x) / shadow_res as f64;
            let world_units_per_texel_y = (max_y - min_y) / shadow_res as f64;
            min_x = (min_x / world_units_per_texel_x).floor() * world_units_per_texel_x;
            max_x = (max_x / world_units_per_texel_x).ceil() * world_units_per_texel_x;
            min_y = (min_y / world_units_per_texel_y).floor() * world_units_per_texel_y;
            max_y = (max_y / world_units_per_texel_y).ceil() * world_units_per_texel_y;
        }
        // In RH light_view space, objects sit at negative z; near/far for orthographic_rh_z01 are +distances.
        let shadow_near = (-lmax.z - pad_z).max(diag * 0.01);
        let shadow_far = (-lmin.z + pad_z).max(shadow_near + diag);
        let light_proj = orthographic_rh_z01(min_x, max_x, min_y, max_y, shadow_near, shadow_far);
        let light_vp = light_proj * light_view;

        FrameMatrices {
            view: view_d.as_mat4(),
            proj: proj_d.as_mat4(),
            view_proj: vp_d.as_mat4(),
            inv_view_proj: vp_d.inverse().as_mat4(),
            inv_proj: proj_d.inverse().as_mat4(),
            light_view_proj: light_vp.as_mat4(),
            eye: eye_d.as_vec3(),
            sun_dir: sun_dir_d.as_vec3(),
            camera_distance: self.distance as f32,
            scene_diag: diag as f32,
            max_ndc_fill,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_8corner_fit_distance(
    center: DVec3,
    bmin: DVec3,
    bmax: DVec3,
    azimuth_rad: f64,
    elevation_rad: f64,
    lens_mm: f64,
    width: u32,
    height: u32,
) -> (f64, f32) {
    let view_dir = DVec3::new(
        elevation_rad.cos() * azimuth_rad.cos(),
        elevation_rad.cos() * azimuth_rad.sin(),
        elevation_rad.sin(),
    )
    .normalize();
    let world_up = if view_dir.z.abs() > 0.999 {
        DVec3::Y
    } else {
        DVec3::Z
    };
    let right = world_up.cross(view_dir).normalize();
    let up = view_dir.cross(right).normalize();

    let aspect = (width.max(1) as f64) / (height.max(1) as f64);
    let tan_half_h = 18.0 / lens_mm.max(12.0);
    let tan_half_v = tan_half_h / aspect;
    let fov_y = 2.0 * tan_half_v.atan();

    let max_screen_fill = 0.88;
    let margin = 1.0 / max_screen_fill;
    let corners = eight_corners(bmin, bmax);

    let diag = scene_scale(bmin, bmax);
    // Only a floor for degenerate boxes; the corners decide the distance.
    let mut req_dist = diag * 0.01;
    for c in corners {
        let rel = c - center;
        let rx = rel.dot(right).abs();
        let ry = rel.dot(up).abs();
        let rz = rel.dot(view_dir);
        let d_h = rz + (rx * margin) / tan_half_h;
        let d_v = rz + (ry * margin) / tan_half_v;
        req_dist = req_dist.max(d_h).max(d_v);
    }

    let mut final_fill = 0.0f32;
    for _ in 0..6 {
        let eye = center + view_dir * req_dist;
        let view = glam::dcamera::rh::view::look_at_mat4(eye, center, world_up);
        let (near, far) = depth_range(req_dist, diag);
        let proj = reversed_z_perspective_rh(fov_y, aspect, near, far);
        let vp = proj * view;

        let mut max_fill = 0.0f64;
        let mut behind = false;
        for c in corners {
            let clip = vp * DVec4::new(c.x, c.y, c.z, 1.0);
            if clip.w <= 0.0 {
                behind = true;
            } else {
                max_fill = max_fill
                    .max((clip.x / clip.w).abs())
                    .max((clip.y / clip.w).abs());
            }
        }
        final_fill = max_fill as f32;
        if behind {
            req_dist *= 1.5;
        } else if max_fill > max_screen_fill {
            req_dist *= (max_fill / max_screen_fill) * 1.01;
        } else {
            break;
        }
    }
    (req_dist, final_fill)
}
