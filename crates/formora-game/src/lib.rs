//! Fixed-tick deterministic runtime, headless play, input logs, and replay verification.
pub mod cook;
pub mod ai;
pub mod events;
pub mod nav_ai_ops;
pub mod navmesh;
pub mod net;
pub mod occluders;
pub mod operations;
pub mod package;
pub mod planar;
pub mod play_window;
pub mod ragdoll;
pub mod replay;
pub mod rng;
pub mod runtime;
pub mod save;
pub mod script;
pub mod spatial;
pub mod strike;
pub mod template;
pub mod ttf;
pub mod ui;
pub mod ui_font;

pub use events::{EventFsmScriptSystem, GameEvent};
pub use occluders::Occluders;
pub use play_window::{
    DEFAULT_MOUSE_SENSITIVITY, DeviceEvent, GamepadSource, MAX_FRAME_DT, NullGamepadSource,
    PlaySession, PlayWindowConfig, PlayWindowSummary, check_tick_limit,
};
pub use replay::{
    InputEvent, InputLog, Replay, ReplayCheckpoint, load_input_log, load_replay,
    validate_input_order, write_input_log, write_replay,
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
