//! The world, its changes and its steps.
use crate::broad::{self, Broad, key};
use crate::check::{self, Built, error, invalid};
use crate::fields::{self, Probe};
use crate::joints;
use crate::tree::Key;
use crate::{Body, BodyKind, Code, Error, Field, FieldKind, Joint, Result, Settings, WorldDesc};
use crate::{
    MAX_BODIES, MAX_FIELDS, MAX_JOINTS, MAX_PAIRS, MAX_STATIC_BODIES, MAX_WORLD_COLLIDERS,
};
use rapier3d_f64::geometry::CollisionEventFlags;
use rapier3d_f64::na::UnitQuaternion;
use rapier3d_f64::prelude::{
    ActiveCollisionTypes, ActiveEvents, CCDSolver, ColliderBuilder, ColliderHandle, ColliderSet,
    CollisionEvent, ContactPair, EventHandler, Group, ImpulseJointHandle, ImpulseJointSet,
    IntegrationParameters, InteractionGroups, IslandManager, Isometry, JointEnabled,
    MassProperties, MultibodyJointSet, NarrowPhase, PhysicsPipeline, Point, Real, RigidBodyBuilder,
    RigidBodyHandle, RigidBodySet, RigidBodyType, Vector,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

/// A body that stays slower than this, in m/s and in rad/s, for 2 s falls asleep. The library
/// takes 0.4 m/s and 0.5 rad/s, which freezes a pendulum or a slow slide while it moves.
const SLEEP_SPEED: Real = 0.01;

/// A running simulation.
pub struct World {
    pub(crate) state: State,
    pipeline: PhysicsPipeline,
    ccd: CCDSolver,
    /// Why the state is not to be trusted any more: a call panicked or a step left pairs out.
    broken: Option<Error>,
}

/// The order of the fields is part of the snapshot: `snapshot::sound` finds the sets by it.
#[derive(Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) settings: Settings,
    steps: u64,
    pub(crate) bodies: RigidBodySet,
    pub(crate) colliders: ColliderSet,
    pub(crate) joints: ImpulseJointSet,
    islands: IslandManager,
    narrow: NarrowPhase,
    pub(crate) broad: Broad,
    /// By ID, which is the order of everything that the world reports.
    pub(crate) records: BTreeMap<String, Record>,
    /// The body of each collider.
    pub(crate) owners: BTreeMap<Key, String>,
    pub(crate) joint_records: BTreeMap<String, JointRecord>,
    fields: BTreeMap<String, FieldKind>,
    /// The collider pairs that touch or overlap.
    active: BTreeMap<(Key, Key), Touch>,
    /// How many collider pairs of two bodies are active.
    counts: BTreeMap<Touch, u32>,
    /// Where kinematic bodies go in the next step.
    targets: BTreeMap<String, Isometry<Real>>,
    statics: usize,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) handle: RigidBodyHandle,
    pub(crate) kind: BodyKind,
    pub(crate) colliders: Vec<ColliderHandle>,
    joints: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct JointRecord {
    pub(crate) handle: ImpulseJointHandle,
    pub(crate) a: String,
    pub(crate) b: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Touch {
    a: String,
    b: String,
    sensor: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyState {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    pub asleep: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    ContactStarted,
    ContactEnded,
    SensorEntered,
    SensorExited,
}

/// For a sensor, `a` has the sensor. Else `a` is before `b`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    pub a: String,
    pub b: String,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub a: String,
    pub b: String,
    pub point: [f64; 3],
    /// From `a` to `b`.
    pub normal: [f64; 3],
}

/// Active contact point together with the normal impulse (`N·s`) solved during the last step.
#[derive(Debug, Clone, PartialEq)]
pub struct ContactImpulse {
    pub a: String,
    pub b: String,
    pub point: [f64; 3],
    /// From `a` to `b`.
    pub normal: [f64; 3],
    /// Magnitude of the normal impulse applied during the last step in `N·s`.
    pub impulse: f64,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("settings", &self.state.settings)
            .field("bodies", &self.state.records.len())
            .finish_non_exhaustive()
    }
}

/// The collision events of the library, which it reports through a shared reference.
#[derive(Default)]
struct Collector(Mutex<Vec<CollisionEvent>>);

impl EventHandler for Collector {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        event: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
        // Nothing panics while the lock is held.
        if let Ok(mut events) = self.0.lock() {
            events.push(event);
        }
    }

    fn handle_contact_force_event(
        &self,
        _: Real,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: &ContactPair,
        _: Real,
    ) {
    }
}

