//! Unified three-layer rendering core of Formora:
//! 1. [`extract`]: pure CPU extraction from `EvaluatedScene` (no GPU dependency)
//! 2. [`gpu`]: `wgpu` device, adapter info, centralized pipeline creation, and batched GPU uploads
//! 3. Pass graph with internal `Rgba16Float` HDR format (`color`, `unlit`, `normal`, `wireframe`)
//!    and exact `Rgba8Unorm` output (`depth`, `object_id`).

pub mod extract;
#[cfg(feature = "render")]
pub mod gpu;

#[cfg(feature = "render")]
pub const UNIFIED_SHADER: &str = include_str!("unified.wgsl");
#[cfg(feature = "render")]
pub const UNLIT_SHADER: &str = include_str!("unlit.wgsl");
#[cfg(feature = "render")]
pub const HDR_BLIT_SHADER: &str = include_str!("hdr_blit.wgsl");

pub const INTERNAL_HDR_FORMAT_NAME: &str = "Rgba16Float";
pub const SUPPORTED_PASSES: &[&str] = &[
    "color",
    "unlit",
    "depth",
    "normal",
    "object_id",
    "wireframe",
];
