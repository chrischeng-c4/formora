//! Authored fracture configuration, content-addressed `FFRC` piece/link storage,
//! validation, and deterministic data hashing. See `docs/fracture.md`.
use crate::error::{Code, Error};
use crate::operation::Result;
use crate::references::{Named, Referrer};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Minimum allowed fracture piece count.
pub const MIN_FRACTURE_PIECES: usize = 2;
/// Maximum allowed fracture piece count.
pub const MAX_FRACTURE_PIECES: usize = 5_000;
/// Default link break strength in N·s.
pub const DEFAULT_FRACTURE_STRENGTH: f64 = 500.0;
/// Default piece material density in kg/m³.
pub const DEFAULT_FRACTURE_DENSITY: f64 = 1_000.0;
/// Magic bytes for a Formora Fracture asset.
pub const FRACTURE_MAGIC: &[u8; 4] = b"FFRC";
/// Binary format version for `FFRC` assets.
pub const FRACTURE_FORMAT_VERSION: u32 = 1;
/// Header size in bytes (magic 4 + version 4 + reserved 4 + payload_len 8 + sha256 32).
pub const FRACTURE_HEADER_BYTES: usize = 52;
/// Maximum size of a single `FFRC` payload (512 MiB).
pub const MAX_FRACTURE_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum vertices per individual convex piece.
pub const MAX_PIECE_VERTICES: usize = 65_536;
/// Maximum faces per individual convex piece.
pub const MAX_PIECE_FACES: usize = 65_536;
/// Maximum links across a fractured mesh.
pub const MAX_FRACTURE_LINKS: usize = 200_000;

/// Distribution mode for Voronoi fracture seeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FractureDistribution {
    Uniform,
    Radial { center: [f64; 3] },
}

impl Default for FractureDistribution {
    fn default() -> Self {
        Self::Uniform
    }
}

impl FractureDistribution {
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Uniform => "uniform",
            Self::Radial { .. } => "radial",
        }
    }
}

/// Anchor specification determining which pieces stay rigidly fixed.
///
/// Accepts `"bottom"`, `"top"`, `"none"`, an array of piece indices `[0, 1, 2]`,
/// or a world-space bounding box `{"min": [x, y, z], "max": [x, y, z]}`.
#[derive(Debug, Clone, PartialEq)]
pub enum AnchorSpec {
    Bottom,
    Top,
    None,
    Indices(Vec<u32>),
    Bounds { min: [f64; 3], max: [f64; 3] },
}

impl Default for AnchorSpec {
    fn default() -> Self {
        Self::Bottom
    }
}

impl Serialize for AnchorSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Bottom => serializer.serialize_str("bottom"),
            Self::Top => serializer.serialize_str("top"),
            Self::None => serializer.serialize_str("none"),
            Self::Indices(indices) => indices.serialize(serializer),
            Self::Bounds { min, max } => {
                #[derive(Serialize)]
                struct RawBounds {
                    min: [f64; 3],
                    max: [f64; 3],
                }
                RawBounds {
                    min: *min,
                    max: *max,
                }
                .serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for AnchorSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Mode(String),
            Indices(Vec<u32>),
            Bounds { min: [f64; 3], max: [f64; 3] },
        }
        match Raw::deserialize(deserializer)? {
            Raw::Mode(s) => match s.as_str() {
                "bottom" => Ok(Self::Bottom),
                "top" => Ok(Self::Top),
                "none" => Ok(Self::None),
                other => Err(serde::de::Error::custom(format!(
                    "unknown anchor mode \"{other}\"; expected \"bottom\", \"top\", \"none\", piece index array, or {{\"min\",\"max\"}} bounds"
                ))),
            },
            Raw::Indices(list) => Ok(Self::Indices(list)),
            Raw::Bounds { min, max } => Ok(Self::Bounds { min, max }),
        }
    }
}

