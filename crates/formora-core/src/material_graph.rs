//! Deterministic JSON material node graphs, legacy material migration, and instance resolution.
//! See `docs/materials.md`.
use crate::error::{Code, Error};
use crate::scene::{Material, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of nodes permitted in a single graph or function subgraph.
pub const MAX_GRAPH_NODES: usize = 256;
/// Maximum permitted nested function call depth.
pub const MAX_FUNCTION_DEPTH: usize = 8;

/// Shading model attached to a material graph.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaterialModel {
    #[default]
    Layered,
}

/// Static value type carried by a material graph socket or parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    Float,
    Vec2,
    Vec3,
    Vec4,
}

impl ValueType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Vec4 => "vec4",
        }
    }

    pub const fn dims(self) -> usize {
        match self {
            Self::Float => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 => 4,
        }
    }

    pub const fn from_dims(dims: usize) -> Option<Self> {
        match dims {
            1 => Some(Self::Float),
            2 => Some(Self::Vec2),
            3 => Some(Self::Vec3),
            4 => Some(Self::Vec4),
            _ => None,
        }
    }

    pub const fn wgsl_name(self) -> &'static str {
        match self {
            Self::Float => "f32",
            Self::Vec2 => "vec2<f32>",
            Self::Vec3 => "vec3<f32>",
            Self::Vec4 => "vec4<f32>",
        }
    }
}

/// Scalar or vector constant/parameter value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ParamValue {
    Float(f64),
    Vec2([f64; 2]),
    Vec3([f64; 3]),
    Vec4([f64; 4]),
}

impl ParamValue {
    pub fn value_type(&self) -> ValueType {
        match self {
            Self::Float(_) => ValueType::Float,
            Self::Vec2(_) => ValueType::Vec2,
            Self::Vec3(_) => ValueType::Vec3,
            Self::Vec4(_) => ValueType::Vec4,
        }
    }

    pub fn is_finite(&self) -> bool {
        match self {
            Self::Float(v) => v.is_finite(),
            Self::Vec2(v) => v.iter().all(|x| x.is_finite()),
            Self::Vec3(v) => v.iter().all(|x| x.is_finite()),
            Self::Vec4(v) => v.iter().all(|x| x.is_finite()),
        }
    }

    /// Return components as a 4-element array (unused lanes are 0.0).
    pub fn to_array4(&self) -> [f64; 4] {
        match *self {
            Self::Float(x) => [x, x, x, x],
            Self::Vec2([x, y]) => [x, y, 0.0, 0.0],
            Self::Vec3([x, y, z]) => [x, y, z, 0.0],
            Self::Vec4(v) => v,
        }
    }

    /// Convert a `float` value by splatting to `target`, or return `None` on incompatible types.
    pub fn coerce_to(&self, target: ValueType) -> Option<Self> {
        match (self, target) {
            (Self::Float(x), ValueType::Float) => Some(Self::Float(*x)),
            (Self::Float(x), ValueType::Vec2) => Some(Self::Vec2([*x, *x])),
            (Self::Float(x), ValueType::Vec3) => Some(Self::Vec3([*x, *x, *x])),
            (Self::Float(x), ValueType::Vec4) => Some(Self::Vec4([*x, *x, *x, *x])),
            (Self::Vec2(v), ValueType::Vec2) => Some(Self::Vec2(*v)),
            (Self::Vec3(v), ValueType::Vec3) => Some(Self::Vec3(*v)),
            (Self::Vec4(v), ValueType::Vec4) => Some(Self::Vec4(*v)),
            _ => None,
        }
    }

    pub fn from_json(value: &Value, path: &str) -> Result<Self, Error> {
        if let Some(n) = value.as_f64() {
            if !n.is_finite() {
                return Err(Error::new(
                    Code::InputInvalid,
                    path,
                    "material constant/parameter must be finite",
                ));
            }
            return Ok(Self::Float(n));
        }
        if let Some(arr) = value.as_array() {
            if !(2..=4).contains(&arr.len()) {
                return Err(Error::new(
                    Code::MaterialTypeMismatch,
                    path,
                    format!(
                        "expected float or vec2/vec3/vec4, got array of length {}",
                        arr.len()
                    ),
                ));
            }
            let mut nums = [0.0_f64; 4];
            for (slot, item) in nums.iter_mut().zip(arr.iter()) {
                let n = item.as_f64().ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        path,
                        "vector components must be finite numbers",
                    )
                })?;
                if !n.is_finite() {
                    return Err(Error::new(
                        Code::InputInvalid,
                        path,
                        "vector components must be finite",
                    ));
                }
                *slot = n;
            }
            return match arr.len() {
                2 => Ok(Self::Vec2([nums[0], nums[1]])),
                3 => Ok(Self::Vec3([nums[0], nums[1], nums[2]])),
                _ => Ok(Self::Vec4(nums)),
            };
        }
        Err(Error::new(
            Code::MaterialTypeMismatch,
            path,
            "expected float or vec2/vec3/vec4",
        ))
    }

    pub fn to_json(&self) -> Value {
        match *self {
            Self::Float(x) => serde_json::json!(x),
            Self::Vec2(v) => serde_json::json!(v),
            Self::Vec3(v) => serde_json::json!(v),
            Self::Vec4(v) => serde_json::json!(v),
        }
    }
}

/// One node in a material graph or reusable function subgraph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphNode {
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

/// Reusable subgraph function callable from `call` nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphFunction {
    #[serde(default)]
    pub inputs: BTreeMap<String, ValueType>,
    #[serde(default)]
    pub nodes: BTreeMap<String, GraphNode>,
    pub output: String,
}

/// Optional output socket connections for the 11 layered PBR channels.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaterialOutputs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roughness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ior: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coat_roughness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transmission: Option<String>,
}

