//! Formora's source-backed acceptance contracts.
//!
//! A valid catalog is not proof that any product capability works.
pub mod agent;
pub mod baseline;
pub mod geometry;
pub mod headless;
mod json;
pub mod material_project;
#[cfg(feature = "render")]
pub mod material_renderer;
pub mod mesh;
pub mod model_package;
pub mod parity;
#[cfg(feature = "preview")]
pub mod pbr_renderer;
#[cfg(feature = "preview")]
pub mod preview;
pub mod runtime;
pub mod scene;
pub mod scene_store;
pub mod session;
pub mod transforms;
pub mod usd;
