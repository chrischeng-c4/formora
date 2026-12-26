//! Content-addressed 8-bit sRGB RGBA PNG image assets and IEC 61966-2-1 color conversion.
//! See `docs/paint.md`.
use crate::error::Code;
use crate::error::Error;
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene::{Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Maximum permitted image width or height in pixels (`1..=8192`).
pub const MAX_IMAGE_DIM: u32 = 8192;

/// Color encoding stored inside project PNG image assets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageColorSpace {
    #[default]
    Srgb,
}

/// Validates image dimensions strictly before any pixel buffer allocation.
///
/// Zero dimensions return `paint.invalid_value`; dimensions above [`MAX_IMAGE_DIM`]
/// return `paint.limit_exceeded`.
pub fn check_dimensions(
    width: u32,
    height: u32,
    width_path: &str,
    height_path: &str,
) -> operation::Result<()> {
    if width == 0 {
        return Err(Error::new(
            Code::PaintInvalidValue,
            width_path,
            "image width must be at least 1 pixel",
        ));
    }
    if height == 0 {
        return Err(Error::new(
            Code::PaintInvalidValue,
            height_path,
            "image height must be at least 1 pixel",
        ));
    }
    if width > MAX_IMAGE_DIM {
        return Err(Error::new(
            Code::PaintLimitExceeded,
            width_path,
            format!("image width {width} exceeds maximum {MAX_IMAGE_DIM}"),
        )
        .hint(format!("use width in 1..={MAX_IMAGE_DIM}")));
    }
    if height > MAX_IMAGE_DIM {
        return Err(Error::new(
            Code::PaintLimitExceeded,
            height_path,
            format!("image height {height} exceeds maximum {MAX_IMAGE_DIM}"),
        )
        .hint(format!("use height in 1..={MAX_IMAGE_DIM}")));
    }
    Ok(())
}

/// IEC 61966-2-1 linear-to-sRGB transfer curve for one color channel, using `libm::pow`.
pub fn linear_to_srgb(c: f64) -> f64 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * libm::pow(x, 1.0 / 2.4) - 0.055
    }
}

/// IEC 61966-2-1 sRGB-to-linear transfer curve for one color channel, using `libm::pow`.
pub fn srgb_to_linear(s: f64) -> f64 {
    let x = s.clamp(0.0, 1.0);
    if x <= 0.040_45 {
        x / 12.92
    } else {
        libm::pow((x + 0.055) / 1.055, 2.4)
    }
}

/// Converts a linear RGBA `[0.0, 1.0]` pixel to quantized 8-bit sRGB RGBA (alpha stays linear).
pub fn linear_rgba_to_srgb_u8(rgba: [f64; 4]) -> [u8; 4] {
    [
        quantize_u8(linear_to_srgb(rgba[0])),
        quantize_u8(linear_to_srgb(rgba[1])),
        quantize_u8(linear_to_srgb(rgba[2])),
        quantize_u8(rgba[3].clamp(0.0, 1.0)),
    ]
}

/// Converts a quantized 8-bit sRGB RGBA pixel to linear RGBA `[0.0, 1.0]` (alpha stays linear).
pub fn srgb_u8_to_linear_rgba(rgba: [u8; 4]) -> [f64; 4] {
    [
        srgb_to_linear(f64::from(rgba[0]) / 255.0),
        srgb_to_linear(f64::from(rgba[1]) / 255.0),
        srgb_to_linear(f64::from(rgba[2]) / 255.0),
        f64::from(rgba[3]) / 255.0,
    ]
}

fn quantize_u8(v: f64) -> u8 {
    libm::round(v.clamp(0.0, 1.0) * 255.0) as u8
}

fn expected_buffer_len(width: u32, height: u32) -> usize {
    // Callers validate `1..=MAX_IMAGE_DIM` (8192) first, so product <= 268_435_456 bytes.
    (width as usize) * (height as usize) * 4
}