impl MaterialOutputs {
    /// Deterministic sorted `(channel_name, node_id, expected_type, allow_float_splat)` list.
    pub fn entries(&self) -> [(&'static str, Option<&str>, ValueType, bool); 11] {
        [
            (
                "base_color",
                self.base_color.as_deref(),
                ValueType::Vec3,
                true,
            ),
            ("coat", self.coat.as_deref(), ValueType::Float, false),
            (
                "coat_roughness",
                self.coat_roughness.as_deref(),
                ValueType::Float,
                false,
            ),
            ("emission", self.emission.as_deref(), ValueType::Vec3, true),
            ("ior", self.ior.as_deref(), ValueType::Float, false),
            (
                "metallic",
                self.metallic.as_deref(),
                ValueType::Float,
                false,
            ),
            ("normal", self.normal.as_deref(), ValueType::Vec3, false),
            ("opacity", self.opacity.as_deref(), ValueType::Float, false),
            (
                "roughness",
                self.roughness.as_deref(),
                ValueType::Float,
                false,
            ),
            ("sheen", self.sheen.as_deref(), ValueType::Float, false),
            (
                "transmission",
                self.transmission.as_deref(),
                ValueType::Float,
                false,
            ),
        ]
    }
}

/// Complete JSON material node graph.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaterialGraph {
    #[serde(default)]
    pub nodes: BTreeMap<String, GraphNode>,
    #[serde(default)]
    pub outputs: MaterialOutputs,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub functions: BTreeMap<String, GraphFunction>,
}

/// Stored material graph definition or parameter-overriding instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MaterialDef {
    Graph {
        #[serde(default)]
        model: MaterialModel,
        graph: MaterialGraph,
    },
    Instance {
        parent: String,
        #[serde(default)]
        params: BTreeMap<String, ParamValue>,
    },
}

/// Validated metadata for a single node scope (either the root graph or a function subgraph).
#[derive(Debug, Clone)]
pub struct ValidatedScope {
    /// Deterministic topological order of node IDs.
    pub order: Vec<String>,
    /// Inferred output type for each node ID.
    pub node_types: BTreeMap<String, ValueType>,
}

/// Result of validating a [`MaterialGraph`].
#[derive(Debug, Clone)]
pub struct ValidatedGraph {
    pub root: ValidatedScope,
    pub functions: BTreeMap<String, ValidatedScope>,
    pub function_order: Vec<String>,
    pub function_return_types: BTreeMap<String, ValueType>,
    /// Declared parameters across root and functions (`name -> (type, default)`).
    pub parameters: BTreeMap<String, (ValueType, ParamValue)>,
}

/// Fully resolved material (instance chain flattened without mutating parent definitions).
#[derive(Debug, Clone)]
pub struct ResolvedMaterial {
    pub model: MaterialModel,
    pub graph: MaterialGraph,
    pub validated: ValidatedGraph,
    /// Effective parameter values (defaults merged with instance overrides).
    pub params: BTreeMap<String, ParamValue>,
    /// Immediate parent ID if this material is an instance.
    pub resolved_from: Option<String>,
}

/// Build the default layered material constant graph.
pub fn default_layered_graph() -> MaterialGraph {
    migrate_legacy_material(&Material {
        base_color: [0.5, 0.5, 0.5, 1.0],
        roughness: 0.5,
        metallic: 0.0,
    })
}

/// Convert a legacy `base_color`/`roughness`/`metallic` material into an equivalent constant graph.
pub fn migrate_legacy_material(material: &Material) -> MaterialGraph {
    let mut nodes = BTreeMap::new();
    let const_node = |val: Value| -> GraphNode {
        let mut params = BTreeMap::new();
        params.insert("value".to_owned(), val);
        GraphNode {
            node_type: "constant".to_owned(),
            params,
            inputs: BTreeMap::new(),
        }
    };
    nodes.insert(
        "base_color".to_owned(),
        const_node(serde_json::json!([
            material.base_color[0],
            material.base_color[1],
            material.base_color[2]
        ])),
    );
    nodes.insert(
        "opacity".to_owned(),
        const_node(serde_json::json!(material.base_color[3])),
    );
    nodes.insert(
        "roughness".to_owned(),
        const_node(serde_json::json!(material.roughness)),
    );
    nodes.insert(
        "metallic".to_owned(),
        const_node(serde_json::json!(material.metallic)),
    );
    nodes.insert("ior".to_owned(), const_node(serde_json::json!(1.5)));
    MaterialGraph {
        nodes,
        outputs: MaterialOutputs {
            base_color: Some("base_color".to_owned()),
            opacity: Some("opacity".to_owned()),
            roughness: Some("roughness".to_owned()),
            metallic: Some("metallic".to_owned()),
            ior: Some("ior".to_owned()),
            ..MaterialOutputs::default()
        },
        functions: BTreeMap::new(),
    }
}

