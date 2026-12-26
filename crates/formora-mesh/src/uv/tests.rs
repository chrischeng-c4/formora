//! Unit tests covering UV math, solvers, projections, packing, and error branches.
use super::check::check_uvs;
use super::islands::{build_seam_islands, build_uv_islands, read_uv_layer};
use super::math::{
    DENSE_SOLVER_LIMIT, SparseSpd, add3, angle_distortion_deg, mat2_mul, mat2_transpose,
    svd2_signed, svd2_singular_values, tangent_basis, tri_overlap_area_2d,
};
use super::pack::{min_pairwise_aabb_distance, pack_islands};
use super::project::{ProjectAxis, ProjectMethod, project_faces};
use super::unwrap::{UnwrapMethod, unwrap_island};
use formora_core::error::Code;
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::operation::Registry;
use formora_core::scene::Scene;
use serde_json::json;

fn registry() -> Registry {
    let mut reg = Registry::new();
    crate::operations::register(&mut reg).unwrap();
    reg
}

fn scene_with_mesh(id: &str, mesh: Mesh) -> Scene {
    let mut scene = Scene::default();
    scene
        .mesh_assets
        .insert(id.into(), MeshHandle::from_topology(mesh, None));
    scene
}

#[test]
fn svd2_signed_reconstructs_matrices_and_detects_reflection() {
    let cases = [
        [[1.0, 0.0], [0.0, 1.0]],
        [[2.0, 0.5], [-0.3, 1.5]],
        [[0.0, -1.0], [1.0, 0.0]],
        [[2.0, 0.3], [0.4, -1.2]],
        [[-1.5, 0.7], [0.2, 0.9]],
    ];
    for j in cases {
        let (u, [s1, s2], v) = svd2_signed(j);
        let recon = mat2_mul(mat2_mul(u, [[s1, 0.0], [0.0, s2]]), mat2_transpose(v));
        for r in 0..2 {
            for c in 0..2 {
                assert!(
                    (recon[r][c] - j[r][c]).abs() < 1e-12,
                    "j={j:?} recon={recon:?}"
                );
            }
        }
        let (su1, su2, det) = svd2_singular_values(j);
        assert!((su1 - s1).abs() < 1e-12);
        assert!((su2 - s2.abs()).abs() < 1e-12);
        assert_eq!(s2 < 0.0, det < 0.0);
    }
    assert_eq!(angle_distortion_deg(0.0, 0.0), 0.0);
    assert!(angle_distortion_deg(1.0, 1.0).abs() < 1e-12);
    assert!((angle_distortion_deg(2.0, 1.0) - 19.47122063449069).abs() < 1e-9);
    assert_eq!(add3([1.0, 2.0, 3.0], [4.0, 5.0, 6.0]), [5.0, 7.0, 9.0]);
    let (t, b) = tangent_basis([1.0, 0.0, 0.0]);
    assert!(t[0].abs() < 1e-12 && b[0].abs() < 1e-12);
}

#[test]
fn sparse_spd_solves_pcg_and_gaussian_fallback() {
    // Large SPD tridiagonal system (> DENSE_SOLVER_LIMIT) exercises PCG.
    let n = DENSE_SOLVER_LIMIT + 10;
    let mut sys = SparseSpd::new(n);
    for i in 0..n {
        sys.add_entry(i, i, 4.0);
        if i + 1 < n {
            sys.add_entry(i, i + 1, -1.0);
            sys.add_entry(i + 1, i, -1.0);
        }
        let expected = 1.0;
        let mut rhs = 4.0 * expected;
        if i > 0 {
            rhs -= expected;
        }
        if i + 1 < n {
            rhs -= expected;
        }
        sys.rhs[i] = rhs;
    }
    let sol = sys.solve().expect("pcg solves");
    for (i, &x) in sol.iter().enumerate() {
        assert!((x - 1.0).abs() < 1e-9, "sol[{i}] = {x}");
    }

    // Empty system returns empty vector.
    assert_eq!(SparseSpd::new(0).solve(), Some(Vec::new()));

    // Indefinite small system triggers Gaussian elimination fallback.
    let mut small = SparseSpd::new(2);
    small.add_entry(0, 0, -2.0);
    small.add_entry(0, 1, 1.0);
    small.add_entry(1, 0, 1.0);
    small.add_entry(1, 1, 3.0);
    small.rhs = vec![-1.0, 4.0];
    let sol2 = small.solve().expect("gaussian fallback solves");
    assert!((sol2[0] - 1.0).abs() < 1e-12);
    assert!((sol2[1] - 1.0).abs() < 1e-12);

    // Singular system returns None.
    let singular = SparseSpd::new(2);
    assert_eq!(singular.solve(), None);
}

