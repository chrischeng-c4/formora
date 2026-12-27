//! Timeline sequences, camera cuts, sub-sequence shots, render queue, video editing, and AVI encoding.
//! See `docs/sequence.md`, `docs/render-queue-video.md`, and `docs/video-editing.md`.
pub mod avi;
pub mod composite;
pub mod edit;
pub mod eval;
pub mod jpeg;
pub mod mask;
pub mod operations;
pub mod render_queue;
pub mod tracking;