/// Build a representative legacy `Material` summary from a resolved material for 0.1/0.2 consumers.
pub fn legacy_summary(resolved: &ResolvedMaterial) -> Material {
    let extract_val = |node_id: Option<&str>| -> Option<ParamValue> {
        let id = node_id?;
        let node = resolved.graph.nodes.get(id)?;
        match node.node_type.as_str() {
            "constant" => node
                .params
                .get("value")
                .and_then(|v| ParamValue::from_json(v, "").ok()),
            "param" => {
                let name = node.params.get("name")?.as_str()?;
                resolved.params.get(name).cloned()
            }
            _ => None,
        }
    };
    let mut base_color = [0.5, 0.5, 0.5, 1.0];
    if let Some(val) = extract_val(resolved.graph.outputs.base_color.as_deref()) {
        if let Some(ParamValue::Vec3(rgb)) = val.coerce_to(ValueType::Vec3) {
            base_color[0] = rgb[0].clamp(0.0, 1.0);
            base_color[1] = rgb[1].clamp(0.0, 1.0);
            base_color[2] = rgb[2].clamp(0.0, 1.0);
        }
    }
    if let Some(ParamValue::Float(a)) = extract_val(resolved.graph.outputs.opacity.as_deref()) {
        base_color[3] = a.clamp(0.0, 1.0);
    }
    let roughness = match extract_val(resolved.graph.outputs.roughness.as_deref()) {
        Some(ParamValue::Float(r)) => r.clamp(0.0, 1.0),
        _ => 0.5,
    };
    let metallic = match extract_val(resolved.graph.outputs.metallic.as_deref()) {
        Some(ParamValue::Float(m)) => m.clamp(0.0, 1.0),
        _ => 0.0,
    };
    Material {
        base_color,
        roughness,
        metallic,
    }
}

/// Resolve the channel index for `separate` (`x/r=0`, `y/g=1`, `z/b=2`, `w/a=3`).
pub fn separate_channel_index(channel: &str) -> Option<usize> {
    match channel {
        "x" | "r" => Some(0),
        "y" | "g" => Some(1),
        "z" | "b" => Some(2),
        "w" | "a" => Some(3),
        _ => None,
    }
}

/// Unify two types where only `float` may auto-splat to match a vector type.
pub fn unify_splat(a: ValueType, b: ValueType) -> Option<ValueType> {
    if a == b {
        Some(a)
    } else if a == ValueType::Float {
        Some(b)
    } else if b == ValueType::Float {
        Some(a)
    } else {
        None
    }
}

fn scope_prefix(fn_name: Option<&str>) -> String {
    match fn_name {
        Some(name) => format!("/functions/{name}"),
        None => String::new(),
    }
}

fn check_identifier(id: &str, path: &str, kind: &str) -> Result<(), Error> {
    if !valid_id(id) {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("invalid {kind} ID: {id}"),
        ));
    }
    Ok(())
}

/// Deterministically validate a complete [`MaterialGraph`].
pub fn validate_graph(graph: &MaterialGraph) -> Result<ValidatedGraph, Error> {
    // 1. Validate function IDs and node count limits first.
    for (fn_name, func) in &graph.functions {
        check_identifier(fn_name, &format!("/functions/{fn_name}"), "function")?;
        if func.nodes.len() > MAX_GRAPH_NODES {
            return Err(Error::new(
                Code::MaterialLimitExceeded,
                format!("/functions/{fn_name}/nodes"),
                format!(
                    "function \"{fn_name}\" has {} nodes, exceeding the limit of {MAX_GRAPH_NODES}",
                    func.nodes.len()
                ),
            ));
        }
        for arg_name in func.inputs.keys() {
            check_identifier(
                arg_name,
                &format!("/functions/{fn_name}/inputs/{arg_name}"),
                "function input",
            )?;
        }
    }
    if graph.nodes.len() > MAX_GRAPH_NODES {
        return Err(Error::new(
            Code::MaterialLimitExceeded,
            "/nodes",
            format!(
                "material graph has {} nodes, exceeding the limit of {MAX_GRAPH_NODES}",
                graph.nodes.len()
            ),
        ));
    }

    // 2. Check function call graph cycles and compute topological function order + max depth.
    let mut fn_deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (fn_name, func) in &graph.functions {
        let deps = fn_deps.entry(fn_name.as_str()).or_default();
        for (node_id, node) in &func.nodes {
            if node.node_type == "call" {
                let target = node
                    .params
                    .get("function")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("/functions/{fn_name}/nodes/{node_id}/params/function"),
                            "call node requires string parameter \"function\"",
                        )
                    })?;
                if !graph.functions.contains_key(target) {
                    return Err(Error::new(
                        Code::MaterialMissingInput,
                        format!("/functions/{fn_name}/nodes/{node_id}/params/function"),
                        format!("unknown material function \"{target}\""),
                    ));
                }
                deps.insert(target);
            }
        }
    }
    let function_order = topo_sort_functions(&fn_deps)?;
    let mut fn_height: BTreeMap<String, usize> = BTreeMap::new();
    for fn_name in &function_order {
        let max_callee = fn_deps
            .get(fn_name.as_str())
            .into_iter()
            .flatten()
            .map(|dep| fn_height[*dep])
            .max()
            .unwrap_or(0);
        let depth = if fn_deps.get(fn_name.as_str()).is_some_and(|s| !s.is_empty()) {
            max_callee + 1
        } else {
            1
        };
        if depth > MAX_FUNCTION_DEPTH {
            return Err(Error::new(
                Code::MaterialLimitExceeded,
                format!("/functions/{fn_name}"),
                format!("function call depth {depth} exceeds the limit of {MAX_FUNCTION_DEPTH}"),
            ));
        }
        fn_height.insert(fn_name.clone(), depth);
    }

    // 3. Validate each function subgraph in topological order so callees' return types are known.
    let mut parameters: BTreeMap<String, (ValueType, ParamValue)> = BTreeMap::new();
    let mut function_scopes = BTreeMap::new();
    let mut function_return_types = BTreeMap::new();
    for fn_name in &function_order {
        let func = &graph.functions[fn_name];
        let scope = validate_scope(
            Some(fn_name.as_str()),
            &func.nodes,
            &func.inputs,
            &graph.functions,
            &function_return_types,
            &mut parameters,
        )?;
        let out_path = format!("/functions/{fn_name}/output");
        let ret_ty = if let Some(arg) = func.output.strip_prefix("arg:") {
            *func.inputs.get(arg).ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    out_path,
                    format!("function \"{fn_name}\" output references missing argument \"{arg}\""),
                )
            })?
        } else {
            *scope.node_types.get(&func.output).ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    out_path,
                    format!(
                        "function \"{fn_name}\" output references missing node \"{}\"",
                        func.output
                    ),
                )
            })?
        };
        function_return_types.insert(fn_name.clone(), ret_ty);
        function_scopes.insert(fn_name.clone(), scope);
    }

    // 4. Validate root call depth (root calling function of height H has call depth H).
    for (node_id, node) in &graph.nodes {
        if node.node_type == "call" {
            let target = node
                .params
                .get("function")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("/nodes/{node_id}/params/function"),
                        "call node requires string parameter \"function\"",
                    )
                })?;
            let height = fn_height.get(target).copied().ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    format!("/nodes/{node_id}/params/function"),
                    format!("unknown material function \"{target}\""),
                )
            })?;
            if height > MAX_FUNCTION_DEPTH {
                return Err(Error::new(
                    Code::MaterialLimitExceeded,
                    format!("/nodes/{node_id}"),
                    format!(
                        "call to \"{target}\" reaches depth {height}, exceeding the limit of {MAX_FUNCTION_DEPTH}"
                    ),
                ));
            }
        }
    }

    // 5. Validate root graph scope.
    let empty_args = BTreeMap::new();
    let root = validate_scope(
        None,
        &graph.nodes,
        &empty_args,
        &graph.functions,
        &function_return_types,
        &mut parameters,
    )?;

    // 6. Validate output channel references and types.
    for (channel, node_opt, expected, allow_splat) in graph.outputs.entries() {
        let Some(node_id) = node_opt else {
            continue;
        };
        let path = format!("/outputs/{channel}");
        let actual = *root.node_types.get(node_id).ok_or_else(|| {
            Error::new(
                Code::MaterialMissingInput,
                &path,
                format!("output \"{channel}\" references missing node \"{node_id}\""),
            )
        })?;
        let ok = actual == expected || (allow_splat && actual == ValueType::Float);
        if !ok {
            return Err(Error::new(
                Code::MaterialTypeMismatch,
                &path,
                format!(
                    "output \"{channel}\" expects {}, got {}",
                    expected.as_str(),
                    actual.as_str()
                ),
            ));
        }
    }

    Ok(ValidatedGraph {
        root,
        functions: function_scopes,
        function_order,
        function_return_types,
        parameters,
    })
}

