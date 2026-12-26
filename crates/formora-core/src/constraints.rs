//! Constraint and inverse kinematics authoring data model and validation.
//! See `docs/constraints.md`.
use crate::error::{Code, Error, quoted};
use crate::scene::{self, Scene, fail, valid_id, valid_vertex_group_id};
use glam::DMat4;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of constraints allowed in one scene.
pub const MAX_CONSTRAINTS_PER_SCENE: usize = 4096;
/// Minimum allowed IK chain length.
pub const MIN_IK_CHAIN_LENGTH: usize = 1;
/// Maximum allowed IK chain length.
pub const MAX_IK_CHAIN_LENGTH: usize = 32;
/// Default FABRIK convergence tolerance in metres.
pub const DEFAULT_IK_TOLERANCE: f64 = 1e-5;
/// Default FABRIK iteration limit.
pub const DEFAULT_IK_MAX_ITERATIONS: usize = 64;
/// Maximum allowed FABRIK iteration limit.
pub const MAX_IK_ITERATIONS: usize = 1024;

pub fn default_true() -> bool {
    true
}

pub fn default_influence() -> f64 {
    1.0
}

pub fn default_axes() -> [bool; 3] {
    [true, true, true]
}

pub fn default_ik_tolerance() -> f64 {
    DEFAULT_IK_TOLERANCE
}

pub fn default_ik_max_iterations() -> usize {
    DEFAULT_IK_MAX_ITERATIONS
}

pub fn default_identity_mat4() -> [[f64; 4]; 4] {
    DMat4::IDENTITY.to_cols_array_2d()
}

/// Owner to which a constraint is attached: either a rig bone or a scene entity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConstraintOwner {
    Bone { rig: String, bone: String },
    Entity { entity: String },
}

/// World-space transform target referenced by a constraint or IK pole.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConstraintTarget {
    Entity { id: String },
    Bone { rig: String, bone: String },
}

impl ConstraintTarget {
    /// Returns the owner node represented by this target in the dependency graph.
    pub fn as_owner(&self) -> ConstraintOwner {
        match self {
            Self::Entity { id } => ConstraintOwner::Entity { entity: id.clone() },
            Self::Bone { rig, bone } => ConstraintOwner::Bone {
                rig: rig.clone(),
                bone: bone.clone(),
            },
        }
    }
}

/// Coordinate space used by limit constraints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintSpace {
    #[default]
    Local,
    World,
}

/// Signed cardinal axis used by the `aim` constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintAxis {
    PosX,
    PosY,
    PosZ,
    NegX,
    NegY,
    NegZ,
}

impl ConstraintAxis {
    pub fn default_aim() -> Self {
        Self::PosY
    }

    pub fn default_up() -> Self {
        Self::PosZ
    }

    pub fn vector(self) -> [f64; 3] {
        match self {
            Self::PosX => [1.0, 0.0, 0.0],
            Self::PosY => [0.0, 1.0, 0.0],
            Self::PosZ => [0.0, 0.0, 1.0],
            Self::NegX => [-1.0, 0.0, 0.0],
            Self::NegY => [0.0, -1.0, 0.0],
            Self::NegZ => [0.0, 0.0, -1.0],
        }
    }

    pub fn is_collinear(self, other: Self) -> bool {
        let a = self.vector();
        let b = other.vector();
        (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).abs() > 0.5
    }
}

/// Parameters specific to each of the 8 supported constraint types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConstraintParams {
    Ik {
        target: ConstraintTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pole: Option<ConstraintTarget>,
        #[serde(default)]
        pole_angle_degrees: f64,
        chain_length: usize,
        #[serde(default = "default_ik_tolerance")]
        tolerance: f64,
        #[serde(default = "default_ik_max_iterations")]
        max_iterations: usize,
    },
    CopyLocation {
        target: ConstraintTarget,
        #[serde(default = "default_axes")]
        axes: [bool; 3],
        #[serde(default)]
        offset: bool,
    },
    CopyRotation {
        target: ConstraintTarget,
        #[serde(default = "default_axes")]
        axes: [bool; 3],
    },
    CopyTransforms {
        target: ConstraintTarget,
    },
    LimitLocation {
        #[serde(default)]
        min: [Option<f64>; 3],
        #[serde(default)]
        max: [Option<f64>; 3],
        #[serde(default)]
        space: ConstraintSpace,
    },
    LimitRotation {
        #[serde(default)]
        min_degrees: [Option<f64>; 3],
        #[serde(default)]
        max_degrees: [Option<f64>; 3],
        #[serde(default)]
        space: ConstraintSpace,
    },
    Aim {
        target: ConstraintTarget,
        #[serde(default = "ConstraintAxis::default_aim")]
        aim_axis: ConstraintAxis,
        #[serde(default = "ConstraintAxis::default_up")]
        up_axis: ConstraintAxis,
    },
    ChildOf {
        target: ConstraintTarget,
        #[serde(default = "default_identity_mat4")]
        inverse_matrix: [[f64; 4]; 4],
    },
}

