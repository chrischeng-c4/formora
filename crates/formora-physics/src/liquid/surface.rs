//! Deterministic, crack-free closed watertight surface mesh reconstruction using
//! boundary-padded 6-tetrahedra Kuhn Marching Tetrahedra with `O(1)` flat edge lookup.
//!
//! Because every cube shares identical face diagonals and canonical edge keys `(min_node, dir)`,
//! every edge on the extracted isosurface belongs to exactly 2 triangles with opposite half-edges
//! (0 boundary edges, 0 non-manifold edges, consistent outward winding).
use formora_core::sim_cache::VariableMeshSample;
use std::collections::BTreeMap;

/// The 6 positively oriented Kuhn tetrahedra decomposing `[0, 1]^3` along body diagonal `0 -> 7`.
/// Corner index bits: `bit0 = x, bit1 = y, bit2 = z`.
const KUHN_TETS: [[usize; 4]; 6] = [
    [0, 1, 3, 7], // +X, +Y, +Z (det = +1)
    [0, 5, 1, 7], // +X, +Z, +Y swapped (det = +1)
    [0, 3, 2, 7], // +Y, +X, +Z swapped (det = +1)
    [0, 2, 6, 7], // +Y, +Z, +X (det = +1)
    [0, 4, 5, 7], // +Z, +X, +Y (det = +1)
    [0, 6, 4, 7], // +Z, +Y, +X swapped (det = +1)
];

/// Relative corner offsets matching corner index `0..8`.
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

/// Result of verifying manifoldness and enclosed volume of a triangle mesh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshMetrics {
    pub closed: bool,
    pub volume: f64,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
}

/// Computes `closed` manifold status and signed enclosed volume (m³) of a triangle mesh.
pub fn measure_mesh(positions: &[[f64; 3]], triangles: &[[u32; 3]]) -> MeshMetrics {
    if triangles.is_empty() {
        return MeshMetrics {
            closed: true,
            volume: 0.0,
            boundary_edges: 0,
            non_manifold_edges: 0,
        };
    }
    let mut directed: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut volume = 0.0_f64;
    for t in triangles {
        let [a, b, c] = *t;
        *directed.entry((a, b)).or_insert(0) += 1;
        *directed.entry((b, c)).or_insert(0) += 1;
        *directed.entry((c, a)).or_insert(0) += 1;
        let va = positions[a as usize];
        let vb = positions[b as usize];
        let vc = positions[c as usize];
        let cross = [
            vb[1] * vc[2] - vb[2] * vc[1],
            vb[2] * vc[0] - vb[0] * vc[2],
            vb[0] * vc[1] - vb[1] * vc[0],
        ];
        volume += (va[0] * cross[0] + va[1] * cross[1] + va[2] * cross[2]) / 6.0;
    }
    let mut boundary_edges = 0usize;
    let mut non_manifold_edges = 0usize;
    for (&(u, v), &cnt) in &directed {
        if cnt != 1 {
            non_manifold_edges += 1;
        }
        if directed.get(&(v, u)).copied().unwrap_or(0) != 1 {
            boundary_edges += 1;
        }
    }
    MeshMetrics {
        closed: boundary_edges == 0 && non_manifold_edges == 0,
        volume,
        boundary_edges,
        non_manifold_edges,
    }
}

/// Maps positive non-zero offset `(dx, dy, dz)` in `{0, 1}^3 \ {(0,0,0)}` to slot `0..7`.
#[inline]
fn edge_slot(dx: usize, dy: usize, dz: usize) -> usize {
    match (dx, dy, dz) {
        (1, 0, 0) => 0,
        (0, 1, 0) => 1,
        (0, 0, 1) => 2,
        (1, 1, 0) => 3,
        (1, 0, 1) => 4,
        (0, 1, 1) => 5,
        _ => 6, // (1, 1, 1)
    }
}