fn topo_sort_functions(deps: &BTreeMap<&str, BTreeSet<&str>>) -> Result<Vec<String>, Error> {
    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (&name, targets) in deps {
        in_degree.entry(name).or_insert(0);
        for &target in targets {
            dependents.entry(target).or_default().insert(name);
            *in_degree.entry(name).or_insert(0) += 1;
        }
    }
    let mut ready: BTreeSet<&str> = in_degree
        .iter()
        .filter_map(|(&k, &deg)| (deg == 0).then_some(k))
        .collect();
    let mut order = Vec::with_capacity(deps.len());
    while let Some(&name) = ready.first() {
        ready.remove(name);
        order.push(name.to_owned());
        if let Some(users) = dependents.get(name) {
            for &user in users {
                let deg = in_degree.get_mut(user).expect("node in in_degree");
                *deg -= 1;
                if *deg == 0 {
                    ready.insert(user);
                }
            }
        }
    }
    if order.len() != deps.len() {
        let cycle_fn = in_degree
            .iter()
            .find_map(|(&k, &deg)| (deg > 0).then_some(k))
            .unwrap_or("");
        return Err(Error::new(
            Code::MaterialGraphCycle,
            format!("/functions/{cycle_fn}"),
            format!("material function call cycle involving \"{cycle_fn}\""),
        ));
    }
    Ok(order)
}