/// Puts the index of the list before the path of an error.
fn in_list<T>(result: Result<T>, list: &str, index: usize) -> Result<T> {
    result.map_err(|e| Error {
        path: format!("/{list}/{index}{}", e.path),
        ..e
    })
}

fn over(path: &str, what: &str, most: usize) -> Error {
    error(
        Code::LimitExceeded,
        path,
        format!("at most {most} {what} are permitted"),
    )
}

fn too_many_bodies(moving: usize, statics: usize, path: &str) -> Result<()> {
    if moving > MAX_BODIES {
        Err(over(path, "dynamic and kinematic bodies", MAX_BODIES))
    } else if statics > MAX_STATIC_BODIES {
        Err(over(path, "static bodies", MAX_STATIC_BODIES))
    } else {
        Ok(())
    }
}

fn too_many_colliders(count: usize, path: &str) -> Result<()> {
    if count > MAX_WORLD_COLLIDERS {
        Err(over(path, "colliders in a world", MAX_WORLD_COLLIDERS))
    } else {
        Ok(())
    }
}

fn exists(id: &str) -> Error {
    error(
        Code::BodyExists,
        "/id",
        format!("a body {id:?} already exists"),
    )
}

impl State {
    pub(crate) fn record(&self, id: &str) -> Result<&Record> {
        self.records.get(id).ok_or_else(|| {
            error(
                Code::BodyNotFound,
                "/id",
                format!("no body has the ID {id:?}"),
            )
        })
    }

    fn record_of(&self, id: &str, kind: BodyKind) -> Result<RigidBodyHandle> {
        let record = self.record(id)?;
        if record.kind == kind {
            Ok(record.handle)
        } else {
            Err(error(
                Code::WrongKind,
                "/id",
                format!("body {id:?} is not {kind:?}"),
            ))
        }
    }

    fn wake(&mut self, body: RigidBodyHandle) {
        let body = self.bodies.get_mut(body);
        if let Some(body) = body.filter(|b| b.is_dynamic()) {
            body.wake_up(true);
        }
    }

    /// Wakes the bodies whose boxes meet those of these colliders, and so those that touch them.
    fn wake_around(&mut self, colliders: &[ColliderHandle]) {
        let mut others = BTreeSet::new();
        for &collider in colliders {
            if let Some(aabb) = self.broad.tree.aabb(key(collider)) {
                others.extend(self.broad.tree.overlapping(&aabb));
            }
        }
        for other in others {
            let body = self.colliders.get(broad::handle(other));
            if let Some(body) = body.and_then(|c| c.parent()) {
                self.wake(body);
            }
        }
    }

    /// Wakes the bodies at the other ends of the joints of a body. A sleeping body does not see
    /// that a static or kinematic anchor moves or is switched off.
    fn wake_jointed(&mut self, id: &str) {
        let Some(record) = self.records.get(id) else {
            return;
        };
        let others: Vec<_> = record
            .joints
            .iter()
            .filter_map(|joint| self.joint_records.get(joint))
            .flat_map(|joint| [&joint.a, &joint.b])
            .filter(|other| *other != id)
            .filter_map(|other| self.records.get(other))
            .map(|other| other.handle)
            .collect();
        for other in others {
            self.wake(other);
        }
    }

    /// Moves the colliders of a body to where it is, so that queries see it there.
    fn place(&mut self, body: RigidBodyHandle) {
        let Some(body) = self.bodies.get(body) else {
            return;
        };
        let (pose, enabled) = (*body.position(), body.is_enabled());
        for &handle in body.colliders() {
            let Some(collider) = self.colliders.get_mut(handle) else {
                continue;
            };
            let Some(local) = collider.position_wrt_parent().copied() else {
                continue;
            };
            collider.set_position(pose * local);
            let aabb = broad::bounds(&self.colliders, handle, broad::prediction_distance());
            if let Some(aabb) = aabb.filter(|_| enabled) {
                self.broad.tree.set(key(handle), aabb);
            }
        }
    }

