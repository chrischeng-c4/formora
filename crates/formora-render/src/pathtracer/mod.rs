//! Deterministic CPU path tracer and non-neural feature-guided denoiser (`0.3-06`).
//! See `docs/pathtracer.md`.
pub mod bvh;
pub mod denoise;
pub mod integrator;
pub mod rng;

pub use bvh::{Bvh, RayHit, intersect_brute_force, intersect_triangle};
pub use denoise::{DenoiseOptions, DenoiseStats, denoise_image, image_to_rgb_guide};
pub use integrator::{
    MAX_BOUNCES, MAX_SPP, MAX_THREADS, PathRenderOutput, PathRenderSettings, PathTracerScene,
    render_path,
};
pub use rng::PathRng;
