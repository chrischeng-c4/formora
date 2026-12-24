//! `docs/mesh.md`: queries, validation and triangulation of a mesh.
use formora_core::mesh::MeshAsset;
use formora_core::mesh::topology::*;
use formora_mesh::check::{Finding, FindingKind, MAX_NAMED, Report, validate};
use formora_mesh::queries::{boundaries, parts, vertex_fan};
use formora_mesh::{DiagnosticCode, Tessellate, triangulate};
use std::time::Instant;

type P3 = [f64; 3];

const CUBE: [P3; 8] = [
    [0., 0., 0.],
    [1., 0., 0.],
    [1., 1., 0.],
    [0., 1., 0.],
    [0., 0., 1.],
    [1., 0., 1.],
    [1., 1., 1.],
    [0., 1., 1.],
];
const CUBE_FACES: [[u32; 4]; 6] = [
    [0, 3, 2, 1],
    [4, 5, 6, 7],
    [0, 1, 5, 4],
    [1, 2, 6, 5],
    [2, 3, 7, 6],
    [3, 0, 4, 7],
];

fn mesh(positions: &[P3], faces: &[&[u32]]) -> Mesh {
    Mesh::from_faces(positions, faces).unwrap()
}

fn cube() -> Mesh {
    Mesh::from_faces(&CUBE, &CUBE_FACES).unwrap()
}

