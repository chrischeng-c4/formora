//! Unit tests for `paint::blend`, `paint::raster`, and paint operation validation paths.
use super::*;
use blend::*;
use formora_core::image::srgb_u8_to_linear_rgba;
use formora_core::operation::Registry;
use formora_core::scene::Scene;

#[test]
fn blend_modes_and_falloffs_match_spec() {
    assert!((falloff_weight(0.0, 2.0, Falloff::Linear) - 1.0).abs() < 1e-12);
    assert!((falloff_weight(1.0, 2.0, Falloff::Linear) - 0.5).abs() < 1e-12);
    assert_eq!(falloff_weight(2.0, 2.0, Falloff::Linear), 0.0);
    assert_eq!(falloff_weight(3.0, 2.0, Falloff::Linear), 0.0);

    assert!((falloff_weight(1.0, 2.0, Falloff::Smooth) - 0.5).abs() < 1e-12);
    assert_eq!(falloff_weight(2.0, 2.0, Falloff::Smooth), 0.0);
    assert_eq!(falloff_weight(1.9, 2.0, Falloff::Constant), 1.0);
    assert_eq!(falloff_weight(2.0, 2.0, Falloff::Constant), 0.0);

    assert!((blend_channel(0.2, 0.8, BlendMode::Mix, 0.5) - 0.5).abs() < 1e-12);
    assert!((blend_channel(0.7, 0.8, BlendMode::Add, 0.5) - 1.0).abs() < 1e-12);
    assert!((blend_channel(0.5, 0.4, BlendMode::Multiply, 1.0) - 0.2).abs() < 1e-12);
    assert!((blend_channel(0.3, 0.8, BlendMode::Subtract, 1.0) - 0.0).abs() < 1e-12);

    let rgba = blend_rgba(
        [0.0, 0.5, 1.0, 1.0],
        [1.0, 0.5, 0.0, 1.0],
        BlendMode::Mix,
        0.25,
    );
    assert!((rgba[0] - 0.25).abs() < 1e-12);
    assert!((rgba[2] - 0.75).abs() < 1e-12);
}

