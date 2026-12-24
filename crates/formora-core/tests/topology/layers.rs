use crate::support::*;
use formora_core::mesh::topology::*;

fn with_layer(mut mesh: Mesh, domain: Domain, kind: AttributeType) -> Mesh {
    mesh.add_layer("x", domain, kind).unwrap();
    mesh
}

#[test]
fn every_type_on_every_domain() {
    let values = [
        (AttributeType::Bool, Value::Bool(false), Value::Bool(true)),
        (AttributeType::I64, Value::I64(0), Value::I64(i64::MIN)),
        (AttributeType::F64, Value::F64(0.), Value::F64(-1e-300)),
        (
            AttributeType::Vec2,
            Value::Vec2([0.; 2]),
            Value::Vec2([1., -2.]),
        ),
        (
            AttributeType::Vec3,
            Value::Vec3([0.; 3]),
            Value::Vec3([1., 2., 3.]),
        ),
        (
            AttributeType::Vec4,
            Value::Vec4([0.; 4]),
            Value::Vec4([1., 2., 3., 4.]),
        ),
        (
            AttributeType::String,
            Value::String(String::new()),
            Value::String("木 \0 wood".into()),
        ),
    ];
    for (kind, default, value) in values {
        let mut mesh = cube();
        let elements: [(Domain, [Element; 2]); 4] = [
            (
                Domain::Vertex,
                ["v0", "v7"].map(|i| mesh.vertex(i).unwrap().into()),
            ),
            (
                Domain::Edge,
                ["e0", "e11"].map(|i| mesh.edge(i).unwrap().into()),
            ),
            (
                Domain::Face,
                ["f0", "f5"].map(|i| mesh.face(i).unwrap().into()),
            ),
            (
                Domain::Corner,
                ["c0", "c23"].map(|i| mesh.corner(i).unwrap().into()),
            ),
        ];
        for (domain, [first, last]) in elements {
            let name = format!("{domain:?}");
            mesh.add_layer(&name, domain, kind).unwrap();
            assert_eq!(mesh.value(&name, first), Ok(default.clone()));
            mesh.set_value(&name, last, value.clone()).unwrap();
            assert_eq!(mesh.value(&name, last), Ok(value.clone()));
            assert_eq!(mesh.value(&name, first), Ok(default.clone()));
        }
        assert!(Mesh::decode(&mesh.encode()).unwrap() == mesh);
        let names: Vec<_> = mesh.layers().into_iter().map(|l| l.name).collect();
        assert_eq!(names, ["Corner", "Edge", "Face", "Vertex"]);
        assert!(mesh.layers().iter().all(|l| l.kind == kind));
    }
}

#[test]
fn a_new_element_has_the_default_value() {
    let mut mesh = with_layer(triangle(), Domain::Vertex, AttributeType::F64);
    let v = mesh.vertex("v0").unwrap();
    mesh.set_value("x", v, Value::F64(5.)).unwrap();
    let new = mesh.add_vertex([0.; 3]).unwrap();
    assert_eq!(mesh.value("x", new), Ok(Value::F64(0.)));
}

#[test]
fn wrong_names_types_domains_and_values() {
    let mut mesh = with_layer(triangle(), Domain::Vertex, AttributeType::F64);
    let v = mesh.vertex("v0").unwrap();
    let e = mesh.edge("e0").unwrap();
    // A name is unique in the mesh, not only in its domain.
    refused(&mut mesh, ErrorCode::AttributeExists, |m| {
        m.add_layer("x", Domain::Face, AttributeType::I64)
    });
    refused(&mut mesh, ErrorCode::AttributeNotFound, |m| {
        m.remove_layer("X")
    });
    refused(&mut mesh, ErrorCode::AttributeNotFound, |m| {
        m.set_value("y", v, Value::F64(1.))
    });
    refused(&mut mesh, ErrorCode::AttributeMismatch, |m| {
        m.set_value("x", v, Value::I64(1))
    });
    refused(&mut mesh, ErrorCode::AttributeMismatch, |m| {
        m.set_value("x", e, Value::F64(1.))
    });
    assert_eq!(code(mesh.value("x", e)), ErrorCode::AttributeMismatch);
    assert_eq!(code(mesh.value("y", v)), ErrorCode::AttributeNotFound);
    refused(&mut mesh, ErrorCode::InvalidValue, |m| {
        m.set_value("x", v, Value::F64(f64::NAN))
    });
    for name in [String::new(), "n".repeat(MAX_LAYER_NAME + 1)] {
        refused(&mut mesh, ErrorCode::InvalidValue, |m| {
            m.add_layer(&name, Domain::Face, AttributeType::I64)
        });
    }
    let longest = "n".repeat(MAX_LAYER_NAME);
    mesh.add_layer(&longest, Domain::Vertex, AttributeType::String)
        .unwrap();
    let text = |n| Value::String("t".repeat(n));
    mesh.set_value(&longest, v, text(MAX_TEXT)).unwrap();
    refused(&mut mesh, ErrorCode::InvalidValue, |m| {
        m.set_value(&longest, v, text(MAX_TEXT + 1))
    });
    mesh.remove_layer("x").unwrap();
    assert_eq!(code(mesh.value("x", v)), ErrorCode::AttributeNotFound);
    let gone = mesh.add_vertex([0.; 3]).unwrap();
    mesh.remove_vertex(gone).unwrap();
    assert_eq!(
        code(mesh.value(&longest, gone)),
        ErrorCode::InvalidReference
    );
    refused(&mut mesh, ErrorCode::InvalidReference, |m| {
        m.set_value(&longest, gone, text(1))
    });
}

