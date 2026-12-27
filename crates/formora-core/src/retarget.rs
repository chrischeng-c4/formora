//! Core data types and validation for skeletal animation retarget maps.
//! See `docs/retargeting.md`.
use crate::scene::{self, Scene, fail, valid_id, valid_vertex_group_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Minimum allowed bone rest length (metres) for valid retargeting.
pub const MIN_RETARGET_BONE_LENGTH: f64 = 1e-6;
/// Minimum allowed leg chain rest length (metres) for hip scaling and IK.
pub const MIN_RETARGET_LEG_LENGTH: f64 = 1e-6;
/// Canonical chains required on every retarget map.
pub const REQUIRED_CHAINS: [&str; 3] = ["hips", "left_leg", "right_leg"];

/// Ordered source-to-target bone chain mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChainMapping {
    /// Ordered bone names (parent-to-child) on the source rig.
    pub source: Vec<String>,
    /// Ordered bone names (parent-to-child) on the target rig.
    pub target: Vec<String>,
}

/// Persistent mapping from a source rig to a target rig stored in `Scene::retarget_maps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetargetMap {
    /// Source rig ID in `Scene::rigs`.
    pub source: String,
    /// Target rig ID in `Scene::rigs`.
    pub target: String,
    /// Direct source-bone -> target-bone mapping (normalized matches plus explicit overrides).
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub bones: BTreeMap<String, String>,
    /// Semantic or custom bone chains (must include `hips`, `left_leg`, `right_leg`).
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub chains: BTreeMap<String, ChainMapping>,
    /// Optional explicit root bone name on the source rig.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_root: Option<String>,
    /// Optional explicit root bone name on the target rig.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root: Option<String>,
    /// Source bone names left unmapped when this map was created/updated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
}

/// Validates all `retarget_maps` stored on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (map_id, map) in &scene.retarget_maps {
        if !valid_id(map_id) {
            return fail(format!("invalid retarget map ID: {map_id}"));
        }
        let Some(src_rig) = scene.rigs.get(&map.source) else {
            return fail(format!(
                "retarget_maps/{map_id} references missing source rig: {}",
                map.source
            ));
        };
        let Some(dst_rig) = scene.rigs.get(&map.target) else {
            return fail(format!(
                "retarget_maps/{map_id} references missing target rig: {}",
                map.target
            ));
        };
        for (src_bone, dst_bone) in &map.bones {
            if !valid_vertex_group_id(src_bone) || !src_rig.bones.contains_key(src_bone) {
                return fail(format!(
                    "retarget_maps/{map_id}: source bone {src_bone} not found on rig {}",
                    map.source
                ));
            }
            if !valid_vertex_group_id(dst_bone) || !dst_rig.bones.contains_key(dst_bone) {
                return fail(format!(
                    "retarget_maps/{map_id}: target bone {dst_bone} not found on rig {}",
                    map.target
                ));
            }
        }
        for req in REQUIRED_CHAINS {
            let Some(chain) = map.chains.get(req) else {
                return fail(format!(
                    "retarget_maps/{map_id} is missing required chain {req}"
                ));
            };
            if chain.source.is_empty() || chain.target.is_empty() {
                return fail(format!(
                    "retarget_maps/{map_id}: required chain {req} must have non-empty source and target bones"
                ));
            }
        }
        for (chain_name, chain) in &map.chains {
            if chain.source.is_empty() || chain.target.is_empty() {
                return fail(format!(
                    "retarget_maps/{map_id}: chain {chain_name} must have non-empty source and target bones"
                ));
            }
            for bone in &chain.source {
                if !src_rig.bones.contains_key(bone) {
                    return fail(format!(
                        "retarget_maps/{map_id}: chain {chain_name} references missing source bone {bone}"
                    ));
                }
            }
            for bone in &chain.target {
                if !dst_rig.bones.contains_key(bone) {
                    return fail(format!(
                        "retarget_maps/{map_id}: chain {chain_name} references missing target bone {bone}"
                    ));
                }
            }
        }
        if let Some(root) = &map.source_root {
            if !src_rig.bones.contains_key(root) {
                return fail(format!(
                    "retarget_maps/{map_id}: source_root {root} not found on rig {}",
                    map.source
                ));
            }
        }
        if let Some(root) = &map.target_root {
            if !dst_rig.bones.contains_key(root) {
                return fail(format!(
                    "retarget_maps/{map_id}: target_root {root} not found on rig {}",
                    map.target
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{Bone, RigData};

    fn minimal_rig() -> RigData {
        let mut bones = BTreeMap::new();
        for (name, parent, z) in [
            ("hips", None, 0.9),
            ("thigh.L", Some("hips"), 0.8),
            ("thigh.R", Some("hips"), 0.8),
        ] {
            bones.insert(
                name.into(),
                Bone {
                    parent: parent.map(str::to_owned),
                    head: [0.0, 0.0, z],
                    tail: [0.0, 0.0, z - 0.1],
                    roll: 0.0,
                },
            );
        }
        RigData {
            bones,
            pose: BTreeMap::new(),
        }
    }

    #[test]
    fn validate_accepts_complete_map_and_rejects_missing_chain_or_bone() {
        let mut scene = Scene::default();
        scene.rigs.insert("a".into(), minimal_rig());
        scene.rigs.insert("b".into(), minimal_rig());
        let mut chains = BTreeMap::new();
        for (name, bone) in [
            ("hips", "hips"),
            ("left_leg", "thigh.L"),
            ("right_leg", "thigh.R"),
        ] {
            chains.insert(
                name.into(),
                ChainMapping {
                    source: vec![bone.into()],
                    target: vec![bone.into()],
                },
            );
        }
        scene.retarget_maps.insert(
            "m".into(),
            RetargetMap {
                source: "a".into(),
                target: "b".into(),
                bones: BTreeMap::from([("hips".into(), "hips".into())]),
                chains,
                source_root: None,
                target_root: None,
                unmapped: Vec::new(),
            },
        );
        validate(&scene).unwrap();

        scene
            .retarget_maps
            .get_mut("m")
            .unwrap()
            .chains
            .remove("left_leg");
        assert!(validate(&scene).is_err());
    }
}
