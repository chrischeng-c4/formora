use super::*;
use crate::scene::{EntityKind, Geometry, Scene};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub struct PreparedPackage {
    pub manifest: Manifest,
    pub counts: Counts,
    pub manifest_sha256: String,
    pub scene_sha256: String,
    pub(crate) manifest_bytes: Vec<u8>,
    pub(crate) scene_bytes: Vec<u8>,
}

pub(crate) fn parse_manifest(bytes: &[u8], expected: &str) -> Result<(Manifest, String), Failure> {
    let observed = sha256(bytes);
    let fail = |code, stage, message: String| {
        let mut error = Failure::new(code, stage, message);
        error.observed_manifest_sha256 = Some(observed.clone());
        error
    };
    if !valid_hash(expected) {
        return Err(fail(
            ErrorCode::InvalidRequest,
            Stage::Request,
            "Expected manifest hash must be 64 lowercase hexadecimal digits".into(),
        ));
    }
    if expected != observed {
        return Err(fail(
            ErrorCode::HashMismatch,
            Stage::ManifestHash,
            "Manifest bytes differ from the selected manifest hash".into(),
        ));
    }
    let value = crate::json::value_from_slice(bytes)
        .map_err(|e| fail(ErrorCode::InvalidManifest, Stage::Manifest, e.to_string()))?;
    let manifest: Manifest = serde_json::from_value(value)
        .map_err(|e| fail(ErrorCode::InvalidManifest, Stage::Manifest, e.to_string()))?;
    if manifest.manifest_schema_version != 1 || manifest.scene_schema_version != 1 {
        return Err(fail(
            ErrorCode::UnsupportedSchema,
            Stage::Profile,
            "Only manifest and native scene schema 1 are supported".into(),
        ));
    }
    let expected_producer = match manifest.scene_profile.as_str() {
        PROFILE => PRODUCER,
        D25_PROFILE => D25_PRODUCER,
        _ => {
            return Err(fail(
                ErrorCode::UnsupportedProfile,
                Stage::Profile,
                "This validator supports only the static main triangle and D25 profiles".into(),
            ));
        }
    };
    if manifest.producer_commit != expected_producer {
        return Err(fail(
            ErrorCode::UnsupportedProducer,
            Stage::Profile,
            "Producer revision is outside this profile's compatibility set".into(),
        ));
    }
    if manifest.meters_per_unit != 1.0
        || manifest.up_axis != "Z"
        || manifest.coordinate_system != "right_handed"
    {
        return Err(fail(
            ErrorCode::UnsupportedUnits,
            Stage::Profile,
            "This profile requires explicit metres, right-handed coordinates, and Z-up".into(),
        ));
    }
    if manifest.scene_file != "model.scene.json" || !valid_hash(&manifest.scene_sha256) {
        return Err(fail(
            ErrorCode::InvalidManifest,
            Stage::Manifest,
            "scene_file must be model.scene.json with a lowercase SHA-256".into(),
        ));
    }
    if !manifest.display_exports.is_empty() {
        return Err(fail(ErrorCode::UnsupportedFeature, Stage::Profile, "Display exports require a later validated profile; this slice accepts source JSON only".into()));
    }
    if manifest.roots.is_empty()
        || manifest.roots.iter().collect::<BTreeSet<_>>().len() != manifest.roots.len()
    {
        return Err(fail(
            ErrorCode::InvalidRoots,
            Stage::Manifest,
            "Model roots must be nonempty and distinct".into(),
        ));
    }
    if manifest.capabilities.iter().collect::<BTreeSet<_>>().len() != manifest.capabilities.len() {
        return Err(fail(
            ErrorCode::InvalidManifest,
            Stage::Manifest,
            "Capabilities must be distinct".into(),
        ));
    }
    Ok((manifest, observed))
}

