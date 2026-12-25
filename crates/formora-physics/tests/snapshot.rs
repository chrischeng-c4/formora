//! `docs/physics.md`: snapshot, restore and determinism.
mod common;
use common::*;
use formora_physics::*;
use rmpv::Value;
use sha2::{Digest, Sha256};
use std::process::{Command, Stdio};

/// A world with contacts, sleeping bodies, a joint, a sensor and a field that changes over time.
fn busy() -> WorldDesc {
    let mut zone = body(
        "zone",
        BodyKind::Static,
        [0.0, 0.0, 1.0],
        cuboid(3.0, 3.0, 0.5),
    );
    zone.colliders[0].sensor = true;
    let mut sleeper = crate_at("sleeper", [8.0, 0.0, 0.5]);
    sleeper.asleep = true;
    let mut bodies = vec![floor(), zone, sleeper];
    for i in 0..8 {
        let position = [
            f64::from(i % 2) * 0.7,
            f64::from(i % 3) * 0.1,
            1.0 + f64::from(i),
        ];
        bodies.push(crate_at(&format!("box{i}"), position));
    }
    WorldDesc {
        bodies,
        joints: vec![Joint {
            id: "link".into(),
            a: "box0".into(),
            b: "box7".into(),
            anchor: None,
            kind: JointKind::Point,
        }],
        fields: vec![Field {
            id: "wind".into(),
            kind: FieldKind::Turbulence {
                strength: 500.0,
                size: 2.0,
                period: 0.5,
            },
        }],
        ..Default::default()
    }
}

#[test]
fn the_order_of_the_description_does_not_matter() {
    let mut reversed = busy();
    reversed.bodies.reverse();
    let mut first = World::new(&busy()).unwrap();
    let mut second = World::new(&reversed).unwrap();
    assert_eq!(run(&mut first, 90), run(&mut second, 90));
    assert_eq!(bits(&first), bits(&second));
}

#[test]
fn a_restored_world_continues_bit_for_bit() {
    let mut original = World::new(&busy()).unwrap();
    run(&mut original, 45);
    let saved = original.snapshot().unwrap();
    let mut copy = World::restore(&saved).unwrap();
    assert_eq!(bits(&copy), bits(&original));
    assert_eq!(copy.contacts(), original.contacts());
    for step in 0..120 {
        if step == 30 {
            for world in [&mut original, &mut copy] {
                world.remove_body("box3").unwrap();
                world.add_body(&crate_at("late", [0.0, 0.0, 6.0])).unwrap();
                world
                    .apply_impulse("box1", [500.0, 0.0, 500.0], None)
                    .unwrap();
            }
        }
        assert_eq!(copy.step().unwrap(), original.step().unwrap(), "{step}");
        assert_eq!(bits(&copy), bits(&original), "{step}");
    }
}

fn saved() -> Vec<u8> {
    let mut world = World::new(&busy()).unwrap();
    run(&mut world, 30);
    world.snapshot().unwrap()
}

fn code(bytes: &[u8]) -> Code {
    World::restore(bytes).unwrap_err().code
}

/// Makes the length and the hash of a changed snapshot right again.
fn seal(bytes: &mut [u8]) {
    let length = (bytes.len() - 48) as u64;
    bytes[8..16].copy_from_slice(&length.to_le_bytes());
    let hash = Sha256::digest(&bytes[48..]);
    bytes[16..48].copy_from_slice(&hash);
}

#[test]
fn the_header_is_as_documented() {
    let bytes = saved();
    assert_eq!(&bytes[..4], b"FPHY");
    assert_eq!(bytes[4..8], 1u32.to_le_bytes());
    let mut sealed = bytes.clone();
    seal(&mut sealed);
    assert_eq!(sealed, bytes);
}

