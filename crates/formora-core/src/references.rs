//! Which part of a scene names which. Validation, rename, delete and queries all ask here.
//! See `docs/scene.md#references`.
use crate::operation;
use crate::scene::{EntityKind, Geometry, Result, Scene, fail};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What holds a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Referrer<'a> {
    Entity(&'a str),
    Mesh(&'a str),
    Collection(&'a str),
    Constraint(&'a str),
    Modifier(&'a str),
    Door(&'a str),
    PhysicsJoint(&'a str),
    GameEndCondition(&'a str),
    StateMachine(&'a str),
    CameraRig(&'a str),
    NetConfig,
    /// The position in `annotations`.
    Annotation(usize),
    Action(&'a str),
    Driver(&'a str),
    SkinBinding(&'a str),
    ProceduralBinding(&'a str),
    MaterialGraph(&'a str),
    GeometryCache(&'a str),
    ActiveCamera,
}

/// As `details.referenced_by` and the field and filter of a query write it.
impl fmt::Display for Referrer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entity(id) => write!(f, "entity/{id}"),
            Self::Mesh(id) => write!(f, "mesh/{id}"),
            Self::Collection(id) => write!(f, "collection/{id}"),
            Self::Constraint(id) => write!(f, "constraint/{id}"),
            Self::Modifier(id) => write!(f, "modifier/{id}"),
            Self::Door(id) => write!(f, "door/{id}"),
            Self::PhysicsJoint(id) => write!(f, "physics_joint/{id}"),
            Self::GameEndCondition(id) => write!(f, "game_end_condition/{id}"),
            Self::StateMachine(id) => write!(f, "state_machine/{id}"),
            Self::CameraRig(id) => write!(f, "camera_rig/{id}"),
            Self::NetConfig => f.write_str("net_config"),
            Self::Annotation(index) => write!(f, "annotation/{index}"),
            Self::Action(id) => write!(f, "action/{id}"),
            Self::Driver(target) => write!(f, "driver/{target}"),
            Self::SkinBinding(id) => write!(f, "skin_binding/{id}"),
            Self::ProceduralBinding(id) => write!(f, "procedural_binding/{id}"),
            Self::MaterialGraph(id) => write!(f, "material_graph/{id}"),
            Self::GeometryCache(id) => write!(f, "geometry_cache/{id}"),
            Self::ActiveCamera => f.write_str("active_camera"),
        }
    }
}

/// The kind of what a reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    Entity,
    Mesh,
    Material,
    Collection,
}

fn members<'a>(set: &'a BTreeSet<String>, visit: impl FnMut(&'a String)) {
    set.iter().for_each(visit);
}

/// A set cannot be changed in place, so it is built again.
fn members_mut(set: &mut BTreeSet<String>, mut visit: impl FnMut(&mut String)) {
    let change = |mut member| {
        visit(&mut member);
        member
    };
    *set = std::mem::take(set).into_iter().map(change).collect();
}

/// Every reference of a scene, once to read them and once to change them. A new kind of
/// reference is one more line here.
macro_rules! references {
    ($scene:ident, $visit:ident, $iter:ident, $members:ident $(, $mutable:tt)?) => {
        for (id, entity) in $scene.entities.$iter() {
            if let Some(parent) = & $($mutable)? entity.parent {
                $visit(Referrer::Entity(id), Named::Entity, parent);
            }
            match & $($mutable)? entity.content {
                EntityKind::Instance { collection } => {
                    $visit(Referrer::Entity(id), Named::Collection, collection);
                }
                EntityKind::Mesh { geometry, material } => {
                    if let Geometry::Asset { id: mesh } = geometry {
                        $visit(Referrer::Entity(id), Named::Mesh, mesh);
                    }
                    if let Some(material) = material {
                        $visit(Referrer::Entity(id), Named::Material, material);
                    }
                }
                _ => {}
            }
        }
        for (id, collection) in $scene.collections.$iter() {
            $members(& $($mutable)? collection.entities, |member| {
                $visit(Referrer::Collection(id), Named::Entity, member);
            });
        }
        for (id, door) in $scene.doors.$iter() {
            $visit(Referrer::Door(id), Named::Entity, & $($mutable)? door.entity);
        }
        for (id, joint) in $scene.physics_joints.$iter() {
            $visit(Referrer::PhysicsJoint(id), Named::Entity, & $($mutable)? joint.a);
            $visit(Referrer::PhysicsJoint(id), Named::Entity, & $($mutable)? joint.b);
        }
        for (id, cond) in $scene.game.rules.end_conditions.$iter() {
            if let crate::game::EndCondition::EntityPosition { entity, .. } = cond {
                $visit(Referrer::GameEndCondition(id), Named::Entity, entity);
            }
        }
        for (id, sm) in $scene.game.state_machines.$iter() {
            if let Some(entity) = & $($mutable)? sm.entity {
                $visit(Referrer::StateMachine(id), Named::Entity, entity);
            }
        }
        for (id, comps) in $scene.game.components.$iter() {
            if let Some(rig) = & $($mutable)? comps.camera_rig {
                $visit(Referrer::CameraRig(id), Named::Entity, & $($mutable)? rig.target);
            }
        }
        if let Some(net) = & $($mutable)? $scene.game.net {
            if let Some(entities) = & $($mutable)? net.replicated_entities {
                for entity in entities.$iter() {
                    $visit(Referrer::NetConfig, Named::Entity, entity);
                }
            }
        }
        for (index, annotation) in $scene.annotations.$iter().enumerate() {
            if let Some(entity) = & $($mutable)? annotation.entity {
                $visit(Referrer::Annotation(index), Named::Entity, entity);
            }
        }
        if let Some(camera) = & $($mutable)? $scene.active_camera {
            $visit(Referrer::ActiveCamera, Named::Entity, camera);
        }
    };
}

/// Calls `visit` with each referrer, the kind of what it names, and the name.
pub(crate) fn each<'a>(scene: &'a Scene, mut visit: impl FnMut(Referrer<'a>, Named, &'a str)) {
    references!(scene, visit, iter, members);
    crate::anim::visit_references(scene, &mut visit);
    crate::constraints::visit_references(scene, &mut visit);
    crate::modifier::visit_references(scene, &mut visit);
    crate::procedural::visit_references(scene, &mut visit);
    crate::motion::visit_references(scene, &mut visit);
    crate::geom_cache::visit_references(scene, &mut visit);
    crate::material_graph::visit_references(scene, visit);
}

/// [`each`] with names that can be changed.
pub(crate) fn each_mut(scene: &mut Scene, mut visit: impl FnMut(Referrer<'_>, Named, &mut String)) {
    references!(scene, visit, iter_mut, members_mut, mut);
}

/// The referrers of each item of `target` that has some, written and sorted by bytes.
/// Does not read unread mesh assets (use [`of_materials`] for materials).
pub(crate) fn of_kind(scene: &Scene, target: Named) -> BTreeMap<&str, BTreeSet<String>> {
    let mut found: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    each(scene, |from, named, name| {
        if named == target {
            found.entry(name).or_default().insert(from.to_string());
        }
    });
    found
}

/// The referrers of each material, including `mesh/ID` from mesh asset material slots.
pub(crate) fn of_materials(scene: &Scene) -> operation::Result<BTreeMap<&str, BTreeSet<String>>> {
    let mut found = of_kind(scene, Named::Material);
    for mesh_id in scene.mesh_assets.keys() {
        let mesh = scene.mesh(mesh_id)?;
        for material in mesh.material_slots.iter().flatten() {
            found
                .entry(material.as_str())
                .or_default()
                .insert(Referrer::Mesh(mesh_id).to_string());
        }
    }
    Ok(found)
}

/// Refuses a reference that names nothing, except parents, meshes and materials: the checks
/// before this have already reported them with their own messages.
pub(crate) fn check(scene: &Scene) -> Result<()> {
    let mut missing = None;
    each(scene, |from, named, name| {
        // Looking up every parent again would cost each edit of a large scene some time.
        if named == Named::Entity && matches!(from, Referrer::Entity(_)) {
            return;
        }
        let (kind, exists) = match named {
            Named::Entity => ("entity", scene.entities.contains_key(name)),
            Named::Collection => ("collection", scene.collections.contains_key(name)),
            Named::Mesh | Named::Material => return,
        };
        if !exists && missing.is_none() {
            missing = Some(format!("{from} refers to the missing {kind} {name}"));
        }
    });
    missing.map_or(Ok(()), fail)
}
