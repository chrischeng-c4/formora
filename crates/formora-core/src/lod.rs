//! Content-addressed cluster LOD DAG asset (`FORLOD\0`) and scene metadata.
//! See `docs/lod.md`.
use crate::error::{Code, Error, quoted};
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene::{self, Scene, fail};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Magic bytes at the start of every `FORLOD\0` binary asset (8 bytes).
pub const LOD_MAGIC: &[u8; 8] = b"FORLOD\0\0";
/// Current binary format version.
pub const LOD_VERSION: u32 = 1;
/// Header byte size: magic(8) + version(4) + cluster_triangles(4) + source_mesh_asset(32)
/// + bounds_min(24) + bounds_max(24) + flags(4) + vertex_count(4) + group_count(4)
/// + cluster_count(4) + level_count(4) + triangle_count(4) = 120 bytes.
pub const LOD_HEADER_BYTES: usize = 120;
/// Serialized byte size of one [`LodVertex`]: pos(24) + normal(12) + uv(8).
pub const LOD_VERTEX_BYTES: usize = 44;
/// Serialized byte size of one [`LodGroup`]: level(4) + error(8) + center(24) + radius(8).
pub const LOD_GROUP_BYTES: usize = 44;
/// Serialized byte size of one [`LodCluster`]:
/// level(4) + self_group(4) + parent_group(4) + self_error(8) + self_center(24) + self_radius(8)
/// + parent_error(8) + parent_center(24) + parent_radius(8) + tri_offset(4) + tri_count(4).
pub const LOD_CLUSTER_BYTES: usize = 100;
/// Serialized byte size of one [`LodTriangle`]: v(12) + material_slot(4).
pub const LOD_TRIANGLE_BYTES: usize = 16;

/// Flag bit indicating the source mesh carried a corner UV layer.
pub const LOD_FLAG_HAS_UVS: u32 = 1 << 0;
/// Flag bit indicating the source mesh carried authored corner normals.
pub const LOD_FLAG_HAS_NORMALS: u32 = 1 << 1;

/// Minimum allowed `cluster_triangles` setting.
pub const MIN_CLUSTER_TRIANGLES: usize = 32;
/// Maximum allowed `cluster_triangles` setting.
pub const MAX_CLUSTER_TRIANGLES: usize = 256;
/// Default `cluster_triangles` setting.
pub const DEFAULT_CLUSTER_TRIANGLES: usize = 128;
/// Maximum supported base triangle count for cluster LOD construction.
pub const MAX_LOD_TRIANGLES: usize = 20_000_000;
/// Maximum worker-count hint accepted by `lod.build`.
pub const MAX_LOD_THREADS: u32 = 64;
/// Sentinel indicating no group or no material slot.
pub const NO_INDEX: u32 = u32::MAX;

/// Normalizes `-0.0` to `+0.0` so encoded bytes and hashes are canonical.
#[inline]
pub fn norm_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Normalizes `-0.0` to `+0.0` for `f32` attributes.
#[inline]
pub fn norm_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Bounding sphere in mesh-local metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LodSphere {
    pub center: [f64; 3],
    pub radius: f64,
}

impl LodSphere {
    /// Encloses two spheres with a tiny floating-point safety pad so triangle inequality holds.
    pub fn merge(a: Self, b: Self) -> Self {
        let dx = b.center[0] - a.center[0];
        let dy = b.center[1] - a.center[1];
        let dz = b.center[2] - a.center[2];
        let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
        if dist + b.radius <= a.radius {
            return a;
        }
        if dist + a.radius <= b.radius {
            return b;
        }
        let radius = 0.5 * (dist + a.radius + b.radius);
        let shift = if dist > 1e-30 {
            (radius - a.radius) / dist
        } else {
            0.0
        };
        let center = [
            norm_f64(a.center[0] + dx * shift),
            norm_f64(a.center[1] + dy * shift),
            norm_f64(a.center[2] + dz * shift),
        ];
        // Tiny relative pad guarantees `||center - a.center|| + a.radius <= radius` under rounding.
        let pad = 1e-12 * (1.0 + radius);
        Self {
            center,
            radius: norm_f64(radius + pad),
        }
    }
}

