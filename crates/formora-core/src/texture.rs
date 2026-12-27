//! Content-addressed texture assets, UDIM tile maps, samplers, and procedural texture specs.
//! See `docs/textures.md`.
use crate::error::{Code, Error};
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Maximum permitted width or height of a single texture tile in pixels.
pub const MAX_TEXTURE_DIM: u32 = 16_384;

/// Maximum permitted decoded buffer size for a single texture tile (1 GiB).
pub const MAX_DECODED_BYTES: u64 = 1_073_741_824;

/// First UDIM tile index (`u ∈ [0, 1), v ∈ [0, 1)`).
pub const UDIM_BASE: u32 = 1001;

/// Color space interpretation of stored texture texels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextureColorSpace {
    #[default]
    Srgb,
    Linear,
    Normal,
}

/// Texture filtering mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextureFilter {
    Nearest,
    #[default]
    Linear,
    Trilinear,
}

/// Texture coordinate wrap mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextureWrap {
    #[default]
    Repeat,
    Clamp,
    Mirror,
}

/// Supported encoded texture file formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextureFormat {
    Png,
    Jpeg,
    Hdr,
    Exr,
}

/// Origin of a texture asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextureSourceKind {
    Imported,
    Procedural,
}

/// Supported deterministic procedural texture types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProceduralKind {
    Noise,
    Fbm,
    Voronoi,
    Checker,
    Gradient,
}

/// Parameters defining a deterministic procedural texture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProceduralSpec {
    #[serde(rename = "type")]
    pub kind: ProceduralKind,
    pub size: [u32; 2],
    #[serde(default = "default_procedural_scale")]
    pub scale: f64,
    #[serde(default = "default_procedural_octaves")]
    pub octaves: u32,
    #[serde(default = "default_procedural_lacunarity")]
    pub lacunarity: f64,
    #[serde(default = "default_procedural_gain")]
    pub gain: f64,
    #[serde(default)]
    pub seed: u64,
    #[serde(default = "default_color_a")]
    pub color_a: [f64; 4],
    #[serde(default = "default_color_b")]
    pub color_b: [f64; 4],
}

fn default_procedural_scale() -> f64 {
    4.0
}

fn default_procedural_octaves() -> u32 {
    4
}

fn default_procedural_lacunarity() -> f64 {
    2.0
}

fn default_procedural_gain() -> f64 {
    0.5
}

fn default_color_a() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn default_color_b() -> [f64; 4] {
    [1.0, 1.0, 1.0, 1.0]
}

/// Number of mip levels for a `width x height` texture down to `1x1`.
pub fn mip_count_for(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    32 - max_dim.leading_zeros()
}

/// Checks texture dimensions and decoded byte size **before** any pixel allocation.
///
/// Rejects zero dimensions with `texture.invalid_value` and oversized dimensions
/// (> `16384` per side or > `1 GiB` decoded) with `texture.size_limit`.
pub fn check_texture_dimensions(
    width: u32,
    height: u32,
    bytes_per_pixel: u64,
    path: &str,
) -> operation::Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::new(
            Code::TextureInvalidValue,
            path,
            format!("texture dimensions must be at least 1x1, got {width}x{height}"),
        ));
    }
    if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(Error::new(
            Code::TextureSizeLimit,
            path,
            format!(
                "texture dimensions {width}x{height} exceed maximum single side {MAX_TEXTURE_DIM}"
            ),
        )
        .hint(format!(
            "resize the image so both sides are <= {MAX_TEXTURE_DIM}"
        )));
    }
    let decoded = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(bytes_per_pixel);
    if decoded > MAX_DECODED_BYTES {
        return Err(Error::new(
            Code::TextureSizeLimit,
            path,
            format!(
                "decoded texture size ({decoded} bytes) exceeds maximum {MAX_DECODED_BYTES} bytes (1 GiB)"
            ),
        )
        .hint("use a smaller texture resolution"));
    }
    Ok(())
}