#[test]
fn a_damaged_snapshot_is_refused() {
    let bytes = saved();
    for length in [0, 3, 4, 8, 47, 48, bytes.len() / 2, bytes.len() - 1] {
        assert_eq!(code(&bytes[..length]), Code::SnapshotInvalid, "{length}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(code(&longer), Code::SnapshotInvalid);
    let mut other = bytes.clone();
    other[0] = b'X';
    assert_eq!(code(&other), Code::SnapshotInvalid);
    let mut newer = bytes.clone();
    newer[4] = 2;
    assert_eq!(code(&newer), Code::SnapshotUnsupported);
    let mut huge = bytes.clone();
    huge[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(code(&huge), Code::SnapshotInvalid);
    for i in 0..200 {
        let at = 8 + i * (bytes.len() - 8) / 200;
        let mut flipped = bytes.clone();
        flipped[at] ^= 0x10;
        assert_eq!(code(&flipped), Code::SnapshotInvalid, "{at}");
    }
}

/// The snapshot with its payload changed and sealed again.
fn altered(bytes: &[u8], change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut payload = rmpv::decode::read_value(&mut &bytes[48..]).unwrap();
    change(&mut payload);
    let mut altered = bytes[..48].to_vec();
    rmpv::encode::write_value(&mut altered, &payload).unwrap();
    seal(&mut altered);
    altered
}

fn list(value: &mut Value) -> &mut Vec<Value> {
    match value {
        Value::Array(items) => items,
        other => panic!("{other} is not a list"),
    }
}

/// The parts of the payload: fields of the state in their order.
const SETTINGS: usize = 0;
const BODIES: usize = 2;
const COLLIDERS: usize = 3;
const RECORDS: usize = 8;

/// The slots of the arena of bodies or colliders: the first list of the arena, which is the
/// first field of the set.
fn slots(payload: &mut Value, part: usize) -> &mut Vec<Value> {
    let set = list(&mut list(payload)[part]);
    let arena = list(&mut set[0]);
    list(&mut arena[0])
}

#[test]
fn a_small_snapshot_cannot_claim_many_slots() {
    let free = Value::Map(vec![("Free".into(), Value::Array(vec![Value::Nil]))]);
    let bytes = saved();
    assert_eq!(altered(&bytes, |_| {}), bytes);
    for (part, count) in [(BODIES, 200_000), (COLLIDERS, 300_000)] {
        let padded = altered(&bytes, |payload| {
            slots(payload, part).extend(vec![free.clone(); count]);
        });
        assert!(padded.len() < 4 << 20);
        assert_eq!(code(&padded), Code::SnapshotInvalid, "{part}");
    }
    // Neither may a set be written by the names of its fields, which the decoder also takes.
    let named = altered(&bytes, |payload| {
        let set = &mut list(payload)[BODIES];
        let mut fields = list(set).clone();
        list(&mut list(&mut fields[0])[0]).extend(vec![free.clone(); 200_000]);
        let names = ["bodies", "modified_bodies"].map(Value::from);
        *set = Value::Map(names.into_iter().zip(fields).collect());
    });
    assert_eq!(code(&named), Code::SnapshotInvalid);
}

#[test]
fn a_list_of_edges_without_an_end_is_refused() {
    let bytes = saved();
    // The graphs of the joints, the contacts and the sensors.
    for (part, graph) in [(4, 2), (6, 0), (6, 1)] {
        let looped = altered(&bytes, |payload| {
            let set = list(&mut list(payload)[part]);
            let edges = list(&mut list(&mut list(&mut set[graph])[0])[1]);
            // The first edge follows itself, out and in.
            list(&mut edges[0])[1] = Value::Array(vec![0.into(), 0.into()]);
        });
        // A step of such a world would not return.
        assert_eq!(code(&looped), Code::SnapshotInvalid, "{part} {graph}");
    }
}

#[test]
fn a_world_that_had_many_bodies_is_restored() {
    let mut world = world(vec![floor()]);
    for i in 0..5000 {
        let body = body(
            &format!("s{i}"),
            BodyKind::Static,
            [f64::from(i) * 3.0, 0.0, 5.0],
            sphere(0.5),
        );
        world.add_body(&body).unwrap();
    }
    for i in 0..5000 {
        world.remove_body(&format!("s{i}")).unwrap();
    }
    World::restore(&world.snapshot().unwrap()).unwrap();
}

#[test]
fn the_settings_of_a_payload_are_checked() {
    let bytes = saved();
    let nan = altered(&bytes, |payload| {
        let settings = list(&mut list(payload)[SETTINGS]);
        list(&mut settings[0])[2] = Value::F64(f64::NAN);
    });
    assert_eq!(code(&nan), Code::SnapshotInvalid);
    let endless = altered(&bytes, |payload| {
        list(&mut list(payload)[SETTINGS])[2] = u32::MAX.into();
    });
    assert_eq!(code(&endless), Code::SnapshotInvalid);
}

/// Replaces the vertex 2 of each triangle `[0, 1, 2]` with one that does not exist.
fn break_triangles(value: &mut Value) {
    let triangle: Vec<Value> = [0, 1, 2].map(Value::from).to_vec();
    match value {
        Value::Array(items) if *items == triangle => items[2] = 60_000.into(),
        Value::Array(items) => items.iter_mut().for_each(break_triangles),
        Value::Map(entries) => entries.iter_mut().for_each(|(_, v)| break_triangles(v)),
        _ => {}
    }
}

#[test]
fn a_query_of_a_broken_mesh_fails_and_does_not_panic() {
    let sheet = Shape::Trimesh {
        vertices: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
        triangles: vec![[0, 1, 2]],
    };
    let bytes = world(vec![body("sheet", BodyKind::Static, [0.0; 3], sheet)])
        .snapshot()
        .unwrap();
    let broken = altered(&bytes, break_triangles);
    assert_ne!(broken, bytes);
    let world = World::restore(&broken).unwrap();
    let all = Filter::default();
    let (above, below) = ([0.0, 0.0, 2.0], [0.0, 0.0, -2.0]);
    let down = [0.0, 0.0, -1.0];
    let ball = sphere(0.5);
    let codes = [
        world.raycast(above, down, 5.0, &all).map(drop),
        world.raycast_all(above, down, 5.0, &all).map(drop),
        world
            .shapecast(&ball, UPRIGHT, above, below, &all)
            .map(drop),
        world.overlap(&ball, [0.0; 3], UPRIGHT, &all).map(drop),
        world.closest_point(above, 5.0, &all).map(drop),
    ]
    .map(|result| result.unwrap_err().code);
    assert_eq!(codes, [Code::SnapshotInvalid; 5]);
}

#[test]
fn two_records_of_one_body_do_not_panic() {
    let bytes = world(vec![
        ball("a", [0.0; 3], 0.5),
        ball("b", [3.0, 0.0, 0.0], 0.5),
    ])
    .snapshot()
    .unwrap();
    let twice = altered(&bytes, |payload| {
        let Value::Map(records) = &mut list(payload)[RECORDS] else {
            panic!("the records are a map");
        };
        records[1].1 = records[0].1.clone();
    });
    if let Ok(mut world) = World::restore(&twice) {
        exercise(&mut world);
        let _ = world.remove_body("a");
        let _ = world.state("b");
        let _ = world.states().count();
        exercise(&mut world);
    }
}

/// Every call that a restored world can get.
fn exercise(world: &mut World) {
    let all = Filter::default();
    let ball = sphere(0.5);
    let (zero, above) = ([0.0; 3], [0.0, 0.0, 9.0]);
    let _ = world.raycast(above, [0.0, 0.0, -1.0], 20.0, &all);
    let _ = world.raycast_all(above, [0.0, 0.0, -1.0], 20.0, &all);
    let _ = world.shapecast(&ball, UPRIGHT, above, zero, &all);
    let _ = world.overlap(&ball, zero, UPRIGHT, &all);
    let _ = world.closest_point(above, 20.0, &all);
    let _ = world.state("box0");
    let _ = world.states().count();
    let _ = world.contacts();
    let _ = world.teleport("box0", above, UPRIGHT);
    let _ = world.set_velocity("box1", zero, zero);
    let _ = world.apply_impulse("box2", above, Some(zero));
    let _ = world.set_enabled("box3", false);
    let _ = world.set_enabled("box3", true);
    let _ = world.remove_joint("link");
    let _ = world.add_joint(&Joint {
        id: "other".into(),
        a: "box4".into(),
        b: "box5".into(),
        anchor: None,
        kind: JointKind::Fixed,
    });
    let _ = world.remove_body("box6");
    let _ = world.add_body(&crate_at("late", zero));
    let _ = world.remove_field("wind");
    let _ = world.step();
    let _ = world.snapshot();
}

#[test]
fn a_forged_payload_never_panics() {
    let bytes = saved();
    let mut forged = vec![bytes[..48].to_vec()];
    seal(&mut forged[0]);
    for i in 0..100 {
        let at = 48 + i * (bytes.len() - 56) / 100;
        let mut damaged = bytes.clone();
        // A length or an index that is far too large.
        damaged[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        seal(&mut damaged);
        forged.push(damaged);
    }
    // And a few single bytes, at places and of values that are the same in each run.
    let mut random = 1u64;
    let mut next = |below: usize| {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        (random >> 33) as usize % below
    };
    for _ in 0..1500 {
        let mut damaged = bytes.clone();
        for _ in 0..1 + next(4) {
            let at = 48 + next(bytes.len() - 48);
            damaged[at] = next(256) as u8;
        }
        seal(&mut damaged);
        forged.push(damaged);
    }
    for bytes in forged {
        if let Ok(mut world) = World::restore(&bytes) {
            exercise(&mut world);
        }
    }
}

/// 200 boxes that fall in a column of layers. The offsets come from the seed.
fn pile(seed: u64) -> World {
    let mut bodies = vec![floor()];
    let mut random = seed;
    for i in 0..200u32 {
        let mut offset = || {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            (random >> 56) as f64 / 2560.0
        };
        let position = [
            f64::from(i % 5) * 0.6 + offset(),
            f64::from(i / 5 % 5) * 0.6 + offset(),
            0.3 + f64::from(i / 25) * 0.6,
        ];
        let shape = cuboid(0.25, 0.25, 0.25);
        bodies.push(body(
            &format!("box{i:03}"),
            BodyKind::Dynamic,
            position,
            shape,
        ));
    }
    let mut desc = WorldDesc {
        bodies,
        ..Default::default()
    };
    desc.settings.seed = seed;
    World::new(&desc).unwrap()
}

const CHILD: &str = "FORMORA_PHYSICS_CHILD";
const MARK: &str = "state-hash:";

fn pile_hash() -> String {
    let mut world = pile(7);
    run(&mut world, 300);
    format!("{:x}", Sha256::digest(format!("{:?}", bits(&world))))
}

#[test]
fn two_processes_compute_the_same_bits() {
    if std::env::var_os(CHILD).is_some() {
        println!("{MARK}{}", pile_hash());
        return;
    }
    let child = || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "two_processes_compute_the_same_bits",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let hashes = [child(), child()].map(|child| {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        let start = text.find(MARK).expect("the child prints its hash") + MARK.len();
        text[start..start + 64].to_owned()
    });
    assert_eq!(hashes[0], hashes[1]);
}
