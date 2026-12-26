//! Deterministic closed-manifold Voronoi cell fracture with watertight half-plane clipping
//! and oriented cap polygons. See `docs/fracture.md`.
use formora_core::error::{Code, Error};
use formora_core::fracture::{
    FractureData, FractureDistribution, FractureFaceData, FractureLink, FracturePieceData,
    MAX_FRACTURE_PIECES, MIN_FRACTURE_PIECES, encode_fracture_data,
};
use formora_core::mesh::MeshAsset;
use formora_core::operation::Result;
use formora_core::sim_cache::hex_sha256;
use glam::DVec3;
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;

/// Result of running Voronoi cell fracture on a closed manifold [`MeshAsset`].
#[derive(Debug, Clone)]
pub struct FractureResult {
    pub data: FractureData,
    /// Canonical `FFRC` binary bytes ready to persist as a content-addressed asset.
    pub encoded: Vec<u8>,
    /// Deterministic SHA-256 hex digest of the fracture geometry and links.
    pub data_hash: String,
    pub source_volume: f64,
    pub total_volume: f64,
    pub euler_all_two: bool,
    pub all_closed_manifold: bool,
}

/// Deterministic SplitMix64 PRNG (zero OS state, platform-independent).
struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform `f64` in `[0.0, 1.0)`.
    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11; // 53 bits of mantissa
        (bits as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

#[derive(Debug, Clone)]
struct PolyFace {
    verts: Vec<usize>,
    normal: DVec3,
    neighbor: Option<u32>,
    is_inner: bool,
}

#[derive(Debug, Clone)]
struct PolyCell {
    verts: Vec<DVec3>,
    faces: Vec<PolyFace>,
}

fn non_manifold(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::FractureNonManifold, path, message.into())
        .hint("provide a closed, consistently wound manifold mesh (no open boundaries or non-manifold edges)")
}

