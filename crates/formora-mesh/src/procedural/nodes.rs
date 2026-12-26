//! Procedural node catalog (37 nodes) and static graph validator / topological sorter.
use formora_core::error::{Code, Error, did_you_mean, quoted};
use formora_core::operation::Result;
use formora_core::procedural::{
    GRAPH_VERSION, MAX_LINKS, MAX_NODES, MAX_REPEAT_ITERATIONS, NodeDef, ProceduralGraph,
    SocketType,
};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Socket descriptor exposed by `procedural.nodes`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SocketInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub socket_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    pub multi: bool,
    pub description: String,
}

/// Complete node descriptor exposed by `procedural.nodes`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct NodeInfo {
    #[serde(rename = "type")]
    pub node_type: String,
    pub category: String,
    pub summary: String,
    pub inputs: Vec<SocketInfo>,
    pub outputs: Vec<SocketInfo>,
    pub example: Value,
}

#[derive(Clone, Copy)]
enum SpecType {
    Fixed(SocketType),
    /// Output type is determined by the node's own inputs (e.g. `graph_input`, `named_attribute`, `switch`).
    Dynamic,
}

struct SocketSpec {
    name: &'static str,
    ty: SpecType,
    default: fn() -> Option<Value>,
    multi: bool,
    description: &'static str,
}

struct NodeSpec {
    node_type: &'static str,
    category: &'static str,
    summary: &'static str,
    inputs: &'static [SocketSpec],
    outputs: &'static [SocketSpec],
    example: fn() -> Value,
}

fn none() -> Option<Value> {
    None
}
fn d_zero_f() -> Option<Value> {
    Some(json!(0.0))
}
fn d_one_f() -> Option<Value> {
    Some(json!(1.0))
}
fn d_two_f() -> Option<Value> {
    Some(json!(2.0))
}
fn d_eps() -> Option<Value> {
    Some(json!(1e-9))
}
fn d_zero_i() -> Option<Value> {
    Some(json!(0))
}
fn d_one_i() -> Option<Value> {
    Some(json!(1))
}
fn d_two_i() -> Option<Value> {
    Some(json!(2))
}
fn d_three_i() -> Option<Value> {
    Some(json!(3))
}
fn d_eight_i() -> Option<Value> {
    Some(json!(8))
}
fn d_ten_i() -> Option<Value> {
    Some(json!(10))
}
fn d_sixteen_i() -> Option<Value> {
    Some(json!(16))
}
fn d_hundred_i() -> Option<Value> {
    Some(json!(100))
}
fn d_true() -> Option<Value> {
    Some(json!(true))
}
fn d_false() -> Option<Value> {
    Some(json!(false))
}
fn d_vec_zero() -> Option<Value> {
    Some(json!([0.0, 0.0, 0.0]))
}
fn d_vec_one() -> Option<Value> {
    Some(json!([1.0, 1.0, 1.0]))
}
fn d_vec_two() -> Option<Value> {
    Some(json!([2.0, 2.0, 2.0]))
}
fn d_vec_unit_z() -> Option<Value> {
    Some(json!([0.0, 0.0, 1.0]))
}
fn d_empty_s() -> Option<Value> {
    Some(json!(""))
}
fn d_add() -> Option<Value> {
    Some(json!("add"))
}
fn d_gt() -> Option<Value> {
    Some(json!("greater_than"))
}
fn d_union() -> Option<Value> {
    Some(json!("union"))
}
fn d_vertex() -> Option<Value> {
    Some(json!("vertex"))
}
fn d_float_s() -> Option<Value> {
    Some(json!("float"))
}
fn d_geometry_s() -> Option<Value> {
    Some(json!("geometry"))
}
fn d_transform_s() -> Option<Value> {
    Some(json!("transform"))
}

const fn s_in(
    name: &'static str,
    ty: SocketType,
    default: fn() -> Option<Value>,
    multi: bool,
    description: &'static str,
) -> SocketSpec {
    SocketSpec {
        name,
        ty: SpecType::Fixed(ty),
        default,
        multi,
        description,
    }
}

const fn s_in_dyn(name: &'static str, description: &'static str) -> SocketSpec {
    SocketSpec {
        name,
        ty: SpecType::Dynamic,
        default: none,
        multi: false,
        description,
    }
}

const fn s_out(name: &'static str, ty: SocketType, description: &'static str) -> SocketSpec {
    SocketSpec {
        name,
        ty: SpecType::Fixed(ty),
        default: none,
        multi: false,
        description,
    }
}

const fn s_out_dyn(name: &'static str, description: &'static str) -> SocketSpec {
    SocketSpec {
        name,
        ty: SpecType::Dynamic,
        default: none,
        multi: false,
        description,
    }
}

fn ex_simple(node_type: &str, inputs: Value) -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "n0", "type": node_type, "inputs": inputs },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "n0", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}

fn ex_cube_op(op_type: &str, inputs: Value) -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "cube", "type": "cube", "inputs": { "size": [1.0, 1.0, 1.0] } },
            { "id": "op", "type": op_type, "inputs": inputs },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "cube", "from_socket": "geometry", "to_node": "op", "to_socket": "geometry" },
            { "from_node": "op", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}

