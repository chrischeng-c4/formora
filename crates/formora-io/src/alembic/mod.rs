//! Pure safe Rust Ogawa Alembic (`.abc`) reader and writer.
//! Clean-room implementation from public Ogawa format notes and black-box fixture outputs.
//! See `docs/fbx-alembic.md`.
use crate::{
    MAX_FILE_BYTES, MAX_NODE_DEPTH, ensure_writable, norm_f64, read_file_bounded, sanitize_id,
    unique_id, write_bytes, y_up_to_z_up_vec3, z_up_to_y_up_vec3,
};
use formora_core::error::{Code, Error};
use formora_core::geom_cache::{
    GeometryCacheDoc, GeometryCacheFrameHandle, MAX_CACHE_FRAMES, MAX_CACHE_VERTICES,
};
use formora_core::mesh::topology::{AssetRest, AttributeType, Domain, Mesh, Value as Attr};
use formora_core::mesh::{MeshHandle, UvLayout};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, RegistrationError, Registry, Result as OpResult,
    Warning,
};
use formora_core::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const OGAWA_PREFIX: &[u8; 5] = b"Ogawa";
const OGAWA_VERSION: &[u8; 2] = &[0x00, 0x01];
const HDF5_MAGIC: &[u8; 8] = b"\x89HDF\r\n\x1a\n";
const DATA_FLAG: u64 = 1u64 << 63;
const OFFSET_MASK: u64 = !DATA_FLAG;
const MAX_OGAWA_OBJECTS: usize = 100_000;

fn parse_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::AlembicParseError, path, msg)
}

fn unsup_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::AlembicUnsupportedFormat, path, msg)
        .hint("export as Ogawa Alembic (HDF5 is not supported)")
}

fn limit_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::LimitExceeded, path, msg)
}

fn ignored_warn(target: &str, msg: impl Into<String>) -> Warning {
    Warning {
        code: Code::AlembicIgnored,
        path: String::new(),
        message: format!("{target}: {}", msg.into()),
    }
}

// ---- Low-level Ogawa container reader ----

struct OgawaReader<'a> {
    data: &'a [u8],
}

#[derive(Clone, Copy)]
enum ChildRef {
    Group(u64),
    Data(u64),
}

impl<'a> OgawaReader<'a> {
    fn new(data: &'a [u8]) -> OpResult<(Self, u64)> {
        if data.len() as u64 > MAX_FILE_BYTES {
            return Err(limit_err(
                "/file",
                format!("Alembic file exceeds {MAX_FILE_BYTES} bytes"),
            ));
        }
        if data.len() >= 8 && &data[..8] == HDF5_MAGIC {
            return Err(unsup_err(
                "/file",
                "HDF5 Alembic format is not supported (requires Ogawa)",
            ));
        }
        if data.len() < 16 {
            return Err(parse_err("/file", "Alembic file is truncated (< 16 bytes)"));
        }
        if &data[..5] != OGAWA_PREFIX {
            return Err(unsup_err("/file", "not an Ogawa Alembic file"));
        }
        // Byte 5 is frozen flag (0x00 or 0xff). Bytes 6..8 are version [0x00, 0x01].
        if &data[6..8] != OGAWA_VERSION {
            return Err(unsup_err(
                "/file",
                format!("unsupported Ogawa version {:?}", &data[6..8]),
            ));
        }
        let root_off = u64::from_le_bytes(
            data[8..16]
                .try_into()
                .map_err(|_| parse_err("/file", "truncated root offset"))?,
        );
        Ok((Self { data }, root_off))
    }

    fn read_u64_at(&self, off: usize) -> OpResult<u64> {
        let end = off
            .checked_add(8)
            .ok_or_else(|| parse_err("/file", "Ogawa offset overflow"))?;
        let slice = self
            .data
            .get(off..end)
            .ok_or_else(|| parse_err("/file", "Ogawa read out of bounds"))?;
        let arr: [u8; 8] = slice
            .try_into()
            .map_err(|_| parse_err("/file", "truncated u64"))?;
        Ok(u64::from_le_bytes(arr))
    }

    fn read_group(&self, off: u64) -> OpResult<Vec<ChildRef>> {
        if off == 0 {
            return Ok(Vec::new());
        }
        let base =
            usize::try_from(off).map_err(|_| parse_err("/file", "Ogawa group offset overflow"))?;
        let count = usize::try_from(self.read_u64_at(base)?)
            .map_err(|_| parse_err("/file", "Ogawa group count overflow"))?;
        let entries_bytes = count
            .checked_mul(8)
            .ok_or_else(|| parse_err("/file", "Ogawa group size overflow"))?;
        let entries_start = base
            .checked_add(8)
            .ok_or_else(|| parse_err("/file", "Ogawa group offset overflow"))?;
        let entries_end = entries_start
            .checked_add(entries_bytes)
            .ok_or_else(|| parse_err("/file", "Ogawa group end overflow"))?;
        if entries_end > self.data.len() {
            return Err(parse_err("/file", "Ogawa group exceeds file size"));
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let e = self.read_u64_at(entries_start + i * 8)?;
            let child_off = e & OFFSET_MASK;
            if (e & DATA_FLAG) != 0 {
                out.push(ChildRef::Data(child_off));
            } else {
                out.push(ChildRef::Group(child_off));
            }
        }
        Ok(out)
    }

    fn read_data(&self, off: u64) -> OpResult<&'a [u8]> {
        if off == 0 {
            return Ok(&[]);
        }
        let base =
            usize::try_from(off).map_err(|_| parse_err("/file", "Ogawa data offset overflow"))?;
        let len = usize::try_from(self.read_u64_at(base)?)
            .map_err(|_| parse_err("/file", "Ogawa data length overflow"))?;
        let start = base
            .checked_add(8)
            .ok_or_else(|| parse_err("/file", "Ogawa data start overflow"))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| parse_err("/file", "Ogawa data end overflow"))?;
        self.data
            .get(start..end)
            .ok_or_else(|| parse_err("/file", "Ogawa data payload exceeds file size"))
    }
}

// ---- Low-level Ogawa container writer ----

struct OgawaWriter {
    buf: Vec<u8>,
}

impl OgawaWriter {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(4096);
        buf.extend_from_slice(OGAWA_PREFIX);
        buf.push(0xff); // frozen
        buf.extend_from_slice(OGAWA_VERSION);
        buf.extend_from_slice(&0u64.to_le_bytes()); // root offset placeholder
        Self { buf }
    }

    fn write_data(&mut self, payload: &[u8]) -> u64 {
        if payload.is_empty() {
            return DATA_FLAG;
        }
        let off = self.buf.len() as u64;
        self.buf
            .extend_from_slice(&(payload.len() as u64).to_le_bytes());
        self.buf.extend_from_slice(payload);
        off | DATA_FLAG
    }

    fn write_group(&mut self, children: &[u64]) -> u64 {
        if children.is_empty() {
            return 0;
        }
        let off = self.buf.len() as u64;
        self.buf
            .extend_from_slice(&(children.len() as u64).to_le_bytes());
        for &c in children {
            self.buf.extend_from_slice(&c.to_le_bytes());
        }
        off
    }

    fn finish(mut self, root_group_off: u64) -> Vec<u8> {
        self.buf[8..16].copy_from_slice(&root_group_off.to_le_bytes());
        self.buf
    }
}

