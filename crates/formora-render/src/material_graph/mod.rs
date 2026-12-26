//! Material node graph WGSL compiler, CPU evaluator, and clean-room layered PBR BRDF.
//! See `docs/materials.md`.
pub mod brdf;
pub mod eval;
pub mod wgsl;

#[cfg(test)]
mod tests;

pub use brdf::{BrdfParams, LayeredBrdf, directional_hemispherical_albedo};
pub use eval::{EvalContext, EvaluatedMaterial, evaluate_graph, evaluate_material};
pub use wgsl::{CompiledMaterial, compile_material};
