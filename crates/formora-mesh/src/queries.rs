//! Walks over the elements of a mesh. Each one takes linear time for the part that it visits.
use formora_core::mesh::topology::{Edge, Face, Mesh, Vertex};

/// The faces around a vertex, counterclockwise when seen from the front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fan {
    pub faces: Vec<Face>,
    /// The last face is a neighbour of the first one. Otherwise the vertex is on a boundary.
    pub closed: bool,
}

/// Edges with one face, each connected to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boundary {
    pub edges: Vec<Edge>,
    /// False when a non-manifold edge ends the chain.
    pub closed: bool,
}

/// Elements that are connected through edges. A vertex without an edge is a part of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub vertices: Vec<Vertex>,
    pub edges: Vec<Edge>,
    pub faces: Vec<Face>,
}

/// None unless the faces of the vertex are one fan with consistent winding.
pub fn vertex_fan(_mesh: &Mesh, _vertex: Vertex) -> Option<Fan> {
    todo!("#133: vertex fan")
}

pub fn boundaries(_mesh: &Mesh) -> Vec<Boundary> {
    todo!("#133: boundary loops")
}

pub fn parts(_mesh: &Mesh) -> Vec<Part> {
    todo!("#133: connected parts")
}
