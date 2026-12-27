//! Non-destructive modifier stack data model, validation, and dependency ordering.
//! See `docs/modifiers.md`.
use crate::error::{Code, Error, quoted};
use crate::references::{Named, Referrer};
use crate::scene::{EntityKind, Result, Scene, SceneError, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of modifiers allowed on a single entity.
pub const MAX_MODIFIERS_PER_ENTITY: usize = 32;
/// Maximum number of faces allowed in an evaluated modifier result.
pub const MAX_EVALUATED_FACES: usize = 4_000_000;
/// Maximum number of copies allowed in an `array` modifier.
pub const MAX_ARRAY_COUNT: usize = 10_000;
/// Maximum Catmull-Clark subdivision level.
pub const MAX_SUBDIVISION_LEVELS: u32 = 6;
/// Maximum grid points allocated by a voxel `remesh` modifier.
pub const MAX_REMESH_GRID_POINTS: usize = 64_000_000;

fn default_true() -> bool {
    true
}

fn default_mirror_axes() -> [bool; 3] {
    [true, false, false]
}

fn default_merge_threshold() -> f64 {
    1e-5
}

fn default_array_count() -> usize {
    2
}

fn default_array_offset() -> [f64; 3] {
    [1.0, 0.0, 0.0]
}

fn default_solidify_thickness() -> f64 {
    0.1
}

fn default_subdivision_levels() -> u32 {
    1
}

fn default_crease_attribute() -> Option<String> {
    Some("crease".to_owned())
}

fn default_decimate_ratio() -> f64 {
    0.5
}

fn default_voxel_size() -> f64 {
    0.1
}

fn default_displace_strength() -> f64 {
    0.1
}

fn default_displace_frequency() -> f64 {
    1.0
}

/// One authored modifier entry in `Scene::modifiers[entity_id]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Modifier {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub kind: ModifierKind,
}

impl Modifier {
    /// Returns the entity ID referenced by this modifier, if any (`shrinkwrap`, `boolean`).
    pub fn target_entity(&self) -> Option<&str> {
        self.kind.target_entity()
    }

    /// Returns the canonical modifier type tag name.
    pub fn type_name(&self) -> &'static str {
        self.kind.type_name()
    }
}

/// Boundary rule for Catmull-Clark subdivision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryRule {
    Smooth,
    #[default]
    KeepCorners,
    Sharp,
}

/// Projection mode for `shrinkwrap`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShrinkwrapMode {
    #[default]
    NearestSurface,
    NearestVertex,
}

/// Scalar source for `displace`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DisplaceMode {
    #[default]
    Constant,
    Attribute,
    Noise,
}

/// Displacement direction for `displace`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DisplaceDirection {
    #[default]
    Normal,
    X,
    Y,
    Z,
}

/// Boolean operation mode for the `boolean` modifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BooleanModifierOp {
    Union,
    #[default]
    Difference,
    Intersect,
}

/// Triangulation strategy for `triangulate`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriangulateMethod {
    #[default]
    EarClip,
    Fan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorParams {
    #[serde(default = "default_mirror_axes")]
    pub axes: [bool; 3],
    #[serde(default)]
    pub offset: [f64; 3],
    #[serde(default = "default_merge_threshold")]
    pub merge_threshold: f64,
    #[serde(default)]
    pub clip: bool,
}

