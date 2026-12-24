use crate::support::*;
use formora_core::mesh::topology::*;

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}
fn u64s(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}
fn f64s(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

/// The triangle written by hand from the table of the page, with the given number of layers.
fn triangle_bytes(layers: u32) -> Vec<u8> {
    let run = |count| [u32s(&[1]), u64s(&[0]), u32s(&[count])].concat();
    [
        b"FORMESH\0".to_vec(),
        u32s(&[1, 3, 3, 1, 3, layers]),
        u64s(&[3, 3, 1, 3]),
        f64s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]),
        u32s(&[0, 1, 1, 2, 2, 0]),
        u32s(&[3]),
        u32s(&[0, 1, 2]),
        u32s(&[0, 1, 2]),
        run(3),
        run(3),
        run(1),
        run(3),
    ]
    .concat()
}

/// Every type of layer, wire edges, a loose vertex, and gaps in the numbers of the IDs.
fn rich() -> Mesh {
    let mut mesh = grid(2);
    let kinds = [
        (Domain::Vertex, AttributeType::Bool, Value::Bool(true)),
        (Domain::Edge, AttributeType::I64, Value::I64(-5)),
        (Domain::Face, AttributeType::F64, Value::F64(0.1)),
        (Domain::Corner, AttributeType::Vec2, Value::Vec2([0.5, -0.])),
        (Domain::Vertex, AttributeType::Vec3, Value::Vec3([1.; 3])),
        (Domain::Edge, AttributeType::Vec4, Value::Vec4([2.; 4])),
        (
            Domain::Face,
            AttributeType::String,
            Value::String("wood".into()),
        ),
    ];
    for (domain, kind, value) in kinds {
        let name = format!("{kind:?}");
        mesh.add_layer(&name, domain, kind).unwrap();
        let element: Element = match domain {
            Domain::Vertex => mesh.vertex("v4").unwrap().into(),
            Domain::Edge => mesh.edge("e2").unwrap().into(),
            Domain::Face => mesh.face("f3").unwrap().into(),
            Domain::Corner => mesh.corner("c9").unwrap().into(),
        };
        mesh.set_value(&name, element, value).unwrap();
    }
    mesh.remove_face(mesh.face("f0").unwrap()).unwrap();
    mesh.split_edge(mesh.edge("e7").unwrap(), 0.5).unwrap();
    mesh.add_vertex([9.; 3]).unwrap();
    mesh
}

/// Decoding fails, or the bytes are what the result encodes to.
fn accepts_only_its_own_form(bytes: &[u8]) -> bool {
    match Mesh::decode(bytes) {
        Ok(mesh) => {
            assert!(mesh.encode() == bytes, "decoded a second form of a mesh");
            true
        }
        Err(error) => {
            assert!(error.message.len() < 1000);
            false
        }
    }
}

#[test]
fn the_bytes_are_those_of_the_page() {
    let expected = triangle_bytes(0);
    assert_eq!(expected.len(), 252);
    assert_eq!(triangle().encode(), expected);
    assert!(Mesh::decode(&expected).unwrap() == triangle());
    // The header and an empty list of runs for each kind of element.
    assert_eq!(Mesh::default().encode().len(), 64 + 4 * 4);
}

