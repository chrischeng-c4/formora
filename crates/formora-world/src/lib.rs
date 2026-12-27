//! Tiled terrain heightfields, additive height layers, normalized material layers,
//! deterministic world-coordinate fBm noise, closed-boundary erosion, and sky/weather ops.
//! See `docs/terrain.md` and `docs/sky.md`.
pub mod erosion;
pub mod grid;
pub mod noise;
pub mod operations;
pub mod pcg;
pub mod sky;
pub mod streaming;
