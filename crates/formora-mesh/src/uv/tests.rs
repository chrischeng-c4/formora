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
    let err = build_seam_islands(&mesh).unwrap_err();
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