#[test]
fn layers_and_strings_have_the_form_of_the_page() {
    let mut mesh = triangle();
    // Made in another order than that of the names.
    mesh.add_layer("t", Domain::Vertex, AttributeType::String)
        .unwrap();
    mesh.add_layer("b", Domain::Corner, AttributeType::Bool)
        .unwrap();
    let set = |mesh: &mut Mesh, id, text: &str| {
        let v = mesh.vertex(id).unwrap();
        mesh.set_value("t", v, Value::String(text.into())).unwrap();
    };
    set(&mut mesh, "v0", "unused later");
    set(&mut mesh, "v0", "z");
    set(&mut mesh, "v1", "a");
    set(&mut mesh, "v2", "z");
    let corner = mesh.corner("c1").unwrap();
    mesh.set_value("b", corner, Value::Bool(true)).unwrap();
    let mut expected = triangle_bytes(2);
    expected.extend([1, 0, b'b', 3, 0, 0, 1, 0]);
    expected.extend([1, 0, b't', 0, 6]);
    expected.extend(u32s(&[2, 1]));
    expected.push(b'a');
    expected.extend(u32s(&[1]));
    expected.push(b'z');
    expected.extend(u32s(&[1, 0, 1]));
    assert_eq!(mesh.encode(), expected);
    assert!(Mesh::decode(&expected).unwrap() == mesh);
}

#[test]
fn the_same_input_gives_the_same_bytes() {
    assert!(cube().encode() == cube().encode());
    assert!(rich().encode() == rich().encode());
    // Holes in the arrays do not show, but the counters do.
    let mut mesh = cube();
    let extra = mesh.add_vertex([0.; 3]).unwrap();
    mesh.remove_vertex(extra).unwrap();
    let mut expected = cube().encode();
    expected[32..40].copy_from_slice(&9_u64.to_le_bytes());
    assert!(mesh.encode() == expected);
    assert!(mesh != cube());
}

#[test]
fn a_round_trip_keeps_everything() {
    for mesh in [Mesh::default(), triangle(), cube(), rich()] {
        let loaded = Mesh::decode(&mesh.encode()).unwrap();
        assert!(loaded == mesh);
        assert_eq!(content(&loaded), content(&mesh));
        assert_eq!(loaded.layers(), mesh.layers());
        check(&loaded);
    }
    let mut mesh = triangle();
    let v = mesh.vertex("v0").unwrap();
    let values = [-0., f64::MIN_POSITIVE / 8., f64::MAX];
    mesh.set_position(v, values).unwrap();
    let loaded = Mesh::decode(&mesh.encode()).unwrap();
    let position = loaded.position(loaded.vertex("v0").unwrap());
    assert_eq!(position.map(f64::to_bits), values.map(f64::to_bits));
}

#[test]
fn every_shorter_input_is_refused() {
    for bytes in [triangle().encode(), rich().encode()] {
        for length in 0..bytes.len() {
            let result = Mesh::decode(&bytes[..length]);
            assert_eq!(code(result), ErrorCode::InvalidEncoding, "{length} bytes");
        }
        let longer = [&bytes[..], &[0]].concat();
        assert_eq!(code(Mesh::decode(&longer)), ErrorCode::InvalidEncoding);
    }
}

#[test]
fn a_changed_bit_gives_an_error_or_another_mesh() {
    let bytes = rich().encode();
    let mut accepted = 0;
    for bit in 0..bytes.len() * 8 {
        let mut changed = bytes.clone();
        changed[bit / 8] ^= 1 << (bit % 8);
        accepted += usize::from(accepts_only_its_own_form(&changed));
    }
    // Most bits of positions and layer values give another valid number.
    assert!(accepted > 1000, "{accepted}");
}

#[test]
fn random_damage_gives_no_panic() {
    let mut random = Random(133);
    for bytes in [triangle().encode(), rich().encode()] {
        for _ in 0..20_000 {
            let mut changed = bytes.clone();
            for _ in 0..1 + random.below(6) {
                let at = random.below(changed.len());
                changed[at] = match random.below(4) {
                    0 => 0,
                    1 => 0xff,
                    2 => changed[at].wrapping_add(1),
                    _ => random.next() as u8,
                };
            }
            if random.below(4) == 0 {
                changed.truncate(random.below(changed.len()));
            }
            accepts_only_its_own_form(&changed);
        }
    }
    for length in 0..300 {
        let mut noise = triangle_bytes(0)[..12].to_vec();
        noise.extend((0..length).map(|_| random.next() as u8));
        accepts_only_its_own_form(&noise);
    }
}