/// `n` by `n` quads of 1 m. Vertex `x + (n + 1) * y` is at `[x, y, 0]`.
fn grid(n: u32) -> Mesh {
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

fn ids<T: Into<Element>>(mesh: &Mesh, elements: impl IntoIterator<Item = T>) -> Vec<String> {
    elements.into_iter().map(|e| mesh.id(e)).collect()
}

fn fan(mesh: &Mesh, vertex: &str) -> Option<(Vec<String>, bool)> {
    let fan = vertex_fan(mesh, mesh.vertex(vertex).unwrap())?;
    Some((ids(mesh, fan.faces), fan.closed))
}

fn loops(mesh: &Mesh) -> Vec<(Vec<String>, bool)> {
    boundaries(mesh)
        .into_iter()
        .map(|b| (ids(mesh, b.edges), b.closed))
        .collect()
}

fn of(report: &Report, kind: FindingKind) -> Vec<&Finding> {
    report.findings.iter().filter(|f| f.kind == kind).collect()
}

fn kinds(report: &Report) -> Vec<FindingKind> {
    assert_eq!(report.total, report.findings.len());
    report.findings.iter().map(|f| f.kind).collect()
}

// ---- queries ----

#[test]
fn the_faces_around_a_vertex_are_counterclockwise() {
    let mesh = grid(2);
    let expected =
        |faces: &[&str], closed| Some((faces.iter().map(|f| f.to_string()).collect(), closed));
    assert_eq!(fan(&mesh, "v4"), expected(&["f0", "f1", "f3", "f2"], true));
    // From the +X axis over +Y to the -X axis.
    assert_eq!(fan(&mesh, "v1"), expected(&["f1", "f0"], false));
    assert_eq!(fan(&mesh, "v0"), expected(&["f0"], false));
    let cube = cube();
    for v in cube.vertices() {
        let fan = vertex_fan(&cube, v).unwrap();
        assert!(fan.closed && fan.faces.len() == 3);
    }
}

#[test]
fn a_vertex_without_one_fan_has_none() {
    // No face, two triangles that touch, three faces at an edge, faces against each other.
    let points = mesh(&CUBE, &[]);
    assert_eq!(fan(&points, "v0"), None);
    let touching = mesh(&CUBE, &[&[0, 1, 2], &[0, 5, 6]]);
    assert_eq!(fan(&touching, "v0"), None);
    assert!(fan(&touching, "v1").is_some());
    let three = mesh(&CUBE, &[&[0, 1, 2], &[1, 0, 3], &[0, 1, 4]]);
    assert_eq!(fan(&three, "v0"), None);
    let against = mesh(&CUBE, &[&[0, 1, 2], &[0, 1, 3]]);
    assert_eq!(fan(&against, "v0"), None);
    let twice = mesh(&CUBE, &[&[0, 1, 2, 0, 3, 4]]);
    assert_eq!(fan(&twice, "v0"), None);
}

#[test]
fn boundary_loops() {
    assert!(boundaries(&cube()).is_empty());
    let grid = grid(2);
    // v0-v1, v1-v2, v2-v5, v5-v8, v8-v7, v7-v6, v6-v3, v3-v0.
    let around = ["e0", "e4", "e5", "e10", "e11", "e8", "e9", "e3"];
    assert_eq!(loops(&grid), [(around.map(String::from).to_vec(), true)]);
    // A cube without floor and ceiling has two.
    let tube = Mesh::from_faces(&CUBE, &CUBE_FACES[2..]).unwrap();
    let tube_loops = loops(&tube);
    assert_eq!(tube_loops.len(), 2);
    assert!(tube_loops.iter().all(|(e, closed)| e.len() == 4 && *closed));
}

#[test]
fn boundaries_at_a_shared_vertex_or_edge() {
    let touching = mesh(&CUBE, &[&[0, 1, 2], &[0, 5, 6]]);
    let text = |edges: [&str; 3]| (edges.map(String::from).to_vec(), true);
    assert_eq!(
        loops(&touching),
        [text(["e0", "e1", "e2"]), text(["e3", "e4", "e5"])]
    );
    // The two free sides of each face end at the shared edge.
    let three = mesh(&CUBE, &[&[0, 1, 2], &[1, 0, 3], &[0, 1, 4]]);
    let chains = loops(&three);
    let expected = [["e1", "e2"], ["e3", "e4"], ["e5", "e6"]]
        .map(|edges| (edges.map(String::from).to_vec(), false));
    assert_eq!(chains, expected);
}

#[test]
fn connected_parts() {
    let mut mesh = mesh(&CUBE, &[&[4, 5, 6], &[1, 2, 3]]);
    let v = |id: &str| mesh.vertex(id).unwrap();
    let (a, b) = (v("v3"), v("v7"));
    mesh.add_edge(a, b).unwrap();
    let parts = parts(&mesh);
    assert_eq!(parts.len(), 3);
    assert_eq!(ids(&mesh, parts[0].vertices.clone()), ["v0"]);
    assert!(parts[0].edges.is_empty() && parts[0].faces.is_empty());
    assert_eq!(
        ids(&mesh, parts[1].vertices.clone()),
        ["v1", "v2", "v3", "v7"]
    );
    assert_eq!(ids(&mesh, parts[1].edges.clone()), ["e3", "e4", "e5", "e6"]);
    assert_eq!(ids(&mesh, parts[1].faces.clone()), ["f1"]);
    assert_eq!(ids(&mesh, parts[2].faces.clone()), ["f0"]);
}

// ---- validation ----

#[test]
fn a_good_mesh_passes() {
    for mesh in [cube(), grid(3), Mesh::default()] {
        let report = validate(&mesh, 100);
        assert!(report.passed(), "{report:?}");
        assert!(report.findings.is_empty());
    }
}

#[test]
fn three_faces_at_one_edge_are_one_non_manifold_edge() {
    let positions = [
        [0., 0., 0.],
        [1., 0., 0.],
        [0., 1., 0.],
        [0., -1., 0.],
        [0., 0., 1.],
    ];
    let mesh = mesh(&positions, &[&[0, 1, 2], &[1, 0, 3], &[0, 1, 4]]);
    let report = validate(&mesh, 100);
    assert!(!report.passed());
    assert_eq!(kinds(&report), [FindingKind::NonManifoldEdge]);
    let finding = &report.findings[0];
    assert_eq!(finding.edges, ["e0"]);
    assert_eq!(finding.faces, ["f0", "f1", "f2"]);
    assert!(finding.vertices.is_empty() && finding.omitted == 0);
}

#[test]
fn faces_that_touch_in_a_point_are_a_non_manifold_vertex() {
    let mesh = mesh(&CUBE, &[&[0, 1, 2], &[0, 5, 6]]);
    let report = validate(&mesh, 100);
    let found = of(&report, FindingKind::NonManifoldVertex);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].vertices, ["v0"]);
    assert_eq!(found[0].faces, ["f0", "f1"]);
    assert!(of(&report, FindingKind::NonManifoldEdge).is_empty());
}

