//! Tiled terrain heightfields, additive height layers, normalized material layers,
//! deterministic world-coordinate fBm noise, and closed-boundary erosion.
//! See `docs/terrain.md`.
pub mod erosion;
pub mod grid;
pub mod noise;
pub mod operations;
pub mod pcg;
pub mod streaming;