/// The triangle with other bytes at an offset.
fn patched(offset: usize, bytes: &[u8]) -> ErrorCode {
    let mut changed = triangle_bytes(0);
    changed[offset..offset + bytes.len()].copy_from_slice(bytes);
    code(Mesh::decode(&changed))
}

#[test]
fn declared_counts_are_checked_first() {
    let count = |offset, n: u32| patched(offset, &n.to_le_bytes());
    assert_eq!(count(20, 2_000_001), ErrorCode::LimitExceeded);
    for offset in [12, 16, 24] {
        assert_eq!(count(offset, 8_000_001), ErrorCode::LimitExceeded);
        assert_eq!(count(offset, u32::MAX), ErrorCode::LimitExceeded);
        // Permitted, but the data is not there.
        assert_eq!(count(offset, 8_000_000), ErrorCode::InvalidEncoding);
    }
    assert_eq!(count(20, 2_000_000), ErrorCode::InvalidEncoding);
    assert_eq!(count(28, 65), ErrorCode::LimitExceeded);
    assert_eq!(count(28, 64), ErrorCode::InvalidEncoding);
    assert_eq!(count(188, u32::MAX), ErrorCode::InvalidEncoding);
}

#[test]
fn each_broken_rule_is_refused() {
    use ErrorCode::*;
    let word = |offset, n: u32| patched(offset, &n.to_le_bytes());
    let long = |offset, n: u64| patched(offset, &n.to_le_bytes());
    assert_eq!(patched(0, b"formesh\0"), InvalidEncoding);
    assert_eq!(word(8, 0), UnsupportedVersion);
    assert_eq!(word(8, 2), UnsupportedVersion);
    // The counter of vertices is not past v2, or too large.
    assert_eq!(long(32, 2), InvalidEncoding);
    assert_eq!(long(32, (1 << 53) + 1), InvalidEncoding);
    assert_eq!(patched(64, &f64::NAN.to_le_bytes()), InvalidValue);
    assert_eq!(patched(64, &f64::INFINITY.to_le_bytes()), InvalidValue);
    // e0 names a vertex that is not there, or only one vertex.
    assert_eq!(word(136, 3), InvalidReference);
    assert_eq!(word(140, 0), InvalidEncoding);
    // e1 joins the same vertices as e0.
    assert_eq!(word(148, 0), InvalidEncoding);
    // The face has 2 or 4 of the 3 corners.
    assert_eq!(word(160, 2), InvalidEncoding);
    assert_eq!(word(160, 4), InvalidEncoding);
    assert_eq!(word(164, 3), InvalidReference);
    // The corner says vertex 1 or edge 1, but its side is v0-v1.
    assert_eq!(word(164, 1), InvalidEncoding);
    assert_eq!(word(176, 3), InvalidReference);
    assert_eq!(word(176, 1), InvalidEncoding);
    // The run of vertex IDs is empty, too short, too long, or past the counter.
    for count in [0, 2, 4] {
        assert_eq!(word(200, count), InvalidEncoding);
    }
    assert_eq!(long(192, 1), InvalidEncoding);
    // The marker of names, but no names.
    assert_eq!(long(192, u64::MAX), InvalidEncoding);
}

type Runs<'a> = &'a [(u64, u32)];

/// The triangle with another list of vertex IDs.
fn with_vertex_ids(runs: Runs, names: &[u8]) -> Result<Mesh> {
    let bytes = triangle_bytes(0);
    let mut out = bytes[..188].to_vec();
    out[32..40].copy_from_slice(&10_u64.to_le_bytes());
    out.extend(u32s(&[runs.len() as u32]));
    for (first, count) in runs {
        out.extend(u64s(&[*first]));
        out.extend(u32s(&[*count]));
    }
    out.extend(names);
    out.extend(&bytes[204..]);
    let mesh = Mesh::decode(&out)?;
    assert!(mesh.encode() == out);
    Ok(mesh)
}