impl JsonSchema for AnchorSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "AnchorSpec".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Anchor policy: \"bottom\", \"top\", \"none\", an array of piece indices, or {\"min\":[x,y,z],\"max\":[x,y,z]} world bounds.",
            "oneOf": [
                { "type": "string", "enum": ["bottom", "top", "none"] },
                { "type": "array", "items": { "type": "integer", "minimum": 0 } },
                {
                    "type": "object",
                    "required": ["min", "max"],
                    "additionalProperties": false,
                    "properties": {
                        "min": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "max": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                    }
                }
            ]
        })
    }
}

/// Break-strength, anchor policy, and break-event channel for a fractured entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FractureDamage {
    /// Link bond strength in N·s.
    pub strength: f64,
    /// Anchor specification keeping selected pieces fixed.
    #[serde(default)]
    pub anchors: AnchorSpec,
    /// Optional event channel emitted when links break.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit_events: Option<String>,
}

impl Default for FractureDamage {
    fn default() -> Self {
        Self {
            strength: DEFAULT_FRACTURE_STRENGTH,
            anchors: AnchorSpec::Bottom,
            emit_events: None,
        }
    }
}

/// Scheduled radial-falloff impulse applied to a fractured entity during simulation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FractureImpulse {
    /// 1-indexed frame at which the impulse is applied.
    pub frame: u32,
    /// World-space application point `[x, y, z]` in metres.
    pub point: [f64; 3],
    /// Falloff radius in metres (`> 0`).
    pub radius: f64,
    /// Peak impulse magnitude in N·s (`>= 0`).
    pub impulse: f64,
    /// Optional impulse direction vector; defaults to outward from `point`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<[f64; 3]>,
}

/// Compact fracture descriptor stored in `Scene::fractures` (`project.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FractureSet {
    pub entity: String,
    pub source_mesh: String,
    /// Entity world transform rows captured when `fracture.create` ran.
    pub source_world: [[f64; 4]; 4],
    pub pieces: usize,
    pub distribution: FractureDistribution,
    pub seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_material: Option<String>,
    /// Content-addressed SHA-256 asset ID holding the `FFRC` binary piece/link data.
    pub data_asset: String,
    /// Deterministic SHA-256 digest of the fracture geometry and links.
    pub data_hash: String,
    /// Sum of piece volumes in m³.
    pub total_volume: f64,
    /// Volume of the source closed mesh in m³.
    pub source_volume: f64,
    /// Number of neighbor links before any breaks.
    pub link_count: usize,
    #[serde(default)]
    pub damage: FractureDamage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impulses: Vec<FractureImpulse>,
}

/// One convex polygonal face on a fractured piece (CCW outward winding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FractureFaceData {
    pub vertices: Vec<u32>,
    pub is_inner: bool,
}

/// One closed convex Voronoi piece in source-mesh local coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct FracturePieceData {
    pub id: u32,
    pub positions: Vec<[f64; 3]>,
    pub faces: Vec<FractureFaceData>,
    pub centroid: [f64; 3],
    pub volume: f64,
    pub euler: i64,
    pub closed_manifold: bool,
}

/// Symmetric breakable link between two adjacent Voronoi pieces (`a < b`).
#[derive(Debug, Clone, PartialEq)]
pub struct FractureLink {
    pub a: u32,
    pub b: u32,
    pub area: f64,
    /// Link midpoint in source-mesh local coordinates.
    pub centroid: [f64; 3],
    /// Unit normal from `a` toward `b` in source-mesh local coordinates.
    pub normal: [f64; 3],
}

/// Full piece geometry and link graph stored inside an `FFRC` asset.
#[derive(Debug, Clone, PartialEq)]
pub struct FractureData {
    pub pieces: Vec<FracturePieceData>,
    pub links: Vec<FractureLink>,
}

fn corrupt(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, msg.into())
        .hint("re-run fracture.create to regenerate the fracture data asset")
}