/// Extracts a validated closed manifold polyhedron from a [`MeshAsset`].
fn extract_source_polyhedron(
    asset: &MeshAsset,
    path: &str,
) -> Result<(PolyCell, f64, DVec3, DVec3, f64)> {
    // Map string vertex IDs deterministically in BTreeMap order to dense indices.
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    let mut verts = Vec::with_capacity(asset.vertices.len());
    for (vid, &pos) in &asset.vertices {
        if !pos.iter().all(|c| c.is_finite()) {
            return Err(non_manifold(
                path,
                "source mesh contains non-finite vertex position",
            ));
        }
        let idx = verts.len();
        id_to_idx.insert(vid.as_str(), idx);
        verts.push(DVec3::from_array(pos));
    }

    let mut raw_faces: Vec<Vec<usize>> = Vec::new();
    for poly in asset.polygons.values() {
        let mut loop_idx = Vec::with_capacity(poly.vertices.len());
        for vid in &poly.vertices {
            let Some(&idx) = id_to_idx.get(vid.as_str()) else {
                return Err(non_manifold(
                    path,
                    format!("polygon references missing vertex \"{vid}\""),
                ));
            };
            loop_idx.push(idx);
        }
        raw_faces.push(loop_idx);
    }
    for tri in asset.triangles.values() {
        let mut loop_idx = Vec::with_capacity(3);
        for vid in &tri.vertices {
            let Some(&idx) = id_to_idx.get(vid.as_str()) else {
                return Err(non_manifold(
                    path,
                    format!("triangle references missing vertex \"{vid}\""),
                ));
            };
            loop_idx.push(idx);
        }
        raw_faces.push(loop_idx);
    }

    if verts.len() < 4 || raw_faces.len() < 4 {
        return Err(non_manifold(
            path,
            "mesh must have at least 4 vertices and 4 faces to form a closed volume",
        ));
    }

    // Remove unused vertices while remapping indices.
    let mut used = vec![false; verts.len()];
    for f in &raw_faces {
        if f.len() < 3 {
            return Err(non_manifold(
                path,
                "source mesh contains a face with fewer than 3 vertices",
            ));
        }
        for &vi in f {
            used[vi] = true;
        }
        let unique: BTreeSet<usize> = f.iter().copied().collect();
        if unique.len() != f.len() {
            return Err(non_manifold(
                path,
                "source mesh contains a face with repeated vertices",
            ));
        }
    }
    let mut remap = vec![usize::MAX; verts.len()];
    let mut compact_verts = Vec::new();
    for (i, &is_used) in used.iter().enumerate() {
        if is_used {
            remap[i] = compact_verts.len();
            compact_verts.push(verts[i]);
        }
    }
    for f in &mut raw_faces {
        for vi in f.iter_mut() {
            *vi = remap[*vi];
        }
    }

    // Validate closed 2-manifold edge pairing and consistent outward winding.
    let mut directed: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut undirected: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut faces = Vec::with_capacity(raw_faces.len());
    for f in raw_faces {
        let normal = face_normal(&compact_verts, &f);
        if normal.length_squared() < 1e-24 {
            return Err(non_manifold(
                path,
                "source mesh contains a zero-area degenerate face",
            ));
        }
        for k in 0..f.len() {
            let a = f[k];
            let b = f[(k + 1) % f.len()];
            let dc = directed.entry((a, b)).or_insert(0);
            *dc += 1;
            if *dc > 1 {
                return Err(non_manifold(
                    path,
                    "source mesh has inconsistent winding or duplicate directed edge",
                ));
            }
            let uc = undirected.entry((a.min(b), a.max(b))).or_insert(0);
            *uc += 1;
        }
        faces.push(PolyFace {
            verts: f,
            normal: normal.normalize(),
            neighbor: None,
            is_inner: false,
        });
    }

    for (&(a, b), &count) in &undirected {
        if count != 2 {
            return Err(non_manifold(
                path,
                if count == 1 {
                    format!("source mesh is open (boundary edge between vertices {a} and {b})")
                } else {
                    format!(
                        "source mesh has non-manifold edge between vertices {a} and {b} ({count} faces)"
                    )
                },
            ));
        }
        if !directed.contains_key(&(a, b)) || !directed.contains_key(&(b, a)) {
            return Err(non_manifold(
                path,
                format!("source mesh has inconsistent winding across edge ({a}, {b})"),
            ));
        }
    }

    let cell = PolyCell {
        verts: compact_verts,
        faces,
    };
    let (volume, _centroid) = cell_volume_and_centroid(&cell);
    if !volume.is_finite() || volume <= 1e-12 {
        return Err(non_manifold(
            path,
            format!("source mesh must have positive outward volume, got {volume}"),
        ));
    }

    let mut min_pt = cell.verts[0];
    let mut max_pt = cell.verts[0];
    for &p in &cell.verts[1..] {
        min_pt = min_pt.min(p);
        max_pt = max_pt.max(p);
    }
    let diag = (max_pt - min_pt).length();
    if !diag.is_finite() || diag <= 1e-9 {
        return Err(non_manifold(path, "source mesh bounding box is degenerate"));
    }

    Ok((cell, volume, min_pt, max_pt, diag))
}

fn face_normal(verts: &[DVec3], f: &[usize]) -> DVec3 {
    let mut n = DVec3::ZERO;
    let p0 = verts[f[0]];
    for i in 1..f.len() - 1 {
        let e1 = verts[f[i]] - p0;
        let e2 = verts[f[i + 1]] - p0;
        n += e1.cross(e2);
    }
    n
}

fn face_area_and_centroid(verts: &[DVec3], f: &[usize]) -> (f64, DVec3) {
    let p0 = verts[f[0]];
    let mut area_sum = 0.0;
    let mut weighted_c = DVec3::ZERO;
    for i in 1..f.len() - 1 {
        let p1 = verts[f[i]];
        let p2 = verts[f[i + 1]];
        let cross = (p1 - p0).cross(p2 - p0);
        let tri_area = 0.5 * cross.length();
        let tri_c = (p0 + p1 + p2) * (1.0 / 3.0);
        area_sum += tri_area;
        weighted_c += tri_c * tri_area;
    }
    let c = if area_sum > 1e-18 {
        weighted_c / area_sum
    } else {
        p0
    };
    (area_sum, c)
}