impl ConstraintParams {
    /// Short snake-case constraint type name.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Ik { .. } => "ik",
            Self::CopyLocation { .. } => "copy_location",
            Self::CopyRotation { .. } => "copy_rotation",
            Self::CopyTransforms { .. } => "copy_transforms",
            Self::LimitLocation { .. } => "limit_location",
            Self::LimitRotation { .. } => "limit_rotation",
            Self::Aim { .. } => "aim",
            Self::ChildOf { .. } => "child_of",
        }
    }

    /// Primary target reference, if this constraint type has one.
    pub fn target(&self) -> Option<&ConstraintTarget> {
        match self {
            Self::Ik { target, .. }
            | Self::CopyLocation { target, .. }
            | Self::CopyRotation { target, .. }
            | Self::CopyTransforms { target }
            | Self::Aim { target, .. }
            | Self::ChildOf { target, .. } => Some(target),
            Self::LimitLocation { .. } | Self::LimitRotation { .. } => None,
        }
    }

    /// Optional IK pole target reference.
    pub fn pole(&self) -> Option<&ConstraintTarget> {
        match self {
            Self::Ik { pole, .. } => pole.as_ref(),
            _ => None,
        }
    }
}

/// One authored constraint stored in `Scene::constraints`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Constraint {
    pub owner: ConstraintOwner,
    #[serde(default)]
    pub order: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_influence")]
    pub influence: f64,
    pub params: ConstraintParams,
}

impl Constraint {
    /// Checks whether this constraint references the given `(rig_id, bone_name)` as owner, target, or pole.
    pub fn references_bone(&self, rig_id: &str, bone_name: &str) -> bool {
        if matches!(&self.owner, ConstraintOwner::Bone { rig, bone } if rig == rig_id && bone == bone_name)
        {
            return true;
        }
        let target_matches = |t: &ConstraintTarget| matches!(t, ConstraintTarget::Bone { rig, bone } if rig == rig_id && bone == bone_name);
        self.params.target().is_some_and(target_matches)
            || self.params.pole().is_some_and(target_matches)
    }

    /// Checks whether this constraint references `(rig_id, bone_name)` as owner, target, pole,
    /// OR as any ancestor bone inside its IK chain.
    pub fn references_bone_in_scene(&self, scene: &Scene, rig_id: &str, bone_name: &str) -> bool {
        if self.references_bone(rig_id, bone_name) {
            return true;
        }
        if let (ConstraintOwner::Bone { rig, bone }, ConstraintParams::Ik { chain_length, .. }) =
            (&self.owner, &self.params)
        {
            if rig == rig_id {
                if let Ok(chain) = resolve_ik_chain(scene, rig, bone, *chain_length) {
                    return chain.iter().any(|b| b == bone_name);
                }
            }
        }
        false
    }
}

/// Walks `chain_length` bones ending at `bone_name` up its ancestor chain in `rig_id`.
/// Returns bone names ordered `[root, ..., parent, bone_name]`.
pub fn resolve_ik_chain(
    scene: &Scene,
    rig_id: &str,
    bone_name: &str,
    chain_length: usize,
) -> Result<Vec<String>, Error> {
    if !(MIN_IK_CHAIN_LENGTH..=MAX_IK_CHAIN_LENGTH).contains(&chain_length) {
        return Err(Error::new(
            Code::ConstraintChainInvalid,
            "/chain_length",
            format!(
                "IK chain_length {chain_length} must be between {MIN_IK_CHAIN_LENGTH} and {MAX_IK_CHAIN_LENGTH}"
            ),
        ));
    }
    let rig = scene.rigs.get(rig_id).ok_or_else(|| {
        Error::new(
            Code::RigNotFound,
            "/rig",
            format!("there is no rig {}", quoted(rig_id)),
        )
    })?;
    if !rig.bones.contains_key(bone_name) {
        return Err(Error::new(
            Code::RigBoneNotFound,
            "/bone",
            format!("rig {} has no bone {}", quoted(rig_id), quoted(bone_name)),
        ));
    }
    let mut rev = Vec::with_capacity(chain_length);
    let mut cur = Some(bone_name.to_owned());
    while rev.len() < chain_length {
        let Some(name) = cur else {
            return Err(Error::new(
                Code::ConstraintChainInvalid,
                "/chain_length",
                format!(
                    "bone {} on rig {} only has {} bone(s) in its ancestor chain, fewer than requested chain_length {chain_length}",
                    quoted(bone_name),
                    quoted(rig_id),
                    rev.len()
                ),
            ));
        };
        let bone = rig.bones.get(&name).ok_or_else(|| {
            Error::new(
                Code::RigBoneNotFound,
                "/bone",
                format!("rig {} has no bone {}", quoted(rig_id), quoted(&name)),
            )
        })?;
        cur = bone.parent.clone();
        rev.push(name);
    }
    rev.reverse();
    Ok(rev)
}

