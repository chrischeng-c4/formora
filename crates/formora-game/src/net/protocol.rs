//! Wire protocol `FMNP` v1: fixed 24-byte header, IEEE CRC-32, fragmentation (`<= 1200` bytes),
//! bounded reassembly, and zero-panic validation of untrusted datagrams.
use crate::net::NetInputEvent;
use formora_core::game::{GameValue, MAX_UDP_PAYLOAD_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 4-byte ASCII protocol magic: `"FMNP"`.
pub const MAGIC: [u8; 4] = *b"FMNP";
/// Fixed wire header size in bytes.
pub const HEADER_LEN: usize = 24;
/// Maximum payload bytes in one UDP fragment (`1200 - 24 = 1176`).
pub const MAX_FRAGMENT_PAYLOAD: usize = MAX_UDP_PAYLOAD_BYTES - HEADER_LEN;
/// Maximum number of fragments allowed for a single reassembled message.
pub const MAX_SNAPSHOT_FRAGMENTS: u16 = 256;
/// Maximum reassembled message size in bytes.
pub const MAX_REASSEMBLED_BYTES: usize = MAX_FRAGMENT_PAYLOAD * (MAX_SNAPSHOT_FRAGMENTS as usize);
/// Maximum concurrent in-flight fragmented messages tracked per peer.
pub const MAX_REASSEMBLY_PENDING: usize = 16;
/// Sentinel `client_id` sent in `Hello` before the server assigns an ID.
pub const UNASSIGNED_CLIENT_ID: u8 = 255;

/// Wire message kinds encoded in byte 8 of the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketKind {
    Hello = 1,
    Welcome = 2,
    Reject = 3,
    Input = 4,
    SnapshotFrag = 5,
    SnapshotAck = 6,
    FinalAck = 7,
    Disconnect = 8,
    Ping = 9,
}

impl PacketKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Hello),
            2 => Some(Self::Welcome),
            3 => Some(Self::Reject),
            4 => Some(Self::Input),
            5 => Some(Self::SnapshotFrag),
            6 => Some(Self::SnapshotAck),
            7 => Some(Self::FinalAck),
            8 => Some(Self::Disconnect),
            9 => Some(Self::Ping),
            _ => None,
        }
    }
}

/// Reason an incoming untrusted datagram was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    TooShort,
    TooLarge,
    BadMagic,
    UnknownKind,
    BadFragmentHeader,
    LengthMismatch,
    BadChecksum,
    ReassemblyOverflow,
    DuplicateFragment,
    BadPayload,
    UnknownClient,
    VersionMismatch,
    StaleOrDuplicate,
    UnauthorizedAction,
}

/// Parsed 24-byte `FMNP` datagram header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatagramHeader {
    pub protocol_version: u32,
    pub kind: PacketKind,
    pub frag_index: u16,
    pub frag_count: u16,
    pub msg_id: u32,
    pub payload_len: u16,
    pub client_id: u8,
}