/// Returns the UDIM tile index (`1001 + floor(v) * 10 + floor(u)`) for UV coordinates.
pub fn udim_tile_for_uv(u: f64, v: f64) -> Option<u32> {
    let tx = libm::floor(u);
    let ty = libm::floor(v);
    if !tx.is_finite() || !ty.is_finite() || !(0.0..10.0).contains(&tx) || ty < 0.0 {
        return None;
    }
    let ux = tx as u32;
    let vy = ty as u32;
    vy.checked_mul(10)
        .and_then(|row| row.checked_add(ux))
        .and_then(|off| UDIM_BASE.checked_add(off))
}

fn corrupt_texture(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("restore the asset file or re-import the texture with texture.import")
}

/// Content-addressed handle to raw encoded texture bytes stored in `assets/<sha256>`.
#[derive(Debug, Clone)]
pub struct TextureBlobHandle(Arc<TextureBlobShared>);

#[derive(Debug)]
struct TextureBlobShared {
    id: AssetId,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl TextureBlobHandle {
    /// Creates an in-memory handle for raw encoded image bytes (PNG, JPEG, HDR, or EXR).
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let id = AssetId::of(&bytes);
        Self(Arc::new(TextureBlobShared {
            id,
            bytes: OnceLock::from(Arc::from(bytes)),
            folder: None,
        }))
    }

    /// Creates a lazy handle referring to `assets/<id>` inside `folder`.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(TextureBlobShared {
            id,
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Creates a detached lazy handle (used during JSON deserialization before a folder is attached).
    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(TextureBlobShared {
            id,
            bytes: OnceLock::new(),
            folder: None,
        }))
    }

    /// Returns the content-addressed SHA-256 asset ID.
    pub fn id(&self) -> AssetId {
        self.0.id
    }

    /// Returns raw encoded bytes, reading and hash-verifying `assets/<id>` if not cached.
    pub fn bytes(&self) -> operation::Result<Arc<[u8]>> {
        if let Some(bytes) = self.0.bytes.get() {
            return Ok(Arc::clone(bytes));
        }
        let Some(folder) = self.0.folder.as_deref() else {
            return Err(corrupt_texture(
                &assets::place(&self.0.id),
                "texture asset is not loaded",
            ));
        };
        let loaded: Arc<[u8]> = assets::read(folder, &self.0.id)?.into();
        let _ = self.0.bytes.set(Arc::clone(&loaded));
        Ok(loaded)
    }

    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for TextureBlobHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for TextureBlobHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for TextureBlobHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for TextureBlobHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("TextureAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the stored raw texture blob in assets/."
        })
    }
}

/// One authored texture asset stored in `Scene::textures`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextureAsset {
    pub format: TextureFormat,
    #[serde(default)]
    pub color_space: TextureColorSpace,
    #[serde(default)]
    pub filter: TextureFilter,
    #[serde(default)]
    pub wrap: TextureWrap,
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    /// Map from UDIM tile number (`1001..`) to content-addressed raw blob handle.
    pub tiles: BTreeMap<u32, TextureBlobHandle>,
    pub source: TextureSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub procedural: Option<ProceduralSpec>,
}

impl TextureAsset {
    /// Returns the primary (tile `1001`) blob handle, or the first tile if absent.
    pub fn primary_tile(&self) -> Option<&TextureBlobHandle> {
        self.tiles
            .get(&UDIM_BASE)
            .or_else(|| self.tiles.values().next())
    }

    /// Returns whether this asset has more than one UDIM tile.
    pub fn is_udim(&self) -> bool {
        self.tiles.len() > 1
    }
}

/// Returns whether `id` is a valid Formora texture asset identifier.
pub fn is_valid_texture_id(id: &str) -> bool {
    crate::scene::valid_id(id)
}

/// Attaches the project folder to every detached `TextureBlobHandle` on `scene`.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    for texture in scene.textures.values_mut() {
        for handle in texture.tiles.values_mut() {
            if !handle.is_stored_in(folder) && handle.cached_bytes().is_none() {
                *handle = TextureBlobHandle::stored(Arc::clone(folder), handle.id());
            }
        }
    }
}