#[test]
fn tri_overlap_area_shared_edge_and_disjoint_are_zero() {
    let a = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
    let shared_edge = [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let disjoint = [[2.0, 0.0], [3.0, 0.0], [2.0, 1.0]];
    let identical_cw = [[0.0, 0.0], [0.0, 1.0], [1.0, 0.0]];
    assert!(tri_overlap_area_2d(a, shared_edge) < 1e-12);
    assert_eq!(tri_overlap_area_2d(a, disjoint), 0.0);
    assert!((tri_overlap_area_2d(a, identical_cw) - 0.5).abs() < 1e-12);
}

#[test]
fn empty_mesh_and_layer_type_mismatch_branches() {
    let empty = Mesh::default();
    assert!(build_seam_islands(&empty).unwrap().is_empty());
    assert!(build_uv_islands(&empty, &[]).is_empty());
    assert_eq!(min_pairwise_aabb_distance(&[]), None);
    assert_eq!(min_pairwise_aabb_distance(&[[0.0, 0.0, 1.0, 1.0]]), None);

    let mut uvs = Vec::new();
    let (mod_c, isl_c) = project_faces(
        &empty,
        &[],
        ProjectMethod::Planar,
        ProjectAxis::Z,
        66.0,
        0.005,
        &mut uvs,
    )
    .unwrap();
    assert_eq!((mod_c, isl_c), (0, 0));

    let err = project_faces(
        &empty,
        &[],
        ProjectMethod::Smart,
        ProjectAxis::Z,
        200.0,
        0.005,
        &mut uvs,
    )
    .unwrap_err();
    assert_eq!(err.code, Code::InputInvalid);

    let mut wrong_layer = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[[0, 1, 2]],
    )
    .unwrap();
    wrong_layer
        .add_layer("uv", Domain::Face, AttributeType::Bool)
        .unwrap();
    let err = read_uv_layer(&wrong_layer, "uv", "/layer").unwrap_err();
    assert_eq!(err.code, Code::UvLayerNotFound);

    // Check flipped face detection.
    let mut flipped = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[[0, 1, 2]],
    )
    .unwrap();
    flipped
        .add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    let c: Vec<_> = flipped.face_corners(flipped.face("f0").unwrap()).collect();
    flipped
        .set_value("uv", c[0], Attr::Vec2([0.0, 0.0]))
        .unwrap();
    flipped
        .set_value("uv", c[1], Attr::Vec2([0.0, 0.5]))
        .unwrap();
    flipped
        .set_value("uv", c[2], Attr::Vec2([0.5, 0.0]))
        .unwrap();
    let fuvs = read_uv_layer(&flipped, "uv", "/layer").unwrap();
    let report = check_uvs(&flipped, "flipped", "uv", &fuvs);
    assert_eq!(report.flipped_faces, vec!["f0"]);

    // Pack empty islands returns zero coverage.
    let mut empty_uvs = Vec::new();
    let sum = pack_islands(&empty, &[], &mut empty_uvs, 0.0, false).unwrap();
    assert_eq!(sum.islands, 0);
    assert_eq!(sum.coverage, 0.0);
    assert_eq!(
        pack_islands(&empty, &[], &mut empty_uvs, -0.1, false)
            .unwrap_err()
            .code,
        Code::InputInvalid
    );
}

