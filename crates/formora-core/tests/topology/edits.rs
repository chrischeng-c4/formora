use crate::support::*;
use formora_core::mesh::topology::*;

#[test]
fn wire_edges_need_no_face() {
    let mut mesh = Mesh::default();
    let a = mesh.add_vertex([0., 0., 0.]).unwrap();
    let b = mesh.add_vertex([1., 0., 0.]).unwrap();
    let edge = mesh.add_edge(b, a).unwrap();
    assert_eq!(mesh.edge_vertices(edge), [b, a]);
    assert!(mesh.edge_corners(edge).is_empty());
    assert_eq!(mesh.add_edge(a, b), Ok(edge), "a pair has one edge");
    assert_eq!(mesh.count(Domain::Edge), 1);
    refused(&mut mesh, ErrorCode::InvalidEdit, |m| m.add_edge(a, a));
    check(&mesh);
}

#[test]
fn add_face_makes_only_the_missing_edges() {
    let mut mesh = triangle();
    let [v1, v2] = ["v1", "v2"].map(|id| mesh.vertex(id).unwrap());
    let v3 = mesh.add_vertex([1., 1., 0.]).unwrap();
    let face = mesh.add_face(&[v2, v1, v3]).unwrap();
    assert_eq!(mesh.id(face), "f1");
    assert_eq!(ids(&mesh, mesh.edges()), ["e0", "e1", "e2", "e3", "e4"]);
    let sides = mesh.face_corners(face).map(|c| mesh.corner_edge(c));
    assert_eq!(ids(&mesh, sides), ["e1", "e3", "e4"]);
    refused(&mut mesh, ErrorCode::InvalidFace, |m| m.add_face(&[v1, v2]));
    refused(&mut mesh, ErrorCode::InvalidFace, |m| {
        m.add_face(&[v1, v2, v2])
    });
    refused(&mut mesh, ErrorCode::LimitExceeded, |m| {
        m.add_face(&[v1, v2].repeat(513))
    });
    check(&mesh);
}

#[test]
fn only_unused_elements_can_be_removed() {
    let mut mesh = triangle();
    let vertex = mesh.vertex("v0").unwrap();
    let edge = mesh.edge("e0").unwrap();
    let face = mesh.face("f0").unwrap();
    let corner = mesh.corner("c0").unwrap();
    refused(&mut mesh, ErrorCode::ElementInUse, |m| {
        m.remove_vertex(vertex)
    });
    refused(&mut mesh, ErrorCode::ElementInUse, |m| m.remove_edge(edge));
    mesh.remove_face(face).unwrap();
    assert!(!mesh.contains(face) && !mesh.contains(corner));
    assert_eq!(mesh.count(Domain::Corner), 0);
    assert_eq!(mesh.count(Domain::Edge), 3);
    refused(&mut mesh, ErrorCode::ElementInUse, |m| {
        m.remove_vertex(vertex)
    });
    mesh.remove_edge(edge).unwrap();
    mesh.remove_edge(mesh.edge("e2").unwrap()).unwrap();
    mesh.remove_vertex(vertex).unwrap();
    assert_eq!(ids(&mesh, mesh.vertices()), ["v1", "v2"]);
    assert_eq!(code(mesh.vertex("v0")), ErrorCode::InvalidReference);
    check(&mesh);
}