/// Encodes an 8-bit sRGB RGBA buffer into deterministic PNG bytes.
pub fn encode_rgba8_png(width: u32, height: u32, pixels: &[u8]) -> operation::Result<Vec<u8>> {
    check_dimensions(width, height, "/width", "/height")?;
    let expected = expected_buffer_len(width, height);
    if pixels.len() != expected {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "",
            format!(
                "pixel buffer has {} bytes, expected {expected} for {width}x{height} RGBA8",
                pixels.len()
            ),
        ));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| Error::new(Code::ImageInvalid, "", format!("PNG encode failed: {e}")))?;
        writer
            .write_image_data(pixels)
            .map_err(|e| Error::new(Code::ImageInvalid, "", format!("PNG encode failed: {e}")))?;
    }
    Ok(out)
}

/// Decodes an 8-bit RGBA PNG, validating header dimensions before allocating the pixel buffer.
pub fn decode_rgba8_png(bytes: &[u8], path: &str) -> operation::Result<(u32, u32, Vec<u8>)> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .map_err(|e| Error::new(Code::ImageInvalid, path, format!("invalid PNG header: {e}")))?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    check_dimensions(width, height, path, path)?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(Error::new(
            Code::ImageInvalid,
            path,
            "stored image asset must be 8-bit RGBA PNG",
        ));
    }
    let expected = expected_buffer_len(width, height);
    let out_size = reader.output_buffer_size();
    if out_size != Some(expected) {
        return Err(Error::new(
            Code::ImageInvalid,
            path,
            format!("PNG buffer size {out_size:?} does not match expected {expected}"),
        ));
    }
    let mut buf = vec![0_u8; expected];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|e| Error::new(Code::ImageInvalid, path, format!("PNG decode failed: {e}")))?;
    buf.truncate(frame.buffer_size());
    Ok((width, height, buf))
}

fn corrupt_image(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
        .hint("restore the asset file or recreate the image with paint.image_create")
}

/// Content-addressed handle to a stored PNG image asset in `assets/<sha256>`.
#[derive(Debug, Clone)]
pub struct ImageHandle(Arc<ImageShared>);

#[derive(Debug)]
struct ImageShared {
    id: AssetId,
    bytes: OnceLock<Arc<[u8]>>,
    folder: Option<Arc<Path>>,
}

impl ImageHandle {
    /// Encodes `pixels` as a deterministic 8-bit sRGB RGBA PNG and returns a content-addressed handle.
    pub fn from_rgba8(width: u32, height: u32, pixels: &[u8]) -> operation::Result<Self> {
        let bytes = encode_rgba8_png(width, height, pixels)?;
        let id = AssetId::of(&bytes);
        Ok(Self(Arc::new(ImageShared {
            id,
            bytes: OnceLock::from(Arc::from(bytes)),
            folder: None,
        })))
    }

    /// Creates a lazy handle referring to `assets/<id>` inside `folder`.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(ImageShared {
            id,
            bytes: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Creates a detached lazy handle (used during JSON deserialization before a folder is attached).
    pub(crate) fn stored_detached(id: AssetId) -> Self {
        Self(Arc::new(ImageShared {
            id,
            bytes: OnceLock::new(),
            folder: None,
        }))
    }

    /// Returns the content-addressed SHA-256 asset ID.
    pub fn id(&self) -> AssetId {
        self.0.id
    }

    /// Returns the raw PNG bytes, reading and hash-verifying `assets/<id>` if not cached.
    pub fn png_bytes(&self) -> operation::Result<Arc<[u8]>> {
        if let Some(bytes) = self.0.bytes.get() {
            return Ok(Arc::clone(bytes));
        }
        let Some(folder) = self.0.folder.as_deref() else {
            return Err(corrupt_image(
                &assets::place(&self.0.id),
                "image asset is not loaded",
            ));
        };
        let loaded: Arc<[u8]> = assets::read(folder, &self.0.id)?.into();
        let _ = self.0.bytes.set(Arc::clone(&loaded));
        Ok(loaded)
    }