#[test]
fn mark_seam_selectors_unwrap_slim_and_error_paths() {
    let reg = registry();
    let mesh = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        &[[0, 1, 2, 3]],
    )
    .unwrap();
    let mut scene = scene_with_mesh("quad", mesh);

    // Invalid angle_degrees rejected.
    let out = reg.run(
        "uv.mark_seam",
        json!({"mesh": "quad", "select": "hard_edges", "angle_degrees": -1.0}),
        Some(formora_core::operation::Project::of(&scene)),
    );
    assert_eq!(out.unwrap_err().code, Code::InputInvalid);

    // Clear when no seam layer exists is a no-op.
    let out = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "quad", "select": "all", "clear": true}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    assert_eq!(out.result["changed"], 0);
    assert_eq!(out.result["total_seams"], 0);

    // Mark by edge creation indices.
    let out = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "quad", "select": [0, 1]}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["total_seams"], 2);

    // Out-of-range edge index returns MeshInvalidReference.
    let err = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "quad", "select": [99]}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::MeshInvalidReference);

    // Inline selector and saved selection name.
    let out = reg
        .run(
            "mesh.select",
            json!({"mesh": "quad", "domain": "edge", "where": {"boundary": true}, "save_as": "b"}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    let out = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "quad", "select": "b"}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["total_seams"], 4);

    let out = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "quad", "select": {"domain": "edge", "where": {"boundary": true}}, "clear": true}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["total_seams"], 0);

    // Unwrap with pack=false.
    let out = reg
        .run(
            "uv.unwrap",
            json!({"mesh": "quad", "method": "slim", "pack": false}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["scale"], 1.0);

    // Direct unwrap_island on curved hemisphere patch exercises SLIM iteration.
    let mut hemi = Mesh::default();
    let n = 8usize;
    let apex = hemi.add_vertex([0.0, 0.0, 1.0]).unwrap();
    let mut ring = Vec::new();
    for i in 0..n {
        let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
        ring.push(
            hemi.add_vertex([0.8 * libm::cos(a), 0.8 * libm::sin(a), 0.6])
                .unwrap(),
        );
    }
    for i in 0..n {
        let next = (i + 1) % n;
        hemi.add_face(&[ring[i], ring[next], apex]).unwrap();
    }
    let islands = build_seam_islands(&hemi).unwrap();
    let uv_slim = unwrap_island(&islands[0], UnwrapMethod::Slim).unwrap();
    assert_eq!(uv_slim.len(), n + 1);

    // Transform conflict (both island and select), non-finite, and selector mode.
    let err = reg
        .run(
            "uv.transform",
            json!({"mesh": "quad", "island": 0, "select": {"domain": "face", "where": {"sides": 4}}}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::InputInvalid);

    let err = reg
        .run(
            "uv.transform",
            json!({"mesh": "quad", "offset": ["bad", 0.0]}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::InputInvalid);

    let out = reg
        .run(
            "uv.transform",
            json!({"mesh": "quad", "select": {"domain": "face", "where": {"sides": 4}}, "offset": [0.1, 0.1]}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["corners_modified"], 4);

    let out = reg
        .run(
            "uv.transform",
            json!({"mesh": "quad", "pivot": [0.0, 0.0], "scale": [0.5, 0.5]}),
            Some(formora_core::operation::Project::of(&scene)),
        )
        .unwrap();
    scene = out.scene.unwrap();
    assert_eq!(out.result["corners_modified"], 4);

    // Project onto X and Y axes and with face selector.
    for axis in ["x", "y"] {
        let out = reg
            .run(
                "uv.project",
                json!({"mesh": "quad", "method": "planar", "axis": axis, "select": {"domain": "face", "where": {"sides": 4}}}),
                Some(formora_core::operation::Project::of(&scene)),
            )
            .unwrap();
        scene = out.scene.unwrap();
        assert_eq!(out.result["corners_modified"], 4);
    }

    // Wrong seam layer type returns MeshAttributeMismatch.
    let (mut bad_seam, _) = scene.mesh_assets["quad"].topology().unwrap().clone();
    bad_seam.remove_layer("seam").unwrap();
    bad_seam
        .add_layer("seam", Domain::Face, AttributeType::Bool)
        .unwrap();
    let bad_scene = scene_with_mesh("bad", bad_seam);
    let err = reg
        .run(
            "uv.mark_seam",
            json!({"mesh": "bad", "select": "all"}),
            Some(formora_core::operation::Project::of(&bad_scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::MeshAttributeMismatch);

    // Wrong uv layer type on write returns MeshAttributeMismatch.
    let (mut bad_uv, _) = scene.mesh_assets["quad"].topology().unwrap().clone();
    bad_uv
        .add_layer("other", Domain::Face, AttributeType::I64)
        .unwrap();
    let bad_scene2 = scene_with_mesh("bad2", bad_uv);
    let err = reg
        .run(
            "uv.project",
            json!({"mesh": "bad2", "method": "planar", "layer": "other"}),
            Some(formora_core::operation::Project::of(&bad_scene2)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::MeshAttributeMismatch);
}

#[test]
fn inconsistent_winding_returns_uv_non_manifold() {
    let mesh = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
        ],
        &[[0, 1, 2], [0, 1, 3]],
    )
    .unwrap();
    let err = build_seam_islands(&mesh).err().unwrap();
    assert_eq!(err.code, Code::UvNonManifold);
}

#[test]
fn cylinder_and_sphere_axis_projections_and_smart_concave() {
    let mesh = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
        ],
        &[[0, 1, 2, 3], [0, 4, 5, 1]],
    )
    .unwrap();
    let faces: Vec<_> = mesh.faces().collect();
    let mut uvs = vec![[0.0; 2]; mesh.places(Domain::Corner)];
    for axis in [ProjectAxis::X, ProjectAxis::Y, ProjectAxis::Z] {
        project_faces(
            &mesh,
            &faces,
            ProjectMethod::Cylinder,
            axis,
            66.0,
            0.005,
            &mut uvs,
        )
        .unwrap();
        project_faces(
            &mesh,
            &faces,
            ProjectMethod::Sphere,
            axis,
            66.0,
            0.005,
            &mut uvs,
        )
        .unwrap();
    }
    // Two overlapping coplanar triangles in same normal cluster trigger per-face fallback in smart.
    let overlap_mesh = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [0.0, 2.0, 0.0],
            [0.5, 0.5, 0.0],
            [1.5, 0.5, 0.0],
        ],
        &[[0, 1, 2], [2, 3, 4]],
    )
    .unwrap();
    let ofaces: Vec<_> = overlap_mesh.faces().collect();
    let mut ouvs = vec![[0.0; 2]; overlap_mesh.places(Domain::Corner)];
    let (_, isl_count) = project_faces(
        &overlap_mesh,
        &ofaces,
        ProjectMethod::Smart,
        ProjectAxis::Z,
        66.0,
        0.005,
        &mut ouvs,
    )
    .unwrap();
    assert_eq!(isl_count, 2);
}