/// Extracts a closed watertight manifold surface mesh from a cell-centered scalar density field.
///
/// `cell_density` has size `nx * ny * nz` where bulk fluid ≈ `1.0` and air == `0.0`.
/// `iso` is typically `0.5`, placing the surface cleanly at the outer half-cell boundary.
/// Outer padding nodes sit at `-0.5 * dx` outside each domain wall with strictly negative value
/// `-iso`, so fluid flush against closed domain walls closes right on the wall plane `origin` / `max`.
pub fn extract_surface_mesh(
    cell_density: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    dx: f64,
    origin: [f64; 3],
    iso: f64,
) -> VariableMeshSample {
    let pnx = nx + 2;
    let pny = ny + 2;
    let pnz = nz + 2;
    let node_count = pnx * pny * pnz;

    // Build boundary-padded signed field `phi = density - iso`.
    // Positive = inside fluid, negative = outside (air/wall pad).
    // Nudge exact zeros slightly negative so every crossing has strictly opposite signs.
    let mut phi = vec![-iso; node_count];
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let d = cell_density[i + nx * (j + ny * k)];
                let mut v = d - iso;
                if v.abs() < 1e-12 {
                    v = -1e-12;
                }
                let p_idx = (i + 1) + pnx * ((j + 1) + pny * (k + 1));
                phi[p_idx] = v;
            }
        }
    }

    // Flat O(1) edge vertex cache: 7 positive-offset directions per node.
    let mut edge_verts = vec![u32::MAX; node_count * 7];
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut triangles: Vec<[u32; 3]> = Vec::new();

    let node_pos = |pi: usize, pj: usize, pk: usize| -> [f64; 3] {
        [
            origin[0] + (pi as f64 - 0.5) * dx,
            origin[1] + (pj as f64 - 0.5) * dx,
            origin[2] + (pk as f64 - 0.5) * dx,
        ]
    };

    let mut get_edge_vertex = |a: (usize, usize, usize), b: (usize, usize, usize)| -> u32 {
        // Ensure `lo < hi` lexicographically so every shared edge maps to one unique slot.
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let lo_idx = lo.0 + pnx * (lo.1 + pny * lo.2);
        let hi_idx = hi.0 + pnx * (hi.1 + pny * hi.2);
        let slot = edge_slot(hi.0 - lo.0, hi.1 - lo.1, hi.2 - lo.2);
        let cache_idx = lo_idx * 7 + slot;
        let existing = edge_verts[cache_idx];
        if existing != u32::MAX {
            return existing;
        }
        let va = phi[lo_idx];
        let vb = phi[hi_idx];
        let denom = vb - va;
        let t = if denom.abs() > 1e-30 {
            (-va / denom).clamp(1e-6, 1.0 - 1e-6)
        } else {
            0.5
        };
        let pa = node_pos(lo.0, lo.1, lo.2);
        let pb = node_pos(hi.0, hi.1, hi.2);
        let p = [
            pa[0] + (pb[0] - pa[0]) * t,
            pa[1] + (pb[1] - pa[1]) * t,
            pa[2] + (pb[2] - pa[2]) * t,
        ];
        let id = positions.len() as u32;
        positions.push(p);
        edge_verts[cache_idx] = id;
        id
    };

    // Walk every cube `(ci, cj, ck)` in ascending order; skip fully outside/inside cubes.
    for ck in 0..(pnz - 1) {
        for cj in 0..(pny - 1) {
            for ci in 0..(pnx - 1) {
                let mut inside_count = 0usize;
                let mut corner_phi = [0.0_f64; 8];
                let mut corner_coords = [(0usize, 0usize, 0usize); 8];
                for c in 0..8 {
                    let off = CORNER_OFFSETS[c];
                    let pi = ci + off[0];
                    let pj = cj + off[1];
                    let pk = ck + off[2];
                    let val = phi[pi + pnx * (pj + pny * pk)];
                    corner_phi[c] = val;
                    corner_coords[c] = (pi, pj, pk);
                    if val > 0.0 {
                        inside_count += 1;
                    }
                }
                if inside_count == 0 || inside_count == 8 {
                    continue;
                }

                for tet in &KUHN_TETS {
                    let mut inside: [usize; 4] = [0; 4];
                    let mut outside: [usize; 4] = [0; 4];
                    let mut ni = 0usize;
                    let mut no = 0usize;
                    for &c in tet {
                        if corner_phi[c] > 0.0 {
                            inside[ni] = c;
                            ni += 1;
                        } else {
                            outside[no] = c;
                            no += 1;
                        }
                    }
                    if ni == 0 || ni == 4 {
                        continue;
                    }

                    // Determine permutation parity of reordering `tet` into `[a, b, c, d]`
                    // relative to the positively oriented tetrahedron `tet`.
                    let perm = match ni {
                        1 => [inside[0], outside[0], outside[1], outside[2]],
                        3 => [outside[0], inside[0], inside[1], inside[2]],
                        _ => [inside[0], inside[1], outside[0], outside[1]],
                    };
                    let even = is_even_permutation(tet, &perm);

                    match ni {
                        1 => {
                            // `perm[0]` is inside, `perm[1..4]` are outside.
                            let a = corner_coords[perm[0]];
                            let b = corner_coords[perm[1]];
                            let c = corner_coords[perm[2]];
                            let d = corner_coords[perm[3]];
                            let p_ab = get_edge_vertex(a, b);
                            let p_ac = get_edge_vertex(a, c);
                            let p_ad = get_edge_vertex(a, d);
                            if even {
                                triangles.push([p_ab, p_ac, p_ad]);
                            } else {
                                triangles.push([p_ab, p_ad, p_ac]);
                            }
                        }
                        3 => {
                            // `perm[0]` is outside, `perm[1..4]` are inside (opposite winding).
                            let a = corner_coords[perm[0]];
                            let b = corner_coords[perm[1]];
                            let c = corner_coords[perm[2]];
                            let d = corner_coords[perm[3]];
                            let p_ab = get_edge_vertex(a, b);
                            let p_ac = get_edge_vertex(a, c);
                            let p_ad = get_edge_vertex(a, d);
                            if even {
                                triangles.push([p_ab, p_ad, p_ac]);
                            } else {
                                triangles.push([p_ab, p_ac, p_ad]);
                            }
                        }
                        2 => {
                            // `perm[0], perm[1]` inside; `perm[2], perm[3]` outside.
                            let a = corner_coords[perm[0]];
                            let b = corner_coords[perm[1]];
                            let c = corner_coords[perm[2]];
                            let d = corner_coords[perm[3]];
                            let p_ac = get_edge_vertex(a, c);
                            let p_ad = get_edge_vertex(a, d);
                            let p_bd = get_edge_vertex(b, d);
                            let p_bc = get_edge_vertex(b, c);
                            if even {
                                triangles.push([p_ac, p_ad, p_bd]);
                                triangles.push([p_ac, p_bd, p_bc]);
                            } else {
                                triangles.push([p_ac, p_bd, p_ad]);
                                triangles.push([p_ac, p_bc, p_bd]);
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
    }

    VariableMeshSample {
        positions,
        triangles,
    }
}

/// Returns true if `perm` is an even permutation of `base` (both length-4 arrays of distinct items).
#[inline]
fn is_even_permutation(base: &[usize; 4], perm: &[usize; 4]) -> bool {
    let mut pos = [0usize; 4];
    for i in 0..4 {
        for (j, &b) in base.iter().enumerate() {
            if b == perm[i] {
                pos[i] = j;
                break;
            }
        }
    }
    let mut inv = 0usize;
    for i in 0..4 {
        for j in (i + 1)..4 {
            if pos[i] > pos[j] {
                inv += 1;
            }
        }
    }
    inv % 2 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_density_produces_watertight_manifold_with_accurate_volume() {
        // [0, 0.5] x [0, 1.0] x [0, 0.8] inside [0, 2.0] x [0, 1.0] x [0, 1.0], dx = 0.0625
        let (nx, ny, nz) = (32, 16, 16);
        let dx = 0.0625;
        let mut dens = vec![0.0_f64; nx * ny * nz];
        for k in 0..nz {
            let z = (k as f64 + 0.5) * dx;
            for j in 0..ny {
                let y = (j as f64 + 0.5) * dx;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * dx;
                    if x <= 0.5 && y <= 1.0 && z <= 0.8 {
                        dens[i + nx * (j + ny * k)] = 1.0;
                    }
                }
            }
        }
        let mesh = extract_surface_mesh(&dens, nx, ny, nz, dx, [0.0; 3], 0.5);
        let m = measure_mesh(&mesh.positions, &mesh.triangles);
        assert!(m.closed, "mesh not closed: {m:?}");
        assert_eq!(m.boundary_edges, 0);
        assert_eq!(m.non_manifold_edges, 0);
        assert!(
            (m.volume - 0.4).abs() < 0.02,
            "expected volume ~0.4 m^3, got {}",
            m.volume
        );
    }

    #[test]
    fn kuhn_tetrahedra_have_positive_determinant() {
        for tet in &KUHN_TETS {
            let p = |c: usize| {
                let o = CORNER_OFFSETS[c];
                [o[0] as i32, o[1] as i32, o[2] as i32]
            };
            let a = p(tet[0]);
            let b = p(tet[1]);
            let c = p(tet[2]);
            let d = p(tet[3]);
            let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let e3 = [d[0] - a[0], d[1] - a[1], d[2] - a[2]];
            let det = e1[0] * (e2[1] * e3[2] - e2[2] * e3[1])
                - e1[1] * (e2[0] * e3[2] - e2[2] * e3[0])
                + e1[2] * (e2[0] * e3[1] - e2[1] * e3[0]);
            assert_eq!(det, 1, "tet {tet:?} has determinant {det}");
        }
    }
}
