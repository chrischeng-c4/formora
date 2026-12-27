//! Draws scene snapshots, offscreen or to a window that the caller owns.
mod buffers;
mod presenter;
mod render;

pub use crate::geometry as math;
pub use presenter::RgbaPresenter;
pub use render::{PreparedLighting, PreparedScene, Renderer, render_png};
