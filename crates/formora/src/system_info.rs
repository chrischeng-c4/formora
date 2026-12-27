//! `system.info` operation reporting binary version, target triple, compiled features, and adapters.
use crate::operation::{Operation, QueryContext, RegistrationError, Registry, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// One rendering backend entry reported by `system.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemAdapterInfo {
    /// Human-readable adapter name (`"cpu"` for the built-in CPU software rasterizer).
    pub name: String,
    /// Backend category: `"hardware"`, `"software"`, or `"cpu_rasterizer"`.
    pub kind: String,
    /// Graphics backend name (`"Metal"`, `"Vulkan"`, `"Dx12"`, `"Cpu"`, etc.).
    pub backend: String,
    /// Device classification (`"DiscreteGpu"`, `"IntegratedGpu"`, `"Cpu"`, `"CpuRasterizer"`, etc.).
    pub device_type: String,
    /// `true` for software `wgpu` adapters and the built-in CPU rasterizer.
    pub is_software: bool,
}

/// Output returned by `system.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemInfoReport {
    /// Formora package version (`env!("CARGO_PKG_VERSION")`).
    pub version: String,
    /// Compile-time Rust target triple matching the CI matrix.
    pub target: String,
    /// Matching `cook.build` target name, or `null` on unsupported hosts.
    pub cook_target: Option<String>,
    /// Operating system (`std::env::consts::OS`).
    pub os: String,
    /// CPU architecture (`std::env::consts::ARCH`).
    pub arch: String,
    /// Sorted list of compiled Cargo features.
    pub features: Vec<String>,
    /// Available rendering adapters (always includes the built-in `"cpu"` rasterizer).
    pub adapters: Vec<SystemAdapterInfo>,
}

/// Compile-time Rust target triple matching CI matrix targets.
pub fn compile_target() -> String {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu".to_owned()
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc".to_owned()
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin".to_owned()
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin".to_owned()
    } else {
        format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
    }
}

/// Sorted list of compiled Cargo features enabled on this binary.
pub fn compiled_features() -> Vec<String> {
    [
        (cfg!(feature = "preview"), "preview"),
        (cfg!(feature = "render"), "render"),
    ]
    .into_iter()
    .filter(|&(enabled, _)| enabled)
    .map(|(_, name)| name.to_owned())
    .collect()
}

/// Collect system version, target, compiled features, and available adapters.
pub fn collect_info() -> SystemInfoReport {
    let mut adapters = Vec::new();
    #[cfg(feature = "render")]
    {
        let report = formora_render::core::gpu::inspect_adapters();
        for adapter in report.adapters {
            let kind = if adapter.is_software {
                "software"
            } else {
                "hardware"
            };
            adapters.push(SystemAdapterInfo {
                name: adapter.name,
                kind: kind.to_owned(),
                backend: adapter.backend,
                device_type: adapter.device_type,
                is_software: adapter.is_software,
            });
        }
    }
    adapters.push(SystemAdapterInfo {
        name: "cpu".to_owned(),
        kind: "cpu_rasterizer".to_owned(),
        backend: "Cpu".to_owned(),
        device_type: "CpuRasterizer".to_owned(),
        is_software: true,
    });
    SystemInfoReport {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        target: compile_target(),
        cook_target: formora_game::cook::host_target().map(str::to_owned),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        features: compiled_features(),
        adapters,
    }
}

fn system_info_op(_: &mut QueryContext, _: Nothing) -> Result<SystemInfoReport> {
    Ok(collect_info())
}

/// Register `system.info` on `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add(
        Operation::query(
            "system.info",
            "Report Formora version, target triple, compiled features, and available adapters",
            system_info_op,
        )
        .without_project()
        .example(json!({})),
    )
}