    /// Decodes the stored PNG into `(width, height, rgba8_pixels)`.
    pub fn decode_rgba8(&self) -> operation::Result<(u32, u32, Vec<u8>)> {
        let bytes = self.png_bytes()?;
        decode_rgba8_png(&bytes, &assets::place(&self.0.id))
    }

    /// Returns the PNG bytes if already cached in memory.
    pub(crate) fn cached_bytes(&self) -> Option<Arc<[u8]>> {
        self.0.bytes.get().cloned()
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }
}

impl PartialEq for ImageHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for ImageHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.id.to_string())
    }
}

impl<'de> Deserialize<'de> for ImageHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let id: AssetId = text.parse().map_err(de::Error::custom)?;
        Ok(Self::stored_detached(id))
    }
}

impl JsonSchema for ImageHandle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("ImageAssetId")
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 64,
            "maxLength": 64,
            "pattern": "^[0-9a-f]{64}$",
            "description": "SHA-256 hex ID of the stored 8-bit sRGB RGBA PNG asset in assets/."
        })
    }
}

/// One authored image asset entry stored in `Scene::images`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageAsset {
    /// Content-addressed PNG asset SHA-256 (`assets/<sha256>`).
    pub asset: ImageHandle,
    /// Image width in pixels (`1..=8192`).
    pub width: u32,
    /// Image height in pixels (`1..=8192`).
    pub height: u32,
    /// Color encoding of stored PNG bytes (always `"srgb"`).
    #[serde(default)]
    pub color_space: ImageColorSpace,
}

/// Validates a single image entry inside `Scene::validate` / `delta::validate`.
pub(crate) fn validate_entry(id: &str, image: &ImageAsset) -> crate::scene::Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid image ID: {id}"));
    }
    if let Err(err) = check_dimensions(image.width, image.height, "", "") {
        return fail(format!("images/{id}: {}", err.message));
    }
    Ok(())
}

/// Validates all `images` entries on `scene`.
pub(crate) fn validate(scene: &Scene) -> crate::scene::Result<()> {
    for (id, image) in &scene.images {
        validate_entry(id, image)?;
    }
    Ok(())
}