#[test]
fn a_mesh_has_at_most_64_layers() {
    let mut mesh = triangle();
    let domains = [Domain::Vertex, Domain::Edge, Domain::Face, Domain::Corner];
    for i in 0..64 {
        mesh.add_layer(&format!("l{i}"), domains[i % 4], AttributeType::Bool)
            .unwrap();
    }
    refused(&mut mesh, ErrorCode::LimitExceeded, |m| {
        m.add_layer("one more", Domain::Vertex, AttributeType::Bool)
    });
    assert!(Mesh::decode(&mesh.encode()).unwrap() == mesh);
}

#[test]
fn blend_interpolates_floats_and_takes_the_smallest_id_for_the_rest() {
    let mut mesh = grid(3);
    let kinds = [
        ("bool", AttributeType::Bool),
        ("f64", AttributeType::F64),
        ("i64", AttributeType::I64),
        ("string", AttributeType::String),
        ("vec2", AttributeType::Vec2),
        ("vec4", AttributeType::Vec4),
    ];
    for (name, kind) in kinds {
        mesh.add_layer(name, Domain::Vertex, kind).unwrap();
    }
    let [target, v2, v10] = ["v0", "v2", "v10"].map(|id| mesh.vertex(id).unwrap());
    let mut set = |v: Vertex, i: f64| {
        let values = [
            Value::Bool(i == 2.),
            Value::F64(i),
            Value::I64(i as i64),
            Value::String(format!("from {i}")),
            Value::Vec2([i, -i]),
            Value::Vec4([i, 0., 1., i * 4.]),
        ];
        for ((name, _), value) in kinds.into_iter().zip(values) {
            mesh.set_value(name, v, value).unwrap();
        }
    };
    set(v2, 2.);
    set(v10, 10.);
    // Weights 1 and 3 are 0.25 and 0.75: 0.25 * 2 + 0.75 * 10 = 8.
    mesh.blend(target, &[(v10, 3.), (v2, 1.)]).unwrap();
    let value = |mesh: &Mesh, name: &str| mesh.value(name, target).unwrap();
    assert_eq!(value(&mesh, "f64"), Value::F64(8.));
    assert_eq!(value(&mesh, "vec2"), Value::Vec2([8., -8.]));
    assert_eq!(value(&mesh, "vec4"), Value::Vec4([8., 0., 1., 32.]));
    // v2 is before v10, although its text and its weight are not.
    assert_eq!(value(&mesh, "bool"), Value::Bool(true));
    assert_eq!(value(&mesh, "i64"), Value::I64(2));
    assert_eq!(value(&mesh, "string"), Value::String("from 2".into()));
    assert_eq!(mesh.position(target), [0., 0., 0.]);
    // Without weight, v2 is no source.
    mesh.blend(target, &[(v2, 0.), (v10, 0.1)]).unwrap();
    assert_eq!(value(&mesh, "i64"), Value::I64(10));
    assert_eq!(value(&mesh, "f64"), Value::F64(10.));
}

#[test]
fn blend_of_equal_or_very_large_values_is_exact() {
    let mut mesh = with_layer(cube(), Domain::Vertex, AttributeType::F64);
    let all: Vec<_> = mesh.vertices().collect();
    for value in [0.1, 1. / 3., f64::MAX, -f64::MAX, 5e-324] {
        for v in &all {
            mesh.set_value("x", *v, Value::F64(value)).unwrap();
        }
        for count in 1..=7 {
            let sources: Vec<_> = all[1..=count].iter().map(|v| (*v, 0.7)).collect();
            mesh.blend(all[0], &sources).unwrap();
            assert_eq!(mesh.value("x", all[0]), Ok(Value::F64(value)), "{count}");
        }
    }
    // The sum of the weights is not finite, but their ratio is.
    mesh.set_value("x", all[1], Value::F64(4.)).unwrap();
    mesh.set_value("x", all[2], Value::F64(8.)).unwrap();
    mesh.blend(all[0], &[(all[1], f64::MAX), (all[2], f64::MAX)])
        .unwrap();
    assert_eq!(mesh.value("x", all[0]), Ok(Value::F64(6.)));
}