#[test]
fn a_list_of_ids_has_one_form_and_no_repetition() {
    const NAMES: u64 = u64::MAX;
    let mesh = with_vertex_ids(&[(7, 1), (NAMES, 1), (3, 1)], b"\x03top").unwrap();
    assert_eq!(ids(&mesh, mesh.vertices()), ["v7", "top", "v3"]);
    assert_eq!(mesh.vertex("top"), Ok(mesh.vertices().nth(1).unwrap()));
    assert!(with_vertex_ids(&[(4, 1), (4, 2)], b"").is_err(), "v4 twice");
    let bad: [(Runs, &[u8]); 9] = [
        // A run that could be longer.
        (&[(0, 1), (1, 2)], b""),
        (&[(NAMES, 1), (NAMES, 2)], b"\x01a\x01b\x01c"),
        // The same name twice.
        (&[(NAMES, 2), (0, 1)], b"\x01a\x01a"),
        // A name that is a number, is empty, is no ID, or ends early.
        (&[(NAMES, 1), (0, 2)], b"\x02v5"),
        (&[(NAMES, 1), (0, 2)], b"\x00"),
        (&[(NAMES, 1), (0, 2)], b"\x03a b"),
        (&[(NAMES, 1), (0, 2)], b"\x02\xff\xfe"),
        (&[(0, 2), (NAMES, 1)], b"\xffab"),
        // Numbers past the counter.
        (&[(8, 3)], b""),
    ];
    for (runs, names) in bad {
        let result = with_vertex_ids(runs, names);
        assert_eq!(code(result), ErrorCode::InvalidEncoding, "{runs:?}");
    }
}

#[test]
fn a_layer_has_one_form() {
    let with_layers = |count, layers: &[u8]| {
        let bytes = [&triangle_bytes(count)[..], layers].concat();
        Mesh::decode(&bytes).inspect(|mesh| assert!(mesh.encode() == bytes))
    };
    assert!(with_layers(1, b"\x01\0a\x02\0\x01").is_ok());
    assert!(with_layers(2, b"\x01\0a\x02\0\x01\x01\0b\x02\0\0").is_ok());
    let text = |table: &[u8], value: u8| {
        let value = [value, 0, 0, 0];
        with_layers(1, &[b"\x01\0s\x02\x06", table, &value].concat())
    };
    assert!(text(b"\x01\0\0\0\x01\0\0\0x", 0).is_ok());
    for (what, result) in [
        ("order", with_layers(2, b"\x01\0b\x02\0\0\x01\0a\x02\0\0")),
        (
            "repeated",
            with_layers(2, b"\x01\0a\x02\0\0\x01\0a\x02\0\0"),
        ),
        ("empty name", with_layers(1, b"\0\0\x02\0\0")),
        ("not UTF-8", with_layers(1, b"\x01\0\xff\x02\0\0")),
        ("domain", with_layers(1, b"\x01\0a\x04\0\0")),
        ("type", with_layers(1, b"\x01\0a\x02\x07\0")),
        ("bool", with_layers(1, b"\x01\0a\x02\0\x02")),
        ("unused text", text(b"\x02\0\0\0\x01\0\0\0x\x01\0\0\0y", 0)),
        ("place", text(b"\x01\0\0\0\x01\0\0\0x", 1)),
        ("text not UTF-8", text(b"\x01\0\0\0\x01\0\0\0\xff", 0)),
        ("table", text(b"\xff\xff\xff\xff\x01\0\0\0x", 0)),
        ("text length", text(b"\x01\0\0\0\xff\xff\xff\xffx", 0)),
    ] {
        assert!(result.is_err(), "{what}");
    }
    let nan = [&b"\x01\0a\x02\x02"[..], &f64::NAN.to_le_bytes()].concat();
    assert_eq!(code(with_layers(1, &nan)), ErrorCode::InvalidValue);
}