#[test]
fn a_wire_edge_on_a_face_is_not_a_problem() {
    let mut mesh = mesh(&CUBE[..4], &[&[0, 1, 2]]);
    let [a, b] = ["v0", "v3"].map(|id| mesh.vertex(id).unwrap());
    mesh.add_edge(a, b).unwrap();
    assert!(validate(&mesh, 100).passed());
}

#[test]
fn a_turned_face_has_inconsistent_winding() {
    // Both faces run from v2 to v0.
    let turned = mesh(&CUBE[..4], &[&[0, 1, 2], &[0, 3, 2]]);
    let report = validate(&turned, 100);
    assert_eq!(kinds(&report), [FindingKind::InconsistentWinding]);
    assert_eq!(report.findings[0].edges, ["e2"]);
    assert_eq!(report.findings[0].faces, ["f0", "f1"]);
    let good = mesh(&CUBE[..4], &[&[0, 1, 2], &[0, 2, 3]]);
    assert!(validate(&good, 100).passed());
}

#[test]
fn zero_area_has_no_tolerance() {
    let zero = |points: [P3; 3]| {
        let report = validate(&mesh(&points, &[&[0, 1, 2]]), 100);
        of(&report, FindingKind::ZeroAreaFace).len()
    };
    assert_eq!(zero([[0.1; 3], [0.2; 3], [0.3; 3]]), 1);
    assert_eq!(zero([[1., 2., 3.]; 3]), 1);
    assert_eq!(zero([[0.; 3], [1., 0., 0.], [2., 1e-15, 0.]]), 0);
    assert_eq!(zero([[0.; 3], [1e-200, 0., 0.], [0., 1e-200, 0.]]), 0);
    assert_eq!(zero([[0.; 3], [1e300, 0., 0.], [0., 0., 1e300]]), 0);
    // This outline crosses itself and its area vector is zero, but it is not on a line.
    let bow = [[0., 0., 0.], [1., 1., 0.], [1., 0., 0.], [0., 1., 0.]];
    let report = validate(&mesh(&bow, &[&[0, 1, 2, 3]]), 100);
    assert!(report.passed(), "{report:?}");
}

#[test]
fn duplicate_faces_are_one_finding_for_each_group() {
    let faces: [&[u32]; 5] = [
        &[0, 1, 2, 3],
        &[4, 5, 6],
        &[2, 1, 0, 3],
        &[3, 0, 1, 2],
        // The same vertices in another order are another face.
        &[0, 2, 1, 3],
    ];
    let report = validate(&mesh(&CUBE, &faces), 100);
    let found = of(&report, FindingKind::DuplicateFaces);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].faces, ["f0", "f2", "f3"]);
    // Front and back of one surface: no other finding.
    let report = validate(&mesh(&CUBE[..3], &[&[0, 1, 2], &[2, 1, 0]]), 100);
    assert_eq!(kinds(&report), [FindingKind::DuplicateFaces]);
}

#[test]
fn a_repeated_vertex_is_one_finding_for_its_face() {
    let report = validate(&mesh(&CUBE, &[&[0, 1, 2, 0, 3, 4]]), 100);
    let found = of(&report, FindingKind::RepeatedVertex);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].faces, ["f0"]);
    assert_eq!(found[0].vertices, ["v0"]);
}

#[test]
fn findings_are_bounded_and_sorted_and_all_are_counted() {
    let positions: Vec<_> = (0..103).map(|i| [f64::from(i), 0., 0.]).collect();
    // One face without area and 100 loose vertices.
    let mesh = mesh(&positions, &[&[100, 101, 102]]);
    let report = validate(&mesh, 10);
    assert_eq!((report.findings.len(), report.total), (10, 101));
    assert_eq!(report.findings[0].kind, FindingKind::ZeroAreaFace);
    assert_eq!(report.findings[1].kind, FindingKind::LooseVertex);
    assert_eq!(report.findings[9].vertices, ["v8"]);
    let none = validate(&mesh, 0);
    assert!(none.findings.is_empty() && none.total == 101 && !none.passed());
}

#[test]
fn a_finding_names_a_bounded_number_of_elements() {
    let count = 40;
    let mut positions = vec![[0., 0., 0.], [0., 0., 1.]];
    positions.extend((0..count).map(|i| [1., f64::from(i), 0.]));
    let faces: Vec<_> = (0..count).map(|i| [0, 1, i + 2]).collect();
    let mesh = Mesh::from_faces(&positions, &faces).unwrap();
    let report = validate(&mesh, 100);
    assert_eq!(kinds(&report), [FindingKind::NonManifoldEdge]);
    assert_eq!(report.findings[0].faces.len(), MAX_NAMED);
    assert_eq!(report.findings[0].faces[15], "f15");
    assert_eq!(report.findings[0].omitted, 40 - MAX_NAMED);
}