#[test]
fn blend_refuses_weights_without_a_sense() {
    let mut mesh = with_layer(cube(), Domain::Vertex, AttributeType::F64);
    let [a, b] = ["v0", "v1"].map(|id| mesh.vertex(id).unwrap());
    let bad: [&[(Vertex, f64)]; 5] = [
        &[],
        &[(b, 0.)],
        &[(a, 1.), (b, -0.5)],
        &[(b, f64::NAN)],
        &[(b, f64::INFINITY)],
    ];
    for sources in bad {
        refused(&mut mesh, ErrorCode::InvalidValue, |m| m.blend(a, sources));
    }
    let gone = mesh.add_vertex([0.; 3]).unwrap();
    mesh.remove_vertex(gone).unwrap();
    refused(&mut mesh, ErrorCode::InvalidReference, |m| {
        m.blend(a, &[(gone, 1.)])
    });
    refused(&mut mesh, ErrorCode::InvalidReference, |m| {
        m.blend(gone, &[(a, 1.)])
    });
    let edge = mesh.edge("e0").unwrap();
    refused(&mut mesh, ErrorCode::AttributeMismatch, |m| {
        m.blend(Element::from(a), &[(Element::from(edge), 1.)])
    });
}

#[test]
fn split_edge_carries_values_of_all_domains() {
    let mut mesh = Mesh::from_faces(&CUBE, &[[0u32, 1, 2], [1, 0, 3]]).unwrap();
    mesh.add_layer("weight", Domain::Vertex, AttributeType::F64)
        .unwrap();
    mesh.add_layer("group", Domain::Vertex, AttributeType::I64)
        .unwrap();
    mesh.add_layer("crease", Domain::Edge, AttributeType::F64)
        .unwrap();
    mesh.add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    let edge = mesh.edge("e0").unwrap();
    let [v0, v1] = mesh.edge_vertices(edge);
    mesh.set_value("weight", v1, Value::F64(8.)).unwrap();
    mesh.set_value("group", v0, Value::I64(7)).unwrap();
    mesh.set_value("group", v1, Value::I64(3)).unwrap();
    mesh.set_value("crease", edge, Value::F64(0.5)).unwrap();
    // f0 has c0 at v0 and c1 at v1. f1 has c3 at v1 and c4 at v0.
    for (id, uv) in [
        ("c0", [0., 0.]),
        ("c1", [4., 0.]),
        ("c3", [0., 8.]),
        ("c4", [0., 16.]),
    ] {
        let c = mesh.corner(id).unwrap();
        mesh.set_value("uv", c, Value::Vec2(uv)).unwrap();
    }
    let (middle, half) = mesh.split_edge(edge, 0.25).unwrap();
    assert_eq!(mesh.value("weight", middle), Ok(Value::F64(2.)));
    assert_eq!(mesh.value("group", middle), Ok(Value::I64(7)));
    assert_eq!(mesh.value("crease", half), Ok(Value::F64(0.5)));
    assert_eq!(mesh.value("crease", edge), Ok(Value::F64(0.5)));
    // The mesh has the vertices v0 to v7, so the new one is v8.
    assert_eq!(mesh.id(middle), "v8");
    let uv = |face| mesh.value("uv", corner_at(&mesh, face, "v8"));
    // A quarter of the way from v0: 0.75 * 0 + 0.25 * 4, and 0.75 * 16 + 0.25 * 8.
    assert_eq!(uv("f0"), Ok(Value::Vec2([1., 0.])));
    assert_eq!(uv("f1"), Ok(Value::Vec2([0., 14.])));
}

