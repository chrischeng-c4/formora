//! The library behind the `formora` binary: commands, MCP server, preview windows and importers.
//!
//! The modules of the lower crates keep their public paths here.
pub mod agent;
pub mod baseline;
pub mod bench;
pub mod guide;
pub mod model_package;
pub mod operations;
pub mod parity;
#[cfg(feature = "preview")]
pub mod pbr_renderer;
pub mod play_window;
#[cfg(feature = "preview")]
pub mod preview;
pub mod profile;
pub mod runtime;
pub mod session;
pub mod system_info;
pub mod usd;
pub mod view_window;

use formora_core::json;
pub use formora_core::{
    call, changes, error, evaluated, lighting, operation, postfx, project, scene, scene_store,
    schema, serve, sky, transforms,
};
#[cfg(feature = "render")]
pub use formora_render::material_renderer;
pub use formora_render::{adapter, geometry, headless, material_project, postfx as render_postfx};

/// Mesh data, and the triangulation that `formora-mesh` adds to it.
pub mod mesh {
    pub use formora_core::mesh::*;
    pub use formora_mesh::{
        DiagnosticCode, PolygonTriangle, Tessellate, Tessellation, TessellationDiagnostic,
    };
}