/// Validates that no dependency cycle exists across all constraints and hierarchies in `scene`.
/// Returns deterministic topological owner order (Kahn's algorithm with `BTreeSet` min-queue).
pub fn topological_owner_order(
    scene: &Scene,
    constraints: &BTreeMap<String, Constraint>,
) -> Result<Vec<ConstraintOwner>, Error> {
    let mut nodes: BTreeSet<ConstraintOwner> = BTreeSet::new();
    let mut outgoing: BTreeMap<ConstraintOwner, BTreeSet<ConstraintOwner>> = BTreeMap::new();
    let mut indegree: BTreeMap<ConstraintOwner, usize> = BTreeMap::new();

    // Collect IK chains up front so bone parent->child links internal to an IK chain are
    // replaced by `ik_owner -> chain_ancestor` propagation edges (avoiding false cycles).
    let mut ik_chains: Vec<(String, ConstraintOwner, Vec<String>)> = Vec::new();
    let mut ik_internal_edges: BTreeSet<(String, String, String)> = BTreeSet::new();
    for c in constraints.values() {
        if let (ConstraintOwner::Bone { rig, bone }, ConstraintParams::Ik { chain_length, .. }) =
            (&c.owner, &c.params)
        {
            if let Ok(chain) = resolve_ik_chain(scene, rig, bone, *chain_length) {
                for pair in chain.windows(2) {
                    ik_internal_edges.insert((rig.clone(), pair[0].clone(), pair[1].clone()));
                }
                ik_chains.push((rig.clone(), c.owner.clone(), chain));
            }
        }
    }

    // 1. Entity hierarchy edges: parent -> child.
    for (eid, entity) in &scene.entities {
        let child = ConstraintOwner::Entity {
            entity: eid.clone(),
        };
        nodes.insert(child.clone());
        indegree.entry(child.clone()).or_insert(0);
        if let Some(parent_id) = &entity.parent {
            let parent = ConstraintOwner::Entity {
                entity: parent_id.clone(),
            };
            nodes.insert(parent.clone());
            indegree.entry(parent.clone()).or_insert(0);
            if outgoing.entry(parent).or_default().insert(child.clone()) {
                *indegree.entry(child).or_insert(0) += 1;
            }
        }
    }

    // 2. Bone hierarchy edges: parent -> child for links NOT internal to any IK chain.
    for (rig_id, rig_data) in &scene.rigs {
        for (bone_name, bone) in &rig_data.bones {
            let child = ConstraintOwner::Bone {
                rig: rig_id.clone(),
                bone: bone_name.clone(),
            };
            nodes.insert(child.clone());
            indegree.entry(child.clone()).or_insert(0);
            if let Some(parent_name) = &bone.parent {
                if ik_internal_edges.contains(&(
                    rig_id.clone(),
                    parent_name.clone(),
                    bone_name.clone(),
                )) {
                    continue;
                }
                let parent = ConstraintOwner::Bone {
                    rig: rig_id.clone(),
                    bone: parent_name.clone(),
                };
                nodes.insert(parent.clone());
                indegree.entry(parent.clone()).or_insert(0);
                if outgoing.entry(parent).or_default().insert(child.clone()) {
                    *indegree.entry(child).or_insert(0) += 1;
                }
            }
        }
    }

    // 3. IK propagation edges: parent(chain_root) -> chain, and ik_owner -> chain ancestors.
    for (rig_id, ik_owner, chain) in &ik_chains {
        let root_parent = scene
            .rigs
            .get(rig_id)
            .and_then(|rd| rd.bones.get(&chain[0]))
            .and_then(|b| b.parent.clone())
            .map(|p| ConstraintOwner::Bone {
                rig: rig_id.clone(),
                bone: p,
            });
        for b in chain {
            let node = ConstraintOwner::Bone {
                rig: rig_id.clone(),
                bone: b.clone(),
            };
            nodes.insert(node.clone());
            indegree.entry(node.clone()).or_insert(0);
            if let Some(rp) = &root_parent {
                nodes.insert(rp.clone());
                indegree.entry(rp.clone()).or_insert(0);
                if rp != &node && outgoing.entry(rp.clone()).or_default().insert(node.clone()) {
                    *indegree.entry(node.clone()).or_insert(0) += 1;
                }
            }
            if &node != ik_owner
                && outgoing
                    .entry(ik_owner.clone())
                    .or_default()
                    .insert(node.clone())
            {
                *indegree.entry(node).or_insert(0) += 1;
            }
        }
    }

    // 4. Explicit constraint target/pole dependency edges: dep_owner -> affected_owner.
    for (cid, c) in constraints {
        nodes.insert(c.owner.clone());
        indegree.entry(c.owner.clone()).or_insert(0);
        let mut affected = vec![c.owner.clone()];
        if let (ConstraintOwner::Bone { rig, bone }, ConstraintParams::Ik { chain_length, .. }) =
            (&c.owner, &c.params)
        {
            if let Ok(chain) = resolve_ik_chain(scene, rig, bone, *chain_length) {
                for b in chain {
                    let node = ConstraintOwner::Bone {
                        rig: rig.clone(),
                        bone: b,
                    };
                    nodes.insert(node.clone());
                    indegree.entry(node.clone()).or_insert(0);
                    if node != c.owner {
                        affected.push(node);
                    }
                }
            }
        }
        for dep_target in [c.params.target(), c.params.pole()].into_iter().flatten() {
            let dep_owner = dep_target.as_owner();
            nodes.insert(dep_owner.clone());
            indegree.entry(dep_owner.clone()).or_insert(0);
            for dst in &affected {
                if &dep_owner == dst {
                    return Err(Error::new(
                        Code::ConstraintCycle,
                        "/target",
                        format!(
                            "constraint {}: constraint references its own owner or IK chain bone (circular dependency)",
                            quoted(cid)
                        ),
                    )
                    .hint("target a different bone or entity outside the constrained chain"));
                }
                if outgoing
                    .entry(dep_owner.clone())
                    .or_default()
                    .insert(dst.clone())
                {
                    *indegree.entry(dst.clone()).or_insert(0) += 1;
                }
            }
        }
    }

    let mut ready: BTreeSet<ConstraintOwner> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(n, _)| n.clone())
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(node) = ready.pop_first() {
        order.push(node.clone());
        if let Some(nexts) = outgoing.get(&node) {
            for next in nexts {
                if let Some(deg) = indegree.get_mut(next) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(next.clone());
                    }
                }
            }
        }
    }
    if order.len() != nodes.len() {
        return Err(Error::new(
            Code::ConstraintCycle,
            "",
            "constraints form a circular dependency",
        )
        .hint("remove or retarget one constraint to break the cycle"));
    }
    Ok(order)
}

