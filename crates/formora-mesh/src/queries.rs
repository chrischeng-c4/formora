//! Walks over the elements of a mesh. Each one takes linear time for the part that it visits.
use formora_core::mesh::topology::{Corner, Domain, Edge, Face, Mesh, Vertex};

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
pub fn vertex_fan(mesh: &Mesh, vertex: Vertex) -> Option<Fan> {
    let edges = mesh.vertex_edges(vertex);
    // For each edge: the corner whose side leaves the vertex, and the edge on the other side
    // of the corner whose side arrives. Counterclockwise, a face goes from the side that
    // leaves to the side that arrives.
    let mut leaving: Vec<Option<Corner>> = vec![None; edges.len()];
    let mut arriving: Vec<Option<Edge>> = vec![None; edges.len()];
    for (k, edge) in edges.iter().enumerate() {
        for corner in mesh.edge_corners(*edge) {
            let repeated = if mesh.corner_vertex(corner) == vertex {
                leaving[k].replace(corner).is_some()
            } else {
                let after = mesh.next_corner(corner);
                arriving[k].replace(mesh.corner_edge(after)).is_some()
            };
            if repeated {
                return None;
            }
        }
    }
    let position = |edge: Edge| edges.binary_search(&edge).expect("an edge of the vertex");
    // From the side that leaves a face to the one that arrives, which leaves the next face.
    let mut after = vec![None; edges.len()];
    for (k, edge) in arriving.iter().enumerate() {
        if let Some(edge) = edge {
            after[position(*edge)] = Some(k);
        }
    }

    let face = |k: usize| leaving[k].map(|corner| mesh.corner_face(corner));
    let count = leaving.iter().flatten().count();
    let open = (0..edges.len()).find(|k| leaving[*k].is_some() && arriving[*k].is_none());
    let start = open.or_else(|| {
        (0..edges.len())
            .filter(|k| leaving[*k].is_some())
            .min_by_key(|k| face(*k))
    })?;
    let mut faces = Vec::with_capacity(count);
    let mut at = Some(start);
    while let Some(k) = at {
        let Some(face) = face(k) else { break };
        faces.push(face);
        at = after[k].filter(|k| *k != start);
    }
    let mut different = faces.clone();
    different.sort_unstable();
    different.dedup();
    let closed = open.is_none();
    (faces.len() == count && different.len() == count).then_some(Fan { faces, closed })
}

/// How many sides of faces each edge has, by index. A walk that comes to an edge asks this
/// first, because reading a million sides each time would not be linear.
fn side_counts(mesh: &Mesh) -> Vec<u32> {
    let mut counts = vec![0; mesh.places(Domain::Edge)];
    for corner in mesh.faces().flat_map(|f| mesh.face_corners(f)) {
        counts[mesh.corner_edge(corner).index()] += 1;
    }
    counts
}

/// The corner before each one in its face, by index.
fn previous_corners(mesh: &Mesh) -> Vec<Option<Corner>> {
    let mut previous = vec![None; mesh.places(Domain::Corner)];
    for corner in mesh.faces().flat_map(|f| mesh.face_corners(f)) {
        previous[mesh.next_corner(corner).index()] = Some(corner);
    }
    previous
}

/// The boundary edge that follows `side` at its end, or at its start. Goes from face to face
/// around the vertex. None when it comes to an edge with more than two sides.
fn next_boundary(
    mesh: &Mesh,
    counts: &[u32],
    previous: &[Option<Corner>],
    side: Corner,
    at_end: bool,
) -> Option<(Corner, bool)> {
    let (mut side, mut at_end) = (side, at_end);
    let vertex = match at_end {
        true => mesh.corner_vertex(mesh.next_corner(side)),
        false => mesh.corner_vertex(side),
    };
    loop {
        // The other side of the same face at the vertex.
        side = match at_end {
            true => mesh.next_corner(side),
            false => previous[side.index()]?,
        };
        let edge = mesh.corner_edge(side);
        match counts[edge.index()] {
            // The chain leaves the vertex, so it goes on at the other end of the edge.
            1 => return Some((side, mesh.corner_vertex(side) == vertex)),
            2 => {
                let sides = mesh.edge_corners(edge);
                side = sides[usize::from(sides[0] == side)];
            }
            _ => return None,
        }
        at_end = mesh.corner_vertex(side) != vertex;
    }
}

pub fn boundaries(mesh: &Mesh) -> Vec<Boundary> {
    let counts = side_counts(mesh);
    let previous = previous_corners(mesh);
    let mut visited = vec![false; mesh.places(Domain::Edge)];
    let mut result = Vec::new();
    for start in mesh.edges() {
        if visited[start.index()] || counts[start.index()] != 1 {
            continue;
        }
        let side = mesh.edge_corners(start)[0];
        visited[start.index()] = true;
        let mut walk = |at_end: bool| {
            let mut edges = Vec::new();
            let mut at = (side, at_end);
            while let Some(next) = next_boundary(mesh, &counts, &previous, at.0, at.1) {
                let edge = mesh.corner_edge(next.0);
                if edge == start {
                    return (edges, true);
                }
                visited[edge.index()] = true;
                edges.push(edge);
                at = next;
            }
            (edges, false)
        };
        let mut edges = vec![start];
        let (after, closed) = walk(true);
        edges.extend(after);
        if !closed {
            let (mut before, _) = walk(false);
            before.reverse();
            before.extend(edges);
            edges = before;
            if edges.last() < edges.first() {
                edges.reverse();
            }
        }
        result.push(Boundary { edges, closed });
    }
    result
}

/// The first vertex of the part so far. Union-find (Galler and Fischer, 1964).
pub(crate) fn root(parent: &mut [usize], mut vertex: usize) -> usize {
    while parent[vertex] != vertex {
        parent[vertex] = parent[parent[vertex]];
        vertex = parent[vertex];
    }
    vertex
}

pub fn parts(mesh: &Mesh) -> Vec<Part> {
    let mut parent: Vec<usize> = (0..mesh.places(Domain::Vertex)).collect();
    for edge in mesh.edges() {
        let [a, b] = mesh
            .edge_vertices(edge)
            .map(|v| root(&mut parent, v.index()));
        parent[a.max(b)] = a.min(b);
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut number = vec![0; parent.len()];
    for vertex in mesh.vertices() {
        let first = root(&mut parent, vertex.index());
        // The root has the smallest index, so it comes before the others.
        if first == vertex.index() {
            number[first] = parts.len();
            parts.push(Part {
                vertices: Vec::new(),
                edges: Vec::new(),
                faces: Vec::new(),
            });
        }
        parts[number[first]].vertices.push(vertex);
    }
    let mut part_of = |vertex: Vertex| number[root(&mut parent, vertex.index())];
    for edge in mesh.edges() {
        parts[part_of(mesh.edge_vertices(edge)[0])].edges.push(edge);
    }
    for face in mesh.faces() {
        let corner = mesh.face_corners(face).next().expect("a face has corners");
        parts[part_of(mesh.corner_vertex(corner))].faces.push(face);
    }
    parts
}
