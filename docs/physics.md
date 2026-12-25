# Physics

The crate `formora-physics` simulates rigid bodies, colliders, joints and force fields in fixed steps, and answers spatial queries.
`physics.simulate` uses it offline and the game runtime ([#175](https://github.com/chrischeng-c4/formora/issues/175)) at a fixed tick for hours.
This page is the design of [#166](https://github.com/chrischeng-c4/formora/issues/166): the library, the scene data, and the eight `physics.*` operations.

## Units and axes

Metres, kilograms, seconds, newtons. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
A rotation is a unit quaternion `[x, y, z, w]`, as in the scene. Angles are radians, angular velocity is radians per second in world axes.
All numbers are f64.

## Example

```rust
use formora_physics::{Body, BodyKind, Collider, EventKind, Filter, Shape, World, WorldDesc};

let mut floor = Body::new("floor", BodyKind::Static);
floor.position = [0., 0., -0.5];
floor.colliders = vec![Collider::new(Shape::Box { half_extents: [10., 10., 0.5] })];
let mut ball = Body::new("ball", BodyKind::Dynamic);
ball.position = [0., 0., 2.];
ball.colliders = vec![Collider::new(Shape::Sphere { radius: 0.5 })];

let mut world = World::new(&WorldDesc { bodies: vec![floor, ball], ..Default::default() })?;
let mut landed = false;
for _ in 0..120 {
    landed |= world.step()?.iter().any(|event| event.kind == EventKind::ContactStarted);
}
assert!(landed);
assert!((world.state("ball")?.position[2] - 0.5).abs() < 0.005);

let hit = world
    .raycast([0., 0., 5.], [0., 0., -1.], 100., &Filter::default())?
    .expect("the ball is below");
assert_eq!(hit.id, "ball");

let saved = world.snapshot()?;
let mut copy = World::restore(&saved)?;
world.step()?;
copy.step()?;
assert_eq!(world.state("ball")?, copy.state("ball")?);
# Ok::<(), formora_physics::Error>(())
```

## The world

A world is built from plain data, `WorldDesc`: settings, bodies, joints and fields. Each has a text ID.
Bodies, joints and fields have separate ID spaces. An ID has 1 to 128 bytes.
The order of the lists does not matter: the world orders everything by ID.

| Setting | Default | Range |
|---|---|---|
| `gravity` | `[0, 0, -9.81]` | finite |
| `step_seconds` | 1/60 | 0.001 to 1 |
| `substeps` | 1 | 1 to 32 |
| `seed` | 0 | any u64. Only turbulence uses it. |

### Bodies

| Field | Default | Meaning |
|---|---|---|
| `kind` | – | `Static` never moves. `Dynamic` is moved by forces and contacts. `Kinematic` is moved by the caller. |
| `position`, `rotation` | origin, no rotation | Pose of the body |
| `linear_velocity`, `angular_velocity` | zero | Dynamic bodies only; other kinds refuse a value that is not zero |
| `mass` | none | Kilograms. Replaces the mass that the densities give. Dynamic bodies only use it. |
| `ccd` | false | Continuous collision detection, for fast bodies |
| `can_sleep` | true | A body at rest stops being computed until something wakes it. See below. |
| `asleep` | false | Starts asleep, for example in a level that was settled before |
| `enabled` | true | A disabled body does not move, collide or appear in a query |
| `colliders` | none | The shapes of the body |

A dynamic body needs a `mass` or a collider that is not a sensor.
A body with a `mass` and no solid collider moves but never turns.

A dynamic body with `can_sleep` falls asleep when it has been slower than 0.01 m/s and 0.01 rad/s for 2 s.
It then stands still wherever it is. So a swing or a push that never reaches this speed stops: from rest,
an acceleration under 0.005 m/s^2 does not move a body for long. Set `can_sleep` to false for such a body.

### Colliders

| Field | Default | Meaning |
|---|---|---|
| `shape` | – | See below |
| `position`, `rotation` | origin, no rotation | Pose in the body |
| `friction` | 0.5 | 0 or more |
| `restitution` | 0 | 0 to 1 |
| `density` | 1000 | kg/m^3, at least 1e-6 |
| `layers` | `1` | Bit set: the layers that the collider is on |
| `mask` | all bits | Bit set: the layers that it collides with |
| `sensor` | false | A trigger volume: it reports who is inside and pushes nothing |

Friction and restitution of a contact are the average of the two colliders.
To get a given value, set it on both sides.
Two colliders collide when `a.layers & b.mask != 0` and `b.layers & a.mask != 0`.

| Shape | Fields | Notes |
|---|---|---|
| `Sphere` | `radius` | |
| `Box` | `half_extents` | |
| `Capsule` | `radius`, `half_height` | Along Z. `half_height` is of the straight part, so the total height is `2 * (half_height + radius)`. |
| `Cylinder` | `radius`, `half_height` | Along Z |
| `ConvexHull` | `points` | At least 4 points that are not in one plane, at least 1e-6 apart in each direction |
| `Trimesh` | `vertices`, `triangles` | Static and kinematic bodies only (`physics.dynamic_trimesh`). Both sides are solid. It has no inside. It has no smallest size. Triangles without an area are left out, and a mesh of only such triangles is refused. |

All sizes of the other shapes, a `mass`, a `density`, the `size` and `period` of turbulence, a `radius` and a
`max_distance` are at least 1e-6: far smaller values overflow the solver. Contacts are accurate to about 1 mm,
so a dynamic shape smaller than that can sink into or through what it lands on.

### Joints

A joint connects body `a` and body `b`, and at least one of them is dynamic. The two bodies of a joint do not collide with each other.
`anchor` is a point in world coordinates at the time when the joint is added. Without it, the position of `b` is used.
An axis is a world direction at that time; its length does not matter, but it is not zero.

| Kind | Fields | Keeps |
|---|---|---|
| `Fixed` | `anchor` | The whole relative pose |
| `Point` | `anchor` | The anchor; all rotations are free |
| `Hinge` | `anchor`, `axis`, `limits` | The anchor and the axis. The angle of `b` against `a` is right-handed about the axis and 0 at the start. `limits` is `[min, max]` in radians, within -π and π and at most 3π/2 apart. |
| `Slider` | `anchor`, `axis`, `limits` | The relative rotation and the line of the axis. The distance is that of `b` against `a` along the axis, 0 at the start. `limits` is `[min, max]` in metres. |
| `Spring` | `anchor_a`, `anchor`, `rest_length`, `stiffness`, `damping` | Pulls the two anchors to `rest_length` apart. N/m and N·s/m. `anchor_a` defaults to the position of `a`, `anchor` to that of `b`. |

A limit of a hinge is noticed after it is passed. It holds while the hinge turns less than π - (`max` - `min`) / 2
in a quarter of a substep: at 60 Hz and the widest range that is 188 rad/s. A faster hinge can go round.

### Force fields

A field acts on every enabled dynamic body, at its centre of mass. Forces are newtons, so a heavy body accelerates less.

| Kind | Force |
|---|---|
| `Uniform { force }` | `force` |
| `Point { position, strength, radius }` | `strength` newtons away from `position`; a negative value attracts. Zero at the point. |
| `Vortex { position, axis, strength, radius }` | `strength` newtons around the axis through `position`, right-handed. Zero on the axis. |
| `Turbulence { strength, size, period }` | Noise from the world seed. Each component is within `±strength`. It changes smoothly over `size` metres and `period` seconds. |
| `Drag { coefficient }` | `-coefficient * velocity`, with `coefficient` in N·s/m, 0 or more. Several drags add up. |

`radius` is optional: the field does nothing farther away. There is no falloff with the distance.
The force of `Drag` is computed for the velocity at the end of the substep, as gravity, the other fields and
all drags lead to it. So a large coefficient stops a body and never turns it back, and a falling body ends at the
speed where the forces balance, `mass * g / coefficient`. Contacts and joints are not part of that forecast.
`set_field` and `remove_field` wake all dynamic bodies. The fields and joints of the description wake nothing. A field does
not act on a sleeping body, so a body that comes to rest in turbulence stays at rest.

## Steps and changes

`step` advances the world by `step_seconds` in `substeps` equal parts and returns the events of that step.
The integrator is semi-implicit Euler: the velocity changes first, then the position.
In free fall after time `t` a body is therefore lower than `g t² / 2` by at most `g t h / 2`, with `h` the length of one integration step.
With the defaults this is at most 0.082 m after 1 s. More substeps make it smaller.

The integrator also damps what swings on a spring. With 200 N/m, 2 kg and no `damping`, a swing of 0.1 m is
0.018 m after 10 s, and 0.081 m with 8 substeps.

Changes apply at once, and their cost does not grow with the size of the world, except for fields.
It grows with what the changed body touches.

| Change | Effect |
|---|---|
| `add_body`, `add_joint`, `set_field` | As in the description. `set_field` replaces a field with the same ID. |
| `remove_body` | Removes its joints too and wakes the bodies that touched it or were joined to it |
| `remove_joint`, `remove_field` | Removes it. `remove_joint` wakes its two bodies, `remove_field` all dynamic bodies. |
| `teleport` | Sets the pose and keeps the velocity. Wakes the body, those that touched it, those near its new place and those joined to it. |
| `set_velocity`, `apply_impulse` | Dynamic bodies only (`physics.wrong_kind`). An impulse is in N·s, at a world point or else at the centre of mass. |
| `set_kinematic_target` | Kinematic bodies only. The body moves there in equal parts during the substeps of the next step and pushes dynamic bodies. Without a new target it then stands still. A target other than its pose wakes the bodies joined to it. |
| `set_enabled` | Turns a body on or off, and wakes the bodies joined to it |

`add_body` of a body that is enabled and not asleep also wakes the sleeping bodies near it.
A change that fails leaves the world as it was.

A `teleport` of one end of a joint pulls it apart, and the solver pulls it together again in the next steps.
A small body on a long arm, such as a 0.1 m ball 1 m under its anchor, can stay apart after a jump of several
metres. Teleport the jointed bodies together to avoid that.

`state(id)` returns position, rotation, linear and angular velocity, and `asleep` of one body.
`states()` does the same for all bodies in the order of their IDs, without a copy of the world.
`contacts()` lists the touching points of the last step: the two IDs (`a` before `b`), a point and a normal from `a` to `b`.
The points include those within 2 mm, where the solver already acts. A body that was removed or disabled since
has none.

### Events

An event has two body IDs `a` and `b` and a kind. The events of a step are sorted by `a`, `b` and kind.
They compare the state before the step with the state after it. Two bodies that met and parted within one step
have both events. Two bodies that touched before and after it have none, also if they parted in between.

| Kind | `a`, `b` |
|---|---|
| `ContactStarted`, `ContactEnded` | The two bodies, `a` before `b`. At least one is dynamic. |
| `SensorEntered`, `SensorExited` | `a` has the sensor, `b` is inside it. At least one is dynamic or kinematic. |

Removing or disabling a body reports the end of its contacts and sensor visits in the next step.

## Queries

Queries see every change at once, without a step. They refuse a world point or size that is not valid, as changes do.
`Filter` selects what a query sees: `mask` (a collider counts when `layers & mask != 0`), `exclude` (body IDs) and `sensors` (default false).

| Query | Result |
|---|---|
| `raycast(origin, direction, max_distance)` | The nearest hit, or none. `distance` is in metres whatever the length of `direction`. |
| `raycast_all(...)` | The nearest hit of every body on the ray, by distance, then ID |
| `shapecast(shape, rotation, from, to)` | The first body that the shape touches on the way. `distance` is how far it moved, `point` and `normal` are on the body. |
| `overlap(shape, position, rotation)` | IDs of the bodies that overlap the shape, sorted |
| `closest_point(point, max_distance)` | The nearest point of any collider, and its distance |

Of two equally near hits, the smaller ID wins.
A ray or shape that starts inside a solid reports distance 0, and the normal then points against the direction.
A trimesh is hit from both sides and the normal points to the side of the origin. A point is never inside a trimesh.
`closest_point` of a point inside a solid returns the point itself with distance 0.
The shape of a query cannot be a trimesh.

## Snapshot and restore

`snapshot` encodes the whole world. A restored world continues bit for bit like the original, also after the same further changes.
Saved games, simulation caches and tests use this.

| Bytes | Content |
|---|---|
| 0–3 | `FPHY` |
| 4–7 | Version, u32 little-endian. This is 1. |
| 8–15 | Length of the payload, u64 little-endian |
| 16–47 | SHA-256 of the payload |
| 48– | Payload, MessagePack |

`restore` checks the size, the magic, the version, the length and the hash before it decodes the payload.
It refuses another version with `physics.snapshot_unsupported` and damage with `physics.snapshot_invalid`.
It also refuses settings that are out of their range, lists of joints or contacts that do not end, and more slots
for bodies and colliders than a world can have: a free slot is a few bytes in the payload and up to a kilobyte in
memory. Apart from that, the memory that it takes grows with the size of the payload. It follows at most 64 nested
values.
The payload holds the state of the physics library, so the version changes when that library changes.
A snapshot is for the same build of Formora on the same platform; it is not a long-term format.
It takes about 2.3 KB for each resting box.

The hash detects damage. It does not prove who wrote the file. **Restore only snapshots that Formora wrote.**
A payload that someone made by hand, with a right hash, is not checked in every part. No call panics on it: a
fault is reported as `physics.snapshot_invalid`, and after a change or a step that fails so, the world refuses
further steps and snapshots. Such a world can still compute nonsense, and a call of it can fail to end.

## Determinism

The same description, seed and sequence of calls give the same bits in two processes of the same program on one platform.
Ordering never depends on a hash map or on threads; the world runs on one thread.
Sine and cosine come from `libm`, not from the system.
Results on different platforms or builds are not promised to be the same.

## Inner edges

A floor made of many boxes or triangles has edges inside its surface. A box or capsule that slides over them at 10 m/s
keeps its speed within 0.05 m/s and its height within 5 mm. This is tested without friction, for boxes side by side and
for a trimesh floor. It is not promised for every mesh: thin, long or bent triangles can still catch.

## Limits

| Limit | Value |
|---|---|
| Dynamic and kinematic bodies | 10,000 |
| Static bodies | 100,000 |
| Colliders of one body | 64 |
| Colliders of a world | 262,144 |
| Pairs of colliders that touch or nearly touch | 200,000 |
| Vertices or triangles of one trimesh | 1,000,000 each |
| Points of one convex hull | 4,096 |
| Joints | 10,000 |
| Fields | 64 |
| Size of a snapshot | 256 MiB |
| Magnitude of any number of the input | 1e9 |

Pairs arise only when bodies move, so `step` reports that limit. A pile of bodies in one place reaches it, for
example bodies that all kept the default position. The world then refuses further steps and snapshots: build it
again with the bodies apart. Near the limit the pairs take about 1 GB.

The world has no limit on the number of steps. The operation `physics.simulate` has the limit of 100,000 frames.

## Scene data and operations

Authored physics data is stored in `Scene` in four optional `BTreeMap` collections: `physics_bodies` and `physics_colliders` (keyed by entity ID), and `physics_joints` and `physics_fields` (keyed by their own ID). Empty maps are omitted when saving, so existing `project.json` files without physics stay byte-identical.

- **References**: `physics_joints` register their `a` and `b` entities in `references.rs`. `scene.rename` and `scene.rename_many` update joint references and move `physics_bodies` / `physics_colliders` keys atomically. `scene.delete` blocks deleting an entity referenced by a joint (`scene.in_use` with `details.referenced_by` containing `physics_joint/ID`), and removes an entity's own body and collider when it is deleted. `scene.duplicate` copies bodies and colliders onto the duplicated entities. `scene.query` accepts `referenced_by: "physics_joint/ID"`.
- **Step interface**: `formora_physics::Simulator` exposes `init(&WorldDesc)`, `step_frame()`, `output_states()` and `output_contacts()` for `physics.simulate`, offline caches ([#172](https://github.com/chrischeng-c4/formora/issues/172)), and the game loop ([#175](https://github.com/chrischeng-c4/formora/issues/175)).
- **Evaluation**: `physics.simulate`, `physics.raycast`, `physics.shapecast` and `physics.overlap` read world poses from `EvaluatedScene` (never mutating the project) and build a `World` in deterministic ID order. Derived `convex_hull` and `trimesh` shapes omit explicit point/vertex arrays and are built from the entity's geometry (with polygons triangulated).

| Operation | Effect | Purpose |
|---|---|---|
| `physics.body_set` | edit | Set or remove a rigid body (`static`, `dynamic`, `kinematic`, `density`, `mass`, velocities, `ccd`, `can_sleep`, `asleep`, `enabled`). Switching an entity with a trimesh collider to `dynamic` fails with `physics.dynamic_trimesh`. |
| `physics.collider_set` | edit | Set or remove a collider (`sphere`, `box`, `capsule`, `cylinder`, `convex_hull`, `trimesh`, local `position`/`rotation`, `friction` default 0.5, `restitution` default 0.0, `density`, `layers`, `mask`, `sensor`). Requires a body (`physics.body_not_found`). A `trimesh` on a `dynamic` body fails with `physics.dynamic_trimesh`. |
| `physics.joint_set` | edit | Create, update or remove a `fixed`, `point`, `hinge`, `slider` or `spring` joint. Hinge limits use `limits_degrees` (`[min, max]` in degrees within -180 to 180 and span at most 270). Slider limits use `limits` in metres. |
| `physics.field_set` | edit | Create, update or remove a `uniform`, `point`, `vortex`, `turbulence` or `drag` force field. |
| `physics.simulate` | query | Simulate `frames` (up to 100,000) at `fps` (default 60) with `substeps` (1–32), `gravity` (default `[0,0,-9.81]`), `seed` (default 0), optional `ids` filter and optional `contacts` flag. Returns sorted body states and optional final-frame contacts. |
| `physics.raycast` | query | Cast a ray from `origin` along `direction` up to `max_distance` with optional `mask`, `exclude` and `sensors`. |
| `physics.shapecast` | query | Sweep a non-trimesh `shape` (at `rotation`) from `from` to `to` with optional `mask`, `exclude` and `sensors`. |
| `physics.overlap` | query | Return sorted IDs of bodies overlapping a non-trimesh `shape` at `position` and `rotation`. |

```sh
formora ops run physics.body_set --project wall.formora --input '{"entity":"ball","kind":"dynamic","density":1000}'
formora ops run physics.collider_set --project wall.formora --input '{"entity":"ball","shape":{"type":"sphere","radius":0.5},"friction":0.5,"restitution":0.8}'
formora ops run physics.joint_set --project wall.formora --input '{"id":"h1","type":"hinge","a":"frame","b":"door","axis":[0,0,1],"limits_degrees":[0,90]}'
formora ops run physics.field_set --project wall.formora --input '{"id":"wind","type":"uniform","force":[3,0,0]}'
formora physics simulate --project wall.formora --frames 120 --ids ball --seed 1
formora ops run physics.raycast --project wall.formora --input '{"origin":[0,0,5],"direction":[0,0,-1],"max_distance":100}'
formora ops run physics.shapecast --project wall.formora --input '{"shape":{"type":"sphere","radius":0.2},"from":[0,0,5],"to":[0,0,-5]}'
formora ops run physics.overlap --project wall.formora --input '{"shape":{"type":"box","half_extents":[1,1,1]},"position":[0,0,0]}'
```

## Errors

An error has a code, a message and a path: a JSON Pointer to the field, for example `/bodies/0/colliders/0/shape/radius` in `World::new`,
`/colliders/0/shape/radius` in `add_body` and `/position` in `teleport`. Indices are those of the input lists.

| Code | When |
|---|---|
| `physics.invalid_value` | A number is not finite, too large or out of its range; a rotation is not a unit quaternion; an ID is empty or too long |
| `physics.limit_exceeded` | A count or a size is over its limit |
| `physics.dynamic_trimesh` | A dynamic body has a trimesh |
| `physics.body_exists` | A body with this ID exists |
| `physics.body_not_found` | No body has this ID |
| `physics.entity_not_found` | No scene entity has this ID |
| `physics.joint_invalid` | A joint names an unknown body or the same body twice, has no dynamic body, or its ID exists |
| `physics.joint_not_found` | No joint has this ID |
| `physics.field_not_found` | No field has this ID |
| `physics.wrong_kind` | The change does not apply to a body of this kind |
| `physics.snapshot_invalid` | A snapshot is damaged or too large, or the state of the world is damaged |
| `physics.snapshot_unsupported` | A snapshot has another version |

## Speed

Measured with `cargo test --release -p formora-physics --test measure -- --ignored --nocapture` on an Apple silicon
Mac, one thread. They are not promises.

| Case | Time |
|---|---|
| One step, 250 / 500 / 1,000 / 2,000 / 4,000 awake boxes in piles of ten | 1.4 / 2.9 / 6.0 / 13 / 27 ms |
| One step, 9,999 sleeping bodies | under 0.01 ms |
| 100 additions and removals, among 100 or among 9,999 bodies | 0.3 to 0.4 ms |
| 10,000 raycasts against a trimesh of 100,352 triangles | 7.3 ms |

A budget of 4 ms for each step ends at about 650 awake boxes in piles.
One fast body with `ccd` costs time in proportion to all colliders of the world, because the library builds a
structure of them in each step: about 1.6 ms with 10,000 bodies.

## Not there

Character controllers and ragdolls ([#167](https://github.com/chrischeng-c4/formora/issues/167)), vehicles, joint motors,
breaking joints, multibody (reduced coordinate) joints, cloth, particles, fluids, fracture, caches in a project (#172),
network synchronization, more than one thread and the GPU.
