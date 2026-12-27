//! Registered terrain operations: `terrain.create`, `terrain.sculpt`, `terrain.paint`,
//! `terrain.erode`, and `terrain.sample`.
use crate::erosion::{self, HydraulicParams};
use crate::grid::{
    self, HeightmapImage, brush_falloff, encode_tile, extract_tile_f32_from_f64, invalid,
    load_composite_grid, normal_and_slope, plan_layout, read_tile_or_zero, read_tile_required,
    sample_bilinear_scalar, sample_bilinear_tile, sample_world_surface, sum_height_layers_tile,
    world_to_tile_local,
};
use crate::noise::{DEFAULT_FREQUENCY, DEFAULT_OCTAVES, MAX_OCTAVES, fbm_2d};
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::project::AssetId;
use formora_core::terrain::{
    BASE_LAYER, DEFAULT_SPACING_M, DEFAULT_TILE_SAMPLES, HeightLayer, MAX_HYDRAULIC_DROPLETS,
    MAX_THERMAL_ITERATIONS, MaterialLayer, TerrainData, check_id, tile_key,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

/// Registers all `terrain.*` operations with `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let base_land = || {
        (
            "terrain.create",
            json!({
                "id": "land",
                "size_m": 256.0,
                "spacing_m": 2.0,
                "tile_samples": 65,
                "noise": "fbm",
                "amplitude_m": 60.0,
                "seed": 7
            }),
        )
    };
    for op in [
        Operation::edit(
            "terrain.create",
            "Create a tiled heightfield terrain from fBm noise or a grayscale PNG",
            create_op,
        )
        .example(json!({
            "id": "land",
            "size_m": 256.0,
            "spacing_m": 2.0,
            "tile_samples": 65,
            "noise": "fbm",
            "amplitude_m": 60.0,
            "seed": 7
        })),
        Operation::edit(
            "terrain.sculpt",
            "Modify one additive height layer with a raise, lower, smooth, or flatten brush",
            sculpt_op,
        )
        .example_after(
            [base_land()],
            json!({
                "terrain": "land",
                "layer": "edits",
                "mode": "raise",
                "center": [0.0, 0.0],
                "radius_m": 30.0,
                "amount_m": 5.0
            }),
        ),
        Operation::edit(
            "terrain.paint",
            "Paint normalized material weight layers by slope/height rule or circular brush",
            paint_op,
        )
        .example_after(
            [base_land()],
            json!({
                "terrain": "land",
                "layer": "rock",
                "rule": {"slope_min_degrees": 25.0}
            }),
        ),
        Operation::edit(
            "terrain.erode",
            "Run deterministic closed-boundary thermal or hydraulic erosion into a layer",
            erode_op,
        )
        .example_after(
            [base_land()],
            json!({
                "terrain": "land",
                "kind": "thermal",
                "iterations": 20,
                "talus_degrees": 35.0,
                "seed": 7
            }),
        ),
        Operation::query(
            "terrain.sample",
            "Bilinearly sample terrain height, normal, slope, and material weights",
            sample_op,
        )
        .example_after(
            [base_land()],
            json!({
                "terrain": "land",
                "points": [[0.0, 0.0], [10.0, 5.0]]
            }),
        ),
    ] {
        registry.add(op)?;
    }
    crate::pcg::operations::register(registry)?;
    crate::sky::register(registry)?;
    crate::streaming::operations::register(registry)?;
    register_water_road_building(registry)?;
    Ok(())
}

// ---- water, road, and building operations (#187) ----