fn validate_scope(
    fn_name: Option<&str>,
    nodes: &BTreeMap<String, GraphNode>,
    fn_args: &BTreeMap<String, ValueType>,
    functions: &BTreeMap<String, GraphFunction>,
    fn_return_types: &BTreeMap<String, ValueType>,
    parameters: &mut BTreeMap<String, (ValueType, ParamValue)>,
) -> Result<ValidatedScope, Error> {
    let prefix = scope_prefix(fn_name);
    let node_path = |id: &str| format!("{prefix}/nodes/{id}");

    // Validate node IDs, node types, and dependency edges first.
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (id, node) in nodes {
        let np = node_path(id);
        check_identifier(id, &np, "node")?;
        if !is_known_node_type(&node.node_type) {
            return Err(Error::new(
                Code::MaterialUnknownNode,
                format!("{np}/type"),
                format!("unknown material node type \"{}\"", node.node_type),
            ));
        }
        in_degree.entry(id.clone()).or_insert(0);

        // Verify referenced inputs exist (either `arg:<name>` in a function or a node ID).
        for (slot, target) in &node.inputs {
            if let Some(arg) = target.strip_prefix("arg:") {
                if !fn_args.contains_key(arg) {
                    return Err(Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/inputs/{slot}"),
                        format!("input \"{slot}\" references missing function argument \"{arg}\""),
                    ));
                }
            } else if nodes.contains_key(target) {
                if dependents
                    .entry(target.clone())
                    .or_default()
                    .insert(id.clone())
                {
                    *in_degree.entry(id.clone()).or_insert(0) += 1;
                }
            } else {
                return Err(Error::new(
                    Code::MaterialMissingInput,
                    format!("{np}/inputs/{slot}"),
                    format!("input \"{slot}\" references missing node \"{target}\""),
                ));
            }
        }

        // Check required input slots before cycle check so obvious omissions report clearly
        // (unless the missing slot is not present at all).
        check_required_inputs(node, &np, functions)?;
    }

    // Deterministic Kahn's topological sort using BTreeSet.
    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter_map(|(k, &deg)| (deg == 0).then_some(k.clone()))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(id) = ready.first().cloned() {
        ready.remove(&id);
        order.push(id.clone());
        if let Some(users) = dependents.get(&id) {
            for user in users {
                let deg = in_degree.get_mut(user).expect("node in in_degree");
                *deg -= 1;
                if *deg == 0 {
                    ready.insert(user.clone());
                }
            }
        }
    }
    if order.len() != nodes.len() {
        let cycle_node = in_degree
            .iter()
            .find_map(|(k, &deg)| (deg > 0).then_some(k.as_str()))
            .unwrap_or("");
        return Err(Error::new(
            Code::MaterialGraphCycle,
            node_path(cycle_node),
            format!("material node graph contains a cycle involving node \"{cycle_node}\""),
        ));
    }

    // Type-check each node in topological order.
    let mut node_types = BTreeMap::new();
    let resolve_input_ty =
        |node: &GraphNode, slot: &str, nt: &BTreeMap<String, ValueType>, np: &str| {
            let target = node.inputs.get(slot).ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    format!("{np}/inputs/{slot}"),
                    format!("node requires input \"{slot}\""),
                )
            })?;
            if let Some(arg) = target.strip_prefix("arg:") {
                fn_args.get(arg).copied().ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/inputs/{slot}"),
                        format!("missing function argument \"{arg}\""),
                    )
                })
            } else {
                nt.get(target).copied().ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/inputs/{slot}"),
                        format!("missing node \"{target}\""),
                    )
                })
            }
        };

    for id in &order {
        let node = &nodes[id];
        let np = node_path(id);
        let ty = match node.node_type.as_str() {
            "constant" => {
                let raw = node.params.get("value").ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/params/value"),
                        "constant node requires parameter \"value\"",
                    )
                })?;
                let val = ParamValue::from_json(raw, &format!("{np}/params/value"))?;
                val.value_type()
            }
            "param" => {
                let name = node
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/params/name"),
                            "param node requires string parameter \"name\"",
                        )
                    })?;
                check_identifier(name, &format!("{np}/params/name"), "parameter")?;
                let raw_default = node.params.get("default").ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/params/default"),
                        "param node requires parameter \"default\"",
                    )
                })?;
                let val = ParamValue::from_json(raw_default, &format!("{np}/params/default"))?;
                let ty = val.value_type();
                if let Some((prev_ty, _)) = parameters.get(name) {
                    if *prev_ty != ty {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            &np,
                            format!(
                                "parameter \"{name}\" declared as both {} and {}",
                                prev_ty.as_str(),
                                ty.as_str()
                            ),
                        ));
                    }
                } else {
                    parameters.insert(name.to_owned(), (ty, val));
                }
                ty
            }
            "uv" => ValueType::Vec2,
            "position" | "normal" => ValueType::Vec3,
            "vertex_color" => ValueType::Vec4,
            "add" | "sub" | "mul" | "div" | "pow" => {
                let (s0, s1) = if node.node_type == "pow" {
                    ("base", "exp")
                } else {
                    ("a", "b")
                };
                let ta = resolve_input_ty(node, s0, &node_types, &np)?;
                let tb = resolve_input_ty(node, s1, &node_types, &np)?;
                unify_splat(ta, tb).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "{} cannot combine {} and {} (only float auto-splats)",
                            node.node_type,
                            ta.as_str(),
                            tb.as_str()
                        ),
                    )
                })?
            }
            "mix" => {
                let ta = resolve_input_ty(node, "a", &node_types, &np)?;
                let tb = resolve_input_ty(node, "b", &node_types, &np)?;
                let tt = resolve_input_ty(node, "t", &node_types, &np)?;
                let ab = unify_splat(ta, tb).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "mix cannot blend {} and {} (only float auto-splats)",
                            ta.as_str(),
                            tb.as_str()
                        ),
                    )
                })?;
                unify_splat(ab, tt).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "mix factor t has type {}, incompatible with {}",
                            tt.as_str(),
                            ab.as_str()
                        ),
                    )
                })?
            }
            "clamp" => {
                let tv = resolve_input_ty(node, "value", &node_types, &np)?;
                let tmin = resolve_input_ty(node, "min", &node_types, &np)?;
                let tmax = resolve_input_ty(node, "max", &node_types, &np)?;
                let r0 = unify_splat(tv, tmin).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "clamp value {} incompatible with min {}",
                            tv.as_str(),
                            tmin.as_str()
                        ),
                    )
                })?;
                unify_splat(r0, tmax).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "clamp {} incompatible with max {}",
                            r0.as_str(),
                            tmax.as_str()
                        ),
                    )
                })?
            }
            "dot" => {
                let ta = resolve_input_ty(node, "a", &node_types, &np)?;
                let tb = resolve_input_ty(node, "b", &node_types, &np)?;
                unify_splat(ta, tb).ok_or_else(|| {
                    Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "dot cannot combine {} and {} (only float auto-splats)",
                            ta.as_str(),
                            tb.as_str()
                        ),
                    )
                })?;
                ValueType::Float
            }
            "normalize" => {
                let tv = resolve_input_ty(node, "value", &node_types, &np)?;
                if tv == ValueType::Float {
                    return Err(Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        "normalize requires vec2, vec3, or vec4, got float",
                    ));
                }
                tv
            }
            "separate" => {
                let tv = resolve_input_ty(node, "value", &node_types, &np)?;
                let ch = node
                    .params
                    .get("channel")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/params/channel"),
                            "separate node requires string parameter \"channel\"",
                        )
                    })?;
                let idx = separate_channel_index(ch).ok_or_else(|| {
                    Error::new(
                        Code::InputInvalid,
                        format!("{np}/params/channel"),
                        format!("invalid channel \"{ch}\"; expected x/y/z/w or r/g/b/a"),
                    )
                })?;
                if idx >= tv.dims() {
                    return Err(Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!("channel \"{ch}\" out of range for {}", tv.as_str()),
                    ));
                }
                ValueType::Float
            }
            "combine" => {
                let has_z = node.inputs.contains_key("z");
                let has_w = node.inputs.contains_key("w");
                let inferred = match (has_z, has_w) {
                    (false, false) => ValueType::Vec2,
                    (true, false) => ValueType::Vec3,
                    (true, true) => ValueType::Vec4,
                    (false, true) => {
                        return Err(Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/inputs/z"),
                            "combine node with input \"w\" also requires \"z\"",
                        ));
                    }
                };
                let target = if let Some(raw_ty) = node.params.get("type").and_then(Value::as_str) {
                    match raw_ty {
                        "vec2" => ValueType::Vec2,
                        "vec3" => ValueType::Vec3,
                        "vec4" => ValueType::Vec4,
                        other => {
                            return Err(Error::new(
                                Code::MaterialTypeMismatch,
                                &np,
                                format!(
                                    "combine type must be vec2, vec3, or vec4, got \"{other}\""
                                ),
                            ));
                        }
                    }
                } else {
                    inferred
                };
                if target != inferred {
                    return Err(Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "combine declared type {} does not match provided inputs ({})",
                            target.as_str(),
                            inferred.as_str()
                        ),
                    ));
                }
                for slot in ["x", "y", "z", "w"].into_iter().take(target.dims()) {
                    let ty = resolve_input_ty(node, slot, &node_types, &np)?;
                    if ty != ValueType::Float {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            &np,
                            format!(
                                "combine input \"{slot}\" must be float, got {}",
                                ty.as_str()
                            ),
                        ));
                    }
                }
                target
            }
            "texture" => {
                if let Some(uv_ref) = node.inputs.get("uv") {
                    let uv_ty = node_types.get(uv_ref).copied().ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/inputs/uv"),
                            format!("missing node \"{uv_ref}\" referenced by input \"uv\""),
                        )
                    })?;
                    if uv_ty != ValueType::Vec2 {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            format!("{np}/inputs/uv"),
                            format!("texture uv input expects vec2, got {}", uv_ty.as_str()),
                        ));
                    }
                }
                let tex_id = node
                    .params
                    .get("texture")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/params/texture"),
                            "texture node requires string parameter \"texture\"",
                        )
                    })?;
                if tex_id.is_empty() {
                    return Err(Error::new(
                        Code::TextureInvalidValue,
                        format!("{np}/params/texture"),
                        "texture parameter must be non-empty",
                    ));
                }
                ValueType::Vec4
            }
            "noise" | "fbm" | "voronoi" | "checker" | "gradient" => {
                if let Some(uv_ref) = node.inputs.get("uv") {
                    let uv_ty = node_types.get(uv_ref).copied().ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/inputs/uv"),
                            format!("missing node \"{uv_ref}\" referenced by input \"uv\""),
                        )
                    })?;
                    if uv_ty != ValueType::Vec2 {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            format!("{np}/inputs/uv"),
                            format!(
                                "{} uv input expects vec2, got {}",
                                node.node_type,
                                uv_ty.as_str()
                            ),
                        ));
                    }
                }
                if let Some(scale_v) = node.params.get("scale") {
                    let s = scale_v.as_f64().ok_or_else(|| {
                        Error::new(
                            Code::MaterialTypeMismatch,
                            format!("{np}/params/scale"),
                            "scale parameter must be a finite positive number",
                        )
                    })?;
                    if !s.is_finite() || s <= 0.0 {
                        return Err(Error::new(
                            Code::TextureInvalidValue,
                            format!("{np}/params/scale"),
                            "scale parameter must be finite and > 0",
                        ));
                    }
                }
                if let Some(seed_v) = node.params.get("seed") {
                    if seed_v.as_u64().is_none() {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            format!("{np}/params/seed"),
                            "seed parameter must be a non-negative integer",
                        ));
                    }
                }
                if node.node_type == "fbm" {
                    if let Some(oct_v) = node.params.get("octaves") {
                        let o = oct_v.as_u64().ok_or_else(|| {
                            Error::new(
                                Code::MaterialTypeMismatch,
                                format!("{np}/params/octaves"),
                                "octaves parameter must be an integer in 1..=16",
                            )
                        })?;
                        if !(1..=16).contains(&o) {
                            return Err(Error::new(
                                Code::TextureInvalidValue,
                                format!("{np}/params/octaves"),
                                "octaves parameter must be in 1..=16",
                            ));
                        }
                    }
                    if let Some(lac_v) = node.params.get("lacunarity") {
                        let lac = lac_v.as_f64().ok_or_else(|| {
                            Error::new(
                                Code::MaterialTypeMismatch,
                                format!("{np}/params/lacunarity"),
                                "lacunarity parameter must be a finite positive number",
                            )
                        })?;
                        if !lac.is_finite() || lac <= 0.0 {
                            return Err(Error::new(
                                Code::TextureInvalidValue,
                                format!("{np}/params/lacunarity"),
                                "lacunarity parameter must be finite and > 0",
                            ));
                        }
                    }
                    if let Some(gain_v) = node.params.get("gain") {
                        let gain = gain_v.as_f64().ok_or_else(|| {
                            Error::new(
                                Code::MaterialTypeMismatch,
                                format!("{np}/params/gain"),
                                "gain parameter must be a finite number in 0.0..=1.0",
                            )
                        })?;
                        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
                            return Err(Error::new(
                                Code::TextureInvalidValue,
                                format!("{np}/params/gain"),
                                "gain parameter must be finite and in 0.0..=1.0",
                            ));
                        }
                    }
                }
                for key in ["color_a", "color_b"] {
                    if let Some(cv) = node.params.get(key) {
                        let pv = ParamValue::from_json(cv, &format!("{np}/params/{key}"))?;
                        if !pv.is_finite() {
                            return Err(Error::new(
                                Code::TextureInvalidValue,
                                format!("{np}/params/{key}"),
                                format!("{key} components must be finite"),
                            ));
                        }
                    }
                }
                if matches!(node.node_type.as_str(), "checker" | "gradient") {
                    ValueType::Vec4
                } else {
                    ValueType::Float
                }
            }
            "fresnel" => {
                let tn = resolve_input_ty(node, "normal", &node_types, &np)?;
                let tv = resolve_input_ty(node, "view", &node_types, &np)?;
                let ti = resolve_input_ty(node, "ior", &node_types, &np)?;
                if tn != ValueType::Vec3 || tv != ValueType::Vec3 || ti != ValueType::Float {
                    return Err(Error::new(
                        Code::MaterialTypeMismatch,
                        &np,
                        format!(
                            "fresnel expects (normal: vec3, view: vec3, ior: float), got ({}, {}, {})",
                            tn.as_str(),
                            tv.as_str(),
                            ti.as_str()
                        ),
                    ));
                }
                ValueType::Float
            }
            "call" => {
                let target = node
                    .params
                    .get("function")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        Error::new(
                            Code::MaterialMissingInput,
                            format!("{np}/params/function"),
                            "call node requires string parameter \"function\"",
                        )
                    })?;
                let func = functions.get(target).ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/params/function"),
                        format!("unknown material function \"{target}\""),
                    )
                })?;
                for (arg_name, &expected) in &func.inputs {
                    let actual = resolve_input_ty(node, arg_name, &node_types, &np)?;
                    let ok = actual == expected || (actual == ValueType::Float);
                    if !ok {
                        return Err(Error::new(
                            Code::MaterialTypeMismatch,
                            &np,
                            format!(
                                "call to \"{target}\" argument \"{arg_name}\" expects {}, got {}",
                                expected.as_str(),
                                actual.as_str()
                            ),
                        ));
                    }
                }
                fn_return_types[target]
            }
            other => {
                return Err(Error::new(
                    Code::MaterialUnknownNode,
                    format!("{np}/type"),
                    format!("unknown material node type \"{other}\""),
                ));
            }
        };
        node_types.insert(id.clone(), ty);
    }

    Ok(ValidatedScope { order, node_types })
}

