//! Draws scenes, material projects and GLB files, on the CPU or offscreen on a GPU.
//!
//! Only `formora` opens windows. A renderer here can draw to a window that its caller owns.
use formora_core::{json, mesh, scene, scene_store, transforms};

pub mod adapter;
pub mod bake;
pub mod core;
pub mod cpu_raster;
pub mod exr_io;
pub mod geometry;
pub mod gi;
#[cfg(feature = "preview")]
pub mod glb;
pub mod headless;
pub mod image_diff;
pub mod lighting;
pub mod lod;
pub mod material_graph;
pub mod material_project;
#[cfg(feature = "render")]
pub mod material_renderer;
pub mod operations;
pub mod passes;
pub mod pathtracer;
pub mod particles_gpu;
#[cfg(feature = "preview")]
pub mod pbr_renderer;
pub mod postfx;
#[cfg(feature = "preview")]
pub mod preview;
pub mod suite;
pub mod texture;
pub mod sky;
pub mod view;
