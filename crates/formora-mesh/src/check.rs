//! What is wrong with the shape of a mesh. The type itself already rules out bad references
//! and numbers that are not finite.
use super::{points, tessellation};
use crate::queries::root;
use formora_core::mesh::topology::{Corner, Domain, Edge, Element, Face, Mesh, Vertex};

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
pub fn validate(mesh: &Mesh, max_findings: usize) -> Report {
    let mut found = Collector {
        mesh,
        max_findings,
        report: Report::default(),
    };
    for edge in mesh.edges() {
        if mesh.edge_corners(edge).len() > 2 {
            let faces = mesh.edge_faces(edge);
            found.add(FindingKind::NonManifoldEdge, &[], &[edge], &faces);
        }
    }
    non_manifold_vertices(mesh, &mut found);
    for edge in mesh.edges() {
        if let [a, b] = mesh.edge_corners(edge)[..] {
            if mesh.corner_vertex(a) == mesh.corner_vertex(b) {
                let faces = mesh.edge_faces(edge);
                found.add(FindingKind::InconsistentWinding, &[], &[edge], &faces);
            }
        }
    }
    for face in mesh.faces() {
        let corners: Vec<_> = mesh.face_corners(face).collect();
        if tessellation::is_degenerate(&points(mesh, &corners)) {
            found.add(FindingKind::ZeroAreaFace, &[], &[], &[face]);
        }
    }
    for faces in duplicates(mesh) {
        found.add(FindingKind::DuplicateFaces, &[], &[], &faces);
    }
    for face in mesh.faces() {
        let mut vertices = outline(mesh, face);
        vertices.sort_unstable();
        let mut repeated: Vec<_> = vertices
            .windows(2)
            .filter(|pair| pair[0] == pair[1])
            .map(|pair| pair[0])
            .collect();
        repeated.dedup();
        if !repeated.is_empty() {
            found.add(FindingKind::RepeatedVertex, &repeated, &[], &[face]);
        }
    }
    for vertex in mesh.vertices() {
        if mesh.vertex_edges(vertex).is_empty() {
            found.add(FindingKind::LooseVertex, &[vertex], &[], &[]);
        }
    }
    found.report
}

struct Collector<'a> {
    mesh: &'a Mesh,
    max_findings: usize,
    report: Report,
}

impl Collector<'_> {
    fn add(&mut self, kind: FindingKind, vertices: &[Vertex], edges: &[Edge], faces: &[Face]) {
        self.report.total += 1;
        if self.report.findings.len() < self.max_findings {
            let omitted = [vertices.len(), edges.len(), faces.len()]
                .map(|count| count.saturating_sub(MAX_NAMED))
                .iter()
                .sum();
            self.report.findings.push(Finding {
                kind,
                vertices: names(self.mesh, vertices),
                edges: names(self.mesh, edges),
                faces: names(self.mesh, faces),
                omitted,
            });
        }
    }
}

fn names<T: Into<Element> + Copy>(mesh: &Mesh, elements: &[T]) -> Vec<String> {
    let named = elements.iter().take(MAX_NAMED);
    named.map(|element| mesh.id(*element)).collect()
}

fn outline(mesh: &Mesh, face: Face) -> Vec<Vertex> {
    let vertex = |corner: Corner| mesh.corner_vertex(corner);
    mesh.face_corners(face).map(vertex).collect()
}

fn non_manifold_vertices(mesh: &Mesh, found: &mut Collector) {
    // Only the items of the faces at the current vertex are in use.
    let mut group: Vec<usize> = (0..mesh.places(Domain::Face)).collect();
    for vertex in mesh.vertices() {
        let mut faces = Vec::new();
        for edge in mesh.vertex_edges(vertex) {
            let of_edge = mesh.edge_faces(edge);
            for pair in of_edge.windows(2) {
                let [a, b] = [pair[0], pair[1]].map(|f| root(&mut group, f.index()));
                group[a.max(b)] = a.min(b);
            }
            faces.extend(of_edge);
        }
        faces.sort_unstable();
        faces.dedup();
        let is_root = |face: &&Face| group[face.index()] == face.index();
        if faces.iter().filter(is_root).count() > 1 {
            found.add(FindingKind::NonManifoldVertex, &[vertex], &[], &faces);
        }
        faces.iter().for_each(|f| group[f.index()] = f.index());
    }
}

/// Groups of faces with the same loop, in either direction, in the order of their first face.
fn duplicates(mesh: &Mesh) -> Vec<Vec<Face>> {
    // Sorting all loops would need a list for each face. Only those with an equal hash are compared.
    let mut hashes: Vec<_> = mesh
        .faces()
        .map(|face| (hash(&canonical(outline(mesh, face))), face))
        .collect();
    hashes.sort_unstable();
    let mut groups = Vec::new();
    for candidates in hashes.chunk_by(|a, b| a.0 == b.0) {
        if candidates.len() == 1 {
            continue;
        }
        let mut loops: Vec<_> = candidates
            .iter()
            .map(|(_, face)| (canonical(outline(mesh, *face)), *face))
            .collect();
        loops.sort_unstable();
        for equal in loops.chunk_by(|a, b| a.0 == b.0) {
            if equal.len() > 1 {
                groups.push(equal.iter().map(|(_, face)| *face).collect::<Vec<_>>());
            }
        }
    }
    groups.sort_unstable();
    groups
}

/// FNV-1a (Fowler, Noll and Vo) on whole indices. Equal loops have equal hashes.
fn hash(vertices: &[Vertex]) -> u64 {
    vertices.iter().fold(0xcbf2_9ce4_8422_2325, |hash, vertex| {
        (hash ^ vertex.index() as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The same list for every first corner and both directions: the smallest one.
fn canonical(vertices: Vec<Vertex>) -> Vec<Vertex> {
    let mut reversed = vertices.clone();
    reversed.reverse();
    smallest_rotation(vertices).min(smallest_rotation(reversed))
}

/// Compares two candidates for the start. When they differ after `equal` items, the larger one
/// and the `equal` starts after it cannot be the smallest, so the time is linear.
fn smallest_rotation(mut vertices: Vec<Vertex>) -> Vec<Vertex> {
    let count = vertices.len();
    let (mut best, mut other, mut equal) = (0, 1, 0);
    while best < count && other < count && equal < count {
        let [a, b] = [best, other].map(|start| vertices[(start + equal) % count]);
        if a == b {
            equal += 1;
            continue;
        }
        if a > b {
            best += equal + 1;
        } else {
            other += equal + 1;
        }
        if best == other {
            other += 1;
        }
        equal = 0;
    }
    vertices.rotate_left(best.min(other));
    vertices
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every list of up to 7 items of 3 kinds.
    #[test]
    fn the_smallest_rotation_is_the_smallest_of_all() {
        let points = [[0.; 3]; 3];
        let mesh = Mesh::from_faces(&points, &[[0, 1, 2]]).unwrap();
        let kinds: Vec<_> = mesh.vertices().collect();
        for count in 1..=7 {
            for code in 0..3_usize.pow(count) {
                let list: Vec<_> = (0..count)
                    .map(|k| kinds[code / 3_usize.pow(k) % 3])
                    .collect();
                let all = (0..list.len()).map(|k| {
                    let mut turned = list.clone();
                    turned.rotate_left(k);
                    turned
                });
                assert_eq!(Some(smallest_rotation(list.clone())), all.min());
            }
        }
    }
}