fn is_known_node_type(ty: &str) -> bool {
    matches!(
        ty,
        "constant"
            | "param"
            | "uv"
            | "position"
            | "normal"
            | "vertex_color"
            | "add"
            | "sub"
            | "mul"
            | "div"
            | "mix"
            | "clamp"
            | "pow"
            | "dot"
            | "normalize"
            | "separate"
            | "combine"
            | "fresnel"
            | "texture"
            | "noise"
            | "fbm"
            | "voronoi"
            | "checker"
            | "gradient"
            | "call"
    )
}

fn check_required_inputs(
    node: &GraphNode,
    np: &str,
    functions: &BTreeMap<String, GraphFunction>,
) -> Result<(), Error> {
    let required: &[&str] = match node.node_type.as_str() {
        "add" | "sub" | "mul" | "div" | "dot" => &["a", "b"],
        "pow" => &["base", "exp"],
        "mix" => &["a", "b", "t"],
        "clamp" => &["value", "min", "max"],
        "normalize" | "separate" => &["value"],
        "combine" => &["x", "y"],
        "fresnel" => &["normal", "view", "ior"],
        "call" => {
            let target = node
                .params
                .get("function")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/params/function"),
                        "call node requires string parameter \"function\"",
                    )
                })?;
            let func = functions.get(target).ok_or_else(|| {
                Error::new(
                    Code::MaterialMissingInput,
                    format!("{np}/params/function"),
                    format!("unknown material function \"{target}\""),
                )
            })?;
            for arg in func.inputs.keys() {
                if !node.inputs.contains_key(arg) {
                    return Err(Error::new(
                        Code::MaterialMissingInput,
                        format!("{np}/inputs/{arg}"),
                        format!("call to \"{target}\" is missing input \"{arg}\""),
                    ));
                }
            }
            return Ok(());
        }
        _ => &[],
    };
    for &slot in required {
        if !node.inputs.contains_key(slot) {
            return Err(Error::new(
                Code::MaterialMissingInput,
                format!("{np}/inputs/{slot}"),
                format!(
                    "{} node is missing required input \"{slot}\"",
                    node.node_type
                ),
            ));
        }
    }
    Ok(())
}