/// One unique vertex in the cluster LOD DAG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodVertex {
    pub position: [f64; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// One simplification group shared by sibling child clusters and their parent clusters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodGroup {
    pub level: u32,
    pub error: f64,
    pub sphere: LodSphere,
}

/// One cluster node in the LOD DAG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodCluster {
    pub level: u32,
    pub self_group: u32,
    pub parent_group: u32,
    pub self_error: f64,
    pub self_sphere: LodSphere,
    pub parent_error: f64,
    pub parent_sphere: LodSphere,
    pub tri_offset: u32,
    pub tri_count: u32,
}

/// One indexed triangle belonging to a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LodTriangle {
    pub v: [u32; 3],
    /// Material slot index, or [`NO_INDEX`] when unassigned.
    pub material_slot: u32,
}

/// Per-level summary reported by `lod.build` and `lod.info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LodLevelSummary {
    pub level: u32,
    pub clusters: usize,
    pub triangles: usize,
    pub min_error: f64,
    pub max_error: f64,
}

/// Decoded contents of a `FORLOD\0` binary cluster DAG asset.
#[derive(Debug, Clone, PartialEq)]
pub struct LodData {
    pub cluster_triangles: u32,
    pub source_mesh_asset: AssetId,
    pub bounds: [[f64; 3]; 2],
    pub flags: u32,
    pub level_count: u32,
    pub vertices: Vec<LodVertex>,
    pub groups: Vec<LodGroup>,
    pub clusters: Vec<LodCluster>,
    pub triangles: Vec<LodTriangle>,
}

fn corrupt(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("rebuild the cluster LOD asset with lod.build")
}

fn check_finite_f64_3(v: [f64; 3], path: &str, label: &str) -> operation::Result<()> {
    if !v.iter().all(|c| c.is_finite()) {
        return Err(corrupt(path, format!("non-finite {label} in LOD asset")));
    }
    Ok(())
}

fn check_finite_f32_slice(v: &[f32], path: &str, label: &str) -> operation::Result<()> {
    if !v.iter().all(|c| c.is_finite()) {
        return Err(corrupt(path, format!("non-finite {label} in LOD asset")));
    }
    Ok(())
}

fn put_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&norm_f64(v).to_le_bytes());
}

fn put_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&norm_f32(v).to_le_bytes());
}

fn read_u32(bytes: &[u8], cursor: &mut usize, path: &str) -> operation::Result<u32> {
    let end = cursor
        .checked_add(4)
        .ok_or_else(|| corrupt(path, "LOD asset offset overflow"))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| corrupt(path, "truncated LOD asset"))?;
    *cursor = end;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f32(bytes: &[u8], cursor: &mut usize, path: &str) -> operation::Result<f32> {
    Ok(f32::from_bits(read_u32(bytes, cursor, path)?))
}

