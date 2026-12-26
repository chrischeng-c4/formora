//! Topology seam-cut islands (for unwrap) and UV-space islands (for pack, transform, check).
use super::math::UnionFind;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Corner, Domain, Face, Mesh, Value as Attr};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Maximum UV distance for two shared-edge corners to belong to the same UV island.
pub const UV_WELD_EPS: f64 = 1e-9;

/// A connected component of faces separated by seam edges and open boundaries.
pub struct SeamIsland {
    pub faces: Vec<Face>,
    /// UV vertices (each represents a merged group of corners sharing a mesh vertex).
    pub uv_positions: Vec<[f64; 3]>,
    /// For each corner handle index, its local UV vertex index inside this island.
    pub corner_uv: BTreeMap<usize, usize>,
    /// Triangulated island triangles referencing local UV vertex indices.
    pub triangles: Vec<[usize; 3]>,
    /// Which local UV vertices lie on the cut boundary (mesh boundary or seam edge).
    pub boundary_vertices: Vec<bool>,
    /// Total number of boundary edges on this island (0 => closed surface => `uv.needs_seam`).
    pub boundary_edge_count: usize,
}

/// A connected component of faces in UV space, ordered by minimum `face.index()`.
pub struct UvIsland {
    pub faces: Vec<Face>,
    pub corners: Vec<Corner>,
    pub bounds: [f64; 4], // [min_u, min_v, max_u, max_v]
}

fn uv_err(code: Code, path: &str, message: String, hint: &str) -> Error {
    Error::new(code, path, message).hint(hint)
}

/// Checks whether an edge is manifold for UV operations (at most 2 face sides with opposite winding).
fn check_manifold_and_seams(mesh: &Mesh) -> Result<Vec<bool>> {
    let has_seam = mesh
        .layers()
        .iter()
        .any(|l| l.name == "seam" && l.domain == Domain::Edge);
    let mut is_seam = vec![false; mesh.places(Domain::Edge)];
    for edge in mesh.edges() {
        let corners = mesh.edge_corners(edge);
        if corners.len() > 2 {
            let msg = format!(
                "edge {} has {} incident face sides (expected at most 2)",
                mesh.id(edge),
                corners.len()
            );
            return Err(uv_err(
                Code::UvNonManifold,
                "/mesh",
                msg,
                "repair non-manifold edges before unwrapping",
            ));
        }
        if corners.len() == 2 && mesh.corner_vertex(corners[0]) == mesh.corner_vertex(corners[1]) {
            let msg = format!(
                "edge {} has inconsistent face winding between adjacent faces",
                mesh.id(edge)
            );
            return Err(uv_err(
                Code::UvNonManifold,
                "/mesh",
                msg,
                "make adjacent face winding consistent before unwrapping",
            ));
        }
        if has_seam {
            is_seam[edge.index()] = matches!(mesh.value("seam", edge), Ok(Attr::Bool(true)));
        }
    }
    Ok(is_seam)
}

/// Builds seam-cut islands ready for `uv.unwrap`. Fails with `uv.non_manifold` or `uv.needs_seam`.
pub fn build_seam_islands(mesh: &Mesh) -> Result<Vec<SeamIsland>> {
    let is_seam = check_manifold_and_seams(mesh)?;
    let faces: Vec<Face> = mesh.faces().collect();
    if faces.is_empty() {
        return Ok(Vec::new());
    }
    let face_places = mesh.places(Domain::Face);
    let mut face_uf = UnionFind::new(face_places);
    let corner_places = mesh.places(Domain::Corner);
    let mut corner_uf = UnionFind::new(corner_places);

    for edge in mesh.edges() {
        if is_seam[edge.index()] {
            continue;
        }
        let corners = mesh.edge_corners(edge);
        if corners.len() == 2 {
            let (c0, c1) = (corners[0], corners[1]);
            let f0 = mesh.corner_face(c0);
            let f1 = mesh.corner_face(c1);
            face_uf.union(f0.index(), f1.index());
            // Opposite winding across manifold edge: c0's start matches next(c1)'s start, and vice versa.
            let n0 = mesh.next_corner(c0);
            let n1 = mesh.next_corner(c1);
            corner_uf.union(c0.index(), n1.index());
            corner_uf.union(n0.index(), c1.index());
        }
    }

    let mut groups: BTreeMap<usize, Vec<Face>> = BTreeMap::new();
    for face in faces {
        groups
            .entry(face_uf.find(face.index()))
            .or_default()
            .push(face);
    }

    let tri = crate::triangulate(mesh);
    let mut face_tris: BTreeMap<usize, Vec<[Corner; 3]>> = BTreeMap::new();
    for t in tri.triangles {
        let f = mesh.corner_face(t[0]);
        face_tris.entry(f.index()).or_default().push(t);
    }

    let mut islands = Vec::with_capacity(groups.len());
    for (_, mut island_faces) in groups {
        island_faces.sort_unstable_by_key(|f| f.index());
        let mut root_to_local: BTreeMap<usize, usize> = BTreeMap::new();
        let mut uv_positions: Vec<[f64; 3]> = Vec::new();
        let mut corner_uv: BTreeMap<usize, usize> = BTreeMap::new();
        let mut boundary_edge_count = 0usize;
        let mut boundary_flags: Vec<bool> = Vec::new();

        for &face in &island_faces {
            for corner in mesh.face_corners(face) {
                let r = corner_uf.find(corner.index());
                let local = *root_to_local.entry(r).or_insert_with(|| {
                    let idx = uv_positions.len();
                    uv_positions.push(mesh.position(mesh.corner_vertex(corner)));
                    boundary_flags.push(false);
                    idx
                });
                corner_uv.insert(corner.index(), local);
            }
        }

        // Count boundary edges inside this island (either mesh boundary or seam edge).
        for &face in &island_faces {
            for corner in mesh.face_corners(face) {
                let edge = mesh.corner_edge(corner);
                let corners = mesh.edge_corners(edge);
                let is_cut = is_seam[edge.index()] || corners.len() == 1;
                if is_cut {
                    boundary_edge_count += 1;
                    let a = corner_uv[&corner.index()];
                    let b = corner_uv[&mesh.next_corner(corner).index()];
                    boundary_flags[a] = true;
                    boundary_flags[b] = true;
                }
            }
        }

        if boundary_edge_count == 0 {
            let msg = format!(
                "closed surface component starting at face {} has no seam or boundary",
                mesh.id(island_faces[0])
            );
            return Err(uv_err(
                Code::UvNeedsSeam,
                "/mesh",
                msg,
                "mark seam edges with uv.mark_seam before running uv.unwrap",
            ));
        }

        let mut triangles = Vec::new();
        for &face in &island_faces {
            if let Some(tris) = face_tris.get(&face.index()) {
                for t in tris {
                    triangles.push([
                        corner_uv[&t[0].index()],
                        corner_uv[&t[1].index()],
                        corner_uv[&t[2].index()],
                    ]);
                }
            }
        }

        islands.push(SeamIsland {
            faces: island_faces,
            uv_positions,
            corner_uv,
            triangles,
            boundary_vertices: boundary_flags,
            boundary_edge_count,
        });
    }

    islands.sort_unstable_by_key(|isl| isl.faces[0].index());
    Ok(islands)
}