/// Resolve a material ID across `material_graphs` (and legacy `materials`) without mutating parents.
pub fn resolve_material(
    materials: &BTreeMap<String, Material>,
    graphs: &BTreeMap<String, MaterialDef>,
    id: &str,
) -> Result<ResolvedMaterial, Error> {
    if !materials.contains_key(id) && !graphs.contains_key(id) {
        return Err(Error::new(
            Code::MaterialNotFound,
            "/id",
            format!("material \"{id}\" does not exist"),
        ));
    }

    // Walk instance chain from child -> root while detecting cycles.
    let mut visited = BTreeSet::new();
    let mut chain: Vec<&BTreeMap<String, ParamValue>> = Vec::new();
    let mut current = id;
    let mut resolved_from: Option<String> = None;
    let (model, graph) = loop {
        if !visited.insert(current.to_owned()) {
            return Err(Error::new(
                Code::MaterialGraphCycle,
                "/parent",
                format!("material instance cycle involving \"{current}\""),
            ));
        }
        match graphs.get(current) {
            Some(MaterialDef::Graph { model, graph }) => break (*model, graph.clone()),
            Some(MaterialDef::Instance { parent, params }) => {
                if resolved_from.is_none() {
                    resolved_from = Some(parent.clone());
                }
                if !materials.contains_key(parent) && !graphs.contains_key(parent) {
                    return Err(Error::new(
                        Code::MaterialNotFound,
                        "/parent",
                        format!("parent material \"{parent}\" does not exist"),
                    ));
                }
                chain.push(params);
                current = parent.as_str();
            }
            None => {
                let legacy = materials.get(current).ok_or_else(|| {
                    Error::new(
                        Code::MaterialNotFound,
                        "/parent",
                        format!("material \"{current}\" does not exist"),
                    )
                })?;
                break (MaterialModel::Layered, migrate_legacy_material(legacy));
            }
        }
    };

    let validated = validate_graph(&graph)?;
    let mut params: BTreeMap<String, ParamValue> = validated
        .parameters
        .iter()
        .map(|(name, (_, default_val))| (name.clone(), default_val.clone()))
        .collect();

    // Apply overrides from ancestor -> descendant.
    for overrides in chain.into_iter().rev() {
        apply_param_overrides(&validated, &mut params, overrides)?;
    }

    Ok(ResolvedMaterial {
        model,
        graph,
        validated,
        params,
        resolved_from,
    })
}