fn read_f64(bytes: &[u8], cursor: &mut usize, path: &str) -> operation::Result<f64> {
    let end = cursor
        .checked_add(8)
        .ok_or_else(|| corrupt(path, "LOD asset offset overflow"))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| corrupt(path, "truncated LOD asset"))?;
    *cursor = end;
    Ok(f64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_f64_3(bytes: &[u8], cursor: &mut usize, path: &str) -> operation::Result<[f64; 3]> {
    Ok([
        read_f64(bytes, cursor, path)?,
        read_f64(bytes, cursor, path)?,
        read_f64(bytes, cursor, path)?,
    ])
}

impl LodData {
    /// Total triangles in level 0.
    pub fn base_triangles(&self) -> usize {
        self.clusters
            .iter()
            .filter(|c| c.level == 0)
            .map(|c| c.tri_count as usize)
            .sum()
    }

    /// Largest triangle count of any cluster across all levels.
    pub fn max_cluster_triangles(&self) -> usize {
        self.clusters
            .iter()
            .map(|c| c.tri_count as usize)
            .max()
            .unwrap_or(0)
    }

    /// Counts parent-child edges where `parent_error < child_error` or `parent_error` is NaN.
    pub fn monotonic_violations(&self) -> usize {
        let mut violations = 0usize;
        for c in &self.clusters {
            if c.parent_group != NO_INDEX {
                let p_err = self.groups[c.parent_group as usize].error;
                if !p_err.is_finite() || !c.self_error.is_finite() || p_err < c.self_error {
                    violations += 1;
                }
                if !c.parent_error.is_finite() || c.parent_error < c.self_error {
                    violations += 1;
                }
            } else if c.parent_error != f64::INFINITY {
                violations += 1;
            }
        }
        violations
    }

    /// Returns per-level cluster counts, triangle counts, and error bounds in ascending level order.
    pub fn level_summaries(&self) -> Vec<LodLevelSummary> {
        let count = self.level_count as usize;
        let mut clusters = vec![0usize; count];
        let mut triangles = vec![0usize; count];
        let mut min_err = vec![f64::INFINITY; count];
        let mut max_err = vec![0.0_f64; count];
        for c in &self.clusters {
            let l = c.level as usize;
            if l < count {
                clusters[l] += 1;
                triangles[l] += c.tri_count as usize;
                min_err[l] = min_err[l].min(c.self_error);
                max_err[l] = max_err[l].max(c.self_error);
            }
        }
        (0..count)
            .map(|l| LodLevelSummary {
                level: l as u32,
                clusters: clusters[l],
                triangles: triangles[l],
                min_error: if clusters[l] == 0 { 0.0 } else { min_err[l] },
                max_error: max_err[l],
            })
            .collect()
    }

    /// Encodes this DAG into canonical little-endian `FORLOD\0` bytes.
    pub fn encode(&self) -> operation::Result<Vec<u8>> {
        let ct = self.cluster_triangles as usize;
        if !(MIN_CLUSTER_TRIANGLES..=MAX_CLUSTER_TRIANGLES).contains(&ct) {
            return Err(Error::new(
                Code::InputInvalid,
                "/cluster_triangles",
                format!(
                    "cluster_triangles {ct} must be within {MIN_CLUSTER_TRIANGLES}..={MAX_CLUSTER_TRIANGLES}"
                ),
            ));
        }
        let vertex_count = u32::try_from(self.vertices.len())
            .map_err(|_| Error::new(Code::LimitExceeded, "", "LOD vertex count exceeds u32"))?;
        let group_count = u32::try_from(self.groups.len())
            .map_err(|_| Error::new(Code::LimitExceeded, "", "LOD group count exceeds u32"))?;
        let cluster_count = u32::try_from(self.clusters.len())
            .map_err(|_| Error::new(Code::LimitExceeded, "", "LOD cluster count exceeds u32"))?;
        let triangle_count = u32::try_from(self.triangles.len())
            .map_err(|_| Error::new(Code::LimitExceeded, "", "LOD triangle count exceeds u32"))?;

        let total_bytes = LOD_HEADER_BYTES
            .checked_add(
                self.vertices
                    .len()
                    .checked_mul(LOD_VERTEX_BYTES)
                    .ok_or_else(|| Error::new(Code::LimitExceeded, "", "LOD size overflow"))?,
            )
            .and_then(|n| {
                n.checked_add(
                    self.groups
                        .len()
                        .checked_mul(LOD_GROUP_BYTES)
                        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "LOD size overflow"))
                        .ok()?,
                )
            })
            .and_then(|n| {
                n.checked_add(
                    self.clusters
                        .len()
                        .checked_mul(LOD_CLUSTER_BYTES)
                        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "LOD size overflow"))
                        .ok()?,
                )
            })
            .and_then(|n| {
                n.checked_add(
                    self.triangles
                        .len()
                        .checked_mul(LOD_TRIANGLE_BYTES)
                        .ok_or_else(|| Error::new(Code::LimitExceeded, "", "LOD size overflow"))
                        .ok()?,
                )
            })
            .ok_or_else(|| Error::new(Code::LimitExceeded, "", "LOD asset byte size overflow"))?;

        if total_bytes as u64 > crate::project::MAX_ASSET_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                "",
                format!(
                    "LOD asset requires {total_bytes} bytes, exceeding limit {}",
                    crate::project::MAX_ASSET_BYTES
                ),
            ));
        }

        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(LOD_MAGIC);
        out.extend_from_slice(&LOD_VERSION.to_le_bytes());
        out.extend_from_slice(&self.cluster_triangles.to_le_bytes());
        out.extend_from_slice(self.source_mesh_asset.as_bytes());
        for c in self.bounds[0] {
            put_f64(&mut out, c);
        }
        for c in self.bounds[1] {
            put_f64(&mut out, c);
        }
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&vertex_count.to_le_bytes());
        out.extend_from_slice(&group_count.to_le_bytes());
        out.extend_from_slice(&cluster_count.to_le_bytes());
        out.extend_from_slice(&self.level_count.to_le_bytes());
        out.extend_from_slice(&triangle_count.to_le_bytes());
        debug_assert_eq!(out.len(), LOD_HEADER_BYTES);

        for v in &self.vertices {
            for c in v.position {
                put_f64(&mut out, c);
            }
            for c in v.normal {
                put_f32(&mut out, c);
            }
            for c in v.uv {
                put_f32(&mut out, c);
            }
        }
        for g in &self.groups {
            out.extend_from_slice(&g.level.to_le_bytes());
            put_f64(&mut out, g.error);
            for c in g.sphere.center {
                put_f64(&mut out, c);
            }
            put_f64(&mut out, g.sphere.radius);
        }
        for c in &self.clusters {
            out.extend_from_slice(&c.level.to_le_bytes());
            out.extend_from_slice(&c.self_group.to_le_bytes());
            out.extend_from_slice(&c.parent_group.to_le_bytes());
            put_f64(&mut out, c.self_error);
            for p in c.self_sphere.center {
                put_f64(&mut out, p);
            }
            put_f64(&mut out, c.self_sphere.radius);
            put_f64(&mut out, c.parent_error);
            for p in c.parent_sphere.center {
                put_f64(&mut out, p);
            }
            put_f64(&mut out, c.parent_sphere.radius);
            out.extend_from_slice(&c.tri_offset.to_le_bytes());
            out.extend_from_slice(&c.tri_count.to_le_bytes());
        }
        for t in &self.triangles {
            out.extend_from_slice(&t.v[0].to_le_bytes());
            out.extend_from_slice(&t.v[1].to_le_bytes());
            out.extend_from_slice(&t.v[2].to_le_bytes());
            out.extend_from_slice(&t.material_slot.to_le_bytes());
        }
        debug_assert_eq!(out.len(), total_bytes);
        Ok(out)
    }

    /// Decodes and validates a `FORLOD\0` binary asset, checking exact byte length and indices
    /// before allocating tables.
    pub fn decode(bytes: &[u8], path: &str) -> operation::Result<Self> {
        if bytes.len() < LOD_HEADER_BYTES {
            return Err(corrupt(path, "LOD asset header is truncated"));
        }
        if &bytes[..8] != LOD_MAGIC {
            return Err(corrupt(path, "LOD asset has invalid magic header"));
        }
        let mut cursor = 8usize;
        let version = read_u32(bytes, &mut cursor, path)?;
        if version != LOD_VERSION {
            return Err(corrupt(
                path,
                format!("unsupported LOD asset version {version}, expected {LOD_VERSION}"),
            ));
        }
        let cluster_triangles = read_u32(bytes, &mut cursor, path)?;
        if !(MIN_CLUSTER_TRIANGLES..=MAX_CLUSTER_TRIANGLES).contains(&(cluster_triangles as usize))
        {
            return Err(corrupt(
                path,
                format!("invalid cluster_triangles {cluster_triangles} in LOD asset"),
            ));
        }
        let mut src_hash = [0u8; 32];
        src_hash.copy_from_slice(&bytes[cursor..cursor + 32]);
        cursor += 32;
        let source_mesh_asset = AssetId::from_bytes(src_hash);

        let bounds_min = read_f64_3(bytes, &mut cursor, path)?;
        let bounds_max = read_f64_3(bytes, &mut cursor, path)?;
        check_finite_f64_3(bounds_min, path, "bounds_min")?;
        check_finite_f64_3(bounds_max, path, "bounds_max")?;

        let flags = read_u32(bytes, &mut cursor, path)?;
        let vertex_count = read_u32(bytes, &mut cursor, path)? as usize;
        let group_count = read_u32(bytes, &mut cursor, path)? as usize;
        let cluster_count = read_u32(bytes, &mut cursor, path)? as usize;
        let level_count = read_u32(bytes, &mut cursor, path)?;
        let triangle_count = read_u32(bytes, &mut cursor, path)? as usize;
        debug_assert_eq!(cursor, LOD_HEADER_BYTES);

        if vertex_count == 0 || cluster_count == 0 || level_count == 0 || triangle_count == 0 {
            return Err(corrupt(
                path,
                "LOD asset must have non-zero vertex, cluster, level, and triangle counts",
            ));
        }

        let expected = LOD_HEADER_BYTES
            .checked_add(
                vertex_count
                    .checked_mul(LOD_VERTEX_BYTES)
                    .ok_or_else(|| corrupt(path, "LOD vertex table size overflow"))?,
            )
            .and_then(|n| n.checked_add(group_count.checked_mul(LOD_GROUP_BYTES)?))
            .and_then(|n| n.checked_add(cluster_count.checked_mul(LOD_CLUSTER_BYTES)?))
            .and_then(|n| n.checked_add(triangle_count.checked_mul(LOD_TRIANGLE_BYTES)?))
            .ok_or_else(|| corrupt(path, "LOD section size overflow"))?;

        if bytes.len() != expected {
            return Err(corrupt(
                path,
                format!(
                    "LOD asset length mismatch: got {} bytes, expected {expected}",
                    bytes.len()
                ),
            ));
        }

        let mut vertices = Vec::with_capacity(vertex_count);
        for _ in 0..vertex_count {
            let position = read_f64_3(bytes, &mut cursor, path)?;
            check_finite_f64_3(position, path, "vertex position")?;
            let normal = [
                read_f32(bytes, &mut cursor, path)?,
                read_f32(bytes, &mut cursor, path)?,
                read_f32(bytes, &mut cursor, path)?,
            ];
            check_finite_f32_slice(&normal, path, "vertex normal")?;
            let uv = [
                read_f32(bytes, &mut cursor, path)?,
                read_f32(bytes, &mut cursor, path)?,
            ];
            check_finite_f32_slice(&uv, path, "vertex uv")?;
            vertices.push(LodVertex {
                position,
                normal,
                uv,
            });
        }

        let mut groups = Vec::with_capacity(group_count);
        for _ in 0..group_count {
            let level = read_u32(bytes, &mut cursor, path)?;
            let error = read_f64(bytes, &mut cursor, path)?;
            if !error.is_finite() || error < 0.0 {
                return Err(corrupt(path, "invalid group error in LOD asset"));
            }
            let center = read_f64_3(bytes, &mut cursor, path)?;
            check_finite_f64_3(center, path, "group sphere center")?;
            let radius = read_f64(bytes, &mut cursor, path)?;
            if !radius.is_finite() || radius < 0.0 {
                return Err(corrupt(path, "invalid group sphere radius in LOD asset"));
            }
            if level >= level_count {
                return Err(corrupt(path, "group level exceeds level_count"));
            }
            groups.push(LodGroup {
                level,
                error,
                sphere: LodSphere { center, radius },
            });
        }

        let mut clusters = Vec::with_capacity(cluster_count);
        for _ in 0..cluster_count {
            let level = read_u32(bytes, &mut cursor, path)?;
            let self_group = read_u32(bytes, &mut cursor, path)?;
            let parent_group = read_u32(bytes, &mut cursor, path)?;
            let self_error = read_f64(bytes, &mut cursor, path)?;
            let self_center = read_f64_3(bytes, &mut cursor, path)?;
            let self_radius = read_f64(bytes, &mut cursor, path)?;
            let parent_error = read_f64(bytes, &mut cursor, path)?;
            let parent_center = read_f64_3(bytes, &mut cursor, path)?;
            let parent_radius = read_f64(bytes, &mut cursor, path)?;
            let tri_offset = read_u32(bytes, &mut cursor, path)?;
            let tri_count = read_u32(bytes, &mut cursor, path)?;

            if level >= level_count {
                return Err(corrupt(path, "cluster level exceeds level_count"));
            }
            if self_group != NO_INDEX && (self_group as usize) >= group_count {
                return Err(corrupt(path, "cluster self_group out of bounds"));
            }
            if parent_group != NO_INDEX && (parent_group as usize) >= group_count {
                return Err(corrupt(path, "cluster parent_group out of bounds"));
            }
            if !self_error.is_finite() || self_error < 0.0 {
                return Err(corrupt(path, "invalid cluster self_error in LOD asset"));
            }
            check_finite_f64_3(self_center, path, "cluster self_sphere center")?;
            if !self_radius.is_finite() || self_radius < 0.0 {
                return Err(corrupt(path, "invalid cluster self_sphere radius"));
            }
            if parent_group == NO_INDEX {
                if parent_error != f64::INFINITY {
                    return Err(corrupt(path, "root cluster parent_error must be +infinity"));
                }
            } else if !parent_error.is_finite() || parent_error < 0.0 {
                return Err(corrupt(path, "invalid cluster parent_error in LOD asset"));
            }
            check_finite_f64_3(parent_center, path, "cluster parent_sphere center")?;
            if !parent_radius.is_finite() || parent_radius < 0.0 {
                return Err(corrupt(path, "invalid cluster parent_sphere radius"));
            }
            let tri_end = (tri_offset as usize)
                .checked_add(tri_count as usize)
                .ok_or_else(|| corrupt(path, "cluster triangle range overflow"))?;
            if tri_end > triangle_count {
                return Err(corrupt(path, "cluster triangle range out of bounds"));
            }
            if tri_count == 0 {
                return Err(corrupt(path, "LOD cluster has zero triangles"));
            }
            if tri_count as usize > cluster_triangles as usize {
                return Err(corrupt(path, "cluster exceeds cluster_triangles limit"));
            }
            clusters.push(LodCluster {
                level,
                self_group,
                parent_group,
                self_error,
                self_sphere: LodSphere {
                    center: self_center,
                    radius: self_radius,
                },
                parent_error,
                parent_sphere: LodSphere {
                    center: parent_center,
                    radius: parent_radius,
                },
                tri_offset,
                tri_count,
            });
        }

        let mut triangles = Vec::with_capacity(triangle_count);
        for _ in 0..triangle_count {
            let v0 = read_u32(bytes, &mut cursor, path)?;
            let v1 = read_u32(bytes, &mut cursor, path)?;
            let v2 = read_u32(bytes, &mut cursor, path)?;
            let material_slot = read_u32(bytes, &mut cursor, path)?;
            if (v0 as usize) >= vertex_count
                || (v1 as usize) >= vertex_count
                || (v2 as usize) >= vertex_count
            {
                return Err(corrupt(path, "LOD triangle vertex index out of bounds"));
            }
            triangles.push(LodTriangle {
                v: [v0, v1, v2],
                material_slot,
            });
        }

        Ok(Self {
            cluster_triangles,
            source_mesh_asset,
            bounds: [bounds_min, bounds_max],
            flags,
            level_count,
            vertices,
            groups,
            clusters,
            triangles,
        })
    }
}