/// Programs that read this fixed profile reject every field that is not listed here,
/// also when it is empty. The scene model itself accepts more.
fn check_profile_fields(scene: &Value) -> Result<(), String> {
    const SCENE: &[&str] = &[
        "schema_version",
        "revision",
        "time_seconds",
        "entities",
        "materials",
        "mesh_assets",
        "doors",
        "active_camera",
        "annotations",
    ];
    const TRANSFORM: &[&str] = &["translation", "rotation", "scale"];
    const MESH: &[&str] = &["vertices", "triangles", "material_slots"];
    const TRIANGLE: &[&str] = &["vertices", "uv_layers", "corner_normals", "material_slot"];
    fn only(value: &Value, label: &str, allowed: &[&str]) -> Result<(), String> {
        let mut keys = value.as_object().into_iter().flat_map(|map| map.keys());
        match keys.find(|key| !allowed.contains(&key.as_str())) {
            Some(key) => Err(format!("{label} has a field outside the profile: {key}")),
            None => Ok(()),
        }
    }
    fn members<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
        value
            .get(key)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
    }
    only(scene, "scene", SCENE)?;
    for (id, entity) in members(scene, "entities") {
        let transform = &entity["transform"];
        only(transform, &format!("transform of {id}"), TRANSFORM)?;
        if transform["rotation"].is_object() {
            return Err(format!("rotation of {id} must be a quaternion array"));
        }
    }
    for (id, asset) in members(scene, "mesh_assets") {
        only(asset, &format!("mesh asset {id}"), MESH)?;
        for (face, triangle) in members(asset, "triangles") {
            only(triangle, &format!("triangle {face}"), TRIANGLE)?;
        }
    }
    Ok(())
}

/// Programs that read the D25 static profile accept native polygon/edge/corner_color
/// and authored transform fields, while rejecting scene-level dynamic/runtime state.
fn check_d25_profile_fields(scene: &Value) -> Result<(), String> {
    const SCENE: &[&str] = &[
        "schema_version",
        "revision",
        "time_seconds",
        "entities",
        "materials",
        "mesh_assets",
        "doors",
        "active_camera",
        "annotations",
    ];
    const TRANSFORM: &[&str] = &["translation", "rotation", "scale", "precision", "delta"];
    const MESH: &[&str] = &[
        "vertices",
        "triangles",
        "edges",
        "polygons",
        "uv_layout",
        "material_slots",
        "active_material_index",
        "recipe",
        "diagnostics",
        "editing",
        "vertex_groups",
        "vertex_weights",
        "edge_seams",
        "smooth_triangles",
        "integer_attributes",
    ];
    const TRIANGLE: &[&str] = &[
        "vertices",
        "uv_layers",
        "corner_normals",
        "corner_colors",
        "material_slot",
    ];
    const POLYGON: &[&str] = &[
        "vertices",
        "uv_layers",
        "corner_normals",
        "corner_colors",
        "normal",
        "smooth",
        "material_slot",
    ];
    fn only(value: &Value, label: &str, allowed: &[&str]) -> Result<(), String> {
        let mut keys = value.as_object().into_iter().flat_map(|map| map.keys());
        match keys.find(|key| !allowed.contains(&key.as_str())) {
            Some(key) => Err(format!("{label} has a field outside the profile: {key}")),
            None => Ok(()),
        }
    }
    fn members<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
        value
            .get(key)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
    }
    only(scene, "scene", SCENE)?;
    for (id, entity) in members(scene, "entities") {
        let transform = &entity["transform"];
        only(transform, &format!("transform of {id}"), TRANSFORM)?;
    }
    for (id, asset) in members(scene, "mesh_assets") {
        only(asset, &format!("mesh asset {id}"), MESH)?;
        for (face, triangle) in members(asset, "triangles") {
            only(triangle, &format!("triangle {face}"), TRIANGLE)?;
        }
        for (face, polygon) in members(asset, "polygons") {
            only(polygon, &format!("polygon {face}"), POLYGON)?;
        }
    }
    Ok(())
}

