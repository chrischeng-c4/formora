//! Tiled terrain heightfields, additive height layers, normalized material layers,
//! deterministic world-coordinate fBm noise, closed-boundary erosion, sky/weather, water, roads, and buildings.
//! See `docs/terrain.md`, `docs/sky.md`, and `docs/water-road-building.md`.
pub mod building;
pub mod erosion;
pub mod grid;
pub mod noise;
pub mod operations;
pub mod pcg;
pub mod road;
pub mod sky;
pub mod streaming;
pub mod water;