#[test]
fn a_removed_handle_is_refused() {
    let mut mesh = triangle();
    let v = mesh.add_vertex([5., 0., 0.]).unwrap();
    let w = mesh.add_vertex([6., 0., 0.]).unwrap();
    let e = mesh.add_edge(v, w).unwrap();
    let f = mesh.face("f0").unwrap();
    let c = mesh.corner("c0").unwrap();
    let other = mesh.corner("c2").unwrap();
    mesh.remove_edge(e).unwrap();
    mesh.remove_vertex(v).unwrap();
    mesh.remove_face(f).unwrap();
    let bad = ErrorCode::InvalidReference;
    refused(&mut mesh, bad, |m| m.set_position(v, [0.; 3]));
    refused(&mut mesh, bad, |m| m.add_edge(w, v));
    let v1 = mesh.vertex("v1").unwrap();
    refused(&mut mesh, bad, |m| m.add_face(&[w, v, v1]));
    refused(&mut mesh, bad, |m| m.remove_vertex(v));
    refused(&mut mesh, bad, |m| m.remove_edge(e));
    refused(&mut mesh, bad, |m| m.remove_face(f));
    refused(&mut mesh, bad, |m| m.split_edge(e, 0.5));
    refused(&mut mesh, bad, |m| m.split_face(c, other));
    refused(&mut mesh, bad, |m| m.join_vertices(w, v));
    refused(&mut mesh, bad, |m| m.join_vertices(v, w));
    refused(&mut mesh, bad, |m| m.join_faces(e));
}

#[test]
fn an_id_is_never_used_again() {
    let mut mesh = Mesh::from_faces(&CUBE, &CUBE_FACES[..1]).unwrap();
    let last = mesh.vertex("v7").unwrap();
    mesh.remove_vertex(last).unwrap();
    // The counter is part of the stored mesh.
    let mut mesh = Mesh::decode(&mesh.encode()).unwrap();
    let new = mesh.add_vertex([0.; 3]).unwrap();
    assert_eq!(mesh.id(new), "v8");
    let face = mesh.face("f0").unwrap();
    let ring: Vec<_> = mesh
        .face_corners(face)
        .map(|c| mesh.corner_vertex(c))
        .collect();
    mesh.remove_face(face).unwrap();
    mesh.remove_edge(mesh.edge("e3").unwrap()).unwrap();
    let face = mesh.add_face(&ring).unwrap();
    assert_eq!(mesh.id(face), "f1");
    assert_eq!(
        ids(&mesh, mesh.face_corners(face)),
        ["c4", "c5", "c6", "c7"]
    );
    assert_eq!(ids(&mesh, mesh.edges()), ["e0", "e1", "e2", "e4"]);
}

#[test]
fn split_edge_puts_a_vertex_in_every_face() {
    let mut mesh = grid(2);
    // From v4 in the middle to v7, between f2 on the left and f3 on the right.
    let [a, b] = ["v4", "v7"].map(|id| mesh.vertex(id).unwrap());
    let edge = mesh.edge_between(a, b).unwrap();
    let name = mesh.id(edge);
    let [first, second] = mesh.edge_vertices(edge);
    let start = mesh.position(first);
    let (middle, half) = mesh.split_edge(edge, 0.25).unwrap();
    assert_eq!(mesh.id(middle), "v9");
    // 3x3 vertices and 2x2 faces: 12 edges, e0 to e11.
    assert_eq!(mesh.id(half), "e12");
    assert_eq!(mesh.id(edge), name);
    let y = start[1] + 0.25 * (mesh.position(second)[1] - start[1]);
    assert_eq!(mesh.position(middle), [1., y, 0.]);
    assert_eq!(mesh.edge_vertices(edge), [first, middle]);
    assert_eq!(mesh.edge_vertices(half), [middle, second]);
    assert_eq!(loop_of(&mesh, "f2"), ["v3", "v4", "v9", "v7", "v6"]);
    // v9 follows the last corner of f3, so v4 is still the first one.
    assert_eq!(loop_of(&mesh, "f3"), ["v4", "v5", "v8", "v7", "v9"]);
    assert_eq!(mesh.count(Domain::Corner), 18);
    check(&mesh);
}

#[test]
fn split_edge_works_on_wire_and_non_manifold_edges() {
    let faces = [[0u32, 1, 2], [1, 0, 3], [0, 1, 4]];
    let mut mesh = Mesh::from_faces(&CUBE, &faces).unwrap();
    let edge = mesh.edge("e0").unwrap();
    let (middle, half) = mesh.split_edge(edge, 0.5).unwrap();
    assert_eq!(mesh.edge_faces(edge).len(), 3);
    assert_eq!(mesh.edge_faces(half).len(), 3);
    assert_eq!(mesh.vertex_edges(middle), [edge, half]);
    let [a, b] = ["v5", "v6"].map(|id| mesh.vertex(id).unwrap());
    let wire = mesh.add_edge(a, b).unwrap();
    mesh.split_edge(wire, 0.5).unwrap();
    check(&mesh);
    for at in [0., 1., -0.5, 1.5, f64::NAN, f64::INFINITY] {
        refused(&mut mesh, ErrorCode::InvalidValue, |m| {
            m.split_edge(edge, at)
        });
    }
}