    /// Adds a body that `check::body` accepted and whose ID is free.
    fn insert(&mut self, body: &Body, shapes: Vec<Built>) -> Result<()> {
        let position = check::pose(body.position, body.rotation, "/position", "/rotation")?;
        let kind = match body.kind {
            BodyKind::Static => RigidBodyType::Fixed,
            BodyKind::Dynamic => RigidBodyType::Dynamic,
            BodyKind::Kinematic => RigidBodyType::KinematicPositionBased,
        };
        let mut builder = RigidBodyBuilder::new(kind)
            .position(position)
            .linvel(body.linear_velocity.into())
            .angvel(body.angular_velocity.into())
            .ccd_enabled(body.ccd)
            .can_sleep(body.can_sleep)
            .sleeping(body.asleep && body.kind == BodyKind::Dynamic)
            .enabled(body.enabled);
        // A given mass scales the densities, so the colliders keep their shares of it.
        let solid_mass: Real = body
            .colliders
            .iter()
            .zip(&shapes)
            .filter(|(c, _)| !c.sensor)
            .map(|(c, built)| built.shape.mass_properties(c.density).mass())
            .sum();
        let scale = match body.mass {
            Some(mass) if solid_mass > 0.0 => mass / solid_mass,
            Some(mass) => {
                let point = MassProperties::new(Point::origin(), mass, Vector::zeros());
                builder = builder.additional_mass_properties(point);
                0.0
            }
            None => 1.0,
        };
        let handle = self.bodies.insert(builder.build());
        let mut colliders = Vec::new();
        for (collider, built) in body.colliders.iter().zip(shapes) {
            let mut types = ActiveCollisionTypes::default();
            if collider.sensor {
                types |= ActiveCollisionTypes::KINEMATIC_FIXED
                    | ActiveCollisionTypes::KINEMATIC_KINEMATIC;
            }
            let density = if collider.sensor {
                0.0
            } else {
                collider.density * scale
            };
            let groups = InteractionGroups::new(
                Group::from_bits_retain(collider.layers),
                Group::from_bits_retain(collider.mask),
            );
            let collider = ColliderBuilder::new(built.shape)
                .position(built.local)
                .friction(collider.friction)
                .restitution(collider.restitution)
                .density(density)
                .sensor(collider.sensor)
                .collision_groups(groups)
                .active_collision_types(types)
                .active_events(ActiveEvents::COLLISION_EVENTS);
            let inserted = self
                .colliders
                .insert_with_parent(collider, handle, &mut self.bodies);
            self.owners.insert(key(inserted), body.id.clone());
            colliders.push(inserted);
        }
        // Impulses before the first step need the mass now.
        if let Some(rigid) = self.bodies.get_mut(handle) {
            rigid.recompute_mass_properties_from_colliders(&self.colliders);
            if body.can_sleep {
                let activation = rigid.activation_mut();
                activation.normalized_linear_threshold = SLEEP_SPEED;
                activation.angular_threshold = SLEEP_SPEED;
            }
        }
        self.place(handle);
        self.statics += usize::from(body.kind == BodyKind::Static);
        self.records.insert(
            body.id.clone(),
            Record {
                handle,
                kind: body.kind,
                colliders,
                joints: BTreeSet::new(),
            },
        );
        Ok(())
    }

    /// Whether one more body fits.
    fn check_counts(&self, body: &Body) -> Result<()> {
        let moving = self.records.len() - self.statics;
        let is_static = usize::from(body.kind == BodyKind::Static);
        too_many_bodies(moving + 1 - is_static, self.statics + is_static, "")?;
        too_many_colliders(self.owners.len() + body.colliders.len(), "")
    }

    /// A joint acts only while both of its bodies are enabled. The library does not see to that
    /// for a joint that is added to a disabled body, or when one of two disabled bodies comes
    /// back, and its solver then panics.
    fn switch_joint(&mut self, id: &str) {
        let Some(joint) = self.joint_records.get(id) else {
            return;
        };
        let enabled = [&joint.a, &joint.b].into_iter().all(|body| {
            let body = self
                .records
                .get(body)
                .and_then(|r| self.bodies.get(r.handle));
            body.is_some_and(|b| b.is_enabled())
        });
        if let Some(joint) = self.joints.get_mut(joint.handle, false) {
            joint.data.enabled = if enabled {
                JointEnabled::Enabled
            } else {
                JointEnabled::Disabled
            };
        }
    }

    /// `wake` is false at the start, where a body may be asleep and has no contacts to judge.
    fn add_joint(&mut self, joint: &Joint, wake: bool) -> Result<()> {
        check::id(&joint.id, "/id")?;
        let refused = |path: &str, message: &str| {
            Err(error(
                Code::JointInvalid,
                path,
                format!("joint {:?}: {message}", joint.id),
            ))
        };
        if self.joint_records.contains_key(&joint.id) {
            return refused("/id", "a joint with this ID exists");
        }
        let Some(a) = self.records.get(&joint.a) else {
            return refused("/a", "no body has this ID");
        };
        let Some(b) = self.records.get(&joint.b) else {
            return refused("/b", "no body has this ID");
        };
        if joint.a == joint.b {
            return refused("/b", "a joint needs two bodies");
        }
        if a.kind != BodyKind::Dynamic && b.kind != BodyKind::Dynamic {
            return refused("/b", "one of the two bodies must be dynamic");
        }
        let (a, b) = (a.handle, b.handle);
        let data = joints::build(joint, self.bodies[a].position(), self.bodies[b].position())?;
        if self.joint_records.len() >= MAX_JOINTS {
            return Err(over("", "joints", MAX_JOINTS));
        }
        let handle = self.joints.insert(a, b, data, wake);
        for id in [&joint.a, &joint.b] {
            if let Some(record) = self.records.get_mut(id) {
                record.joints.insert(joint.id.clone());
            }
        }
        if wake {
            self.wake(a);
            self.wake(b);
        }
        self.joint_records.insert(
            joint.id.clone(),
            JointRecord {
                handle,
                a: joint.a.clone(),
                b: joint.b.clone(),
            },
        );
        self.switch_joint(&joint.id);
        Ok(())
    }

