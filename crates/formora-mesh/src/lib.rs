//! Algorithms on the mesh data of `formora-core`.
use formora_core::mesh::MeshAsset;
use formora_core::mesh::topology::{Corner, Face, Mesh};
use formora_core::scene::Result;
use serde::Serialize;

pub mod boolean;
pub mod check;
pub mod cleanup;
pub mod feedback;
pub mod fracture;
pub mod generative;
pub mod lod;
pub mod modeling;
pub mod modifier;
pub mod operations;
pub mod paint;
pub mod primitives;
pub mod procedural;
pub mod queries;
pub mod sculpt;
pub mod selection;
pub mod surfaces;
mod tessellation;
pub mod transform;
pub mod uv;

/// Compiles and runs the example of the page.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/mesh.md")]
struct MeshPage;

/// One triangle of a polygon. Corners are positions in the vertex list of the polygon,
/// so UVs, normals and colors of the corners stay available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolygonTriangle {
    pub polygon: String,
    pub corners: [usize; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCode {
    /// All corners are on one line or in one point. There are no triangles.
    DegeneratePolygon,
    /// The outline crosses or overlaps itself. There are no triangles.
    SelfIntersectingPolygon,
    /// The triangles are complete, but do not use some repeated points or spikes.
    CollapsedPolygonCorners,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TessellationDiagnostic {
    pub polygon: String,
    pub code: DiagnosticCode,
    /// The corners that no triangle uses.
    pub corners: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Tessellation {
    pub triangles: Vec<PolygonTriangle>,
    pub diagnostics: Vec<TessellationDiagnostic>,
}

/// Triangulation as a method of [`MeshAsset`], which another crate owns.
pub trait Tessellate {
    /// Triangles for all polygons, in ID order. Stored triangles are not included.
    /// A polygon that has no triangulation gets a diagnostic and does not stop the others.
    fn tessellate(&self) -> Result<Tessellation>;
}

impl Tessellate for MeshAsset {
    fn tessellate(&self) -> Result<Tessellation> {
        self.validate()?;
        Ok(tessellate_valid(self))
    }
}

/// [`Tessellate::tessellate`] for an asset that is known to be valid.
pub fn tessellate_valid(asset: &MeshAsset) -> Tessellation {
    let mut output = Tessellation::default();
    for (id, polygon) in &asset.polygons {
        let points: Vec<_> = polygon.vertices.iter().map(|v| asset.vertices[v]).collect();
        let (triangles, problem) = tessellation::triangulate(&points);
        output
            .triangles
            .extend(triangles.into_iter().map(|corners| PolygonTriangle {
                polygon: id.clone(),
                corners,
            }));
        output
            .diagnostics
            .extend(problem.map(|problem| TessellationDiagnostic {
                polygon: id.clone(),
                code: problem.code,
                corners: problem.corners,
            }));
    }
    output
}

/// A face of a [`Mesh`] with no triangles, or with corners that no triangle uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceDiagnostic {
    pub face: Face,
    pub code: DiagnosticCode,
    pub corners: Vec<Corner>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Triangulation {
    /// In the order of the faces, with the winding of the face.
    pub triangles: Vec<[Corner; 3]>,
    pub diagnostics: Vec<FaceDiagnostic>,
}

/// The triangles of every face, by the rules of [`tessellate_valid`].
pub fn triangulate(mesh: &Mesh) -> Triangulation {
    let mut output = Triangulation::default();
    for face in mesh.faces() {
        let corners: Vec<_> = mesh.face_corners(face).collect();
        let (triangles, problem) = tessellation::triangulate(&points(mesh, &corners));
        let of_mesh = |triangle: [usize; 3]| triangle.map(|i| corners[i]);
        output.triangles.extend(triangles.into_iter().map(of_mesh));
        output
            .diagnostics
            .extend(problem.map(|problem| FaceDiagnostic {
                face,
                code: problem.code,
                corners: problem.corners.iter().map(|i| corners[*i]).collect(),
            }));
    }
    output
}

fn points(mesh: &Mesh, corners: &[Corner]) -> Vec<[f64; 3]> {
    let point = |corner: &Corner| mesh.position(mesh.corner_vertex(*corner));
    corners.iter().map(point).collect()
}
