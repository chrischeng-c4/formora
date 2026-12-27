//! Numerical image comparison (`image.compare`) and regression suite runner (`render.suite`).
//! See `docs/render-suite.md`.
use crate::cpu_raster::{RenderEngine, RenderPass};
use crate::exr_io::{LinearImage, read_image, write_exr_f32, write_rgba8_png};
use crate::operations::{ImageBytesRequest, render_image_bytes};
use formora_core::error::{Code, Error};
use formora_core::operation::{Project, Registry, Result};
use formora_core::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Minimum and maximum image side permitted for regression suite cases.
pub const MAX_SUITE_IMAGE_SIDE: u32 = 256;
pub const MIN_SUITE_IMAGE_SIDE: u32 = 16;
/// Maximum total reference image bytes permitted across a manifest (5 MiB).
pub const MAX_SUITE_REFERENCE_BYTES: u64 = 5 * 1024 * 1024;

/// Metric used by `image.compare` and `render.suite`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompareMetric {
    #[default]
    Rmse,
    MeanRel,
    MaxAbs,
    Ssim,
}

/// Measured error metrics between two same-sized images.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, JsonSchema)]
pub struct ImageMetrics {
    pub rmse: f64,
    pub mean_rel: f64,
    pub max_abs: f64,
    pub ssim: f64,
}

impl ImageMetrics {
    pub fn get(self, metric: CompareMetric) -> f64 {
        match metric {
            CompareMetric::Rmse => self.rmse,
            CompareMetric::MeanRel => self.mean_rel,
            CompareMetric::MaxAbs => self.max_abs,
            CompareMetric::Ssim => self.ssim,
        }
    }
}

/// Computes `rmse`, `mean_rel`, `max_abs`, and `ssim` over RGB channels in `f64` using `libm`.
pub fn compute_metrics(a: &LinearImage, b: &LinearImage) -> Result<ImageMetrics> {
    if a.width != b.width || a.height != b.height {
        return Err(Error::new(
            Code::ImageSizeMismatch,
            "",
            format!(
                "image dimensions differ: {}x{} vs {}x{}",
                a.width, a.height, b.width, b.height
            ),
        ));
    }
    let pixel_count = (a.width as usize) * (a.height as usize);
    let sample_count = (pixel_count * 3) as f64;
    let mut sum_sq = 0.0_f64;
    let mut sum_abs = 0.0_f64;
    let mut sum_b = 0.0_f64;
    let mut max_abs = 0.0_f64;

    for (pa, pb) in a.data.chunks_exact(4).zip(b.data.chunks_exact(4)) {
        for c in 0..3 {
            let va = f64::from(pa[c]);
            let vb = f64::from(pb[c]);
            if !va.is_finite() || !vb.is_finite() {
                return Err(Error::new(
                    Code::ImageInvalid,
                    "",
                    "image contains non-finite (NaN or Inf) pixel values",
                ));
            }
            let diff = (va - vb).abs();
            sum_sq += diff * diff;
            sum_abs += diff;
            sum_b += vb;
            if diff > max_abs {
                max_abs = diff;
            }
        }
    }

    let rmse = libm::sqrt(sum_sq / sample_count);
    let mean_abs = sum_abs / sample_count;
    let mean_b = sum_b / sample_count;
    let denom = mean_b.abs() + 1e-3;
    let mean_rel = mean_abs / denom;
    let ssim = compute_ssim_luma(a, b);
    Ok(ImageMetrics {
        rmse,
        mean_rel,
        max_abs,
        ssim,
    })
}

fn luma(px: &[f32]) -> f64 {
    0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2])
}

