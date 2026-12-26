//! Canonical little-endian binary chunk asset encoding/decoding for PCG instances.
//! See `docs/pcg.md#binary-chunk-asset-format`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::pcg::{PCG_CHUNK_HEADER_LEN, PCG_CHUNK_MAGIC, PCG_INSTANCE_STRIDE};

/// One compact chunk-local PCG instance record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InstanceRecord {
    /// Position relative to chunk `f64` origin `[ox, oy, 0.0]`, stored as `f32`.
    pub position: [f32; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Instance scale `[sx, sy, sz]`.
    pub scale: [f32; 3],
    /// Index into `PcgGeneratedDoc::prototypes`.
    pub prototype_index: u32,
}

/// Sorts chunk instance records into canonical deterministic order independent of threads or merges.
pub fn sort_canonical(records: &mut [InstanceRecord]) {
    records.sort_by(|a, b| {
        a.position[0]
            .total_cmp(&b.position[0])
            .then_with(|| a.position[1].total_cmp(&b.position[1]))
            .then_with(|| a.position[2].total_cmp(&b.position[2]))
            .then_with(|| a.prototype_index.cmp(&b.prototype_index))
            .then_with(|| a.rotation[0].total_cmp(&b.rotation[0]))
            .then_with(|| a.rotation[1].total_cmp(&b.rotation[1]))
            .then_with(|| a.rotation[2].total_cmp(&b.rotation[2]))
            .then_with(|| a.rotation[3].total_cmp(&b.rotation[3]))
            .then_with(|| a.scale[0].total_cmp(&b.scale[0]))
            .then_with(|| a.scale[1].total_cmp(&b.scale[1]))
            .then_with(|| a.scale[2].total_cmp(&b.scale[2]))
    });
}

/// Encodes one PCG chunk into canonical little-endian binary bytes.
pub fn encode_chunk(
    origin: [f64; 3],
    prototype_count: u32,
    records: &[InstanceRecord],
) -> Result<Vec<u8>> {
    let count_u32 = u32::try_from(records.len()).map_err(|_| {
        Error::new(
            Code::PcgInstanceLimit,
            "",
            format!("chunk instance count {} exceeds u32::MAX", records.len()),
        )
    })?;
    let total_bytes = PCG_CHUNK_HEADER_LEN
        .checked_add(
            records
                .len()
                .checked_mul(PCG_INSTANCE_STRIDE)
                .ok_or_else(|| {
                    Error::new(Code::PcgInstanceLimit, "", "chunk byte size overflow")
                })?,
        )
        .ok_or_else(|| Error::new(Code::PcgInstanceLimit, "", "chunk byte size overflow"))?;

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(&PCG_CHUNK_MAGIC);
    out.extend_from_slice(&origin[0].to_le_bytes());
    out.extend_from_slice(&origin[1].to_le_bytes());
    out.extend_from_slice(&origin[2].to_le_bytes());
    out.extend_from_slice(&count_u32.to_le_bytes());
    out.extend_from_slice(&prototype_count.to_le_bytes());
    out.extend_from_slice(&0_u64.to_le_bytes());

    for r in records {
        for v in r.position {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in r.rotation {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in r.scale {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&r.prototype_index.to_le_bytes());
    }
    Ok(out)
}

/// Decodes one PCG chunk binary asset and verifies magic, length, and finite values.
pub fn decode_chunk(bytes: &[u8], label: &str) -> Result<([f64; 3], u32, Vec<InstanceRecord>)> {
    if bytes.len() < PCG_CHUNK_HEADER_LEN {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!(
                "{label}: truncated PCG chunk header ({} bytes)",
                bytes.len()
            ),
        ));
    }
    if bytes[..8] != PCG_CHUNK_MAGIC {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: invalid PCG chunk magic"),
        ));
    }
    let read_f64 = |off: usize| -> f64 {
        f64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ])
    };
    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let read_f32 = |off: usize| -> f32 {
        f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };

    let origin = [read_f64(8), read_f64(16), read_f64(24)];
    if !origin.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: non-finite chunk origin"),
        ));
    }
    let count = read_u32(32) as usize;
    let prototype_count = read_u32(36);
    let expected = count
        .checked_mul(PCG_INSTANCE_STRIDE)
        .and_then(|n| n.checked_add(PCG_CHUNK_HEADER_LEN))
        .ok_or_else(|| {
            Error::new(
                Code::ProjectCorrupt,
                "",
                format!("{label}: chunk record count overflows"),
            )
        })?;
    if bytes.len() != expected {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!(
                "{label}: expected {expected} bytes for {count} instances, got {}",
                bytes.len()
            ),
        ));
    }
    let mut records = Vec::with_capacity(count);
    let mut off = PCG_CHUNK_HEADER_LEN;
    for _ in 0..count {
        let position = [read_f32(off), read_f32(off + 4), read_f32(off + 8)];
        let rotation = [
            read_f32(off + 12),
            read_f32(off + 16),
            read_f32(off + 20),
            read_f32(off + 24),
        ];
        let scale = [read_f32(off + 28), read_f32(off + 32), read_f32(off + 36)];
        let prototype_index = read_u32(off + 40);
        if !position.iter().all(|v| v.is_finite())
            || !rotation.iter().all(|v| v.is_finite())
            || !scale.iter().all(|v| v.is_finite())
        {
            return Err(Error::new(
                Code::ProjectCorrupt,
                "",
                format!("{label}: chunk contains non-finite instance value"),
            ));
        }
        records.push(InstanceRecord {
            position,
            rotation,
            scale,
            prototype_index,
        });
        off += PCG_INSTANCE_STRIDE;
    }
    Ok((origin, prototype_count, records))
}
