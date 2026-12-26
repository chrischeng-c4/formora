//! Symmetric Z-up biped skeleton and closed, connected manifold humanoid mesh generator.
//! See `docs/rig.md`.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as TopoValue};
use formora_core::motion::{Bone, RigData};
use std::collections::{BTreeMap, BTreeSet};

/// Generates the canonical symmetric Z-up biped rig scaled to `height` (metres).
///
/// Includes the 22 standard bones used across `0.4` and `0.5` (`root`, `hips`, `spine`, `chest`,
/// `neck`, `head`, `shoulder.L`/`.R`, `upper_arm.L`/`.R`, `forearm.L`/`.R`, `hand.L`/`.R`,
/// `thigh.L`/`.R`, `shin.L`/`.R`, `foot.L`/`.R`, `toe.L`/`.R`).
pub fn biped_rig(height: f64) -> Result<RigData, Error> {
    if !height.is_finite() || height <= 0.1 || height > 100.0 {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/height",
            format!("biped height {height} must be finite and in (0.1, 100.0] m"),
        ));
    }
    let h = height;
    let mut bones = BTreeMap::new();
    let mut add = |name: &str, parent: Option<&str>, head: [f64; 3], tail: [f64; 3]| {
        bones.insert(
            name.to_owned(),
            Bone {
                parent: parent.map(str::to_owned),
                head: [head[0] * h, head[1] * h, head[2] * h],
                tail: [tail[0] * h, tail[1] * h, tail[2] * h],
                roll: 0.0,
            },
        );
    };

    add("root", None, [0.0, 0.0, 0.0], [0.0, 0.0, 0.08]);
    add("hips", Some("root"), [0.0, 0.0, 0.50], [0.0, 0.0, 0.56]);
    add("spine", Some("hips"), [0.0, 0.0, 0.56], [0.0, 0.0, 0.67]);
    add("chest", Some("spine"), [0.0, 0.0, 0.67], [0.0, 0.0, 0.78]);
    add("neck", Some("chest"), [0.0, 0.0, 0.78], [0.0, 0.0, 0.87]);
    add("head", Some("neck"), [0.0, 0.0, 0.87], [0.0, 0.0, 1.00]);

    for (suffix, s) in [(".L", 1.0_f64), (".R", -1.0_f64)] {
        let shoulder = format!("shoulder{suffix}");
        let upper_arm = format!("upper_arm{suffix}");
        let forearm = format!("forearm{suffix}");
        let hand = format!("hand{suffix}");
        let thigh = format!("thigh{suffix}");
        let shin = format!("shin{suffix}");
        let foot = format!("foot{suffix}");
        let toe = format!("toe{suffix}");

        add(
            &shoulder,
            Some("chest"),
            [0.03 * s, 0.0, 0.78],
            [0.12 * s, 0.0, 0.78],
        );
        add(
            &upper_arm,
            Some(&shoulder),
            [0.12 * s, 0.0, 0.78],
            [0.27 * s, 0.0, 0.78],
        );
        add(
            &forearm,
            Some(&upper_arm),
            [0.27 * s, 0.0, 0.78],
            [0.41 * s, 0.0, 0.78],
        );
        add(
            &hand,
            Some(&forearm),
            [0.41 * s, 0.0, 0.78],
            [0.48 * s, 0.0, 0.78],
        );
        add(
            &thigh,
            Some("hips"),
            [0.06 * s, 0.0, 0.48],
            [0.06 * s, 0.0, 0.27],
        );
        add(
            &shin,
            Some(&thigh),
            [0.06 * s, 0.0, 0.27],
            [0.06 * s, 0.0, 0.05],
        );
        add(
            &foot,
            Some(&shin),
            [0.06 * s, 0.0, 0.05],
            [0.06 * s, -0.09, 0.025],
        );
        add(
            &toe,
            Some(&foot),
            [0.06 * s, -0.09, 0.025],
            [0.06 * s, -0.14, 0.015],
        );
    }

    Ok(RigData {
        bones,
        pose: BTreeMap::new(),
    })
}