fn register_water_road_building(
    registry: &mut Registry,
) -> std::result::Result<(), RegistrationError> {
    let base_land = || {
        (
            "terrain.create",
            json!({
                "id": "land",
                "size_m": 256.0,
                "spacing_m": 2.0,
                "tile_samples": 65,
                "noise": "fbm",
                "amplitude_m": 20.0,
                "seed": 7
            }),
        )
    };
    let base_sea = || {
        (
            "water.create",
            json!({
                "id": "sea",
                "kind": "ocean",
                "level_m": 0.0,
                "waves": [{"length_m": 100.0, "amplitude_m": 1.0, "direction_degrees": 0.0}]
            }),
        )
    };
    let base_road = || {
        (
            "road.create",
            json!({
                "id": "main",
                "terrain": "land",
                "points": [[0.0, 0.0], [100.0, 0.0]],
                "width_m": 8.0
            }),
        )
    };
    for op in [
        Operation::edit(
            "water.create",
            "Create an ocean, lake, or river water body with optional Gerstner waves",
            water_create_op,
        )
        .example(json!({
            "id": "sea",
            "kind": "ocean",
            "level_m": 0.0,
            "waves": [{"length_m": 100.0, "amplitude_m": 1.0, "direction_degrees": 0.0}]
        })),
        Operation::query(
            "water.sample",
            "Sample water surface height and upward unit normal at world (x, y) points and time",
            water_sample_op,
        )
        .example_after(
            [base_sea()],
            json!({
                "water": "sea",
                "points": [[0.0, 0.0]],
                "time_s": 2.0
            }),
        ),
        Operation::edit(
            "road.create",
            "Create a Catmull-Rom road ribbon mesh, level a dedicated terrain layer, and add a PCG exclusion corridor",
            road_create_op,
        )
        .example_after(
            [base_land()],
            json!({
                "id": "main",
                "terrain": "land",
                "points": [[0.0, 0.0], [100.0, 0.0]],
                "width_m": 8.0
            }),
        ),
        Operation::edit(
            "road.remove",
            "Remove a road, its mesh entity, its exclusion corridor, and its terrain leveling layer",
            road_remove_op,
        )
        .example_after([base_land(), base_road()], json!({"id": "main"})),
        Operation::edit(
            "building.create",
            "Generate a watertight closed manifold building mesh from a 2D footprint",
            building_create_op,
        )
        .example(json!({
            "id": "b1",
            "footprint": [[0.0, 0.0], [10.0, 0.0], [10.0, 8.0], [0.0, 8.0]],
            "floors": 3,
            "floor_height_m": 3.0,
            "roof": "flat",
            "seed": 7
        })),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

fn default_road_width() -> f64 {
    formora_core::water_road::DEFAULT_ROAD_WIDTH_M
}

fn default_road_falloff() -> f64 {
    formora_core::water_road::DEFAULT_ROAD_FALLOFF_M
}

fn default_wall_thickness() -> f64 {
    0.25
}

fn insert_mesh_entity(
    scene: &mut formora_core::scene::Scene,
    id: &str,
    mesh: formora_core::mesh::topology::Mesh,
) {
    let handle = formora_core::mesh::MeshHandle::from_topology(mesh, None);
    scene.mesh_assets.insert(id.to_owned(), handle);
    scene.entities.insert(
        id.to_owned(),
        formora_core::scene::Entity {
            name: id.to_owned(),
            parent: None,
            transform: formora_core::scene::Transform::default(),
            content: formora_core::scene::EntityKind::Mesh {
                geometry: formora_core::scene::Geometry::Asset { id: id.to_owned() },
                material: None,
            },
        },
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WaterCreateInput {
    /// Water body ID (1 to 128 characters from A-Z, a-z, 0-9, _ or -).
    id: String,
    /// Water body kind (`ocean`, `lake`, or `river`).
    kind: formora_core::water_road::WaterKind,
    /// Base elevation in meters for `ocean` and `lake`. Defaults to 0.0.
    #[serde(default)]
    level_m: f64,
    /// Optional surface bounds `[min_x, min_y, max_x, max_y]` in meters for `ocean` and `lake`.
    bounds: Option<[f64; 4]>,
    /// Downstream control points `[[x, y, z], ...]` for `river` water bodies.
    points: Option<Vec<[f64; 3]>>,
    /// River ribbon width in meters (default 10.0).
    width_m: Option<f64>,
    /// Optional Gerstner wave spectrum (at most 32 waves).
    #[serde(default)]
    waves: Vec<formora_core::water_road::WaveDoc>,
}

#[derive(Serialize, JsonSchema)]
struct WaterCreateOutput {
    id: String,
    kind: formora_core::water_road::WaterKind,
    level_m: f64,
    wave_count: usize,
    dominant_period_s: Option<f64>,
    centerline_length_m: Option<f64>,
    vertex_count: usize,
    face_count: usize,
}

fn water_create_op(cx: &mut EditContext, input: WaterCreateInput) -> Result<WaterCreateOutput> {
    use formora_core::mesh::topology::Domain;
    use formora_core::water_road::{WaterBodyDoc, WaterKind, check_water_id};

    check_water_id("/id", &input.id)?;
    if !input.level_m.is_finite() {
        return Err(Error::new(
            Code::WaterInvalidParameter,
            "/level_m",
            "level_m must be finite",
        ));
    }
    if cx.scene().waters.contains_key(&input.id)
        || cx.scene().entities.contains_key(&input.id)
        || cx.scene().mesh_assets.contains_key(&input.id)
    {
        return Err(Error::new(
            Code::WaterInvalidParameter,
            "/id",
            format!("water body or entity {:?} already exists", input.id),
        ));
    }

    let compiled_waves = crate::water::compile_waves(&input.waves)?;
    let dom_period = crate::water::dominant_period_s(&compiled_waves);

    let (mesh, doc, centerline_length_m) = match input.kind {
        WaterKind::Ocean | WaterKind::Lake => {
            let bounds = if let Some(b) = input.bounds {
                if !b.iter().all(|v| v.is_finite()) || b[0] >= b[2] || b[1] >= b[3] {
                    return Err(Error::new(
                        Code::WaterInvalidParameter,
                        "/bounds",
                        "bounds must be finite [min_x, min_y, max_x, max_y] with min < max",
                    ));
                }
                b
            } else if !cx.scene().terrains.is_empty() {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for t in cx.scene().terrains.values() {
                    let [bx0, bx1, by0, by1] = t.bounds();
                    min_x = min_x.min(bx0);
                    max_x = max_x.max(bx1);
                    min_y = min_y.min(by0);
                    max_y = max_y.max(by1);
                }
                [min_x, min_y, max_x, max_y]
            } else if input.kind == WaterKind::Ocean {
                [-2048.0, -2048.0, 2048.0, 2048.0]
            } else {
                [-50.0, -50.0, 50.0, 50.0]
            };
            let mesh = crate::water::build_sheet_mesh(bounds, input.level_m, &compiled_waves)?;
            let doc = WaterBodyDoc {
                kind: input.kind,
                level_m: input.level_m,
                bounds: Some(bounds),
                points: Vec::new(),
                width_m: None,
                waves: input.waves,
            };
            (mesh, doc, None)
        }
        WaterKind::River => {
            let pts = input.points.ok_or_else(|| {
                Error::new(
                    Code::WaterInvalidParameter,
                    "/points",
                    "river water bodies require at least 2 control points",
                )
            })?;
            let centerline = crate::water::sample_river_centerline(&pts)?;
            let (mesh, len) = crate::water::build_river_mesh(&centerline, input.width_m)?;
            let width = input
                .width_m
                .unwrap_or(formora_core::water_road::DEFAULT_RIVER_WIDTH_M);
            let doc = WaterBodyDoc {
                kind: input.kind,
                level_m: pts[0][2],
                bounds: None,
                points: pts,
                width_m: Some(width),
                waves: input.waves,
            };
            (mesh, doc, Some(len))
        }
    };

    let vertex_count = mesh.count(Domain::Vertex);
    let face_count = mesh.count(Domain::Face);
    let wave_count = doc.waves.len();
    let level_m = doc.level_m;

    let scene = cx.scene_mut();
    scene.waters.insert(input.id.clone(), doc);
    insert_mesh_entity(scene, &input.id, mesh);

    Ok(WaterCreateOutput {
        id: input.id,
        kind: input.kind,
        level_m,
        wave_count,
        dominant_period_s: dom_period,
        centerline_length_m,
        vertex_count,
        face_count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WaterSampleInput {
    /// Water body ID to sample.
    water: String,
    /// World `(x, y)` query points in meters.
    points: Vec<[f64; 2]>,
    /// Evaluation time in seconds. Defaults to 0.0.
    #[serde(default)]
    time_s: f64,
}

#[derive(Serialize, JsonSchema)]
struct WaterSampleItem {
    point: [f64; 2],
    height_m: f64,
    normal: [f64; 3],
}

#[derive(Serialize, JsonSchema)]
struct WaterSampleOutput {
    water: String,
    time_s: f64,
    samples: Vec<WaterSampleItem>,
}

fn water_sample_op(cx: &mut QueryContext, input: WaterSampleInput) -> Result<WaterSampleOutput> {
    use formora_core::water_road::WaterKind;

    if !input.time_s.is_finite() {
        return Err(Error::new(
            Code::WaterInvalidParameter,
            "/time_s",
            "time_s must be finite",
        ));
    }
    let body = cx
        .scene()?
        .waters
        .get(&input.water)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                Code::WaterNotFound,
                "/water",
                format!("water body {:?} does not exist", input.water),
            )
            .hint("create a water body first with water.create")
        })?;

    let compiled = crate::water::compile_waves(&body.waves)?;
    let mut samples = Vec::with_capacity(input.points.len());
    for (i, pt) in input.points.into_iter().enumerate() {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return Err(Error::new(
                Code::WaterInvalidParameter,
                format!("/points/{i}"),
                "sample point coordinates must be finite",
            ));
        }
        let (height_m, normal) = match body.kind {
            WaterKind::Ocean | WaterKind::Lake => {
                crate::water::sample_gerstner(body.level_m, &compiled, pt[0], pt[1], input.time_s)
            }
            WaterKind::River => crate::water::sample_river_point(&body.points, pt[0], pt[1])?,
        };
        samples.push(WaterSampleItem {
            point: pt,
            height_m,
            normal,
        });
    }

    Ok(WaterSampleOutput {
        water: input.water,
        time_s: input.time_s,
        samples,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RoadCreateInput {
    /// Road ID (1 to 123 characters from A-Z, a-z, 0-9, _ or -).
    id: String,
    /// Target terrain ID to level along the road corridor.
    terrain: String,
    /// Control points: `[[x, y], ...]` (samples terrain height) or `[[x, y, z], ...]`.
    points: Vec<Vec<f64>>,
    /// Full road deck width in meters. Defaults to 8.0.
    #[serde(default = "default_road_width")]
    width_m: f64,
    /// Side-slope blend width in meters outside the road deck. Defaults to 4.0.
    #[serde(default = "default_road_falloff")]
    falloff_m: f64,
}

#[derive(Serialize, JsonSchema)]
struct RoadCreateOutput {
    id: String,
    terrain: String,
    height_layer: String,
    exclusion_shape: String,
    width_m: f64,
    falloff_m: f64,
    centerline_length_m: f64,
    projected_area_m2: f64,
    tiles_changed: usize,
    deck_check_points: Vec<[f64; 3]>,
}

fn road_create_op(cx: &mut EditContext, input: RoadCreateInput) -> Result<RoadCreateOutput> {
    use formora_core::pcg::ExclusionShapeDoc;
    use formora_core::water_road::{RoadDoc, check_road_id, road_exclusion_id, road_layer_name};

    check_road_id("/id", &input.id)?;
    if !input.width_m.is_finite() || input.width_m <= 0.0 {
        return Err(Error::new(
            Code::RoadInvalidParameter,
            "/width_m",
            "width_m must be finite and positive",
        ));
    }
    if !input.falloff_m.is_finite() || input.falloff_m < 0.0 {
        return Err(Error::new(
            Code::RoadInvalidParameter,
            "/falloff_m",
            "falloff_m must be finite and non-negative",
        ));
    }
    if input.points.len() < 2 {
        return Err(Error::new(
            Code::RoadInvalidParameter,
            "/points",
            "road requires at least 2 control points",
        ));
    }
    if cx.scene().roads.contains_key(&input.id)
        || cx.scene().entities.contains_key(&input.id)
        || cx.scene().mesh_assets.contains_key(&input.id)
    {
        return Err(Error::new(
            Code::RoadInvalidParameter,
            "/id",
            format!("road or entity {:?} already exists", input.id),
        ));
    }

    let mut terrain = cx
        .scene()
        .terrains
        .get(&input.terrain)
        .cloned()
        .ok_or_else(|| terrain_not_found(&input.terrain))?;

    let layer_name = road_layer_name(&input.id);
    let excl_id = road_exclusion_id(&input.id);
    let n_tile = terrain.samples_per_tile();

    // Resolve 2D points against current composite terrain height (ignoring any layer with our name).
    let mut ctrl_pts = Vec::with_capacity(input.points.len());
    for (i, raw) in input.points.iter().enumerate() {
        match raw.len() {
            2 => {
                let x = raw[0];
                let y = raw[1];
                if !x.is_finite() || !y.is_finite() {
                    return Err(Error::new(
                        Code::RoadInvalidParameter,
                        format!("/points/{i}"),
                        "control point coordinates must be finite",
                    ));
                }
                let Some((tx, ty, lx, ly)) = world_to_tile_local(&terrain, x, y) else {
                    return Err(Error::new(
                        Code::RoadInvalidParameter,
                        format!("/points/{i}"),
                        format!("road control point [{x}, {y}] is outside terrain bounds"),
                    ));
                };
                let key = tile_key(tx, ty);
                let tile = read_tile_required(&terrain.composite_tiles, &key, n_tile, &|id| {
                    load_layer_bytes(cx, id)
                })?;
                let (z, _, _) =
                    sample_bilinear_tile(&tile, terrain.tile_samples, terrain.spacing_m, lx, ly);
                ctrl_pts.push([x, y, z]);
            }
            3 => {
                if !raw.iter().all(|v| v.is_finite()) {
                    return Err(Error::new(
                        Code::RoadInvalidParameter,
                        format!("/points/{i}"),
                        "control point coordinates must be finite",
                    ));
                }
                ctrl_pts.push([raw[0], raw[1], raw[2]]);
            }
            _ => {
                return Err(Error::new(
                    Code::RoadInvalidParameter,
                    format!("/points/{i}"),
                    "each control point must have 2 ([x, y]) or 3 ([x, y, z]) numbers",
                ));
            }
        }
    }

    let target_step = terrain.spacing_m.min(4.0);
    let centerline = crate::road::sample_catmull_rom(&ctrl_pts, target_step)?;
    let (ribbon_mesh, centerline_length_m, projected_area_m2) =
        crate::road::build_ribbon_mesh(&centerline, input.width_m)?;

    let layer_tiles = crate::road::compute_road_layer_tiles(
        &terrain,
        &layer_name,
        &centerline,
        input.width_m,
        input.falloff_m,
        &|id| load_layer_bytes(cx, id),
    )?;

    let layer_idx = ensure_height_layer_index(&mut terrain, &layer_name);
    let mut tiles_changed = 0_usize;
    for (key, buf) in layer_tiles {
        let asset_id = cx.add_asset(encode_tile(&buf))?.to_string();
        let prev = terrain.height_layers[layer_idx]
            .tiles
            .insert(key.clone(), asset_id.clone());
        if prev.as_deref() != Some(asset_id.as_str()) {
            let comp = sum_height_layers_tile(&terrain, &key, &|id| load_layer_bytes(cx, id))?;
            let comp_asset = cx.add_asset(encode_tile(&comp))?.to_string();
            terrain.composite_tiles.insert(key, comp_asset);
            tiles_changed += 1;
        }
    }

    let (min_h, max_h) = grid::compute_height_range(&terrain, &|id| load_layer_bytes(cx, id))?;
    terrain.min_height_m = min_h;
    terrain.max_height_m = max_h;

    let raw_xy: Vec<[f64; 2]> = centerline.iter().map(|p| [p[0], p[1]]).collect();
    let excl_pts = crate::road::simplify_polyline_2d(&raw_xy, 0.05);
    let excl_half_w = input.width_m * 0.5 + input.falloff_m;
    let excl_shape = ExclusionShapeDoc::Corridor {
        points: excl_pts,
        half_width_m: excl_half_w,
    };

    // Collect representative deck check points (centerline + near-edge) inside terrain bounds.
    let mut deck_check_points = Vec::new();
    let half_w = input.width_m * 0.5;
    let sample_count = 5_usize.min(centerline.len());
    for s in 0..sample_count {
        let idx = if sample_count == 1 {
            0
        } else {
            s * (centerline.len() - 1) / (sample_count - 1)
        };
        let p = centerline[idx];
        let next = centerline[(idx + 1).min(centerline.len() - 1)];
        let prev = centerline[idx.saturating_sub(1)];
        let tx = next[0] - prev[0];
        let ty = next[1] - prev[1];
        let tlen = libm::hypot(tx, ty).max(1e-12);
        let nx = -ty / tlen;
        let ny = tx / tlen;
        let edge_off = (half_w - 0.1).max(0.0);
        for off in [-edge_off, 0.0, edge_off] {
            let qx = p[0] + nx * off;
            let qy = p[1] + ny * off;
            if world_to_tile_local(&terrain, qx, qy).is_some() {
                deck_check_points.push([qx, qy, p[2]]);
            }
        }
    }

    let doc = RoadDoc {
        terrain: input.terrain.clone(),
        height_layer: layer_name.clone(),
        exclusion_shape: excl_id.clone(),
        control_points: ctrl_pts,
        width_m: input.width_m,
        falloff_m: input.falloff_m,
        centerline_length_m,
        projected_area_m2,
    };

    let scene = cx.scene_mut();
    scene.terrains.insert(input.terrain.clone(), terrain);
    scene.exclusion_shapes.insert(excl_id.clone(), excl_shape);
    scene.roads.insert(input.id.clone(), doc);
    insert_mesh_entity(scene, &input.id, ribbon_mesh);

    Ok(RoadCreateOutput {
        id: input.id,
        terrain: input.terrain,
        height_layer: layer_name,
        exclusion_shape: excl_id,
        width_m: input.width_m,
        falloff_m: input.falloff_m,
        centerline_length_m,
        projected_area_m2,
        tiles_changed,
        deck_check_points,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RoadRemoveInput {
    /// Road ID to remove.
    id: String,
}

#[derive(Serialize, JsonSchema)]
struct RoadRemoveOutput {
    id: String,
    terrain: String,
    tiles_restored: usize,
}

fn road_remove_op(cx: &mut EditContext, input: RoadRemoveInput) -> Result<RoadRemoveOutput> {
    let road = cx.scene().roads.get(&input.id).cloned().ok_or_else(|| {
        Error::new(
            Code::RoadNotFound,
            "/id",
            format!("road {:?} does not exist", input.id),
        )
        .hint("create a road first with road.create")
    })?;

    let mut tiles_restored = 0_usize;
    if let Some(mut terrain) = cx.scene().terrains.get(&road.terrain).cloned() {
        let removed_keys: Vec<String> = terrain
            .height_layers
            .iter()
            .find(|l| l.name == road.height_layer)
            .map(|l| l.tiles.keys().cloned().collect())
            .unwrap_or_default();
        terrain
            .height_layers
            .retain(|l| l.name != road.height_layer);
        for key in removed_keys {
            let comp = sum_height_layers_tile(&terrain, &key, &|id| load_layer_bytes(cx, id))?;
            let comp_asset = cx.add_asset(encode_tile(&comp))?.to_string();
            terrain.composite_tiles.insert(key, comp_asset);
            tiles_restored += 1;
        }
        let (min_h, max_h) = grid::compute_height_range(&terrain, &|id| load_layer_bytes(cx, id))?;
        terrain.min_height_m = min_h;
        terrain.max_height_m = max_h;
        cx.scene_mut()
            .terrains
            .insert(road.terrain.clone(), terrain);
    }

    let scene = cx.scene_mut();
    scene.roads.remove(&input.id);
    scene.exclusion_shapes.remove(&road.exclusion_shape);
    scene.entities.remove(&input.id);
    scene.mesh_assets.remove(&input.id);

    Ok(RoadRemoveOutput {
        id: input.id,
        terrain: road.terrain,
        tiles_restored,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BuildingCreateInput {
    /// Building entity and mesh asset ID.
    id: String,
    /// Closed 2D footprint polygon `[[x, y], ...]` in meters.
    footprint: Vec<[f64; 2]>,
    /// Number of floors (`1..=200`).
    floors: u32,
    /// Height per floor in meters (`> 0`).
    floor_height_m: f64,
    /// Optional base elevation in meters (sampled from `terrain` when omitted and `terrain` is given, else 0.0).
    base_z: Option<f64>,
    /// Optional terrain ID for automatic base elevation sampling.
    terrain: Option<String>,
    /// Roof style (`flat` or `gable`). Defaults to `flat`.
    #[serde(default)]
    roof: crate::building::RoofKind,
    /// Optional gable ridge rise above top floor in meters.
    ridge_height_m: Option<f64>,
    /// Recess wall thickness in meters for optional openings. Defaults to 0.25.
    #[serde(default = "default_wall_thickness")]
    wall_thickness_m: f64,
    /// Optional modular door/window opening bays. When omitted, builds a closed shell with no openings.
    openings: Option<crate::building::OpeningsSpec>,
    /// Explicit deterministic seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
}

#[derive(Serialize, JsonSchema)]
struct BuildingCreateOutput {
    id: String,
    base_z: f64,
    floors: u32,
    floor_height_m: f64,
    roof: crate::building::RoofKind,
    volume_m3: f64,
    euler_characteristic: i64,
    non_manifold_edges: usize,
    vertex_count: usize,
    edge_count: usize,
    face_count: usize,
}

fn building_create_op(
    cx: &mut EditContext,
    input: BuildingCreateInput,
) -> Result<BuildingCreateOutput> {
    formora_core::water_road::check_building_id("/id", &input.id)?;
    if cx.scene().entities.contains_key(&input.id) || cx.scene().mesh_assets.contains_key(&input.id)
    {
        return Err(Error::new(
            Code::BuildingInvalidParameter,
            "/id",
            format!("building entity or mesh {:?} already exists", input.id),
        ));
    }

    let base_z = if let Some(bz) = input.base_z {
        bz
    } else if let Some(ref tid) = input.terrain {
        let terrain = cx
            .scene()
            .terrains
            .get(tid)
            .cloned()
            .ok_or_else(|| terrain_not_found(tid))?;
        let n_tile = terrain.samples_per_tile();
        let mut min_z = f64::INFINITY;
        for pt in &input.footprint {
            if let Some((tx, ty, lx, ly)) = world_to_tile_local(&terrain, pt[0], pt[1]) {
                let key = tile_key(tx, ty);
                let tile = read_tile_required(&terrain.composite_tiles, &key, n_tile, &|id| {
                    load_layer_bytes(cx, id)
                })?;
                let (h, _, _) =
                    sample_bilinear_tile(&tile, terrain.tile_samples, terrain.spacing_m, lx, ly);
                if h < min_z {
                    min_z = h;
                }
            }
        }
        if min_z.is_finite() { min_z } else { 0.0 }
    } else {
        0.0
    };

    let built = crate::building::build_building(
        &input.footprint,
        input.floors,
        input.floor_height_m,
        base_z,
        input.roof,
        input.ridge_height_m,
        input.wall_thickness_m,
        input.openings.as_ref(),
        input.seed,
    )?;

    insert_mesh_entity(cx.scene_mut(), &input.id, built.mesh);

    Ok(BuildingCreateOutput {
        id: input.id,
        base_z,
        floors: input.floors,
        floor_height_m: input.floor_height_m,
        roof: input.roof,
        volume_m3: built.volume_m3,
        euler_characteristic: built.euler_characteristic,
        non_manifold_edges: built.non_manifold_edges,
        vertex_count: built.vertex_count,
        edge_count: built.edge_count,
        face_count: built.face_count,
    })
}

// ---- helpers ----

fn default_spacing() -> f64 {
    DEFAULT_SPACING_M
}

fn default_tile_samples() -> u32 {
    DEFAULT_TILE_SAMPLES
}

fn default_center() -> [f64; 2] {
    [0.0, 0.0]
}

fn default_edits_layer() -> String {
    "edits".into()
}

fn default_erosion_layer() -> String {
    "erosion".into()
}

fn default_one() -> f64 {
    1.0
}

/// Returns true if global grid index `g` lies on an interior seam shared by two adjacent tiles.
#[inline]
fn is_interior_seam(g: usize, tile_quads: usize, total_samples: usize) -> bool {
    g > 0 && g + 1 < total_samples && g % tile_quads == 0
}

/// Computes the inclusive tile range `[t_lo, t_hi]` covering global sample range `[g_lo, g_hi]`,
/// including the preceding neighbor tile when `g_lo` falls on an interior seam.
#[inline]
fn tile_range_for_samples(
    g_lo: usize,
    g_hi: usize,
    tile_quads: usize,
    tiles_per_side: u32,
    total_samples: usize,
) -> (u32, u32) {
    let max_t = (tiles_per_side - 1) as usize;
    let mut t_lo = (g_lo / tile_quads).min(max_t);
    if is_interior_seam(g_lo, tile_quads, total_samples) {
        t_lo = t_lo.saturating_sub(1);
    }
    let t_hi = (g_hi / tile_quads).min(max_t);
    (t_lo as u32, t_hi as u32)
}

fn terrain_not_found(id: &str) -> Error {
    Error::new(
        Code::TerrainNotFound,
        "/terrain",
        format!("terrain {id:?} does not exist"),
    )
    .hint("create a terrain first with terrain.create")
}

fn ensure_height_layer_index(terrain: &mut TerrainData, name: &str) -> usize {
    if let Some(idx) = terrain.height_layers.iter().position(|l| l.name == name) {
        idx
    } else {
        terrain.height_layers.push(HeightLayer {
            name: name.to_owned(),
            tiles: BTreeMap::new(),
        });
        terrain.height_layers.len() - 1
    }
}

fn load_layer_bytes(cx: &EditContext, id: &AssetId) -> Result<std::sync::Arc<[u8]>> {
    cx.asset(id)
}

// ---- terrain.create ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum NoiseKind {
    Fbm,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateInput {
    /// Terrain ID (1 to 128 characters from A-Z, a-z, 0-9, _ or -).
    id: String,
    /// Requested side length in meters (rounded up to full tile multiples).
    size_m: f64,
    /// Horizontal sample spacing in meters. Defaults to 2.0.
    #[serde(default = "default_spacing")]
    spacing_m: f64,
    /// Samples per tile side (`65`, `129`, or `257`). Defaults to 129.
    #[serde(default = "default_tile_samples")]
    tile_samples: u32,
    /// World `(x, y)` center in meters. Defaults to `[0.0, 0.0]`.
    #[serde(default = "default_center")]
    center: [f64; 2],
    /// Procedural noise generator (`"fbm"`). Mutually exclusive with `heightmap`.
    noise: Option<NoiseKind>,
    /// Amplitude in meters for fBm noise, or height scale alias for PNG heightmaps. Defaults to 100.0.
    amplitude_m: Option<f64>,
    /// Base frequency in cycles per meter for fBm noise. Defaults to 0.002.
    frequency: Option<f64>,
    /// Octave count for fBm noise (`1..=16`). Defaults to 6.
    octaves: Option<u32>,
    /// Explicit PRNG seed for noise generation. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Path to an 8-bit or 16-bit grayscale PNG heightmap. Mutually exclusive with `noise`.
    heightmap: Option<String>,
    /// Height scale in meters for PNG heightmaps (`offset + normalized * scale`). Defaults to 100.0.
    height_scale_m: Option<f64>,
    /// Minimum height offset in meters for PNG heightmaps. Defaults to 0.0.
    height_offset_m: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct CreateOutput {
    id: String,
    center: [f64; 2],
    size_m: f64,
    spacing_m: f64,
    tile_samples: u32,
    tiles_per_side: u32,
    total_samples: u32,
    tile_count: usize,
    min_height_m: f64,
    max_height_m: f64,
}

fn create_op(cx: &mut EditContext, input: CreateInput) -> Result<CreateOutput> {
    check_id("/id", &input.id)?;
    if cx.scene().terrains.contains_key(&input.id) {
        return Err(Error::new(
            Code::TerrainExists,
            "/id",
            format!("terrain {:?} already exists", input.id),
        ));
    }

    match (&input.noise, &input.heightmap) {
        (Some(_), Some(_)) => {
            return Err(invalid(
                "/heightmap",
                "specify either noise or heightmap, not both",
            ));
        }
        (None, None) => {
            return Err(invalid("", "specify either noise or heightmap"));
        }
        _ => {}
    }

    // Validate dimensions and enforce MAX_TOTAL_SAMPLES BEFORE any allocation.
    let layout = plan_layout(
        input.size_m,
        input.spacing_m,
        input.tile_samples,
        input.center,
    )?;

    let heightmap_img = if let Some(ref png_path) = input.heightmap {
        if input.amplitude_m.is_some() && input.height_scale_m.is_some() {
            return Err(invalid(
                "/height_scale_m",
                "specify either height_scale_m or amplitude_m, not both",
            ));
        }
        let scale = input.height_scale_m.or(input.amplitude_m).unwrap_or(100.0);
        let offset = input.height_offset_m.unwrap_or(0.0);
        if !scale.is_finite() || scale < 0.0 {
            return Err(invalid(
                "/height_scale_m",
                "height_scale_m must be finite and non-negative",
            ));
        }
        if !offset.is_finite() {
            return Err(invalid(
                "/height_offset_m",
                "height_offset_m must be finite",
            ));
        }
        Some((
            HeightmapImage::load_png(Path::new(png_path))?,
            scale,
            offset,
        ))
    } else {
        None
    };

    let noise_params = if input.noise.is_some() {
        let amp = input.amplitude_m.unwrap_or(100.0);
        let freq = input.frequency.unwrap_or(DEFAULT_FREQUENCY);
        let octaves = input.octaves.unwrap_or(DEFAULT_OCTAVES);
        if !amp.is_finite() || amp < 0.0 {
            return Err(invalid(
                "/amplitude_m",
                "amplitude_m must be finite and non-negative",
            ));
        }
        if !freq.is_finite() || freq <= 0.0 {
            return Err(invalid(
                "/frequency",
                "frequency must be finite and positive",
            ));
        }
        if octaves == 0 || octaves > MAX_OCTAVES {
            return Err(invalid(
                "/octaves",
                format!("octaves must be between 1 and {MAX_OCTAVES}"),
            ));
        }
        Some((amp, freq, octaves, input.seed))
    } else {
        None
    };

    let ts = layout.tile_samples;
    let tps = layout.tiles_per_side;
    let tq = layout.tile_quads();
    let total = layout.total_samples;
    let origin = layout.origin();
    let samples_per_tile = layout.samples_per_tile();

    // All tiles start with material "base" weight = 1.0 (deduplicated to a single asset file).
    let base_weight_asset = cx.add_asset(encode_tile(&vec![1.0_f32; samples_per_tile]))?;
    let base_weight_hash = base_weight_asset.to_string();

    let mut base_height_tiles = BTreeMap::new();
    let mut composite_tiles = BTreeMap::new();
    let mut base_material_tiles = BTreeMap::new();
    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    let mut tile_buf = vec![0.0_f32; samples_per_tile];

    for ty in 0..tps {
        for tx in 0..tps {
            let gx0 = tx * tq;
            let gy0 = ty * tq;
            for ly in 0..ts {
                let gy = gy0 + ly;
                let wy = origin[1] + (gy as f64) * layout.spacing_m;
                let row = (ly as usize) * (ts as usize);
                for lx in 0..ts {
                    let gx = gx0 + lx;
                    let wx = origin[0] + (gx as f64) * layout.spacing_m;
                    let h = if let Some((ref img, scale, offset)) = heightmap_img {
                        offset + img.sample_grid(gx, gy, total) * scale
                    } else if let Some((amp, freq, octaves, seed)) = noise_params {
                        fbm_2d(wx, wy, freq, octaves, amp, seed)
                    } else {
                        0.0
                    };
                    if !h.is_finite() {
                        return Err(invalid("", "generated terrain height is not finite"));
                    }
                    let hf = h as f32;
                    let h_round = f64::from(hf);
                    if h_round < min_h {
                        min_h = h_round;
                    }
                    if h_round > max_h {
                        max_h = h_round;
                    }
                    tile_buf[row + (lx as usize)] = hf;
                }
            }
            let asset_id = cx.add_asset(encode_tile(&tile_buf))?;
            let hash = asset_id.to_string();
            let key = tile_key(tx, ty);
            base_height_tiles.insert(key.clone(), hash.clone());
            composite_tiles.insert(key.clone(), hash);
            base_material_tiles.insert(key, base_weight_hash.clone());
        }
    }

    let tile_count = composite_tiles.len();
    let terrain = TerrainData {
        center: layout.center,
        size_m: layout.size_m,
        spacing_m: layout.spacing_m,
        tile_samples: layout.tile_samples,
        tiles_per_side: layout.tiles_per_side,
        total_samples: layout.total_samples,
        min_height_m: min_h,
        max_height_m: max_h,
        height_layers: vec![HeightLayer {
            name: BASE_LAYER.into(),
            tiles: base_height_tiles,
        }],
        composite_tiles,
        material_layers: BTreeMap::from([(
            BASE_LAYER.into(),
            MaterialLayer {
                tiles: base_material_tiles,
            },
        )]),
    };

    cx.scene_mut().terrains.insert(input.id.clone(), terrain);
    Ok(CreateOutput {
        id: input.id,
        center: layout.center,
        size_m: layout.size_m,
        spacing_m: layout.spacing_m,
        tile_samples: layout.tile_samples,
        tiles_per_side: layout.tiles_per_side,
        total_samples: layout.total_samples,
        tile_count,
        min_height_m: min_h,
        max_height_m: max_h,
    })
}

// ---- terrain.sculpt ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SculptMode {
    Raise,
    Lower,
    Smooth,
    Flatten,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SculptInput {
    /// Target terrain ID.
    terrain: String,
    /// Additive height layer name. Defaults to `"edits"`.
    #[serde(default = "default_edits_layer")]
    layer: String,
    /// Sculpt operation mode.
    mode: SculptMode,
    /// World `(x, y)` brush center in meters.
    center: [f64; 2],
    /// Brush radius in meters (`> 0`).
    radius_m: f64,
    /// Height change in meters for `raise`/`lower` (default `1.0`), or blend strength `0..=1` for `smooth` (default `0.5`).
    amount_m: Option<f64>,
    /// Target composite height in meters for `flatten` (defaults to height sampled at `center`).
    target_height_m: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct SculptOutput {
    terrain: String,
    layer: String,
    affected_samples: usize,
    tiles_changed: usize,
    min_height_m: f64,
    max_height_m: f64,
}

fn sculpt_op(cx: &mut EditContext, input: SculptInput) -> Result<SculptOutput> {
    check_id("/layer", &input.layer)?;
    if !input.center[0].is_finite() || !input.center[1].is_finite() {
        return Err(invalid("/center", "center must be finite"));
    }
    if !input.radius_m.is_finite() || input.radius_m <= 0.0 {
        return Err(invalid("/radius_m", "radius_m must be finite and positive"));
    }
    let amount = match input.mode {
        SculptMode::Raise | SculptMode::Lower => {
            let a = input.amount_m.unwrap_or(1.0);
            if !a.is_finite() {
                return Err(invalid("/amount_m", "amount_m must be finite"));
            }
            a
        }
        SculptMode::Smooth => {
            let a = input.amount_m.unwrap_or(0.5);
            if !a.is_finite() || !(0.0..=1.0).contains(&a) {
                return Err(invalid(
                    "/amount_m",
                    "smooth amount_m strength must be between 0.0 and 1.0",
                ));
            }
            a
        }
        SculptMode::Flatten => {
            let a = input.amount_m.unwrap_or(1.0);
            if !a.is_finite() || !(0.0..=1.0).contains(&a) {
                return Err(invalid(
                    "/amount_m",
                    "flatten amount_m strength must be between 0.0 and 1.0",
                ));
            }
            a
        }
    };
    if let Some(target_h) = input.target_height_m {
        if !target_h.is_finite() {
            return Err(invalid(
                "/target_height_m",
                "target_height_m must be finite",
            ));
        }
    }

    let mut terrain = cx
        .scene()
        .terrains
        .get(&input.terrain)
        .cloned()
        .ok_or_else(|| terrain_not_found(&input.terrain))?;

    let origin = terrain.origin();
    let spacing = terrain.spacing_m;
    let total = terrain.total_samples as usize;
    let ts = terrain.tile_samples as usize;
    let tq = terrain.tile_quads() as usize;
    let tps = terrain.tiles_per_side;
    let n_tile = terrain.samples_per_tile();

    let min_x = input.center[0] - input.radius_m;
    let max_x = input.center[0] + input.radius_m;
    let min_y = input.center[1] - input.radius_m;
    let max_y = input.center[1] + input.radius_m;

    let max_g = (total - 1) as isize;
    let pad = if input.mode == SculptMode::Smooth {
        1_isize
    } else {
        0_isize
    };
    let gx0_raw = libm::floor((min_x - origin[0]) / spacing) as isize;
    let gx1_raw = libm::ceil((max_x - origin[0]) / spacing) as isize;
    let gy0_raw = libm::floor((min_y - origin[1]) / spacing) as isize;
    let gy1_raw = libm::ceil((max_y - origin[1]) / spacing) as isize;

    if gx1_raw < 0 || gy1_raw < 0 || gx0_raw > max_g || gy0_raw > max_g {
        return Ok(SculptOutput {
            terrain: input.terrain,
            layer: input.layer,
            affected_samples: 0,
            tiles_changed: 0,
            min_height_m: terrain.min_height_m,
            max_height_m: terrain.max_height_m,
        });
    }

    let gx_lo = gx0_raw.clamp(0, max_g) as usize;
    let gx_hi = gx1_raw.clamp(0, max_g) as usize;
    let gy_lo = gy0_raw.clamp(0, max_g) as usize;
    let gy_hi = gy1_raw.clamp(0, max_g) as usize;

    let load_gx_lo = (gx_lo as isize - pad).clamp(0, max_g) as usize;
    let load_gx_hi = (gx_hi as isize + pad).clamp(0, max_g) as usize;
    let load_gy_lo = (gy_lo as isize - pad).clamp(0, max_g) as usize;
    let load_gy_hi = (gy_hi as isize + pad).clamp(0, max_g) as usize;

    let (tx_lo, tx_hi) = tile_range_for_samples(load_gx_lo, load_gx_hi, tq, tps, total);
    let (ty_lo, ty_hi) = tile_range_for_samples(load_gy_lo, load_gy_hi, tq, tps, total);

    // For flatten without explicit target height, sample composite height at clamped center.
    let flatten_target = if input.mode == SculptMode::Flatten {
        if let Some(h) = input.target_height_m {
            h
        } else {
            let [bx0, bx1, by0, by1] = terrain.bounds();
            let cx_w = input.center[0].clamp(bx0, bx1);
            let cy_w = input.center[1].clamp(by0, by1);
            let (tx, ty, lx, ly) = world_to_tile_local(&terrain, cx_w, cy_w)
                .ok_or_else(|| invalid("/center", "center out of terrain bounds"))?;
            let key = tile_key(tx, ty);
            let tile = read_tile_required(&terrain.composite_tiles, &key, n_tile, &|id| {
                load_layer_bytes(cx, id)
            })?;
            sample_bilinear_tile(&tile, terrain.tile_samples, spacing, lx, ly).0
        }
    } else {
        0.0
    };

    // Load affected rectangular patch into a flat local window so shared boundaries match bit-for-bit.
    let win_gx0 = (tx_lo as usize) * tq;
    let win_gy0 = (ty_lo as usize) * tq;
    let win_w = ((tx_hi - tx_lo + 1) as usize) * tq + 1;
    let win_h = ((ty_hi - ty_lo + 1) as usize) * tq + 1;

    let layer_idx = ensure_height_layer_index(&mut terrain, &input.layer);
    let mut comp_win = vec![0.0_f64; win_w * win_h];
    let mut layer_win = vec![0.0_f64; win_w * win_h];

    for ty in ty_lo..=ty_hi {
        for tx in tx_lo..=tx_hi {
            let key = tile_key(tx, ty);
            let comp = read_tile_required(&terrain.composite_tiles, &key, n_tile, &|id| {
                load_layer_bytes(cx, id)
            })?;
            let lyr = read_tile_or_zero(
                &terrain.height_layers[layer_idx].tiles,
                &key,
                n_tile,
                &|id| load_layer_bytes(cx, id),
            )?;
            let ox = (tx as usize) * tq - win_gx0;
            let oy = (ty as usize) * tq - win_gy0;
            for ly in 0..ts {
                let dst = (oy + ly) * win_w + ox;
                let src = ly * ts;
                for lx in 0..ts {
                    comp_win[dst + lx] = f64::from(comp[src + lx]);
                    layer_win[dst + lx] = f64::from(lyr[src + lx]);
                }
            }
        }
    }

    let mut affected = 0_usize;
    let mut touched_tiles = std::collections::BTreeSet::new();
    let mut new_layer_win = layer_win.clone();

    for gy in gy_lo..=gy_hi {
        let wy = origin[1] + (gy as f64) * spacing;
        let wy_i = gy - win_gy0;
        for gx in gx_lo..=gx_hi {
            let wx = origin[0] + (gx as f64) * spacing;
            let dist = libm::hypot(wx - input.center[0], wy - input.center[1]);
            let falloff = brush_falloff(dist, input.radius_m);
            if falloff <= 0.0 {
                continue;
            }
            let wx_i = gx - win_gx0;
            let idx = wy_i * win_w + wx_i;
            let delta = match input.mode {
                SculptMode::Raise => amount * falloff,
                SculptMode::Lower => -amount * falloff,
                SculptMode::Flatten => (flatten_target - comp_win[idx]) * amount * falloff,
                SculptMode::Smooth => {
                    let mut sum = 0.0_f64;
                    let mut count = 0.0_f64;
                    for dy in -1_isize..=1_isize {
                        let ny = (wy_i as isize) + dy;
                        if ny < 0 || ny >= (win_h as isize) {
                            continue;
                        }
                        for dx in -1_isize..=1_isize {
                            let nx = (wx_i as isize) + dx;
                            if nx < 0 || nx >= (win_w as isize) {
                                continue;
                            }
                            sum += comp_win[(ny as usize) * win_w + (nx as usize)];
                            count += 1.0;
                        }
                    }
                    let avg = if count > 0.0 {
                        sum / count
                    } else {
                        comp_win[idx]
                    };
                    (avg - comp_win[idx]) * amount * falloff
                }
            };
            if delta == 0.0 {
                continue;
            }
            let updated = layer_win[idx] + delta;
            if !updated.is_finite() {
                return Err(invalid("", "sculpt produced non-finite height"));
            }
            new_layer_win[idx] = updated;
            affected += 1;

            // Mark every tile containing (gx, gy) (handles shared interior edges & corners only).
            let on_x_seam = is_interior_seam(gx, tq, total);
            let on_y_seam = is_interior_seam(gy, tq, total);
            let tx_a = (gx / tq).min((tps - 1) as usize) as u32;
            let ty_a = (gy / tq).min((tps - 1) as usize) as u32;
            touched_tiles.insert((tx_a, ty_a));
            if on_x_seam {
                touched_tiles.insert((tx_a - 1, ty_a));
            }
            if on_y_seam {
                touched_tiles.insert((tx_a, ty_a - 1));
            }
            if on_x_seam && on_y_seam {
                touched_tiles.insert((tx_a - 1, ty_a - 1));
            }
        }
    }

    let mut tiles_changed = 0_usize;
    let mut tile_buf = vec![0.0_f32; n_tile];
    for (tx, ty) in touched_tiles {
        let key = tile_key(tx, ty);
        let ox = (tx as usize) * tq - win_gx0;
        let oy = (ty as usize) * tq - win_gy0;
        for ly in 0..ts {
            let src = (oy + ly) * win_w + ox;
            let dst = ly * ts;
            for lx in 0..ts {
                tile_buf[dst + lx] = new_layer_win[src + lx] as f32;
            }
        }
        let layer_asset = cx.add_asset(encode_tile(&tile_buf))?.to_string();
        let prev_layer = terrain.height_layers[layer_idx]
            .tiles
            .insert(key.clone(), layer_asset.clone());
        if prev_layer.as_deref() != Some(layer_asset.as_str()) {
            let comp = sum_height_layers_tile(&terrain, &key, &|id| load_layer_bytes(cx, id))?;
            let comp_asset = cx.add_asset(encode_tile(&comp))?.to_string();
            terrain.composite_tiles.insert(key, comp_asset);
            tiles_changed += 1;
        }
    }

    let (min_h, max_h) = grid::compute_height_range(&terrain, &|id| load_layer_bytes(cx, id))?;
    terrain.min_height_m = min_h;
    terrain.max_height_m = max_h;
    cx.scene_mut()
        .terrains
        .insert(input.terrain.clone(), terrain);

    Ok(SculptOutput {
        terrain: input.terrain,
        layer: input.layer,
        affected_samples: affected,
        tiles_changed,
        min_height_m: min_h,
        max_height_m: max_h,
    })
}

// ---- terrain.paint ----

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PaintRule {
    /// Minimum slope in degrees (inclusive).
    slope_min_degrees: Option<f64>,
    /// Maximum slope in degrees (inclusive).
    slope_max_degrees: Option<f64>,
    /// Minimum height in meters (inclusive).
    height_min_m: Option<f64>,
    /// Maximum height in meters (inclusive).
    height_max_m: Option<f64>,
}

impl PaintRule {
    fn validate(&self) -> Result<()> {
        if let Some(v) = self.slope_min_degrees {
            if !v.is_finite() || !(0.0..=90.0).contains(&v) {
                return Err(invalid(
                    "/rule/slope_min_degrees",
                    "slope_min_degrees must be between 0 and 90",
                ));
            }
        }
        if let Some(v) = self.slope_max_degrees {
            if !v.is_finite() || !(0.0..=90.0).contains(&v) {
                return Err(invalid(
                    "/rule/slope_max_degrees",
                    "slope_max_degrees must be between 0 and 90",
                ));
            }
        }
        if let (Some(lo), Some(hi)) = (self.slope_min_degrees, self.slope_max_degrees) {
            if lo > hi {
                return Err(invalid(
                    "/rule/slope_min_degrees",
                    "slope_min_degrees must be <= slope_max_degrees",
                ));
            }
        }
        if let Some(v) = self.height_min_m {
            if !v.is_finite() {
                return Err(invalid("/rule/height_min_m", "height_min_m must be finite"));
            }
        }
        if let Some(v) = self.height_max_m {
            if !v.is_finite() {
                return Err(invalid("/rule/height_max_m", "height_max_m must be finite"));
            }
        }
        if let (Some(lo), Some(hi)) = (self.height_min_m, self.height_max_m) {
            if lo > hi {
                return Err(invalid(
                    "/rule/height_min_m",
                    "height_min_m must be <= height_max_m",
                ));
            }
        }
        Ok(())
    }

    fn matches(&self, height_m: f64, slope_degrees: f64) -> bool {
        if let Some(lo) = self.slope_min_degrees {
            if slope_degrees < lo {
                return false;
            }
        }
        if let Some(hi) = self.slope_max_degrees {
            if slope_degrees > hi {
                return false;
            }
        }
        if let Some(lo) = self.height_min_m {
            if height_m < lo {
                return false;
            }
        }
        if let Some(hi) = self.height_max_m {
            if height_m > hi {
                return false;
            }
        }
        true
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PaintInput {
    /// Target terrain ID.
    terrain: String,
    /// Material layer name to paint.
    layer: String,
    /// Optional slope/height rule mask.
    rule: Option<PaintRule>,
    /// Optional brush world `(x, y)` center in meters.
    center: Option<[f64; 2]>,
    /// Optional brush radius in meters (`> 0`). Required when `center` is given.
    radius_m: Option<f64>,
    /// Target paint strength in `[0.0, 1.0]`. Defaults to 1.0.
    #[serde(default = "default_one")]
    weight: f64,
}

#[derive(Serialize, JsonSchema)]
struct PaintOutput {
    terrain: String,
    layer: String,
    affected_samples: usize,
    tiles_changed: usize,
}

fn paint_op(cx: &mut EditContext, input: PaintInput) -> Result<PaintOutput> {
    check_id("/layer", &input.layer)?;
    if !input.weight.is_finite() || !(0.0..=1.0).contains(&input.weight) {
        return Err(invalid("/weight", "weight must be between 0.0 and 1.0"));
    }
    if let Some(ref rule) = input.rule {
        rule.validate()?;
    }
    let brush = match (input.center, input.radius_m) {
        (Some(c), Some(r)) => {
            if !c[0].is_finite() || !c[1].is_finite() {
                return Err(invalid("/center", "center must be finite"));
            }
            if !r.is_finite() || r <= 0.0 {
                return Err(invalid("/radius_m", "radius_m must be finite and positive"));
            }
            Some((c, r))
        }
        (Some(_), None) => {
            return Err(invalid(
                "/radius_m",
                "radius_m is required when center is given",
            ));
        }
        (None, Some(_)) => {
            return Err(invalid(
                "/center",
                "center is required when radius_m is given",
            ));
        }
        (None, None) => None,
    };
    if input.rule.is_none() && brush.is_none() {
        return Err(invalid(
            "",
            "provide rule, brush (center and radius_m), or both",
        ));
    }

    let mut terrain = cx
        .scene()
        .terrains
        .get(&input.terrain)
        .cloned()
        .ok_or_else(|| terrain_not_found(&input.terrain))?;

    terrain
        .material_layers
        .entry(input.layer.clone())
        .or_insert_with(|| MaterialLayer {
            tiles: BTreeMap::new(),
        });

    let layer_names: Vec<String> = terrain.material_layers.keys().cloned().collect();
    let target_idx = layer_names
        .iter()
        .position(|n| n == &input.layer)
        .ok_or_else(|| invalid("/layer", "failed to locate target material layer"))?;
    let base_idx = layer_names
        .iter()
        .position(|n| n == BASE_LAYER)
        .unwrap_or(0);

    let origin = terrain.origin();
    let spacing = terrain.spacing_m;
    let tps = terrain.tiles_per_side;
    let ts = terrain.tile_samples as usize;
    let tq = terrain.tile_quads() as usize;
    let n_tile = terrain.samples_per_tile();

    let (tx_lo, tx_hi, ty_lo, ty_hi) = if let Some((c, r)) = brush {
        let max_g = (terrain.total_samples - 1) as isize;
        let gx0 = libm::floor((c[0] - r - origin[0]) / spacing) as isize;
        let gx1 = libm::ceil((c[0] + r - origin[0]) / spacing) as isize;
        let gy0 = libm::floor((c[1] - r - origin[1]) / spacing) as isize;
        let gy1 = libm::ceil((c[1] + r - origin[1]) / spacing) as isize;
        if gx1 < 0 || gy1 < 0 || gx0 > max_g || gy0 > max_g {
            return Ok(PaintOutput {
                terrain: input.terrain,
                layer: input.layer,
                affected_samples: 0,
                tiles_changed: 0,
            });
        }
        let g_x0 = gx0.clamp(0, max_g) as usize;
        let g_x1 = gx1.clamp(0, max_g) as usize;
        let g_y0 = gy0.clamp(0, max_g) as usize;
        let g_y1 = gy1.clamp(0, max_g) as usize;
        let total = terrain.total_samples as usize;
        let (tx_lo, tx_hi) = tile_range_for_samples(g_x0, g_x1, tq, tps, total);
        let (ty_lo, ty_hi) = tile_range_for_samples(g_y0, g_y1, tq, tps, total);
        (tx_lo, tx_hi, ty_lo, ty_hi)
    } else {
        (0, tps - 1, 0, tps - 1)
    };

    let mut affected = 0_usize;
    let mut tiles_changed = 0_usize;
    let num_layers = layer_names.len();

    // Load composite grid only if rule needs height/slope (ensures bit-identical seam slopes).
    let comp_grid = if input.rule.is_some() {
        Some(load_composite_grid(&terrain, &|id| {
            load_layer_bytes(cx, id)
        })?)
    } else {
        None
    };
    let total = terrain.total_samples as usize;

    for ty in ty_lo..=ty_hi {
        for tx in tx_lo..=tx_hi {
            let key = tile_key(tx, ty);
            let mut layer_tiles: Vec<Vec<f32>> = Vec::with_capacity(num_layers);
            for name in &layer_names {
                let tiles = &terrain.material_layers[name].tiles;
                layer_tiles.push(read_tile_or_zero(tiles, &key, n_tile, &|id| {
                    load_layer_bytes(cx, id)
                })?);
            }

            let mut modified = false;
            let gx0 = (tx as usize) * tq;
            let gy0 = (ty as usize) * tq;

            for ly in 0..ts {
                let gy = gy0 + ly;
                let wy = origin[1] + (gy as f64) * spacing;
                for lx in 0..ts {
                    let gx = gx0 + lx;
                    let wx = origin[0] + (gx as f64) * spacing;
                    let i = ly * ts + lx;

                    let rule_factor = if let (Some(rule), Some(grid)) = (&input.rule, &comp_grid) {
                        let h = grid[gy * total + gx];
                        let xm = gx.saturating_sub(1);
                        let xp = (gx + 1).min(total - 1);
                        let ym = gy.saturating_sub(1);
                        let yp = (gy + 1).min(total - 1);
                        let dz_dx = (grid[gy * total + xp] - grid[gy * total + xm])
                            / (((xp - xm) as f64) * spacing);
                        let dz_dy = (grid[yp * total + gx] - grid[ym * total + gx])
                            / (((yp - ym) as f64) * spacing);
                        let (_, slope) = normal_and_slope(dz_dx, dz_dy);
                        if rule.matches(h, slope) { 1.0 } else { 0.0 }
                    } else {
                        1.0
                    };

                    if rule_factor <= 0.0 {
                        continue;
                    }

                    let brush_factor = if let Some((c, r)) = brush {
                        brush_falloff(libm::hypot(wx - c[0], wy - c[1]), r)
                    } else {
                        1.0
                    };
                    let alpha = (rule_factor * brush_factor * input.weight).clamp(0.0, 1.0);
                    if alpha <= 0.0 {
                        continue;
                    }

                    let old_t = f64::from(layer_tiles[target_idx][i]);
                    let new_t = (old_t + (1.0 - old_t) * alpha).clamp(0.0, 1.0);
                    let remaining = (1.0 - new_t).max(0.0);

                    let mut other_sum = 0.0_f64;
                    for (l, tile) in layer_tiles.iter().enumerate() {
                        if l != target_idx {
                            other_sum += f64::from(tile[i]).max(0.0);
                        }
                    }

                    let mut weights_f64 = vec![0.0_f64; num_layers];
                    weights_f64[target_idx] = new_t;
                    if other_sum > 0.0 {
                        let scale = remaining / other_sum;
                        for (l, tile) in layer_tiles.iter().enumerate() {
                            if l != target_idx {
                                weights_f64[l] = f64::from(tile[i]).max(0.0) * scale;
                            }
                        }
                    } else if remaining > 0.0 {
                        let fallback = if base_idx != target_idx {
                            base_idx
                        } else {
                            (0..num_layers)
                                .find(|&l| l != target_idx)
                                .unwrap_or(target_idx)
                        };
                        weights_f64[fallback] += remaining;
                    }

                    // Normalize strictly to sum == 1.0.
                    let sum: f64 = weights_f64.iter().copied().sum();
                    if sum > 0.0 {
                        for w in &mut weights_f64 {
                            *w /= sum;
                        }
                    } else {
                        weights_f64[base_idx] = 1.0;
                    }

                    for (l, tile) in layer_tiles.iter_mut().enumerate() {
                        tile[i] = weights_f64[l] as f32;
                    }
                    modified = true;
                    affected += 1;
                }
            }

            if modified {
                for (l, name) in layer_names.iter().enumerate() {
                    let all_zero = layer_tiles[l].iter().all(|&v| v == 0.0);
                    if let Some(layer) = terrain.material_layers.get_mut(name) {
                        if all_zero && name != BASE_LAYER {
                            layer.tiles.remove(&key);
                        } else {
                            let hash = cx.add_asset(encode_tile(&layer_tiles[l]))?.to_string();
                            layer.tiles.insert(key.clone(), hash);
                        }
                    }
                }
                tiles_changed += 1;
            }
        }
    }

    cx.scene_mut()
        .terrains
        .insert(input.terrain.clone(), terrain);
    Ok(PaintOutput {
        terrain: input.terrain,
        layer: input.layer,
        affected_samples: affected,
        tiles_changed,
    })
}

// ---- terrain.erode ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ErosionKind {
    Thermal,
    Hydraulic,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ErodeInput {
    /// Target terrain ID.
    terrain: String,
    /// Erosion algorithm: `"thermal"` or `"hydraulic"`.
    kind: ErosionKind,
    /// Additive height layer where erosion deltas are stored. Defaults to `"erosion"`.
    #[serde(default = "default_erosion_layer")]
    layer: String,
    /// Explicit PRNG seed (used by hydraulic erosion). Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Iteration count for thermal erosion (max 10,000). Defaults to 50.
    iterations: Option<u32>,
    /// Talus angle in degrees for thermal erosion (`0 < angle < 90`). Defaults to 35.0.
    talus_degrees: Option<f64>,
    /// Droplet count for hydraulic erosion (max 5,000,000). Defaults to 50,000.
    droplets: Option<u64>,
    /// Droplet direction inertia (`0..=1`). Defaults to 0.05.
    inertia: Option<f64>,
    /// Sediment capacity multiplier (`> 0`). Defaults to 4.0.
    sediment_capacity: Option<f64>,
    /// Erosion rate (`0..=1`). Defaults to 0.3.
    erode_speed: Option<f64>,
    /// Deposition rate (`0..=1`). Defaults to 0.3.
    deposit_speed: Option<f64>,
    /// Evaporation rate per step (`0..=1`). Defaults to 0.01.
    evaporate_speed: Option<f64>,
    /// Gravity acceleration factor (`> 0`). Defaults to 4.0.
    gravity: Option<f64>,
    /// Maximum simulation steps per droplet (`1..=1024`). Defaults to 64.
    max_steps: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct ErodeOutput {
    terrain: String,
    layer: String,
    kind: String,
    iterations_run: u32,
    droplets_run: u64,
    height_sum_before: f64,
    height_sum_after: f64,
    unsettled_sediment: f64,
    relative_mass_error: f64,
    max_slope_degrees: f64,
    min_height_m: f64,
    max_height_m: f64,
}

fn erode_op(cx: &mut EditContext, input: ErodeInput) -> Result<ErodeOutput> {
    check_id("/layer", &input.layer)?;

    // Check limits BEFORE loading terrain grids into memory.
    let thermal_iterations = match input.kind {
        ErosionKind::Thermal => {
            let it = input.iterations.unwrap_or(50);
            if it > MAX_THERMAL_ITERATIONS {
                return Err(Error::new(
                    Code::TerrainLimitExceeded,
                    "/iterations",
                    format!("thermal iterations {it} exceeds limit {MAX_THERMAL_ITERATIONS}"),
                ));
            }
            it
        }
        ErosionKind::Hydraulic => 0,
    };
    let talus_degrees = input.talus_degrees.unwrap_or(35.0);
    if !talus_degrees.is_finite() || talus_degrees <= 0.0 || talus_degrees >= 90.0 {
        return Err(invalid(
            "/talus_degrees",
            "talus_degrees must be finite and strictly between 0 and 90",
        ));
    }

    let defaults = HydraulicParams::default();
    let hydro_params = match input.kind {
        ErosionKind::Hydraulic => {
            let droplets = input.droplets.unwrap_or(defaults.droplets);
            if droplets > MAX_HYDRAULIC_DROPLETS {
                return Err(Error::new(
                    Code::TerrainLimitExceeded,
                    "/droplets",
                    format!("hydraulic droplets {droplets} exceeds limit {MAX_HYDRAULIC_DROPLETS}"),
                ));
            }
            let inertia = input.inertia.unwrap_or(defaults.inertia);
            let sediment_capacity = input
                .sediment_capacity
                .unwrap_or(defaults.sediment_capacity);
            let erode_speed = input.erode_speed.unwrap_or(defaults.erode_speed);
            let deposit_speed = input.deposit_speed.unwrap_or(defaults.deposit_speed);
            let evaporate_speed = input.evaporate_speed.unwrap_or(defaults.evaporate_speed);
            let gravity = input.gravity.unwrap_or(defaults.gravity);
            let max_steps = input.max_steps.unwrap_or(defaults.max_steps);
            if !inertia.is_finite() || !(0.0..=1.0).contains(&inertia) {
                return Err(invalid("/inertia", "inertia must be between 0 and 1"));
            }
            if !sediment_capacity.is_finite() || sediment_capacity <= 0.0 {
                return Err(invalid(
                    "/sediment_capacity",
                    "sediment_capacity must be finite and positive",
                ));
            }
            if !erode_speed.is_finite() || !(0.0..=1.0).contains(&erode_speed) {
                return Err(invalid(
                    "/erode_speed",
                    "erode_speed must be between 0 and 1",
                ));
            }
            if !deposit_speed.is_finite() || !(0.0..=1.0).contains(&deposit_speed) {
                return Err(invalid(
                    "/deposit_speed",
                    "deposit_speed must be between 0 and 1",
                ));
            }
            if !evaporate_speed.is_finite() || !(0.0..=1.0).contains(&evaporate_speed) {
                return Err(invalid(
                    "/evaporate_speed",
                    "evaporate_speed must be between 0 and 1",
                ));
            }
            if !gravity.is_finite() || gravity <= 0.0 {
                return Err(invalid("/gravity", "gravity must be finite and positive"));
            }
            if max_steps == 0 || max_steps > 1024 {
                return Err(invalid(
                    "/max_steps",
                    "max_steps must be between 1 and 1024",
                ));
            }
            Some(HydraulicParams {
                droplets,
                seed: input.seed,
                inertia,
                sediment_capacity,
                erode_speed,
                deposit_speed,
                evaporate_speed,
                gravity,
                max_steps,
            })
        }
        ErosionKind::Thermal => None,
    };

    let mut terrain = cx
        .scene()
        .terrains
        .get(&input.terrain)
        .cloned()
        .ok_or_else(|| terrain_not_found(&input.terrain))?;

    let n = terrain.total_samples as usize;
    let ts = terrain.tile_samples;
    let tq = terrain.tile_quads() as usize;
    let tps = terrain.tiles_per_side;
    let n_tile = terrain.samples_per_tile();

    let h_before = load_composite_grid(&terrain, &|id| load_layer_bytes(cx, id))?;
    let height_sum_before: f64 = h_before.iter().copied().sum();

    let mut h_after = h_before.clone();
    let stats = match input.kind {
        ErosionKind::Thermal => erosion::thermal_erode(
            &mut h_after,
            n,
            terrain.spacing_m,
            talus_degrees,
            thermal_iterations,
        ),
        ErosionKind::Hydraulic => {
            let params = hydro_params.as_ref().unwrap_or(&defaults);
            erosion::hydraulic_erode(&mut h_after, n, terrain.spacing_m, params)
        }
    };

    if h_after.iter().any(|v| !v.is_finite()) {
        return Err(invalid("", "erosion produced non-finite height values"));
    }

    // Write deltas into target layer and update composite tiles with bit-identical shared boundaries.
    let layer_idx = ensure_height_layer_index(&mut terrain, &input.layer);
    let mut layer_grid = vec![0.0_f64; n * n];
    for ty in 0..tps {
        for tx in 0..tps {
            let key = tile_key(tx, ty);
            if let Some(hash) = terrain.height_layers[layer_idx].tiles.get(&key) {
                let id: AssetId = hash.parse()?;
                let bytes = load_layer_bytes(cx, &id)?;
                let tile = grid::decode_tile(&bytes, n_tile, &key)?;
                let gx0 = (tx as usize) * tq;
                let gy0 = (ty as usize) * tq;
                for ly in 0..(ts as usize) {
                    let dst = (gy0 + ly) * n + gx0;
                    let src = ly * (ts as usize);
                    for lx in 0..(ts as usize) {
                        layer_grid[dst + lx] = f64::from(tile[src + lx]);
                    }
                }
            }
        }
    }

    for i in 0..(n * n) {
        layer_grid[i] += h_after[i] - h_before[i];
    }

    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    let mut height_sum_after = 0.0_f64;
    for y in 0..n {
        for x in 0..n {
            let vf = h_after[y * n + x] as f32;
            let vr = f64::from(vf);
            height_sum_after += vr;
            if vr < min_h {
                min_h = vr;
            }
            if vr > max_h {
                max_h = vr;
            }
        }
    }

    for ty in 0..tps {
        for tx in 0..tps {
            let key = tile_key(tx, ty);
            let layer_tile = extract_tile_f32_from_f64(&layer_grid, n, tx, ty, ts);
            let comp_tile = extract_tile_f32_from_f64(&h_after, n, tx, ty, ts);
            let layer_hash = cx.add_asset(encode_tile(&layer_tile))?.to_string();
            let comp_hash = cx.add_asset(encode_tile(&comp_tile))?.to_string();
            terrain.height_layers[layer_idx]
                .tiles
                .insert(key.clone(), layer_hash);
            terrain.composite_tiles.insert(key, comp_hash);
        }
    }

    let denom = height_sum_before.abs().max(1.0);
    let relative_mass_error =
        (height_sum_after + stats.unsettled_sediment - height_sum_before).abs() / denom;
    let max_slope_degrees = erosion::max_slope_degrees(&h_after, n, terrain.spacing_m);

    terrain.min_height_m = min_h;
    terrain.max_height_m = max_h;
    cx.scene_mut()
        .terrains
        .insert(input.terrain.clone(), terrain);

    Ok(ErodeOutput {
        terrain: input.terrain,
        layer: input.layer,
        kind: match input.kind {
            ErosionKind::Thermal => "thermal".into(),
            ErosionKind::Hydraulic => "hydraulic".into(),
        },
        iterations_run: stats.iterations_run,
        droplets_run: stats.droplets_run,
        height_sum_before,
        height_sum_after,
        unsettled_sediment: stats.unsettled_sediment,
        relative_mass_error,
        max_slope_degrees,
        min_height_m: min_h,
        max_height_m: max_h,
    })
}

// ---- terrain.sample ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SampleInput {
    /// Target terrain ID.
    terrain: String,
    /// World `(x, y)` coordinates in meters to sample.
    points: Vec<[f64; 2]>,
}

#[derive(Serialize, JsonSchema)]
struct SamplePoint {
    point: [f64; 2],
    height_m: f64,
    normal: [f64; 3],
    slope_degrees: f64,
    weights: BTreeMap<String, f64>,
}

#[derive(Serialize, JsonSchema)]
struct SampleOutput {
    terrain: String,
    samples: Vec<SamplePoint>,
}

fn sample_op(cx: &mut QueryContext, input: SampleInput) -> Result<SampleOutput> {
    let terrain = cx
        .scene()?
        .terrains
        .get(&input.terrain)
        .ok_or_else(|| terrain_not_found(&input.terrain))?;

    let n_tile = terrain.samples_per_tile();
    let ts = terrain.tile_samples;
    let [min_x, max_x, min_y, max_y] = terrain.bounds();

    let mut comp_cache: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    let mut weight_cache: BTreeMap<(String, String), Vec<f32>> = BTreeMap::new();
    let mut samples = Vec::with_capacity(input.points.len());

    for (i, &point) in input.points.iter().enumerate() {
        let path = format!("/points/{i}");
        if !point[0].is_finite() || !point[1].is_finite() {
            return Err(invalid(path, "sample point coordinates must be finite"));
        }
        let Some((tx, ty, lx, ly)) = world_to_tile_local(terrain, point[0], point[1]) else {
            return Err(Error::new(
                Code::TerrainOutOfBounds,
                path,
                format!(
                    "point [{}, {}] is outside terrain bounds x=[{min_x}, {max_x}], y=[{min_y}, {max_y}]",
                    point[0], point[1]
                ),
            )
            .hint("query points inside the terrain bounds"));
        };
        let key = tile_key(tx, ty);
        let Some((height_m, normal, slope_degrees)) =
            sample_world_surface(terrain, point[0], point[1], &mut |ftx, fty| {
                let fkey = tile_key(ftx, fty);
                if let Some(cached) = comp_cache.get(&fkey) {
                    return Ok(cached.clone());
                }
                let tile = read_tile_required(&terrain.composite_tiles, &fkey, n_tile, &|id| {
                    cx.asset(id)
                })?;
                comp_cache.insert(fkey, tile.clone());
                Ok(tile)
            })?
        else {
            return Err(Error::new(
                Code::TerrainOutOfBounds,
                path,
                format!(
                    "point [{}, {}] is outside terrain bounds x=[{min_x}, {max_x}], y=[{min_y}, {max_y}]",
                    point[0], point[1]
                ),
            )
            .hint("query points inside the terrain bounds"));
        };

        let mut weights = BTreeMap::new();
        let mut w_sum = 0.0_f64;
        for (name, layer) in &terrain.material_layers {
            let w = if layer.tiles.contains_key(&key) {
                let ck = (name.clone(), key.clone());
                if !weight_cache.contains_key(&ck) {
                    let tile = read_tile_or_zero(&layer.tiles, &key, n_tile, &|id| cx.asset(id))?;
                    weight_cache.insert(ck.clone(), tile);
                }
                sample_bilinear_scalar(&weight_cache[&ck], ts, lx, ly).max(0.0)
            } else {
                0.0
            };
            w_sum += w;
            weights.insert(name.clone(), w);
        }
        if w_sum > 0.0 {
            for w in weights.values_mut() {
                *w /= w_sum;
            }
        } else {
            weights.insert(BASE_LAYER.into(), 1.0);
        }

        samples.push(SamplePoint {
            point,
            height_m,
            normal,
            slope_degrees,
            weights,
        });
    }

    Ok(SampleOutput {
        terrain: input.terrain,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::{is_interior_seam, tile_range_for_samples};

    #[test]
    fn seam_and_tile_range_handle_edges_and_right_side_seams() {
        // 1x1 terrain: tq = 64, total = 65, tps = 1. Outer edges are NOT interior seams.
        assert!(!is_interior_seam(0, 64, 65));
        assert!(!is_interior_seam(64, 64, 65));
        assert_eq!(tile_range_for_samples(64, 64, 64, 1, 65), (0, 0));

        // 2x2 terrain: tq = 64, total = 129, tps = 2. Only g = 64 is an interior seam.
        assert!(!is_interior_seam(0, 64, 129));
        assert!(is_interior_seam(64, 64, 129));
        assert!(!is_interior_seam(128, 64, 129));
        // Touching interior seam from the right expands t_lo to include tile 0.
        assert_eq!(tile_range_for_samples(64, 70, 64, 2, 129), (0, 1));
        // Touching outer right edge stays clamped to last valid tile (never tps = 2).
        assert_eq!(tile_range_for_samples(128, 128, 64, 2, 129), (1, 1));
        // Strictly inside tile 1 does not pull in tile 0.
        assert_eq!(tile_range_for_samples(65, 80, 64, 2, 129), (1, 1));
    }
}
