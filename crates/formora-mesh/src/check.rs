//! What is wrong with the shape of a mesh. The type itself already rules out bad references
//! and numbers that are not finite.
use formora_core::mesh::topology::Mesh;

/// How many elements one finding names. An edge can have a million faces.
pub const MAX_NAMED: usize = 16;

/// The kinds, in the order of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FindingKind {
    /// More than two sides of faces use the edge.
    NonManifoldEdge,
    /// The faces at the vertex are not all connected through edges at this vertex.
    NonManifoldVertex,
    /// The two faces of an edge run along it in the same direction.
    InconsistentWinding,
    /// All corners of the face are on one line or in one point.
    ZeroAreaFace,
    /// Faces with the same vertices in the same order around, in either direction.
    DuplicateFaces,
    /// The face has a vertex more than once.
    RepeatedVertex,
    /// The vertex has no edge.
    LooseVertex,
}

/// The IDs of the elements of one problem, in the order of the mesh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    pub vertices: Vec<String>,
    pub edges: Vec<String>,
    pub faces: Vec<String>,
    /// How many elements are not named, because each list ends at [`MAX_NAMED`].
    pub omitted: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// All problems, also those that are not in `findings`.
    pub total: usize,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.total == 0
    }
}

/// Every problem of the mesh, sorted by kind and then by element. Keeps the first `max_findings`.
pub fn validate(_mesh: &Mesh, _max_findings: usize) -> Report {
    todo!("#133: validation of a Mesh")
}
