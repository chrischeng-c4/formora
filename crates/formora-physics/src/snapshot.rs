//! The binary form of a world. See the table in `docs/physics.md`.
use crate::broad::{self, key};
use crate::check::{self, error};
use crate::tree::Tree;
use crate::world::State;
use crate::{Code, Error, MAX_SNAPSHOT_BYTES, Result, World};
use crate::{MAX_BODIES, MAX_STATIC_BODIES, MAX_WORLD_COLLIDERS};
use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};

const MAGIC: &[u8; 4] = b"FPHY";
const VERSION: u32 = 1;
const HEADER: usize = 48;
/// How deep the decoder follows nested values. The state of the library is far flatter, and a
/// forged payload must not exhaust the stack.
const MAX_DEPTH: usize = 64;

fn invalid(message: &str) -> Error {
    error(Code::SnapshotInvalid, "", message)
}

/// A part of the payload. `way` leads to it: the place of an element in each list on the way
/// down. Each of these has to be a list, although the decoder of the state also takes a
/// structure that is written with the names of its fields.
struct Part<'a, T> {
    way: &'a [usize],
    of: PhantomData<T>,
}

impl<'de, T: Deserialize<'de>> DeserializeSeed<'de> for Part<'_, T> {
    type Value = Option<T>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        decoder: D,
    ) -> std::result::Result<Option<T>, D::Error> {
        if self.way.is_empty() {
            T::deserialize(decoder).map(Some)
        } else {
            decoder.deserialize_seq(self)
        }
    }
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for Part<'_, T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a list")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> std::result::Result<Option<T>, A::Error> {
        let mut found = None;
        let mut place = 0;
        loop {
            if self.way.first() == Some(&place) {
                let next = Part {
                    way: &self.way[1..],
                    of: PhantomData,
                };
                match list.next_element_seed(next)? {
                    Some(part) => found = part,
                    None => return Ok(found),
                }
            } else if list.next_element::<IgnoredAny>()?.is_none() {
                return Ok(found);
            }
            place += 1;
        }
    }
}

fn part<'de, T: Deserialize<'de>>(payload: &'de [u8], way: &[usize]) -> Option<T> {
    let mut decoder = rmp_serde::Deserializer::from_read_ref(payload);
    decoder.set_max_depth(MAX_DEPTH);
    let of = PhantomData;
    Part { way, of }.deserialize(&mut decoder).ok()?
}

/// The links of a graph of the library: of each node the first edge out and in, and of each
/// edge the next ones and its two nodes.
#[derive(Deserialize)]
struct Links(
    Vec<(IgnoredAny, [u32; 2])>,
    Vec<(IgnoredAny, [u32; 2], [u32; 2])>,
);

impl Links {
    /// Whether each list of edges ends. The library walks them until they do.
    fn end(&self) -> bool {
        let Links(nodes, edges) = self;
        [0, 1].into_iter().all(|way| {
            let mut seen = vec![false; edges.len()];
            nodes.iter().enumerate().all(|(node, (_, first))| {
                let mut next = first[way] as usize;
                while let Some((_, after, ends)) = edges.get(next) {
                    let again = std::mem::replace(&mut seen[next], true);
                    if again || ends[way] as usize != node {
                        return false;
                    }
                    next = after[way] as usize;
                }
                true
            })
        })
    }
}

/// What has to be seen before the state is decoded and used.
fn sound(payload: &[u8]) -> bool {
    // A free slot of an arena is a few bytes in the payload and up to a kilobyte in memory,
    // so there may be no more than a world can have. An arena doubles when it grows.
    let slots = |set, most: usize| {
        part::<Vec<IgnoredAny>>(payload, &[set, 0, 0])
            .is_some_and(|slots| slots.len() <= most.next_power_of_two())
    };
    let graph = |way: [usize; 3]| part::<Links>(payload, &way).is_some_and(|g| g.end());
    slots(2, MAX_BODIES + MAX_STATIC_BODIES)
        && slots(3, MAX_WORLD_COLLIDERS)
        // The graphs of the joints, the contacts and the sensors.
        && graph([4, 2, 0])
        && graph([6, 0, 0])
        && graph([6, 1, 0])
}

/// The state of the payload, if it agrees with itself where this crate relies on it.
fn decode(payload: &[u8]) -> Option<State> {
    if !sound(payload) {
        return None;
    }
    let mut decoder = rmp_serde::Deserializer::from_read_ref(payload);
    decoder.set_max_depth(MAX_DEPTH);
    let mut state = State::deserialize(&mut decoder).ok()?;
    check::settings(&state.settings).ok()?;
    let mut tree = Tree::default();
    for record in state.records.values() {
        let body = state.bodies.get(record.handle)?;
        for &handle in &record.colliders {
            state.colliders.get(handle)?;
            let aabb = broad::bounds(&state.colliders, handle, broad::prediction_distance());
            if let Some(aabb) = aabb.filter(|_| body.is_enabled()) {
                tree.set(key(handle), aabb);
            }
        }
    }
    for joint in state.joint_records.values() {
        state.joints.get(joint.handle)?;
    }
    state.broad.tree = tree;
    Some(state)
}

impl World {
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        self.check_whole()?;
        let mut bytes = vec![0; HEADER];
        rmp_serde::encode::write(&mut bytes, &self.state)
            .map_err(|e| invalid(&format!("the world cannot be encoded: {e}")))?;
        let length = bytes.len() - HEADER;
        if length > MAX_SNAPSHOT_BYTES {
            let message = "the snapshot would be larger than 256 MiB";
            return Err(error(Code::LimitExceeded, "", message));
        }
        let hash = Sha256::digest(&bytes[HEADER..]);
        bytes[..4].copy_from_slice(MAGIC);
        bytes[4..8].copy_from_slice(&VERSION.to_le_bytes());
        bytes[8..16].copy_from_slice(&(length as u64).to_le_bytes());
        bytes[16..HEADER].copy_from_slice(&hash);
        Ok(bytes)
    }

    pub fn restore(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER || bytes.len() - HEADER > MAX_SNAPSHOT_BYTES {
            return Err(invalid("the size is not that of a snapshot"));
        }
        let (header, payload) = bytes.split_at(HEADER);
        if &header[..4] != MAGIC {
            return Err(invalid("this is not a physics snapshot"));
        }
        if header[4..8] != VERSION.to_le_bytes() {
            let message = "the snapshot has another version; take it again with this build";
            return Err(error(Code::SnapshotUnsupported, "", message));
        }
        if header[8..16] != (payload.len() as u64).to_le_bytes() {
            return Err(invalid(
                "the snapshot is cut off or has bytes after its end",
            ));
        }
        if header[16..] != Sha256::digest(payload)[..] {
            return Err(invalid("the snapshot is damaged"));
        }
        catch_unwind(AssertUnwindSafe(|| decode(payload)))
            .ok()
            .flatten()
            .map(World::from_state)
            .ok_or_else(|| invalid("the payload does not describe a world"))
    }
}
