//! Headless display detection, controller, and optional `winit` shell for `view.open` (#203).
//!
//! All camera math, lock-free 250 ms revision polling, and HUD compositing live in
//! `formora_render::view`. Any `winit` `EventLoop` / `create_window` lives strictly inside
//! `view_window/winit_shell.rs` behind `#[cfg(feature = "preview")]`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_render::view::{ViewMode, ViewState};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Summary returned when `view.open` exits cleanly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewOpenSummary {
    /// Last loaded project revision before the window closed.
    pub revision: u64,
    /// Display mode active when closed.
    pub mode: ViewMode,
    /// Selected entity ID when closed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// Number of revisions reloaded while the viewer was open.
    pub reloads: u64,
}

/// Returns `true` when an interactive display server appears available.
pub fn has_display() -> bool {
    if let Some(val) = std::env::var_os("FORMORA_NO_DISPLAY") {
        let lower = val.to_string_lossy().to_ascii_lowercase();
        if matches!(lower.as_str(), "1" | "true" | "yes") {
            return false;
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !display && !wayland {
            return false;
        }
    }
    true
}

/// Returns the standard `view.no_display` error when no display or windowing feature is available.
pub fn no_display_error(reason: &str) -> Error {
    Error::new(Code::ViewNoDisplay, "", reason).hint(
        "use `formora view snapshot --project <dir> --output view.png` in headless environments",
    )
}

/// Opens the read-only inspection window over `project_path`.
#[cfg(not(feature = "preview"))]
pub fn run_window(
    _project_path: &Path,
    _initial_state: ViewState,
    _width: u32,
    _height: u32,
) -> Result<ViewOpenSummary> {
    Err(no_display_error(
        "no display window is available in this build (preview feature disabled)",
    ))
}

#[cfg(feature = "preview")]
mod winit_shell;

#[cfg(feature = "preview")]
pub fn run_window(
    project_path: &Path,
    initial_state: ViewState,
    width: u32,
    height: u32,
) -> Result<ViewOpenSummary> {
    if !has_display() {
        return Err(no_display_error(
            "no display server is available to open the view window",
        ));
    }
    winit_shell::run_window(project_path, initial_state, width, height)
}
