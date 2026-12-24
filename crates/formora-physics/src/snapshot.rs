//! The binary form of a world. See the table in `docs/physics.md`.
use crate::broad::{self, key};
use crate::check::error;
use crate::tree::Tree;
use crate::world::State;
use crate::{Code, Error, MAX_SNAPSHOT_BYTES, Result, World};
use serde::Deserialize;
use sha2::{Digest, Sha256};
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

/// The state of the payload, if it agrees with itself where this crate relies on it.
fn decode(payload: &[u8]) -> Option<State> {
    let mut decoder = rmp_serde::Deserializer::from_read_ref(payload);
    decoder.set_max_depth(MAX_DEPTH);
    let mut state = State::deserialize(&mut decoder).ok()?;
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