#[test]
fn coverage_edge_cases_unwrap_pack_transform_and_islands() {
    let reg = registry();
    let empty = Mesh::default();
    let mut empty_scene = scene_with_mesh("empty", empty);
    let out = reg
        .run(
            "uv.project",
            json!({"mesh": "empty", "method": "planar"}),
            Some(formora_core::operation::Project::of(&empty_scene)),
        )
        .unwrap();
    empty_scene = out.scene.unwrap();
    let out = reg
        .run(
            "uv.transform",
            json!({"mesh": "empty", "offset": [0.1, 0.2]}),
            Some(formora_core::operation::Project::of(&empty_scene)),
        )
        .unwrap();
    assert_eq!(out.result["corners_modified"], 0);

    // Invalid margin on uv.unwrap.
    let quad = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        &[[0, 1, 2, 3]],
    )
    .unwrap();
    let qscene = scene_with_mesh("q", quad.clone());
    assert_eq!(
        reg.run(
            "uv.unwrap",
            json!({"mesh": "q", "margin": 1.2}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap_err()
        .code,
        Code::InputInvalid
    );

    // Missing saved selection / bad edge ID / bad inline selector.
    assert_eq!(
        reg.run(
            "uv.mark_seam",
            json!({"mesh": "q", "select": "nope"}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap_err()
        .code,
        Code::MeshSelectionNotFound
    );
    assert_eq!(
        reg.run(
            "uv.mark_seam",
            json!({"mesh": "q", "select": ["e999"]}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap_err()
        .code,
        Code::MeshInvalidReference
    );
    assert_eq!(
        reg.run(
            "uv.mark_seam",
            json!({"mesh": "q", "select": {"domain": "face", "where": {"sides": 4}}}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap_err()
        .code,
        Code::MeshInvalidSelector
    );
    assert_eq!(
        reg.run(
            "uv.project",
            json!({"mesh": "q", "method": "planar", "select": "missing_sel"}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap_err()
        .code,
        Code::MeshSelectionNotFound
    );
    let qscene_uv = reg
        .run(
            "uv.project",
            json!({"mesh": "q", "method": "planar"}),
            Some(formora_core::operation::Project::of(&qscene)),
        )
        .unwrap()
        .scene
        .unwrap();
    assert_eq!(
        reg.run(
            "uv.transform",
            json!({"mesh": "q", "select": "missing_sel"}),
            Some(formora_core::operation::Project::of(&qscene_uv)),
        )
        .unwrap_err()
        .code,
        Code::MeshSelectionNotFound
    );

    // Zero-size and collinear islands exercise pack_islands zero-dim and zero-area bounds.
    let mut point_mesh = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
        ],
        &[[0, 1, 2], [3, 4, 5]],
    )
    .unwrap();
    point_mesh
        .add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    let mut puvs = vec![[0.0, 0.0]; point_mesh.places(Domain::Corner)];
    let p_isls = build_uv_islands(&point_mesh, &puvs);
    pack_islands(&point_mesh, &p_isls, &mut puvs, 0.05, true).unwrap();

    // Collinear line islands (max_dim > 0, total_box_area == 0).
    let mut line_uvs = vec![[0.0, 0.0]; point_mesh.places(Domain::Corner)];
    for f in point_mesh.faces() {
        let cs: Vec<_> = point_mesh.face_corners(f).collect();
        line_uvs[cs[0].index()] = [0.0, 0.0];
        line_uvs[cs[1].index()] = [0.5, 0.0];
        line_uvs[cs[2].index()] = [1.0, 0.0];
    }
    let l_isls = build_uv_islands(&point_mesh, &line_uvs);
    pack_islands(&point_mesh, &l_isls, &mut line_uvs, 0.05, true).unwrap();

    // Non-manifold & inconsistent winding passed to build_uv_islands skips bad edges cleanly.
    let nm = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
        ],
        &[[0, 1, 2], [0, 1, 3], [0, 1, 4]],
    )
    .unwrap();
    let nm_uvs = vec![[0.0, 0.0]; nm.places(Domain::Corner)];
    assert_eq!(build_uv_islands(&nm, &nm_uvs).len(), 3);

    let iw = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
        ],
        &[[0, 1, 2], [0, 1, 3]],
    )
    .unwrap();
    let iw_uvs = vec![[0.0, 0.0]; iw.places(Domain::Corner)];
    assert_eq!(build_uv_islands(&iw, &iw_uvs).len(), 2);

    // Unwrap island with 0 triangles returns zero UVs.
    let degen_only = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
        &[[0, 1, 2]],
    )
    .unwrap();
    let d_isls = build_seam_islands(&degen_only).unwrap();
    let duvs = unwrap_island(&d_isls[0], UnwrapMethod::Lscm).unwrap();
    assert_eq!(duvs.len(), 3);

    // Unwrap island with an unanchored degenerate triangle returns UvNeedsSeam cleanly.
    let mixed2 = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
        ],
        &[[0, 1, 2], [1, 0, 3]],
    )
    .unwrap();
    let m2_isls = build_seam_islands(&mixed2).unwrap();
    assert_eq!(
        unwrap_island(&m2_isls[0], UnwrapMethod::Slim)
            .unwrap_err()
            .code,
        Code::UvNeedsSeam
    );

    // Mixed aspect islands packed with rotate=true and moderate margin exercise shelf growth paths.
    let mut rects = Mesh::default();
    let shapes = [
        (0.9, 0.1),
        (0.1, 0.8),
        (0.4, 0.4),
        (0.7, 0.2),
        (0.2, 0.6),
        (0.3, 0.3),
        (0.5, 0.15),
    ];
    let mut r_uvs = Vec::new();
    for (i, (w, h)) in shapes.iter().enumerate() {
        let x0 = (i as f64) * 2.0;
        let v0 = rects.add_vertex([x0, 0.0, 0.0]).unwrap();
        let v1 = rects.add_vertex([x0 + w, 0.0, 0.0]).unwrap();
        let v2 = rects.add_vertex([x0 + w, *h, 0.0]).unwrap();
        let v3 = rects.add_vertex([x0, *h, 0.0]).unwrap();
        let f = rects.add_face(&[v0, v1, v2, v3]).unwrap();
        for c in rects.face_corners(f) {
            let p = rects.position(rects.corner_vertex(c));
            let _ = c;
            r_uvs.push([p[0] - x0, p[1]]);
        }
    }
    let r_isls = build_uv_islands(&rects, &r_uvs);
    let summary = pack_islands(&rects, &r_isls, &mut r_uvs, 0.05, true).unwrap();
    assert_eq!(summary.islands, shapes.len());

    // Cover Debug/Clone on SeamIsland and anchored degenerate triangle skip in SLIM/LSCM.
    let mut anchored = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.5, 0.0, 0.0],
        ],
        &[[0, 1, 2], [0, 2, 3], [1, 0, 4]],
    )
    .unwrap();
    let _ = &mut anchored;
    let a_isls = build_seam_islands(&anchored).unwrap();
    let a_uvs = unwrap_island(&a_isls[0], UnwrapMethod::Slim);
    assert!(a_uvs.is_ok() || a_uvs.unwrap_err().code == Code::UvNeedsSeam);

    // Synthetic SeamIsland with a degenerate triangle sharing valid edge covers skip branches.
    let synth = super::islands::SeamIsland {
        faces: Vec::new(),
        uv_positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ],
        corner_uv: std::collections::BTreeMap::new(),
        triangles: vec![[0, 1, 2], [1, 3, 2], [0, 1, 0]],
        boundary_vertices: vec![true, true, true, true],
        boundary_edge_count: 4,
    };
    let suvs = unwrap_island(&synth, UnwrapMethod::Slim).unwrap();
    assert_eq!(suvs.len(), 4);
}