#[test]
fn split_edge_does_not_make_a_face_too_large() {
    let positions: Vec<_> = (0..1024).map(|i| [f64::from(i), 0., 0.]).collect();
    let face: Vec<u32> = (0..1024).collect();
    let mut mesh = Mesh::from_faces(&positions, &[face]).unwrap();
    let edge = mesh.edge("e5").unwrap();
    refused(&mut mesh, ErrorCode::LimitExceeded, |m| {
        m.split_edge(edge, 0.5)
    });
}

#[test]
fn split_edge_of_a_very_long_edge_stays_finite() {
    let mut mesh = Mesh::default();
    let a = mesh.add_vertex([-f64::MAX, 0., 0.]).unwrap();
    let b = mesh.add_vertex([f64::MAX, 0., 0.]).unwrap();
    let edge = mesh.add_edge(a, b).unwrap();
    let (middle, _) = mesh.split_edge(edge, 0.5).unwrap();
    assert_eq!(mesh.position(middle), [0., 0., 0.]);
}

#[test]
fn split_face_keeps_the_part_between_the_corners() {
    let positions: Vec<_> = (0..6)
        .map(|i| [f64::from(i), f64::from(i * i), 0.])
        .collect();
    let hexagon = [[0u32, 1, 2, 3, 4, 5]];
    let mut mesh = Mesh::from_faces(&positions, &hexagon).unwrap();
    let [from, to] = ["c1", "c4"].map(|id| mesh.corner(id).unwrap());
    let (edge, face) = mesh.split_face(from, to).unwrap();
    assert_eq!((mesh.id(edge), mesh.id(face)), ("e6".into(), "f1".into()));
    // c0 went to the other face, so the first corner is now `from`.
    assert_eq!(loop_of(&mesh, "f0"), ["v1", "v2", "v3", "v4"]);
    assert_eq!(loop_of(&mesh, "f1"), ["v4", "v5", "v0", "v1"]);
    let corners = |f| ids(&mesh, mesh.face_corners(mesh.face(f).unwrap()));
    assert_eq!(corners("f0"), ["c1", "c2", "c3", "c4"]);
    assert_eq!(corners("f1"), ["c6", "c5", "c0", "c7"]);
    assert_eq!(mesh.edge_faces(edge).len(), 2);
    check(&mesh);

    let mut mesh = Mesh::from_faces(&positions, &hexagon).unwrap();
    let [from, to] = ["c4", "c1"].map(|id| mesh.corner(id).unwrap());
    mesh.split_face(from, to).unwrap();
    // c0 is still there and stays the first corner.
    assert_eq!(loop_of(&mesh, "f0"), ["v0", "v1", "v4", "v5"]);
    assert_eq!(loop_of(&mesh, "f1"), ["v1", "v2", "v3", "v4"]);
    check(&mesh);
}

#[test]
fn split_face_uses_an_edge_that_exists() {
    let mut mesh = Mesh::from_faces(&CUBE, &CUBE_FACES[..1]).unwrap();
    let [v0, v2] = ["v0", "v2"].map(|id| mesh.vertex(id).unwrap());
    let wire = mesh.add_edge(v0, v2).unwrap();
    let (from, to) = (corner_at(&mesh, "f0", "v0"), corner_at(&mesh, "f0", "v2"));
    assert_eq!(mesh.split_face(from, to).unwrap().0, wire);
    check(&mesh);
}

