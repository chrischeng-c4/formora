//! Normalized bone name matching, hierarchy-aware auto-mapping, and chain construction.
//! See `docs/retargeting.md#auto-mapping-and-bone-overrides-retargetmap_set`.
use formora_core::error::{Code, Error, quoted};
use formora_core::motion::{Rig, RigData};
use formora_core::retarget::{
    ChainMapping, MIN_RETARGET_BONE_LENGTH, MIN_RETARGET_LEG_LENGTH, REQUIRED_CHAINS, RetargetMap,
};
use glam::DMat4;
use std::collections::{BTreeMap, BTreeSet};

const KNOWN_PREFIXES: &[&str] = &[
    "mixamorig:",
    "mixamorig_",
    "bip001_",
    "bip001 ",
    "bip01_",
    "bip01 ",
    "armature_",
    "armature:",
    "def-",
    "def_",
    "mch-",
    "mch_",
    "org-",
    "org_",
    "rig_",
    "bone_",
    "jnt_",
    "sk_",
];

/// Splits camelCase/PascalCase boundaries into lowercase underscore-separated tokens.
fn split_camel_lower(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c == ':' || c == '-' || c == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            continue;
        }
        if c == '.' {
            out.push('.');
            continue;
        }
        if c.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if ((prev.is_ascii_lowercase() || prev.is_ascii_digit())
                || (prev.is_ascii_uppercase() && next_lower))
                && !out.ends_with('_')
                && !out.ends_with('.')
            {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Normalizes a bone name into `(canonical_base, side)` where `side` is `Some('l')`, `Some('r')`,
/// or `None`.
pub fn normalize_bone_name(raw: &str) -> (String, Option<char>) {
    let raw_trimmed = raw.trim();
    let raw_lower = raw_trimmed.to_ascii_lowercase();
    let mut after_prefix = raw_trimmed;
    for prefix in KNOWN_PREFIXES {
        if raw_lower.starts_with(prefix) && raw_trimmed.len() >= prefix.len() {
            after_prefix = &raw_trimmed[prefix.len()..];
            break;
        }
    }
    let mut s = split_camel_lower(after_prefix);

    let mut side: Option<char> = None;
    for (suf, ch) in [
        (".left", 'l'),
        ("_left", 'l'),
        (".right", 'r'),
        ("_right", 'r'),
        (".l", 'l'),
        ("_l", 'l'),
        (".r", 'r'),
        ("_r", 'r'),
    ] {
        if let Some(base) = s.strip_suffix(suf) {
            if !base.is_empty() {
                side = Some(ch);
                s = base.to_owned();
                break;
            }
        }
    }
    if side.is_none() {
        for (pre, ch) in [
            ("left_", 'l'),
            ("left.", 'l'),
            ("right_", 'r'),
            ("right.", 'r'),
            ("l_", 'l'),
            ("l.", 'l'),
            ("r_", 'r'),
            ("r.", 'r'),
        ] {
            if let Some(base) = s.strip_prefix(pre) {
                if !base.is_empty() {
                    side = Some(ch);
                    s = base.to_owned();
                    break;
                }
            }
        }
    }

    let compact = s.trim_matches(|c| c == '_' || c == '.');
    let canonical = match compact {
        "root" | "armature" | "reference" | "motion" => "root",
        "hips" | "hip" | "pelvis" | "cog" => "hips",
        "spine" | "spine1" | "spine_1" | "spine_01" | "waist" | "abdomen" => "spine",
        "chest" | "spine2" | "spine_2" | "spine_02" | "upper_chest" | "upperchest" | "torso"
        | "ribcage" => "chest",
        "neck" | "neck1" | "neck_1" | "neck_01" => "neck",
        "head" | "skull" => "head",
        "shoulder" | "clavicle" | "collar" => "shoulder",
        "upper_arm" | "upperarm" | "arm" | "humerus" => "upper_arm",
        "forearm" | "fore_arm" | "lower_arm" | "lowerarm" | "elbow" => "forearm",
        "hand" | "wrist" => "hand",
        "thigh" | "up_leg" | "upleg" | "upper_leg" | "upperleg" | "femur" => "thigh",
        "shin" | "calf" | "lower_leg" | "lowerleg" | "leg" | "knee" | "tibia" => "shin",
        "foot" | "ankle" => "foot",
        "toe" | "toes" | "toe_base" | "toebase" | "ball" => "toe",
        other => other,
    };
    (canonical.to_owned(), side)
}

/// Returns the canonical key combining base and optional side (`e.g. "thigh.l"` or `"hips"`).
pub fn canonical_key(raw: &str) -> String {
    let (base, side) = normalize_bone_name(raw);
    match side {
        Some(ch) => format!("{base}.{ch}"),
        None => base,
    }
}

/// Finds the depth of a bone in the rig hierarchy (roots have depth 0).
fn bone_depth(rig: &RigData, name: &str) -> usize {
    let mut depth = 0usize;
    let mut cur = rig.bones.get(name).and_then(|b| b.parent.as_deref());
    while let Some(p) = cur {
        depth += 1;
        if depth > rig.bones.len() {
            break;
        }
        cur = rig.bones.get(p).and_then(|b| b.parent.as_deref());
    }
    depth
}

/// Orders a set of bone names parent-before-child deterministically.
pub fn order_chain_topological(rig: &RigData, bones: &[String]) -> Vec<String> {
    let mut ordered = bones.to_vec();
    ordered.sort_by(|a, b| {
        bone_depth(rig, a)
            .cmp(&bone_depth(rig, b))
            .then_with(|| a.cmp(b))
    });
    ordered
}

/// Validates a rig's rest pose for retargeting, mapping degenerate or invalid rest poses to
/// `retarget.rest_pose_invalid`.
pub fn validate_rig_rest_pose(
    rig_id: &str,
    rig: &RigData,
    path: &str,
) -> Result<(Rig, Vec<String>), Error> {
    if rig.bones.is_empty() {
        return Err(Error::new(
            Code::RetargetRestPoseInvalid,
            path,
            format!("rig {} has no bones", quoted(rig_id)),
        ));
    }
    let (compiled, names) = Rig::from_bones(&rig.bones).map_err(|e| {
        Error::new(
            Code::RetargetRestPoseInvalid,
            path,
            format!("rig {} rest pose is invalid: {}", quoted(rig_id), e.message),
        )
    })?;
    let worlds = compiled.rest_world_matrices();
    for (idx, name) in names.iter().enumerate() {
        let bone = &rig.bones[name];
        let dx = bone.tail[0] - bone.head[0];
        let dy = bone.tail[1] - bone.head[1];
        let dz = bone.tail[2] - bone.head[2];
        let len = libm::sqrt(dx * dx + dy * dy + dz * dz);
        if !len.is_finite() || len <= MIN_RETARGET_BONE_LENGTH {
            return Err(Error::new(
                Code::RetargetRestPoseInvalid,
                format!("{path}/bones/{name}"),
                format!(
                    "rig {} bone {} has degenerate rest length {len:.3e} m (minimum > {MIN_RETARGET_BONE_LENGTH:.0e} m)",
                    quoted(rig_id),
                    quoted(name)
                ),
            ));
        }
        let mat: DMat4 = worlds[idx];
        let det = mat.determinant();
        if !mat.is_finite() || !det.is_finite() || libm::fabs(det) <= 1e-6 {
            return Err(Error::new(
                Code::RetargetRestPoseInvalid,
                format!("{path}/bones/{name}"),
                format!(
                    "rig {} bone {} has non-finite or singular rest transform",
                    quoted(rig_id),
                    quoted(name)
                ),
            ));
        }
    }
    Ok((compiled, names))
}

/// Computes the combined rest length of a leg chain (excluding trailing foot/toe bones if present).
pub fn leg_chain_length(rig: &RigData, chain: &[String]) -> f64 {
    let mut sum = 0.0_f64;
    let non_foot: Vec<&String> = chain
        .iter()
        .filter(|name| {
            let (canon, _) = normalize_bone_name(name);
            canon != "foot" && canon != "toe"
        })
        .collect();
    let active = if non_foot.is_empty() {
        chain.iter().collect::<Vec<_>>()
    } else {
        non_foot
    };
    for name in active {
        if let Some(b) = rig.bones.get(name) {
            let dx = b.tail[0] - b.head[0];
            let dy = b.tail[1] - b.head[1];
            let dz = b.tail[2] - b.head[2];
            sum += libm::sqrt(dx * dx + dy * dy + dz * dz);
        }
    }
    sum
}

/// Builds a validated [`RetargetMap`] from source/target rigs, optional auto-mapping, and explicit
/// `bones` / `chains` overrides.
#[allow(clippy::too_many_arguments)]
pub fn build_retarget_map(
    source_id: &str,
    src_rig: &RigData,
    target_id: &str,
    dst_rig: &RigData,
    auto: bool,
    bone_overrides: BTreeMap<String, String>,
    chain_overrides: BTreeMap<String, ChainMapping>,
    source_root_override: Option<String>,
    target_root_override: Option<String>,
) -> Result<RetargetMap, Error> {
    validate_rig_rest_pose(source_id, src_rig, "/source")?;
    validate_rig_rest_pose(target_id, dst_rig, "/target")?;

    let mut bones: BTreeMap<String, String> = BTreeMap::new();
    let mut used_targets: BTreeSet<String> = BTreeSet::new();

    if auto {
        // Pass 1: exact raw name matches.
        for src_name in src_rig.bones.keys() {
            if dst_rig.bones.contains_key(src_name) && used_targets.insert(src_name.clone()) {
                bones.insert(src_name.clone(), src_name.clone());
            }
        }
        // Pass 2: normalized canonical name matches.
        let mut dst_by_canon: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for dst_name in dst_rig.bones.keys() {
            if !used_targets.contains(dst_name) {
                dst_by_canon
                    .entry(canonical_key(dst_name))
                    .or_default()
                    .push(dst_name.clone());
            }
        }
        for src_name in src_rig.bones.keys() {
            if bones.contains_key(src_name) {
                continue;
            }
            let key = canonical_key(src_name);
            if let Some(candidates) = dst_by_canon.get_mut(&key) {
                if let Some(dst_name) = candidates
                    .iter()
                    .find(|n| !used_targets.contains(*n))
                    .cloned()
                {
                    used_targets.insert(dst_name.clone());
                    bones.insert(src_name.clone(), dst_name);
                }
            }
        }
    }

    // Apply explicit bone overrides (validated against both rigs).
    for (src_bone, dst_bone) in bone_overrides {
        if !src_rig.bones.contains_key(&src_bone) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                format!("/bones/{src_bone}"),
                format!(
                    "source bone {} does not exist on rig {}",
                    quoted(&src_bone),
                    quoted(source_id)
                ),
            ));
        }
        if !dst_rig.bones.contains_key(&dst_bone) {
            return Err(Error::new(
                Code::RigBoneNotFound,
                format!("/bones/{src_bone}"),
                format!(
                    "target bone {} does not exist on rig {}",
                    quoted(&dst_bone),
                    quoted(target_id)
                ),
            ));
        }
        bones.insert(src_bone, dst_bone);
    }

    // Build semantic chains from mapped bones.
    let mut chains: BTreeMap<String, ChainMapping> = BTreeMap::new();
    let collect_chain = |keys: &[&str]| -> Option<ChainMapping> {
        let mut src_list = Vec::new();
        let mut dst_list = Vec::new();
        for (src_name, dst_name) in &bones {
            let k = canonical_key(src_name);
            if keys.iter().any(|target_k| k == *target_k) {
                src_list.push(src_name.clone());
                dst_list.push(dst_name.clone());
            }
        }
        if src_list.is_empty() || dst_list.is_empty() {
            return None;
        }
        Some(ChainMapping {
            source: order_chain_topological(src_rig, &src_list),
            target: order_chain_topological(dst_rig, &dst_list),
        })
    };

    for (chain_name, keys) in [
        ("hips", &["hips"][..]),
        ("spine", &["spine", "chest"][..]),
        ("neck", &["neck"][..]),
        ("head", &["head"][..]),
        ("left_leg", &["thigh.l", "shin.l"][..]),
        ("right_leg", &["thigh.r", "shin.r"][..]),
        ("left_foot", &["foot.l"][..]),
        ("right_foot", &["foot.r"][..]),
        ("left_arm", &["upper_arm.l", "forearm.l"][..]),
        ("right_arm", &["upper_arm.r", "forearm.r"][..]),
        ("left_hand", &["hand.l"][..]),
        ("right_hand", &["hand.r"][..]),
    ] {
        if let Some(c) = collect_chain(keys) {
            chains.insert(chain_name.to_owned(), c);
        }
    }

    // Validate and apply explicit chain overrides.
    for (chain_name, chain) in chain_overrides {
        if chain.source.is_empty() || chain.target.is_empty() {
            return Err(Error::new(
                Code::RetargetChainMissing,
                format!("/chains/{chain_name}"),
                format!(
                    "chain {} must contain non-empty source and target bone lists",
                    quoted(&chain_name)
                ),
            ));
        }
        for b in &chain.source {
            if !src_rig.bones.contains_key(b) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    format!("/chains/{chain_name}/source"),
                    format!(
                        "source bone {} does not exist on rig {}",
                        quoted(b),
                        quoted(source_id)
                    ),
                ));
            }
        }
        for b in &chain.target {
            if !dst_rig.bones.contains_key(b) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    format!("/chains/{chain_name}/target"),
                    format!(
                        "target bone {} does not exist on rig {}",
                        quoted(b),
                        quoted(target_id)
                    ),
                ));
            }
        }
        chains.insert(chain_name, chain);
    }

    // Enforce required chains (hips, left_leg, right_leg).
    let missing: Vec<&str> = REQUIRED_CHAINS
        .iter()
        .copied()
        .filter(|req| {
            chains
                .get(*req)
                .is_none_or(|c| c.source.is_empty() || c.target.is_empty())
        })
        .collect();
    if !missing.is_empty() {
        return Err(Error::new(
            Code::RetargetChainMissing,
            "/chains",
            format!("retarget map is missing required chain(s): {}", missing.join(", ")),
        )
        .hint("enable auto matching or supply explicit bones/chains for hips, left_leg, and right_leg"));
    }

    // Validate positive finite leg chain lengths on both rigs.
    for leg in ["left_leg", "right_leg"] {
        let c = &chains[leg];
        let src_len = leg_chain_length(src_rig, &c.source);
        let dst_len = leg_chain_length(dst_rig, &c.target);
        if !src_len.is_finite() || src_len <= MIN_RETARGET_LEG_LENGTH {
            return Err(Error::new(
                Code::RetargetRestPoseInvalid,
                format!("/chains/{leg}/source"),
                format!(
                    "source rig {} {leg} rest length {src_len:.3e} m is invalid",
                    quoted(source_id)
                ),
            ));
        }
        if !dst_len.is_finite() || dst_len <= MIN_RETARGET_LEG_LENGTH {
            return Err(Error::new(
                Code::RetargetRestPoseInvalid,
                format!("/chains/{leg}/target"),
                format!(
                    "target rig {} {leg} rest length {dst_len:.3e} m is invalid",
                    quoted(target_id)
                ),
            ));
        }
    }

    // Resolve optional root bones.
    let source_root = match source_root_override {
        Some(r) => {
            if !src_rig.bones.contains_key(&r) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    "/source_root",
                    format!(
                        "source root bone {} not found on rig {}",
                        quoted(&r),
                        quoted(source_id)
                    ),
                ));
            }
            Some(r)
        }
        None => src_rig
            .bones
            .keys()
            .find(|n| n.as_str() == "root")
            .or_else(|| src_rig.bones.keys().find(|n| canonical_key(n) == "root"))
            .cloned(),
    };
    let target_root = match target_root_override {
        Some(r) => {
            if !dst_rig.bones.contains_key(&r) {
                return Err(Error::new(
                    Code::RigBoneNotFound,
                    "/target_root",
                    format!(
                        "target root bone {} not found on rig {}",
                        quoted(&r),
                        quoted(target_id)
                    ),
                ));
            }
            Some(r)
        }
        None => dst_rig
            .bones
            .keys()
            .find(|n| n.as_str() == "root")
            .or_else(|| dst_rig.bones.keys().find(|n| canonical_key(n) == "root"))
            .cloned(),
    };

    // Compute unmapped source bones (sorted ascending).
    let mut mapped_src: BTreeSet<&str> = bones.keys().map(String::as_str).collect();
    for c in chains.values() {
        for s in &c.source {
            mapped_src.insert(s.as_str());
        }
    }
    let unmapped: Vec<String> = src_rig
        .bones
        .keys()
        .filter(|n| !mapped_src.contains(n.as_str()))
        .cloned()
        .collect();

    Ok(RetargetMap {
        source: source_id.to_owned(),
        target: target_id.to_owned(),
        bones,
        chains,
        source_root,
        target_root,
        unmapped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_mixamo_and_camelcase_names() {
        assert_eq!(canonical_key("mixamorig:LeftUpLeg"), "thigh.l");
        assert_eq!(canonical_key("mixamorig:RightForeArm"), "forearm.r");
        assert_eq!(canonical_key("Pelvis"), "hips");
        assert_eq!(canonical_key("DEF-shin.R"), "shin.r");
        assert_eq!(canonical_key("upper_arm.L"), "upper_arm.l");
        assert_eq!(canonical_key("ponytail_01"), "ponytail_01");
    }
}