#[test]
fn review_370_check_non_finite_and_thin_sliver_overlap() {
    // Non-finite UV values must never emit NaN/Inf (which serialize to JSON null).
    let mesh = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[[0, 1, 2]],
    )
    .unwrap();
    let huge_uvs = vec![[1e308, 0.0], [-1e308, 0.0], [0.0, 1e308]];
    let report = check_uvs(&mesh, "huge", "uv", &huge_uvs);
    assert!(report.coverage.is_finite());
    assert!(report.area_distortion.is_finite());
    assert!(report.angle_distortion_degrees.is_finite());
    assert!(report.density_mean.is_finite());
    assert!(report.density_max.is_finite());
    assert!(report.island_stats[0].uv_area.is_finite());
    assert!(report.island_stats[0].density.is_finite());

    // Thin tall slivers overlapping by 5e-13 in u with height 10.0 have area 2.5e-12 > 1e-12.
    let two = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
        ],
        &[[0, 1, 2], [3, 4, 5]],
    )
    .unwrap();
    let sliver_uvs = vec![
        [0.0, 0.0],
        [0.5 + 5e-13, 0.0],
        [0.5 + 5e-13, 10.0],
        [0.5, 0.0],
        [1.0, 0.0],
        [0.5, 10.0],
    ];
    let rep = check_uvs(&two, "sliver", "uv", &sliver_uvs);
    assert_eq!(rep.overlap_pairs, 1, "thin sliver overlap must be detected");
    assert!(rep.overlap_area > 1e-12);

    // Transform rejects out-of-range pivot and post-transform magnitude overflow.
    let reg = registry();
    let mut pl = mesh;
    pl.add_layer("uv", Domain::Corner, AttributeType::Vec2)
        .unwrap();
    let cs: Vec<_> = pl.face_corners(pl.face("f0").unwrap()).collect();
    pl.set_value("uv", cs[0], Attr::Vec2([1e9, 0.0])).unwrap();
    let sc = scene_with_mesh("pl", pl);
    assert_eq!(
        reg.run(
            "uv.transform",
            json!({"mesh": "pl", "pivot": [1e12, 0.0]}),
            Some(formora_core::operation::Project::of(&sc)),
        )
        .unwrap_err()
        .code,
        Code::InputInvalid
    );
    assert_eq!(
        reg.run(
            "uv.transform",
            json!({"mesh": "pl", "offset": [1.0, 0.0]}),
            Some(formora_core::operation::Project::of(&sc)),
        )
        .unwrap_err()
        .code,
        Code::InputInvalid
    );

    // Two disconnected faces cover build_seam_islands sort closure in formora-mesh test build.
    let two_disjoint = Mesh::from_faces(
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
        ],
        &[[0, 1, 2], [3, 4, 5]],
    )
    .unwrap();
    assert_eq!(build_seam_islands(&two_disjoint).ok().unwrap().len(), 2);

    // Pack with margin barely below zero-size limit triggers best_scale <= 1e-12 guard.
    let mut nine = Mesh::default();
    let mut n_uvs = Vec::new();
    for i in 0..9usize {
        let x0 = (i as f64) * 2.0;
        let v0 = nine.add_vertex([x0, 0.0, 0.0]).unwrap();
        let v1 = nine.add_vertex([x0 + 1.0, 0.0, 0.0]).unwrap();
        let v2 = nine.add_vertex([x0 + 1.0, 1.0, 0.0]).unwrap();
        let v3 = nine.add_vertex([x0, 1.0, 0.0]).unwrap();
        let f = nine.add_face(&[v0, v1, v2, v3]).unwrap();
        for c in nine.face_corners(f) {
            let p = nine.position(nine.corner_vertex(c));
            n_uvs.push([p[0] - x0, p[1]]);
        }
    }
    let n_isls = build_uv_islands(&nine, &n_uvs);
    assert_eq!(
        pack_islands(&nine, &n_isls, &mut n_uvs, 0.499999999999, false)
            .unwrap_err()
            .code,
        Code::InputInvalid
    );
}
