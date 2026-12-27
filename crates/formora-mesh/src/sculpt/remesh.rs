//! Watertight manifold voxel remeshing via narrow-band SDF and Dual Surface Nets.
use super::brushes::{add, cross, dot, length, normalize, scale, sub};
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use std::collections::{BTreeMap, VecDeque};

/// Hard cap on total voxel grid cells before allocation.
pub const MAX_VOXEL_CELLS: usize = 4_000_000;
/// Hard face limit matching `formora_core::mesh::topology`.
const MAX_FACES: usize = 2_000_000;
/// Hard vertex/edge/corner limit matching `formora_core::mesh::topology`.
const MAX_ELEMENTS: usize = 8_000_000;

/// Closest point on triangle `(a, b, c)` to point `p`, plus which feature achieved it.
#[derive(Clone, Copy)]
enum TriFeature {
    Vertex(usize),
    Edge(usize, usize),
    Face,
}

fn closest_point_on_triangle(
    p: [f64; 3],
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
    vi: [usize; 3],
) -> ([f64; 3], TriFeature) {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, TriFeature::Vertex(vi[0]));
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, TriFeature::Vertex(vi[1]));
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (add(a, scale(ab, v)), TriFeature::Edge(vi[0], vi[1]));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, TriFeature::Vertex(vi[2]));
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (add(a, scale(ac, w)), TriFeature::Edge(vi[0], vi[2]));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (add(b, scale(sub(c, b), w)), TriFeature::Edge(vi[1], vi[2]));
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    (add(a, add(scale(ab, v), scale(ac, w))), TriFeature::Face)
}

fn edge_key(a: usize, b: usize) -> (usize, usize) {
    if a < b { (a, b) } else { (b, a) }
}