/// Validate independent byte inputs. No files, processes, GPU, or game state are accessed.
pub fn validate_bytes(
    manifest_bytes: &[u8],
    expected: &str,
    scene_bytes: &[u8],
) -> Result<PreparedPackage, Failure> {
    let (manifest, manifest_hash) = parse_manifest(manifest_bytes, expected)?;
    let is_d25 = manifest.scene_profile == D25_PROFILE;
    let scene_hash = sha256(scene_bytes);
    let fail = |code, stage, message: String| {
        let mut error = Failure::new(code, stage, message);
        error.observed_manifest_sha256 = Some(manifest_hash.clone());
        error.observed_scene_sha256 = Some(scene_hash.clone());
        error
    };
    if scene_hash != manifest.scene_sha256 {
        return Err(fail(
            ErrorCode::HashMismatch,
            Stage::SceneHash,
            "Scene bytes differ from the manifest hash".into(),
        ));
    }
    let value = crate::json::value_from_slice(scene_bytes)
        .map_err(|e| fail(ErrorCode::InvalidScene, Stage::Scene, e.to_string()))?;
    if is_d25 {
        check_d25_profile_fields(&value)
    } else {
        check_profile_fields(&value)
    }
    .map_err(|e| fail(ErrorCode::InvalidScene, Stage::Scene, e))?;
    let scene: Scene = serde_json::from_value(value)
        .map_err(|e| fail(ErrorCode::InvalidScene, Stage::Scene, e.to_string()))?;
    scene
        .validate()
        .map_err(|e| fail(ErrorCode::InvalidScene, Stage::Scene, e.to_string()))?;
    if scene.time_seconds != 0.0
        || !scene.doors.is_empty()
        || scene.active_camera.is_some()
        || !scene.annotations.is_empty()
    {
        return Err(fail(
            ErrorCode::UnsupportedSceneState,
            Stage::Profile,
            "Static model packages do not contain playback, doors, cameras, or annotations".into(),
        ));
    }

    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, entity) in &scene.entities {
        if let Some(parent) = &entity.parent {
            children.entry(parent).or_default().push(id);
        }
    }
    let mut selected = BTreeSet::new();
    let mut pending = Vec::new();
    for root in &manifest.roots {
        let entity = scene.entities.get(root).ok_or_else(|| {
            fail(
                ErrorCode::InvalidRoots,
                Stage::Closure,
                format!("Missing model root: {root}"),
            )
        })?;
        if entity.parent.is_some() {
            return Err(fail(
                ErrorCode::InvalidRoots,
                Stage::Closure,
                format!("Model root must be top-level: {root}"),
            ));
        }
        pending.push(root.as_str());
    }
    while let Some(id) = pending.pop() {
        if selected.insert(id) {
            if let Some(items) = children.get(id) {
                pending.extend(items);
            }
        }
    }
    if selected != scene.entities.keys().map(String::as_str).collect() {
        return Err(fail(
            ErrorCode::ClosureMismatch,
            Stage::Closure,
            "Scene contains entities outside the declared roots".into(),
        ));
    }
    let mut meshes = BTreeSet::new();
    let mut materials = BTreeSet::new();
    let mut capabilities = BTreeSet::new();
    if !is_d25 {
        capabilities.insert(Capability::TriangleMeshes);
    }
    for entity in scene.entities.values() {
        if entity.parent.is_some() {
            capabilities.insert(Capability::Hierarchy);
        }
        match &entity.content {
            EntityKind::Empty => {}
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                material,
            } => {
                meshes.insert(id.as_str());
                if let Some(material) = material {
                    materials.insert(material.as_str());
                }
            }
            _ => {
                return Err(fail(
                    ErrorCode::UnsupportedFeature,
                    Stage::Profile,
                    "Only empty entities and asset mesh entities are supported".into(),
                ));
            }
        }
    }
    if meshes != scene.mesh_assets.keys().map(String::as_str).collect() {
        return Err(fail(
            ErrorCode::ClosureMismatch,
            Stage::Closure,
            "Scene mesh assets must match the full model resource closure".into(),
        ));
    }
    let mut counts = Counts {
        entities: scene.entities.len(),
        mesh_assets: scene.mesh_assets.len(),
        materials: scene.materials.len(),
        ..Counts::default()
    };
    for (_, mesh) in scene.loaded_meshes() {
        counts.vertices += mesh.vertices.len();
        counts.triangles += mesh.triangles.len();
        counts.polygons += mesh.polygons.len();
        counts.edges += mesh.edges.len();
        for material in mesh.material_slots.iter().flatten() {
            materials.insert(material.as_str());
        }
        if is_d25 {
            if !mesh.triangles.is_empty() {
                capabilities.insert(Capability::TriangleMeshes);
            }
            if !mesh.polygons.is_empty() {
                capabilities.insert(Capability::PolygonMeshes);
            }
            if !mesh.smooth_triangles.is_empty() {
                capabilities.insert(Capability::SmoothShading);
            }
            let mut face_sides = BTreeSet::new();
            for polygon in mesh.polygons.values() {
                let len = polygon.vertices.len();
                for i in 0..len {
                    let a = polygon.vertices[i].as_str();
                    let b = polygon.vertices[(i + 1) % len].as_str();
                    face_sides.insert(if a <= b { (a, b) } else { (b, a) });
                }
                if !polygon.uv_layers.is_empty() {
                    capabilities.insert(Capability::CornerUvs);
                }
                if polygon.corner_normals.is_some() {
                    capabilities.insert(Capability::CornerNormals);
                }
                if polygon.corner_colors.is_some() {
                    capabilities.insert(Capability::CornerColors);
                }
                if polygon.smooth {
                    capabilities.insert(Capability::SmoothShading);
                }
            }
            for triangle in mesh.triangles.values() {
                for i in 0..3 {
                    let a = triangle.vertices[i].as_str();
                    let b = triangle.vertices[(i + 1) % 3].as_str();
                    face_sides.insert(if a <= b { (a, b) } else { (b, a) });
                }
            }
            if mesh.edges.values().any(|[a, b]| {
                let key = if a <= b {
                    (a.as_str(), b.as_str())
                } else {
                    (b.as_str(), a.as_str())
                };
                !face_sides.contains(&key)
            }) {
                capabilities.insert(Capability::LooseEdges);
            }
        }
        for triangle in mesh.triangles.values() {
            if !triangle.uv_layers.is_empty() {
                capabilities.insert(Capability::CornerUvs);
            }
            if triangle.corner_normals.is_some() {
                capabilities.insert(Capability::CornerNormals);
            }
            if is_d25 && triangle.corner_colors.is_some() {
                capabilities.insert(Capability::CornerColors);
            }
        }
    }
    if materials != scene.materials.keys().map(String::as_str).collect() {
        return Err(fail(
            ErrorCode::ClosureMismatch,
            Stage::Closure,
            "Scene materials must include all and only entity and slot references".into(),
        ));
    }
    if counts.triangles == 0 && (!is_d25 || counts.polygons == 0) {
        return Err(fail(
            ErrorCode::UnsupportedFeature,
            Stage::Profile,
            if is_d25 {
                "A D25 model package needs a referenced triangle or polygon mesh".into()
            } else {
                "A model package needs a referenced triangle mesh".into()
            },
        ));
    }
    if !materials.is_empty() {
        capabilities.insert(Capability::SolidColorMaterials);
    }
    if capabilities != manifest.capabilities.iter().cloned().collect() {
        return Err(fail(
            ErrorCode::UnsupportedFeature,
            Stage::Profile,
            "Declared capabilities differ from the actual source features".into(),
        ));
    }
    Ok(PreparedPackage {
        manifest,
        counts,
        manifest_sha256: manifest_hash,
        scene_sha256: scene_hash,
        manifest_bytes: manifest_bytes.to_vec(),
        scene_bytes: scene_bytes.to_vec(),
    })
}
