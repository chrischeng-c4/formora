//! `Stage::Streaming` evaluator registered with `formora_core::evaluated`.
//! When `scene.streaming_state` is set, filters `EvaluatedScene` to contain only
//! resident full cells, `always_resident` entities, and HLOD proxies.
use formora_core::error::{Code, Error};
use formora_core::evaluated::{Element, EvaluatedScene, Evaluator, Stage};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::world_partition::world_to_cell;
use glam::DMat4;
use std::sync::Arc;

/// Returns the `Stage::Streaming` evaluator descriptor for registration.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::Streaming,
        name: "world_streaming",
        run: evaluate_streaming,
    }
}

fn evaluate_streaming(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    let Some(state) = scene.streaming_state.as_ref() else {
        return Ok(());
    };
    let cell_m = state.cell_m;
    if !cell_m.is_finite() || cell_m <= 0.0 {
        return Err(Error::new(
            Code::SceneInvalid,
            "",
            "streaming_state.cell_m must be finite and positive",
        ));
    }

    // Retain always_resident entities, cameras/lights, and geometry inside resident_full_cells.
    let mut keep_ids = Vec::new();
    for (id, element) in &evaluated.elements {
        if state.always_resident_entities.contains(&element.entity)
            || state.always_resident_entities.contains(id)
        {
            keep_ids.push(id.clone());
            continue;
        }
        match &element.content {
            EntityKind::Camera { .. } | EntityKind::Light { .. } => {
                keep_ids.push(id.clone());
            }
            _ => {
                let t = element.world_matrix().w_axis;
                let cell = world_to_cell(t.x, t.y, cell_m);
                if state.resident_full_cells.contains(&cell) {
                    keep_ids.push(id.clone());
                }
            }
        }
    }
    let keep_set: std::collections::BTreeSet<String> = keep_ids.into_iter().collect();
    evaluated.elements.retain(|id, _| keep_set.contains(id));

    // Insert synthetic proxy box elements for every resident HLOD cell.
    for (&(cx, cy), &(level, aabb)) in &state.resident_hlod_cells {
        let sx = (aabb[1] - aabb[0]).max(1e-3);
        let sy = (aabb[3] - aabb[2]).max(1e-3);
        let sz = (aabb[5] - aabb[4]).max(1e-3);
        let mx = 0.5 * (aabb[0] + aabb[1]);
        let my = 0.5 * (aabb[2] + aabb[3]);
        let mz = 0.5 * (aabb[4] + aabb[5]);
        let world = DMat4::from_translation(glam::DVec3::new(mx, my, mz));
        let rows = world.transpose().to_cols_array_2d();
        let id = format!("__hlod/{cx},{cy}/l{level}");
        evaluated.elements.insert(
            id.clone(),
            Element {
                entity: id.clone(),
                name: Arc::from(id.as_str()),
                parent: None,
                local: rows,
                world: rows,
                previous_world: None,
                visible: true,
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube { size: [sx, sy, sz] },
                    material: None,
                },
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::operation::Registry;
    use formora_core::scene::{Entity, Transform};
    use formora_core::world_partition::StreamingState;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn evaluator_filters_unloaded_cells_and_adds_hlod_proxies() {
        let mut reg = Registry::new();
        reg.add_evaluator(evaluator()).unwrap();

        let mut scene = Scene::default();
        let make_cube = |x: f64, y: f64| Entity {
            name: "c".into(),
            parent: None,
            transform: Transform {
                translation: [x, y, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [2.0, 2.0, 2.0],
                },
                material: None,
            },
        };
        scene.entities.insert("near".into(), make_cube(10.0, 10.0));
        scene.entities.insert("far".into(), make_cube(600.0, 10.0));
        scene
            .entities
            .insert("bridge".into(), make_cube(300.0, 0.0));

        // Without streaming_state, all elements stay.
        let full = reg.evaluate(&scene).unwrap();
        assert_eq!(full.elements.len(), 3);

        // With streaming_state, only cell (0,0) full, cell (2,0) hlod, and always_resident "bridge".
        let mut hlod = BTreeMap::new();
        hlod.insert((2, 0), (1_u32, [512.0, 768.0, 0.0, 256.0, 0.0, 10.0]));
        scene.streaming_state = Some(StreamingState {
            cell_m: 256.0,
            origin_cell: [0, 0],
            resident_full_cells: BTreeSet::from([(0, 0)]),
            resident_hlod_cells: hlod,
            always_resident_entities: BTreeSet::from(["bridge".into()]),
        });
        let streamed = reg.evaluate(&scene).unwrap();
        assert!(streamed.elements.contains_key("near"));
        assert!(streamed.elements.contains_key("bridge"));
        assert!(!streamed.elements.contains_key("far"));
        assert!(streamed.elements.contains_key("__hlod/2,0/l1"));
    }
}