    fn forget_joint(&mut self, id: &str) -> Option<JointRecord> {
        let joint = self.joint_records.remove(id)?;
        for body in [&joint.a, &joint.b] {
            if let Some(record) = self.records.get_mut(body) {
                record.joints.remove(id);
            }
        }
        Some(joint)
    }

    fn set_field(&mut self, field: &Field) -> Result<()> {
        fields::check(field)?;
        if self.fields.len() >= MAX_FIELDS && !self.fields.contains_key(&field.id) {
            return Err(over("", "fields", MAX_FIELDS));
        }
        self.fields.insert(field.id.clone(), field.kind.clone());
        Ok(())
    }

    /// Wakes every dynamic body and drops the forces of the last step.
    fn reset_forces(&mut self) {
        for record in self.records.values() {
            if record.kind != BodyKind::Dynamic {
                continue;
            }
            if let Some(body) = self.bodies.get_mut(record.handle) {
                body.reset_forces(false);
                body.wake_up(true);
            }
        }
    }

    fn apply_fields(&mut self, time: Real, step: Real) {
        if self.fields.is_empty() {
            return;
        }
        for record in self.records.values() {
            if record.kind != BodyKind::Dynamic {
                continue;
            }
            // A mutable borrow would mark the body as changed, so look first.
            let body = self.bodies.get(record.handle);
            if body.is_none_or(|b| b.is_sleeping() || !b.is_enabled()) {
                continue;
            }
            let Some(body) = self.bodies.get_mut(record.handle) else {
                continue;
            };
            let probe = Probe {
                position: *body.center_of_mass(),
                velocity: *body.linvel(),
                gravity: self.settings.gravity.into(),
                mass: body.mass(),
                time,
                step,
                seed: self.settings.seed,
            };
            let force = fields::total(self.fields.values(), &probe);
            body.reset_forces(false);
            body.add_force(force, false);
        }
    }