/// Reads all corner UVs from a named corner Vec2 layer, returning `uv.layer_not_found` if absent.
pub fn read_uv_layer(mesh: &Mesh, layer: &str, path: &str) -> Result<Vec<[f64; 2]>> {
    let found = mesh.layers().into_iter().find(|l| l.name == layer);
    let Some(info) = found else {
        let msg = format!("mesh has no UV layer {:?}", layer);
        return Err(uv_err(
            Code::UvLayerNotFound,
            path,
            msg,
            "run uv.unwrap or uv.project to create the UV layer first",
        ));
    };
    if info.domain != Domain::Corner
        || info.kind != formora_core::mesh::topology::AttributeType::Vec2
    {
        let msg = format!("layer {:?} is not a corner vec2 UV layer", layer);
        return Err(uv_err(
            Code::UvLayerNotFound,
            path,
            msg,
            "choose a corner vec2 attribute name such as \"uv\"",
        ));
    }
    let mut uvs = vec![[0.0; 2]; mesh.places(Domain::Corner)];
    for face in mesh.faces() {
        for corner in mesh.face_corners(face) {
            uvs[corner.index()] = match mesh.value(layer, corner) {
                Ok(Attr::Vec2(uv)) => uv,
                _ => [0.0; 2],
            };
        }
    }
    Ok(uvs)
}

/// Partitions faces into UV-space islands sorted by minimum `face.index()`.
pub fn build_uv_islands(mesh: &Mesh, uvs: &[[f64; 2]]) -> Vec<UvIsland> {
    let faces: Vec<Face> = mesh.faces().collect();
    if faces.is_empty() {
        return Vec::new();
    }
    let mut uf = UnionFind::new(mesh.places(Domain::Face));
    for edge in mesh.edges() {
        let corners = mesh.edge_corners(edge);
        if corners.len() != 2 {
            continue;
        }
        let (c0, c1) = (corners[0], corners[1]);
        if mesh.corner_vertex(c0) == mesh.corner_vertex(c1) {
            continue;
        }
        let n0 = mesh.next_corner(c0);
        let n1 = mesh.next_corner(c1);
        let d0 = libm::hypot(
            uvs[c0.index()][0] - uvs[n1.index()][0],
            uvs[c0.index()][1] - uvs[n1.index()][1],
        );
        let d1 = libm::hypot(
            uvs[n0.index()][0] - uvs[c1.index()][0],
            uvs[n0.index()][1] - uvs[c1.index()][1],
        );
        if d0 <= UV_WELD_EPS && d1 <= UV_WELD_EPS {
            uf.union(mesh.corner_face(c0).index(), mesh.corner_face(c1).index());
        }
    }

    let mut groups: BTreeMap<usize, Vec<Face>> = BTreeMap::new();
    for face in faces {
        groups.entry(uf.find(face.index())).or_default().push(face);
    }

    let mut islands = Vec::with_capacity(groups.len());
    for (_, mut island_faces) in groups {
        island_faces.sort_unstable_by_key(|f| f.index());
        let mut corners = Vec::new();
        let mut min_u = f64::INFINITY;
        let mut min_v = f64::INFINITY;
        let mut max_u = f64::NEG_INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for &face in &island_faces {
            for corner in mesh.face_corners(face) {
                let uv = uvs[corner.index()];
                min_u = min_u.min(uv[0]);
                min_v = min_v.min(uv[1]);
                max_u = max_u.max(uv[0]);
                max_v = max_v.max(uv[1]);
                corners.push(corner);
            }
        }
        islands.push(UvIsland {
            faces: island_faces,
            corners,
            bounds: [min_u, min_v, max_u, max_v],
        });
    }
    islands.sort_unstable_by_key(|isl| isl.faces[0].index());
    islands
}