/// Encodes [`FractureData`] deterministically into the little-endian `FFRC` binary format.
pub fn encode_fracture_data(data: &FractureData) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(data.pieces.len() as u32).to_le_bytes());
    for piece in &data.pieces {
        payload.extend_from_slice(&piece.id.to_le_bytes());
        payload.extend_from_slice(&(piece.positions.len() as u32).to_le_bytes());
        for p in &piece.positions {
            for c in *p {
                payload.extend_from_slice(&c.to_le_bytes());
            }
        }
        payload.extend_from_slice(&(piece.faces.len() as u32).to_le_bytes());
        for face in &piece.faces {
            payload.push(u8::from(face.is_inner));
            payload.extend_from_slice(&(face.vertices.len() as u32).to_le_bytes());
            for &vi in &face.vertices {
                payload.extend_from_slice(&vi.to_le_bytes());
            }
        }
        for c in piece.centroid {
            payload.extend_from_slice(&c.to_le_bytes());
        }
        payload.extend_from_slice(&piece.volume.to_le_bytes());
        payload.extend_from_slice(&piece.euler.to_le_bytes());
        payload.push(u8::from(piece.closed_manifold));
    }
    payload.extend_from_slice(&(data.links.len() as u32).to_le_bytes());
    for link in &data.links {
        payload.extend_from_slice(&link.a.to_le_bytes());
        payload.extend_from_slice(&link.b.to_le_bytes());
        payload.extend_from_slice(&link.area.to_le_bytes());
        for c in link.centroid {
            payload.extend_from_slice(&c.to_le_bytes());
        }
        for c in link.normal {
            payload.extend_from_slice(&c.to_le_bytes());
        }
    }
    if payload.len() as u64 > MAX_FRACTURE_PAYLOAD_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/fracture",
            format!("fracture data exceeds {MAX_FRACTURE_PAYLOAD_BYTES} bytes"),
        ));
    }
    let digest = Sha256::digest(&payload);
    let mut out = Vec::with_capacity(FRACTURE_HEADER_BYTES + payload.len());
    out.extend_from_slice(FRACTURE_MAGIC);
    out.extend_from_slice(&FRACTURE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(&payload);
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    path: &'a str,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.remaining() {
            return Err(corrupt(self.path, "unexpected end of FFRC fracture asset"));
        }
        let s = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i64(&mut self) -> Result<i64> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f64(&mut self) -> Result<f64> {
        let b = self.take(8)?;
        let val = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        if !val.is_finite() {
            return Err(corrupt(self.path, "non-finite value in FFRC asset"));
        }
        Ok(val)
    }

    fn read_vec3(&mut self) -> Result<[f64; 3]> {
        Ok([self.read_f64()?, self.read_f64()?, self.read_f64()?])
    }

    fn read_count(&mut self, min_item_bytes: usize, max: usize) -> Result<usize> {
        let c = self.read_u32()? as usize;
        if c > max {
            return Err(corrupt(
                self.path,
                "element count exceeds limit in FFRC asset",
            ));
        }
        let needed = c
            .checked_mul(min_item_bytes)
            .ok_or_else(|| corrupt(self.path, "element byte count overflow"))?;
        if needed > self.remaining() {
            return Err(corrupt(self.path, "element count exceeds remaining bytes"));
        }
        Ok(c)
    }
}

