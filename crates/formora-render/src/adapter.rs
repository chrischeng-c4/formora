//! GPU adapter selection, `FORMORA_ADAPTER`, and `FORMORA_REQUIRE_GPU` helpers.
use formora_core::error::{Code, Error};
#[cfg(feature = "render")]
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Environment variable selecting the preferred GPU adapter (`auto`, `software`, `hardware`, or name substring).
pub const FORMORA_ADAPTER_ENV: &str = "FORMORA_ADAPTER";

/// Environment variable requiring GPU tests to fail instead of skipping when no adapter is available.
pub const FORMORA_REQUIRE_GPU_ENV: &str = "FORMORA_REQUIRE_GPU";

/// Returns `true` when `FORMORA_REQUIRE_GPU` is `"1"` or `"true"` (case-insensitive).
pub fn require_gpu_enabled() -> bool {
    std::env::var(FORMORA_REQUIRE_GPU_ENV)
        .ok()
        .is_some_and(|v| is_truthy_env(&v))
}

fn is_truthy_env(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
}

/// Parsed adapter selection request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterRequest {
    /// Prefer a hardware GPU adapter, falling back to a software `wgpu` adapter when available.
    Auto,
    /// Select only a software `wgpu` adapter (lavapipe, llvmpipe, swiftshader, WARP, `DeviceType::Cpu`).
    Software,
    /// Select only a hardware GPU adapter (`DiscreteGpu`, `IntegratedGpu`, or `VirtualGpu`).
    Hardware,
    /// Case-insensitive substring match against enumerated `wgpu` adapter names.
    Named(String),
}

impl AdapterRequest {
    /// Parse a selector string. Empty or whitespace-only values stay `Named("")` so runtime
    /// validation rejects them with `render.no_adapter` instead of silently defaulting to `auto`.
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            Self::Auto
        } else if trimmed.eq_ignore_ascii_case("software") {
            Self::Software
        } else if trimmed.eq_ignore_ascii_case("hardware") {
            Self::Hardware
        } else {
            Self::Named(trimmed.to_owned())
        }
    }

    /// Canonical display string for reports and error messages.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Software => "software",
            Self::Hardware => "hardware",
            Self::Named(name) => name.as_str(),
        }
    }

    /// Returns `true` when the request is `Auto`.
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// Resolve an explicit selector, falling back to `FORMORA_ADAPTER` and then `"auto"`.
pub fn resolve_adapter_request(explicit: Option<&str>) -> AdapterRequest {
    if let Some(raw) = explicit {
        return AdapterRequest::parse(raw);
    }
    if let Ok(env_val) = std::env::var(FORMORA_ADAPTER_ENV) {
        if !env_val.trim().is_empty() {
            return AdapterRequest::parse(&env_val);
        }
    }
    AdapterRequest::Auto
}

/// Metadata for the selected GPU adapter returned by `render.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedAdapterReport {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub is_software: bool,
    pub driver: String,
    pub driver_info: String,
}

/// Construct a `render.no_adapter` error describing the unavailable selector.
pub fn no_adapter_error(request: &AdapterRequest, available: &[String]) -> Error {
    let available_msg = if available.is_empty() {
        "none".to_owned()
    } else {
        available.join(", ")
    };
    Error::new(
        Code::RenderNoAdapter,
        "/adapter",
        format!(
            "no GPU adapter matched {:?} (available: {available_msg})",
            request.as_str()
        ),
    )
    .hint(
        "use --adapter auto, --adapter software, --adapter hardware, or an available adapter name",
    )
}

/// Construct the default primary `wgpu::Instance` (Vulkan / Metal / DX12 / BrowserWebGpu).
#[cfg(feature = "render")]
pub fn primary_instance() -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    })
}

/// Returns `true` when the `wgpu` adapter is a software / fallback rasterizer.
#[cfg(feature = "render")]
pub fn is_software_adapter(info: &wgpu::AdapterInfo) -> bool {
    if info.device_type == wgpu::DeviceType::Cpu {
        return true;
    }
    let name = info.name.to_ascii_lowercase();
    let driver = info.driver.to_ascii_lowercase();
    name.contains("lavapipe")
        || name.contains("llvmpipe")
        || name.contains("swiftshader")
        || name.contains("warp")
        || name.contains("microsoft basic render driver")
        || driver.contains("lavapipe")
        || driver.contains("llvmpipe")
}

/// Returns `true` when the `wgpu` adapter is a non-software hardware GPU.
#[cfg(feature = "render")]
pub fn is_hardware_adapter(info: &wgpu::AdapterInfo) -> bool {
    matches!(
        info.device_type,
        wgpu::DeviceType::DiscreteGpu
            | wgpu::DeviceType::IntegratedGpu
            | wgpu::DeviceType::VirtualGpu
    ) && !is_software_adapter(info)
}

#[cfg(feature = "render")]
fn hardware_rank(info: &wgpu::AdapterInfo) -> u8 {
    match info.device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        wgpu::DeviceType::Other => 4,
    }
}

#[cfg(feature = "render")]
fn sort_key(info: &wgpu::AdapterInfo) -> (bool, u8, String, String) {
    (
        is_software_adapter(info),
        hardware_rank(info),
        info.name.clone(),
        format!("{:?}", info.backend),
    )
}

/// Convert a `wgpu::Adapter` into a serializable [`SelectedAdapterReport`].
#[cfg(feature = "render")]
pub fn adapter_to_selected_report(adapter: &wgpu::Adapter) -> SelectedAdapterReport {
    let info = adapter.get_info();
    SelectedAdapterReport {
        is_software: is_software_adapter(&info),
        name: info.name,
        backend: format!("{:?}", info.backend),
        device_type: format!("{:?}", info.device_type),
        driver: info.driver,
        driver_info: info.driver_info,
    }
}