// ---- Alembic metadata / header decoding ----

fn parse_indexed_metadata(raw: &[u8]) -> Vec<String> {
    let mut out = vec![String::new()]; // index 0 is always empty
    let mut pos = 0usize;
    while pos < raw.len() {
        let b = raw[pos];
        pos += 1;
        let len = if b < 0xff {
            b as usize
        } else if pos + 4 <= raw.len() {
            let l =
                u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
            pos += 4;
            l
        } else {
            break;
        };
        let Some(end) = pos.checked_add(len) else {
            break;
        };
        if end > raw.len() {
            break;
        }
        out.push(String::from_utf8_lossy(&raw[pos..end]).into_owned());
        pos = end;
    }
    out
}

fn parse_time_samplings(raw: &[u8]) -> Vec<(u32, f64)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 12 <= raw.len() {
        let count = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]);
        let dt = f64::from_le_bytes([
            raw[pos + 4],
            raw[pos + 5],
            raw[pos + 6],
            raw[pos + 7],
            raw[pos + 8],
            raw[pos + 9],
            raw[pos + 10],
            raw[pos + 11],
        ]);
        let dt = if dt.is_finite() && dt > 0.0 {
            dt
        } else {
            1.0 / 24.0
        };
        out.push((count, dt));
        pos += 12;
    }
    if out.is_empty() {
        out.push((1, 1.0));
    }
    out
}

fn read_sized_int(buf: &[u8], pos: &mut usize, size_hint: u32) -> OpResult<u64> {
    let n = match size_hint {
        0 => 1usize,
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let end = pos
        .checked_add(n)
        .ok_or_else(|| parse_err("/file", "Alembic header int overflow"))?;
    let s = buf
        .get(*pos..end)
        .ok_or_else(|| parse_err("/file", "truncated Alembic property header"))?;
    *pos = end;
    let mut val = 0u64;
    for (i, &b) in s.iter().enumerate() {
        val |= u64::from(b) << (i * 8);
    }
    Ok(val)
}

#[derive(Debug, Clone)]
struct PropHeader {
    name: String,
    pod: u32,
    ts_idx: usize,
}

fn parse_prop_headers(raw: &[u8], meta_table: &[String]) -> OpResult<Vec<PropHeader>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        if pos + 4 > raw.len() {
            return Err(parse_err("/file", "truncated Alembic property header info"));
        }
        let info = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]);
        pos += 4;
        let prop_type = info & 0x03;
        let size_hint = (info >> 2) & 0x03;
        let pod = (info >> 4) & 0x0f;
        let has_ts = (info & (1 << 8)) != 0;
        let has_first_last = (info & (1 << 9)) != 0;
        let _extent = (info >> 12) & 0xff;
        let meta_idx = ((info >> 20) & 0xff) as usize;

        let _next_sample_idx = if prop_type == 0 {
            0
        } else {
            read_sized_int(raw, &mut pos, size_hint)?
        };
        if prop_type != 0 && has_first_last {
            let _first = read_sized_int(raw, &mut pos, size_hint)?;
            let _last = read_sized_int(raw, &mut pos, size_hint)?;
        }
        let ts_idx = if prop_type != 0 && has_ts {
            read_sized_int(raw, &mut pos, size_hint)? as usize
        } else {
            0
        };
        let name_len = usize::try_from(read_sized_int(raw, &mut pos, size_hint)?)
            .map_err(|_| parse_err("/file", "Alembic property name len overflow"))?;
        let name_end = pos
            .checked_add(name_len)
            .ok_or_else(|| parse_err("/file", "Alembic property name overflow"))?;
        let name_bytes = raw
            .get(pos..name_end)
            .ok_or_else(|| parse_err("/file", "truncated Alembic property name"))?;
        pos = name_end;
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        let _meta = if meta_idx == 0xff {
            let mlen = usize::try_from(read_sized_int(raw, &mut pos, size_hint)?)
                .map_err(|_| parse_err("/file", "Alembic inline metadata len overflow"))?;
            let mend = pos
                .checked_add(mlen)
                .ok_or_else(|| parse_err("/file", "Alembic inline metadata overflow"))?;
            let mbytes = raw
                .get(pos..mend)
                .ok_or_else(|| parse_err("/file", "truncated Alembic inline metadata"))?;
            pos = mend;
            String::from_utf8_lossy(mbytes).into_owned()
        } else {
            meta_table.get(meta_idx).cloned().unwrap_or_default()
        };
        let _extent = (info >> 12) & 0xff;

        out.push(PropHeader { name, pod, ts_idx });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct ObjChildHeader {
    name: String,
    meta: String,
}

fn parse_obj_child_headers(raw: &[u8], meta_table: &[String]) -> OpResult<Vec<ObjChildHeader>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        if pos + 4 > raw.len() {
            return Err(parse_err("/file", "truncated Alembic object header"));
        }
        let name_len =
            u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        pos += 4;
        let name_end = pos
            .checked_add(name_len)
            .ok_or_else(|| parse_err("/file", "Alembic object name overflow"))?;
        let name_bytes = raw
            .get(pos..name_end)
            .ok_or_else(|| parse_err("/file", "truncated Alembic object name"))?;
        pos = name_end;
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        if pos >= raw.len() {
            return Err(parse_err("/file", "truncated Alembic object meta index"));
        }
        let meta_idx = raw[pos] as usize;
        pos += 1;
        let meta = if meta_idx == 0xff {
            if pos + 4 > raw.len() {
                return Err(parse_err(
                    "/file",
                    "truncated Alembic object inline meta len",
                ));
            }
            let mlen =
                u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
            pos += 4;
            let mend = pos
                .checked_add(mlen)
                .ok_or_else(|| parse_err("/file", "Alembic object inline meta overflow"))?;
            let mbytes = raw
                .get(pos..mend)
                .ok_or_else(|| parse_err("/file", "truncated Alembic object inline meta"))?;
            pos = mend;
            String::from_utf8_lossy(mbytes).into_owned()
        } else {
            meta_table.get(meta_idx).cloned().unwrap_or_default()
        };

        // Skip 32-byte archive hash for this child object.
        if pos + 32 > raw.len() {
            return Err(parse_err("/file", "truncated Alembic object hash"));
        }
        pos += 32;

        out.push(ObjChildHeader { name, meta });
    }
    Ok(out)
}

