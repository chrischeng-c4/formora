//! Clean-room AOUSD uncompressed, 64-byte-aligned `.usdz` ZIP archive reader and writer.
//!
//! Format rules (AOUSD / Pixar USDZ specification):
//! - Compression method is strictly `0` (`STORE`, uncompressed).
//! - Every entry's payload data starts at a byte offset divisible by `64`, padded via a
//!   local-file-header extra field with header ID `0x1986` when needed.
//! - DOS modification time and date are fixed to `0` so repeated exports are bit-identical.
//! - IEEE 802.3 CRC-32 (`0xEDB88320`) is written and verified on read.
//! - Archives are parsed strictly in memory; nothing is extracted to disk.
use formora_core::error::{Code, Error, quoted};

/// Magic header for OpenUSD binary crate (`.usdc`) files.
pub const USDC_MAGIC: &[u8; 8] = b"PXR-USDC";
/// Required byte alignment for every entry's payload inside a `.usdz` archive.
pub const ALIGNMENT: usize = 64;
/// Extra-field header ID reserved for padding inside `.usdz` local headers.
pub const EXTRA_FIELD_TAG: u16 = 0x1986;
/// Maximum input archive size (256 MiB).
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total uncompressed payload size across all entries (1 GiB).
pub const MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum number of entries allowed in a single `.usdz` archive.
pub const MAX_ENTRIES: usize = 65_535;

const LFH_SIG: u32 = 0x0403_4b50;
const CDH_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const LFH_FIXED_LEN: usize = 30;
const CDH_FIXED_LEN: usize = 46;
const EOCD_FIXED_LEN: usize = 22;
const MAX_EOCD_COMMENT: usize = 65_535;
const ZIP_VERSION: u16 = 20;
const METHOD_STORE: u16 = 0;
const UNIX_FILE_TYPE_MASK: u32 = 0o170_000;
const UNIX_SYMLINK: u32 = 0o120_000;

/// Precomputed IEEE 802.3 reflected CRC-32 lookup table.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute the IEEE 802.3 CRC-32 checksum of `bytes`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// One decoded in-memory entry from a `.usdz` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsdzEntry {
    pub name: String,
    pub data: Vec<u8>,
}

fn read_u16(bytes: &[u8], offset: usize, err_path: &str) -> Result<u16, Error> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| Error::new(Code::UsdParseError, err_path, "USDZ header offset overflow"))?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        Error::new(
            Code::UsdParseError,
            err_path,
            "truncated USDZ archive header",
        )
    })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize, err_path: &str) -> Result<u32, Error> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| Error::new(Code::UsdParseError, err_path, "USDZ header offset overflow"))?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        Error::new(
            Code::UsdParseError,
            err_path,
            "truncated USDZ archive header",
        )
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Validate a `.usdz` member path against traversal, absolute prefixes, backslashes, and NULs.
pub fn validate_member_path(name: &str, err_path: &str) -> Result<(), Error> {
    let fail = |reason: &str| {
        Err(Error::new(
            Code::UsdUnsafePath,
            err_path,
            format!("unsafe USDZ member path {}: {reason}", quoted(name)),
        )
        .hint("USDZ member paths must be relative POSIX paths without '..' or backslashes"))
    };
    if name.is_empty() {
        return fail("empty path");
    }
    if name.contains('\0') {
        return fail("contains NUL byte");
    }
    if name.starts_with('/') {
        return fail("absolute path");
    }
    if name.contains('\\') {
        return fail("contains backslash");
    }
    let b = name.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return fail("contains drive prefix");
    }
    for segment in name.split('/') {
        if segment == ".." {
            return fail("contains parent traversal '..'");
        }
        if segment.is_empty() || segment == "." {
            return fail("contains empty or '.' segment");
        }
    }
    Ok(())
}