#[derive(Debug)]
struct LodShared {
    id: AssetId,
    data: OnceLock<operation::Result<LodData>>,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

/// Content-addressed lazy handle to a `FORLOD\0` asset stored in `assets/<sha256>`.
#[derive(Debug, Clone)]
pub struct LodHandle(Arc<LodShared>);

impl LodHandle {
    /// Encodes `data` into a canonical in-memory handle ready to be saved with the project.
    pub fn from_data(data: LodData) -> operation::Result<Self> {
        let bytes = data.encode()?;
        let id = AssetId::of(&bytes);
        let arc_bytes: Arc<[u8]> = bytes.into();
        Ok(Self(Arc::new(LodShared {
            id,
            data: OnceLock::from(Ok(data)),
            bytes: OnceLock::from(arc_bytes),
            folder: None,
        })))
    }

    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(LodShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(LodShared {
            id,
            data: OnceLock::new(),
            bytes: OnceLock::new(),
            folder: None,
        }))
    }

    /// SHA-256 content ID of the encoded `FORLOD\0` asset.
    pub fn id(&self) -> AssetId {
        self.0.id
    }

    /// Returns the decoded [`LodData`], loading and verifying `assets/<id>` lazily if needed.
    pub fn get(&self) -> operation::Result<&LodData> {
        let res = self.0.data.get_or_init(|| {
            let Some(folder) = self.0.folder.as_deref() else {
                return Err(corrupt(
                    &assets::place(&self.0.id),
                    "LOD asset is not loaded",
                ));
            };
            let bytes = assets::read(folder, &self.0.id)?;
            LodData::decode(&bytes, &assets::place(&self.0.id))
        });
        res.as_ref().map_err(Clone::clone)
    }

    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for LodHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for LodHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for LodHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for LodHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("LodAssetId")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "description": "64-character lowercase SHA-256 hex ID of a FORLOD binary asset."
        })
    }
}