/// Rebuilds `mesh` as a watertight manifold quad mesh at grid spacing `voxel_size` (metres).
pub fn remesh(mesh: &Mesh, voxel_size: f64) -> Result<Mesh, Error> {
    if !voxel_size.is_finite() || voxel_size <= 0.0 {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/voxel_size",
            "voxel_size must be finite and greater than 0",
        ));
    }
    if mesh.count(Domain::Face) == 0 || mesh.count(Domain::Vertex) == 0 {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/mesh",
            "cannot remesh an empty mesh",
        ));
    }

    // Collect triangle soup in deterministic face order and compute angle-weighted pseudo-normals.
    let v_places = mesh.places(Domain::Vertex);
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut positions = vec![[0.0; 3]; v_places];
    for v in mesh.vertices() {
        let p = mesh.position(v);
        positions[v.index()] = p;
        for k in 0..3 {
            bmin[k] = bmin[k].min(p[k]);
            bmax[k] = bmax[k].max(p[k]);
        }
    }

    let tri_out = triangulate(mesh);
    if tri_out.triangles.is_empty() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/mesh",
            "mesh has no valid triangles to remesh",
        ));
    }

    let mut vert_pn = vec![[0.0; 3]; v_places];
    let mut edge_pn: BTreeMap<(usize, usize), [f64; 3]> = BTreeMap::new();
    let mut tris: Vec<([usize; 3], [f64; 3])> = Vec::with_capacity(tri_out.triangles.len());
    for tri in &tri_out.triangles {
        let vi = [
            mesh.corner_vertex(tri[0]).index(),
            mesh.corner_vertex(tri[1]).index(),
            mesh.corner_vertex(tri[2]).index(),
        ];
        let a = positions[vi[0]];
        let b = positions[vi[1]];
        let c = positions[vi[2]];
        let Some(n) = normalize(cross(sub(b, a), sub(c, a))) else {
            continue;
        };
        let pts = [a, b, c];
        for k in 0..3 {
            let e1 = sub(pts[(k + 1) % 3], pts[k]);
            let e2 = sub(pts[(k + 2) % 3], pts[k]);
            let l1 = length(e1);
            let l2 = length(e2);
            if l1 > 1e-15 && l2 > 1e-15 {
                let cos_a = (dot(e1, e2) / (l1 * l2)).clamp(-1.0, 1.0);
                let ang = libm::acos(cos_a);
                vert_pn[vi[k]] = add(vert_pn[vi[k]], scale(n, ang));
            }
            let ek = edge_key(vi[k], vi[(k + 1) % 3]);
            let entry = edge_pn.entry(ek).or_insert([0.0; 3]);
            *entry = add(*entry, n);
        }
        tris.push((vi, n));
    }
    if tris.is_empty() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/mesh",
            "mesh has only degenerate triangles",
        ));
    }

    // Pad bounds strictly beyond the narrow band so all 6 outer grid faces stay exterior.
    let band = 2.5 * voxel_size;
    let band_sq = band * band;
    let pad = 3.5 * voxel_size;
    let origin = [bmin[0] - pad, bmin[1] - pad, bmin[2] - pad];
    let mut dims = [0usize; 3];
    for k in 0..3 {
        let span = (bmax[k] + pad) - origin[k];
        let count_f = libm::ceil(span / voxel_size) + 1.0;
        if !count_f.is_finite() || count_f < 4.0 || count_f > (MAX_VOXEL_CELLS as f64) {
            return Err(Error::new(
                Code::SculptLimitExceeded,
                "/voxel_size",
                format!("voxel grid exceeds maximum {MAX_VOXEL_CELLS} cells"),
            ));
        }
        dims[k] = count_f as usize;
    }
    let total_cells = dims[0]
        .checked_mul(dims[1])
        .and_then(|v| v.checked_mul(dims[2]))
        .ok_or_else(|| {
            Error::new(
                Code::SculptLimitExceeded,
                "/voxel_size",
                "voxel grid dimensions overflow",
            )
        })?;
    if total_cells > MAX_VOXEL_CELLS {
        return Err(Error::new(
            Code::SculptLimitExceeded,
            "/voxel_size",
            format!("voxel grid has {total_cells} cells, exceeding maximum {MAX_VOXEL_CELLS}"),
        ));
    }

    let [nx, ny, nz] = dims;
    let idx = |x: usize, y: usize, z: usize| -> usize { (z * ny + y) * nx + x };

    let mut dist_sq = vec![f64::INFINITY; total_cells];
    let mut sdf = vec![f64::INFINITY; total_cells];

    // Narrow-band signed distance via closest-point angle-weighted pseudo-normals.
    for &(vi, face_n) in &tris {
        let a = positions[vi[0]];
        let b = positions[vi[1]];
        let c = positions[vi[2]];
        let tmin = [
            a[0].min(b[0]).min(c[0]) - band,
            a[1].min(b[1]).min(c[1]) - band,
            a[2].min(b[2]).min(c[2]) - band,
        ];
        let tmax = [
            a[0].max(b[0]).max(c[0]) + band,
            a[1].max(b[1]).max(c[1]) + band,
            a[2].max(b[2]).max(c[2]) + band,
        ];
        let x0 = libm::floor((tmin[0] - origin[0]) / voxel_size).max(0.0) as usize;
        let y0 = libm::floor((tmin[1] - origin[1]) / voxel_size).max(0.0) as usize;
        let z0 = libm::floor((tmin[2] - origin[2]) / voxel_size).max(0.0) as usize;
        let x1 = (libm::ceil((tmax[0] - origin[0]) / voxel_size).max(0.0) as usize).min(nx - 1);
        let y1 = (libm::ceil((tmax[1] - origin[1]) / voxel_size).max(0.0) as usize).min(ny - 1);
        let z1 = (libm::ceil((tmax[2] - origin[2]) / voxel_size).max(0.0) as usize).min(nz - 1);

        for z in z0..=z1 {
            let pz = origin[2] + z as f64 * voxel_size;
            for y in y0..=y1 {
                let py = origin[1] + y as f64 * voxel_size;
                for x in x0..=x1 {
                    let px = origin[0] + x as f64 * voxel_size;
                    let p = [px, py, pz];
                    let (q, feat) = closest_point_on_triangle(p, a, b, c, vi);
                    let diff = sub(p, q);
                    let d2 = dot(diff, diff);
                    let gi = idx(x, y, z);
                    if d2 < band_sq && d2 < dist_sq[gi] {
                        dist_sq[gi] = d2;
                        let pn = match feat {
                            TriFeature::Vertex(v) => vert_pn[v],
                            TriFeature::Edge(u, v) => {
                                edge_pn.get(&edge_key(u, v)).copied().unwrap_or(face_n)
                            }
                            TriFeature::Face => face_n,
                        };
                        let s = if dot(diff, pn) < 0.0 { -1.0 } else { 1.0 };
                        sdf[gi] = s * libm::sqrt(d2);
                    }
                }
            }
        }
    }

    // Flood-fill outside region from all 6 exterior boundary faces, stopping only at sdf < 0.
    let mut visited = vec![false; total_cells];
    let mut queue = VecDeque::new();
    for z in 0..nz {
        for y in 0..ny {
            for x in 0..nx {
                if x == 0 || x == nx - 1 || y == 0 || y == ny - 1 || z == 0 || z == nz - 1 {
                    let gi = idx(x, y, z);
                    if !visited[gi] && (!sdf[gi].is_finite() || sdf[gi] >= 0.0) {
                        visited[gi] = true;
                        queue.push_back((x, y, z));
                    }
                }
            }
        }
    }
    while let Some((x, y, z)) = queue.pop_front() {
        let gi = idx(x, y, z);
        if sdf[gi].is_infinite() {
            sdf[gi] = band;
        }
        let dirs: [(isize, isize, isize); 6] = [
            (-1, 0, 0),
            (1, 0, 0),
            (0, -1, 0),
            (0, 1, 0),
            (0, 0, -1),
            (0, 0, 1),
        ];
        for (dx, dy, dz) in dirs {
            let nx_i = x as isize + dx;
            let ny_i = y as isize + dy;
            let nz_i = z as isize + dz;
            if nx_i < 0
                || ny_i < 0
                || nz_i < 0
                || nx_i >= nx as isize
                || ny_i >= ny as isize
                || nz_i >= nz as isize
            {
                continue;
            }
            let (ux, uy, uz) = (nx_i as usize, ny_i as usize, nz_i as usize);
            let ni = idx(ux, uy, uz);
            if !visited[ni] && (!sdf[ni].is_finite() || sdf[ni] >= 0.0) {
                visited[ni] = true;
                queue.push_back((ux, uy, uz));
            }
        }
    }
    // Any unvisited infinite cell is strictly inside.
    for gi in 0..total_cells {
        if !visited[gi] && sdf[gi].is_infinite() {
            sdf[gi] = -band;
        }
    }

    // Dual Surface Nets: create one vertex per sign-change cell at the average zero-crossing.
    let cell_dims = [nx - 1, ny - 1, nz - 1];
    let cell_idx =
        |x: usize, y: usize, z: usize| -> usize { (z * cell_dims[1] + y) * cell_dims[0] + x };
    let mut cell_vert = vec![u32::MAX; cell_dims[0] * cell_dims[1] * cell_dims[2]];
    let mut out_positions: Vec<[f64; 3]> = Vec::new();

    const CORNER_OFFSETS: [[usize; 3]; 8] = [
        [0, 0, 0],
        [1, 0, 0],
        [0, 1, 0],
        [1, 1, 0],
        [0, 0, 1],
        [1, 0, 1],
        [0, 1, 1],
        [1, 1, 1],
    ];
    const CUBE_EDGES: [(usize, usize); 12] = [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];

    for z in 0..cell_dims[2] {
        for y in 0..cell_dims[1] {
            for x in 0..cell_dims[0] {
                let mut vals = [0.0; 8];
                let mut inside_mask = 0u8;
                for (c, off) in CORNER_OFFSETS.iter().enumerate() {
                    let v = sdf[idx(x + off[0], y + off[1], z + off[2])];
                    vals[c] = v;
                    if v < 0.0 {
                        inside_mask |= 1 << c;
                    }
                }
                if inside_mask == 0 || inside_mask == 0xff {
                    continue;
                }
                let mut avg = [0.0; 3];
                let mut count = 0usize;
                for &(c0, c1) in &CUBE_EDGES {
                    let v0 = vals[c0];
                    let v1 = vals[c1];
                    if (v0 < 0.0) == (v1 < 0.0) {
                        continue;
                    }
                    let denom = v0 - v1;
                    let t = if denom.abs() > 1e-15 {
                        (v0 / denom).clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    let o0 = CORNER_OFFSETS[c0];
                    let o1 = CORNER_OFFSETS[c1];
                    for k in 0..3 {
                        avg[k] += o0[k] as f64 + (o1[k] as f64 - o0[k] as f64) * t;
                    }
                    count += 1;
                }
                let pos = [
                    origin[0] + (x as f64 + avg[0] / count as f64) * voxel_size,
                    origin[1] + (y as f64 + avg[1] / count as f64) * voxel_size,
                    origin[2] + (z as f64 + avg[2] / count as f64) * voxel_size,
                ];
                if out_positions.len() >= MAX_ELEMENTS {
                    return Err(Error::new(
                        Code::SculptLimitExceeded,
                        "/voxel_size",
                        "remeshed vertex count exceeds mesh limit",
                    ));
                }
                cell_vert[cell_idx(x, y, z)] = out_positions.len() as u32;
                out_positions.push(pos);
            }
        }
    }

    // Emit one CCW outward quad per sign-changing interior grid edge.
    let mut out_faces: Vec<[u32; 4]> = Vec::new();
    let mut push_quad = |quad: [u32; 4]| -> Result<(), Error> {
        if out_faces.len() >= MAX_FACES {
            return Err(Error::new(
                Code::SculptLimitExceeded,
                "/voxel_size",
                "remeshed face count exceeds mesh limit",
            ));
        }
        out_faces.push(quad);
        Ok(())
    };

    // X-directed edges: (x, y, z) -> (x+1, y, z)
    for z in 1..cell_dims[2] {
        for y in 1..cell_dims[1] {
            for x in 0..cell_dims[0] {
                let a = sdf[idx(x, y, z)] < 0.0;
                let b = sdf[idx(x + 1, y, z)] < 0.0;
                if a == b {
                    continue;
                }
                let q = [
                    cell_vert[cell_idx(x, y - 1, z - 1)],
                    cell_vert[cell_idx(x, y, z - 1)],
                    cell_vert[cell_idx(x, y, z)],
                    cell_vert[cell_idx(x, y - 1, z)],
                ];
                if a {
                    push_quad(q)?;
                } else {
                    push_quad([q[0], q[3], q[2], q[1]])?;
                }
            }
        }
    }
    // Y-directed edges: (x, y, z) -> (x, y+1, z)
    for z in 1..cell_dims[2] {
        for y in 0..cell_dims[1] {
            for x in 1..cell_dims[0] {
                let a = sdf[idx(x, y, z)] < 0.0;
                let b = sdf[idx(x, y + 1, z)] < 0.0;
                if a == b {
                    continue;
                }
                let q = [
                    cell_vert[cell_idx(x - 1, y, z - 1)],
                    cell_vert[cell_idx(x - 1, y, z)],
                    cell_vert[cell_idx(x, y, z)],
                    cell_vert[cell_idx(x, y, z - 1)],
                ];
                if a {
                    push_quad(q)?;
                } else {
                    push_quad([q[0], q[3], q[2], q[1]])?;
                }
            }
        }
    }
    // Z-directed edges: (x, y, z) -> (x, y, z+1)
    for z in 0..cell_dims[2] {
        for y in 1..cell_dims[1] {
            for x in 1..cell_dims[0] {
                let a = sdf[idx(x, y, z)] < 0.0;
                let b = sdf[idx(x, y, z + 1)] < 0.0;
                if a == b {
                    continue;
                }
                let q = [
                    cell_vert[cell_idx(x - 1, y - 1, z)],
                    cell_vert[cell_idx(x, y - 1, z)],
                    cell_vert[cell_idx(x, y, z)],
                    cell_vert[cell_idx(x - 1, y, z)],
                ];
                if a {
                    push_quad(q)?;
                } else {
                    push_quad([q[0], q[3], q[2], q[1]])?;
                }
            }
        }
    }

    if out_positions.is_empty() || out_faces.is_empty() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/voxel_size",
            "voxel_size is too large for the mesh bounds and produced no surface",
        ));
    }

    Mesh::from_faces(&out_positions, &out_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/voxel_size", e.message))
}
