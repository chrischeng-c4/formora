//! `docs/physics.md`: snapshot, restore and determinism.
mod common;
use common::*;
use formora_physics::*;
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
    for bytes in forged {
        if let Ok(mut world) = World::restore(&bytes) {
            let _ = world.step();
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
    let hash = Sha256::digest(format!("{:?}", bits(&world)));
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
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