#[test]
fn split_face_refuses_corners_that_make_no_two_faces() {
    let mut mesh = grid(2);
    let corner = |face: &str, vertex: &str| corner_at(&mesh, face, vertex);
    let a = corner("f0", "v0");
    let neighbour = corner("f0", "v1");
    let elsewhere = corner("f1", "v4");
    for (from, to) in [(a, a), (a, neighbour), (neighbour, a), (a, elsewhere)] {
        refused(&mut mesh, ErrorCode::InvalidEdit, |m| {
            m.split_face(from, to)
        });
    }
    // The two corners are at the same vertex.
    let mut mesh = Mesh::from_faces(&CUBE, &[[0u32, 1, 2, 0, 3, 4]]).unwrap();
    let [from, to] = ["c0", "c3"].map(|id| mesh.corner(id).unwrap());
    refused(&mut mesh, ErrorCode::InvalidEdit, |m| {
        m.split_face(from, to)
    });
}

#[test]
fn join_vertices_collapses_an_edge() {
    let mut mesh = grid(2);
    let [v4, v5] = ["v4", "v5"].map(|id| mesh.vertex(id).unwrap());
    let edge = mesh.edge_between(v4, v5).unwrap();
    mesh.join_vertices(v4, v5).unwrap();
    assert!(!mesh.contains(v5) && !mesh.contains(edge) && mesh.contains(v4));
    assert_eq!(mesh.position(v4), [1., 1., 0.]);
    assert_eq!(loop_of(&mesh, "f1"), ["v1", "v2", "v4"]);
    assert_eq!(loop_of(&mesh, "f3"), ["v4", "v8", "v7"]);
    assert_eq!(mesh.count(Domain::Vertex), 8);
    assert_eq!(mesh.count(Domain::Edge), 11);
    assert_eq!(mesh.count(Domain::Face), 4);
    assert_eq!(mesh.count(Domain::Corner), 14);
    check(&mesh);
}

#[test]
fn join_vertices_removes_a_triangle_and_the_second_edge() {
    // Two triangles on both sides of v0-v2.
    let mut mesh = Mesh::from_faces(&CUBE, &[[0u32, 1, 2], [0, 2, 3]]).unwrap();
    let [v0, v1] = ["v0", "v1"].map(|id| mesh.vertex(id).unwrap());
    let kept = mesh.edge("e2").unwrap();
    let gone = mesh.edge("e1").unwrap();
    mesh.join_vertices(v0, v1).unwrap();
    assert_eq!(ids(&mesh, mesh.faces()), ["f1"]);
    assert!(mesh.contains(kept) && !mesh.contains(gone));
    assert_eq!(ids(&mesh, mesh.edges()), ["e2", "e3", "e4"]);
    check(&mesh);

    // The last triangle goes too, but its other edge stays.
    let [v2, v3] = ["v2", "v3"].map(|id| mesh.vertex(id).unwrap());
    mesh.join_vertices(v2, v3).unwrap();
    assert_eq!(mesh.count(Domain::Face), 0);
    assert_eq!(ids(&mesh, mesh.edges()), ["e2"]);
    check(&mesh);
}

#[test]
fn join_vertices_connects_what_was_apart() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [1., 0., 0.],
        [1., 1., 0.],
        [0., 1., 0.],
    ];
    let mut mesh = Mesh::from_faces(&positions, &[[0u32, 1, 2], [3, 4, 5]]).unwrap();
    let v = |m: &Mesh, id| m.vertex(id).unwrap();
    let (keep, gone) = (v(&mesh, "v1"), v(&mesh, "v3"));
    mesh.join_vertices(keep, gone).unwrap();
    assert_eq!(mesh.count(Domain::Edge), 6);
    let (keep, gone) = (v(&mesh, "v2"), v(&mesh, "v5"));
    mesh.join_vertices(keep, gone).unwrap();
    assert_eq!(mesh.count(Domain::Edge), 5);
    let seam = mesh.edge("e1").unwrap();
    assert_eq!(ids(&mesh, mesh.edge_faces(seam)), ["f0", "f1"]);
    assert_eq!(loop_of(&mesh, "f1"), ["v1", "v4", "v2"]);
    refused(&mut mesh, ErrorCode::InvalidEdit, |m| {
        m.join_vertices(keep, keep)
    });
    check(&mesh);
}

