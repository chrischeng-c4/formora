//! Fixed-tick deterministic runtime, headless play, input logs, and replay verification.
pub mod events;
pub mod operations;
pub mod replay;
pub mod rng;
pub mod runtime;
pub mod script;

pub use events::{EventFsmScriptSystem, GameEvent};
pub use replay::{
    InputEvent, InputLog, Replay, ReplayCheckpoint, load_input_log, load_replay,
    validate_input_order, write_replay,
};
pub use rng::DeterministicRng;
pub use runtime::{
    EntityRuntimeState, GameOutcome, ReplayResult, RunSummary, Runtime, RuntimeSystem,
    StateQueryResult, TickContext, canonical_state_sha256, verify_replay,
    verify_replay_with_assets,
};
pub use script::{
    ScriptCheckProblem, ScriptCheckResult, ValidatedScript, check_script_bytes,
    parse_and_validate_script,
};