fn read_sample_payload<'a>(reader: &OgawaReader<'a>, off: u64) -> OpResult<&'a [u8]> {
    let raw = reader.read_data(off)?;
    if raw.len() < 16 {
        return Err(parse_err(
            "/file",
            "Alembic sample data missing 16-byte hash",
        ));
    }
    Ok(&raw[16..])
}

fn decode_vec3f_payload(payload: &[u8]) -> OpResult<Vec<[f64; 3]>> {
    if payload.len() % 12 != 0 {
        return Err(parse_err(
            "/file",
            "Alembic Vec3f array has invalid byte length",
        ));
    }
    let count = payload.len() / 12;
    if count > MAX_CACHE_VERTICES {
        return Err(limit_err(
            "/file",
            format!("Alembic frame has {count} vertices; limit is {MAX_CACHE_VERTICES}"),
        ));
    }
    let mut out = Vec::with_capacity(count);
    for chunk in payload.chunks_exact(12) {
        let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let z = f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(parse_err(
                "/file",
                "Alembic Vec3f contains non-finite value",
            ));
        }
        out.push(y_up_to_z_up_vec3([
            f64::from(x),
            f64::from(y),
            f64::from(z),
        ]));
    }
    Ok(out)
}

fn decode_vec3d_payload(payload: &[u8]) -> OpResult<Vec<[f64; 3]>> {
    if payload.len() % 24 != 0 {
        return Err(parse_err(
            "/file",
            "Alembic Vec3d array has invalid byte length",
        ));
    }
    let count = payload.len() / 24;
    if count > MAX_CACHE_VERTICES {
        return Err(limit_err(
            "/file",
            format!("Alembic frame has {count} vertices; limit is {MAX_CACHE_VERTICES}"),
        ));
    }
    let mut out = Vec::with_capacity(count);
    for chunk in payload.chunks_exact(24) {
        let x = f64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let y = f64::from_le_bytes([
            chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
        ]);
        let z = f64::from_le_bytes([
            chunk[16], chunk[17], chunk[18], chunk[19], chunk[20], chunk[21], chunk[22], chunk[23],
        ]);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(parse_err(
                "/file",
                "Alembic Vec3d contains non-finite value",
            ));
        }
        out.push(y_up_to_z_up_vec3([x, y, z]));
    }
    Ok(out)
}

const MAX_INDEX_ELEMENTS: usize = MAX_CACHE_VERTICES * 8;

fn check_index_count(count: usize) -> OpResult<()> {
    if count > MAX_INDEX_ELEMENTS {
        return Err(limit_err(
            "/file",
            format!("Alembic index array length {count} exceeds limit {MAX_INDEX_ELEMENTS}"),
        ));
    }
    Ok(())
}

fn decode_vec2f_payload(payload: &[u8]) -> OpResult<Vec<[f64; 2]>> {
    if payload.len() % 8 != 0 {
        return Err(parse_err(
            "/file",
            "Alembic Vec2f array has invalid byte length",
        ));
    }
    let count = payload.len() / 8;
    check_index_count(count)?;
    let mut out = Vec::with_capacity(count);
    for chunk in payload.chunks_exact(8) {
        let u = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let v = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        if !u.is_finite() || !v.is_finite() {
            return Err(parse_err(
                "/file",
                "Alembic Vec2f contains non-finite value",
            ));
        }
        out.push([f64::from(u), f64::from(v)]);
    }
    Ok(out)
}