#[test]
fn join_vertices_across_a_face_leaves_the_vertex_twice() {
    let mut mesh = Mesh::from_faces(&CUBE, &CUBE_FACES[1..2]).unwrap();
    let [v4, v6] = ["v4", "v6"].map(|id| mesh.vertex(id).unwrap());
    mesh.join_vertices(v4, v6).unwrap();
    assert_eq!(loop_of(&mesh, "f0"), ["v4", "v5", "v4", "v7"]);
    assert_eq!(mesh.count(Domain::Edge), 2);
    check(&mesh);
}

#[test]
fn join_faces_keeps_the_smaller_id() {
    let mut mesh = grid(2);
    let [v1, v4] = ["v1", "v4"].map(|id| mesh.vertex(id).unwrap());
    let edge = mesh.edge_between(v1, v4).unwrap();
    let face = mesh.join_faces(edge).unwrap();
    assert_eq!(mesh.id(face), "f0");
    assert_eq!(loop_of(&mesh, "f0"), ["v0", "v1", "v2", "v5", "v4", "v3"]);
    assert_eq!(ids(&mesh, mesh.faces()), ["f0", "f2", "f3"]);
    assert!(!mesh.contains(edge));
    assert_eq!(mesh.count(Domain::Corner), 14);
    check(&mesh);
}

#[test]
fn join_faces_removes_the_whole_shared_run() {
    let mut mesh = grid(2);
    let v = |m: &Mesh, id: &str| m.vertex(id).unwrap();
    let edge = mesh.edge_between(v(&mesh, "v1"), v(&mesh, "v4")).unwrap();
    mesh.join_faces(edge).unwrap();
    let edge = mesh.edge_between(v(&mesh, "v4"), v(&mesh, "v7")).unwrap();
    mesh.join_faces(edge).unwrap();
    assert_eq!(ids(&mesh, mesh.faces()), ["f0", "f2"]);
    // f0 and f2 share v3-v4 and v4-v5. v4 stays, without an edge.
    let edge = mesh.edge_between(v(&mesh, "v3"), v(&mesh, "v4")).unwrap();
    mesh.join_faces(edge).unwrap();
    assert_eq!(
        loop_of(&mesh, "f0"),
        ["v0", "v1", "v2", "v5", "v8", "v7", "v6", "v3"]
    );
    let middle = v(&mesh, "v4");
    assert!(mesh.vertex_edges(middle).is_empty());
    assert_eq!(mesh.count(Domain::Edge), 8);
    check(&mesh);
}

#[test]
fn join_faces_needs_two_faces_with_opposite_sides() {
    let mut open = triangle();
    let boundary = open.edge("e0").unwrap();
    refused(&mut open, ErrorCode::InvalidEdit, |m| {
        m.join_faces(boundary)
    });
    for faces in [
        // Same direction, three faces, and one face on both sides.
        &[&[0u32, 1, 2][..], &[0, 1, 3]][..],
        &[&[0, 1, 2], &[1, 0, 3], &[1, 0, 4]],
        &[&[0, 1, 2, 3, 4, 1]],
        // Front and back of one triangle: no side would remain.
        &[&[0, 1, 2], &[2, 1, 0]],
    ] {
        let mut mesh = Mesh::from_faces(&CUBE, faces).unwrap();
        let edge = mesh.edge("e0").unwrap();
        refused(&mut mesh, ErrorCode::InvalidEdit, |m| m.join_faces(edge));
    }
}

fn with_values(mut mesh: Mesh) -> Mesh {
    mesh.add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    mesh.add_layer("tag", Domain::Face, AttributeType::String)
        .unwrap();
    let corners: Vec<_> = mesh.faces().flat_map(|f| mesh.face_corners(f)).collect();
    for (i, c) in corners.into_iter().enumerate() {
        let uv = [1. / (i as f64 + 3.), i as f64 * 0.1];
        mesh.set_value("uv", c, Value::Vec2(uv)).unwrap();
    }
    for f in mesh.faces().collect::<Vec<_>>() {
        let tag = format!("tag of {}", mesh.id(f));
        mesh.set_value("tag", f, Value::String(tag)).unwrap();
    }
    mesh
}