fn compute_ssim_luma(a: &LinearImage, b: &LinearImage) -> f64 {
    const C1: f64 = 0.01 * 0.01;
    const C2: f64 = 0.03 * 0.03;
    let w = a.width as usize;
    let h = a.height as usize;
    let win = if w >= 8 && h >= 8 { 8 } else { w.min(h).max(1) };

    let mut total = 0.0_f64;
    let mut windows = 0usize;
    let mut y0 = 0usize;
    while y0 < h {
        let y1 = (y0 + win).min(h);
        let mut x0 = 0usize;
        while x0 < w {
            let x1 = (x0 + win).min(w);
            let mut sum_a = 0.0_f64;
            let mut sum_b = 0.0_f64;
            let mut n = 0usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = (y * w + x) * 4;
                    sum_a += luma(&a.data[idx..idx + 4]);
                    sum_b += luma(&b.data[idx..idx + 4]);
                    n += 1;
                }
            }
            let nf = n as f64;
            let mu_a = sum_a / nf;
            let mu_b = sum_b / nf;
            let mut var_a = 0.0_f64;
            let mut var_b = 0.0_f64;
            let mut cov = 0.0_f64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = (y * w + x) * 4;
                    let da = luma(&a.data[idx..idx + 4]) - mu_a;
                    let db = luma(&b.data[idx..idx + 4]) - mu_b;
                    var_a += da * da;
                    var_b += db * db;
                    cov += da * db;
                }
            }
            if n > 1 {
                let d = (n - 1) as f64;
                var_a /= d;
                var_b /= d;
                cov /= d;
            }
            let num = (2.0 * mu_a * mu_b + C1) * (2.0 * cov + C2);
            let den = (mu_a * mu_a + mu_b * mu_b + C1) * (var_a + var_b + C2);
            total += num / den;
            windows += 1;
            x0 += win;
        }
        y0 += win;
    }
    if windows == 0 {
        1.0
    } else {
        total / (windows as f64)
    }
}

fn evaluate_threshold(value: f64, max: Option<f64>, min: Option<f64>) -> bool {
    if !value.is_finite() {
        return false;
    }
    if let Some(m) = max {
        if !m.is_finite() || value > m {
            return false;
        }
    }
    if let Some(m) = min {
        if !m.is_finite() || value < m {
            return false;
        }
    }
    true
}

fn write_diff_png(path: &Path, a: &LinearImage, b: &LinearImage) -> Result<()> {
    let count = (a.width as usize) * (a.height as usize);
    let mut rgba = Vec::with_capacity(count * 4);
    for (pa, pb) in a.data.chunks_exact(4).zip(b.data.chunks_exact(4)) {
        for c in 0..3 {
            let d = (f64::from(pa[c]) - f64::from(pb[c])).abs() * 4.0;
            let clamped = d.clamp(0.0, 1.0);
            rgba.push(libm::round(clamped * 255.0) as u8);
        }
        rgba.push(255);
    }
    write_rgba8_png(path, "/diff", a.width, a.height, &rgba)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageCompareInput {
    /// Path to the candidate image (.png or uncompressed scanline .exr).
    #[schemars(length(min = 1))]
    pub a: PathBuf,
    /// Path to the reference image (.png or uncompressed scanline .exr).
    #[schemars(length(min = 1))]
    pub b: PathBuf,
    /// Error metric used for pass/fail: rmse, mean_rel, max_abs, or ssim.
    #[serde(default)]
    pub metric: CompareMetric,
    /// Maximum allowed value for the selected metric (inclusive).
    #[serde(default)]
    pub max: Option<f64>,
    /// Minimum allowed value for the selected metric (inclusive).
    #[serde(default)]
    pub min: Option<f64>,
    /// Optional path to write an RGBA8 PNG visualizing per-pixel absolute difference.
    #[serde(default)]
    pub diff: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ImageCompareResult {
    /// True when the selected metric satisfies `max`/`min` thresholds.
    pub passed: bool,
    pub metric: CompareMetric,
    /// Measured value of `metric`.
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    pub rmse: f64,
    pub mean_rel: f64,
    pub max_abs: f64,
    pub ssim: f64,
    pub width: u32,
    pub height: u32,
    pub total_pixels: u64,
    pub format_a: String,
    pub format_b: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<PathBuf>,
}

/// Compares two PNG or linear EXR images and optionally writes a difference PNG.
pub fn compare_images(
    a: &Path,
    b: &Path,
    metric: CompareMetric,
    max: Option<f64>,
    min: Option<f64>,
    diff: Option<&Path>,
) -> Result<ImageCompareResult> {
    if let Some(m) = max {
        if !m.is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                "/max",
                "max threshold must be finite",
            ));
        }
    }
    if let Some(m) = min {
        if !m.is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                "/min",
                "min threshold must be finite",
            ));
        }
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(Error::new(
                Code::InputInvalid,
                "/min",
                format!("min threshold ({lo}) must not exceed max threshold ({hi})"),
            ));
        }
    }
    let (img_a, fmt_a) = read_image(a, "/a")?;
    let (img_b, fmt_b) = read_image(b, "/b")?;
    let metrics = compute_metrics(&img_a, &img_b)?;
    let value = metrics.get(metric);
    let passed = evaluate_threshold(value, max, min);
    if let Some(diff_path) = diff {
        write_diff_png(diff_path, &img_a, &img_b)?;
    }
    Ok(ImageCompareResult {
        passed,
        metric,
        value,
        max,
        min,
        rmse: metrics.rmse,
        mean_rel: metrics.mean_rel,
        max_abs: metrics.max_abs,
        ssim: metrics.ssim,
        width: img_a.width,
        height: img_a.height,
        total_pixels: u64::from(img_a.width) * u64::from(img_a.height),
        format_a: fmt_a.as_str().to_owned(),
        format_b: fmt_b.as_str().to_owned(),
        diff: diff.map(ToOwned::to_owned),
    })
}