    /// Counts the collider pairs of two bodies. `before` notes whether a pair of bodies was
    /// active before the first change of this step.
    fn record_event(&mut self, event: CollisionEvent, before: &mut BTreeMap<Touch, bool>) {
        let (a, b) = (key(event.collider1()), key(event.collider2()));
        let pair = (a.min(b), a.max(b));
        match event {
            CollisionEvent::Started(first, second, flags) => {
                let (Some(id1), Some(id2)) = (self.owners.get(&a), self.owners.get(&b)) else {
                    return;
                };
                let sensor = flags.contains(CollisionEventFlags::SENSOR);
                let is_sensor = |handle| self.colliders.get(handle).is_some_and(|c| c.is_sensor());
                let in_order = if sensor {
                    is_sensor(first) && (!is_sensor(second) || id1 < id2)
                } else {
                    id1 < id2
                };
                let (x, y) = if in_order { (id1, id2) } else { (id2, id1) };
                let touch = Touch {
                    a: x.clone(),
                    b: y.clone(),
                    sensor,
                };
                if self.active.insert(pair, touch.clone()).is_none() {
                    let count = self.counts.entry(touch.clone()).or_default();
                    before.entry(touch).or_insert(*count > 0);
                    *count += 1;
                }
            }
            CollisionEvent::Stopped(..) => {
                let Some(touch) = self.active.remove(&pair) else {
                    return;
                };
                if let Some(count) = self.counts.get_mut(&touch) {
                    before.entry(touch.clone()).or_insert(true);
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        self.counts.remove(&touch);
                    }
                }
            }
        }
    }

    /// What changed over the whole step. A pair that was apart before and after, and met in
    /// between, has both events. A pair that was active before and after has none, so that the
    /// sorted list never ends a contact that still exists.
    fn events(&self, before: BTreeMap<Touch, bool>) -> Vec<Event> {
        let mut events = Vec::new();
        for (touch, was) in before {
            let (start, end) = if touch.sensor {
                (EventKind::SensorEntered, EventKind::SensorExited)
            } else {
                (EventKind::ContactStarted, EventKind::ContactEnded)
            };
            let is = self.counts.contains_key(&touch);
            let event = |kind| Event {
                a: touch.a.clone(),
                b: touch.b.clone(),
                kind,
            };
            if !was {
                events.push(event(start));
            }
            if !is {
                events.push(event(end));
            }
        }
        events.sort();
        events
    }

    fn step(&mut self, pipeline: &mut PhysicsPipeline, ccd: &mut CCDSolver) -> Result<Vec<Event>> {
        let substeps = self.settings.substeps;
        let step = self.settings.step_seconds / Real::from(substeps);
        let parameters = IntegrationParameters {
            dt: step,
            min_ccd_dt: step / 100.0,
            ..Default::default()
        };
        let gravity = Vector::from(self.settings.gravity);
        // A kinematic body moves an equal part of its way in each substep.
        let targets: Vec<_> = std::mem::take(&mut self.targets)
            .into_iter()
            .filter_map(|(id, target)| {
                let handle = self.records.get(&id)?.handle;
                let body = self.bodies.get(handle).filter(|b| b.is_enabled())?;
                Some((handle, *body.position(), target))
            })
            .collect();
        let start = self.steps as Real * self.settings.step_seconds;
        let collector = Collector::default();
        let mut before = BTreeMap::new();
        // The library has no multibody joint here, so this set is always empty.
        let mut multibodies = MultibodyJointSet::new();
        for part in 0..substeps {
            for &(handle, from, to) in &targets {
                if let Some(body) = self.bodies.get_mut(handle) {
                    body.set_next_kinematic_position(between(&from, &to, part + 1, substeps));
                }
            }
            self.apply_fields(start + Real::from(part) * step, step);
            pipeline.step(
                &gravity,
                &parameters,
                &mut self.islands,
                &mut self.broad,
                &mut self.narrow,
                &mut self.bodies,
                &mut self.colliders,
                &mut self.joints,
                &mut multibodies,
                ccd,
                None,
                &(),
                &collector,
            );
            if self.broad.full {
                let what = "pairs of colliders that touch or nearly touch";
                return Err(over("", what, MAX_PAIRS));
            }
            let reported = collector.0.lock().map(|mut e| std::mem::take(&mut *e));
            for event in reported.unwrap_or_default() {
                self.record_event(event, &mut before);
            }
        }
        self.steps += 1;
        Ok(self.events(before))
    }

    /// `None` only in a forged state.
    fn body_state(&self, record: &Record) -> Option<BodyState> {
        let body = self.bodies.get(record.handle)?;
        let pose = body.position();
        Some(BodyState {
            position: pose.translation.vector.into(),
            rotation: pose.rotation.coords.into(),
            linear_velocity: (*body.linvel()).into(),
            angular_velocity: (*body.angvel()).into(),
            asleep: body.is_sleeping(),
        })
    }
}

/// `part` of `parts` of the way. No trigonometry: the normalized mean of two quaternions.
fn between(from: &Isometry<Real>, to: &Isometry<Real>, part: u32, parts: u32) -> Isometry<Real> {
    if part == parts {
        return *to;
    }
    let t = Real::from(part) / Real::from(parts);
    let mut end = *to.rotation.quaternion();
    if from.rotation.coords.dot(&end.coords) < 0.0 {
        end = -end;
    }
    let turn = from.rotation.quaternion().lerp(&end, t);
    Isometry::from_parts(
        from.translation
            .vector
            .lerp(&to.translation.vector, t)
            .into(),
        UnitQuaternion::from_quaternion(turn),
    )
}

fn damaged() -> Error {
    error(
        Code::SnapshotInvalid,
        "",
        "the state of the world is damaged; build it again or restore another snapshot",
    )
}

/// Runs a call that changes nothing. Only a forged snapshot, or a fault of the library, can make
/// one panic.
pub(crate) fn guarded<T>(query: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(query)).unwrap_or_else(|_| Err(damaged()))
}

impl World {
    pub(crate) fn from_state(state: State) -> Self {
        Self {
            state,
            pipeline: PhysicsPipeline::new(),
            ccd: CCDSolver::new(),
            broken: None,
        }
    }

    pub(crate) fn check_whole(&self) -> Result<()> {
        self.broken.clone().map_or(Ok(()), Err)
    }

    /// Runs a change. After a panic the state may be half changed, so it is not trusted.
    fn change<T>(&mut self, change: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        catch_unwind(AssertUnwindSafe(|| change(&mut self.state))).unwrap_or_else(|_| {
            self.broken = Some(damaged());
            Err(damaged())
        })
    }