#[test]
fn stroke_distance_and_gradient_evaluation() {
    // Single point dab.
    assert!((point_to_stroke_distance([3.0, 4.0, 0.0], &[[0.0, 0.0, 0.0]]) - 5.0).abs() < 1e-12);
    // Degenerate zero-length segment.
    assert!(
        (point_to_stroke_distance([1.0, 0.0, 0.0], &[[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]]) - 1.0)
            .abs()
            < 1e-12
    );
    // Multi-segment polyline.
    let d = point_to_stroke_distance(
        [0.5, 0.25, 0.0],
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
    );
    assert!((d - 0.25).abs() < 1e-12);

    assert!(
        (evaluate_gradient(
            [0.5, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            0.2,
            0.8,
            GradientMode::Linear
        ) - 0.5)
            .abs()
            < 1e-12
    );
    assert!(
        (evaluate_gradient(
            [0.5, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            1.0,
            0.0,
            GradientMode::Radial
        ) - 0.5)
            .abs()
            < 1e-12
    );
}

#[test]
fn validation_helpers_reject_bad_values() {
    assert_eq!(
        check_unit_scalar(f64::NAN, "/w", "w").unwrap_err().code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        check_unit_scalar(-0.1, "/w", "w").unwrap_err().code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        check_color([0.0, 1.2, 0.0, 1.0], "/c").unwrap_err().code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        check_radius(0.0, "/r").unwrap_err().code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        check_points(&[], "/p").unwrap_err().code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        check_points(&[[f64::INFINITY, 0.0, 0.0]], "/p")
            .unwrap_err()
            .code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        validate_gradient(&WeightGradient {
            from: [0.0, 0.0, 0.0],
            to: [0.0, 0.0, 0.0],
            start_weight: 0.0,
            end_weight: 1.0,
            mode: GradientMode::Linear,
        })
        .unwrap_err()
        .code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        validate_gradient(&WeightGradient {
            from: [f64::NAN, 0.0, 0.0],
            to: [1.0, 0.0, 0.0],
            start_weight: 0.0,
            end_weight: 1.0,
            mode: GradientMode::Linear,
        })
        .unwrap_err()
        .code,
        Code::PaintInvalidValue
    );
    assert_eq!(
        validate_gradient(&WeightGradient {
            from: [0.0, 0.0, 0.0],
            to: [f64::INFINITY, 0.0, 0.0],
            start_weight: 0.0,
            end_weight: 1.0,
            mode: GradientMode::Linear,
        })
        .unwrap_err()
        .code,
        Code::PaintInvalidValue
    );
}

#[test]
fn raster_bleed_and_untouched_pixels() {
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
    // Map only the center quarter [0.25, 0.75]^2 so bleed expands into the border.
    let mut uvs = vec![[0.0; 2]; mesh.places(Domain::Corner)];
    let quad_uvs = [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]];
    for (c, uv) in mesh.face_corners(mesh.face("f0").unwrap()).zip(quad_uvs) {
        uvs[c.index()] = uv;
    }
    let mut buf = vec![0_u8; 16 * 16 * 4];
    for chunk in buf.chunks_exact_mut(4) {
        chunk.copy_from_slice(&[10, 20, 30, 255]);
    }
    let stats = raster::paint_texture_rgba8(
        &mesh,
        &uvs,
        16,
        16,
        &mut buf,
        Some([1.0, 0.0, 0.0, 1.0]),
        BlendMode::Mix,
        1.0,
        &[],
        2,
    );
    assert!(stats.pixels_modified > 64);
    assert!(stats.bleed_pixels > 0);
    // Corner pixel (0,0) is outside bleed=2 and must stay byte-identical.
    assert_eq!(&buf[0..4], &[10, 20, 30, 255]);
    // Center pixel (8,8) must be red.
    let mid = (8 * 16 + 8) * 4;
    assert_eq!(&buf[mid..mid + 4], &[255, 0, 0, 255]);
    let lin = srgb_u8_to_linear_rgba([255, 0, 0, 255]);
    assert!((lin[0] - 1.0).abs() < 1e-12);
}

#[test]
fn paint_operations_support_vertex_and_edge_selectors_and_gradients() {
    let mut reg = Registry::new();
    crate::operations::register(&mut reg).unwrap();
    let mut scene = Scene::default();
    let run = |reg: &Registry, scene: &mut Scene, op: &str, input: serde_json::Value| {
        let out = reg
            .call(
                op,
                input,
                Some(formora_core::operation::Project::of(scene)),
                Default::default(),
            )
            .unwrap();
        if let Some(s) = out.scene {
            *scene = s;
        }
        out.result
    };
    run(
        &reg,
        &mut scene,
        "mesh.create",
        json!({
            "mesh": "q",
            "positions": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]],
            "faces": [[0, 1, 2, 3]]
        }),
    );

    // Vertex selector on vertex_color.
    let res = run(
        &reg,
        &mut scene,
        "paint.vertex_color",
        json!({
            "mesh": "q",
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "color": [0.5, 0.5, 0.5, 1.0]
        }),
    );
    assert_eq!(res["corners_modified"], 1);

    // Edge selector on vertex_color.
    let res = run(
        &reg,
        &mut scene,
        "paint.vertex_color",
        json!({
            "mesh": "q",
            "select": {"domain": "edge", "where": {"ids": ["e0"]}},
            "color": [1.0, 0.0, 0.0, 1.0]
        }),
    );
    assert_eq!(res["corners_modified"], 1);

    // Weight gradient + fill + strokes + face/edge selectors + subset groups normalize.
    run(
        &reg,
        &mut scene,
        "paint.weight",
        json!({
            "mesh": "q",
            "group": "grad",
            "weight": 0.1,
            "gradient": {"from": [0, 0, 0], "to": [1, 0, 0], "start_weight": 0.0, "end_weight": 1.0, "mode": "linear"},
            "strokes": [{"points": [[0, 0, 0]], "radius": 0.5, "weight": 0.9, "falloff": "linear"}]
        }),
    );
    run(
        &reg,
        &mut scene,
        "paint.weight",
        json!({
            "mesh": "q",
            "group": "edge_grp",
            "select": {"domain": "edge", "where": {"ids": ["e0"]}},
            "weight": 0.5
        }),
    );
    run(
        &reg,
        &mut scene,
        "paint.weight",
        json!({
            "mesh": "q",
            "group": "face_grp",
            "select": {"domain": "face", "where": {"ids": ["f0"]}},
            "weight": 0.5
        }),
    );
    let norm = run(
        &reg,
        &mut scene,
        "paint.weight_normalize",
        json!({
            "mesh": "q",
            "groups": ["grad", "edge_grp", "nonexistent"],
            "select": {"domain": "vertex", "where": {"ids": ["v0"]}},
            "max_influences": 2
        }),
    );
    assert_eq!(norm["vertices_normalized"], 1);
    assert_eq!(norm["groups"], json!(["edge_grp", "grad"]));

    // Missing input combinations return paint.invalid_value.
    for (op, input) in [
        ("paint.vertex_color", json!({"mesh": "q"})),
        ("paint.weight", json!({"mesh": "q", "group": "g"})),
        (
            "paint.texture",
            json!({"mesh": "q", "image": "missing", "layer": "uv"}),
        ),
        (
            "paint.texture",
            json!({"mesh": "q", "image": "missing", "bleed": 100, "color": [1, 0, 0, 1]}),
        ),
    ] {
        let err = reg
            .call(
                op,
                input,
                Some(formora_core::operation::Project::of(&scene)),
                Default::default(),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::PaintInvalidValue, "{op}");
    }

    // Zero-strength strokes are skipped without error or mutation.
    let res = run(
        &reg,
        &mut scene,
        "paint.vertex_color",
        json!({
            "mesh": "q",
            "strokes": [{"points": [[0, 0, 0]], "radius": 1.0, "color": [1, 0, 0, 1], "strength": 0.0}]
        }),
    );
    assert_eq!(res["corners_modified"], 0);
    let res = run(
        &reg,
        &mut scene,
        "paint.weight",
        json!({
            "mesh": "q",
            "group": "grad",
            "strokes": [{"points": [[0, 0, 0]], "radius": 1.0, "weight": 1.0, "strength": 0.0}]
        }),
    );
    assert_eq!(res["vertices_modified"], 0);

    // Unknown vertex in weights map returns mesh.invalid_reference.
    let err = reg
        .call(
            "paint.weight",
            json!({"mesh": "q", "group": "grad", "weights": {"v999": 0.5}}),
            Some(formora_core::operation::Project::of(&scene)),
            Default::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::MeshInvalidReference);

    // Wrong layer domain/type for vertex_color returns mesh.attribute_mismatch.
    run(
        &reg,
        &mut scene,
        "mesh.attribute_set",
        json!({"mesh": "q", "name": "not_color", "domain": "face", "type": "bool", "values": {}}),
    );
    let err = reg
        .call(
            "paint.vertex_color",
            json!({"mesh": "q", "layer": "not_color", "color": [1, 0, 0, 1]}),
            Some(formora_core::operation::Project::of(&scene)),
            Default::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::MeshAttributeMismatch);
}