fn ex_graph_input() -> Value {
    json!({
        "version": 1,
        "inputs": { "size": { "type": "float", "default": 2.0 } },
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "in_s", "type": "graph_input", "inputs": { "name": "size" } },
            { "id": "grid", "type": "grid" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "in_s", "from_socket": "value", "to_node": "grid", "to_socket": "size_x" },
            { "from_node": "grid", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}

fn ex_group_output() -> Value {
    ex_simple("cube", json!({ "size": [1.0, 1.0, 1.0] }))
}
fn ex_cube() -> Value {
    ex_simple("cube", json!({ "size": [1.0, 1.0, 1.0] }))
}
fn ex_grid() -> Value {
    ex_simple(
        "grid",
        json!({ "size_x": 2.0, "size_y": 2.0, "vertices_x": 3, "vertices_y": 3 }),
    )
}
fn ex_plane() -> Value {
    ex_simple(
        "plane",
        json!({ "size_x": 1.0, "size_y": 1.0, "cuts_x": 0, "cuts_y": 0 }),
    )
}
fn ex_ico_sphere() -> Value {
    ex_simple("ico_sphere", json!({ "radius": 1.0, "level": 1 }))
}
fn ex_uv_sphere() -> Value {
    ex_simple(
        "uv_sphere",
        json!({ "radius": 1.0, "segments": 12, "rings": 6 }),
    )
}
fn ex_cylinder() -> Value {
    ex_simple(
        "cylinder",
        json!({ "radius": 0.5, "height": 2.0, "segments": 12 }),
    )
}
fn ex_cone() -> Value {
    ex_simple(
        "cone",
        json!({ "radius": 0.5, "top_radius": 0.0, "height": 2.0, "segments": 12 }),
    )
}
fn ex_line() -> Value {
    ex_simple(
        "line",
        json!({ "count": 5, "start": [0.0, 0.0, 0.0], "end": [0.0, 0.0, 2.0] }),
    )
}
fn ex_transform() -> Value {
    ex_cube_op(
        "transform_geometry",
        json!({ "translation": [1.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.5], "scale": [1.0, 1.0, 2.0] }),
    )
}
fn ex_join() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "a", "type": "cube", "inputs": { "size": [1.0, 1.0, 1.0] } },
            { "id": "b", "type": "ico_sphere", "inputs": { "radius": 0.5, "level": 1 } },
            { "id": "j", "type": "join_geometry" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "a", "from_socket": "geometry", "to_node": "j", "to_socket": "geometry" },
            { "from_node": "b", "from_socket": "geometry", "to_node": "j", "to_socket": "geometry" },
            { "from_node": "j", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_boolean() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "a", "type": "cube", "inputs": { "size": [2.0, 2.0, 2.0] } },
            { "id": "b_raw", "type": "cube", "inputs": { "size": [1.0, 1.0, 3.0] } },
            { "id": "b", "type": "transform_geometry", "inputs": { "translation": [0.5, 0.0, 0.0] } },
            { "id": "bool", "type": "mesh_boolean", "inputs": { "operation": "difference" } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "b_raw", "from_socket": "geometry", "to_node": "b", "to_socket": "geometry" },
            { "from_node": "a", "from_socket": "geometry", "to_node": "bool", "to_socket": "target" },
            { "from_node": "b", "from_socket": "geometry", "to_node": "bool", "to_socket": "tool" },
            { "from_node": "bool", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_extrude() -> Value {
    ex_cube_op("extrude_mesh", json!({ "offset_scale": 0.25 }))
}
fn ex_subdivide() -> Value {
    ex_cube_op("subdivide_mesh", json!({ "cuts": 1 }))
}
fn ex_set_position() -> Value {
    ex_cube_op("set_position", json!({ "offset": [0.0, 0.0, 1.0] }))
}
fn ex_realize_instances() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "grid", "inputs": { "vertices_x": 2, "vertices_y": 2 } },
            { "id": "c", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
            { "id": "i", "type": "instance_on_points" },
            { "id": "r", "type": "realize_instances" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "i", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "i", "to_socket": "instance" },
            { "from_node": "i", "from_socket": "instances", "to_node": "r", "to_socket": "geometry" },
            { "from_node": "r", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_distribute_points() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "p", "type": "plane", "inputs": { "size_x": 2.0, "size_y": 2.0 } },
            { "id": "d", "type": "distribute_points_on_faces", "inputs": { "count": 20, "seed": 7 } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "p", "from_socket": "geometry", "to_node": "d", "to_socket": "geometry" },
            { "from_node": "d", "from_socket": "points", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_mesh_to_points() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "c", "type": "cube" },
            { "id": "p", "type": "mesh_to_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "c", "from_socket": "geometry", "to_node": "p", "to_socket": "geometry" },
            { "from_node": "p", "from_socket": "points", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_instance_on_points() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "grid", "inputs": { "vertices_x": 2, "vertices_y": 2 } },
            { "id": "c", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
            { "id": "i", "type": "instance_on_points" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "i", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "i", "to_socket": "instance" },
            { "from_node": "i", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_instance_op(op_type: &str, inputs: Value) -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "grid", "inputs": { "vertices_x": 2, "vertices_y": 2 } },
            { "id": "c", "type": "cube", "inputs": { "size": [0.5, 0.5, 0.5] } },
            { "id": "i", "type": "instance_on_points" },
            { "id": "op", "type": op_type, "inputs": inputs },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "i", "to_socket": "points" },
            { "from_node": "c", "from_socket": "geometry", "to_node": "i", "to_socket": "instance" },
            { "from_node": "i", "from_socket": "instances", "to_node": "op", "to_socket": "instances" },
            { "from_node": "op", "from_socket": "instances", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_translate_instances() -> Value {
    ex_instance_op(
        "translate_instances",
        json!({ "translation": [0.0, 0.0, 1.0] }),
    )
}
fn ex_rotate_instances() -> Value {
    ex_instance_op("rotate_instances", json!({ "rotation": [0.0, 0.0, 0.5] }))
}
fn ex_scale_instances() -> Value {
    ex_instance_op("scale_instances", json!({ "scale": [1.0, 1.0, 2.0] }))
}
fn ex_field_vec(node_type: &str, out_socket: &str) -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "f", "type": node_type },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "f", "from_socket": out_socket, "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_position() -> Value {
    ex_field_vec("position", "position")
}
fn ex_normal() -> Value {
    ex_field_vec("normal", "normal")
}
fn ex_index() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "idx", "type": "index" },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "idx", "from_socket": "index", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_store_attr() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "st", "type": "store_named_attribute", "inputs": { "name": "height", "domain": "vertex", "data_type": "float", "value": 1.5 } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "st", "to_socket": "geometry" },
            { "from_node": "st", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_named_attr() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "st", "type": "store_named_attribute", "inputs": { "name": "h", "domain": "vertex", "data_type": "float", "value": 1.0 } },
            { "id": "na", "type": "named_attribute", "inputs": { "name": "h", "data_type": "float" } },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "st", "to_socket": "geometry" },
            { "from_node": "st", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "na", "from_socket": "attribute", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_scalar_to_z(node_type: &str, inputs: Value, out_socket: &str) -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "f", "type": node_type, "inputs": inputs },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "f", "from_socket": out_socket, "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_math() -> Value {
    ex_scalar_to_z("math", json!({ "operation": "sin", "a": 1.0 }), "value")
}
fn ex_vector_math() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "vm", "type": "vector_math", "inputs": { "operation": "add", "a": [0.0, 0.0, 1.0], "b": [1.0, 0.0, 0.0] } },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "vm", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_combine_xyz() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "comb", "type": "combine_xyz", "inputs": { "z": 1.0 } },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_separate_xyz() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "pos", "type": "position" },
            { "id": "sep", "type": "separate_xyz" },
            { "id": "comb", "type": "combine_xyz" },
            { "id": "sp", "type": "set_position" },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "pos", "from_socket": "position", "to_node": "sep", "to_socket": "vector" },
            { "from_node": "sep", "from_socket": "x", "to_node": "comb", "to_socket": "z" },
            { "from_node": "comb", "from_socket": "vector", "to_node": "sp", "to_socket": "offset" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_random_value() -> Value {
    ex_scalar_to_z(
        "random_value",
        json!({ "min": 0.0, "max": 1.0, "seed": 42 }),
        "value",
    )
}
fn ex_noise_texture() -> Value {
    ex_scalar_to_z(
        "noise_texture",
        json!({ "scale": 2.0, "detail": 3, "seed": 7 }),
        "fac",
    )
}
fn ex_compare() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "g", "type": "plane" },
            { "id": "cmp", "type": "compare", "inputs": { "operation": "greater_than", "a": 2.0, "b": 1.0 } },
            { "id": "sp", "type": "set_position", "inputs": { "offset": [0.0, 0.0, 1.0] } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "g", "from_socket": "geometry", "to_node": "sp", "to_socket": "geometry" },
            { "from_node": "cmp", "from_socket": "result", "to_node": "sp", "to_socket": "selection" },
            { "from_node": "sp", "from_socket": "geometry", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_switch() -> Value {
    json!({
        "version": 1,
        "inputs": {},
        "outputs": { "geometry": { "type": "geometry" } },
        "nodes": [
            { "id": "a", "type": "cube" },
            { "id": "b", "type": "ico_sphere", "inputs": { "level": 1 } },
            { "id": "sw", "type": "switch", "inputs": { "data_type": "geometry", "switch": true } },
            { "id": "out", "type": "group_output" }
        ],
        "links": [
            { "from_node": "a", "from_socket": "geometry", "to_node": "sw", "to_socket": "false" },
            { "from_node": "b", "from_socket": "geometry", "to_node": "sw", "to_socket": "true" },
            { "from_node": "sw", "from_socket": "output", "to_node": "out", "to_socket": "geometry" }
        ]
    })
}
fn ex_repeat() -> Value {
    ex_cube_op(
        "repeat",
        json!({ "iterations": 3, "translation": [2.0, 0.0, 0.0], "mode": "array" }),
    )
}

static NODE_CATALOG: &[NodeSpec] = &[
    // io (2)
    NodeSpec {
        node_type: "graph_input",
        category: "io",
        summary: "Read an exposed graph input parameter by name",
        inputs: &[s_in(
            "name",
            SocketType::String,
            d_empty_s,
            false,
            "Parameter name from graph.inputs",
        )],
        outputs: &[s_out_dyn(
            "value",
            "Parameter value typed by graph.inputs[name].type",
        )],
        example: ex_graph_input,
    },
    NodeSpec {
        node_type: "group_output",
        category: "io",
        summary: "Terminal output geometry node of the procedural graph",
        inputs: &[s_in(
            "geometry",
            SocketType::Geometry,
            none,
            false,
            "Output geometry",
        )],
        outputs: &[s_out("geometry", SocketType::Geometry, "Output geometry")],
        example: ex_group_output,
    },
    // primitive (8)
    NodeSpec {
        node_type: "cube",
        category: "primitive",
        summary: "Create a centered axis-aligned cube mesh (8 vertices, 6 quad faces)",
        inputs: &[s_in(
            "size",
            SocketType::Vec3,
            d_vec_two,
            false,
            "Box extents [x, y, z] in metres",
        )],
        outputs: &[s_out("geometry", SocketType::Geometry, "Cube mesh")],
        example: ex_cube,
    },
    NodeSpec {
        node_type: "grid",
        category: "primitive",
        summary: "Create an XY grid mesh with vertices_x by vertices_y vertices",
        inputs: &[
            s_in(
                "size_x",
                SocketType::Float,
                d_two_f,
                false,
                "Width along X in metres",
            ),
            s_in(
                "size_y",
                SocketType::Float,
                d_two_f,
                false,
                "Depth along Y in metres",
            ),
            s_in(
                "vertices_x",
                SocketType::Int,
                d_three_i,
                false,
                "Vertex count along X (>= 1)",
            ),
            s_in(
                "vertices_y",
                SocketType::Int,
                d_three_i,
                false,
                "Vertex count along Y (>= 1)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Grid mesh")],
        example: ex_grid,
    },
    NodeSpec {
        node_type: "plane",
        category: "primitive",
        summary: "Create a centered XY plane mesh with optional interior cuts",
        inputs: &[
            s_in(
                "size_x",
                SocketType::Float,
                d_one_f,
                false,
                "Width along X in metres",
            ),
            s_in(
                "size_y",
                SocketType::Float,
                d_one_f,
                false,
                "Depth along Y in metres",
            ),
            s_in(
                "cuts_x",
                SocketType::Int,
                d_zero_i,
                false,
                "Interior cuts along X",
            ),
            s_in(
                "cuts_y",
                SocketType::Int,
                d_zero_i,
                false,
                "Interior cuts along Y",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Plane mesh")],
        example: ex_plane,
    },
    NodeSpec {
        node_type: "ico_sphere",
        category: "primitive",
        summary: "Create a centered geodesic icosphere mesh",
        inputs: &[
            s_in(
                "radius",
                SocketType::Float,
                d_one_f,
                false,
                "Sphere radius in metres",
            ),
            s_in(
                "level",
                SocketType::Int,
                d_two_i,
                false,
                "Subdivision level (1..=6)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Icosphere mesh")],
        example: ex_ico_sphere,
    },
    NodeSpec {
        node_type: "uv_sphere",
        category: "primitive",
        summary: "Create a centered Z-up UV sphere mesh",
        inputs: &[
            s_in(
                "radius",
                SocketType::Float,
                d_one_f,
                false,
                "Sphere radius in metres",
            ),
            s_in(
                "segments",
                SocketType::Int,
                d_sixteen_i,
                false,
                "Longitude segments (>= 3)",
            ),
            s_in(
                "rings",
                SocketType::Int,
                d_eight_i,
                false,
                "Latitude rings (>= 2)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "UV sphere mesh")],
        example: ex_uv_sphere,
    },
    NodeSpec {
        node_type: "cylinder",
        category: "primitive",
        summary: "Create a centered Z-up closed cylinder mesh",
        inputs: &[
            s_in(
                "radius",
                SocketType::Float,
                d_one_f,
                false,
                "Radius in metres",
            ),
            s_in(
                "height",
                SocketType::Float,
                d_two_f,
                false,
                "Height along Z in metres",
            ),
            s_in(
                "segments",
                SocketType::Int,
                d_sixteen_i,
                false,
                "Radial segments (>= 3)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Cylinder mesh")],
        example: ex_cylinder,
    },
    NodeSpec {
        node_type: "cone",
        category: "primitive",
        summary: "Create a centered Z-up cone or frustum mesh",
        inputs: &[
            s_in(
                "radius",
                SocketType::Float,
                d_one_f,
                false,
                "Bottom radius in metres",
            ),
            s_in(
                "top_radius",
                SocketType::Float,
                d_zero_f,
                false,
                "Top radius in metres",
            ),
            s_in(
                "height",
                SocketType::Float,
                d_two_f,
                false,
                "Height along Z in metres",
            ),
            s_in(
                "segments",
                SocketType::Int,
                d_sixteen_i,
                false,
                "Radial segments (>= 3)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Cone mesh")],
        example: ex_cone,
    },
    NodeSpec {
        node_type: "line",
        category: "primitive",
        summary: "Create a wire polyline with count evenly spaced vertices between start and end",
        inputs: &[
            s_in(
                "count",
                SocketType::Int,
                d_ten_i,
                false,
                "Number of vertices (>= 1)",
            ),
            s_in(
                "start",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Start position [x, y, z]",
            ),
            s_in(
                "end",
                SocketType::Vec3,
                d_vec_unit_z,
                false,
                "End position [x, y, z]",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Wire line mesh")],
        example: ex_line,
    },
    // geometry (7)
    NodeSpec {
        node_type: "transform_geometry",
        category: "geometry",
        summary: "Apply translation, Euler XYZ rotation (radians), and scale to geometry",
        inputs: &[
            s_in(
                "geometry",
                SocketType::Geometry,
                none,
                false,
                "Input geometry",
            ),
            s_in(
                "translation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Translation [x, y, z] in metres",
            ),
            s_in(
                "rotation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Euler XYZ rotation in radians",
            ),
            s_in(
                "scale",
                SocketType::Vec3,
                d_vec_one,
                false,
                "Scale [x, y, z]",
            ),
        ],
        outputs: &[s_out(
            "geometry",
            SocketType::Geometry,
            "Transformed geometry",
        )],
        example: ex_transform,
    },
    NodeSpec {
        node_type: "join_geometry",
        category: "geometry",
        summary: "Merge multiple geometry inputs into one geometry container",
        inputs: &[s_in(
            "geometry",
            SocketType::Geometry,
            none,
            true,
            "Geometries to join (multi-input)",
        )],
        outputs: &[s_out("geometry", SocketType::Geometry, "Joined geometry")],
        example: ex_join,
    },
    NodeSpec {
        node_type: "mesh_boolean",
        category: "geometry",
        summary: "Compute exact CSG union, difference, or intersect on two closed meshes",
        inputs: &[
            s_in("target", SocketType::Geometry, none, false, "Target mesh"),
            s_in("tool", SocketType::Geometry, none, false, "Tool mesh"),
            s_in(
                "operation",
                SocketType::String,
                d_union,
                false,
                "union, difference, or intersect",
            ),
        ],
        outputs: &[s_out(
            "geometry",
            SocketType::Geometry,
            "Boolean result mesh",
        )],
        example: ex_boolean,
    },
    NodeSpec {
        node_type: "extrude_mesh",
        category: "geometry",
        summary: "Extrude every face of a mesh along its outward normal by offset_scale",
        inputs: &[
            s_in("geometry", SocketType::Geometry, none, false, "Input mesh"),
            s_in(
                "offset_scale",
                SocketType::Float,
                d_one_f,
                false,
                "Extrusion distance along face normal",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Extruded mesh")],
        example: ex_extrude,
    },
    NodeSpec {
        node_type: "subdivide_mesh",
        category: "geometry",
        summary: "Subdivide every face of a mesh planarly with cuts per edge",
        inputs: &[
            s_in("geometry", SocketType::Geometry, none, false, "Input mesh"),
            s_in(
                "cuts",
                SocketType::Int,
                d_one_i,
                false,
                "Cuts per edge (1..=8)",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Subdivided mesh")],
        example: ex_subdivide,
    },
    NodeSpec {
        node_type: "set_position",
        category: "geometry",
        summary: "Evaluate position and offset fields per vertex or point with optional boolean mask",
        inputs: &[
            s_in(
                "geometry",
                SocketType::Geometry,
                none,
                false,
                "Input geometry",
            ),
            s_in(
                "selection",
                SocketType::Bool,
                d_true,
                false,
                "Per-element selection mask",
            ),
            s_in(
                "position",
                SocketType::Vec3,
                none,
                false,
                "Absolute position override field",
            ),
            s_in(
                "offset",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Displacement offset field",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Modified geometry")],
        example: ex_set_position,
    },
    NodeSpec {
        node_type: "realize_instances",
        category: "geometry",
        summary: "Convert all instances into concrete mesh geometry",
        inputs: &[s_in(
            "geometry",
            SocketType::Geometry,
            none,
            false,
            "Geometry containing instances",
        )],
        outputs: &[s_out("geometry", SocketType::Geometry, "Realized mesh")],
        example: ex_realize_instances,
    },
    // points (2)
    NodeSpec {
        node_type: "distribute_points_on_faces",
        category: "points",
        summary: "Scatter/distribute points deterministically across mesh faces using an explicit seed",
        inputs: &[
            s_in("geometry", SocketType::Geometry, none, false, "Source mesh"),
            s_in(
                "count",
                SocketType::Int,
                d_hundred_i,
                false,
                "Number of points to scatter",
            ),
            s_in(
                "seed",
                SocketType::Int,
                d_zero_i,
                false,
                "Explicit deterministic RNG seed",
            ),
        ],
        outputs: &[s_out("points", SocketType::Geometry, "Point cloud")],
        example: ex_distribute_points,
    },
    NodeSpec {
        node_type: "mesh_to_points",
        category: "points",
        summary: "Convert mesh vertices into a point cloud preserving positions and normals",
        inputs: &[s_in(
            "geometry",
            SocketType::Geometry,
            none,
            false,
            "Source mesh",
        )],
        outputs: &[s_out("points", SocketType::Geometry, "Point cloud")],
        example: ex_mesh_to_points,
    },
    // instance (4)
    NodeSpec {
        node_type: "instance_on_points",
        category: "instance",
        summary: "Place instance geometry at every point or mesh vertex with optional mask, rotation, and scale",
        inputs: &[
            s_in(
                "points",
                SocketType::Geometry,
                none,
                false,
                "Point cloud or mesh providing instance points",
            ),
            s_in(
                "instance",
                SocketType::Geometry,
                none,
                false,
                "Geometry prototype to instance",
            ),
            s_in(
                "selection",
                SocketType::Bool,
                d_true,
                false,
                "Per-point selection mask",
            ),
            s_in(
                "rotation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Per-point Euler XYZ rotation (radians)",
            ),
            s_in(
                "scale",
                SocketType::Vec3,
                d_vec_one,
                false,
                "Per-point scale [x, y, z]",
            ),
        ],
        outputs: &[s_out(
            "instances",
            SocketType::Geometry,
            "Instance collection",
        )],
        example: ex_instance_on_points,
    },
    NodeSpec {
        node_type: "translate_instances",
        category: "instance",
        summary: "Translate each instance by a per-instance vector field",
        inputs: &[
            s_in(
                "instances",
                SocketType::Geometry,
                none,
                false,
                "Input instances",
            ),
            s_in(
                "selection",
                SocketType::Bool,
                d_true,
                false,
                "Per-instance selection mask",
            ),
            s_in(
                "translation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Translation offset field [x, y, z]",
            ),
        ],
        outputs: &[s_out(
            "instances",
            SocketType::Geometry,
            "Translated instances",
        )],
        example: ex_translate_instances,
    },
    NodeSpec {
        node_type: "rotate_instances",
        category: "instance",
        summary: "Rotate each instance by a per-instance Euler XYZ radians field",
        inputs: &[
            s_in(
                "instances",
                SocketType::Geometry,
                none,
                false,
                "Input instances",
            ),
            s_in(
                "selection",
                SocketType::Bool,
                d_true,
                false,
                "Per-instance selection mask",
            ),
            s_in(
                "rotation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Euler XYZ rotation field in radians",
            ),
        ],
        outputs: &[s_out(
            "instances",
            SocketType::Geometry,
            "Rotated instances",
        )],
        example: ex_rotate_instances,
    },
    NodeSpec {
        node_type: "scale_instances",
        category: "instance",
        summary: "Scale each instance by a per-instance vector field",
        inputs: &[
            s_in(
                "instances",
                SocketType::Geometry,
                none,
                false,
                "Input instances",
            ),
            s_in(
                "selection",
                SocketType::Bool,
                d_true,
                false,
                "Per-instance selection mask",
            ),
            s_in(
                "scale",
                SocketType::Vec3,
                d_vec_one,
                false,
                "Scale factor field [x, y, z]",
            ),
        ],
        outputs: &[s_out("instances", SocketType::Geometry, "Scaled instances")],
        example: ex_scale_instances,
    },
    // field (3)
    NodeSpec {
        node_type: "position",
        category: "field",
        summary: "Output the position vector field of each domain element",
        inputs: &[],
        outputs: &[s_out(
            "position",
            SocketType::Vec3,
            "Element position [x, y, z]",
        )],
        example: ex_position,
    },
    NodeSpec {
        node_type: "normal",
        category: "field",
        summary: "Output the normal vector field of each domain element",
        inputs: &[],
        outputs: &[s_out(
            "normal",
            SocketType::Vec3,
            "Element normal [x, y, z]",
        )],
        example: ex_normal,
    },
    NodeSpec {
        node_type: "index",
        category: "field",
        summary: "Output the zero-based integer index field of each domain element",
        inputs: &[],
        outputs: &[s_out("index", SocketType::Int, "Element index")],
        example: ex_index,
    },
    // attribute (2)
    NodeSpec {
        node_type: "store_named_attribute",
        category: "attribute",
        summary: "Evaluate a field and store it as a named attribute on vertex, face, or point domain",
        inputs: &[
            s_in(
                "geometry",
                SocketType::Geometry,
                none,
                false,
                "Input geometry",
            ),
            s_in(
                "name",
                SocketType::String,
                d_empty_s,
                false,
                "Attribute layer name",
            ),
            s_in(
                "domain",
                SocketType::String,
                d_vertex,
                false,
                "Target domain: vertex, face, or point",
            ),
            s_in(
                "data_type",
                SocketType::String,
                d_float_s,
                false,
                "Attribute type: float, int, bool, or vec3",
            ),
            s_in_dyn("value", "Value field matching data_type"),
        ],
        outputs: &[s_out(
            "geometry",
            SocketType::Geometry,
            "Geometry with attribute",
        )],
        example: ex_store_attr,
    },
    NodeSpec {
        node_type: "named_attribute",
        category: "attribute",
        summary: "Read a named attribute field from the current geometry domain",
        inputs: &[
            s_in(
                "name",
                SocketType::String,
                d_empty_s,
                false,
                "Attribute layer name",
            ),
            s_in(
                "data_type",
                SocketType::String,
                d_float_s,
                false,
                "Attribute type: float, int, bool, or vec3",
            ),
        ],
        outputs: &[s_out_dyn("attribute", "Attribute value field")],
        example: ex_named_attr,
    },
    // math (7)
    NodeSpec {
        node_type: "math",
        category: "math",
        summary: "Deterministic scalar math field via libm (add, sub, mul, div, pow, sin, cos, tan, sqrt, abs, floor, ceil, min, max, mod)",
        inputs: &[
            s_in(
                "operation",
                SocketType::String,
                d_add,
                false,
                "Math operation name",
            ),
            s_in("a", SocketType::Float, d_zero_f, false, "First operand"),
            s_in("b", SocketType::Float, d_zero_f, false, "Second operand"),
        ],
        outputs: &[s_out("value", SocketType::Float, "Computed scalar value")],
        example: ex_math,
    },
    NodeSpec {
        node_type: "vector_math",
        category: "math",
        summary: "3D vector math field (add, sub, scale, normalize, dot, cross, length, distance)",
        inputs: &[
            s_in(
                "operation",
                SocketType::String,
                d_add,
                false,
                "Vector math operation name",
            ),
            s_in("a", SocketType::Vec3, d_vec_zero, false, "First vector"),
            s_in("b", SocketType::Vec3, d_vec_zero, false, "Second vector"),
            s_in(
                "scale",
                SocketType::Float,
                d_one_f,
                false,
                "Scale factor for scale operation",
            ),
        ],
        outputs: &[
            s_out("vector", SocketType::Vec3, "Vector output"),
            s_out(
                "value",
                SocketType::Float,
                "Scalar output (dot/length/distance)",
            ),
        ],
        example: ex_vector_math,
    },
    NodeSpec {
        node_type: "combine_xyz",
        category: "math",
        summary: "Combine three scalar fields into a vec3 field",
        inputs: &[
            s_in("x", SocketType::Float, d_zero_f, false, "X component"),
            s_in("y", SocketType::Float, d_zero_f, false, "Y component"),
            s_in("z", SocketType::Float, d_zero_f, false, "Z component"),
        ],
        outputs: &[s_out(
            "vector",
            SocketType::Vec3,
            "Combined [x, y, z] vector",
        )],
        example: ex_combine_xyz,
    },
    NodeSpec {
        node_type: "separate_xyz",
        category: "math",
        summary: "Split a vec3 field into scalar x, y, and z fields",
        inputs: &[s_in(
            "vector",
            SocketType::Vec3,
            d_vec_zero,
            false,
            "Input [x, y, z] vector",
        )],
        outputs: &[
            s_out("x", SocketType::Float, "X component"),
            s_out("y", SocketType::Float, "Y component"),
            s_out("z", SocketType::Float, "Z component"),
        ],
        example: ex_separate_xyz,
    },
    NodeSpec {
        node_type: "random_value",
        category: "math",
        summary: "Deterministic SplitMix64 random float in [min, max] keyed by seed, id, and element index",
        inputs: &[
            s_in("min", SocketType::Float, d_zero_f, false, "Minimum value"),
            s_in("max", SocketType::Float, d_one_f, false, "Maximum value"),
            s_in(
                "seed",
                SocketType::Int,
                d_zero_i,
                false,
                "Explicit deterministic seed",
            ),
            s_in("id", SocketType::Int, d_zero_i, false, "Optional stream ID"),
        ],
        outputs: &[s_out("value", SocketType::Float, "Random float value")],
        example: ex_random_value,
    },
    NodeSpec {
        node_type: "noise_texture",
        category: "math",
        summary: "Deterministic 3D fBM gradient noise texture evaluated via libm with an explicit seed",
        inputs: &[
            s_in(
                "vector",
                SocketType::Vec3,
                none,
                false,
                "Sample coordinates (defaults to element position)",
            ),
            s_in(
                "scale",
                SocketType::Float,
                d_one_f,
                false,
                "Noise frequency scale",
            ),
            s_in(
                "detail",
                SocketType::Int,
                d_two_i,
                false,
                "Number of fBM octaves (1..=16)",
            ),
            s_in(
                "seed",
                SocketType::Int,
                d_zero_i,
                false,
                "Explicit deterministic seed",
            ),
        ],
        outputs: &[s_out("fac", SocketType::Float, "Noise value in [0, 1]")],
        example: ex_noise_texture,
    },
    NodeSpec {
        node_type: "compare",
        category: "math",
        summary: "Compare two float fields returning a boolean field",
        inputs: &[
            s_in(
                "operation",
                SocketType::String,
                d_gt,
                false,
                "less_than, less_equal, greater_than, greater_equal, equal, or not_equal",
            ),
            s_in("a", SocketType::Float, d_zero_f, false, "First operand"),
            s_in("b", SocketType::Float, d_zero_f, false, "Second operand"),
            s_in(
                "epsilon",
                SocketType::Float,
                d_eps,
                false,
                "Tolerance for equal/not_equal",
            ),
        ],
        outputs: &[s_out("result", SocketType::Bool, "Comparison result")],
        example: ex_compare,
    },
    // utility (1)
    NodeSpec {
        node_type: "switch",
        category: "utility",
        summary: "Select between false and true inputs based on a boolean condition",
        inputs: &[
            s_in(
                "data_type",
                SocketType::String,
                d_geometry_s,
                false,
                "Branch type: geometry, float, int, bool, vec3, or string",
            ),
            s_in(
                "switch",
                SocketType::Bool,
                d_false,
                false,
                "Selector condition",
            ),
            s_in_dyn("false", "Value when switch is false"),
            s_in_dyn("true", "Value when switch is true"),
        ],
        outputs: &[s_out_dyn("output", "Selected branch value")],
        example: ex_switch,
    },
    // control (1)
    NodeSpec {
        node_type: "repeat",
        category: "control",
        summary: "Repeat a transform, array, subdivide, or extrude step up to 1,000 iterations",
        inputs: &[
            s_in(
                "geometry",
                SocketType::Geometry,
                none,
                false,
                "Input geometry",
            ),
            s_in(
                "iterations",
                SocketType::Int,
                d_one_i,
                false,
                "Number of iterations (0..=1000)",
            ),
            s_in(
                "translation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Per-iteration translation [x, y, z]",
            ),
            s_in(
                "rotation",
                SocketType::Vec3,
                d_vec_zero,
                false,
                "Per-iteration Euler XYZ rotation (radians)",
            ),
            s_in(
                "scale",
                SocketType::Vec3,
                d_vec_one,
                false,
                "Per-iteration scale [x, y, z]",
            ),
            s_in(
                "mode",
                SocketType::String,
                d_transform_s,
                false,
                "transform, array, subdivide, or extrude",
            ),
        ],
        outputs: &[s_out("geometry", SocketType::Geometry, "Repeated geometry")],
        example: ex_repeat,
    },
];

fn spec_of(node_type: &str) -> Option<&'static NodeSpec> {
    NODE_CATALOG.iter().find(|s| s.node_type == node_type)
}

fn spec_type_name(ty: SpecType) -> &'static str {
    match ty {
        SpecType::Fixed(t) => t.as_str(),
        SpecType::Dynamic => "any",
    }
}

/// Lists nodes filtered by optional case-insensitive search substring and category.
pub fn list_nodes(search: Option<&str>, category: Option<&str>) -> Vec<NodeInfo> {
    let q = search.map(|s| s.to_ascii_lowercase());
    let cat = category.map(|s| s.to_ascii_lowercase());
    NODE_CATALOG
        .iter()
        .filter(|spec| {
            if let Some(c) = &cat {
                if !c.is_empty() && spec.category.to_ascii_lowercase() != *c {
                    return false;
                }
            }
            if let Some(q) = &q {
                if !q.is_empty() {
                    let hay = format!("{} {} {}", spec.node_type, spec.category, spec.summary)
                        .to_ascii_lowercase();
                    if !hay.contains(q.as_str()) {
                        return false;
                    }
                }
            }
            true
        })
        .map(|spec| NodeInfo {
            node_type: spec.node_type.to_owned(),
            category: spec.category.to_owned(),
            summary: spec.summary.to_owned(),
            inputs: spec
                .inputs
                .iter()
                .map(|s| SocketInfo {
                    name: s.name.to_owned(),
                    socket_type: spec_type_name(s.ty).to_owned(),
                    default: (s.default)(),
                    multi: s.multi,
                    description: s.description.to_owned(),
                })
                .collect(),
            outputs: spec
                .outputs
                .iter()
                .map(|s| SocketInfo {
                    name: s.name.to_owned(),
                    socket_type: spec_type_name(s.ty).to_owned(),
                    default: None,
                    multi: s.multi,
                    description: s.description.to_owned(),
                })
                .collect(),
            example: (spec.example)(),
        })
        .collect()
}

fn parse_socket_type_name(name: &str) -> Option<SocketType> {
    match name {
        "geometry" => Some(SocketType::Geometry),
        "float" => Some(SocketType::Float),
        "int" => Some(SocketType::Int),
        "bool" => Some(SocketType::Bool),
        "vec3" => Some(SocketType::Vec3),
        "string" => Some(SocketType::String),
        _ => None,
    }
}

fn value_matches_socket(val: &Value, expected: SocketType) -> bool {
    match expected {
        SocketType::Geometry => false,
        SocketType::Float => val.as_f64().is_some_and(f64::is_finite),
        SocketType::Int => val.is_i64() || val.is_u64(),
        SocketType::Bool => val.is_boolean(),
        SocketType::Vec3 => val.as_array().is_some_and(|a| {
            a.len() == 3 && a.iter().all(|v| v.as_f64().is_some_and(f64::is_finite))
        }),
        SocketType::String => val.is_string(),
    }
}

fn resolve_dynamic_socket_type(graph: &ProceduralGraph, node: &NodeDef) -> Result<SocketType> {
    match node.node_type.as_str() {
        "graph_input" => {
            let name = node
                .inputs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let def = graph.inputs.get(name).ok_or_else(|| {
                Error::new(
                    Code::ProceduralInvalidGraph,
                    format!("/nodes/{}/inputs/name", node.id),
                    format!("graph_input references unknown parameter {}", quoted(name)),
                )
            })?;
            Ok(def.socket_type)
        }
        "store_named_attribute" | "named_attribute" => {
            let dt = node
                .inputs
                .get("data_type")
                .and_then(Value::as_str)
                .unwrap_or("float");
            parse_socket_type_name(dt)
                .filter(|t| *t != SocketType::Geometry && *t != SocketType::String)
                .ok_or_else(|| {
                    Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{}/inputs/data_type", node.id),
                        format!("unsupported attribute data_type {}", quoted(dt)),
                    )
                })
        }
        "switch" => {
            let dt = node
                .inputs
                .get("data_type")
                .and_then(Value::as_str)
                .unwrap_or("geometry");
            parse_socket_type_name(dt).ok_or_else(|| {
                Error::new(
                    Code::ProceduralInvalidGraph,
                    format!("/nodes/{}/inputs/data_type", node.id),
                    format!("unsupported switch data_type {}", quoted(dt)),
                )
            })
        }
        _ => Ok(SocketType::Float),
    }
}

/// Validated graph with deterministic topological execution order.
pub struct ValidatedGraph<'a> {
    pub graph: &'a ProceduralGraph,
    pub node_map: BTreeMap<&'a str, usize>,
    pub order: Vec<usize>,
    /// Incoming links for `(node_index, socket_name)` in original link order.
    pub incoming: BTreeMap<(usize, &'a str), Vec<usize>>,
}

/// Validates a procedural graph against the node catalog, checks socket types and cycle freedom,
/// and returns its deterministic topological order.
pub fn validate_graph<'a>(graph: &'a ProceduralGraph) -> Result<ValidatedGraph<'a>> {
    if graph.version != GRAPH_VERSION {
        return Err(Error::new(
            Code::ProceduralInvalidGraph,
            "/version",
            format!(
                "unsupported procedural graph version {}, expected {GRAPH_VERSION}",
                graph.version
            ),
        ));
    }
    if graph.nodes.len() > MAX_NODES {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "/nodes",
            format!(
                "graph has {} nodes, exceeding limit {MAX_NODES}",
                graph.nodes.len()
            ),
        ));
    }
    if graph.links.len() > MAX_LINKS {
        return Err(Error::new(
            Code::ProceduralLimitExceeded,
            "/links",
            format!(
                "graph has {} links, exceeding limit {MAX_LINKS}",
                graph.links.len()
            ),
        ));
    }

    // Validate graph input defaults.
    for (name, def) in &graph.inputs {
        if let Some(val) = &def.default {
            if !value_matches_socket(val, def.socket_type) {
                return Err(Error::new(
                    Code::ProceduralTypeMismatch,
                    format!("/inputs/{name}/default"),
                    format!(
                        "default value for input {} does not match type {}",
                        quoted(name),
                        def.socket_type.as_str()
                    ),
                ));
            }
        }
    }

    let known_types: Vec<&str> = NODE_CATALOG.iter().map(|s| s.node_type).collect();
    let mut node_map: BTreeMap<&str, usize> = BTreeMap::new();
    let mut node_specs: Vec<&'static NodeSpec> = Vec::with_capacity(graph.nodes.len());
    let mut dynamic_types: Vec<Option<SocketType>> = Vec::with_capacity(graph.nodes.len());

    for (idx, node) in graph.nodes.iter().enumerate() {
        if check_new_id(&format!("/nodes/{idx}/id"), &node.id).is_err() {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("/nodes/{idx}/id"),
                format!("invalid node ID {}", quoted(&node.id)),
            ));
        }
        if node_map.insert(node.id.as_str(), idx).is_some() {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("/nodes/{idx}/id"),
                format!("duplicate node ID {}", quoted(&node.id)),
            ));
        }
        let Some(spec) = spec_of(&node.node_type) else {
            let hint = did_you_mean(&node.node_type, known_types.iter().copied());
            return Err(Error::new(
                Code::ProceduralUnknownNode,
                format!("/nodes/{idx}/type"),
                format!("unknown procedural node type {}", quoted(&node.node_type)),
            )
            .hint(hint));
        };
        let dyn_ty = if spec
            .inputs
            .iter()
            .chain(spec.outputs.iter())
            .any(|s| matches!(s.ty, SpecType::Dynamic))
        {
            Some(resolve_dynamic_socket_type(graph, node)?)
        } else {
            None
        };

        // Check literal node inputs match declared sockets and types.
        for (sock_name, val) in &node.inputs {
            let Some(sock) = spec.inputs.iter().find(|s| s.name == sock_name.as_str()) else {
                return Err(Error::new(
                    Code::ProceduralInvalidGraph,
                    format!("/nodes/{idx}/inputs/{sock_name}"),
                    format!(
                        "node {} ({}) has no input socket {}",
                        quoted(&node.id),
                        spec.node_type,
                        quoted(sock_name)
                    ),
                ));
            };
            let expected = match sock.ty {
                SpecType::Fixed(t) => t,
                SpecType::Dynamic => dyn_ty.unwrap_or(SocketType::Float),
            };
            if !value_matches_socket(val, expected) {
                return Err(Error::new(
                    Code::ProceduralTypeMismatch,
                    format!("/nodes/{idx}/inputs/{sock_name}"),
                    format!(
                        "literal input {}.{} expects type {}",
                        node.id,
                        sock_name,
                        expected.as_str()
                    ),
                ));
            }
        }

        // Static repeat iteration limit check.
        if spec.node_type == "repeat" {
            if let Some(iter_val) = node.inputs.get("iterations") {
                let iters = iter_val.as_i64().unwrap_or(-1);
                if iters < 0 {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        format!("/nodes/{idx}/inputs/iterations"),
                        "repeat iterations must be non-negative",
                    ));
                }
                if iters as u64 > MAX_REPEAT_ITERATIONS {
                    return Err(Error::new(
                        Code::ProceduralLimitExceeded,
                        format!("/nodes/{idx}/inputs/iterations"),
                        format!("repeat iterations {iters} exceeds limit {MAX_REPEAT_ITERATIONS}"),
                    ));
                }
            }
        }

        node_specs.push(spec);
        dynamic_types.push(dyn_ty);
    }

    // Validate links, socket types, and build adjacency for cycle detection.
    let mut incoming: BTreeMap<(usize, &'a str), Vec<usize>> = BTreeMap::new();
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); graph.nodes.len()];
    let mut indegree: Vec<usize> = vec![0; graph.nodes.len()];

    for (link_idx, link) in graph.links.iter().enumerate() {
        let link_path = format!("/links/{link_idx}");
        let Some(&from_idx) = node_map.get(link.from_node.as_str()) else {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("{link_path}/from_node"),
                format!(
                    "link references missing source node {}",
                    quoted(&link.from_node)
                ),
            ));
        };
        let Some(&to_idx) = node_map.get(link.to_node.as_str()) else {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("{link_path}/to_node"),
                format!(
                    "link references missing target node {}",
                    quoted(&link.to_node)
                ),
            ));
        };
        let from_spec = node_specs[from_idx];
        let to_spec = node_specs[to_idx];
        let Some(from_sock) = from_spec
            .outputs
            .iter()
            .find(|s| s.name == link.from_socket.as_str())
        else {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("{link_path}/from_socket"),
                format!(
                    "node {} ({}) has no output socket {}",
                    quoted(&link.from_node),
                    from_spec.node_type,
                    quoted(&link.from_socket)
                ),
            ));
        };
        let Some(to_sock) = to_spec
            .inputs
            .iter()
            .find(|s| s.name == link.to_socket.as_str())
        else {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                format!("{link_path}/to_socket"),
                format!(
                    "node {} ({}) has no input socket {}",
                    quoted(&link.to_node),
                    to_spec.node_type,
                    quoted(&link.to_socket)
                ),
            ));
        };

        let from_ty = match from_sock.ty {
            SpecType::Fixed(t) => t,
            SpecType::Dynamic => dynamic_types[from_idx].unwrap_or(SocketType::Float),
        };
        let to_ty = match to_sock.ty {
            SpecType::Fixed(t) => t,
            SpecType::Dynamic => dynamic_types[to_idx].unwrap_or(SocketType::Float),
        };
        if !from_ty.compatible_with(to_ty) {
            return Err(Error::new(
                Code::ProceduralTypeMismatch,
                link_path,
                format!(
                    "cannot link {}.{} ({}) to {}.{} ({})",
                    link.from_node,
                    link.from_socket,
                    from_ty.as_str(),
                    link.to_node,
                    link.to_socket,
                    to_ty.as_str()
                ),
            ));
        }

        let entry = incoming
            .entry((to_idx, link.to_socket.as_str()))
            .or_default();
        if !to_sock.multi && !entry.is_empty() {
            return Err(Error::new(
                Code::ProceduralInvalidGraph,
                link_path,
                format!(
                    "input socket {}.{} already has a link",
                    link.to_node, link.to_socket
                ),
            ));
        }
        entry.push(link_idx);

        if adj[from_idx].insert(to_idx) {
            indegree[to_idx] += 1;
        }
    }

    // Kahn's topological sort using deterministic sorted node IDs as tie-breaker.
    let mut ready: BTreeSet<(&'a str, usize)> = BTreeSet::new();
    for (idx, deg) in indegree.iter().enumerate() {
        if *deg == 0 {
            ready.insert((graph.nodes[idx].id.as_str(), idx));
        }
    }
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut order: Vec<usize> = Vec::with_capacity(graph.nodes.len());
    while let Some((_, u)) = ready.pop_first() {
        queue.push_back(u);
        order.push(u);
        for &v in &adj[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                ready.insert((graph.nodes[v].id.as_str(), v));
            }
        }
    }
    if order.len() != graph.nodes.len() {
        return Err(Error::new(
            Code::ProceduralCycle,
            "/links",
            "procedural node graph contains a dependency cycle",
        ));
    }

    Ok(ValidatedGraph {
        graph,
        node_map,
        order,
        incoming,
    })
}