    pub fn new(desc: &WorldDesc) -> Result<Self> {
        check::settings(&desc.settings)?;
        let statics = desc
            .bodies
            .iter()
            .filter(|b| b.kind == BodyKind::Static)
            .count();
        too_many_bodies(desc.bodies.len() - statics, statics, "/bodies")?;
        let colliders = desc.bodies.iter().map(|b| b.colliders.len()).sum();
        too_many_colliders(colliders, "/bodies")?;
        let mut bodies = BTreeMap::new();
        for (i, body) in desc.bodies.iter().enumerate() {
            let shapes = in_list(check::body(body), "bodies", i)?;
            if bodies.insert(&body.id, (body, shapes)).is_some() {
                return in_list(Err(exists(&body.id)), "bodies", i);
            }
        }
        let mut state = State {
            settings: desc.settings.clone(),
            steps: 0,
            bodies: RigidBodySet::new(),
            colliders: ColliderSet::new(),
            joints: ImpulseJointSet::new(),
            islands: IslandManager::new(),
            narrow: NarrowPhase::new(),
            broad: Broad::default(),
            records: BTreeMap::new(),
            owners: BTreeMap::new(),
            joint_records: BTreeMap::new(),
            fields: BTreeMap::new(),
            active: BTreeMap::new(),
            counts: BTreeMap::new(),
            targets: BTreeMap::new(),
            statics: 0,
        };
        for (body, shapes) in bodies.into_values() {
            state.insert(body, shapes)?;
        }
        let mut joints: Vec<_> = desc.joints.iter().enumerate().collect();
        joints.sort_by_key(|(_, joint)| &joint.id);
        for (i, joint) in joints {
            in_list(state.add_joint(joint, false), "joints", i)?;
        }
        if desc.fields.len() > MAX_FIELDS {
            return Err(over("/fields", "fields", MAX_FIELDS));
        }
        // These fields are part of the start, so they do not wake a body that starts asleep.
        for (i, field) in desc.fields.iter().enumerate() {
            if state.fields.contains_key(&field.id) {
                let twice = invalid("/id", format!("two fields have the ID {:?}", field.id));
                return in_list(Err(twice), "fields", i);
            }
            in_list(state.set_field(field), "fields", i)?;
        }
        Ok(Self::from_state(state))
    }

    pub fn add_body(&mut self, body: &Body) -> Result<()> {
        let shapes = check::body(body)?;
        self.change(|state| {
            if state.records.contains_key(&body.id) {
                return Err(exists(&body.id));
            }
            state.check_counts(body)?;
            state.insert(body, shapes)?;
            if !body.asleep && body.enabled {
                let colliders = state.records[&body.id].colliders.clone();
                state.wake_around(&colliders);
            }
            Ok(())
        })
    }

    pub fn remove_body(&mut self, id: &str) -> Result<()> {
        self.change(|state| {
            let record = state.record(id)?;
            let (colliders, joints) = (record.colliders.clone(), record.joints.clone());
            let handle = record.handle;
            state.wake_around(&colliders);
            state.wake_jointed(id);
            for joint in joints {
                state.forget_joint(&joint);
            }
            // As for a disabled body, the pairs stay until the step.
            for collider in colliders {
                state.broad.tree.remove(key(collider));
                state.owners.remove(&key(collider));
            }
            state.bodies.remove(
                handle,
                &mut state.islands,
                &mut state.colliders,
                &mut state.joints,
                &mut MultibodyJointSet::new(),
                true,
            );
            if let Some(record) = state.records.remove(id) {
                state.statics -= usize::from(record.kind == BodyKind::Static);
            }
            state.targets.remove(id);
            Ok(())
        })
    }

    pub fn add_joint(&mut self, joint: &Joint) -> Result<()> {
        self.change(|state| state.add_joint(joint, true))
    }

    pub fn remove_joint(&mut self, id: &str) -> Result<()> {
        self.change(|state| {
            let joint = state.forget_joint(id).ok_or_else(|| {
                let message = format!("no joint has the ID {id:?}");
                error(Code::JointNotFound, "/id", message)
            })?;
            state.joints.remove(joint.handle, true);
            for body in [&joint.a, &joint.b] {
                if let Some(handle) = state.records.get(body).map(|r| r.handle) {
                    state.wake(handle);
                }
            }
            Ok(())
        })
    }

    pub fn set_field(&mut self, field: &Field) -> Result<()> {
        self.change(|state| {
            state.set_field(field)?;
            state.reset_forces();
            Ok(())
        })
    }