// ---- render.suite ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenderSuiteInput {
    /// Path to the suite JSON manifest.
    #[schemars(length(min = 1))]
    pub manifest: PathBuf,
    /// Optional path to write the JSON suite report.
    #[serde(default)]
    pub report: Option<PathBuf>,
    /// Overwrite reference images with rendered outputs instead of comparing.
    #[serde(default)]
    pub update_reference: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteManifest {
    pub version: u32,
    pub cases: Vec<SuiteCase>,
}

fn default_case_side() -> u32 {
    128
}

fn default_case_passes() -> Vec<RenderPass> {
    vec![RenderPass::Color]
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteCase {
    pub name: String,
    pub operations: Vec<Value>,
    #[serde(default)]
    pub engine: RenderEngine,
    #[serde(default = "default_case_side")]
    pub width: u32,
    #[serde(default = "default_case_side")]
    pub height: u32,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default = "default_case_passes")]
    pub passes: Vec<RenderPass>,
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub metric: CompareMetric,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub min: Option<f64>,
    pub reference: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    Passed,
    Failed,
    Skipped,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SuiteCounts {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub updated: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SuiteCaseResult {
    pub name: String,
    pub engine: RenderEngine,
    pub status: CaseStatus,
    pub width: u32,
    pub height: u32,
    pub seed: u64,
    pub metric: CompareMetric,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<ImageMetrics>,
    pub reference: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SuiteReport {
    /// True when no case failed (`failed == 0`).
    pub passed: bool,
    pub total: usize,
    pub skipped: usize,
    pub failed: usize,
    pub counts: SuiteCounts,
    pub reference_bytes: u64,
    pub cases: Vec<SuiteCaseResult>,
}

fn has_gpu_adapter(disable_gpu: bool) -> bool {
    if disable_gpu {
        return false;
    }
    #[cfg(feature = "preview")]
    {
        crate::core::gpu::UnifiedRenderer::new().is_ok()
    }
    #[cfg(not(feature = "preview"))]
    {
        false
    }
}

/// Runs a regression suite manifest using an in-memory project per case.
pub fn run_suite(
    registry: &Registry,
    manifest_path: &Path,
    report_path: Option<&Path>,
    update_reference: bool,
) -> Result<SuiteReport> {
    let disable_gpu =
        std::env::var_os("FORMORA_DISABLE_GPU").is_some_and(|v| !v.is_empty() && v != "0");
    run_suite_with_gpu_flag(
        registry,
        manifest_path,
        report_path,
        update_reference,
        disable_gpu,
    )
}

pub fn run_suite_with_gpu_flag(
    registry: &Registry,
    manifest_path: &Path,
    report_path: Option<&Path>,
    update_reference: bool,
    disable_gpu: bool,
) -> Result<SuiteReport> {
    let text = std::fs::read_to_string(manifest_path).map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            "/manifest",
            format!("cannot read manifest {}: {e}", manifest_path.display()),
        )
    })?;
    let manifest: SuiteManifest = serde_json::from_str(&text).map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            "/manifest",
            format!("invalid suite manifest {}: {e}", manifest_path.display()),
        )
    })?;
    if manifest.version != 1 {
        return Err(Error::new(
            Code::ImageInvalid,
            "/manifest",
            format!("unsupported suite manifest version {}", manifest.version),
        ));
    }

    let base_dir = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Pre-validate dimensions and total reference image bytes.
    let mut reference_bytes = 0u64;
    for (idx, case) in manifest.cases.iter().enumerate() {
        for (field, side) in [("width", case.width), ("height", case.height)] {
            if !(MIN_SUITE_IMAGE_SIDE..=MAX_SUITE_IMAGE_SIDE).contains(&side) {
                return Err(Error::new(
                    Code::RenderSizeLimit,
                    format!("/cases/{idx}/{field}"),
                    format!(
                        "suite case {:?} {field} must be {MIN_SUITE_IMAGE_SIDE}..={MAX_SUITE_IMAGE_SIDE}, not {side}",
                        case.name
                    ),
                ));
            }
        }
        let ref_path = resolve_ref(base_dir, &case.reference);
        if let Ok(meta) = std::fs::metadata(&ref_path) {
            if meta.is_file() {
                reference_bytes = reference_bytes.saturating_add(meta.len());
            }
        }
    }
    if reference_bytes > MAX_SUITE_REFERENCE_BYTES && !update_reference {
        return Err(Error::new(
            Code::LimitExceeded,
            "/manifest",
            format!(
                "total reference images ({reference_bytes} bytes) exceed limit of {MAX_SUITE_REFERENCE_BYTES} bytes"
            ),
        ));
    }

    let gpu_available = has_gpu_adapter(disable_gpu);
    let mut results = Vec::with_capacity(manifest.cases.len());
    let mut counts = SuiteCounts {
        total: manifest.cases.len(),
        passed: 0,
        failed: 0,
        skipped: 0,
        updated: 0,
    };
    let mut updated_bytes = 0u64;

    for case in &manifest.cases {
        let ref_path = resolve_ref(base_dir, &case.reference);
        if case.engine == RenderEngine::Gpu && !gpu_available {
            counts.skipped += 1;
            results.push(SuiteCaseResult {
                name: case.name.clone(),
                engine: case.engine,
                status: CaseStatus::Skipped,
                width: case.width,
                height: case.height,
                seed: case.seed,
                metric: case.metric,
                value: None,
                max: case.max,
                min: case.min,
                metrics: None,
                reference: case.reference.clone(),
                reason: Some("no GPU adapter available".to_owned()),
                error: None,
            });
            continue;
        }

        let scene = match build_scene(registry, &case.operations) {
            Ok(s) => s,
            Err(err) => {
                counts.failed += 1;
                results.push(SuiteCaseResult {
                    name: case.name.clone(),
                    engine: case.engine,
                    status: CaseStatus::Failed,
                    width: case.width,
                    height: case.height,
                    seed: case.seed,
                    metric: case.metric,
                    value: None,
                    max: case.max,
                    min: case.min,
                    metrics: None,
                    reference: case.reference.clone(),
                    reason: None,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };

        let render_engine = if case.engine == RenderEngine::Auto && !gpu_available {
            RenderEngine::Cpu
        } else {
            case.engine
        };
        let req = ImageBytesRequest {
            width: Some(case.width),
            height: Some(case.height),
            view: case.view.clone(),
            passes: case.passes.clone(),
            engine: render_engine,
            adapter: None,
            cluster_lod: false,
            pixel_error: 1.0,
            occlusion_culling: true,
        };
        let rendered =
            match render_image_bytes(registry, &scene, &req, case.width, MAX_SUITE_IMAGE_SIDE) {
                Ok(r) => r,
                Err(err) => {
                    counts.failed += 1;
                    results.push(SuiteCaseResult {
                        name: case.name.clone(),
                        engine: case.engine,
                        status: CaseStatus::Failed,
                        width: case.width,
                        height: case.height,
                        seed: case.seed,
                        metric: case.metric,
                        value: None,
                        max: case.max,
                        min: case.min,
                        metrics: None,
                        reference: case.reference.clone(),
                        reason: None,
                        error: Some(err.to_string()),
                    });
                    continue;
                }
            };

        if update_reference {
            if let Some(parent) = ref_path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            let write_res = if ref_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exr"))
            {
                crate::exr_io::decode_png_linear(
                    &rendered.png,
                    Path::new("<rendered>"),
                    "/reference",
                    crate::exr_io::MAX_IMAGE_PIXELS,
                )
                .and_then(|img| write_exr_f32(&ref_path, &img))
            } else {
                std::fs::write(&ref_path, &rendered.png).map_err(|e| {
                    Error::new(
                        Code::RenderFailed,
                        "/reference",
                        format!("cannot write {}: {e}", ref_path.display()),
                    )
                })
            };
            match write_res {
                Ok(()) => {
                    if let Ok(m) = std::fs::metadata(&ref_path) {
                        updated_bytes = updated_bytes.saturating_add(m.len());
                    }
                    counts.updated += 1;
                    results.push(SuiteCaseResult {
                        name: case.name.clone(),
                        engine: case.engine,
                        status: CaseStatus::Updated,
                        width: case.width,
                        height: case.height,
                        seed: case.seed,
                        metric: case.metric,
                        value: Some(0.0),
                        max: case.max,
                        min: case.min,
                        metrics: None,
                        reference: case.reference.clone(),
                        reason: Some("reference updated".to_owned()),
                        error: None,
                    });
                }
                Err(err) => {
                    counts.failed += 1;
                    results.push(SuiteCaseResult {
                        name: case.name.clone(),
                        engine: case.engine,
                        status: CaseStatus::Failed,
                        width: case.width,
                        height: case.height,
                        seed: case.seed,
                        metric: case.metric,
                        value: None,
                        max: case.max,
                        min: case.min,
                        metrics: None,
                        reference: case.reference.clone(),
                        reason: None,
                        error: Some(err.to_string()),
                    });
                }
            }
            continue;
        }

        let cand = match crate::exr_io::decode_png_linear(
            &rendered.png,
            Path::new("<rendered>"),
            "/case",
            crate::exr_io::MAX_IMAGE_PIXELS,
        ) {
            Ok(img) => img,
            Err(err) => {
                counts.failed += 1;
                results.push(SuiteCaseResult {
                    name: case.name.clone(),
                    engine: case.engine,
                    status: CaseStatus::Failed,
                    width: case.width,
                    height: case.height,
                    seed: case.seed,
                    metric: case.metric,
                    value: None,
                    max: case.max,
                    min: case.min,
                    metrics: None,
                    reference: case.reference.clone(),
                    reason: None,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };
        let (ref_img, _) = match read_image(&ref_path, "/reference") {
            Ok(pair) => pair,
            Err(err) => {
                counts.failed += 1;
                results.push(SuiteCaseResult {
                    name: case.name.clone(),
                    engine: case.engine,
                    status: CaseStatus::Failed,
                    width: case.width,
                    height: case.height,
                    seed: case.seed,
                    metric: case.metric,
                    value: None,
                    max: case.max,
                    min: case.min,
                    metrics: None,
                    reference: case.reference.clone(),
                    reason: None,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };
        let metrics = match compute_metrics(&cand, &ref_img) {
            Ok(m) => m,
            Err(err) => {
                counts.failed += 1;
                results.push(SuiteCaseResult {
                    name: case.name.clone(),
                    engine: case.engine,
                    status: CaseStatus::Failed,
                    width: case.width,
                    height: case.height,
                    seed: case.seed,
                    metric: case.metric,
                    value: None,
                    max: case.max,
                    min: case.min,
                    metrics: None,
                    reference: case.reference.clone(),
                    reason: None,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };
        let value = metrics.get(case.metric);
        let ok = evaluate_threshold(value, case.max, case.min);
        if ok {
            counts.passed += 1;
        } else {
            counts.failed += 1;
        }
        results.push(SuiteCaseResult {
            name: case.name.clone(),
            engine: case.engine,
            status: if ok {
                CaseStatus::Passed
            } else {
                CaseStatus::Failed
            },
            width: case.width,
            height: case.height,
            seed: case.seed,
            metric: case.metric,
            value: Some(value),
            max: case.max,
            min: case.min,
            metrics: Some(metrics),
            reference: case.reference.clone(),
            reason: if ok {
                None
            } else {
                Some(format!(
                    "metric {:?} value {value:.6} exceeded threshold (max={:?}, min={:?})",
                    case.metric, case.max, case.min
                ))
            },
            error: None,
        });
    }

    let report = SuiteReport {
        passed: counts.failed == 0,
        total: counts.total,
        skipped: counts.skipped,
        failed: counts.failed,
        counts,
        reference_bytes: if update_reference {
            updated_bytes
        } else {
            reference_bytes
        },
        cases: results,
    };

    if let Some(path) = report_path {
        let json = serde_json::to_string_pretty(&report).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/report",
                format!("cannot serialize suite report: {e}"),
            )
        })?;
        std::fs::write(path, format!("{json}\n")).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/report",
                format!("cannot write report {}: {e}", path.display()),
            )
        })?;
    }

    Ok(report)
}

fn resolve_ref(base_dir: &Path, reference: &Path) -> PathBuf {
    if reference.is_absolute() {
        reference.to_path_buf()
    } else {
        base_dir.join(reference)
    }
}

fn build_scene(registry: &Registry, operations: &[Value]) -> Result<Scene> {
    let scene = Scene::default();
    if operations.is_empty() {
        return Ok(scene);
    }
    let outcome = registry.run(
        "batch.run",
        json!({ "operations": operations }),
        Some(Project::of(&scene)),
    )?;
    Ok(outcome.scene.unwrap_or(scene))
}