fn check_target_exists(scene: &Scene, id: &str, target: &ConstraintTarget) -> scene::Result<()> {
    match target {
        ConstraintTarget::Entity { id: eid } => {
            if !scene.entities.contains_key(eid) {
                return fail(format!("constraint {id}: missing target entity {eid}"));
            }
        }
        ConstraintTarget::Bone { rig, bone } => {
            let Some(rig_data) = scene.rigs.get(rig) else {
                return fail(format!("constraint {id}: missing target rig {rig}"));
            };
            if !rig_data.bones.contains_key(bone) {
                return fail(format!(
                    "constraint {id}: missing target bone {bone} in rig {rig}"
                ));
            }
        }
    }
    Ok(())
}

fn check_limit_bounds(
    id: &str,
    label: &str,
    min: &[Option<f64>; 3],
    max: &[Option<f64>; 3],
) -> scene::Result<()> {
    for axis in 0..3 {
        if let Some(lo) = min[axis] {
            if !lo.is_finite() {
                return fail(format!(
                    "constraint {id}: {label} min[{axis}] must be finite"
                ));
            }
        }
        if let Some(hi) = max[axis] {
            if !hi.is_finite() {
                return fail(format!(
                    "constraint {id}: {label} max[{axis}] must be finite"
                ));
            }
        }
        if let (Some(lo), Some(hi)) = (min[axis], max[axis]) {
            if lo > hi {
                return fail(format!(
                    "constraint {id}: {label} min[{axis}] ({lo}) exceeds max[{axis}] ({hi})"
                ));
            }
        }
    }
    Ok(())
}