fn cell_volume_and_centroid(cell: &PolyCell) -> (f64, DVec3) {
    if cell.verts.is_empty() || cell.faces.is_empty() {
        return (0.0, DVec3::ZERO);
    }
    // Anchor tetrahedra at vertex average to maximize f64 cancellation accuracy.
    let inv_n = 1.0 / (cell.verts.len() as f64);
    let anchor = cell.verts.iter().copied().fold(DVec3::ZERO, |a, b| a + b) * inv_n;

    let mut vol6 = 0.0;
    let mut centroid_accum = DVec3::ZERO;
    for f in &cell.faces {
        if f.verts.len() < 3 {
            continue;
        }
        let p0 = cell.verts[f.verts[0]] - anchor;
        for i in 1..f.verts.len() - 1 {
            let p1 = cell.verts[f.verts[i]] - anchor;
            let p2 = cell.verts[f.verts[i + 1]] - anchor;
            let v6 = p0.dot(p1.cross(p2));
            vol6 += v6;
            centroid_accum += (p0 + p1 + p2) * v6;
        }
    }
    let volume = vol6 / 6.0;
    let centroid = if vol6.abs() > 1e-24 {
        anchor + centroid_accum / (4.0 * vol6)
    } else {
        anchor
    };
    (volume, centroid)
}

fn is_convex_polyhedron(cell: &PolyCell, eps: f64) -> bool {
    for f in &cell.faces {
        let p0 = cell.verts[f.verts[0]];
        for &v in &cell.verts {
            if (v - p0).dot(f.normal) > eps {
                return false;
            }
        }
    }
    true
}

fn is_inside_convex(cell: &PolyCell, p: DVec3, margin: f64) -> bool {
    for f in &cell.faces {
        let p0 = cell.verts[f.verts[0]];
        if (p - p0).dot(f.normal) > -margin {
            return false;
        }
    }
    true
}

fn generate_seeds(
    cell: &PolyCell,
    pieces: usize,
    distribution: &FractureDistribution,
    seed: u64,
    min_pt: DVec3,
    max_pt: DVec3,
    diag: f64,
) -> Vec<DVec3> {
    let mut rng = Rng64::new(seed);
    let extents = max_pt - min_pt;
    let min_axis = extents.x.min(extents.y).min(extents.z).max(1e-9);
    let margin = (min_axis * 1e-4).min(diag * 1e-5);
    let min_sep_sq = (diag * 1e-5) * (diag * 1e-5);
    let (_, mesh_centroid) = cell_volume_and_centroid(cell);

    let mut seeds: Vec<DVec3> = Vec::with_capacity(pieces);
    let max_attempts = pieces.saturating_mul(200).max(5_000);
    let mut attempts = 0usize;

    while seeds.len() < pieces && attempts < max_attempts {
        attempts += 1;
        let candidate = match distribution {
            FractureDistribution::Uniform => DVec3::new(
                rng.range(min_pt.x + margin, max_pt.x - margin),
                rng.range(min_pt.y + margin, max_pt.y - margin),
                rng.range(min_pt.z + margin, max_pt.z - margin),
            ),
            FractureDistribution::Radial { center } => {
                let c = DVec3::from_array(*center);
                let z = rng.range(-1.0, 1.0);
                let phi = rng.range(0.0, TAU);
                let r_xy = libm::sqrt((1.0 - z * z).max(0.0));
                let dir = DVec3::new(r_xy * libm::cos(phi), r_xy * libm::sin(phi), z);
                // Radially concentrate points near `center` using cubic falloff.
                let dist = diag * 0.6 * libm::pow(rng.next_f64(), 2.2);
                c + dir * dist
            }
        };
        let clamped = if is_inside_convex(cell, candidate, margin) {
            candidate
        } else if matches!(distribution, FractureDistribution::Radial { .. }) {
            // Pull radial samples inside the mesh deterministically toward bounds.
            let t = 0.05 + 0.9 * rng.next_f64();
            let pulled = candidate.lerp(mesh_centroid, t);
            if is_inside_convex(cell, pulled, margin) {
                pulled
            } else {
                continue;
            }
        } else {
            continue;
        };
        if seeds
            .iter()
            .any(|s| s.distance_squared(clamped) < min_sep_sq)
        {
            continue;
        }
        seeds.push(clamped);
    }

    // Deterministic fallback grid jitter if random sampling stopped short on a thin/skewed shape.
    let mut fallback_idx = 0_u64;
    while seeds.len() < pieces {
        fallback_idx += 1;
        let u = rng.range(0.05, 0.95);
        let base = DVec3::new(
            rng.range(min_pt.x + margin, max_pt.x - margin),
            rng.range(min_pt.y + margin, max_pt.y - margin),
            rng.range(min_pt.z + margin, max_pt.z - margin),
        );
        let p = base.lerp(mesh_centroid, u * 0.5);
        if is_inside_convex(cell, p, margin * 0.1)
            && !seeds
                .iter()
                .any(|s| s.distance_squared(p) < min_sep_sq * 0.01)
        {
            seeds.push(p);
        } else if fallback_idx > (pieces as u64).saturating_mul(200) {
            seeds.push(mesh_centroid + DVec3::new(1e-4 * (fallback_idx as f64), 0.0, 0.0));
        }
    }

    seeds
}

