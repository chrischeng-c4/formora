use crate::support::*;
use formora_core::mesh::topology::*;

fn euler(mesh: &Mesh) -> i64 {
    [Domain::Vertex, Domain::Edge, Domain::Face]
        .map(|d| mesh.count(d) as i64)
        .into_iter()
        .zip([1, -1, 1])
        .map(|(n, sign)| n * sign)
        .sum()
}

#[test]
fn a_cube_has_8_vertices_12_edges_6_faces_and_24_corners() {
    let mesh = cube();
    assert_eq!(mesh.count(Domain::Vertex), 8);
    assert_eq!(mesh.count(Domain::Edge), 12);
    assert_eq!(mesh.count(Domain::Face), 6);
    assert_eq!(mesh.count(Domain::Corner), 24);
    assert_eq!(euler(&mesh), 2);
    for e in mesh.edges() {
        assert_eq!(mesh.edge_corners(e).len(), 2);
    }
    for v in mesh.vertices() {
        assert_eq!(mesh.vertex_edges(v).len(), 3);
    }
    check(&mesh);
}

#[test]
fn ids_follow_the_input() {
    let mesh = Mesh::from_faces(&CUBE[..4], &[[0u32, 1, 2], [0, 2, 3]]).unwrap();
    assert_eq!(ids(&mesh, mesh.vertices()), ["v0", "v1", "v2", "v3"]);
    assert_eq!(ids(&mesh, mesh.edges()), ["e0", "e1", "e2", "e3", "e4"]);
    assert_eq!(ids(&mesh, mesh.faces()), ["f0", "f1"]);
    let ends = |id| ids(&mesh, mesh.edge_vertices(mesh.edge(id).unwrap()));
    assert_eq!(ends("e0"), ["v0", "v1"]);
    // The first face makes the diagonal, from v2 to v0.
    assert_eq!(ends("e2"), ["v2", "v0"]);
    assert_eq!(ends("e4"), ["v3", "v0"]);
    let second = mesh.face_corners(mesh.face("f1").unwrap());
    assert_eq!(ids(&mesh, second), ["c3", "c4", "c5"]);
    assert_eq!(loop_of(&mesh, "f1"), ["v0", "v2", "v3"]);
    assert_eq!(mesh.position(mesh.vertex("v2").unwrap()), [1., 1., 0.]);
    let diagonal = mesh.edge("e2").unwrap();
    assert_eq!(ids(&mesh, mesh.edge_corners(diagonal)), ["c2", "c3"]);
    assert_eq!(ids(&mesh, mesh.edge_faces(diagonal)), ["f0", "f1"]);
    check(&mesh);
}

#[test]
fn an_empty_mesh_and_vertices_alone_are_valid() {
    let none: [[u32; 3]; 0] = [];
    let empty = Mesh::from_faces(&[], &none).unwrap();
    assert!(empty == Mesh::default());
    assert_eq!(empty.count(Domain::Vertex), 0);
    let points = Mesh::from_faces(&CUBE, &none).unwrap();
    assert_eq!(points.count(Domain::Vertex), 8);
    assert!(points.vertex_edges(points.vertex("v7").unwrap()).is_empty());
    check(&points);
}

#[test]
fn faces_with_different_corner_counts_and_shared_edges() {
    let faces: [&[u32]; 3] = [&[0, 1, 2, 3], &[1, 0, 4], &[0, 1, 5]];
    let mesh = Mesh::from_faces(&CUBE, &faces).unwrap();
    let shared = mesh.edge("e0").unwrap();
    assert_eq!(ids(&mesh, mesh.edge_faces(shared)), ["f0", "f1", "f2"]);
    assert_eq!(ids(&mesh, mesh.edge_corners(shared)), ["c0", "c4", "c7"]);
    check(&mesh);
}

#[test]
fn a_face_can_have_a_vertex_twice_but_not_in_a_row() {
    let bridge = [[0u32, 1, 2, 0, 3, 4]];
    let mesh = Mesh::from_faces(&CUBE, &bridge).unwrap();
    assert_eq!(loop_of(&mesh, "f0"), ["v0", "v1", "v2", "v0", "v3", "v4"]);
    check(&mesh);
    // One edge can be both sides of a bridge. Its face is then listed once.
    let there_and_back = [[0u32, 1, 2, 3, 2, 1]];
    let mesh = Mesh::from_faces(&CUBE, &there_and_back).unwrap();
    let e1 = mesh.edge("e1").unwrap();
    assert_eq!(mesh.edge_corners(e1).len(), 2);
    assert_eq!(ids(&mesh, mesh.edge_faces(e1)), ["f0"]);
    check(&mesh);
    for bad in [[0u32, 0, 1], [0, 1, 1], [0, 1, 0]] {
        let result = Mesh::from_faces(&CUBE, &[bad]);
        assert_eq!(code(result), ErrorCode::InvalidFace, "{bad:?}");
    }
}