/// Write a deterministic uncompressed `.usdz` archive with 64-byte-aligned entry payloads.
pub fn write_usdz(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, Error> {
    if entries.is_empty() {
        return Err(Error::new(
            Code::UsdInvalidRequest,
            "/output",
            "cannot write an empty USDZ archive",
        ));
    }
    if entries.len() > MAX_ENTRIES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/output",
            format!(
                "USDZ archive has {} entries; limit is {MAX_ENTRIES}",
                entries.len()
            ),
        ));
    }

    let mut total_payload = 0u64;
    for &(name, data) in entries {
        validate_member_path(name, "/output")?;
        if name.len() > u16::MAX as usize {
            return Err(Error::new(
                Code::LimitExceeded,
                "/output",
                format!("USDZ member name {} exceeds 65535 bytes", quoted(name)),
            ));
        }
        if data.len() > u32::MAX as usize {
            return Err(Error::new(
                Code::LimitExceeded,
                "/output",
                format!("USDZ member {} exceeds 4 GiB limit", quoted(name)),
            ));
        }
        total_payload = total_payload
            .checked_add(data.len() as u64)
            .ok_or_else(|| {
                Error::new(Code::LimitExceeded, "/output", "USDZ total size overflow")
            })?;
        if total_payload > MAX_EXPANDED_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                "/output",
                format!("USDZ total payload exceeds {MAX_EXPANDED_BYTES} bytes"),
            ));
        }
    }

    let mut out = Vec::new();
    let mut cd = Vec::new();

    for &(name, data) in entries {
        let name_b = name.as_bytes();
        let lfh_offset_u32 = u32::try_from(out.len()).map_err(|_| {
            Error::new(
                Code::LimitExceeded,
                "/output",
                "USDZ archive exceeds 4 GiB non-ZIP64 offset limit",
            )
        })?;

        let header_end = out
            .len()
            .checked_add(LFH_FIXED_LEN)
            .and_then(|v| v.checked_add(name_b.len()))
            .ok_or_else(|| {
                Error::new(Code::LimitExceeded, "/output", "USDZ header size overflow")
            })?;
        let pad_extra_len = if header_end % ALIGNMENT == 0 {
            0usize
        } else {
            let rem = (ALIGNMENT - ((header_end + 4) % ALIGNMENT)) % ALIGNMENT;
            4 + rem
        };

        let crc = crc32(data);
        let size_u32 = data.len() as u32;
        let name_len_u16 = name_b.len() as u16;
        let extra_len_u16 = pad_extra_len as u16;

        // Local file header (30 bytes + name + optional 0x1986 alignment extra field).
        out.extend_from_slice(&LFH_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // general purpose flags
        out.extend_from_slice(&METHOD_STORE.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size_u32.to_le_bytes()); // compressed size
        out.extend_from_slice(&size_u32.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&name_len_u16.to_le_bytes());
        out.extend_from_slice(&extra_len_u16.to_le_bytes());
        out.extend_from_slice(name_b);
        if pad_extra_len >= 4 {
            let pad_data_len = (pad_extra_len - 4) as u16;
            out.extend_from_slice(&EXTRA_FIELD_TAG.to_le_bytes());
            out.extend_from_slice(&pad_data_len.to_le_bytes());
            out.resize(out.len() + usize::from(pad_data_len), 0);
        }
        out.extend_from_slice(data);

        // Central directory header (46 bytes + name).
        cd.extend_from_slice(&CDH_SIG.to_le_bytes());
        cd.extend_from_slice(&ZIP_VERSION.to_le_bytes()); // version made by
        cd.extend_from_slice(&ZIP_VERSION.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&METHOD_STORE.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS mod time
        cd.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS mod date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&size_u32.to_le_bytes());
        cd.extend_from_slice(&size_u32.to_le_bytes());
        cd.extend_from_slice(&name_len_u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal file attributes
        cd.extend_from_slice(&0u32.to_le_bytes()); // external file attributes
        cd.extend_from_slice(&lfh_offset_u32.to_le_bytes());
        cd.extend_from_slice(name_b);
    }

    let cd_offset_u32 = u32::try_from(out.len()).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "/output",
            "USDZ archive exceeds 4 GiB non-ZIP64 central directory offset limit",
        )
    })?;
    let cd_size_u32 = u32::try_from(cd.len()).map_err(|_| {
        Error::new(
            Code::LimitExceeded,
            "/output",
            "USDZ central directory exceeds 4 GiB limit",
        )
    })?;
    let entry_count_u16 = entries.len() as u16;

    out.extend_from_slice(&cd);
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with central dir
    out.extend_from_slice(&entry_count_u16.to_le_bytes());
    out.extend_from_slice(&entry_count_u16.to_le_bytes());
    out.extend_from_slice(&cd_size_u32.to_le_bytes());
    out.extend_from_slice(&cd_offset_u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    Ok(out)
}