#[test]
fn paint_operations_validation_error_and_zero_strength_branches() {
    let mut reg = Registry::new();
    crate::operations::register(&mut reg).unwrap();
    let mut scene = Scene::default();
    let run_ok = |reg: &Registry, scene: &mut Scene, op: &str, input: serde_json::Value| {
        let out = reg
            .call(
                op,
                input,
                Some(formora_core::operation::Project::of(scene)),
                Default::default(),
            )
            .unwrap();
        if let Some(s) = out.scene {
            *scene = s;
        }
        out.result
    };
    let run_err = |reg: &Registry, scene: &Scene, op: &str, input: serde_json::Value| {
        reg.call(
            op,
            input,
            Some(formora_core::operation::Project::of(scene)),
            Default::default(),
        )
        .unwrap_err()
        .code
    };

    run_ok(
        &reg,
        &mut scene,
        "mesh.primitive_plane",
        json!({"mesh": "pl", "size": [1, 1]}),
    );
    run_ok(
        &reg,
        &mut scene,
        "paint.image_create",
        json!({"image": "tex", "width": 8, "height": 8}),
    );

    // Zero-strength fills, gradients, and weight maps are no-ops.
    assert_eq!(
        run_ok(
            &reg,
            &mut scene,
            "paint.vertex_color",
            json!({"mesh": "pl", "color": [1, 0, 0, 1], "strength": 0.0})
        )["corners_modified"],
        0
    );
    assert_eq!(
        run_ok(
            &reg,
            &mut scene,
            "paint.weight",
            json!({
                "mesh": "pl",
                "group": "g0",
                "weight": 0.5,
                "gradient": {"from": [0, 0, 0], "to": [1, 0, 0]},
                "weights": {"v0": 0.8},
                "strength": 0.0
            })
        )["vertices_modified"],
        0
    );

    // Missing mesh across vertex_color, weight, weight_normalize, texture.
    for (op, input) in [
        (
            "paint.vertex_color",
            json!({"mesh": "nope", "color": [1, 0, 0, 1]}),
        ),
        (
            "paint.weight",
            json!({"mesh": "nope", "group": "g", "weight": 0.5}),
        ),
        ("paint.weight_normalize", json!({"mesh": "nope"})),
        (
            "paint.texture",
            json!({"mesh": "nope", "image": "tex", "color": [1, 0, 0, 1]}),
        ),
    ] {
        assert_eq!(run_err(&reg, &scene, op, input), Code::MeshNotFound, "{op}");
    }

    // Invalid selectors across vertex_color, weight, weight_normalize.
    let bad_sel = json!({"domain": "face", "where": {"unknown": true}});
    for (op, input) in [
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "select": bad_sel, "color": [1, 0, 0, 1]}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "select": bad_sel, "weight": 0.5}),
        ),
        (
            "paint.weight_normalize",
            json!({"mesh": "pl", "select": bad_sel}),
        ),
    ] {
        assert_eq!(
            run_err(&reg, &scene, op, input),
            Code::MeshInvalidSelector,
            "{op}"
        );
    }

    // Invalid values through every paint operation validator.
    let bad_color_stroke = json!([{"points": [], "radius": 1.0, "color": [1, 0, 0, 1]}]);
    let bad_color_stroke_r =
        json!([{"points": [[0, 0, 0]], "radius": -1.0, "color": [1, 0, 0, 1]}]);
    let bad_color_stroke_c = json!([{"points": [[0, 0, 0]], "radius": 1.0, "color": [2, 0, 0, 1]}]);
    let bad_color_stroke_s =
        json!([{"points": [[0, 0, 0]], "radius": 1.0, "color": [1, 0, 0, 1], "strength": 2.0}]);
    let bad_weight_stroke_p = json!([{"points": [], "radius": 1.0, "weight": 0.5}]);
    let bad_weight_stroke_r = json!([{"points": [[0, 0, 0]], "radius": 0.0, "weight": 0.5}]);
    let bad_weight_stroke_w = json!([{"points": [[0, 0, 0]], "radius": 1.0, "weight": 1.5}]);
    let bad_weight_stroke_s =
        json!([{"points": [[0, 0, 0]], "radius": 1.0, "weight": 0.5, "strength": -0.5}]);
    for (op, input) in [
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "color": [2, 0, 0, 1]}),
        ),
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "color": [1, 0, 0, 1], "strength": 2.0}),
        ),
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "strokes": bad_color_stroke}),
        ),
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "strokes": bad_color_stroke_r}),
        ),
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "strokes": bad_color_stroke_c}),
        ),
        (
            "paint.vertex_color",
            json!({"mesh": "pl", "strokes": bad_color_stroke_s}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "weight": 0.5, "strength": 2.0}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "weights": {"v0": -1.0}}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "gradient": {"from": [0, 0, 0], "to": [1, 0, 0], "start_weight": -1.0}}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "gradient": {"from": [0, 0, 0], "to": [1, 0, 0], "end_weight": 2.0}}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "strokes": bad_weight_stroke_p}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "strokes": bad_weight_stroke_r}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "strokes": bad_weight_stroke_w}),
        ),
        (
            "paint.weight",
            json!({"mesh": "pl", "group": "g", "strokes": bad_weight_stroke_s}),
        ),
        (
            "paint.texture",
            json!({"mesh": "pl", "image": "tex", "color": [2, 0, 0, 1]}),
        ),
        (
            "paint.texture",
            json!({"mesh": "pl", "image": "tex", "color": [1, 0, 0, 1], "strength": 2.0}),
        ),
        (
            "paint.texture",
            json!({"mesh": "pl", "image": "tex", "strokes": bad_color_stroke}),
        ),
        (
            "paint.image_create",
            json!({"image": "c", "width": 4, "height": 4, "color": [2, 0, 0, 1]}),
        ),
    ] {
        assert_eq!(
            run_err(&reg, &scene, op, input),
            Code::PaintInvalidValue,
            "{op}"
        );
    }

    // Invalid IDs for weight group, weight_normalize groups, and image_create.
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.weight",
            json!({"mesh": "pl", "group": "bad id", "weight": 0.5})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.weight_normalize",
            json!({"mesh": "pl", "groups": ["bad id"]})
        ),
        Code::InputInvalid
    );
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.image_create",
            json!({"image": "bad id", "width": 4, "height": 4})
        ),
        Code::InputInvalid
    );

    // paint.image_create overwrite replaces existing image cleanly.
    run_ok(
        &reg,
        &mut scene,
        "paint.image_create",
        json!({"image": "tex", "width": 4, "height": 4, "overwrite": true}),
    );

    // External image_export missing image returns paint.image_not_found.
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.image_export",
            json!({"image": "missing", "output": "x.png"})
        ),
        Code::PaintImageNotFound
    );

    // Empty color layer name and mismatched weight layer hit add_layer / ensure_vertex_group errors.
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.vertex_color",
            json!({"mesh": "pl", "layer": "", "color": [1, 0, 0, 1]})
        ),
        Code::MeshInvalidValue
    );
    run_ok(
        &reg,
        &mut scene,
        "mesh.attribute_set",
        json!({"mesh": "pl", "name": "weight:badtype", "domain": "face", "type": "bool", "values": {}}),
    );
    assert_eq!(
        run_err(
            &reg,
            &scene,
            "paint.weight",
            json!({"mesh": "pl", "group": "badtype", "weight": 0.5})
        ),
        Code::MeshAttributeMismatch
    );
}