/// Validates header, checksum, counts, and index bounds before decoding an `FFRC` asset.
pub fn decode_fracture_data(bytes: &[u8], path: &str) -> Result<FractureData> {
    if bytes.len() < FRACTURE_HEADER_BYTES {
        return Err(corrupt(path, "FFRC asset truncated before header"));
    }
    if &bytes[0..4] != FRACTURE_MAGIC {
        return Err(corrupt(path, "invalid FFRC magic bytes"));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != FRACTURE_FORMAT_VERSION {
        return Err(corrupt(path, format!("unsupported FFRC version {version}")));
    }
    let flags = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if flags != 0 {
        return Err(corrupt(path, format!("unsupported FFRC flags {flags}")));
    }
    let payload_len = u64::from_le_bytes([
        bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
    ]);
    if payload_len > MAX_FRACTURE_PAYLOAD_BYTES {
        return Err(corrupt(path, "FFRC payload exceeds size limit"));
    }
    let payload = &bytes[FRACTURE_HEADER_BYTES..];
    if payload_len != payload.len() as u64 {
        return Err(corrupt(path, "FFRC payload length mismatch"));
    }
    let expected = &bytes[20..52];
    let actual = Sha256::digest(payload);
    if actual.as_slice() != expected {
        return Err(corrupt(path, "FFRC SHA-256 checksum mismatch"));
    }

    let mut r = Reader {
        bytes: payload,
        pos: 0,
        path,
    };
    let piece_count = r.read_count(53, MAX_FRACTURE_PIECES)?;
    let mut pieces = Vec::with_capacity(piece_count);
    for _ in 0..piece_count {
        let id = r.read_u32()?;
        let vc = r.read_count(24, MAX_PIECE_VERTICES)?;
        let mut positions = Vec::with_capacity(vc);
        for _ in 0..vc {
            positions.push(r.read_vec3()?);
        }
        let fc = r.read_count(5, MAX_PIECE_FACES)?;
        let mut faces = Vec::with_capacity(fc);
        for _ in 0..fc {
            let is_inner = match r.read_u8()? {
                0 => false,
                1 => true,
                _ => return Err(corrupt(path, "invalid is_inner flag in FFRC")),
            };
            let idx_count = r.read_count(4, MAX_PIECE_VERTICES)?;
            let mut vertices = Vec::with_capacity(idx_count);
            for _ in 0..idx_count {
                let vi = r.read_u32()?;
                if vi as usize >= positions.len() {
                    return Err(corrupt(path, "face vertex index out of bounds in FFRC"));
                }
                vertices.push(vi);
            }
            faces.push(FractureFaceData { vertices, is_inner });
        }
        let centroid = r.read_vec3()?;
        let volume = r.read_f64()?;
        let euler = r.read_i64()?;
        let closed_manifold = match r.read_u8()? {
            0 => false,
            1 => true,
            _ => return Err(corrupt(path, "invalid closed_manifold flag in FFRC")),
        };
        pieces.push(FracturePieceData {
            id,
            positions,
            faces,
            centroid,
            volume,
            euler,
            closed_manifold,
        });
    }
    let link_count = r.read_count(64, MAX_FRACTURE_LINKS)?;
    let mut links = Vec::with_capacity(link_count);
    for _ in 0..link_count {
        let a = r.read_u32()?;
        let b = r.read_u32()?;
        if a as usize >= pieces.len() || b as usize >= pieces.len() || a >= b {
            return Err(corrupt(path, "invalid link endpoint indices in FFRC"));
        }
        let area = r.read_f64()?;
        let centroid = r.read_vec3()?;
        let normal = r.read_vec3()?;
        links.push(FractureLink {
            a,
            b,
            area,
            centroid,
            normal,
        });
    }
    if r.remaining() != 0 {
        return Err(corrupt(path, "trailing bytes in FFRC payload"));
    }
    Ok(FractureData { pieces, links })
}

/// Validates fracture entries stored on `scene`.
pub(crate) fn validate_scene(scene: &Scene) -> std::result::Result<(), crate::scene::SceneError> {
    for (id, fs) in &scene.fractures {
        if id != &fs.entity {
            return Err(crate::scene::SceneError(format!(
                "fracture key {id:?} does not match entity {:?}",
                fs.entity
            )));
        }
        if !(MIN_FRACTURE_PIECES..=MAX_FRACTURE_PIECES).contains(&fs.pieces) {
            return Err(crate::scene::SceneError(format!(
                "fracture {id}: pieces {} out of range",
                fs.pieces
            )));
        }
        if !fs.damage.strength.is_finite() || fs.damage.strength < 0.0 {
            return Err(crate::scene::SceneError(format!(
                "fracture {id}: invalid damage strength"
            )));
        }
        if let FractureDistribution::Radial { center } = fs.distribution {
            if !center.iter().all(|v| v.is_finite()) {
                return Err(crate::scene::SceneError(format!(
                    "fracture {id}: radial center must be finite"
                )));
            }
        }
        for imp in &fs.impulses {
            if imp.frame == 0
                || !imp.point.iter().all(|v| v.is_finite())
                || !imp.radius.is_finite()
                || imp.radius <= 0.0
                || !imp.impulse.is_finite()
                || imp.impulse < 0.0
            {
                return Err(crate::scene::SceneError(format!(
                    "fracture {id}: invalid scheduled impulse"
                )));
            }
            if let Some(dir) = imp.direction {
                let len2 = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
                if !dir.iter().all(|v| v.is_finite()) || len2 <= 1e-12 {
                    return Err(crate::scene::SceneError(format!(
                        "fracture {id}: invalid scheduled impulse direction"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Visits entity, mesh, and material references held by `scene.fractures`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(Referrer<'a>, Named, &'a str),
) {
    for (id, fs) in &scene.fractures {
        visit(Referrer::Fracture(id), Named::Entity, &fs.entity);
        visit(Referrer::Fracture(id), Named::Mesh, &fs.source_mesh);
        if let Some(mat) = fs.inner_material.as_deref() {
            visit(Referrer::Fracture(id), Named::Material, mat);
        }
    }
}

/// Updates entity references inside `scene.fractures` after entity ID renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    let mut moved = Vec::new();
    for (old, new) in renames {
        if let Some(mut fs) = scene.fractures.remove(old) {
            fs.entity.clone_from(new);
            moved.push((new.clone(), fs));
        }
    }
    for (new, fs) in moved {
        scene.fractures.insert(new, fs);
    }
}

/// Updates mesh references inside `scene.fractures` after mesh ID renames.
pub(crate) fn rename_mesh_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for fs in scene.fractures.values_mut() {
        if let Some(new_id) = renames.get(fs.source_mesh.as_str()) {
            fs.source_mesh.clone_from(new_id);
        }
    }
}

/// Updates material references inside `scene.fractures` after material ID renames.
pub(crate) fn rename_material_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for fs in scene.fractures.values_mut() {
        if let Some(mat) = fs.inner_material.as_mut() {
            if let Some(new_id) = renames.get(mat.as_str()) {
                mat.clone_from(new_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_validate_scene_rejects_invalid_impulse_direction() {
        let mut scene = Scene::default();
        scene.fractures.insert(
            "wall".into(),
            FractureSet {
                entity: "wall".into(),
                source_mesh: "wall".into(),
                source_world: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                pieces: 4,
                distribution: FractureDistribution::Uniform,
                seed: 1,
                inner_material: None,
                data_asset: "0".repeat(64),
                data_hash: "0".repeat(64),
                total_volume: 1.0,
                source_volume: 1.0,
                link_count: 1,
                damage: FractureDamage::default(),
                impulses: vec![FractureImpulse {
                    frame: 1,
                    point: [0.0, 0.0, 0.0],
                    radius: 1.0,
                    impulse: 100.0,
                    direction: Some([0.0, 0.0, 0.0]),
                }],
            },
        );
        assert!(
            validate_scene(&scene).is_err(),
            "zero impulse direction must be rejected by validate_scene"
        );
        scene.fractures.get_mut("wall").unwrap().impulses[0].direction = Some([f64::NAN, 0.0, 1.0]);
        assert!(
            validate_scene(&scene).is_err(),
            "non-finite impulse direction must be rejected by validate_scene"
        );
    }
}