#[test]
fn split_face_copies_and_join_faces_blends() {
    let mut mesh = Mesh::from_faces(&CUBE, &CUBE_FACES[1..2]).unwrap();
    mesh.add_layer("area", Domain::Face, AttributeType::F64)
        .unwrap();
    mesh.add_layer("name", Domain::Face, AttributeType::String)
        .unwrap();
    mesh.add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    mesh.add_layer("seam", Domain::Edge, AttributeType::Bool)
        .unwrap();
    let first = mesh.face("f0").unwrap();
    mesh.set_value("area", first, Value::F64(4.)).unwrap();
    mesh.set_value("name", first, Value::String("top".into()))
        .unwrap();
    for e in mesh.edges().collect::<Vec<_>>() {
        mesh.set_value("seam", e, Value::Bool(true)).unwrap();
    }
    let [from, to] = ["c0", "c2"].map(|id| mesh.corner(id).unwrap());
    mesh.set_value("uv", from, Value::Vec2([3., 1.])).unwrap();
    let (edge, second) = mesh.split_face(from, to).unwrap();
    assert_eq!(mesh.value("seam", edge), Ok(Value::Bool(false)));
    assert_eq!(mesh.value("area", second), Ok(Value::F64(4.)));
    assert_eq!(mesh.value("name", second), Ok(Value::String("top".into())));
    let copy = corner_at(&mesh, "f1", "v4");
    assert_eq!(mesh.value("uv", copy), Ok(Value::Vec2([3., 1.])));

    mesh.set_value("area", second, Value::F64(8.)).unwrap();
    mesh.set_value("name", second, Value::String("other".into()))
        .unwrap();
    mesh.set_value("uv", copy, Value::Vec2([5., 1.])).unwrap();
    let face = mesh.join_faces(edge).unwrap();
    assert_eq!(mesh.value("area", face), Ok(Value::F64(6.)));
    assert_eq!(mesh.value("name", face), Ok(Value::String("top".into())));
    let corner = corner_at(&mesh, "f0", "v4");
    assert_eq!(mesh.value("uv", corner), Ok(Value::Vec2([4., 1.])));
}

#[test]
fn join_vertices_keeps_the_values_of_the_one_that_stays() {
    let mut mesh = with_layer(grid(2), Domain::Corner, AttributeType::F64);
    mesh.add_layer("mass", Domain::Vertex, AttributeType::F64)
        .unwrap();
    let [v4, v5] = ["v4", "v5"].map(|id| mesh.vertex(id).unwrap());
    mesh.set_value("mass", v4, Value::F64(2.)).unwrap();
    mesh.set_value("mass", v5, Value::F64(4.)).unwrap();
    let (kept, gone) = (corner_at(&mesh, "f1", "v4"), corner_at(&mesh, "f1", "v5"));
    mesh.set_value("x", kept, Value::F64(1.)).unwrap();
    mesh.set_value("x", gone, Value::F64(9.)).unwrap();
    mesh.join_vertices(v4, v5).unwrap();
    assert_eq!(mesh.value("mass", v4), Ok(Value::F64(2.)));
    assert!(mesh.contains(kept) && !mesh.contains(gone));
    assert_eq!(mesh.value("x", kept), Ok(Value::F64(1.)));
}

#[test]
fn equal_texts_are_one_and_unused_ones_go() {
    let mut mesh = with_layer(cube(), Domain::Vertex, AttributeType::String);
    let all: Vec<_> = mesh.vertices().collect();
    let expected = |i: usize| Value::String(format!("text {}", i % 3));
    for round in 0..5 {
        for (i, v) in all.iter().enumerate() {
            mesh.set_value("x", *v, expected(i + round)).unwrap();
        }
        for (i, v) in all.iter().enumerate() {
            assert_eq!(mesh.value("x", *v), Ok(expected(i + round)));
        }
    }
    // The value of a removed element is no longer in the table either.
    let extra = mesh.add_vertex([0.; 3]).unwrap();
    let before = mesh.encode().len();
    let only = Value::String("only here".into());
    mesh.set_value("x", extra, only).unwrap();
    // The empty text of the new vertex left the table: 4 bytes of length went, 4 + 9 came.
    assert_eq!(mesh.encode().len(), before + 9);
    mesh.remove_vertex(extra).unwrap();
    let other = mesh.add_vertex([0.; 3]).unwrap();
    mesh.blend(other, &[(all[0], 1.)]).unwrap();
    assert_eq!(mesh.value("x", other), mesh.value("x", all[0]));
    assert!(Mesh::decode(&mesh.encode()).unwrap() == mesh);
}

/// -0 and 0 are equal, but they are different bytes.
#[test]
fn blend_keeps_the_sign_of_zero() {
    let mut mesh = with_layer(cube(), Domain::Vertex, AttributeType::F64);
    let all: Vec<_> = mesh.vertices().collect();
    for v in &all[1..4] {
        mesh.set_value("x", *v, Value::F64(-0.)).unwrap();
    }
    let sources: Vec<_> = all[1..4].iter().map(|v| (*v, 1.)).collect();
    mesh.blend(all[0], &sources).unwrap();
    let Ok(Value::F64(zero)) = mesh.value("x", all[0]) else {
        panic!("a float layer");
    };
    assert_eq!(zero.to_bits(), (-0_f64).to_bits());
}
