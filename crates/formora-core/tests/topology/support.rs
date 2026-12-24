use formora_core::mesh::topology::*;
use std::collections::{BTreeMap, BTreeSet};

pub const CUBE: [[f64; 3]; 8] = [
    [0., 0., 0.],
    [1., 0., 0.],
    [1., 1., 0.],
    [0., 1., 0.],
    [0., 0., 1.],
    [1., 0., 1.],
    [1., 1., 1.],
    [0., 1., 1.],
];
pub const CUBE_FACES: [[u32; 4]; 6] = [
    [0, 3, 2, 1],
    [4, 5, 6, 7],
    [0, 1, 5, 4],
    [1, 2, 6, 5],
    [2, 3, 7, 6],
    [3, 0, 4, 7],
];

pub fn cube() -> Mesh {
    Mesh::from_faces(&CUBE, &CUBE_FACES).unwrap()
}

pub fn triangle() -> Mesh {
    Mesh::from_faces(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[[0u32, 1, 2]]).unwrap()
}

/// `n` by `n` quads of 1 m. Vertex `x + (n + 1) * y` is at `[x, y, 0]`.
pub fn grid(n: u32) -> Mesh {
    let positions: Vec<_> = (0..=n)
        .flat_map(|y| (0..=n).map(move |x| [f64::from(x), f64::from(y), 0.]))
        .collect();
    let faces: Vec<_> = (0..n)
        .flat_map(|y| {
            (0..n).map(move |x| {
                let v = x + (n + 1) * y;
                [v, v + 1, v + n + 2, v + n + 1]
            })
        })
        .collect();
    Mesh::from_faces(&positions, &faces).unwrap()
}

pub fn loop_of(mesh: &Mesh, face: &str) -> Vec<String> {
    mesh.face_corners(mesh.face(face).unwrap())
        .map(|c| mesh.id(mesh.corner_vertex(c)))
        .collect()
}

/// The corner of the face at the vertex.
pub fn corner_at(mesh: &Mesh, face: &str, vertex: &str) -> Corner {
    let vertex = mesh.vertex(vertex).unwrap();
    mesh.face_corners(mesh.face(face).unwrap())
        .find(|c| mesh.corner_vertex(*c) == vertex)
        .unwrap()
}

pub fn ids<T: Into<Element>>(mesh: &Mesh, elements: impl IntoIterator<Item = T>) -> Vec<String> {
    elements.into_iter().map(|e| mesh.id(e)).collect()
}

pub fn code<T>(result: Result<T>) -> ErrorCode {
    match result {
        Ok(_) => panic!("the call must fail"),
        Err(error) => {
            assert!(!error.message.is_empty() && error.message.len() < 1000);
            error.code
        }
    }
}

/// The edit fails with the code and changes nothing.
pub fn refused<T>(mesh: &mut Mesh, expected: ErrorCode, edit: impl FnOnce(&mut Mesh) -> Result<T>) {
    let before = mesh.encode();
    assert_eq!(code(edit(mesh)), expected);
    assert!(mesh.encode() == before, "a refused edit changed the mesh");
}

/// Everything except the counters of the IDs, by ID.
pub fn content(mesh: &Mesh) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut put = |element: Element, text: String| {
        let id = mesh.id(element);
        let values: Vec<_> = mesh
            .layers()
            .iter()
            .filter_map(|l| Some((l.name.clone(), mesh.value(&l.name, element).ok()?)))
            .collect();
        assert!(out.insert(id, format!("{text} {values:?}")).is_none());
    };
    for v in mesh.vertices() {
        put(v.into(), format!("{:?}", mesh.position(v)));
    }
    for e in mesh.edges() {
        put(e.into(), format!("{:?}", ids(mesh, mesh.edge_vertices(e))));
    }
    for f in mesh.faces() {
        put(f.into(), format!("{:?}", ids(mesh, mesh.face_corners(f))));
        for c in mesh.face_corners(f) {
            let (v, e) = (mesh.corner_vertex(c), mesh.corner_edge(c));
            put(c.into(), format!("{} {}", mesh.id(v), mesh.id(e)));
        }
    }
    out
}

/// Compares every query and rule with a search through the whole mesh.
/// The prefix of the IDs must be there, so this is not for converted assets.
pub fn check(mesh: &Mesh) {
    let vertices: Vec<_> = mesh.vertices().collect();
    let edges: Vec<_> = mesh.edges().collect();
    let faces: Vec<_> = mesh.faces().collect();
    let corners: Vec<_> = faces.iter().flat_map(|f| mesh.face_corners(*f)).collect();
    assert_eq!(mesh.count(Domain::Vertex), vertices.len());
    assert_eq!(mesh.count(Domain::Edge), edges.len());
    assert_eq!(mesh.count(Domain::Face), faces.len());
    assert_eq!(mesh.count(Domain::Corner), corners.len());

    let mut pairs = BTreeSet::new();
    for e in &edges {
        let [a, b] = mesh.edge_vertices(*e);
        assert!(a != b && mesh.contains(a) && mesh.contains(b));
        assert!(pairs.insert((a.min(b), a.max(b))), "two edges join a pair");
        assert_eq!(mesh.edge_between(a, b), Some(*e));
        assert_eq!(mesh.edge_between(b, a), Some(*e));
        assert_eq!(mesh.edge(&mesh.id(*e)), Ok(*e));
    }
    for f in &faces {
        assert_eq!(mesh.face(&mesh.id(*f)), Ok(*f));
        let ring: Vec<_> = mesh.face_corners(*f).collect();
        assert!(ring.len() >= 3);
        for (i, c) in ring.iter().enumerate() {
            let (a, b) = (
                mesh.corner_vertex(*c),
                mesh.corner_vertex(ring[(i + 1) % ring.len()]),
            );
            assert_eq!(mesh.edge_between(a, b), Some(mesh.corner_edge(*c)));
            assert_eq!(mesh.corner_face(*c), *f);
            assert_eq!(mesh.corner(&mesh.id(*c)), Ok(*c));
        }
    }
    for v in &vertices {
        assert_eq!(mesh.vertex(&mesh.id(*v)), Ok(*v));
        assert!(mesh.position(*v).iter().all(|n| n.is_finite()));
        let expected: Vec<_> = edges
            .iter()
            .filter(|e| mesh.edge_vertices(**e).contains(v))
            .copied()
            .collect();
        assert_eq!(mesh.vertex_edges(*v), expected);
    }
    let number = |c: &Corner| mesh.id(*c)[1..].parse::<u64>().unwrap();
    for e in &edges {
        let mut expected: Vec<_> = corners
            .iter()
            .filter(|c| mesh.corner_edge(**c) == *e)
            .copied()
            .collect();
        expected.sort_by_key(number);
        assert_eq!(mesh.edge_corners(*e), expected);
        let expected: Vec<_> = faces
            .iter()
            .filter(|f| mesh.face_corners(**f).any(|c| mesh.corner_edge(c) == *e))
            .copied()
            .collect();
        assert_eq!(mesh.edge_faces(*e), expected);
    }
}

/// SplitMix64 (Steele, Lea and Flood, 2014).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