// ---- triangulation ----

fn area(mesh: &Mesh, corners: [Corner; 3]) -> f64 {
    let [a, b, c] = corners.map(|c| mesh.position(mesh.corner_vertex(c)));
    ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])) / 2.
}

#[test]
fn a_concave_pentagon_has_three_triangles_with_its_area() {
    // Shoelace: (0 + 16 - 4 + 8 + 0) / 2 = 10. The corner at (2, 1) points inwards.
    let positions = [
        [0., 0., 0.],
        [4., 0., 0.],
        [4., 4., 0.],
        [2., 1., 0.],
        [0., 4., 0.],
    ];
    let mesh = mesh(&positions, &[&[0, 1, 2, 3, 4]]);
    let output = triangulate(&mesh);
    assert_eq!(output.triangles.len(), 3);
    assert!(output.diagnostics.is_empty());
    let areas: Vec<_> = output.triangles.iter().map(|t| area(&mesh, *t)).collect();
    assert!(areas.iter().all(|a| *a > 0.), "{areas:?}");
    assert!((areas.iter().sum::<f64>() - 10.).abs() < 1e-12);
    assert_eq!(triangulate(&mesh), output);
}

/// One implementation: the triangles are those of the older mesh asset.
#[test]
fn triangles_and_diagnostics_are_those_of_the_asset() {
    let fixture = include_str!("../../../tests/fixtures/polygon-asset.json");
    let concave: MeshAsset = serde_json::from_str(fixture).unwrap();
    let flat = mesh(
        &[
            [0., 0., 0.],
            [1., 0., 0.],
            [2., 0., 0.],
            [1., 1., 0.],
            [0., 1., 0.],
        ],
        // On a line, crossing itself, with a spike, and a quad.
        &[&[0, 1, 2], &[0, 3, 1, 4], &[0, 2, 1, 3], &[0, 1, 3, 4]],
    );
    let flat = flat.to_asset(&AssetRest::default()).unwrap();
    for asset in [concave, flat] {
        let (mesh, _) = Mesh::from_asset(&asset).unwrap();
        let old = asset.tessellate().unwrap();
        let new = triangulate(&mesh);
        let corner = |face: &str, i: usize| {
            let face = mesh.face(face).unwrap();
            mesh.face_corners(face).nth(i).unwrap()
        };
        let expected: Vec<_> = old
            .triangles
            .iter()
            .map(|t| t.corners.map(|i| corner(&t.polygon, i)))
            .collect();
        assert_eq!(new.triangles, expected);
        assert_eq!(new.diagnostics.len(), old.diagnostics.len());
        for (new, old) in new.diagnostics.iter().zip(&old.diagnostics) {
            assert_eq!(mesh.id(new.face), old.polygon);
            assert_eq!(new.code, old.code);
            let corners: Vec<_> = old
                .corners
                .iter()
                .map(|i| corner(&old.polygon, *i))
                .collect();
            assert_eq!(new.corners, corners);
        }
    }
}

#[test]
fn a_face_without_triangles_does_not_stop_the_others() {
    let positions = [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.], [0., 1., 0.]];
    let mesh = mesh(&positions, &[&[0, 1, 2], &[0, 1, 3]]);
    let output = triangulate(&mesh);
    assert_eq!(output.triangles.len(), 1);
    assert_eq!(output.diagnostics.len(), 1);
    assert_eq!(mesh.id(output.diagnostics[0].face), "f0");
    assert_eq!(
        output.diagnostics[0].code,
        DiagnosticCode::DegeneratePolygon
    );
    assert_eq!(output.diagnostics[0].corners.len(), 3);
}