/// Validate and merge instance parameter overrides against declared graph parameters.
pub fn apply_param_overrides(
    validated: &ValidatedGraph,
    target: &mut BTreeMap<String, ParamValue>,
    overrides: &BTreeMap<String, ParamValue>,
) -> Result<(), Error> {
    for (name, val) in overrides {
        let path = format!("/params/{name}");
        if !val.is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                &path,
                format!("parameter \"{name}\" override must be finite"),
            ));
        }
        let Some((expected_ty, _)) = validated.parameters.get(name) else {
            return Err(Error::new(
                Code::MaterialUnknownParameter,
                &path,
                format!("parent material does not declare parameter \"{name}\""),
            ));
        };
        let coerced = val.coerce_to(*expected_ty).ok_or_else(|| {
            Error::new(
                Code::MaterialTypeMismatch,
                &path,
                format!(
                    "parameter \"{name}\" expects {}, got {}",
                    expected_ty.as_str(),
                    val.value_type().as_str()
                ),
            )
        })?;
        target.insert(name.clone(), coerced);
    }
    Ok(())
}

/// Validate every stored material graph and instance chain in a scene.
pub fn validate_scene(scene: &Scene) -> crate::scene::Result<()> {
    for id in scene.material_graphs.keys() {
        if !valid_id(id) {
            return fail(format!("invalid material graph ID: {id}"));
        }
        if !scene.materials.contains_key(id) {
            return fail(format!("material graph missing base material entry: {id}"));
        }
        resolve_material(&scene.materials, &scene.material_graphs, id)?;
    }
    Ok(())
}

/// Visit material-parent references from material instances for `references.rs`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    for (id, def) in &scene.material_graphs {
        if let MaterialDef::Instance { parent, .. } = def {
            visit(
                crate::references::Referrer::MaterialGraph(id),
                crate::references::Named::Material,
                parent,
            );
        }
    }
}

/// Rewrite instance parent references when materials are renamed.
pub(crate) fn rename_material_references(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for def in scene.material_graphs.values_mut() {
        if let MaterialDef::Instance { parent, .. } = def {
            if let Some(new_id) = renames.get(parent.as_str()) {
                parent.clone_from(new_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_migration_round_trips_constants() {
        let legacy = Material {
            base_color: [0.2, 0.4, 0.6, 0.8],
            roughness: 0.35,
            metallic: 0.9,
        };
        let graph = migrate_legacy_material(&legacy);
        let validated = validate_graph(&graph).unwrap();
        assert_eq!(validated.root.order.len(), 5);
        assert_eq!(validated.root.node_types["base_color"], ValueType::Vec3);
        assert_eq!(validated.root.node_types["opacity"], ValueType::Float);
    }

    #[test]
    fn detects_node_and_function_cycles() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "a".to_owned(),
            GraphNode {
                node_type: "add".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("a".into(), "b".into()), ("b".into(), "b".into())]),
            },
        );
        nodes.insert(
            "b".to_owned(),
            GraphNode {
                node_type: "add".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("a".into(), "a".into()), ("b".into(), "a".into())]),
            },
        );
        let g = MaterialGraph {
            nodes,
            outputs: MaterialOutputs::default(),
            functions: BTreeMap::new(),
        };
        let err = validate_graph(&g).unwrap_err();
        assert_eq!(err.code, Code::MaterialGraphCycle);
        assert_eq!(err.path, "/nodes/a");
    }

    #[test]
    fn float_splats_but_vec2_and_vec3_do_not() {
        assert_eq!(
            unify_splat(ValueType::Float, ValueType::Vec3),
            Some(ValueType::Vec3)
        );
        assert_eq!(unify_splat(ValueType::Vec2, ValueType::Vec3), None);
    }

    #[test]
    fn duplicate_edges_to_same_node_are_not_a_cycle() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "x".to_owned(),
            GraphNode {
                node_type: "constant".to_owned(),
                params: BTreeMap::from([("value".into(), serde_json::json!(2.0))]),
                inputs: BTreeMap::new(),
            },
        );
        nodes.insert(
            "sq".to_owned(),
            GraphNode {
                node_type: "mul".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("a".into(), "x".into()), ("b".into(), "x".into())]),
            },
        );
        let g = MaterialGraph {
            nodes,
            outputs: MaterialOutputs {
                roughness: Some("sq".into()),
                ..MaterialOutputs::default()
            },
            functions: BTreeMap::new(),
        };
        let validated = validate_graph(&g).expect("repeated edge must not trigger cycle");
        assert_eq!(validated.root.order, vec!["x", "sq"]);
    }
}
