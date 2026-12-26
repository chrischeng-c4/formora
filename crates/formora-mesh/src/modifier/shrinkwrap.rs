//! Shrinkwrap modifier: projects vertices onto another evaluated entity mesh in world space.
use crate::triangulate;
use formora_core::error::Error;
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{ShrinkwrapMode, ShrinkwrapParams};
use formora_core::operation::Result;
use glam::{DMat4, DVec3};

fn closest_point_on_triangle(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> DVec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// Applies the shrinkwrap modifier in world space, transforming results back to `source` local space.
pub fn apply(
    source: &Mesh,
    source_world: DMat4,
    target: &Mesh,
    target_world: DMat4,
    params: &ShrinkwrapParams,
) -> Result<Mesh> {
    if source.count(Domain::Vertex) == 0 || target.count(Domain::Vertex) == 0 {
        return Ok(source.clone());
    }
    let inv_source = source_world.inverse();
    if !inv_source.is_finite() {
        return Err(Error::new(
            formora_core::error::Code::ModifierInvalidParameter,
            "/entity",
            "entity transform is singular and cannot be inverted for shrinkwrap",
        ));
    }

    let mut out = source.clone();

    match params.mode {
        ShrinkwrapMode::NearestVertex => {
            let target_verts: Vec<DVec3> = target
                .vertices()
                .map(|v| target_world.transform_point3(DVec3::from_array(target.position(v))))
                .collect();
            for v in source.vertices() {
                let p_world = source_world.transform_point3(DVec3::from_array(source.position(v)));
                let mut best_p = target_verts[0];
                let mut best_d2 = (p_world - best_p).length_squared();
                for &tp in &target_verts[1..] {
                    let d2 = (p_world - tp).length_squared();
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_p = tp;
                    }
                }
                let final_world = if params.offset != 0.0 {
                    let dir = p_world - best_p;
                    if dir.length_squared() > 1e-24 {
                        best_p + dir.normalize() * params.offset
                    } else {
                        best_p
                    }
                } else {
                    best_p
                };
                let p_local = inv_source.transform_point3(final_world);
                out.set_position(v, p_local.to_array())
                    .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
            }
        }
        ShrinkwrapMode::NearestSurface => {
            let tri_out = triangulate(target);
            if tri_out.triangles.is_empty() {
                return Ok(source.clone());
            }
            let tris: Vec<([DVec3; 3], DVec3)> = tri_out
                .triangles
                .iter()
                .map(|t| {
                    let pts = t.map(|c| {
                        target_world.transform_point3(DVec3::from_array(
                            target.position(target.corner_vertex(c)),
                        ))
                    });
                    let cross = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
                    let n = if cross.length_squared() > 1e-24 {
                        cross.normalize()
                    } else {
                        DVec3::Z
                    };
                    (pts, n)
                })
                .collect();

            for v in source.vertices() {
                let p_world = source_world.transform_point3(DVec3::from_array(source.position(v)));
                let mut best_p =
                    closest_point_on_triangle(p_world, tris[0].0[0], tris[0].0[1], tris[0].0[2]);
                let mut best_n = tris[0].1;
                let mut best_d2 = (p_world - best_p).length_squared();
                for &(pts, n) in &tris[1..] {
                    let cp = closest_point_on_triangle(p_world, pts[0], pts[1], pts[2]);
                    let d2 = (p_world - cp).length_squared();
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_p = cp;
                        best_n = n;
                    }
                }
                let final_world = best_p + best_n * params.offset;
                let p_local = inv_source.transform_point3(final_world);
                out.set_position(v, p_local.to_array())
                    .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
            }
        }
    }

    Ok(out)
}