/// Parse and validate an uncompressed `.usdz` archive strictly in memory.
pub fn read_usdz(bytes: &[u8], err_path: &str) -> Result<Vec<UsdzEntry>, Error> {
    if bytes.starts_with(USDC_MAGIC) {
        return Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            "binary USD crate format (PXR-USDC) is not supported",
        )
        .hint("convert the file to ASCII .usda or uncompressed .usdz"));
    }
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!(
                "USDZ file is {} bytes; limit is {MAX_INPUT_BYTES} bytes",
                bytes.len()
            ),
        ));
    }
    if bytes.len() < EOCD_FIXED_LEN {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            "truncated USDZ archive: missing end-of-central-directory record",
        ));
    }

    // Search backwards for End of Central Directory record.
    let min_eocd_pos = bytes
        .len()
        .saturating_sub(EOCD_FIXED_LEN + MAX_EOCD_COMMENT);
    let max_eocd_pos = bytes.len() - EOCD_FIXED_LEN;
    let mut eocd_pos = None;
    for pos in (min_eocd_pos..=max_eocd_pos).rev() {
        if bytes[pos..pos + 4] == EOCD_SIG.to_le_bytes() {
            let comment_len = usize::from(read_u16(bytes, pos + 20, err_path)?);
            if pos + EOCD_FIXED_LEN + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos.ok_or_else(|| {
        Error::new(
            Code::UsdParseError,
            err_path,
            "invalid USDZ archive: end-of-central-directory signature not found",
        )
    })?;

    let disk_num = read_u16(bytes, eocd_pos + 4, err_path)?;
    let cd_disk = read_u16(bytes, eocd_pos + 6, err_path)?;
    let disk_entries = read_u16(bytes, eocd_pos + 8, err_path)?;
    let total_entries = read_u16(bytes, eocd_pos + 10, err_path)?;
    let cd_size = read_u32(bytes, eocd_pos + 12, err_path)? as usize;
    let cd_offset = read_u32(bytes, eocd_pos + 16, err_path)? as usize;

    if disk_num != 0 || cd_disk != 0 || disk_entries != total_entries {
        return Err(Error::new(
            Code::UsdUnsupportedFeature,
            err_path,
            "multi-disk USDZ archives are not supported",
        ));
    }
    let cd_end = cd_offset.checked_add(cd_size).ok_or_else(|| {
        Error::new(
            Code::UsdParseError,
            err_path,
            "USDZ central directory offset overflow",
        )
    })?;
    if cd_end > eocd_pos {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            "USDZ central directory extends past end of archive",
        ));
    }
    let min_cd_size = u64::from(total_entries).saturating_mul(CDH_FIXED_LEN as u64);
    if min_cd_size > cd_size as u64 {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            format!(
                "USDZ central directory ({cd_size} bytes) is too small for declared entry count {total_entries}"
            ),
        ));
    }

    let mut entries = Vec::with_capacity(usize::from(total_entries));
    let mut cd_cursor = cd_offset;
    let mut total_expanded = 0u64;

    for idx in 0..usize::from(total_entries) {
        let sig = read_u32(bytes, cd_cursor, err_path)?;
        if sig != CDH_SIG {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!("invalid USDZ central directory signature at entry {idx}"),
            ));
        }
        let method = read_u16(bytes, cd_cursor + 10, err_path)?;
        let cd_crc = read_u32(bytes, cd_cursor + 16, err_path)?;
        let cd_comp_size = read_u32(bytes, cd_cursor + 20, err_path)? as u64;
        let cd_uncomp_size = read_u32(bytes, cd_cursor + 24, err_path)? as u64;
        let name_len = usize::from(read_u16(bytes, cd_cursor + 28, err_path)?);
        let extra_len = usize::from(read_u16(bytes, cd_cursor + 30, err_path)?);
        let comment_len = usize::from(read_u16(bytes, cd_cursor + 32, err_path)?);
        let ext_attr = read_u32(bytes, cd_cursor + 38, err_path)?;
        let lfh_offset = read_u32(bytes, cd_cursor + 42, err_path)? as usize;

        let name_start = cd_cursor + CDH_FIXED_LEN;
        let name_end = name_start.checked_add(name_len).ok_or_else(|| {
            Error::new(Code::UsdParseError, err_path, "USDZ member name overflow")
        })?;
        let next_cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| {
                Error::new(
                    Code::UsdParseError,
                    err_path,
                    "USDZ central directory entry overflow",
                )
            })?;
        if next_cursor > cd_end {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                "truncated USDZ central directory entry",
            ));
        }

        let name_bytes = &bytes[name_start..name_end];
        let name = std::str::from_utf8(name_bytes).map_err(|_| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!("non-UTF-8 member name in USDZ archive at entry {idx}"),
            )
        })?;

        if (ext_attr >> 16) & UNIX_FILE_TYPE_MASK == UNIX_SYMLINK {
            return Err(Error::new(
                Code::UsdUnsafePath,
                err_path,
                format!("USDZ member {} is a symlink", quoted(name)),
            ));
        }
        validate_member_path(name, err_path)?;

        if method != METHOD_STORE {
            return Err(Error::new(
                Code::UsdUnsupportedFeature,
                err_path,
                format!(
                    "USDZ member {} uses compression method {method}; only uncompressed STORE (0) is supported",
                    quoted(name)
                ),
            ));
        }
        if cd_comp_size != cd_uncomp_size {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "USDZ member {} has mismatched compressed ({cd_comp_size}) and uncompressed ({cd_uncomp_size}) sizes",
                    quoted(name)
                ),
            ));
        }
        total_expanded = total_expanded.checked_add(cd_uncomp_size).ok_or_else(|| {
            Error::new(Code::LimitExceeded, err_path, "USDZ expanded size overflow")
        })?;
        if total_expanded > MAX_EXPANDED_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                err_path,
                format!("USDZ expanded size exceeds {MAX_EXPANDED_BYTES}-byte limit"),
            ));
        }

        // Verify matching local file header.
        let lfh_sig = read_u32(bytes, lfh_offset, err_path)?;
        if lfh_sig != LFH_SIG {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "invalid USDZ local file header signature for member {}",
                    quoted(name)
                ),
            ));
        }
        let lfh_method = read_u16(bytes, lfh_offset + 8, err_path)?;
        let lfh_crc = read_u32(bytes, lfh_offset + 14, err_path)?;
        let lfh_comp_size = read_u32(bytes, lfh_offset + 18, err_path)? as u64;
        let lfh_uncomp_size = read_u32(bytes, lfh_offset + 22, err_path)? as u64;
        let lfh_name_len = usize::from(read_u16(bytes, lfh_offset + 26, err_path)?);
        let lfh_extra_len = usize::from(read_u16(bytes, lfh_offset + 28, err_path)?);

        if lfh_method != METHOD_STORE {
            return Err(Error::new(
                Code::UsdUnsupportedFeature,
                err_path,
                format!(
                    "USDZ local header for {} uses compression method {lfh_method}; only STORE (0) is supported",
                    quoted(name)
                ),
            ));
        }
        let lfh_name_start = lfh_offset.checked_add(LFH_FIXED_LEN).ok_or_else(|| {
            Error::new(Code::UsdParseError, err_path, "USDZ local header overflow")
        })?;
        let lfh_name_end = lfh_name_start.checked_add(lfh_name_len).ok_or_else(|| {
            Error::new(Code::UsdParseError, err_path, "USDZ local header overflow")
        })?;
        let data_start = lfh_name_end.checked_add(lfh_extra_len).ok_or_else(|| {
            Error::new(Code::UsdParseError, err_path, "USDZ local header overflow")
        })?;
        if lfh_name_end > cd_offset {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!("truncated USDZ local header for member {}", quoted(name)),
            ));
        }
        if &bytes[lfh_name_start..lfh_name_end] != name_bytes {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "USDZ local header name does not match central directory for {}",
                    quoted(name)
                ),
            ));
        }
        if lfh_comp_size != cd_comp_size || lfh_uncomp_size != cd_uncomp_size {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "USDZ local header size mismatch for member {}",
                    quoted(name)
                ),
            ));
        }
        let data_len = usize::try_from(cd_uncomp_size).map_err(|_| {
            Error::new(
                Code::LimitExceeded,
                err_path,
                format!("USDZ member {} exceeds addressable size", quoted(name)),
            )
        })?;
        let data_end = data_start.checked_add(data_len).ok_or_else(|| {
            Error::new(Code::UsdParseError, err_path, "USDZ payload size overflow")
        })?;
        if data_end > cd_offset {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!("truncated USDZ payload for member {}", quoted(name)),
            ));
        }
        let payload = &bytes[data_start..data_end];
        let computed = crc32(payload);
        if computed != cd_crc || computed != lfh_crc {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "CRC-32 mismatch for USDZ member {}: expected {cd_crc:#010x}, got {computed:#010x}",
                    quoted(name)
                ),
            ));
        }
        entries.push(UsdzEntry {
            name: name.to_owned(),
            data: payload.to_vec(),
        });
        cd_cursor = next_cursor;
    }

    if cd_cursor != cd_end {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            "trailing bytes in USDZ central directory",
        ));
    }
    Ok(entries)
}