/// Enumerate sorted adapter names from `instance`.
#[cfg(feature = "render")]
pub fn available_adapter_names(instance: &wgpu::Instance) -> Vec<String> {
    let mut names: Vec<String> = instance
        .enumerate_adapters(wgpu::Backends::all())
        .into_iter()
        .map(|a| a.get_info().name)
        .collect();
    names.sort();
    names
}

/// Deterministically select a `wgpu::Adapter` matching `request`.
#[cfg(feature = "render")]
pub fn select_adapter(
    instance: &wgpu::Instance,
    request: &AdapterRequest,
    compatible_surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter> {
    let raw = instance.enumerate_adapters(wgpu::Backends::all());
    let mut candidates: Vec<(wgpu::Adapter, wgpu::AdapterInfo)> = raw
        .into_iter()
        .filter(|adapter| compatible_surface.is_none_or(|surf| adapter.is_surface_supported(surf)))
        .map(|adapter| {
            let info = adapter.get_info();
            (adapter, info)
        })
        .collect();
    let mut available: Vec<String> = candidates.iter().map(|(_, i)| i.name.clone()).collect();
    available.sort();

    candidates.sort_by(|(_, a), (_, b)| sort_key(a).cmp(&sort_key(b)));

    let chosen = match request {
        AdapterRequest::Auto => candidates.into_iter().next(),
        AdapterRequest::Software => candidates
            .into_iter()
            .find(|(_, info)| is_software_adapter(info)),
        AdapterRequest::Hardware => candidates
            .into_iter()
            .find(|(_, info)| is_hardware_adapter(info)),
        AdapterRequest::Named(query) => {
            if query.is_empty() {
                None
            } else {
                let needle = query.to_ascii_lowercase();
                candidates
                    .into_iter()
                    .find(|(_, info)| info.name.to_ascii_lowercase().contains(&needle))
            }
        }
    };

    chosen
        .map(|(adapter, _)| adapter)
        .ok_or_else(|| no_adapter_error(request, &available))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthy_env_parsing_accepts_1_and_true() {
        assert!(is_truthy_env("1"));
        assert!(is_truthy_env(" 1 "));
        assert!(is_truthy_env("true"));
        assert!(is_truthy_env("TRUE"));
        assert!(is_truthy_env("True"));
        assert!(!is_truthy_env("0"));
        assert!(!is_truthy_env("false"));
        assert!(!is_truthy_env(""));
    }

    #[test]
    fn adapter_request_parsing_is_case_insensitive_and_preserves_unknown() {
        assert_eq!(AdapterRequest::parse("auto"), AdapterRequest::Auto);
        assert_eq!(AdapterRequest::parse(" AUTO "), AdapterRequest::Auto);
        assert_eq!(AdapterRequest::parse("software"), AdapterRequest::Software);
        assert_eq!(AdapterRequest::parse("Software"), AdapterRequest::Software);
        assert_eq!(AdapterRequest::parse("hardware"), AdapterRequest::Hardware);
        assert_eq!(AdapterRequest::parse("HARDWARE"), AdapterRequest::Hardware);
        assert_eq!(
            AdapterRequest::parse("nonexistent_gpu"),
            AdapterRequest::Named("nonexistent_gpu".into())
        );
        assert_eq!(
            AdapterRequest::parse("   "),
            AdapterRequest::Named(String::new())
        );
    }

    #[cfg(feature = "render")]
    #[test]
    fn select_adapter_reports_no_adapter_on_empty_or_unmatched_noop_instance() {
        let empty = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions { enable: false },
                ..Default::default()
            },
            ..Default::default()
        });
        let err = select_adapter(&empty, &AdapterRequest::Auto, None).unwrap_err();
        assert_eq!(err.code, Code::RenderNoAdapter);

        let noop = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions { enable: true },
                ..Default::default()
            },
            ..Default::default()
        });
        let err_missing =
            select_adapter(&noop, &AdapterRequest::Named("does-not-exist".into()), None)
                .unwrap_err();
        assert_eq!(err_missing.code, Code::RenderNoAdapter);
        let err_empty =
            select_adapter(&noop, &AdapterRequest::Named(String::new()), None).unwrap_err();
        assert_eq!(err_empty.code, Code::RenderNoAdapter);
    }

    #[cfg(feature = "render")]
    #[test]
    fn software_detection_recognizes_lavapipe_and_warp_names() {
        let base = wgpu::AdapterInfo {
            name: String::new(),
            vendor: 0,
            device: 0,
            device_type: wgpu::DeviceType::Other,
            driver: String::new(),
            driver_info: String::new(),
            backend: wgpu::Backend::Vulkan,
        };
        assert!(is_software_adapter(&wgpu::AdapterInfo {
            device_type: wgpu::DeviceType::Cpu,
            ..base.clone()
        }));
        assert!(is_software_adapter(&wgpu::AdapterInfo {
            name: "llvmpipe (LLVM 17.0.6, 256 bits)".into(),
            ..base.clone()
        }));
        assert!(is_software_adapter(&wgpu::AdapterInfo {
            name: "Microsoft Basic Render Driver".into(),
            backend: wgpu::Backend::Dx12,
            ..base.clone()
        }));
        assert!(is_hardware_adapter(&wgpu::AdapterInfo {
            name: "Apple M3".into(),
            device_type: wgpu::DeviceType::IntegratedGpu,
            backend: wgpu::Backend::Metal,
            ..base
        }));
    }
}