fn decode_i32_payload(payload: &[u8]) -> OpResult<Vec<i32>> {
    if payload.len() % 4 != 0 {
        return Err(parse_err(
            "/file",
            "Alembic i32 array has invalid byte length",
        ));
    }
    let count = payload.len() / 4;
    check_index_count(count)?;
    let mut out = Vec::with_capacity(count);
    for chunk in payload.chunks_exact(4) {
        out.push(i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(out)
}

fn decode_u32_payload(payload: &[u8]) -> OpResult<Vec<u32>> {
    if payload.len() % 4 != 0 {
        return Err(parse_err(
            "/file",
            "Alembic u32 array has invalid byte length",
        ));
    }
    let count = payload.len() / 4;
    check_index_count(count)?;
    let mut out = Vec::with_capacity(count);
    for chunk in payload.chunks_exact(4) {
        out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(out)
}

fn read_compound_children(
    reader: &OgawaReader<'_>,
    group_off: u64,
    meta_table: &[String],
) -> OpResult<Vec<(PropHeader, ChildRef)>> {
    let entries = reader.read_group(group_off)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let Some(ChildRef::Data(hdr_off)) = entries.last().copied() else {
        return Err(parse_err(
            "/file",
            "Alembic compound group missing trailing property headers",
        ));
    };
    let hdr_bytes = reader.read_data(hdr_off)?;
    let headers = parse_prop_headers(hdr_bytes, meta_table)?;
    if headers.len() != entries.len() - 1 {
        return Err(parse_err("/file", "Alembic compound header count mismatch"));
    }
    Ok(headers.into_iter().zip(entries).collect())
}

type PolyMeshData = (
    Vec<Vec<[f64; 3]>>,
    Vec<Vec<u32>>,
    Option<Vec<[f64; 2]>>,
    Option<Vec<[f64; 3]>>,
    f64,
);

fn parse_polymesh(
    reader: &OgawaReader<'_>,
    geom_group_off: u64,
    meta_table: &[String],
    time_samplings: &[(u32, f64)],
) -> OpResult<PolyMeshData> {
    let props = read_compound_children(reader, geom_group_off, meta_table)?;
    let mut p_frames: Vec<Vec<[f64; 3]>> = Vec::new();
    let mut face_indices: Vec<i32> = Vec::new();
    let mut face_counts: Vec<i32> = Vec::new();
    let mut uvs: Option<Vec<[f64; 2]>> = None;
    let mut normals: Option<Vec<[f64; 3]>> = None;
    let mut fps = 24.0_f64;

    for (hdr, cref) in props {
        let ChildRef::Group(goff) = cref else {
            continue;
        };
        match hdr.name.as_str() {
            "P" => {
                let entries = reader.read_group(goff)?;
                let sample_count = entries.len() / 2;
                if sample_count > MAX_CACHE_FRAMES {
                    return Err(limit_err(
                        "/file",
                        format!(
                            "Alembic mesh declares {sample_count} frames; limit is {MAX_CACHE_FRAMES}"
                        ),
                    ));
                }
                if let Some(&(_, dt)) = time_samplings.get(hdr.ts_idx) {
                    if dt > 0.0 && dt.is_finite() {
                        fps = 1.0 / dt;
                    }
                }
                for s in 0..sample_count {
                    if let ChildRef::Data(doff) = entries[s * 2] {
                        let payload = read_sample_payload(reader, doff)?;
                        let pts = if hdr.pod == 11 {
                            decode_vec3d_payload(payload)?
                        } else {
                            decode_vec3f_payload(payload)?
                        };
                        p_frames.push(pts);
                    }
                }
            }
            ".faceIndices" => {
                let entries = reader.read_group(goff)?;
                if let Some(ChildRef::Data(doff)) = entries.first().copied() {
                    face_indices = decode_i32_payload(read_sample_payload(reader, doff)?)?;
                }
            }
            ".faceCounts" => {
                let entries = reader.read_group(goff)?;
                if let Some(ChildRef::Data(doff)) = entries.first().copied() {
                    face_counts = decode_i32_payload(read_sample_payload(reader, doff)?)?;
                }
            }
            "uv" => {
                if let Ok(sub) = read_compound_children(reader, goff, meta_table) {
                    let mut vals = Vec::new();
                    let mut idxs: Option<Vec<u32>> = None;
                    for (sh, sc) in sub {
                        let ChildRef::Group(sgoff) = sc else {
                            continue;
                        };
                        let sentries = reader.read_group(sgoff)?;
                        if let Some(ChildRef::Data(doff)) = sentries.first().copied() {
                            let pl = read_sample_payload(reader, doff)?;
                            if sh.name == ".vals" {
                                vals = decode_vec2f_payload(pl)?;
                            } else if sh.name == ".indices" {
                                idxs = Some(decode_u32_payload(pl)?);
                            }
                        }
                    }
                    if !vals.is_empty() {
                        uvs = Some(if let Some(idx) = idxs {
                            idx.into_iter()
                                .map(|i| vals.get(i as usize).copied().unwrap_or([0.0, 0.0]))
                                .collect()
                        } else {
                            vals
                        });
                    }
                }
            }
            "N" => {
                let entries = reader.read_group(goff)?;
                if let Some(ChildRef::Data(doff)) = entries.first().copied() {
                    let pl = read_sample_payload(reader, doff)?;
                    normals = Some(if hdr.pod == 11 {
                        decode_vec3d_payload(pl)?
                    } else {
                        decode_vec3f_payload(pl)?
                    });
                }
            }
            _ => {}
        }
    }

    if p_frames.is_empty() {
        return Err(parse_err("/file", "Alembic PolyMesh missing P samples"));
    }
    let vcount = p_frames[0].len();
    let mut faces = Vec::with_capacity(face_counts.len());
    let mut cursor = 0usize;
    for cnt in face_counts {
        if cnt < 3 {
            return Err(parse_err("/file", "Alembic face count < 3"));
        }
        let c = cnt as usize;
        let end = cursor
            .checked_add(c)
            .ok_or_else(|| parse_err("/file", "Alembic face index cursor overflow"))?;
        if end > face_indices.len() {
            return Err(parse_err(
                "/file",
                "Alembic faceIndices shorter than faceCounts sum",
            ));
        }
        let mut face = Vec::with_capacity(c);
        for &idx in &face_indices[cursor..end] {
            if idx < 0 || idx as usize >= vcount {
                return Err(parse_err(
                    "/file",
                    format!("Alembic face index {idx} out of bounds for {vcount} vertices"),
                ));
            }
            face.push(idx as u32);
        }
        faces.push(face);
        cursor = end;
    }

    Ok((p_frames, faces, uvs, normals, fps))
}

fn parse_xform_matrix(
    reader: &OgawaReader<'_>,
    xform_group_off: u64,
    meta_table: &[String],
) -> OpResult<DMat4> {
    let props = read_compound_children(reader, xform_group_off, meta_table)?;
    for (hdr, cref) in props {
        if hdr.name == ".vals" {
            if let ChildRef::Group(goff) = cref {
                let entries = reader.read_group(goff)?;
                if let Some(ChildRef::Data(doff)) = entries.first().copied() {
                    let pl = read_sample_payload(reader, doff)?;
                    if pl.len() >= 128 {
                        let mut m = [0.0_f64; 16];
                        for (i, slot) in m.iter_mut().enumerate() {
                            let s = &pl[i * 8..i * 8 + 8];
                            *slot = f64::from_le_bytes([
                                s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                            ]);
                        }
                        if m.iter().all(|v| v.is_finite()) {
                            return Ok(DMat4::from_cols_array(&m));
                        }
                    }
                }
            }
        }
    }
    Ok(DMat4::IDENTITY)
}

#[allow(clippy::too_many_arguments)]
fn walk_alembic_object(
    reader: &OgawaReader<'_>,
    obj_group_off: u64,
    name: &str,
    meta: &str,
    parent_entity: Option<&str>,
    meta_table: &[String],
    time_samplings: &[(u32, f64)],
    depth: usize,
    visited: &mut BTreeSet<u64>,
    obj_count: &mut usize,
    scene: &mut Scene,
    used_entities: &mut BTreeSet<String>,
    used_meshes: &mut BTreeSet<String>,
    imported_entities: &mut Vec<String>,
    imported_meshes: &mut Vec<String>,
    warnings: &mut Vec<Warning>,
) -> OpResult<()> {
    if depth > MAX_NODE_DEPTH {
        return Err(parse_err(
            "/file",
            "Alembic object hierarchy exceeds max depth",
        ));
    }
    if obj_group_off != 0 && !visited.insert(obj_group_off) {
        return Err(parse_err("/file", "cyclic Ogawa group offset detected"));
    }
    *obj_count += 1;
    if *obj_count > MAX_OGAWA_OBJECTS {
        return Err(limit_err(
            "/file",
            "Alembic file exceeds maximum object count",
        ));
    }

    let entries = reader.read_group(obj_group_off)?;
    if entries.is_empty() {
        return Ok(());
    }
    // Root object has [prop_group, child_obj_0, ..., obj_headers_data] (skip index 0 if top).
    let prop_group = match entries.first().copied() {
        Some(ChildRef::Group(g)) => g,
        _ => return Err(parse_err("/file", "Alembic object missing property group")),
    };
    let child_headers = if entries.len() > 2 {
        match entries.last().copied() {
            Some(ChildRef::Data(hdr_off)) => {
                parse_obj_child_headers(reader.read_data(hdr_off)?, meta_table)?
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let mut cur_entity = parent_entity.map(ToOwned::to_owned);
    if depth > 0 {
        let is_xform = meta.contains("AbcGeom_Xform");
        let is_polymesh = meta.contains("AbcGeom_PolyMesh");
        let top_props = read_compound_children(reader, prop_group, meta_table)?;

        if is_xform {
            let mut xform_mat = DMat4::IDENTITY;
            for (hdr, cref) in top_props {
                if hdr.name == ".xform" {
                    if let ChildRef::Group(xg) = cref {
                        xform_mat = parse_xform_matrix(reader, xg, meta_table)?;
                    }
                }
            }
            // Convert Y-up translation -> Z-up translation.
            let y_up_t = xform_mat.w_axis.truncate();
            let z_up_t = y_up_to_z_up_vec3(y_up_t.to_array());
            let base = sanitize_id(name, "xform");
            let eid = unique_id(&base, used_entities);
            scene.entities.insert(
                eid.clone(),
                Entity {
                    name: name.to_owned(),
                    parent: parent_entity.map(ToOwned::to_owned),
                    transform: Transform {
                        translation: z_up_t,
                        ..Transform::default()
                    },
                    content: EntityKind::Empty,
                },
            );
            imported_entities.push(eid.clone());
            cur_entity = Some(eid);
        } else if is_polymesh {
            for (hdr, cref) in top_props {
                if hdr.name == ".geom" {
                    if let ChildRef::Group(gg) = cref {
                        let (p_frames, faces, uvs, normals, fps) =
                            parse_polymesh(reader, gg, meta_table, time_samplings)?;
                        let mut topo = Mesh::from_faces(&p_frames[0], &faces)
                            .map_err(|e| parse_err("/file", e.message))?;
                        let mut rest = AssetRest::default();
                        if let Some(ref uv_list) = uvs {
                            let _ = topo.add_layer("uv", Domain::Corner, AttributeType::Vec2);
                            let mut cidx = 0usize;
                            let faces_vec: Vec<_> = topo.faces().collect();
                            for fh in faces_vec {
                                let corners: Vec<_> = topo.face_corners(fh).collect();
                                for ch in corners {
                                    if let Some(&uv) = uv_list.get(cidx) {
                                        let _ = topo.set_value("uv", ch, Attr::Vec2(uv));
                                    }
                                    cidx += 1;
                                }
                            }
                            rest.uv_layout = Some(UvLayout {
                                layers: vec!["uv".into()],
                                active: Some("uv".into()),
                            });
                        }
                        if let Some(ref n_list) = normals {
                            let _ = topo.add_layer("normal", Domain::Corner, AttributeType::Vec3);
                            let mut cidx = 0usize;
                            let faces_vec: Vec<_> = topo.faces().collect();
                            for fh in faces_vec {
                                let corners: Vec<_> = topo.face_corners(fh).collect();
                                for ch in corners {
                                    if let Some(&n) = n_list.get(cidx) {
                                        let _ = topo.set_value("normal", ch, Attr::Vec3(n));
                                    }
                                    cidx += 1;
                                }
                            }
                        }
                        let mbase = sanitize_id(name, "mesh");
                        let mid = unique_id(&mbase, used_meshes);
                        scene
                            .mesh_assets
                            .insert(mid.clone(), MeshHandle::from_topology(topo, Some(rest)));
                        imported_meshes.push(mid.clone());

                        let ebase = sanitize_id(name, "mesh");
                        let eid = unique_id(&ebase, used_entities);
                        scene.entities.insert(
                            eid.clone(),
                            Entity {
                                name: name.to_owned(),
                                parent: parent_entity.map(ToOwned::to_owned),
                                transform: Transform::default(),
                                content: EntityKind::Mesh {
                                    geometry: Geometry::Asset { id: mid.clone() },
                                    material: None,
                                },
                            },
                        );
                        imported_entities.push(eid.clone());

                        let mut cache_frames = Vec::with_capacity(p_frames.len());
                        for pts in &p_frames {
                            cache_frames.push(GeometryCacheFrameHandle::from_data(pts, &faces)?);
                        }
                        scene.geometry_caches.insert(
                            eid.clone(),
                            GeometryCacheDoc {
                                mesh: mid,
                                start_time: 0.0,
                                fps,
                                frames: cache_frames,
                            },
                        );
                        cur_entity = Some(eid);
                    }
                }
            }
        } else if !meta.is_empty() {
            warnings.push(ignored_warn(
                name,
                format!("unsupported Alembic schema {meta}"),
            ));
        }
    }

    let child_count = entries.len().saturating_sub(2);
    for ci in 0..child_count.min(child_headers.len()) {
        if let ChildRef::Group(child_off) = entries[1 + ci] {
            let ch = &child_headers[ci];
            walk_alembic_object(
                reader,
                child_off,
                &ch.name,
                &ch.meta,
                cur_entity.as_deref(),
                meta_table,
                time_samplings,
                depth + 1,
                visited,
                obj_count,
                scene,
                used_entities,
                used_meshes,
                imported_entities,
                imported_meshes,
                warnings,
            )?;
        }
    }

    Ok(())
}

// ---- Ogawa Alembic Writer ----

fn with_dummy_hash(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(payload);
    out
}

#[allow(clippy::too_many_arguments)]
fn push_prop_header(
    buf: &mut Vec<u8>,
    name: &str,
    prop_type: u32,
    pod: u32,
    extent: u32,
    next_sample_idx: u32,
    ts_idx: u32,
    meta_idx: u8,
) {
    // Use size_hint = 2 (u32) when next_sample_idx > 255, else 0 (u8).
    let use_u32 = next_sample_idx > 255 || ts_idx > 255 || name.len() > 255;
    let size_hint = if use_u32 { 2u32 } else { 0u32 };
    let has_ts = if ts_idx > 0 { 1u32 } else { 0u32 };
    let info = (prop_type & 0x03)
        | (size_hint << 2)
        | ((pod & 0x0f) << 4)
        | (has_ts << 8)
        | ((extent & 0xff) << 12)
        | (u32::from(meta_idx) << 20);
    buf.extend_from_slice(&info.to_le_bytes());
    let push_int = |b: &mut Vec<u8>, v: u32| {
        if use_u32 {
            b.extend_from_slice(&v.to_le_bytes());
        } else {
            b.push(v as u8);
        }
    };
    if prop_type != 0 {
        push_int(buf, next_sample_idx);
        if ts_idx > 0 {
            push_int(buf, ts_idx);
        }
    }
    push_int(buf, name.len() as u32);
    buf.extend_from_slice(name.as_bytes());
}

fn push_obj_header(buf: &mut Vec<u8>, name: &str, meta_idx: u8) {
    buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
    buf.extend_from_slice(name.as_bytes());
    buf.push(meta_idx);
    buf.extend_from_slice(&[0u8; 32]);
}

fn write_alembic_bytes(
    registry: &Registry,
    scene: &Scene,
    ids_filter: Option<&[String]>,
    start_frame: i64,
    end_frame: i64,
    fps: f64,
) -> OpResult<(Vec<u8>, usize, usize)> {
    if !fps.is_finite() || fps <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/fps",
            "fps must be finite and > 0",
        ));
    }
    if end_frame < start_frame {
        return Err(Error::new(
            Code::InputInvalid,
            "/end",
            "end frame must be >= start frame",
        ));
    }
    let frame_count_u64 = end_frame
        .abs_diff(start_frame)
        .checked_add(1)
        .ok_or_else(|| limit_err("/end", "frame count overflow"))?;
    if frame_count_u64 > MAX_CACHE_FRAMES as u64 {
        return Err(limit_err(
            "/end",
            format!("frame count {frame_count_u64} exceeds limit {MAX_CACHE_FRAMES}"),
        ));
    }
    let frame_count = frame_count_u64 as usize;

    let selected: Vec<String> = match ids_filter {
        Some(list) => list.to_vec(),
        None => scene.entities.keys().cloned().collect(),
    };

    // Sample all frames using the registry evaluator (SimulationCache, Skinning, ShapeKey, etc.).
    struct ExportMesh {
        name: String,
        face_counts: Vec<i32>,
        face_indices: Vec<i32>,
        frame_positions: Vec<Vec<[f64; 3]>>, // stored as double (pod=11) for <= 1e-6 precision
        world_translation: [f64; 3],
    }

    let mut mesh_builders: BTreeMap<String, ExportMesh> = BTreeMap::new();
    for f in 0..frame_count {
        let mut frame_scene = scene.clone();
        frame_scene.time_seconds = ((start_frame as f64 - 1.0) + f as f64) / fps;
        let eval = registry.evaluate(&frame_scene)?;
        for eid in &selected {
            let Some(el) = eval.elements.get(eid) else {
                continue;
            };
            let EntityKind::Mesh {
                geometry: Geometry::Asset { id: mid },
                ..
            } = &el.content
            else {
                continue;
            };
            let Some(em) = eval.meshes.get(mid) else {
                continue;
            };
            let Ok((topo, _)) = em.mesh.topology() else {
                continue;
            };
            let verts: Vec<_> = topo.vertices().collect();
            let v_idx: BTreeMap<_, i32> = verts
                .iter()
                .enumerate()
                .map(|(i, &v)| (v, i as i32))
                .collect();
            let pts: Vec<[f64; 3]> = verts
                .iter()
                .map(|&vh| z_up_to_y_up_vec3(topo.position(vh)))
                .collect();
            let entry = mesh_builders.entry(eid.clone()).or_insert_with(|| {
                let mut face_counts = Vec::new();
                let mut face_indices = Vec::new();
                for fh in topo.faces() {
                    let corners: Vec<_> = topo.face_corners(fh).collect();
                    face_counts.push(corners.len() as i32);
                    for ch in corners {
                        face_indices.push(v_idx[&topo.corner_vertex(ch)]);
                    }
                }
                let wt = el.world_matrix().w_axis.truncate();
                ExportMesh {
                    name: eid.clone(),
                    face_counts,
                    face_indices,
                    frame_positions: Vec::with_capacity(frame_count),
                    world_translation: z_up_to_y_up_vec3(wt.to_array()),
                }
            });
            entry.frame_positions.push(pts);
        }
    }

    let mut w = OgawaWriter::new();
    let meta_strings = [
        "geoScope=vtx;interpretation=point", // 1
        "schema=AbcGeom_PolyMesh_v1;schemaBaseType=AbcGeom_GeomBase_v1", // 2
        "schema=AbcGeom_PolyMesh_v1;schemaBaseType=AbcGeom_GeomBase_v1;schemaObjTitle=AbcGeom_PolyMesh_v1:.geom", // 3
        "schema=AbcGeom_Xform_v3", // 4
        "schema=AbcGeom_Xform_v3;schemaObjTitle=AbcGeom_Xform_v3:.xform", // 5
    ];
    let mut meta_bytes = Vec::new();
    for s in meta_strings {
        meta_bytes.push(s.len() as u8);
        meta_bytes.extend_from_slice(s.as_bytes());
    }

    let mut top_children = Vec::new();
    let mut top_obj_headers = Vec::new();
    // Root object's own (empty) property group.
    top_children.push(w.write_group(&[]));

    for em in mesh_builders.values() {
        // Write P samples (pod = 11 = f64 for exact <= 1e-6 round-trip!).
        let mut p_entries = Vec::with_capacity(em.frame_positions.len() * 2);
        for pts in &em.frame_positions {
            let mut pl = Vec::with_capacity(pts.len() * 24);
            for p in pts {
                for &c in p {
                    pl.extend_from_slice(&norm_f64(c).to_le_bytes());
                }
            }
            p_entries.push(w.write_data(&with_dummy_hash(&pl)));
            p_entries.push(DATA_FLAG); // empty dimensions
        }
        let p_grp = w.write_group(&p_entries);

        let mut fi_pl = Vec::with_capacity(em.face_indices.len() * 4);
        for &i in &em.face_indices {
            fi_pl.extend_from_slice(&i.to_le_bytes());
        }
        let fi_data = w.write_data(&with_dummy_hash(&fi_pl));
        let fi_grp = w.write_group(&[fi_data, DATA_FLAG]);

        let mut fc_pl = Vec::with_capacity(em.face_counts.len() * 4);
        for &c in &em.face_counts {
            fc_pl.extend_from_slice(&c.to_le_bytes());
        }
        let fc_data = w.write_data(&with_dummy_hash(&fc_pl));
        let fc_grp = w.write_group(&[fc_data, DATA_FLAG]);

        let mut geom_hdrs = Vec::new();
        push_prop_header(&mut geom_hdrs, "P", 2, 11, 3, frame_count as u32, 1, 1);
        push_prop_header(&mut geom_hdrs, ".faceIndices", 2, 6, 1, 1, 0, 0);
        push_prop_header(&mut geom_hdrs, ".faceCounts", 2, 6, 1, 1, 0, 0);
        let geom_hdrs_data = w.write_data(&geom_hdrs);
        let geom_grp = w.write_group(&[p_grp, fi_grp, fc_grp, geom_hdrs_data]);

        let mut mesh_top_hdr = Vec::new();
        push_prop_header(&mut mesh_top_hdr, ".geom", 0, 0, 0, 0, 0, 2);
        let mesh_top_hdr_data = w.write_data(&mesh_top_hdr);
        let mesh_prop_grp = w.write_group(&[geom_grp, mesh_top_hdr_data]);
        let empty_data = w.write_data(&[]);
        let mesh_obj_grp = w.write_group(&[mesh_prop_grp, empty_data]);

        // Wrap mesh in an Xform parent object matching standard Alembic hierarchy.
        let mut xform_mat =
            DMat4::from_translation(DVec3::from_array(em.world_translation)).to_cols_array();
        let mut xv_pl = Vec::with_capacity(128);
        for v in &mut xform_mat {
            xv_pl.extend_from_slice(&norm_f64(*v).to_le_bytes());
        }
        let xv_data = w.write_data(&with_dummy_hash(&xv_pl));
        let xv_grp = w.write_group(&[xv_data]);
        let mut xform_hdrs = Vec::new();
        push_prop_header(&mut xform_hdrs, ".vals", 1, 11, 16, 1, 0, 0);
        let xform_hdrs_data = w.write_data(&xform_hdrs);
        let xform_grp = w.write_group(&[xv_grp, xform_hdrs_data]);
        let mut xf_top_hdr = Vec::new();
        push_prop_header(&mut xf_top_hdr, ".xform", 0, 0, 0, 0, 0, 4);
        let xf_top_hdr_data = w.write_data(&xf_top_hdr);
        let xf_prop_grp = w.write_group(&[xform_grp, xf_top_hdr_data]);

        let mut child_hdr = Vec::new();
        push_obj_header(&mut child_hdr, &format!("{}Shape", em.name), 3);
        let child_hdr_data = w.write_data(&child_hdr);
        let xf_obj_grp = w.write_group(&[xf_prop_grp, mesh_obj_grp, child_hdr_data]);

        top_children.push(xf_obj_grp);
        push_obj_header(&mut top_obj_headers, &em.name, 5);
    }
    top_children.push(w.write_data(&top_obj_headers));
    let top_obj_grp = w.write_group(&top_children);

    // TimeSampling table: [0] identity, [1] uniform animation at 1/fps.
    let mut ts_bytes = Vec::with_capacity(24);
    ts_bytes.extend_from_slice(&1u32.to_le_bytes());
    ts_bytes.extend_from_slice(&1.0f64.to_le_bytes());
    ts_bytes.extend_from_slice(&(frame_count as u32).to_le_bytes());
    ts_bytes.extend_from_slice(&(1.0f64 / fps).to_le_bytes());

    let archive_meta = format!("FramesPerTimeUnit={fps:.6};_ai_Application=Formora");
    let d_ver = w.write_data(&0u32.to_le_bytes());
    let d_lib = w.write_data(&10803u32.to_le_bytes());
    let d_ameta = w.write_data(archive_meta.as_bytes());
    let d_ts = w.write_data(&ts_bytes);
    let d_meta = w.write_data(&meta_bytes);
    let root_grp = w.write_group(&[d_ver, d_lib, top_obj_grp, d_ameta, d_ts, d_meta]);

    Ok((w.finish(root_grp), mesh_builders.len(), frame_count))
}

// ---- Operations ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AlembicImportInput {
    /// Path to an Ogawa Alembic (`.abc`) file. Max size 512 MiB.
    #[schemars(length(min = 1))]
    file: String,
}

#[derive(Serialize, JsonSchema)]
struct AlembicImportResult {
    entities: Vec<String>,
    meshes: Vec<String>,
    caches: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AlembicExportInput {
    /// Destination `.abc` file path outside the project folder.
    #[schemars(length(min = 1))]
    output: String,
    /// Optional entity IDs to export. Omit for all mesh entities.
    ids: Option<Vec<String>>,
    /// First frame to export (inclusive). Default 1.
    #[serde(default = "default_start")]
    start: i64,
    /// Last frame to export (inclusive). Default 1.
    #[serde(default = "default_end")]
    end: i64,
    /// Uniform frame rate (default 24.0 fps).
    #[serde(default = "default_fps")]
    #[schemars(extend("exclusiveMinimum" = 0.0))]
    fps: f64,
    /// Allow overwriting an existing output file.
    #[serde(default)]
    overwrite: bool,
}

fn default_start() -> i64 {
    1
}
fn default_end() -> i64 {
    1
}
fn default_fps() -> f64 {
    24.0
}

#[derive(Serialize, JsonSchema)]
struct AlembicExportResult {
    output: String,
    bytes: u64,
    objects: usize,
    frames: usize,
}

fn alembic_import_op(
    cx: &mut EditContext,
    input: AlembicImportInput,
) -> OpResult<AlembicImportResult> {
    let bytes = read_file_bounded(Path::new(&input.file), "/file")?;
    let (reader, root_off) = OgawaReader::new(&bytes)?;
    let root = reader.read_group(root_off)?;
    if root.len() < 6 {
        return Err(parse_err(
            "/file",
            "Ogawa Alembic archive root group has fewer than 6 entries",
        ));
    }
    let top_off = match root[2] {
        ChildRef::Group(g) => g,
        _ => return Err(parse_err("/file", "Alembic root missing top object group")),
    };
    let time_samplings = match root[4] {
        ChildRef::Data(d) => parse_time_samplings(reader.read_data(d)?),
        _ => vec![(1, 1.0)],
    };
    let meta_table = match root[5] {
        ChildRef::Data(d) => parse_indexed_metadata(reader.read_data(d)?),
        _ => vec![String::new()],
    };

    let scene = cx.scene_mut();
    let mut used_entities: BTreeSet<String> = scene.entities.keys().cloned().collect();
    let mut used_meshes: BTreeSet<String> = scene.mesh_assets.keys().cloned().collect();
    let mut imported_entities = Vec::new();
    let mut imported_meshes = Vec::new();
    let mut warnings = Vec::new();
    let mut visited = BTreeSet::new();
    let mut obj_count = 0usize;

    walk_alembic_object(
        &reader,
        top_off,
        "",
        "",
        None,
        &meta_table,
        &time_samplings,
        0,
        &mut visited,
        &mut obj_count,
        scene,
        &mut used_entities,
        &mut used_meshes,
        &mut imported_entities,
        &mut imported_meshes,
        &mut warnings,
    )?;

    let caches: Vec<String> = imported_entities
        .iter()
        .filter(|id| scene.geometry_caches.contains_key(*id))
        .cloned()
        .collect();
    for w in warnings {
        cx.warn(w);
    }
    Ok(AlembicImportResult {
        entities: imported_entities,
        meshes: imported_meshes,
        caches,
    })
}

fn alembic_export_op(
    cx: &mut ExternalContext,
    input: AlembicExportInput,
) -> OpResult<AlembicExportResult> {
    let out_path = Path::new(&input.output);
    if cx.is_in_project(out_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "cannot export inside the project folder",
        )
        .hint("choose an output path outside the project folder"));
    }
    ensure_writable(out_path, input.overwrite, "/output")?;
    let (bytes, objects, frames) = write_alembic_bytes(
        cx.registry(),
        cx.scene()?,
        input.ids.as_deref(),
        input.start,
        input.end,
        input.fps,
    )?;
    write_bytes(out_path, &bytes, "/output")?;
    Ok(AlembicExportResult {
        output: input.output,
        bytes: bytes.len() as u64,
        objects,
        frames,
    })
}

/// Registers `alembic.import` and `alembic.export`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::edit(
            "alembic.import",
            "Import Ogawa Alembic Xform and PolyMesh geometry caches",
            alembic_import_op,
        )
        .example(json!({"file": "alembic/blender_cube.abc"})),
        Operation::external(
            "alembic.export",
            "Evaluate a frame range and export Ogawa Alembic geometry cache",
            alembic_export_op,
        )
        .example_after(
            [("scene.create", json!({"id": "box", "kind": "cube"}))],
            json!({"output": "box.abc", "start": 1, "end": 2, "fps": 24}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_ogawa_group_returns_parse_error() {
        let mut w = OgawaWriter::new();
        let empty_prop = w.write_group(&[]);
        let mut child_hdr = Vec::new();
        push_obj_header(&mut child_hdr, "Loop", 0);
        let hdr_off = w.write_data(&child_hdr);
        let root_off = w.buf.len() as u64;
        // Group with 3 entries: [prop_group, self_as_child_object, child_headers].
        let count = 3u64;
        w.buf.extend_from_slice(&count.to_le_bytes());
        w.buf.extend_from_slice(&empty_prop.to_le_bytes());
        w.buf.extend_from_slice(&root_off.to_le_bytes()); // child object = self!
        w.buf.extend_from_slice(&hdr_off.to_le_bytes());
        let bytes = w.finish(root_off);

        let (reader, r_off) = OgawaReader::new(&bytes).unwrap();
        let mut scene = Scene::default();
        let mut visited = BTreeSet::new();
        let mut obj_count = 0;
        let err = walk_alembic_object(
            &reader,
            r_off,
            "root",
            "",
            None,
            &[String::new()],
            &[(1, 1.0)],
            0,
            &mut visited,
            &mut obj_count,
            &mut scene,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::AlembicParseError);
    }

    #[test]
    fn unsupported_alembic_schema_emits_ignored_warning() {
        let mut w = OgawaWriter::new();
        let empty_prop = w.write_group(&[]);
        let mut child_hdr = Vec::new();
        push_obj_header(&mut child_hdr, "MyCurve", 1);
        let child_hdr_data = w.write_data(&child_hdr);
        let empty_data = w.write_data(&[]);
        let child_obj = w.write_group(&[empty_prop, empty_data]);
        let top_prop = w.write_group(&[]);
        let top_obj = w.write_group(&[top_prop, child_obj, child_hdr_data]);
        let bytes = w.finish(top_obj);

        let (reader, r_off) = OgawaReader::new(&bytes).unwrap();
        let meta = vec![String::new(), "schema=AbcGeom_Curves_v2".to_owned()];
        let mut scene = Scene::default();
        let mut warnings = Vec::new();
        walk_alembic_object(
            &reader,
            r_off,
            "",
            "",
            None,
            &meta,
            &[(1, 1.0)],
            0,
            &mut BTreeSet::new(),
            &mut 0,
            &mut scene,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut warnings,
        )
        .unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, Code::AlembicIgnored);
    }

    #[test]
    fn regression_362_export_extreme_i64_range_returns_limit_exceeded() {
        let mut reg = Registry::new();
        formora_core::operations::register(&mut reg).unwrap();
        let scene = Scene::default();
        let err = write_alembic_bytes(&reg, &scene, None, i64::MIN, 1, 24.0).unwrap_err();
        assert_eq!(err.code, Code::LimitExceeded);
    }

    #[test]
    fn regression_362_export_respects_nonzero_start_frame() {
        let mut reg = Registry::new();
        formora_core::operations::register(&mut reg).unwrap();
        let mut scene = Scene::default();
        let pts0 = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let pts1 = vec![[0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [0.0, 1.0, 5.0]];
        let faces = vec![vec![0u32, 1, 2]];
        let mut frames = Vec::new();
        for _ in 0..24 {
            frames.push(GeometryCacheFrameHandle::from_data(&pts0, &faces).unwrap());
        }
        frames.push(GeometryCacheFrameHandle::from_data(&pts1, &faces).unwrap());
        let topo = Mesh::from_faces(&pts0, &faces).unwrap();
        scene
            .mesh_assets
            .insert("m".into(), MeshHandle::from_topology(topo, None));
        scene.entities.insert(
            "e".into(),
            Entity {
                name: "e".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "m".into() },
                    material: None,
                },
            },
        );
        scene.geometry_caches.insert(
            "e".into(),
            GeometryCacheDoc {
                mesh: "m".into(),
                start_time: 0.0,
                fps: 24.0,
                frames,
            },
        );
        // Frame 25 (1-based) corresponds to t = 24 / 24 = 1.0s -> frame index 24 (z = 5.0).
        let (bytes, _, count) = write_alembic_bytes(&reg, &scene, None, 25, 25, 24.0).unwrap();
        assert_eq!(count, 1);
        let (reader, root_off) = OgawaReader::new(&bytes).unwrap();
        let root = reader.read_group(root_off).unwrap();
        let ChildRef::Group(top_off) = root[2] else {
            panic!("missing top");
        };
        let meta = match root[5] {
            ChildRef::Data(d) => parse_indexed_metadata(reader.read_data(d).unwrap()),
            _ => vec![String::new()],
        };
        let ts = match root[4] {
            ChildRef::Data(d) => parse_time_samplings(reader.read_data(d).unwrap()),
            _ => vec![(1, 1.0)],
        };
        let mut out_scene = Scene::default();
        walk_alembic_object(
            &reader,
            top_off,
            "",
            "",
            None,
            &meta,
            &ts,
            0,
            &mut BTreeSet::new(),
            &mut 0,
            &mut out_scene,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        let cache = out_scene.geometry_caches.values().next().unwrap();
        let z = cache.frames[0].get().unwrap().positions[0][2];
        assert!(
            (z - 5.0).abs() <= 1e-6,
            "expected z=5.0 at frame 25, got {z}"
        );
    }

    #[test]
    fn regression_362_non_finite_uv_returns_parse_error() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&f32::NAN.to_le_bytes());
        raw.extend_from_slice(&0.5f32.to_le_bytes());
        let err = decode_vec2f_payload(&raw).unwrap_err();
        assert_eq!(err.code, Code::AlembicParseError);
    }

    #[test]
    fn regression_362_decode_indices_rejects_oversized_array() {
        // Test via direct cap constant check using a slice whose len/4 > MAX_CACHE_VERTICES * 8?
        // Avoid allocating 64 MiB in a unit test: verify our helper rejects counts > MAX_INDEX_ELEMENTS.
        assert_eq!(
            check_index_count(MAX_CACHE_VERTICES * 8 + 1)
                .unwrap_err()
                .code,
            Code::LimitExceeded
        );
    }
}