#[test]
fn a_bad_face_is_named() {
    let build = |faces: &[&[u32]]| Mesh::from_faces(&CUBE, faces).unwrap_err();
    let error = build(&[&[0, 1, 2], &[0, 1, 8]]);
    assert_eq!(error.code, ErrorCode::InvalidReference);
    assert!(error.message.contains("faces[1][2]"), "{error}");
    assert_eq!(
        build(&[&[0, 1, u32::MAX]]).code,
        ErrorCode::InvalidReference
    );
    for short in [&[][..], &[0], &[0, 1]] {
        let error = build(&[&[0, 1, 2], short]);
        assert_eq!(error.code, ErrorCode::InvalidFace);
        assert!(error.message.contains("faces[1]"), "{error}");
    }
}

#[test]
fn a_position_must_be_finite() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut positions = CUBE;
        positions[5][1] = bad;
        let error = Mesh::from_faces(&positions, &CUBE_FACES).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidValue);
        assert!(error.message.contains("positions[5]"), "{error}");
        let mut mesh = cube();
        let v = mesh.vertex("v0").unwrap();
        refused(&mut mesh, ErrorCode::InvalidValue, |m| {
            m.set_position(v, [0., bad, 0.])
        });
        refused(&mut mesh, ErrorCode::InvalidValue, |m| {
            m.add_vertex([bad, 0., 0.])
        });
    }
}

#[test]
fn too_many_faces_or_corners_are_refused() {
    let faces = vec![[0u32, 1, 2]; MAX_FACES + 1];
    assert_eq!(MAX_FACES, 2_000_000);
    let result = Mesh::from_faces(&CUBE, &faces);
    assert_eq!(code(result), ErrorCode::LimitExceeded);

    let ring = |n: usize| {
        let positions: Vec<_> = (0..n).map(|i| [i as f64, (i * i) as f64, 0.]).collect();
        Mesh::from_faces(&positions, &[(0..n as u32).collect::<Vec<_>>()])
    };
    assert_eq!(ring(1024).unwrap().count(Domain::Edge), 1024);
    assert_eq!(code(ring(1025)), ErrorCode::LimitExceeded);
}

#[test]
fn an_unknown_id_is_an_error() {
    let mesh = cube();
    for id in [
        "v8",
        "v01",
        "V1",
        "e1",
        "",
        "v",
        "v-1",
        "v99999999999999999999999",
    ] {
        assert_eq!(code(mesh.vertex(id)), ErrorCode::InvalidReference, "{id}");
    }
    assert_eq!(code(mesh.edge("e12")), ErrorCode::InvalidReference);
    assert_eq!(code(mesh.face("f6")), ErrorCode::InvalidReference);
    assert_eq!(code(mesh.corner("c24")), ErrorCode::InvalidReference);
    // `code` also checks that the message is short.
    assert_eq!(
        code(mesh.vertex(&"x".repeat(100_000))),
        ErrorCode::InvalidReference
    );
}

/// A search through all edges of the hub for each face would take minutes.
#[test]
fn a_vertex_with_very_many_faces_is_not_slow() {
    let n = 100_000;
    let positions: Vec<_> = (0..=n)
        .map(|i| [f64::from(i), f64::from(i) * f64::from(i), 0.])
        .collect();
    let faces: Vec<_> = (1..=n).map(|i| [0, i, i % n + 1]).collect();
    let mesh = Mesh::from_faces(&positions, &faces).unwrap();
    let hub = mesh.vertex("v0").unwrap();
    assert_eq!(mesh.vertex_edges(hub).len(), n as usize);
    assert!(Mesh::decode(&mesh.encode()).unwrap() == mesh);
}

#[test]
fn error_codes_have_the_names_of_the_page() {
    assert_eq!(
        ErrorCode::InvalidReference.as_str(),
        "mesh.invalid_reference"
    );
    assert_eq!(ErrorCode::LimitExceeded.as_str(), "mesh.limit_exceeded");
    assert_eq!(ErrorCode::InvalidValue.as_str(), "mesh.invalid_value");
    let text = Mesh::from_faces(&CUBE, &[[0u32, 1, 9]])
        .unwrap_err()
        .to_string();
    assert!(text.starts_with("mesh.invalid_reference: "), "{text}");
}