/// Computes standard IEEE 802.3 CRC-32 (polynomial `0xEDB8_8320`, reversed).
pub fn crc32_ieee(a: &[u8], b: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in a.iter().chain(b.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Encodes one header + payload fragment into a datagram of length `<= MAX_UDP_PAYLOAD_BYTES`.
pub fn encode_datagram(
    protocol_version: u32,
    kind: PacketKind,
    frag_index: u16,
    frag_count: u16,
    msg_id: u32,
    client_id: u8,
    payload: &[u8],
) -> Result<Vec<u8>, DropReason> {
    if payload.len() > MAX_FRAGMENT_PAYLOAD {
        return Err(DropReason::TooLarge);
    }
    if frag_count == 0 || frag_count > MAX_SNAPSHOT_FRAGMENTS || frag_index >= frag_count {
        return Err(DropReason::BadFragmentHeader);
    }
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&protocol_version.to_le_bytes());
    out.push(kind as u8);
    out.extend_from_slice(&frag_index.to_le_bytes());
    out.extend_from_slice(&frag_count.to_le_bytes());
    out.extend_from_slice(&msg_id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.push(client_id);
    let crc = crc32_ieee(&out[..20], payload);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Validates and decodes one raw datagram without panicking or allocating.
pub fn decode_datagram(raw: &[u8]) -> Result<(DatagramHeader, &[u8]), DropReason> {
    if raw.len() < HEADER_LEN {
        return Err(DropReason::TooShort);
    }
    if raw.len() > MAX_UDP_PAYLOAD_BYTES {
        return Err(DropReason::TooLarge);
    }
    let magic = &raw[0..4];
    if magic != MAGIC {
        return Err(DropReason::BadMagic);
    }
    let protocol_version = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let kind = PacketKind::from_byte(raw[8]).ok_or(DropReason::UnknownKind)?;
    let frag_index = u16::from_le_bytes([raw[9], raw[10]]);
    let frag_count = u16::from_le_bytes([raw[11], raw[12]]);
    if frag_count == 0 || frag_count > MAX_SNAPSHOT_FRAGMENTS || frag_index >= frag_count {
        return Err(DropReason::BadFragmentHeader);
    }
    let msg_id = u32::from_le_bytes([raw[13], raw[14], raw[15], raw[16]]);
    let payload_len = u16::from_le_bytes([raw[17], raw[18]]);
    let client_id = raw[19];
    let expected_crc = u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]);

    let body = &raw[HEADER_LEN..];
    if usize::from(payload_len) != body.len() {
        return Err(DropReason::LengthMismatch);
    }
    let actual_crc = crc32_ieee(&raw[..20], body);
    if actual_crc != expected_crc {
        return Err(DropReason::BadChecksum);
    }
    Ok((
        DatagramHeader {
            protocol_version,
            kind,
            frag_index,
            frag_count,
            msg_id,
            payload_len,
            client_id,
        },
        body,
    ))
}

/// Splits an encoded payload into one or more UDP datagrams, each `<= MAX_UDP_PAYLOAD_BYTES`.
pub fn fragment_message(
    protocol_version: u32,
    kind: PacketKind,
    msg_id: u32,
    client_id: u8,
    payload: &[u8],
) -> Result<Vec<Vec<u8>>, DropReason> {
    if payload.len() > MAX_REASSEMBLED_BYTES {
        return Err(DropReason::ReassemblyOverflow);
    }
    if payload.is_empty() {
        return Ok(vec![encode_datagram(
            protocol_version,
            kind,
            0,
            1,
            msg_id,
            client_id,
            &[],
        )?]);
    }
    let chunks: Vec<&[u8]> = payload.chunks(MAX_FRAGMENT_PAYLOAD).collect();
    if chunks.len() > usize::from(MAX_SNAPSHOT_FRAGMENTS) {
        return Err(DropReason::ReassemblyOverflow);
    }
    let frag_count = chunks.len() as u16;
    let mut out = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.iter().enumerate() {
        out.push(encode_datagram(
            protocol_version,
            kind,
            idx as u16,
            frag_count,
            msg_id,
            client_id,
            chunk,
        )?);
    }
    Ok(out)
}

#[derive(Debug)]
struct PendingMessage {
    frag_count: u16,
    total_bytes: usize,
    fragments: BTreeMap<u16, Vec<u8>>,
}

/// Bounded deterministic fragment reassembler (never allocates past `MAX_REASSEMBLED_BYTES`).
#[derive(Debug, Default)]
pub struct FragmentReassembler {
    pending: BTreeMap<u32, PendingMessage>,
}

impl FragmentReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one validated fragment. Returns `Ok(Some(bytes))` when all fragments arrive,
    /// `Ok(None)` when still waiting for more fragments, or `Err(DropReason)` on bad/duplicate input.
    pub fn push(
        &mut self,
        header: &DatagramHeader,
        body: &[u8],
    ) -> Result<Option<Vec<u8>>, DropReason> {
        if header.frag_count == 1 && header.frag_index == 0 {
            if body.len() > MAX_REASSEMBLED_BYTES {
                return Err(DropReason::ReassemblyOverflow);
            }
            return Ok(Some(body.to_vec()));
        }
        if !self.pending.contains_key(&header.msg_id)
            && self.pending.len() >= MAX_REASSEMBLY_PENDING
        {
            // Evict the oldest message ID to stay strictly bounded.
            if let Some(oldest) = self.pending.keys().next().copied() {
                self.pending.remove(&oldest);
            }
        }
        let entry = self
            .pending
            .entry(header.msg_id)
            .or_insert_with(|| PendingMessage {
                frag_count: header.frag_count,
                total_bytes: 0,
                fragments: BTreeMap::new(),
            });
        if entry.frag_count != header.frag_count {
            self.pending.remove(&header.msg_id);
            return Err(DropReason::BadFragmentHeader);
        }
        if entry.fragments.contains_key(&header.frag_index) {
            return Err(DropReason::DuplicateFragment);
        }
        let next_total = entry
            .total_bytes
            .checked_add(body.len())
            .ok_or(DropReason::ReassemblyOverflow)?;
        if next_total > MAX_REASSEMBLED_BYTES {
            self.pending.remove(&header.msg_id);
            return Err(DropReason::ReassemblyOverflow);
        }
        entry.total_bytes = next_total;
        entry.fragments.insert(header.frag_index, body.to_vec());

        if entry.fragments.len() == usize::from(entry.frag_count) {
            let done = self.pending.remove(&header.msg_id);
            let mut full = Vec::with_capacity(next_total);
            if let Some(msg) = done {
                for idx in 0..msg.frag_count {
                    if let Some(chunk) = msg.fragments.get(&idx) {
                        full.extend_from_slice(chunk);
                    } else {
                        return Err(DropReason::BadFragmentHeader);
                    }
                }
            }
            return Ok(Some(full));
        }
        Ok(None)
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

// ---- Wire JSON Payloads ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloPayload {
    pub project_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WelcomePayload {
    pub client_id: u8,
    pub tick_rate: u32,
    pub snapshot_rate: u32,
    pub interpolation_ms: u32,
    pub max_input_speed: f64,
    pub ticks: u64,
    pub owned_entity: Option<String>,
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectPayload {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientInputPayload {
    pub seq: u32,
    pub tick: u64,
    pub events: Vec<NetInputEvent>,
}

/// Sparse per-entity delta inside a snapshot packet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_velocity: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angular_velocity: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, GameValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_variables: Vec<String>,
}

impl EntityDelta {
    pub fn is_empty(&self) -> bool {
        self.position.is_none()
            && self.rotation.is_none()
            && self.linear_velocity.is_none()
            && self.angular_velocity.is_none()
            && self.variables.is_empty()
            && self.removed_variables.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPayload {
    pub tick: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tick: Option<u64>,
    #[serde(default)]
    pub is_final: bool,
    #[serde(default)]
    pub ack_input_seq: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entities: BTreeMap<String, EntityDelta>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, GameValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_variables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotAckPayload {
    pub tick: u64,
    pub ack_seq: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalAckPayload {
    pub tick: u64,
    pub state_sha256: String,
}

/// Encodes a JSON payload into bytes, rejecting payloads exceeding `MAX_REASSEMBLED_BYTES`.
pub fn encode_payload<T: Serialize>(value: &T) -> Result<Vec<u8>, DropReason> {
    let bytes = serde_json::to_vec(value).map_err(|_| DropReason::BadPayload)?;
    if bytes.len() > MAX_REASSEMBLED_BYTES {
        return Err(DropReason::ReassemblyOverflow);
    }
    Ok(bytes)
}

/// Decodes a bounded JSON payload without panicking.
pub fn decode_payload<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, DropReason> {
    if bytes.len() > MAX_REASSEMBLED_BYTES {
        return Err(DropReason::ReassemblyOverflow);
    }
    serde_json::from_slice(bytes).map_err(|_| DropReason::BadPayload)
}
