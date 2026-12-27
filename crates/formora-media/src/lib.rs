//! Timeline sequences, camera cuts, sub-sequence shots, render queue, video editing,
//! compositing, tracking/masks, 2D vector stroke animation, and AVI encoding.
//! See `docs/sequence.md`, `docs/render-queue-video.md`, `docs/video-editing.md`, and `docs/drawing.md`.
pub mod avi;
pub mod composite;
pub mod drawing;
pub mod edit;
pub mod eval;
pub mod jpeg;
pub mod mask;
pub mod operations;
pub mod raster;
pub mod render_queue;
pub mod tracking;