#[test]
fn a_join_undoes_a_split() {
    let mut mesh = with_values(grid(2));
    let before = content(&mesh);
    let edge = mesh.edge("e2").unwrap();
    let second = mesh.edge_vertices(edge)[1];
    let (middle, _) = mesh.split_edge(edge, 0.3).unwrap();
    assert_ne!(content(&mesh), before);
    mesh.join_vertices(second, middle).unwrap();
    assert_eq!(content(&mesh), before);

    let (from, to) = (corner_at(&mesh, "f3", "v4"), corner_at(&mesh, "f3", "v8"));
    let (edge, _) = mesh.split_face(from, to).unwrap();
    assert_ne!(content(&mesh), before);
    mesh.join_faces(edge).unwrap();
    assert_eq!(content(&mesh), before);
}

/// One random edit. It can fail.
fn random_edit(mesh: &mut Mesh, random: &mut Random) -> Result<()> {
    let vertices: Vec<_> = mesh.vertices().collect();
    let edges: Vec<_> = mesh.edges().collect();
    let faces: Vec<_> = mesh.faces().collect();
    let position = std::array::from_fn(|_| random.below(1000) as f64 / 8.);
    let vertex = vertices[random.below(vertices.len())];
    let other = vertices[random.below(vertices.len())];
    match random.below(14) {
        0 => mesh.add_vertex(position).map(drop),
        1 => mesh.add_edge(vertex, other).map(drop),
        2 => {
            let count = 2 + random.below(4);
            let ring: Vec<_> = (0..count)
                .map(|_| vertices[random.below(vertices.len())])
                .collect();
            mesh.add_face(&ring).map(drop)
        }
        3 => mesh.remove_vertex(vertex),
        n if edges.is_empty() || faces.is_empty() => mesh.set_position(vertex, [n as f64; 3]),
        4 => mesh.remove_edge(edges[random.below(edges.len())]),
        5 => mesh.remove_face(faces[random.below(faces.len())]),
        6 | 7 => {
            let at = random.below(9) as f64 / 8.;
            mesh.split_edge(edges[random.below(edges.len())], at)
                .map(drop)
        }
        8..=10 => {
            let ring: Vec<_> = mesh
                .face_corners(faces[random.below(faces.len())])
                .collect();
            let [from, to] = [0; 2].map(|_| ring[random.below(ring.len())]);
            mesh.split_face(from, to).map(drop)
        }
        11 => mesh.join_vertices(vertex, other),
        _ => mesh.join_faces(edges[random.below(edges.len())]).map(drop),
    }
}

#[test]
fn random_edits_keep_every_rule_and_do_not_depend_on_the_past() {
    for seed in 0..6 {
        let mut random = Random(seed);
        let mut mesh = with_values(grid(3));
        let mut succeeded = 0;
        for step in 0..250 {
            let before = mesh.encode();
            // A mesh that was just loaded has other handles, and must give the same result.
            let mut loaded = Mesh::decode(&before).unwrap();
            assert!(loaded == mesh);
            let mut again = Random(random.0);
            let result = random_edit(&mut mesh, &mut random);
            let repeated = random_edit(&mut loaded, &mut again);
            assert_eq!(result, repeated, "seed {seed} step {step}");
            let after = mesh.encode();
            assert!(loaded.encode() == after, "seed {seed} step {step}");
            match result {
                Ok(()) => succeeded += 1,
                Err(error) => assert!(after == before, "seed {seed} step {step}: {error}"),
            }
            check(&mesh);
        }
        assert!(succeeded > 60, "seed {seed}: only {succeeded} edits");
    }
}

