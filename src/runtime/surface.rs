//! Material parameter and direction-map preparation without a renderer.
use glam::{DVec2, DVec3};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Fabric,
    Leather,
    PaintedMetal,
    Skin,
    Masonry,
    Glass,
    Plastic,
    Asphalt,
}

/// Linear RGB and unit-range roughness and metallic values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surface {
    pub color: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
}

impl Surface {
    /// Apply wetness to the dry parameters. Porous materials darken more;
    /// smooth surfaces develop a narrower highlight. Metallic remains authored.
    /// The finish, base parameters and wetness describe a new surface each time.
    pub fn weathered(self, finish: Finish, wetness: f32) -> Result<Self, String> {
        if self
            .color
            .into_iter()
            .chain([self.roughness, self.metallic, wetness])
            .any(|v| !(0.0..=1.0).contains(&v))
        {
            return Err("surface parameters and wetness must be finite and in 0..=1".into());
        }
        let (darkening, smoothing) = match finish {
            Finish::Fabric => (0.38, 0.38),
            Finish::Leather => (0.22, 0.58),
            Finish::PaintedMetal => (0.06, 0.68),
            Finish::Skin => (0.09, 0.48),
            Finish::Masonry => (0.33, 0.52),
            Finish::Glass => (0.02, 0.35),
            Finish::Plastic => (0.08, 0.63),
            Finish::Asphalt => (0.42, 0.76),
        };
        Ok(Self {
            color: self.color.map(|v| v * (1.0 - wetness * darkening)),
            roughness: self.roughness * (1.0 - wetness * smoothing),
            metallic: self.metallic,
        })
    }
}

/// Prepare one orthonormal tangent per triangle corner. XYZ follows increasing U
/// after projection against the corner normal. W is the handedness (+1 or -1)
/// used to reconstruct the bitangent as `cross(normal, tangent) * w`.
/// Degenerate positions, UVs, normals, and frames return an error.
pub fn tangent_basis(
    positions: [[f32; 3]; 3],
    normals: [[f32; 3]; 3],
    uvs: [[f32; 2]; 3],
) -> Result<[[f32; 4]; 3], String> {
    let [a, b, c] = positions.map(|p| DVec3::from_array(p.map(f64::from)));
    let normals = normals.map(|n| DVec3::from_array(n.map(f64::from)));
    let [uv0, uv1, uv2] = uvs.map(|uv| DVec2::from_array(uv.map(f64::from)));
    if [a, b, c].into_iter().chain(normals).any(|v| !v.is_finite())
        || [uv0, uv1, uv2].iter().any(|v| !v.is_finite())
    {
        return Err("non-finite tangent inputs".into());
    }
    let edge1 = b - a;
    let edge2 = c - a;
    let duv1 = uv1 - uv0;
    let duv2 = uv2 - uv0;
    let determinant = duv1.perp_dot(duv2);
    if edge1.cross(edge2) == DVec3::ZERO || determinant == 0.0 {
        return Err("degenerate tangent geometry or UVs".into());
    }
    // Only the directions matter. Multiply by the determinant's sign instead
    // of dividing by a potentially tiny UV determinant.
    let tangent = (edge1 * duv2.y - edge2 * duv1.y) * determinant.signum();
    let bitangent = (edge2 * duv1.x - edge1 * duv2.x) * determinant.signum();
    let mut frames = [[0.0; 4]; 3];
    for (frame, normal) in frames.iter_mut().zip(normals) {
        let normal = normal.try_normalize().ok_or("degenerate tangent normal")?;
        let tangent = (tangent - normal * normal.dot(tangent))
            .try_normalize()
            .ok_or("degenerate projected tangent")?;
        let handedness = normal.cross(tangent).dot(bitangent);
        if handedness == 0.0 || !handedness.is_finite() {
            return Err("degenerate tangent handedness".into());
        }
        *frame = [
            tangent.x as f32,
            tangent.y as f32,
            tangent.z as f32,
            handedness.signum() as f32,
        ];
    }
    Ok(frames)
}