/// Generates a closed, connected, watertight, symmetric manifold humanoid `Mesh` scaled to
/// `height` that encloses the [`biped_rig`] skeleton.
pub fn biped_mesh(height: f64) -> Result<Mesh, Error> {
    let h = height;
    let xs: [f64; 12] = [
        -0.50, -0.41, -0.27, -0.14, -0.10, -0.02, 0.02, 0.10, 0.14, 0.27, 0.41, 0.50,
    ]
    .map(|v| v * h);
    let ys: [f64; 3] = [-0.16, -0.08, 0.08].map(|v| v * h);
    let zs: [f64; 10] = [0.00, 0.05, 0.27, 0.48, 0.56, 0.67, 0.74, 0.82, 0.87, 1.02].map(|v| v * h);

    let mut cells: BTreeSet<(usize, usize, usize)> = BTreeSet::new();
    // Torso: ix in 3..=7, iy = 1, iz in 3..=6
    for ix in 3..=7 {
        for iz in 3..=6 {
            cells.insert((ix, 1, iz));
        }
    }
    // Arms (T-pose): ix in 0..=2 (right) and 8..=10 (left), iy = 1, iz = 6
    for ix in [0, 1, 2, 8, 9, 10] {
        cells.insert((ix, 1, 6));
    }
    // Neck & head
    cells.insert((5, 1, 7));
    for ix in 4..=6 {
        cells.insert((ix, 1, 8));
    }
    // Legs
    for iz in 0..=2 {
        cells.insert((4, 1, iz));
        cells.insert((6, 1, iz));
    }
    // Feet & toes extending forward (-Y)
    cells.insert((4, 0, 0));
    cells.insert((6, 0, 0));

    let nx = xs.len();
    let ny = ys.len();
    let nz = zs.len();

    let mut used_vertices: BTreeMap<(usize, usize, usize), usize> = BTreeMap::new();
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<[u32; 4]> = Vec::new();

    let mut intern = |gx: usize, gy: usize, gz: usize| -> u32 {
        if let Some(&idx) = used_vertices.get(&(gx, gy, gz)) {
            return idx as u32;
        }
        let idx = positions.len();
        positions.push([xs[gx], ys[gy], zs[gz]]);
        used_vertices.insert((gx, gy, gz), idx);
        idx as u32
    };

    // Emit outward-oriented CCW boundary quads for each cell face adjacent to an empty cell.
    for &(ix, iy, iz) in &cells {
        // -X face (outward normal -X)
        if ix == 0 || !cells.contains(&(ix - 1, iy, iz)) {
            faces.push([
                intern(ix, iy, iz),
                intern(ix, iy, iz + 1),
                intern(ix, iy + 1, iz + 1),
                intern(ix, iy + 1, iz),
            ]);
        }
        // +X face (outward normal +X)
        if ix + 1 >= nx - 1 || !cells.contains(&(ix + 1, iy, iz)) {
            faces.push([
                intern(ix + 1, iy, iz),
                intern(ix + 1, iy + 1, iz),
                intern(ix + 1, iy + 1, iz + 1),
                intern(ix + 1, iy, iz + 1),
            ]);
        }
        // -Y face (outward normal -Y)
        if iy == 0 || !cells.contains(&(ix, iy - 1, iz)) {
            faces.push([
                intern(ix, iy, iz),
                intern(ix + 1, iy, iz),
                intern(ix + 1, iy, iz + 1),
                intern(ix, iy, iz + 1),
            ]);
        }
        // +Y face (outward normal +Y)
        if iy + 1 >= ny - 1 || !cells.contains(&(ix, iy + 1, iz)) {
            faces.push([
                intern(ix, iy + 1, iz),
                intern(ix, iy + 1, iz + 1),
                intern(ix + 1, iy + 1, iz + 1),
                intern(ix + 1, iy + 1, iz),
            ]);
        }
        // -Z face (outward normal -Z)
        if iz == 0 || !cells.contains(&(ix, iy, iz - 1)) {
            faces.push([
                intern(ix, iy, iz),
                intern(ix, iy + 1, iz),
                intern(ix + 1, iy + 1, iz),
                intern(ix + 1, iy, iz),
            ]);
        }
        // +Z face (outward normal +Z)
        if iz + 1 >= nz - 1 || !cells.contains(&(ix, iy, iz + 1)) {
            faces.push([
                intern(ix, iy, iz + 1),
                intern(ix + 1, iy, iz + 1),
                intern(ix + 1, iy + 1, iz + 1),
                intern(ix, iy + 1, iz + 1),
            ]);
        }
    }

    let mut mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(Code::RigInvalidValue, "/mesh", e.message))?;
    // Attach default corner UV layer so downstream render/export pipelines find `uv`.
    mesh.add_layer("uv:uv", Domain::Corner, AttributeType::Vec2)
        .map_err(|e| Error::new(Code::RigInvalidValue, "/mesh", e.message))?;
    let corners: Vec<_> = mesh.faces().flat_map(|f| mesh.face_corners(f)).collect();
    for corner in corners {
        let v = mesh.corner_vertex(corner);
        let p = mesh.position(v);
        let u = (p[0] / h + 0.5).clamp(0.0, 1.0);
        let w = (p[2] / (1.02 * h)).clamp(0.0, 1.0);
        let _ = mesh.set_value("uv:uv", corner, TopoValue::Vec2([u, w]));
    }
    Ok(mesh)
}