#[test]
fn the_next_corner_goes_around_the_face() {
    let mut mesh = cube();
    let face = mesh.face("f2").unwrap();
    let ring: Vec<_> = mesh.face_corners(face).collect();
    for (k, corner) in ring.iter().enumerate() {
        assert_eq!(mesh.next_corner(*corner), ring[(k + 1) % 4]);
    }
    // An index is a place in an array of this length, also after a removal.
    mesh.remove_face(mesh.face("f0").unwrap()).unwrap();
    assert_eq!(mesh.places(Domain::Face), 6);
    assert_eq!(mesh.count(Domain::Face), 5);
    assert!(mesh.faces().map(|f| f.index()).eq(1..6));
}

#[test]
#[should_panic(expected = "was removed")]
fn reading_a_removed_element_panics() {
    let mut mesh = triangle();
    let corner = mesh.corner("c1").unwrap();
    mesh.remove_face(mesh.face("f0").unwrap()).unwrap();
    mesh.corner_vertex(corner);
}

#[test]
fn a_new_edge_of_split_face_runs_like_the_side_of_the_face_that_stays() {
    let mut mesh = Mesh::from_faces(&CUBE, &CUBE_FACES[1..2]).unwrap();
    let [from, to] = ["c0", "c2"].map(|id| mesh.corner(id).unwrap());
    let (edge, _) = mesh.split_face(from, to).unwrap();
    assert_eq!(ids(&mesh, mesh.edge_vertices(edge)), ["v6", "v4"]);
}

/// A square with a triangular hole that a bridge from v0 to v4 connects, and the lid of the hole.
fn plate_and_lid(plate_first: bool) -> Mesh {
    let plate: &[u32] = &[0, 1, 2, 3, 0, 4, 6, 5, 4];
    let lid: &[u32] = &[4, 5, 6];
    let faces = match plate_first {
        true => [plate, lid],
        false => [lid, plate],
    };
    let mut mesh = Mesh::from_faces(&CUBE, &faces).unwrap();
    mesh.add_layer("x", Domain::Corner, AttributeType::F64)
        .unwrap();
    for corner in mesh
        .faces()
        .flat_map(|f| mesh.face_corners(f))
        .collect::<Vec<_>>()
    {
        if mesh.id(mesh.corner_vertex(corner)) == "v4" {
            let value = mesh.id(corner)[1..].parse().unwrap();
            mesh.set_value("x", corner, Value::F64(value)).unwrap();
        }
    }
    mesh
}

#[test]
fn join_faces_closes_a_hole() {
    for plate_first in [true, false] {
        let mut mesh = plate_and_lid(plate_first);
        check(&mesh);
        let [v5, v6] = ["v5", "v6"].map(|id| mesh.vertex(id).unwrap());
        let edge = mesh.edge_between(v5, v6).unwrap();
        // The three corners at v4 meet: c5, c8 and c9, or c0, c8 and c11.
        let mean = if plate_first { 22. / 3. } else { 19. / 3. };
        let face = mesh.join_faces(edge).unwrap();
        assert_eq!(mesh.id(face), "f0");
        let mut names = loop_of(&mesh, "f0");
        let start = names.iter().position(|v| v == "v1").unwrap();
        names.rotate_left(start);
        assert_eq!(names, ["v1", "v2", "v3", "v0", "v4", "v0"]);
        assert_eq!(mesh.count(Domain::Edge), 5);
        assert!(mesh.vertex_edges(v5).is_empty() && mesh.contains(v6));
        let value = mesh.value("x", corner_at(&mesh, "f0", "v4"));
        let Ok(Value::F64(value)) = value else {
            panic!("{value:?}")
        };
        assert!((value - mean).abs() < 1e-12, "{value}");
        check(&mesh);
    }
}