    pub fn remove_field(&mut self, id: &str) -> Result<()> {
        self.change(|state| {
            state.fields.remove(id).ok_or_else(|| {
                let message = format!("no field has the ID {id:?}");
                error(Code::FieldNotFound, "/id", message)
            })?;
            state.reset_forces();
            Ok(())
        })
    }

    pub fn teleport(&mut self, id: &str, position: [f64; 3], rotation: [f64; 4]) -> Result<()> {
        let pose = check::pose(position, rotation, "/position", "/rotation")?;
        self.change(|state| {
            let record = state.record(id)?;
            let (handle, colliders) = (record.handle, record.colliders.clone());
            state.wake_around(&colliders);
            if let Some(body) = state.bodies.get_mut(handle) {
                body.set_position(pose, false);
            }
            state.place(handle);
            state.wake_around(&colliders);
            state.wake(handle);
            state.wake_jointed(id);
            state.targets.remove(id);
            Ok(())
        })
    }

    pub fn set_velocity(&mut self, id: &str, linear: [f64; 3], angular: [f64; 3]) -> Result<()> {
        let linear = check::vector(linear, "/linear")?;
        let angular = check::vector(angular, "/angular")?;
        self.change(|state| {
            let handle = state.record_of(id, BodyKind::Dynamic)?;
            if let Some(body) = state.bodies.get_mut(handle) {
                body.set_linvel(linear, true);
                body.set_angvel(angular, true);
                body.wake_up(true);
            }
            Ok(())
        })
    }

    pub fn apply_impulse(
        &mut self,
        id: &str,
        impulse: [f64; 3],
        point: Option<[f64; 3]>,
    ) -> Result<()> {
        let impulse = check::vector(impulse, "/impulse")?;
        let point = point.map(|p| check::point(p, "/point")).transpose()?;
        self.change(|state| {
            let handle = state.record_of(id, BodyKind::Dynamic)?;
            if let Some(body) = state.bodies.get_mut(handle) {
                body.wake_up(true);
                match point {
                    Some(point) => body.apply_impulse_at_point(impulse, point, true),
                    None => body.apply_impulse(impulse, true),
                }
            }
            Ok(())
        })
    }

    pub fn set_damping(&mut self, id: &str, linear: f64, angular: f64) -> Result<()> {
        check::not_negative(linear, "/linear_damping")?;
        check::not_negative(angular, "/angular_damping")?;
        self.change(|state| {
            let handle = state.record_of(id, BodyKind::Dynamic)?;
            if let Some(body) = state.bodies.get_mut(handle) {
                body.set_linear_damping(linear);
                body.set_angular_damping(angular);
            }
            Ok(())
        })
    }

    pub fn set_kinematic_target(
        &mut self,
        id: &str,
        position: [f64; 3],
        rotation: [f64; 4],
    ) -> Result<()> {
        let pose = check::pose(position, rotation, "/position", "/rotation")?;
        self.change(|state| {
            let handle = state.record_of(id, BodyKind::Kinematic)?;
            if state
                .bodies
                .get(handle)
                .is_some_and(|b| *b.position() != pose)
            {
                state.wake_jointed(id);
            }
            state.targets.insert(id.to_owned(), pose);
            Ok(())
        })
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.change(|state| {
            let record = state.record(id)?;
            let (handle, colliders) = (record.handle, record.colliders.clone());
            if state.bodies[handle].is_enabled() == enabled {
                return Ok(());
            }
            state.wake_around(&colliders);
            if let Some(body) = state.bodies.get_mut(handle) {
                body.set_enabled(enabled);
            }
            for joint in state.records[id].joints.clone() {
                state.switch_joint(&joint);
            }
            state.wake_jointed(id);
            if enabled {
                state.place(handle);
                state.wake_around(&colliders);
            } else {
                // The pairs stay until the step, as the narrow phase has them until then.
                for collider in colliders {
                    state.broad.tree.remove(key(collider));
                }
            }
            Ok(())
        })
    }

    /// One fixed step. Returns its events, sorted.
    pub fn step(&mut self) -> Result<Vec<Event>> {
        self.check_whole()?;
        let (state, pipeline, ccd) = (&mut self.state, &mut self.pipeline, &mut self.ccd);
        // Only a forged snapshot, or a fault of the library, can make this panic.
        let stepped = catch_unwind(AssertUnwindSafe(|| state.step(pipeline, ccd)))
            .unwrap_or_else(|_| Err(damaged()));
        if let Err(error) = &stepped {
            self.broken = Some(error.clone());
        }
        stepped
    }