impl Default for MirrorParams {
    fn default() -> Self {
        Self {
            axes: default_mirror_axes(),
            offset: [0.0; 3],
            merge_threshold: default_merge_threshold(),
            clip: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArrayParams {
    #[serde(default = "default_array_count")]
    pub count: usize,
    #[serde(default = "default_array_offset")]
    pub offset: [f64; 3],
    #[serde(default)]
    pub relative_offset: [f64; 3],
    #[serde(default)]
    pub merge: bool,
    #[serde(default = "default_merge_threshold")]
    pub merge_threshold: f64,
}

impl Default for ArrayParams {
    fn default() -> Self {
        Self {
            count: default_array_count(),
            offset: default_array_offset(),
            relative_offset: [0.0; 3],
            merge: false,
            merge_threshold: default_merge_threshold(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SolidifyParams {
    #[serde(default = "default_solidify_thickness")]
    pub thickness: f64,
    #[serde(default)]
    pub offset: f64,
}

impl Default for SolidifyParams {
    fn default() -> Self {
        Self {
            thickness: default_solidify_thickness(),
            offset: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubdivisionParams {
    #[serde(default = "default_subdivision_levels")]
    pub levels: u32,
    #[serde(default = "default_crease_attribute")]
    pub crease_attribute: Option<String>,
    #[serde(default)]
    pub boundary_rule: BoundaryRule,
}

impl Default for SubdivisionParams {
    fn default() -> Self {
        Self {
            levels: default_subdivision_levels(),
            crease_attribute: default_crease_attribute(),
            boundary_rule: BoundaryRule::KeepCorners,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecimateParams {
    #[serde(default = "default_decimate_ratio")]
    pub ratio: f64,
    #[serde(default)]
    pub target_faces: Option<usize>,
}

impl Default for DecimateParams {
    fn default() -> Self {
        Self {
            ratio: default_decimate_ratio(),
            target_faces: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemeshParams {
    #[serde(default = "default_voxel_size")]
    pub voxel_size: f64,
    #[serde(default)]
    pub iso_level: f64,
}

impl Default for RemeshParams {
    fn default() -> Self {
        Self {
            voxel_size: default_voxel_size(),
            iso_level: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShrinkwrapParams {
    pub target: String,
    #[serde(default)]
    pub mode: ShrinkwrapMode,
    #[serde(default)]
    pub offset: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DisplaceParams {
    #[serde(default)]
    pub mode: DisplaceMode,
    #[serde(default = "default_displace_strength")]
    pub strength: f64,
    #[serde(default)]
    pub midlevel: f64,
    #[serde(default)]
    pub attribute: Option<String>,
    #[serde(default)]
    pub direction: DisplaceDirection,
    #[serde(default)]
    pub seed: u64,
    #[serde(default = "default_displace_frequency")]
    pub frequency: f64,
}

impl Default for DisplaceParams {
    fn default() -> Self {
        Self {
            mode: DisplaceMode::Constant,
            strength: default_displace_strength(),
            midlevel: 0.0,
            attribute: None,
            direction: DisplaceDirection::Normal,
            seed: 0,
            frequency: default_displace_frequency(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BooleanParams {
    pub target: String,
    #[serde(default)]
    pub operation: BooleanModifierOp,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TriangulateParams {
    #[serde(default)]
    pub method: TriangulateMethod,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeldParams {
    #[serde(default = "default_merge_threshold")]
    pub distance: f64,
}

impl Default for WeldParams {
    fn default() -> Self {
        Self {
            distance: default_merge_threshold(),
        }
    }
}

/// Discriminated modifier type and typed parameter payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "params", rename_all = "snake_case")]
pub enum ModifierKind {
    Mirror(MirrorParams),
    Array(ArrayParams),
    Solidify(SolidifyParams),
    Subdivision(SubdivisionParams),
    Decimate(DecimateParams),
    Remesh(RemeshParams),
    Shrinkwrap(ShrinkwrapParams),
    Displace(DisplaceParams),
    Boolean(BooleanParams),
    Triangulate(TriangulateParams),
    Weld(WeldParams),
}

impl ModifierKind {
    /// Returns the entity ID referenced by this modifier, if any.
    pub fn target_entity(&self) -> Option<&str> {
        match self {
            Self::Shrinkwrap(p) => Some(&p.target),
            Self::Boolean(p) => Some(&p.target),
            _ => None,
        }
    }

    /// Returns a mutable reference to the referenced entity ID, if any.
    pub fn target_entity_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Shrinkwrap(p) => Some(&mut p.target),
            Self::Boolean(p) => Some(&mut p.target),
            _ => None,
        }
    }

    /// Returns the canonical modifier type tag name.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Mirror(_) => "mirror",
            Self::Array(_) => "array",
            Self::Solidify(_) => "solidify",
            Self::Subdivision(_) => "subdivision",
            Self::Decimate(_) => "decimate",
            Self::Remesh(_) => "remesh",
            Self::Shrinkwrap(_) => "shrinkwrap",
            Self::Displace(_) => "displace",
            Self::Boolean(_) => "boolean",
            Self::Triangulate(_) => "triangulate",
            Self::Weld(_) => "weld",
        }
    }

    /// Validates parameter ranges and finiteness, returning an error suitable for operations.
    pub fn validate_params(&self, path: &str) -> std::result::Result<(), Error> {
        let bad = |field: &str, msg: String| {
            let p = if field.is_empty() {
                path.to_owned()
            } else {
                format!("{path}/{field}")
            };
            Err(Error::new(Code::ModifierInvalidParameter, p, msg))
        };
        match self {
            Self::Mirror(p) => {
                if !p.offset.iter().all(|v| v.is_finite()) {
                    return bad("offset", "mirror offset values must be finite".into());
                }
                if !p.merge_threshold.is_finite() || p.merge_threshold < 0.0 {
                    return bad(
                        "merge_threshold",
                        "merge_threshold must be finite and >= 0".into(),
                    );
                }
            }
            Self::Array(p) => {
                if !(1..=MAX_ARRAY_COUNT).contains(&p.count) {
                    return bad(
                        "count",
                        format!("array count must be between 1 and {MAX_ARRAY_COUNT}"),
                    );
                }
                if !p.offset.iter().all(|v| v.is_finite()) {
                    return bad("offset", "array offset values must be finite".into());
                }
                if !p.relative_offset.iter().all(|v| v.is_finite()) {
                    return bad(
                        "relative_offset",
                        "array relative_offset values must be finite".into(),
                    );
                }
                if !p.merge_threshold.is_finite() || p.merge_threshold < 0.0 {
                    return bad(
                        "merge_threshold",
                        "merge_threshold must be finite and >= 0".into(),
                    );
                }
            }
            Self::Solidify(p) => {
                if !p.thickness.is_finite() || p.thickness == 0.0 {
                    return bad(
                        "thickness",
                        "solidify thickness must be finite and nonzero".into(),
                    );
                }
                if !p.offset.is_finite() || !(-1.0..=1.0).contains(&p.offset) {
                    return bad("offset", "solidify offset must be between -1 and 1".into());
                }
            }
            Self::Subdivision(p) => {
                if p.levels > MAX_SUBDIVISION_LEVELS {
                    return bad(
                        "levels",
                        format!(
                            "subdivision levels must be between 0 and {MAX_SUBDIVISION_LEVELS}"
                        ),
                    );
                }
                if let Some(attr) = &p.crease_attribute {
                    if attr.is_empty() || attr.len() > 160 {
                        return bad(
                            "crease_attribute",
                            "crease_attribute must be 1 to 160 bytes".into(),
                        );
                    }
                }
            }
            Self::Decimate(p) => {
                if !p.ratio.is_finite() || p.ratio <= 0.0 || p.ratio > 1.0 {
                    return bad(
                        "ratio",
                        "decimate ratio must be finite and in (0, 1]".into(),
                    );
                }
                if let Some(tf) = p.target_faces {
                    if tf == 0 {
                        return bad("target_faces", "target_faces must be >= 1".into());
                    }
                }
            }
            Self::Remesh(p) => {
                if !p.voxel_size.is_finite() || p.voxel_size <= 0.0 {
                    return bad(
                        "voxel_size",
                        "remesh voxel_size must be finite and > 0".into(),
                    );
                }
                if !p.iso_level.is_finite() {
                    return bad("iso_level", "remesh iso_level must be finite".into());
                }
            }
            Self::Shrinkwrap(p) => {
                if !valid_id(&p.target) {
                    return bad(
                        "target",
                        format!("invalid target entity ID {}", quoted(&p.target)),
                    );
                }
                if !p.offset.is_finite() {
                    return bad("offset", "shrinkwrap offset must be finite".into());
                }
            }
            Self::Displace(p) => {
                if !p.strength.is_finite() {
                    return bad("strength", "displace strength must be finite".into());
                }
                if !p.midlevel.is_finite() {
                    return bad("midlevel", "displace midlevel must be finite".into());
                }
                if !p.frequency.is_finite() || p.frequency <= 0.0 {
                    return bad(
                        "frequency",
                        "displace frequency must be finite and > 0".into(),
                    );
                }
                if p.mode == DisplaceMode::Attribute {
                    match &p.attribute {
                        Some(name) if !name.is_empty() && name.len() <= 160 => {}
                        _ => {
                            return bad(
                                "attribute",
                                "displace attribute mode requires a layer name (1..=160 bytes)"
                                    .into(),
                            );
                        }
                    }
                }
            }
            Self::Boolean(p) => {
                if !valid_id(&p.target) {
                    return bad(
                        "target",
                        format!("invalid target entity ID {}", quoted(&p.target)),
                    );
                }
            }
            Self::Triangulate(_) => {}
            Self::Weld(p) => {
                if !p.distance.is_finite() || p.distance < 0.0 {
                    return bad("distance", "weld distance must be finite and >= 0".into());
                }
            }
        }
        Ok(())
    }
}

/// Validates a single entity's modifier stack without cross-entity cycle check.
pub(crate) fn validate_entry(scene: &Scene, entity_id: &str, stack: &[Modifier]) -> Result<()> {
    let Some(entity) = scene.entities.get(entity_id) else {
        return fail(format!("modifiers refers to missing entity: {entity_id}"));
    };
    if !matches!(entity.content, EntityKind::Mesh { .. }) {
        return fail(format!(
            "modifiers attached to non-mesh entity: {entity_id}"
        ));
    }
    if stack.is_empty() {
        return fail(format!("empty modifier stack for entity: {entity_id}"));
    }
    if stack.len() > MAX_MODIFIERS_PER_ENTITY {
        return fail(format!(
            "entity {entity_id} has {} modifiers, exceeding limit of {MAX_MODIFIERS_PER_ENTITY}",
            stack.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for m in stack {
        if !valid_id(&m.id) {
            return fail(format!("invalid modifier ID {} on {entity_id}", m.id));
        }
        if !seen.insert(m.id.as_str()) {
            return fail(format!("duplicate modifier ID {} on {entity_id}", m.id));
        }
        if let Err(err) = m.kind.validate_params("") {
            return Err(SceneError(format!(
                "modifier {entity_id}/{}: {}",
                m.id, err.message
            )));
        }
        if let Some(target) = m.target_entity() {
            match scene.entities.get(target) {
                Some(t) if matches!(t.content, EntityKind::Mesh { .. }) => {}
                Some(_) => {
                    return fail(format!(
                        "modifier {entity_id}/{} targets non-mesh entity {target}",
                        m.id
                    ));
                }
                None => {
                    return fail(format!(
                        "modifier {entity_id}/{} targets missing entity {target}",
                        m.id
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Computes deterministic topological evaluation order for entities with modifier stacks,
/// returning `modifier.cycle` if any entity depends on itself directly or indirectly.
pub fn topological_entity_order(scene: &Scene) -> std::result::Result<Vec<String>, Error> {
    let mut deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (entity_id, stack) in &scene.modifiers {
        let entry = deps.entry(entity_id.as_str()).or_default();
        for m in stack {
            if !m.enabled {
                continue;
            }
            if let Some(target) = m.target_entity() {
                if target == entity_id.as_str() {
                    return Err(Error::new(
                        Code::ModifierCycle,
                        "/params/target",
                        format!("modifier on {entity_id} cannot depend on itself"),
                    ));
                }
                entry.insert(target);
            }
        }
    }
    let mut state: BTreeMap<&str, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
    let mut order = Vec::new();
    for &entity in deps.keys() {
        dfs_order(entity, &deps, &mut state, &mut order)?;
    }
    Ok(order)
}

fn dfs_order<'a>(
    node: &'a str,
    deps: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    state: &mut BTreeMap<&'a str, u8>,
    order: &mut Vec<String>,
) -> std::result::Result<(), Error> {
    match state.get(node).copied().unwrap_or(0) {
        2 => return Ok(()),
        1 => {
            return Err(Error::new(
                Code::ModifierCycle,
                "/params/target",
                format!("modifier dependency cycle involving entity {node}"),
            ));
        }
        _ => {}
    }
    state.insert(node, 1);
    if let Some(targets) = deps.get(node) {
        for &target in targets {
            if deps.contains_key(target) {
                dfs_order(target, deps, state, order)?;
            }
        }
    }
    state.insert(node, 2);
    order.push(node.to_owned());
    Ok(())
}

/// Validates all modifier stacks and acyclicity on `scene`.
pub(crate) fn validate(scene: &Scene) -> Result<()> {
    for (entity_id, stack) in &scene.modifiers {
        validate_entry(scene, entity_id, stack)?;
    }
    if !scene.modifiers.is_empty() {
        topological_entity_order(scene).map_err(|err| SceneError(err.message))?;
    }
    Ok(())
}

/// Visits entity references held by `scene.modifiers`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    visit: &mut impl FnMut(Referrer<'a>, Named, &'a str),
) {
    for (entity_id, stack) in &scene.modifiers {
        for m in stack {
            if let Some(target) = m.target_entity() {
                visit(Referrer::Modifier(entity_id), Named::Entity, target);
            }
        }
    }
}

/// Updates target entity IDs inside `scene.modifiers` after entity renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for stack in scene.modifiers.values_mut() {
        for m in stack {
            if let Some(target) = m.kind.target_entity_mut() {
                if let Some(new_id) = renames.get(target.as_str()) {
                    target.clone_from(new_id);
                }
            }
        }
    }
}
