//! Fixed-tick deterministic runtime, headless play, input logs, and replay verification.
pub mod operations;
pub mod replay;
pub mod rng;
pub mod runtime;

pub use replay::{
    InputEvent, InputLog, Replay, ReplayCheckpoint, load_input_log, load_replay,
    validate_input_order, write_replay,
};
pub use rng::DeterministicRng;
pub use runtime::{
    EntityRuntimeState, GameOutcome, ReplayResult, RunSummary, Runtime, RuntimeSystem,
    StateQueryResult, TickContext, canonical_state_sha256,
};