/// Metadata stored in `project.json` under `lod_assets[mesh_id]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LodEntry {
    /// SHA-256 hex digest of the source mesh asset when this LOD was built.
    pub source_mesh_asset: String,
    /// Configured maximum triangles per cluster (`32..=256`).
    pub cluster_triangles: u32,
    /// Total DAG levels (`>= 1`).
    pub levels: u32,
    /// Total clusters across all levels.
    pub clusters: u32,
    /// Level-0 triangle count.
    pub base_triangles: u64,
    /// Content-addressed `FORLOD\0` asset handle.
    pub asset: LodHandle,
}

/// Checks that `entry` still matches the current source mesh asset SHA-256.
pub fn check_not_stale(
    mesh_id: &str,
    current_mesh_asset: &AssetId,
    entry: &LodEntry,
) -> operation::Result<()> {
    let current = current_mesh_asset.to_string();
    if entry.source_mesh_asset != current {
        return Err(Error::new(
            Code::LodStale,
            "/mesh",
            format!(
                "cluster LOD for mesh {} is stale because the mesh asset changed",
                quoted(mesh_id)
            ),
        )
        .hint("rebuild the cluster LOD with lod.build"));
    }
    Ok(())
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validates one `lod_assets` entry inside `Scene::validate` / `delta::validate`.
///
/// Intentionally permits stale `source_mesh_asset` so projects remain inspectable and
/// rebuildable via `lod.build` (`lod.info` and `lod.cut` report `lod.stale`).
pub(crate) fn validate_entry(scene: &Scene, mesh_id: &str, entry: &LodEntry) -> scene::Result<()> {
    if !scene.mesh_assets.contains_key(mesh_id) {
        return fail(format!(
            "lod_assets refers to missing mesh asset: {mesh_id}"
        ));
    }
    if !is_sha256_hex(&entry.source_mesh_asset) {
        return fail(format!(
            "lod_assets/{mesh_id}: source_mesh_asset must be 64 lowercase hex chars"
        ));
    }
    if !(MIN_CLUSTER_TRIANGLES..=MAX_CLUSTER_TRIANGLES)
        .contains(&(entry.cluster_triangles as usize))
    {
        return fail(format!(
            "lod_assets/{mesh_id}: cluster_triangles must be within {MIN_CLUSTER_TRIANGLES}..={MAX_CLUSTER_TRIANGLES}"
        ));
    }
    if entry.levels == 0 || entry.clusters == 0 || entry.base_triangles == 0 {
        return fail(format!(
            "lod_assets/{mesh_id}: levels, clusters, and base_triangles must be positive"
        ));
    }
    Ok(())
}

pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (mesh_id, entry) in &scene.lod_assets {
        validate_entry(scene, mesh_id, entry)?;
    }
    Ok(())
}