/// Validates a single constraint entry in `scene`.
pub(crate) fn validate_constraint(
    scene: &Scene,
    id: &str,
    constraint: &Constraint,
) -> scene::Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid constraint ID: {id}"));
    }
    if !constraint.influence.is_finite() || !(0.0..=1.0).contains(&constraint.influence) {
        return fail(format!(
            "constraint {id}: influence must be finite and in 0.0..=1.0"
        ));
    }
    match &constraint.owner {
        ConstraintOwner::Entity { entity } => {
            if !scene.entities.contains_key(entity) {
                return fail(format!("constraint {id}: missing owner entity {entity}"));
            }
        }
        ConstraintOwner::Bone { rig, bone } => {
            if !valid_id(rig) || !valid_vertex_group_id(bone) {
                return fail(format!("constraint {id}: invalid owner bone {rig}/{bone}"));
            }
            let Some(rig_data) = scene.rigs.get(rig) else {
                return fail(format!("constraint {id}: missing owner rig {rig}"));
            };
            if !rig_data.bones.contains_key(bone) {
                return fail(format!(
                    "constraint {id}: missing owner bone {bone} in rig {rig}"
                ));
            }
        }
    }
    match &constraint.params {
        ConstraintParams::Ik {
            target,
            pole,
            pole_angle_degrees,
            chain_length,
            tolerance,
            max_iterations,
        } => {
            check_target_exists(scene, id, target)?;
            if let Some(p) = pole {
                check_target_exists(scene, id, p)?;
            }
            if !pole_angle_degrees.is_finite() {
                return fail(format!(
                    "constraint {id}: pole_angle_degrees must be finite"
                ));
            }
            if !tolerance.is_finite() || *tolerance <= 0.0 {
                return fail(format!("constraint {id}: tolerance must be finite and > 0"));
            }
            if !(1..=MAX_IK_ITERATIONS).contains(max_iterations) {
                return fail(format!(
                    "constraint {id}: max_iterations must be in 1..={MAX_IK_ITERATIONS}"
                ));
            }
            match &constraint.owner {
                ConstraintOwner::Bone { rig, bone } => {
                    resolve_ik_chain(scene, rig, bone, *chain_length)?;
                }
                ConstraintOwner::Entity { .. } => {
                    return fail(format!(
                        "constraint {id}: IK constraints require a bone owner"
                    ));
                }
            }
        }
        ConstraintParams::CopyLocation { target, .. }
        | ConstraintParams::CopyRotation { target, .. }
        | ConstraintParams::CopyTransforms { target } => {
            check_target_exists(scene, id, target)?;
        }
        ConstraintParams::LimitLocation { min, max, .. } => {
            check_limit_bounds(id, "limit_location", min, max)?;
        }
        ConstraintParams::LimitRotation {
            min_degrees,
            max_degrees,
            ..
        } => {
            check_limit_bounds(id, "limit_rotation", min_degrees, max_degrees)?;
        }
        ConstraintParams::Aim {
            target,
            aim_axis,
            up_axis,
        } => {
            check_target_exists(scene, id, target)?;
            if aim_axis.is_collinear(*up_axis) {
                return fail(format!(
                    "constraint {id}: aim_axis and up_axis must not be collinear"
                ));
            }
        }
        ConstraintParams::ChildOf {
            target,
            inverse_matrix,
        } => {
            check_target_exists(scene, id, target)?;
            let mat = DMat4::from_cols_array_2d(inverse_matrix);
            if !mat.is_finite() || mat.determinant() == 0.0 {
                return fail(format!(
                    "constraint {id}: child_of inverse_matrix must be finite and invertible"
                ));
            }
        }
    }
    Ok(())
}

/// Validates all constraints and acyclicity on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    if scene.constraints.len() > MAX_CONSTRAINTS_PER_SCENE {
        return fail(format!(
            "scene has {} constraints, exceeding limit of {MAX_CONSTRAINTS_PER_SCENE}",
            scene.constraints.len()
        ));
    }
    for (id, constraint) in &scene.constraints {
        validate_constraint(scene, id, constraint)?;
    }
    if !scene.constraints.is_empty() {
        topological_owner_order(scene, &scene.constraints)?;
    }
    Ok(())
}

/// Visits entity references held by `scene.constraints`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    use crate::references::{Named, Referrer};
    for (id, constraint) in &scene.constraints {
        if let ConstraintOwner::Entity { entity } = &constraint.owner {
            visit(Referrer::Constraint(id), Named::Entity, entity);
        }
        if let Some(ConstraintTarget::Entity { id: target }) = constraint.params.target() {
            visit(Referrer::Constraint(id), Named::Entity, target);
        }
        if let Some(ConstraintTarget::Entity { id: pole }) = constraint.params.pole() {
            visit(Referrer::Constraint(id), Named::Entity, pole);
        }
    }
}