/// Attaches the project folder to every detached `ImageHandle` on `scene`.
pub(crate) fn attach_folders(scene: &mut Scene, folder: &Arc<Path>) {
    if scene.images.is_empty() {
        return;
    }
    for image in scene.images.values_mut() {
        if image.asset.0.folder.is_none() && image.asset.0.bytes.get().is_none() {
            image.asset = ImageHandle::stored(Arc::clone(folder), image.asset.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension_limits_reject_zero_and_over_max() {
        assert!(check_dimensions(1, 1, "/w", "/h").is_ok());
        assert!(check_dimensions(MAX_IMAGE_DIM, MAX_IMAGE_DIM, "/w", "/h").is_ok());
        assert_eq!(
            check_dimensions(0, 16, "/w", "/h").unwrap_err().code,
            Code::PaintInvalidValue
        );
        assert_eq!(
            check_dimensions(16, 0, "/w", "/h").unwrap_err().code,
            Code::PaintInvalidValue
        );
        assert_eq!(
            check_dimensions(100_000, 16, "/w", "/h").unwrap_err().code,
            Code::PaintLimitExceeded
        );
        assert_eq!(
            check_dimensions(16, MAX_IMAGE_DIM + 1, "/w", "/h")
                .unwrap_err()
                .code,
            Code::PaintLimitExceeded
        );
    }

    #[test]
    fn srgb_iec_61966_roundtrip_and_endpoints() {
        assert_eq!(linear_rgba_to_srgb_u8([0.0, 0.0, 0.0, 0.0]), [0, 0, 0, 0]);
        assert_eq!(
            linear_rgba_to_srgb_u8([1.0, 0.0, 0.0, 1.0]),
            [255, 0, 0, 255]
        );
        assert_eq!(
            linear_rgba_to_srgb_u8([1.0, 1.0, 1.0, 1.0]),
            [255, 255, 255, 255]
        );
        // Linear segment threshold check.
        assert!((srgb_to_linear(linear_to_srgb(0.001)) - 0.001).abs() < 1e-12);
        assert!((srgb_to_linear(linear_to_srgb(0.5)) - 0.5).abs() < 1e-12);
        // Alpha stays linear.
        let px = linear_rgba_to_srgb_u8([0.5, 0.5, 0.5, 0.5]);
        assert_eq!(px[3], 128);
        assert!(px[0] > 180 && px[0] < 192);
        let back = srgb_u8_to_linear_rgba(px);
        assert!((back[0] - 0.5).abs() < 0.01);
        assert!((back[3] - 128.0 / 255.0).abs() < 1e-12);
    }

    #[test]
    fn png_encode_decode_deterministic_and_rejects_bad_input() {
        let pixels = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255];
        let a = encode_rgba8_png(2, 2, &pixels).unwrap();
        let b = encode_rgba8_png(2, 2, &pixels).unwrap();
        assert_eq!(a, b);
        let (w, h, decoded) = decode_rgba8_png(&a, "/test").unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, pixels);

        assert_eq!(
            encode_rgba8_png(2, 2, &[0; 4]).unwrap_err().code,
            Code::PaintInvalidValue
        );
        assert_eq!(
            encode_rgba8_png(100_000, 1, &[]).unwrap_err().code,
            Code::PaintLimitExceeded
        );
        assert_eq!(
            decode_rgba8_png(b"not a png", "/bad").unwrap_err().code,
            Code::ImageInvalid
        );

        // Non-RGBA PNG rejected.
        let mut rgb = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgb, 1, 1);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[1, 2, 3]).unwrap();
        }
        assert_eq!(
            decode_rgba8_png(&rgb, "/rgb").unwrap_err().code,
            Code::ImageInvalid
        );
    }

    #[test]
    fn image_handle_serde_and_detached_error() {
        let px = [10, 20, 30, 255];
        let handle = ImageHandle::from_rgba8(1, 1, &px).unwrap();
        let json = serde_json::to_string(&handle).unwrap();
        let detached: ImageHandle = serde_json::from_str(&json).unwrap();
        assert_eq!(handle, detached);
        assert_eq!(detached.png_bytes().unwrap_err().code, Code::ProjectCorrupt);
        assert_eq!(handle.decode_rgba8().unwrap(), (1, 1, px.to_vec()));
        assert!(handle.cached_bytes().is_some());
        assert!(detached.cached_bytes().is_none());
        let schema = schemars::schema_for!(ImageHandle);
        assert!(schema.as_object().is_some());

        // Stored handle lazily reads and verifies assets/<id> from a project folder.
        let dir = std::env::temp_dir().join(format!(
            "formora-img-unit-{}-{}",
            std::process::id(),
            handle.id()
        ));
        let assets_dir = dir.join("assets");
        std::fs::create_dir_all(&assets_dir).unwrap();
        let bytes = handle.cached_bytes().unwrap();
        std::fs::write(assets_dir.join(handle.id().to_string()), &*bytes).unwrap();
        let stored = ImageHandle::stored(Arc::from(dir.as_path()), handle.id());
        assert!(stored.is_stored_in(&dir));
        assert_eq!(stored.png_bytes().unwrap(), bytes);
        assert_eq!(stored.decode_rgba8().unwrap(), (1, 1, px.to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_checks_id_and_dimensions() {
        let handle = ImageHandle::from_rgba8(1, 1, &[0, 0, 0, 255]).unwrap();
        let mut scene = Scene::default();
        scene.images.insert(
            "bad id".into(),
            ImageAsset {
                asset: handle.clone(),
                width: 1,
                height: 1,
                color_space: ImageColorSpace::Srgb,
            },
        );
        assert!(validate(&scene).is_err());
        scene.images.clear();
        scene.images.insert(
            "ok".into(),
            ImageAsset {
                asset: handle,
                width: 0,
                height: 1,
                color_space: ImageColorSpace::Srgb,
            },
        );
        assert!(validate(&scene).is_err());
    }
}