/// Attaches the project folder to every detached [`LodHandle`] on `scene`.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    if scene.lod_assets.is_empty() {
        return;
    }
    for entry in scene.lod_assets.values_mut() {
        if entry.asset.0.folder.is_none() && entry.asset.0.bytes.get().is_none() {
            entry.asset = LodHandle::stored(Arc::clone(folder), entry.asset.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_lod() -> LodData {
        LodData {
            cluster_triangles: 64,
            source_mesh_asset: AssetId::of(b"source-mesh"),
            bounds: [[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]],
            flags: LOD_FLAG_HAS_UVS,
            level_count: 2,
            vertices: vec![
                LodVertex {
                    position: [-0.0, 0.0, 1.0],
                    normal: [0.0, -0.0, 1.0],
                    uv: [0.0, 0.5],
                },
                LodVertex {
                    position: [1.0, 0.0, 0.0],
                    normal: [1.0, 0.0, 0.0],
                    uv: [0.5, 0.5],
                },
                LodVertex {
                    position: [0.0, 1.0, 0.0],
                    normal: [0.0, 1.0, 0.0],
                    uv: [1.0, 0.5],
                },
            ],
            groups: vec![LodGroup {
                level: 0,
                error: 0.05,
                sphere: LodSphere {
                    center: [0.0, 0.0, 0.0],
                    radius: 1.5,
                },
            }],
            clusters: vec![
                LodCluster {
                    level: 0,
                    self_group: NO_INDEX,
                    parent_group: 0,
                    self_error: 0.0,
                    self_sphere: LodSphere {
                        center: [0.0, 0.0, 0.0],
                        radius: 1.0,
                    },
                    parent_error: 0.05,
                    parent_sphere: LodSphere {
                        center: [0.0, 0.0, 0.0],
                        radius: 1.5,
                    },
                    tri_offset: 0,
                    tri_count: 1,
                },
                LodCluster {
                    level: 1,
                    self_group: 0,
                    parent_group: NO_INDEX,
                    self_error: 0.05,
                    self_sphere: LodSphere {
                        center: [0.0, 0.0, 0.0],
                        radius: 1.5,
                    },
                    parent_error: f64::INFINITY,
                    parent_sphere: LodSphere {
                        center: [0.0, 0.0, 0.0],
                        radius: 1.5,
                    },
                    tri_offset: 0,
                    tri_count: 1,
                },
            ],
            triangles: vec![LodTriangle {
                v: [0, 1, 2],
                material_slot: NO_INDEX,
            }],
        }
    }

    #[test]
    fn encode_decode_round_trip_is_canonical() {
        let lod = sample_lod();
        let bytes1 = lod.encode().unwrap();
        let decoded = LodData::decode(&bytes1, "assets/test").unwrap();
        let bytes2 = decoded.encode().unwrap();
        assert_eq!(bytes1, bytes2);
        assert_eq!(decoded.base_triangles(), 1);
        assert_eq!(decoded.max_cluster_triangles(), 1);
        assert_eq!(decoded.monotonic_violations(), 0);
        assert_eq!(decoded.level_summaries().len(), 2);
    }

    #[test]
    fn decode_rejects_bad_magic_and_truncation() {
        let mut bytes = sample_lod().encode().unwrap();
        assert_eq!(
            LodData::decode(&bytes[..16], "test").unwrap_err().code,
            Code::ProjectCorrupt
        );
        bytes[0] = b'X';
        assert_eq!(
            LodData::decode(&bytes, "test").unwrap_err().code,
            Code::ProjectCorrupt
        );
    }

    #[test]
    fn review_decode_rejects_empty_dag_and_zero_tri_cluster() {
        // Craft minimal 120-byte headers with zero counts.
        for field_offset in [100usize, 108, 112, 116] {
            let mut bytes = vec![0u8; LOD_HEADER_BYTES];
            bytes[..8].copy_from_slice(LOD_MAGIC);
            bytes[8..12].copy_from_slice(&LOD_VERSION.to_le_bytes());
            bytes[12..16].copy_from_slice(&64u32.to_le_bytes());
            bytes[100..104].copy_from_slice(&3u32.to_le_bytes()); // vertex_count
            bytes[108..112].copy_from_slice(&1u32.to_le_bytes()); // cluster_count
            bytes[112..116].copy_from_slice(&1u32.to_le_bytes()); // level_count
            bytes[116..120].copy_from_slice(&1u32.to_le_bytes()); // triangle_count
            bytes[field_offset..field_offset + 4].copy_from_slice(&0u32.to_le_bytes());
            assert_eq!(
                LodData::decode(&bytes, "empty").unwrap_err().code,
                Code::ProjectCorrupt,
                "expected reject for zeroed header field at offset {field_offset}"
            );
        }

        // Valid layout except cluster 0 has tri_count == 0.
        let mut lod = sample_lod();
        lod.clusters[0].tri_count = 0;
        let bytes = lod.encode().unwrap();
        assert_eq!(
            LodData::decode(&bytes, "zero-tri").unwrap_err().code,
            Code::ProjectCorrupt
        );
    }

    #[test]
    fn merged_sphere_encloses_both_inputs() {
        let a = LodSphere {
            center: [0.0, 0.0, 0.0],
            radius: 1.0,
        };
        let b = LodSphere {
            center: [2.0, 1.0, -0.5],
            radius: 0.75,
        };
        let m = LodSphere::merge(a, b);
        for s in [a, b] {
            let d = libm::sqrt(
                (m.center[0] - s.center[0]).powi(2)
                    + (m.center[1] - s.center[1]).powi(2)
                    + (m.center[2] - s.center[2]).powi(2),
            );
            assert!(d + s.radius <= m.radius + 1e-12);
        }
    }
}