#[test]
fn review_397_raster_skips_non_finite_uvs() {
    let mesh = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[[0, 1, 2]],
    )
    .unwrap();
    for bad_uv in [[f64::NAN, 0.5], [0.5, f64::INFINITY]] {
        let mut uvs = vec![[0.0; 2]; mesh.places(Domain::Corner)];
        let tri_uvs = [bad_uv, [1.0, 0.0], [0.0, 1.0]];
        for (c, uv) in mesh.face_corners(mesh.face("f0").unwrap()).zip(tri_uvs) {
            uvs[c.index()] = uv;
        }
        let mut buf = vec![42_u8; 8 * 8 * 4];
        let stats = raster::paint_texture_rgba8(
            &mesh,
            &uvs,
            8,
            8,
            &mut buf,
            Some([1.0, 0.0, 0.0, 1.0]),
            BlendMode::Mix,
            1.0,
            &[],
            0,
        );
        assert_eq!(stats.pixels_modified, 0, "bad_uv={bad_uv:?}");
        assert!(buf.iter().all(|&b| b == 42));
    }
}

#[test]
fn dotted_bone_group_names_work_in_weight_and_normalize() {
    let mut reg = Registry::new();
    crate::operations::register(&mut reg).unwrap();
    let mut s = Scene::default();
    let m = Mesh::from_faces(
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &[[0_u32, 1, 2]],
    )
    .unwrap();
    s.mesh_assets
        .insert("body".into(), MeshHandle::from_topology(m, None));
    let done = reg
        .run(
            "paint.weight",
            json!({"mesh": "body", "group": "foot.L", "weight": 0.6}),
            Some(formora_core::operation::Project::of(&s)),
        )
        .unwrap();
    s = done.scene.unwrap();
    let done = reg
        .run(
            "paint.weight",
            json!({"mesh": "body", "group": "foot.R", "weight": 0.4}),
            Some(formora_core::operation::Project::of(&s)),
        )
        .unwrap();
    s = done.scene.unwrap();
    let done = reg
        .run(
            "paint.weight_normalize",
            json!({"mesh": "body", "groups": ["foot.L", "foot.R"], "max_influences": 4}),
            Some(formora_core::operation::Project::of(&s)),
        )
        .unwrap();
    assert_eq!(done.result["vertices_normalized"], 3);
}