    pub fn state(&self, id: &str) -> Result<BodyState> {
        let record = self.state.record(id)?;
        self.state.body_state(record).ok_or_else(damaged)
    }

    /// All bodies in the order of their IDs.
    pub fn states(&self) -> impl Iterator<Item = (&str, BodyState)> {
        self.state.records.iter().filter_map(|(id, record)| {
            let state = self.state.body_state(record)?;
            Some((id.as_str(), state))
        })
    }

    /// The touching points of the last step. Its cost grows with the number of contacts.
    pub fn contacts(&self) -> Vec<Contact> {
        let state = &self.state;
        let mut contacts = Vec::new();
        for pair in state.narrow.contact_pairs() {
            let (first, second) = (key(pair.collider1), key(pair.collider2));
            // A removed or disabled collider is out of the tree before the next step.
            let present = |key| state.broad.tree.contains(key);
            if !pair.has_any_active_contact || !present(first) || !present(second) {
                continue;
            }
            let (Some(a), Some(b)) = (state.owners.get(&first), state.owners.get(&second)) else {
                continue;
            };
            for manifold in &pair.manifolds {
                for touching in &manifold.data.solver_contacts {
                    let mut normal = manifold.data.normal;
                    let (a, b) = if a < b {
                        (a, b)
                    } else {
                        normal = -normal;
                        (b, a)
                    };
                    contacts.push(Contact {
                        a: a.clone(),
                        b: b.clone(),
                        point: touching.point.coords.into(),
                        normal: normal.into(),
                    });
                }
            }
        }
        contacts.sort_by(|x, y| {
            let points = x.point.iter().zip(&y.point);
            x.a.cmp(&y.a).then_with(|| x.b.cmp(&y.b)).then_with(|| {
                points
                    .map(|(p, q)| p.total_cmp(q))
                    .find(|order| order.is_ne())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        contacts
    }

    /// Active contact impulses (`N·s`) from the last step, sorted deterministically.
    pub fn contact_impulses(&self) -> Vec<ContactImpulse> {
        let state = &self.state;
        let mut out = Vec::new();
        for pair in state.narrow.contact_pairs() {
            let (first, second) = (key(pair.collider1), key(pair.collider2));
            let present = |k| state.broad.tree.contains(k);
            if !pair.has_any_active_contact || !present(first) || !present(second) {
                continue;
            }
            let (Some(a), Some(b)) = (state.owners.get(&first), state.owners.get(&second)) else {
                continue;
            };
            for manifold in &pair.manifolds {
                for cp in &manifold.points {
                    let imp = cp.data.impulse.abs();
                    if !imp.is_finite() || imp <= 0.0 {
                        continue;
                    }
                    let mut normal = manifold.data.normal;
                    let col1_pos = state.colliders.get(pair.collider1).map(|c| c.position());
                    let world_pt = match col1_pos {
                        Some(iso) => iso.transform_point(&cp.local_p1).coords,
                        None => cp.local_p1.coords,
                    };
                    let (a, b) = if a < b {
                        (a, b)
                    } else {
                        normal = -normal;
                        (b, a)
                    };
                    out.push(ContactImpulse {
                        a: a.clone(),
                        b: b.clone(),
                        point: world_pt.into(),
                        normal: normal.into(),
                        impulse: imp,
                    });
                }
            }
        }
        out.sort_by(|x, y| {
            let points = x.point.iter().zip(&y.point);
            x.a.cmp(&y.a).then_with(|| x.b.cmp(&y.b)).then_with(|| {
                points
                    .map(|(p, q)| p.total_cmp(q))
                    .find(|order| order.is_ne())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        out
    }
}

/// Unified fixed-step simulation interface shared by offline caches (#172) and the game loop (#175).
pub trait Simulator: Sized {
    /// Initialize a simulator from a world description.
    fn init(desc: &WorldDesc) -> Result<Self>;
    /// Advance the simulation by one fixed step and return step events sorted by ID.
    fn step_frame(&mut self) -> Result<Vec<Event>>;
    /// Output all body states sorted by ID.
    fn output_states(&self) -> Vec<(String, BodyState)>;
    /// Output contacts from the last step sorted by ID and position.
    fn output_contacts(&self) -> Vec<Contact>;
}

impl Simulator for World {
    fn init(desc: &WorldDesc) -> Result<Self> {
        Self::new(desc)
    }

    fn step_frame(&mut self) -> Result<Vec<Event>> {
        self.step()
    }

    fn output_states(&self) -> Vec<(String, BodyState)> {
        self.states()
            .map(|(id, state)| (id.to_owned(), state))
            .collect()
    }

    fn output_contacts(&self) -> Vec<Contact> {
        self.contacts()
    }
}