/// Every answer as text, with IDs in place of handles.
fn answers(mesh: &Mesh) -> Vec<String> {
    let mut out: Vec<_> = mesh
        .vertices()
        .map(|v| format!("{:?}", fan(mesh, &mesh.id(v))))
        .collect();
    out.push(format!("{:?}", loops(mesh)));
    for part in parts(mesh) {
        let faces = ids(mesh, part.faces);
        out.push(format!(
            "{:?} {:?} {faces:?}",
            ids(mesh, part.vertices),
            ids(mesh, part.edges)
        ));
    }
    out.push(format!("{:?}", validate(mesh, 1000)));
    let triangles = triangulate(mesh).triangles;
    out.extend(triangles.into_iter().map(|t| format!("{:?}", ids(mesh, t))));
    out
}

/// Joins and turns random faces, so that all kinds of bad edges appear.
#[test]
fn answers_do_not_depend_on_the_edits_that_made_the_mesh() {
    let mut state = 133_u64;
    // Knuth's linear congruential generator (MMIX). The high bits are the good ones.
    let mut below = |n: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % n
    };
    let (mut open, mut closed) = (0, 0);
    for _ in 0..40 {
        let mut mesh = grid(4);
        for _ in 0..12 {
            let vertices: Vec<_> = mesh.vertices().collect();
            let edges: Vec<_> = mesh.edges().collect();
            let faces: Vec<_> = mesh.faces().collect();
            let face = faces[below(faces.len())];
            let edge = edges[below(edges.len())];
            // An edit that does not fit the elements is refused, and that is no problem here.
            match below(5) {
                0 => {
                    let mut ring: Vec<_> = mesh
                        .face_corners(face)
                        .map(|c| mesh.corner_vertex(c))
                        .collect();
                    ring.reverse();
                    mesh.remove_face(face).unwrap();
                    mesh.add_face(&ring).unwrap();
                }
                1 => mesh.remove_face(face).unwrap(),
                2 => drop(mesh.join_faces(edge)),
                3 => drop(mesh.split_edge(edge, 0.5)),
                _ => {
                    let [a, b] = [0; 2].map(|_| vertices[below(vertices.len())]);
                    drop(mesh.join_vertices(a, b));
                }
            }
        }
        let loaded = Mesh::decode(&mesh.encode()).unwrap();
        assert_eq!(answers(&mesh), answers(&loaded));

        // Each edge with one side is in one chain, and neighbours in a chain share a vertex.
        let chains = boundaries(&mesh);
        let mut in_chains: Vec<_> = chains.iter().flat_map(|b| b.edges.clone()).collect();
        in_chains.sort();
        let one_side = |e: &Edge| mesh.edge_corners(*e).len() == 1;
        assert_eq!(in_chains, mesh.edges().filter(one_side).collect::<Vec<_>>());
        for chain in &chains {
            let count = chain.edges.len();
            for k in 0..count - usize::from(!chain.closed) {
                let [a, b] = [chain.edges[k], chain.edges[(k + 1) % count]];
                let ends = mesh.edge_vertices(b);
                assert!(mesh.edge_vertices(a).iter().any(|v| ends.contains(v)));
            }
            *(if chain.closed { &mut closed } else { &mut open }) += 1;
        }
    }
    assert!(open > 10 && closed > 10, "{open} {closed}");
}

/// Around a strip with one turn the winding changes, but its boundary is one loop.
#[test]
fn the_boundary_of_a_moebius_strip() {
    let faces: [&[u32]; 3] = [&[0, 1, 3, 2], &[2, 3, 5, 4], &[4, 5, 0, 1]];
    let strip = mesh(&CUBE[..6], &faces);
    let chains = boundaries(&strip);
    assert_eq!(chains.len(), 1);
    assert!(chains[0].closed && chains[0].edges.len() == 6);
    let report = validate(&strip, 100);
    assert_eq!(kinds(&report), [FindingKind::InconsistentWinding]);
}

#[test]
fn an_open_boundary_starts_at_its_first_edge() {
    // e0 is the first edge of the mesh, but it is in the middle of the chain.
    let mut positions = CUBE.to_vec();
    positions.push([0., -1., 0.]);
    let faces: [&[u32]; 3] = [&[3, 4, 0, 1, 2], &[1, 0, 5], &[0, 1, 6]];
    let mesh = mesh(&positions, &faces);
    let first = &boundaries(&mesh)[0];
    // e0 = 3-4, e1 = 4-0, e2 = 0-1, e3 = 1-2, e4 = 2-3.
    assert_eq!(ids(&mesh, first.edges.clone()), ["e1", "e0", "e4", "e3"]);
    assert!(!first.closed);
}

