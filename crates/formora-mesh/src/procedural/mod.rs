//! Procedural JSON node graphs, deterministic evaluator, and `procedural.*` operations.
//! See `docs/procedural.md`.
pub mod eval;
pub mod fields;
pub mod nodes;
pub mod noise;

use eval::{evaluate_graph, realize_to_mesh};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::{Element, EvaluatedMesh, EvaluatedScene, Evaluator, Stage};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::Domain;
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::procedural::{
    GraphInputDef, GraphOutputDef, LinkDef, MAX_FACES, MAX_INSTANCES, NodeDef, ProceduralBinding,
    ProceduralGraph,
};
use formora_core::scene::{EntityKind, Geometry, Scene, check_new_id, unknown_entity};
use glam::DMat4;
use nodes::{NodeInfo, list_nodes, validate_graph};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Registers all five `procedural.*` operations and the `Modifier`-stage evaluator.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(Evaluator {
        stage: Stage::Modifier,
        name: "procedural",
        run: evaluate_scene_bindings,
    })?;

    let sample_graph = json!({
        "graph": "fence",
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "grid", "type": "grid", "inputs": { "size_x": 4.0, "size_y": 4.0, "vertices_x": 3, "vertices_y": 3 } },
            { "id": "cube", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
            { "id": "inst", "type": "instance_on_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "grid", "from_socket": "geometry", "to_node": "inst", "to_socket": "points" },
            { "from_node": "cube", "from_socket": "geometry", "to_node": "inst", "to_socket": "instance" },
            { "from_node": "inst", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    });

    for operation in [
        Operation::edit(
            "procedural.set_graph",
            "Create or replace a validated procedural JSON node graph",
            set_graph_op,
        )
        .example(sample_graph.clone()),
        Operation::query(
            "procedural.nodes",
            "List procedural node types, sockets, defaults, and executable examples",
            nodes_op,
        )
        .without_project()
        .example(json!({"search": "scatter"})),
        Operation::query(
            "procedural.evaluate",
            "Evaluate a procedural node graph with parameter overrides and return stats",
            evaluate_op,
        )
        .example_after(
            [("procedural.set_graph", sample_graph.clone())],
            json!({"graph": "fence"}),
        ),
        Operation::edit(
            "procedural.bind",
            "Bind an entity to a procedural node graph for evaluated geometry and instances",
            bind_op,
        )
        .example_after(
            [
                ("scene.create", json!({"id": "fence", "kind": "empty"})),
                ("procedural.set_graph", sample_graph.clone()),
            ],
            json!({"entity": "fence", "graph": "fence"}),
        ),
        Operation::edit(
            "procedural.realize",
            "Realize an entity's bound procedural geometry and instances into a mesh asset",
            realize_op,
        )
        .example_after(
            [
                ("scene.create", json!({"id": "fence", "kind": "empty"})),
                ("procedural.set_graph", sample_graph),
                (
                    "procedural.bind",
                    json!({"entity": "fence", "graph": "fence"}),
                ),
            ],
            json!({"entity": "fence"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- EvaluatedScene integration ----

fn mat4_rows(m: DMat4) -> [[f64; 4]; 4] {
    m.transpose().to_cols_array_2d()
}

fn evaluate_scene_bindings(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    if scene.procedural_bindings.is_empty() {
        return Ok(());
    }
    for (entity_id, binding) in &scene.procedural_bindings {
        let Some(graph) = scene.procedural_graphs.get(&binding.graph) else {
            return Err(Error::new(
                Code::ProceduralNotFound,
                "",
                format!("missing procedural graph {}", quoted(&binding.graph)),
            ));
        };
        let geom = evaluate_graph(graph, &binding.params)?;
        if geom.total_faces() > MAX_FACES {
            return Err(Error::new(
                Code::ProceduralLimitExceeded,
                "",
                format!("procedural entity {entity_id} exceeds face limit {MAX_FACES}"),
            ));
        }
        if geom.instances.len() as u64 > MAX_INSTANCES {
            return Err(Error::new(
                Code::ProceduralLimitExceeded,
                "",
                format!("procedural entity {entity_id} exceeds instance limit {MAX_INSTANCES}"),
            ));
        }
        let Some(base_el) = evaluated.elements.get(entity_id).cloned() else {
            continue;
        };
        let existing_material = match &base_el.content {
            EntityKind::Mesh { material, .. } => material.clone(),
            _ => None,
        };
        let entity_world = base_el.world_matrix();
        if let Some(mesh) = geom.mesh {
            let mesh_key = format!("__proc_{entity_id}");
            evaluated.meshes.insert(
                mesh_key.clone(),
                EvaluatedMesh {
                    mesh: MeshHandle::from_topology(mesh, None),
                    previous_positions: None,
                },
            );
            if let Some(el) = evaluated.elements.get_mut(entity_id) {
                el.content = EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_key },
                    material: existing_material.clone(),
                };
            }
        } else if let Some(el) = evaluated.elements.get_mut(entity_id) {
            el.content = EntityKind::Empty;
        }
        let proto_keys: Vec<String> = geom
            .prototypes
            .into_iter()
            .enumerate()
            .map(|(i, proto)| {
                let key = format!("__proc_proto_{entity_id}_{i}");
                evaluated.meshes.insert(
                    key.clone(),
                    EvaluatedMesh {
                        mesh: MeshHandle::from_topology(proto, None),
                        previous_positions: None,
                    },
                );
                key
            })
            .collect();
        for (i, inst) in geom.instances.into_iter().enumerate() {
            let Some(proto_key) = proto_keys.get(inst.prototype) else {
                continue;
            };
            let placed = entity_world * inst.transform;
            let child_id = format!("{entity_id}/inst_{i}");
            evaluated.elements.insert(
                child_id,
                Element {
                    entity: entity_id.clone(),
                    name: Arc::from(format!("{entity_id}_inst_{i}").as_str()),
                    parent: Some(entity_id.clone()),
                    local: mat4_rows(inst.transform),
                    world: mat4_rows(placed),
                    previous_world: None,
                    visible: base_el.visible,
                    content: EntityKind::Mesh {
                        geometry: Geometry::Asset {
                            id: proto_key.clone(),
                        },
                        material: existing_material.clone(),
                    },
                },
            );
        }
    }
    Ok(())
}

// ---- 1. procedural.set_graph ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetGraphInput {
    /// Graph ID (1..=128 of `A-Z a-z 0-9 _ -`).
    #[schemars(length(min = 1, max = 128))]
    graph: String,
    /// Graph format version (must be 1).
    version: u32,
    /// Node definitions in the graph.
    nodes: Vec<NodeDef>,
    /// Directed socket links connecting nodes.
    #[serde(default)]
    links: Vec<LinkDef>,
    /// Exposed input parameter definitions.
    #[serde(default)]
    inputs: BTreeMap<String, GraphInputDef>,
    /// Exposed output definitions.
    #[serde(default)]
    outputs: BTreeMap<String, GraphOutputDef>,
}

#[derive(Serialize, JsonSchema)]
struct SetGraphOutput {
    graph: String,
    version: u32,
    node_count: usize,
    link_count: usize,
    input_count: usize,
    output_count: usize,
}

fn set_graph_op(cx: &mut EditContext, input: SetGraphInput) -> Result<SetGraphOutput> {
    check_new_id("/graph", &input.graph)?;
    let graph = ProceduralGraph {
        version: input.version,
        nodes: input.nodes,
        links: input.links,
        inputs: input.inputs,
        outputs: input.outputs,
    };
    validate_graph(&graph)?;
    let out = SetGraphOutput {
        graph: input.graph.clone(),
        version: graph.version,
        node_count: graph.nodes.len(),
        link_count: graph.links.len(),
        input_count: graph.inputs.len(),
        output_count: graph.outputs.len(),
    };
    cx.scene_mut().procedural_graphs.insert(input.graph, graph);
    Ok(out)
}

// ---- 2. procedural.nodes ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodesInput {
    /// Case-insensitive substring filter across node type, category, and summary.
    search: Option<String>,
    /// Optional exact category filter.
    category: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct NodesOutput {
    total: usize,
    nodes: Vec<NodeInfo>,
}

fn nodes_op(_: &mut QueryContext, input: NodesInput) -> Result<NodesOutput> {
    let nodes = list_nodes(input.search.as_deref(), input.category.as_deref());
    Ok(NodesOutput {
        total: nodes.len(),
        nodes,
    })
}

// ---- 3. procedural.evaluate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EvaluateInput {
    /// ID of the stored procedural graph.
    graph: String,
    /// Optional parameter overrides keyed by graph input name.
    #[serde(default)]
    params: BTreeMap<String, Value>,
}

#[derive(Serialize, JsonSchema)]
struct EvaluateOutput {
    graph: String,
    vertices: usize,
    edges: usize,
    faces: usize,
    corners: usize,
    instances: usize,
    points: usize,
    bounds: Option<[[f64; 3]; 2]>,
    sha256: String,
}

fn evaluate_op(cx: &mut QueryContext, input: EvaluateInput) -> Result<EvaluateOutput> {
    let scene = cx.scene()?;
    let graph = scene.procedural_graphs.get(&input.graph).ok_or_else(|| {
        Error::new(
            Code::ProceduralNotFound,
            "/graph",
            format!("procedural graph {} does not exist", quoted(&input.graph)),
        )
    })?;
    let geom = evaluate_graph(graph, &input.params)?;
    let (vertices, edges, faces, corners) = match &geom.mesh {
        Some(m) => (
            m.count(Domain::Vertex),
            m.count(Domain::Edge),
            m.count(Domain::Face),
            m.count(Domain::Corner),
        ),
        None => (0, 0, 0, 0),
    };
    let bounds = geom.bounds();
    let sha256 = geom.content_sha256();
    Ok(EvaluateOutput {
        graph: input.graph,
        vertices,
        edges,
        faces,
        corners,
        instances: geom.instances.len(),
        points: geom.points.len(),
        bounds,
        sha256,
    })
}

// ---- 4. procedural.bind ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BindInput {
    /// Entity ID to bind.
    entity: String,
    /// Procedural graph ID to bind.
    graph: String,
    /// Optional parameter overrides keyed by graph input name.
    #[serde(default)]
    params: BTreeMap<String, Value>,
}

#[derive(Serialize, JsonSchema)]
struct BindOutput {
    entity: String,
    graph: String,
    vertices: usize,
    faces: usize,
    instances: usize,
    sha256: String,
}

fn bind_op(cx: &mut EditContext, input: BindInput) -> Result<BindOutput> {
    if !cx.scene().entities.contains_key(&input.entity) {
        return Err(unknown_entity(cx.scene(), "/entity", &input.entity));
    }
    let graph = cx
        .scene()
        .procedural_graphs
        .get(&input.graph)
        .ok_or_else(|| {
            Error::new(
                Code::ProceduralNotFound,
                "/graph",
                format!("procedural graph {} does not exist", quoted(&input.graph)),
            )
        })?
        .clone();
    let geom = evaluate_graph(&graph, &input.params)?;
    let (vertices, faces) = match &geom.mesh {
        Some(m) => (m.count(Domain::Vertex), m.count(Domain::Face)),
        None => (0, 0),
    };
    let instances = geom.instances.len();
    let sha256 = geom.content_sha256();
    cx.scene_mut().procedural_bindings.insert(
        input.entity.clone(),
        ProceduralBinding {
            graph: input.graph.clone(),
            params: input.params,
        },
    );
    Ok(BindOutput {
        entity: input.entity,
        graph: input.graph,
        vertices,
        faces,
        instances,
        sha256,
    })
}

// ---- 5. procedural.realize ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RealizeInput {
    /// Bound entity ID to realize.
    entity: String,
    /// Optional output mesh asset ID (defaults to `entity`).
    mesh: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct RealizeOutput {
    entity: String,
    mesh: String,
    asset: String,
    vertices: usize,
    edges: usize,
    faces: usize,
    corners: usize,
    realized_instances: usize,
    sha256: String,
}

fn realize_op(cx: &mut EditContext, input: RealizeInput) -> Result<RealizeOutput> {
    if !cx.scene().entities.contains_key(&input.entity) {
        return Err(unknown_entity(cx.scene(), "/entity", &input.entity));
    }
    let binding = cx
        .scene()
        .procedural_bindings
        .get(&input.entity)
        .ok_or_else(|| {
            Error::new(
                Code::ProceduralInvalidGraph,
                "/entity",
                format!(
                    "entity {} has no procedural graph binding",
                    quoted(&input.entity)
                ),
            )
        })?
        .clone();
    let graph = cx
        .scene()
        .procedural_graphs
        .get(&binding.graph)
        .ok_or_else(|| {
            Error::new(
                Code::ProceduralNotFound,
                "/entity",
                format!("procedural graph {} does not exist", quoted(&binding.graph)),
            )
        })?
        .clone();
    let mesh_id = input.mesh.unwrap_or_else(|| input.entity.clone());
    check_new_id("/mesh", &mesh_id)?;

    if cx.scene().mesh_assets.contains_key(&mesh_id) {
        let used_by_other = cx.scene().entities.iter().any(|(eid, entity)| {
            eid != &input.entity
                && matches!(
                    &entity.content,
                    EntityKind::Mesh {
                        geometry: Geometry::Asset { id },
                        ..
                    } if id == &mesh_id
                )
        });
        let owned_by_self = matches!(
            &cx.scene().entities[&input.entity].content,
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } if id == &mesh_id
        );
        if used_by_other || !owned_by_self {
            return Err(Error::new(
                Code::MeshAlreadyExists,
                "/mesh",
                format!(
                    "mesh asset {} already exists and is not exclusively owned by entity {}",
                    quoted(&mesh_id),
                    quoted(&input.entity)
                ),
            ));
        }
    }

    let geom = evaluate_graph(&graph, &binding.params)?;
    let sha256 = geom.content_sha256();
    let (mesh, realized_instances) = realize_to_mesh(&geom)?;
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let handle = MeshHandle::from_topology(mesh, None);
    let asset = handle.id().to_string();

    let scene = cx.scene_mut();
    scene.mesh_assets.insert(mesh_id.clone(), handle);
    let existing_material = match &scene.entities[&input.entity].content {
        EntityKind::Mesh { material, .. } => material.clone(),
        _ => None,
    };
    if let Some(entity) = scene.entities.get_mut(&input.entity) {
        entity.content = EntityKind::Mesh {
            geometry: Geometry::Asset {
                id: mesh_id.clone(),
            },
            material: existing_material,
        };
    }
    scene.procedural_bindings.remove(&input.entity);

    Ok(RealizeOutput {
        entity: input.entity,
        mesh: mesh_id,
        asset,
        vertices,
        edges,
        faces,
        corners,
        realized_instances,
        sha256,
    })
}