/// Updates entity IDs inside `scene.constraints` after entity renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for constraint in scene.constraints.values_mut() {
        if let ConstraintOwner::Entity { entity } = &mut constraint.owner {
            if let Some(new_id) = renames.get(entity.as_str()) {
                entity.clone_from(new_id);
            }
        }
        match &mut constraint.params {
            ConstraintParams::Ik { target, pole, .. } => {
                if let ConstraintTarget::Entity { id } = target {
                    if let Some(new_id) = renames.get(id.as_str()) {
                        id.clone_from(new_id);
                    }
                }
                if let Some(ConstraintTarget::Entity { id }) = pole {
                    if let Some(new_id) = renames.get(id.as_str()) {
                        id.clone_from(new_id);
                    }
                }
            }
            ConstraintParams::CopyLocation { target, .. }
            | ConstraintParams::CopyRotation { target, .. }
            | ConstraintParams::CopyTransforms { target }
            | ConstraintParams::Aim { target, .. }
            | ConstraintParams::ChildOf { target, .. } => {
                if let ConstraintTarget::Entity { id } = target {
                    if let Some(new_id) = renames.get(id.as_str()) {
                        id.clone_from(new_id);
                    }
                }
            }
            ConstraintParams::LimitLocation { .. } | ConstraintParams::LimitRotation { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{Bone, RigData};
    use crate::scene::{Entity, EntityKind, Transform};

    fn base_scene() -> Scene {
        let mut s = Scene::default();
        for id in ["a", "b", "c"] {
            s.entities.insert(
                id.into(),
                Entity {
                    name: id.into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Empty,
                },
            );
        }
        let mut bones = BTreeMap::new();
        bones.insert(
            "upper".into(),
            Bone {
                parent: None,
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 0.0, 1.0],
                roll: 0.0,
            },
        );
        bones.insert(
            "lower".into(),
            Bone {
                parent: Some("upper".into()),
                head: [0.0, 0.0, 1.0],
                tail: [0.0, 0.0, 2.0],
                roll: 0.0,
            },
        );
        s.rigs.insert(
            "hero".into(),
            RigData {
                bones,
                pose: BTreeMap::new(),
            },
        );
        s
    }

    #[test]
    fn axis_vectors_and_collinearity() {
        let axes = [
            (ConstraintAxis::PosX, [1.0, 0.0, 0.0]),
            (ConstraintAxis::PosY, [0.0, 1.0, 0.0]),
            (ConstraintAxis::PosZ, [0.0, 0.0, 1.0]),
            (ConstraintAxis::NegX, [-1.0, 0.0, 0.0]),
            (ConstraintAxis::NegY, [0.0, -1.0, 0.0]),
            (ConstraintAxis::NegZ, [0.0, 0.0, -1.0]),
        ];
        for (axis, vec) in axes {
            assert_eq!(axis.vector(), vec);
            assert!(axis.is_collinear(axis));
        }
        assert!(ConstraintAxis::PosX.is_collinear(ConstraintAxis::NegX));
        assert!(!ConstraintAxis::PosY.is_collinear(ConstraintAxis::PosZ));
        assert_eq!(ConstraintAxis::default_aim(), ConstraintAxis::PosY);
        assert_eq!(ConstraintAxis::default_up(), ConstraintAxis::PosZ);
    }

    #[test]
    fn validate_all_constraint_variants_and_errors() {
        let mut s = base_scene();
        let make = |owner, params| Constraint {
            owner,
            order: 0,
            enabled: true,
            influence: 1.0,
            params,
        };
        let ent = |id: &str| ConstraintOwner::Entity { entity: id.into() };
        let tent = |id: &str| ConstraintTarget::Entity { id: id.into() };
        let tbone = |rig: &str, bone: &str| ConstraintTarget::Bone {
            rig: rig.into(),
            bone: bone.into(),
        };

        let valid_cases = [
            (
                "ik",
                make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "lower".into(),
                    },
                    ConstraintParams::Ik {
                        target: tent("a"),
                        pole: Some(tent("b")),
                        pole_angle_degrees: 15.0,
                        chain_length: 2,
                        tolerance: 1e-5,
                        max_iterations: 64,
                    },
                ),
            ),
            (
                "cl",
                make(
                    ent("a"),
                    ConstraintParams::CopyLocation {
                        target: tbone("hero", "upper"),
                        axes: [true, false, true],
                        offset: true,
                    },
                ),
            ),
            (
                "cr",
                make(
                    ent("b"),
                    ConstraintParams::CopyRotation {
                        target: tent("c"),
                        axes: [true, true, true],
                    },
                ),
            ),
            (
                "ct",
                make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "upper".into(),
                    },
                    ConstraintParams::CopyTransforms { target: tent("c") },
                ),
            ),
            (
                "ll",
                make(
                    ent("c"),
                    ConstraintParams::LimitLocation {
                        min: [Some(-1.0), None, None],
                        max: [Some(1.0), None, None],
                        space: ConstraintSpace::World,
                    },
                ),
            ),
            (
                "lr",
                make(
                    ent("c"),
                    ConstraintParams::LimitRotation {
                        min_degrees: [Some(-45.0), None, None],
                        max_degrees: [Some(45.0), None, None],
                        space: ConstraintSpace::Local,
                    },
                ),
            ),
            (
                "aim",
                make(
                    ent("c"),
                    ConstraintParams::Aim {
                        target: tbone("hero", "lower"),
                        aim_axis: ConstraintAxis::PosY,
                        up_axis: ConstraintAxis::PosZ,
                    },
                ),
            ),
            (
                "co",
                make(
                    ent("c"),
                    ConstraintParams::ChildOf {
                        target: tent("b"),
                        inverse_matrix: default_identity_mat4(),
                    },
                ),
            ),
        ];
        for (id, c) in &valid_cases {
            validate_constraint(&s, id, c).unwrap();
            assert!(!c.params.kind_name().is_empty());
        }
        assert!(valid_cases[0].1.references_bone("hero", "lower"));
        assert!(valid_cases[1].1.references_bone("hero", "upper"));
        assert!(!valid_cases[2].1.references_bone("hero", "lower"));

        // Invalid cases.
        assert!(validate_constraint(&s, "bad id", &valid_cases[1].1).is_err());
        let mut bad_inf = valid_cases[1].1.clone();
        bad_inf.influence = 1.5;
        assert!(validate_constraint(&s, "bi", &bad_inf).is_err());
        assert!(
            validate_constraint(
                &s,
                "me",
                &make(
                    ent("ghost"),
                    ConstraintParams::CopyTransforms { target: tent("a") }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mb",
                &make(
                    ConstraintOwner::Bone {
                        rig: "bad rig".into(),
                        bone: "x".into()
                    },
                    ConstraintParams::LimitLocation {
                        min: [None; 3],
                        max: [None; 3],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mr",
                &make(
                    ConstraintOwner::Bone {
                        rig: "ghost".into(),
                        bone: "x".into()
                    },
                    ConstraintParams::LimitLocation {
                        min: [None; 3],
                        max: [None; 3],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mb2",
                &make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "ghost".into()
                    },
                    ConstraintParams::LimitLocation {
                        min: [None; 3],
                        max: [None; 3],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mt",
                &make(
                    ent("a"),
                    ConstraintParams::CopyLocation {
                        target: tent("ghost"),
                        axes: [true; 3],
                        offset: false
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mtr",
                &make(
                    ent("a"),
                    ConstraintParams::CopyLocation {
                        target: tbone("ghost", "b"),
                        axes: [true; 3],
                        offset: false
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "mtb",
                &make(
                    ent("a"),
                    ConstraintParams::CopyLocation {
                        target: tbone("hero", "ghost"),
                        axes: [true; 3],
                        offset: false
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ik_ent",
                &make(
                    ent("a"),
                    ConstraintParams::Ik {
                        target: tent("b"),
                        pole: None,
                        pole_angle_degrees: 0.0,
                        chain_length: 2,
                        tolerance: 1e-5,
                        max_iterations: 64
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ik_nan",
                &make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "lower".into()
                    },
                    ConstraintParams::Ik {
                        target: tent("a"),
                        pole: None,
                        pole_angle_degrees: f64::NAN,
                        chain_length: 2,
                        tolerance: 1e-5,
                        max_iterations: 64
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ik_tol",
                &make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "lower".into()
                    },
                    ConstraintParams::Ik {
                        target: tent("a"),
                        pole: None,
                        pole_angle_degrees: 0.0,
                        chain_length: 2,
                        tolerance: 0.0,
                        max_iterations: 64
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ik_iter",
                &make(
                    ConstraintOwner::Bone {
                        rig: "hero".into(),
                        bone: "lower".into()
                    },
                    ConstraintParams::Ik {
                        target: tent("a"),
                        pole: None,
                        pole_angle_degrees: 0.0,
                        chain_length: 2,
                        tolerance: 1e-5,
                        max_iterations: 0
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ll_bad",
                &make(
                    ent("a"),
                    ConstraintParams::LimitLocation {
                        min: [Some(2.0), None, None],
                        max: [Some(1.0), None, None],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "ll_nan",
                &make(
                    ent("a"),
                    ConstraintParams::LimitLocation {
                        min: [Some(f64::NAN), None, None],
                        max: [None; 3],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "lr_nan",
                &make(
                    ent("a"),
                    ConstraintParams::LimitRotation {
                        min_degrees: [None; 3],
                        max_degrees: [Some(f64::INFINITY), None, None],
                        space: ConstraintSpace::Local
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "aim_col",
                &make(
                    ent("a"),
                    ConstraintParams::Aim {
                        target: tent("b"),
                        aim_axis: ConstraintAxis::PosZ,
                        up_axis: ConstraintAxis::NegZ
                    }
                )
            )
            .is_err()
        );
        assert!(
            validate_constraint(
                &s,
                "co_zero",
                &make(
                    ent("a"),
                    ConstraintParams::ChildOf {
                        target: tent("b"),
                        inverse_matrix: DMat4::ZERO.to_cols_array_2d()
                    }
                )
            )
            .is_err()
        );

        // Chain resolution error paths.
        assert_eq!(
            resolve_ik_chain(&s, "missing", "lower", 2)
                .unwrap_err()
                .code,
            Code::RigNotFound
        );
        assert_eq!(
            resolve_ik_chain(&s, "hero", "missing", 2).unwrap_err().code,
            Code::RigBoneNotFound
        );
        assert_eq!(
            resolve_ik_chain(&s, "hero", "lower", 0).unwrap_err().code,
            Code::ConstraintChainInvalid
        );
        assert_eq!(
            resolve_ik_chain(&s, "hero", "lower", 3).unwrap_err().code,
            Code::ConstraintChainInvalid
        );

        // Visit references + rename entity targets.
        s.constraints
            .insert("c_ik".into(), valid_cases[0].1.clone());
        s.constraints
            .insert("c_cl".into(), valid_cases[1].1.clone());
        s.constraints
            .insert("c_co".into(), valid_cases[7].1.clone());
        s.constraints
            .insert("c_ll".into(), valid_cases[4].1.clone());
        // c_ik (hero/lower+upper -> a) + c_cl (a -> hero/upper) is a cross-domain cycle.
        assert!(validate(&s).is_err());
        s.constraints.remove("c_cl");
        validate(&s).unwrap();
        s.constraints
            .insert("c_cl".into(), valid_cases[1].1.clone());
        let mut seen = Vec::new();
        visit_references(&s, |r, _, name| seen.push((r.to_string(), name.to_owned())));
        assert!(seen.iter().any(|(_, n)| n == "a"));
        assert!(seen.iter().any(|(_, n)| n == "b"));
        let renames = BTreeMap::from([("a".into(), "a2".into()), ("b".into(), "b2".into())]);
        rename_entity_targets(&mut s, &renames);
        assert_eq!(
            s.constraints["c_ik"].params.target(),
            Some(&ConstraintTarget::Entity { id: "a2".into() })
        );
        assert_eq!(
            s.constraints["c_ik"].params.pole(),
            Some(&ConstraintTarget::Entity { id: "b2".into() })
        );
        assert_eq!(
            s.constraints["c_co"].params.target(),
            Some(&ConstraintTarget::Entity { id: "b2".into() })
        );

        // Cycle error on self-referencing IK chain and 2-node mutual cycle.
        let mut cyc = base_scene();
        cyc.constraints.insert(
            "self_ik".into(),
            make(
                ConstraintOwner::Bone {
                    rig: "hero".into(),
                    bone: "lower".into(),
                },
                ConstraintParams::Ik {
                    target: tbone("hero", "upper"),
                    pole: None,
                    pole_angle_degrees: 0.0,
                    chain_length: 2,
                    tolerance: 1e-5,
                    max_iterations: 64,
                },
            ),
        );
        assert_eq!(
            topological_owner_order(&cyc, &cyc.constraints)
                .unwrap_err()
                .code,
            Code::ConstraintCycle
        );

        let mut mut_cyc = base_scene();
        mut_cyc.constraints.insert(
            "c1".into(),
            make(
                ent("a"),
                ConstraintParams::CopyLocation {
                    target: tent("b"),
                    axes: [true; 3],
                    offset: false,
                },
            ),
        );
        mut_cyc.constraints.insert(
            "c2".into(),
            make(
                ent("b"),
                ConstraintParams::CopyLocation {
                    target: tent("a"),
                    axes: [true; 3],
                    offset: false,
                },
            ),
        );
        assert_eq!(
            topological_owner_order(&mut_cyc, &mut_cyc.constraints)
                .unwrap_err()
                .code,
            Code::ConstraintCycle
        );
    }
}