#[test]
fn duplicate_loops_with_repeated_vertices() {
    let faces: [&[u32]; 4] = [
        &[0, 1, 0, 2, 0, 3],
        &[0, 2, 0, 3, 0, 1],
        // In the other direction, and then with two spikes in another order.
        &[0, 3, 0, 2, 0, 1],
        &[0, 1, 0, 1, 0, 2],
    ];
    let report = validate(&mesh(&CUBE, &faces), 100);
    let found = of(&report, FindingKind::DuplicateFaces);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].faces, ["f0", "f1", "f2"]);
}

// ---- size ----

/// Comparing each pair of faces or edges at the hub would take minutes.
#[test]
fn a_vertex_with_very_many_faces_is_not_slow() {
    let n = 50_000;
    let mut positions = vec![[0., -1., 0.]];
    positions.extend((0..n).map(|i| [f64::from(i), f64::from(i) * f64::from(i), 0.]));
    let faces: Vec<_> = (1..n).map(|i| [0, i, i + 1]).collect();
    let mesh = Mesh::from_faces(&positions, &faces).unwrap();
    assert!(validate(&mesh, 10).passed());
    let hub = vertex_fan(&mesh, mesh.vertex("v0").unwrap()).unwrap();
    assert_eq!((hub.faces.len(), hub.closed), (n as usize - 1, false));
    assert_eq!(boundaries(&mesh)[0].edges.len(), n as usize + 1);
    assert_eq!(parts(&mesh).len(), 1);
    assert_eq!(triangulate(&mesh).triangles.len(), n as usize - 1);
}

/// Reading all faces of the shared edge for each of them would take many minutes.
#[test]
fn an_edge_with_very_many_faces_is_not_slow() {
    let n = 200_000;
    let mut positions = vec![[0., 0., 0.], [0., 0., 1.]];
    positions.extend((0..n).map(|i| [1., f64::from(i), 0.]));
    let faces: Vec<_> = (0..n).map(|i| [0, 1, i + 2]).collect();
    let mesh = Mesh::from_faces(&positions, &faces).unwrap();
    // The two free sides of each face end at the shared edge.
    let chains = boundaries(&mesh);
    assert_eq!(chains.len(), n as usize);
    assert!(chains.iter().all(|c| c.edges.len() == 2 && !c.closed));
    let report = validate(&mesh, 10);
    assert_eq!(kinds(&report), [FindingKind::NonManifoldEdge]);
    assert_eq!(vertex_fan(&mesh, mesh.vertex("v0").unwrap()), None);
    assert_eq!(parts(&mesh).len(), 1);
}

/// The times for `docs/mesh.md`:
/// `cargo test --release -p formora-mesh --test topology -- --ignored --nocapture`
#[test]
#[ignore = "a measurement of 1,000,000 quads for a release build"]
fn a_million_quads() {
    fn timed<T>(what: &str, run: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let result = run();
        println!("{what}: {:.0} ms", started.elapsed().as_secs_f64() * 1e3);
        result
    }
    let mesh = timed("build with links", || grid(1000));
    assert_eq!(mesh.count(Domain::Edge), 2_002_000);
    let sum = timed("read all neighbours", || {
        let edges: usize = mesh.vertices().map(|v| mesh.vertex_edges(v).len()).sum();
        let faces: usize = mesh.edges().map(|e| mesh.edge_faces(e).len()).sum();
        (edges, faces)
    });
    assert_eq!(sum, (4_004_000, 4_000_000));
    assert!(timed("validate", || validate(&mesh, 100)).passed());
    let bytes = timed("encode", || mesh.encode());
    println!("{} bytes", bytes.len());
    assert!(timed("decode", || Mesh::decode(&bytes)).unwrap() == mesh);
    let triangles = timed("triangulate", || triangulate(&mesh)).triangles;
    assert_eq!(triangles.len(), 2_000_000);

    let mut full = Mesh::from_faces(&CUBE, &vec![[0u32, 1, 2]; MAX_FACES]).unwrap();
    let ring = ["v0", "v1", "v2"].map(|id| full.vertex(id).unwrap());
    let error = full.add_face(&ring).unwrap_err();
    assert_eq!(error.code, ErrorCode::LimitExceeded);
}