#[test]
fn join_faces_leaves_a_shared_edge_that_a_third_face_uses() {
    // f0 and f1 share v0-v1 and v1-v2. f2 has v1-v2 too.
    let faces: [&[u32]; 3] = [&[0, 1, 2, 3], &[2, 1, 0, 4], &[1, 2, 5]];
    let mut mesh = Mesh::from_faces(&CUBE, &faces).unwrap();
    let e1 = mesh.edge("e1").unwrap();
    refused(&mut mesh, ErrorCode::InvalidEdit, |m| m.join_faces(e1));
    mesh.join_faces(mesh.edge("e0").unwrap()).unwrap();
    // The first corner was between the two shared sides and v3, so it is at the end of them.
    assert_eq!(loop_of(&mesh, "f0"), ["v0", "v4", "v2", "v3"]);
    assert_eq!(ids(&mesh, mesh.edge_faces(e1)), ["f2"]);
    check(&mesh);
}

#[test]
fn join_faces_does_not_make_a_face_too_large() {
    let count = 1200;
    let positions: Vec<_> = (0..count).map(|i| [f64::from(i), 0., 0.]).collect();
    let first: Vec<u32> = (0..600).collect();
    let second: Vec<u32> = [1, 0].into_iter().chain(600..1200).collect();
    let mut mesh = Mesh::from_faces(&positions, &[first, second]).unwrap();
    let edge = mesh.edge("e0").unwrap();
    refused(&mut mesh, ErrorCode::LimitExceeded, |m| m.join_faces(edge));
}

#[test]
fn split_edge_of_a_face_that_uses_it_on_both_sides() {
    let mut mesh = Mesh::from_faces(&CUBE, &[[0u32, 1, 2, 3, 2, 1]]).unwrap();
    // v2-v3 and v3-v2 follow each other.
    let edge = mesh.edge("e2").unwrap();
    mesh.split_edge(edge, 0.5).unwrap();
    assert_eq!(
        loop_of(&mesh, "f0"),
        ["v0", "v1", "v2", "v8", "v3", "v8", "v2", "v1"]
    );
    check(&mesh);
}

/// `n` triangles that share the edge from v0 to v1, like the pages of a book.
fn book(n: u32) -> Mesh {
    let mut positions = vec![[0., 0., 0.], [0., 0., 1.]];
    positions.extend((0..n).map(|i| [1., f64::from(i), 0.]));
    let faces: Vec<_> = (0..n).map(|i| [0, 1, i + 2]).collect();
    Mesh::from_faces(&positions, &faces).unwrap()
}

/// Splits the shared edge, takes the new vertex away again, and then closes all faces.
fn split_and_join(mesh: &mut Mesh, mut check: impl FnMut(&Mesh)) {
    let n = mesh.count(Domain::Face);
    let [v0, v1] = ["v0", "v1"].map(|id| mesh.vertex(id).unwrap());
    let shared = mesh.edge_between(v0, v1).unwrap();
    let (middle, half) = mesh.split_edge(shared, 0.5).unwrap();
    check(mesh);
    assert_eq!(mesh.edge_corners(shared).len(), n);
    assert_eq!(mesh.edge_corners(half).len(), n);
    mesh.join_vertices(v0, middle).unwrap();
    check(mesh);
    assert_eq!(mesh.edge_corners(half).len(), n);
    assert_eq!(mesh.count(Domain::Corner), 3 * n);
    mesh.join_vertices(v0, v1).unwrap();
    check(mesh);
    assert_eq!(mesh.count(Domain::Face), 0);
    assert_eq!(mesh.count(Domain::Edge), n);
}

fn remove_newest_first(mesh: &mut Mesh, mut check: impl FnMut(&Mesh)) {
    let mut faces: Vec<_> = mesh.faces().collect();
    while let Some(face) = faces.pop() {
        mesh.remove_face(face).unwrap();
        check(mesh);
    }
    assert_eq!(mesh.count(Domain::Corner), 0);
}

#[test]
fn edits_of_an_edge_with_many_faces_keep_every_rule() {
    split_and_join(&mut book(12), check);
    remove_newest_first(&mut book(12), check);
}

/// A search through all faces of the edge for each face would take many minutes.
#[test]
fn an_edge_with_very_many_faces_is_not_slow() {
    split_and_join(&mut book(200_000), |_| ());
    remove_newest_first(&mut book(200_000), |_| ());
}