/// Clips a convex [`PolyCell`] against the half-space `dot(p - mid, normal) <= 0`.
/// Tracks `neighbor_id` on the newly created cap face and guarantees closed manifold edges.
fn clip_cell_by_plane(
    cell: &PolyCell,
    mid: DVec3,
    normal: DVec3,
    neighbor_id: u32,
    eps: f64,
    diag: f64,
) -> PolyCell {
    let n_verts = cell.verts.len();
    let mut dists = Vec::with_capacity(n_verts);
    let mut any_outside = false;
    let mut any_inside = false;
    for &v in &cell.verts {
        let d = (v - mid).dot(normal);
        if d > eps {
            any_outside = true;
        } else if d < -eps {
            any_inside = true;
        }
        dists.push(d);
    }

    if !any_outside {
        return cell.clone();
    }
    if !any_inside {
        return PolyCell {
            verts: Vec::new(),
            faces: Vec::new(),
        };
    }

    let mut new_verts = cell.verts.clone();
    let mut split_cache: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut get_split = |a: usize, b: usize, da: f64, db: f64| -> usize {
        let key = (a.min(b), a.max(b));
        if let Some(&idx) = split_cache.get(&key) {
            return idx;
        }
        // Compute intersection in canonical endpoint order for watertight adjacency.
        let (p_lo, p_hi, d_lo, d_hi) = if a < b {
            (cell.verts[a], cell.verts[b], da, db)
        } else {
            (cell.verts[b], cell.verts[a], db, da)
        };
        let denom = d_lo - d_hi;
        let t = if denom.abs() > 1e-30 {
            (d_lo / denom).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let p = p_lo + (p_hi - p_lo) * t;
        let idx = new_verts.len();
        new_verts.push(p);
        split_cache.insert(key, idx);
        idx
    };

    let mut new_faces: Vec<PolyFace> = Vec::with_capacity(cell.faces.len() + 1);
    let mut on_plane_verts: BTreeSet<usize> = BTreeSet::new();

    for face in &cell.faces {
        let k = face.verts.len();
        let mut out_loop: Vec<usize> = Vec::with_capacity(k + 1);
        for i in 0..k {
            let a = face.verts[i];
            let b = face.verts[(i + 1) % k];
            let da = dists[a];
            let db = dists[b];
            let a_in = da <= eps;
            let b_in = db <= eps;

            if a_in {
                if da >= -eps {
                    on_plane_verts.insert(a);
                }
                if out_loop.last().copied() != Some(a) {
                    out_loop.push(a);
                }
            }
            if (da < -eps && db > eps) || (da > eps && db < -eps) {
                let sv = get_split(a, b, da, db);
                on_plane_verts.insert(sv);
                if out_loop.last().copied() != Some(sv) {
                    out_loop.push(sv);
                }
            }
            let _ = b_in;
        }
        if out_loop.len() >= 2 && out_loop.first() == out_loop.last() {
            out_loop.pop();
        }
        if out_loop.len() >= 3 {
            new_faces.push(PolyFace {
                verts: out_loop,
                normal: face.normal,
                neighbor: face.neighbor,
                is_inner: face.is_inner,
            });
        }
    }

    // Build cap face directly by reversing unmatched boundary half-edges for watertightness.
    if on_plane_verts.len() >= 3 {
        let mut dir_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        for f in &new_faces {
            for i in 0..f.verts.len() {
                dir_edges.insert((f.verts[i], f.verts[(i + 1) % f.verts.len()]));
            }
        }
        let mut next_map: BTreeMap<usize, usize> = BTreeMap::new();
        let mut boundary_count = 0usize;
        let mut branching = false;
        for &(u, v) in &dir_edges {
            if !dir_edges.contains(&(v, u)) {
                boundary_count += 1;
                // Reversed boundary edge belongs to the cap polygon.
                if next_map.insert(v, u).is_some() {
                    branching = true;
                }
            }
        }

        let cap_loop = if !branching && boundary_count >= 3 {
            let start = *next_map.keys().next().unwrap();
            let mut cycle = Vec::with_capacity(boundary_count);
            let mut cur = start;
            let mut ok = true;
            for _ in 0..boundary_count {
                cycle.push(cur);
                match next_map.get(&cur) {
                    Some(&nxt) => cur = nxt,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok && cur == start && cycle.len() == boundary_count {
                Some(cycle)
            } else {
                None
            }
        } else {
            None
        };

        let cap_verts = cap_loop.or_else(|| {
            // Fallback: tangent-plane CCW angular sort around centroid.
            let pts: Vec<usize> = on_plane_verts.iter().copied().collect();
            if pts.len() < 3 {
                return None;
            }
            let c = pts
                .iter()
                .map(|&vi| new_verts[vi])
                .fold(DVec3::ZERO, |a, b| a + b)
                / (pts.len() as f64);
            let ref_axis = if normal.x.abs() < 0.9 {
                DVec3::X
            } else {
                DVec3::Y
            };
            let u = ref_axis.cross(normal).normalize();
            let v = normal.cross(u).normalize();
            let mut keyed: Vec<(f64, usize)> = pts
                .into_iter()
                .map(|vi| {
                    let rel = new_verts[vi] - c;
                    (libm::atan2(rel.dot(v), rel.dot(u)), vi)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            Some(keyed.into_iter().map(|(_, vi)| vi).collect())
        });

        if let Some(mut cv) = cap_verts {
            // Ensure outward cap normal aligns with cutting plane normal.
            if cv.len() >= 3 {
                let cn = face_normal(&new_verts, &cv);
                if cn.dot(normal) < 0.0 {
                    cv.reverse();
                }
                let (cap_area, _) = face_area_and_centroid(&new_verts, &cv);
                if cap_area > 1e-14 * diag * diag {
                    new_faces.push(PolyFace {
                        verts: cv,
                        normal,
                        neighbor: Some(neighbor_id),
                        is_inner: true,
                    });
                }
            }
        }
    }

    compact_cell(new_verts, new_faces)
}

fn compact_cell(verts: Vec<DVec3>, faces: Vec<PolyFace>) -> PolyCell {
    let mut used = vec![false; verts.len()];
    for f in &faces {
        for &vi in &f.verts {
            used[vi] = true;
        }
    }
    let mut remap = vec![usize::MAX; verts.len()];
    let mut compact_verts = Vec::new();
    for (i, &u) in used.iter().enumerate() {
        if u {
            remap[i] = compact_verts.len();
            compact_verts.push(verts[i]);
        }
    }
    let compact_faces = faces
        .into_iter()
        .map(|mut f| {
            for vi in &mut f.verts {
                *vi = remap[*vi];
            }
            f
        })
        .collect();
    PolyCell {
        verts: compact_verts,
        faces: compact_faces,
    }
}

fn piece_topology_stats(cell: &PolyCell) -> (i64, bool) {
    let mut directed: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut undirected: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for f in &cell.faces {
        if f.verts.len() < 3 {
            return (0, false);
        }
        for i in 0..f.verts.len() {
            let a = f.verts[i];
            let b = f.verts[(i + 1) % f.verts.len()];
            *directed.entry((a, b)).or_insert(0) += 1;
            *undirected.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }
    let closed_manifold = cell.verts.len() >= 4
        && cell.faces.len() >= 4
        && undirected.values().all(|&c| c == 2)
        && directed.values().all(|&c| c == 1)
        && undirected
            .keys()
            .all(|&(a, b)| directed.contains_key(&(a, b)) && directed.contains_key(&(b, a)));
    let v = cell.verts.len() as i64;
    let e = undirected.len() as i64;
    let f = cell.faces.len() as i64;
    (v - e + f, closed_manifold)
}

/// Fractures a closed manifold [`MeshAsset`] into `pieces` convex Voronoi cells.
pub fn voronoi_fracture(
    asset: &MeshAsset,
    pieces: usize,
    distribution: &FractureDistribution,
    seed: u64,
) -> Result<FractureResult> {
    if pieces > MAX_FRACTURE_PIECES {
        return Err(Error::new(
            Code::FractureTooManyPieces,
            "/pieces",
            format!("requested {pieces} pieces, which exceeds the limit of {MAX_FRACTURE_PIECES}"),
        )
        .hint(format!(
            "use a piece count between {MIN_FRACTURE_PIECES} and {MAX_FRACTURE_PIECES}"
        )));
    }
    if pieces < MIN_FRACTURE_PIECES {
        return Err(Error::new(
            Code::InputInvalid,
            "/pieces",
            format!("pieces must be at least {MIN_FRACTURE_PIECES}, got {pieces}"),
        ));
    }
    if let FractureDistribution::Radial { center } = distribution {
        if !center.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::InputInvalid,
                "/center",
                "radial distribution center must contain finite coordinates",
            ));
        }
    }

    let (source, source_volume, min_pt, max_pt, diag) =
        extract_source_polyhedron(asset, "/entity")?;
    let eps = diag * 1e-10;
    if !is_convex_polyhedron(&source, diag * 1e-5) {
        return Err(non_manifold(
            "/entity",
            "source mesh is concave; convex closed manifold meshes are supported",
        ));
    }

    let seeds = generate_seeds(&source, pieces, distribution, seed, min_pt, max_pt, diag);

    let mut out_pieces = Vec::with_capacity(seeds.len());
    let mut link_map: BTreeMap<(u32, u32), FractureLink> = BTreeMap::new();
    let mut total_volume = 0.0_f64;
    let mut euler_all_two = true;
    let mut all_closed_manifold = true;

    // Precompute neighbor index lists sorted by distance from each seed for exact early termination.
    for i in 0..seeds.len() {
        let si = seeds[i];
        let mut order: Vec<(f64, usize)> = (0..seeds.len())
            .filter(|&j| j != i)
            .map(|j| (si.distance_squared(seeds[j]), j))
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut cell = source.clone();
        let mut r_max = cell
            .verts
            .iter()
            .map(|v| si.distance(*v))
            .fold(0.0_f64, f64::max);

        for (dist_sq, j) in order {
            let dist = libm::sqrt(dist_sq);
            // Bisector plane sits at dist / 2 from seed `i`; if beyond cell radius, no clip is possible.
            if 0.5 * dist > r_max + eps {
                break;
            }
            if dist <= 1e-12 {
                continue;
            }
            let sj = seeds[j];
            let mid = (si + sj) * 0.5;
            let n = (sj - si) / dist;
            let next = clip_cell_by_plane(&cell, mid, n, j as u32, eps, diag);
            if next.faces.len() >= 4 {
                cell = next;
                r_max = cell
                    .verts
                    .iter()
                    .map(|v| si.distance(*v))
                    .fold(0.0_f64, f64::max);
            }
        }

        let (volume, centroid) = cell_volume_and_centroid(&cell);
        let (euler, closed) = piece_topology_stats(&cell);
        if euler != 2 {
            euler_all_two = false;
        }
        if !closed {
            all_closed_manifold = false;
        }
        total_volume += volume;

        // Collect symmetric links for `i < j`.
        for face in &cell.faces {
            if let Some(j) = face.neighbor {
                let id_i = i as u32;
                if id_i < j {
                    let (area, fc) = face_area_and_centroid(&cell.verts, &face.verts);
                    if area > 1e-12 {
                        link_map.insert(
                            (id_i, j),
                            FractureLink {
                                a: id_i,
                                b: j,
                                area,
                                centroid: fc.to_array(),
                                normal: face.normal.to_array(),
                            },
                        );
                    }
                }
            }
        }

        let positions = cell.verts.iter().map(|v| v.to_array()).collect();
        let faces = cell
            .faces
            .into_iter()
            .map(|f| FractureFaceData {
                vertices: f.verts.into_iter().map(|vi| vi as u32).collect(),
                is_inner: f.is_inner,
            })
            .collect();

        out_pieces.push(FracturePieceData {
            id: i as u32,
            positions,
            faces,
            centroid: centroid.to_array(),
            volume,
            euler,
            closed_manifold: closed,
        });
    }

    let links: Vec<FractureLink> = link_map.into_values().collect();
    let data = FractureData {
        pieces: out_pieces,
        links,
    };
    let encoded = encode_fracture_data(&data)?;
    let data_hash = hex_sha256(&encoded);

    Ok(FractureResult {
        data,
        encoded,
        data_hash,
        source_volume,
        total_volume,
        euler_all_two,
        all_closed_manifold,
    })
}
