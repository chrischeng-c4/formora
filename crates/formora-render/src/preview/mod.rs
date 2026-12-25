//! Draws scene snapshots, offscreen or to a window that the caller owns.
mod buffers;
mod render;

pub use crate::geometry as math;
pub(crate) use render::NO_ADAPTER;
pub(crate) use render::render_placed_png;
pub use render::{PreparedLighting, PreparedScene, Renderer, render_png};
