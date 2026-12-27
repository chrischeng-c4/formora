//! Deterministic scene cost accounting, named budgets, timing statistics, and report comparison.
//! See `docs/profiling.md`.
use crate::evaluated::EvaluatedScene;
use crate::scene::{EntityKind, Geometry, Result, Scene, fail, valid_id};
use crate::texture::{TextureAsset, TextureFormat};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum simulation ticks accepted by `profile.run`.
pub const MAX_PROFILE_TICKS: u64 = 100_000;

/// Maximum offscreen render frames accepted by `profile.run`.
pub const MAX_PROFILE_FRAMES: u64 = 100_000;

/// Maximum Chrome trace events allowed in one trace output file.
pub const MAX_TRACE_EVENTS: usize = 1_000_000;

/// Number of leading warm-up iterations discarded when more than this many samples run.
pub const WARMUP_ITERATIONS: usize = 10;

/// Maximum contributor entries reported per exceeded metric.
pub const TOP_CONTRIBUTORS: usize = 10;

/// Default maximum allowed regression percentage in `profile.compare`.
pub const DEFAULT_MAX_REGRESSION_PERCENT: f64 = 20.0;

/// Packed unified GPU vertex stride in bytes (`size_of::<ExtractedVertex>()`).
pub const EXTRACTED_VERTEX_BYTES: u64 = 80;

/// Index size in bytes (`u32`).
pub const INDEX_BYTES: u64 = 4;

/// Named performance and resource budget stored in `Scene::budgets`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BudgetSpec {
    /// Maximum evaluated triangles across visible mesh elements (including instances).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triangles: Option<u64>,
    /// Maximum evaluated vertices across visible mesh elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertices: Option<u64>,
    /// Maximum deterministic draw-call batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_calls: Option<u64>,
    /// Maximum visible expanded instance copy elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<u64>,
    /// Maximum visible light elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lights: Option<u64>,
    /// Maximum GPU resident texture/image bytes (including full mip chains).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_bytes: Option<u64>,
    /// Maximum deterministic GPU vertex + index byte estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_bytes: Option<u64>,
    /// Maximum authored entity count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entities: Option<u64>,
    /// Maximum total cooked payload bytes (`project.json` + reachable `assets/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooked_bytes: Option<u64>,
    /// Maximum p95 simulation tick time in milliseconds (checked only with `--include-timing true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_p95_ms: Option<f64>,
    /// Maximum p95 frame render time in milliseconds (checked only with `--include-timing true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_p95_ms: Option<f64>,
}

impl BudgetSpec {
    /// Returns true when no metric limits are configured on this budget.
    pub fn is_empty(&self) -> bool {
        self.triangles.is_none()
            && self.vertices.is_none()
            && self.draw_calls.is_none()
            && self.instances.is_none()
            && self.lights.is_none()
            && self.texture_bytes.is_none()
            && self.mesh_bytes.is_none()
            && self.entities.is_none()
            && self.cooked_bytes.is_none()
            && self.tick_p95_ms.is_none()
            && self.frame_p95_ms.is_none()
    }
}

/// Validates a single named budget entry inside `Scene::validate` / `delta::validate`.
pub(crate) fn validate_entry(name: &str, spec: &BudgetSpec) -> Result<()> {
    if !valid_id(name) {
        return fail(format!("invalid budget name: {name}"));
    }
    if let Some(ms) = spec.tick_p95_ms {
        if !ms.is_finite() || ms < 0.0 {
            return fail(format!(
                "budget {name}: tick_p95_ms must be finite and non-negative"
            ));
        }
    }
    if let Some(ms) = spec.frame_p95_ms {
        if !ms.is_finite() || ms < 0.0 {
            return fail(format!(
                "budget {name}: frame_p95_ms must be finite and non-negative"
            ));
        }
    }
    Ok(())
}

/// Validates all named budgets stored on `scene`.
pub(crate) fn validate(scene: &Scene) -> Result<()> {
    for (name, spec) in &scene.budgets {
        validate_entry(name, spec)?;
    }
    Ok(())
}

/// Exact integer count or floating-point millisecond value used in budget violations and comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MetricValue {
    Count(u64),
    Ms(f64),
}

/// One attributed contributor entry sorted deterministically by `(value DESC, id ASC)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Contributor {
    pub id: String,
    pub value: u64,
}

/// Clock-independent deterministic cost metrics computed from scene state and cook payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeterministicStats {
    pub triangles: u64,
    pub vertices: u64,
    pub draw_calls: u64,
    pub instances: u64,
    pub lights: u64,
    pub texture_bytes: u64,
    pub mesh_bytes: u64,
    pub entities: u64,
    pub cooked_bytes: u64,
}

impl DeterministicStats {
    /// Returns metrics as ordered `(metric_name, value)` pairs.
    pub fn as_pairs(&self) -> [(&'static str, u64); 9] {
        [
            ("triangles", self.triangles),
            ("vertices", self.vertices),
            ("draw_calls", self.draw_calls),
            ("instances", self.instances),
            ("lights", self.lights),
            ("texture_bytes", self.texture_bytes),
            ("mesh_bytes", self.mesh_bytes),
            ("entities", self.entities),
            ("cooked_bytes", self.cooked_bytes),
        ]
    }
}

/// Timing summary in milliseconds after optional warm-up discard.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TimingStats {
    /// Number of measured iterations included in the summary.
    pub samples: usize,
    /// Number of initial warm-up iterations discarded.
    pub warmup_discarded: usize,
    /// Median duration in milliseconds, or `null` if no samples were measured.
    pub median_ms: Option<f64>,
    /// 95th-percentile duration in milliseconds, or `null` if no samples were measured.
    pub p95_ms: Option<f64>,
    /// Maximum duration in milliseconds, or `null` if no samples were measured.
    pub max_ms: Option<f64>,
}

impl TimingStats {
    /// Empty timing summary with `null` statistics.
    pub fn empty() -> Self {
        Self {
            samples: 0,
            warmup_discarded: 0,
            median_ms: None,
            p95_ms: None,
            max_ms: None,
        }
    }

    /// Computes median, p95 (nearest-rank), and max in milliseconds, discarding the first
    /// [`WARMUP_ITERATIONS`] samples when more than [`WARMUP_ITERATIONS`] samples are supplied.
    pub fn from_samples_ms(all_samples: &[f64]) -> Self {
        if all_samples.is_empty() {
            return Self::empty();
        }
        let (warmup_discarded, slice) = if all_samples.len() > WARMUP_ITERATIONS {
            (WARMUP_ITERATIONS, &all_samples[WARMUP_ITERATIONS..])
        } else {
            (0, all_samples)
        };
        let mut sorted: Vec<f64> = slice.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return Self {
                samples: 0,
                warmup_discarded,
                median_ms: None,
                p95_ms: None,
                max_ms: None,
            };
        }
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        let median = if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) * 0.5
        };
        let p95_rank = (libm::ceil(0.95 * (n as f64)) as usize).clamp(1, n);
        let p95 = sorted[p95_rank - 1];
        let max = sorted[n - 1];
        Self {
            samples: n,
            warmup_discarded,
            median_ms: Some(median),
            p95_ms: Some(p95),
            max_ms: Some(max),
        }
    }
}

/// One exceeded budget entry returned by `budget.check` (and reused by diagnostics).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BudgetViolation {
    pub budget: String,
    pub metric: String,
    pub limit: MetricValue,
    pub actual: MetricValue,
    pub top_contributors: Vec<Contributor>,
}

/// Deterministic scene metrics paired with top-10 contributor lists keyed by metric name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneMetrics {
    pub stats: DeterministicStats,
    pub contributors: BTreeMap<String, Vec<Contributor>>,
}

/// Computes the exact GPU resident byte size of a texture tile with `mip_count` levels down to `1x1`.
///
/// For `1024x1024` RGBA8 (`bytes_per_pixel = 4`, `mip_count = 11`):
/// `4194304 + 1048576 + 262144 + 65536 + 16384 + 4096 + 1024 + 256 + 64 + 16 + 4 = 5,592,404`.
pub fn texture_mip_bytes(width: u32, height: u32, mip_count: u32, bytes_per_pixel: u64) -> u64 {
    let max_mips = crate::texture::mip_count_for(width.max(1), height.max(1));
    let levels = mip_count.clamp(1, max_mips);
    let mut total = 0_u64;
    for level in 0..levels {
        let shift = level.min(31);
        let w = u64::from((width >> shift).max(1));
        let h = u64::from((height >> shift).max(1));
        total = total.saturating_add(w.saturating_mul(h).saturating_mul(bytes_per_pixel));
    }
    total
}

/// Returns the GPU resident bytes per pixel for a stored [`TextureFormat`].
pub fn texture_bytes_per_pixel(format: TextureFormat) -> u64 {
    match format {
        TextureFormat::Png | TextureFormat::Jpeg => 4,
        TextureFormat::Hdr | TextureFormat::Exr => 16,
    }
}

/// Computes the GPU resident byte cost of one [`TextureAsset`] across all UDIM tiles and mip levels.
pub fn texture_asset_bytes(asset: &TextureAsset) -> u64 {
    let bpp = texture_bytes_per_pixel(asset.format);
    let per_tile = texture_mip_bytes(asset.width, asset.height, asset.mip_count, bpp);
    let tile_count = u64::try_from(asset.tiles.len().max(1)).unwrap_or(1);
    per_tile.saturating_mul(tile_count)
}

/// Sorts contributors deterministically by `(value DESC, id ASC)` and keeps at most [`TOP_CONTRIBUTORS`].
pub fn top_contributors(map: BTreeMap<String, u64>) -> Vec<Contributor> {
    let mut list: Vec<Contributor> = map
        .into_iter()
        .filter(|(_, value)| *value > 0)
        .map(|(id, value)| Contributor { id, value })
        .collect();
    list.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.id.cmp(&b.id)));
    list.truncate(TOP_CONTRIBUTORS);
    list
}

/// Computes deterministic scene cost metrics and top-10 contributor lists from `scene` and `evaluated`.
///
/// When `cooked_bytes` is `Some(bytes)`, it is recorded directly (computed in memory via
/// `formora_game::cook`). When `None`, `cooked_bytes` is set to `0`.
pub fn compute_scene_metrics(
    scene: &Scene,
    evaluated: &EvaluatedScene,
    cooked_bytes: Option<u64>,
) -> SceneMetrics {
    let mut triangles = 0_u64;
    let mut vertices = 0_u64;
    let mut instances = 0_u64;
    let mut lights = 0_u64;
    let mut mesh_bytes = 0_u64;

    let mut tri_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut vert_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut inst_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut light_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut mesh_byte_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut entity_contrib: BTreeMap<String, u64> = BTreeMap::new();
    let mut draw_batches: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut seen_mesh_assets: BTreeSet<String> = BTreeSet::new();

    for (elem_id, elem) in &evaluated.elements {
        if !elem.visible {
            continue;
        }
        match &elem.content {
            EntityKind::Light { .. } => {
                lights = lights.saturating_add(1);
                light_contrib.insert(elem_id.clone(), 1);
            }
            EntityKind::Mesh { geometry, material } => {
                let is_instance_copy = elem_id.contains('/');
                if is_instance_copy {
                    instances = instances.saturating_add(1);
                    inst_contrib.insert(elem_id.clone(), 1);
                }

                let (elem_tris, elem_verts, geom_key, unique_mesh_asset_id) = match geometry {
                    Geometry::Cube { .. } => (12_u64, 8_u64, "primitive:cube".to_owned(), None),
                    Geometry::Plane { .. } => (2_u64, 4_u64, "primitive:plane".to_owned(), None),
                    Geometry::Asset { id: mesh_id } => {
                        let (t, v) = evaluated
                            .meshes
                            .get(mesh_id)
                            .and_then(|em| em.mesh.get().ok())
                            .map(|asset| {
                                let poly_tris = asset
                                    .polygons
                                    .values()
                                    .map(|p| p.vertices.len().saturating_sub(2) as u64)
                                    .sum::<u64>();
                                let total_t =
                                    (asset.triangles.len() as u64).saturating_add(poly_tris);
                                (total_t, asset.vertices.len() as u64)
                            })
                            .unwrap_or((0, 0));
                        (t, v, format!("mesh:{mesh_id}"), Some(mesh_id.clone()))
                    }
                };

                triangles = triangles.saturating_add(elem_tris);
                vertices = vertices.saturating_add(elem_verts);
                tri_contrib.insert(elem_id.clone(), elem_tris);
                vert_contrib.insert(elem_id.clone(), elem_verts);

                if let Some(mesh_id) = unique_mesh_asset_id {
                    if seen_mesh_assets.insert(mesh_id.clone()) {
                        let bytes = elem_verts
                            .saturating_mul(EXTRACTED_VERTEX_BYTES)
                            .saturating_add(
                                elem_tris.saturating_mul(3).saturating_mul(INDEX_BYTES),
                            );
                        mesh_bytes = mesh_bytes.saturating_add(bytes);
                        mesh_byte_contrib.insert(format!("mesh_asset/{mesh_id}"), bytes);
                    }
                } else {
                    let bytes = elem_verts
                        .saturating_mul(EXTRACTED_VERTEX_BYTES)
                        .saturating_add(elem_tris.saturating_mul(3).saturating_mul(INDEX_BYTES));
                    mesh_bytes = mesh_bytes.saturating_add(bytes);
                    mesh_byte_contrib.insert(elem_id.clone(), bytes);
                }

                let mat_key = material.as_deref().unwrap_or("__default__").to_owned();
                let batch_entry = draw_batches.entry((geom_key, mat_key)).or_insert(0);
                *batch_entry = batch_entry.saturating_add(1);
            }
            EntityKind::Empty | EntityKind::Camera { .. } | EntityKind::Instance { .. } => {}
        }
    }

    let draw_calls = u64::try_from(draw_batches.len()).unwrap_or(u64::MAX);
    let draw_contrib: BTreeMap<String, u64> = draw_batches
        .into_iter()
        .map(|((geom, mat), _count)| (format!("{geom}|material:{mat}"), 1_u64))
        .collect();

    let mut texture_bytes = 0_u64;
    let mut tex_contrib: BTreeMap<String, u64> = BTreeMap::new();
    for (id, tex) in &scene.textures {
        let bytes = texture_asset_bytes(tex);
        texture_bytes = texture_bytes.saturating_add(bytes);
        tex_contrib.insert(format!("texture/{id}"), bytes);
    }
    for (id, img) in &scene.images {
        let bytes = u64::from(img.width)
            .saturating_mul(u64::from(img.height))
            .saturating_mul(4);
        texture_bytes = texture_bytes.saturating_add(bytes);
        tex_contrib.insert(format!("image/{id}"), bytes);
    }

    let entities = u64::try_from(scene.entities.len()).unwrap_or(u64::MAX);
    for id in scene.entities.keys() {
        entity_contrib.insert(id.clone(), 1);
    }

    let cooked_total = cooked_bytes.unwrap_or(0);
    let mut contributors = BTreeMap::new();
    contributors.insert("triangles".to_owned(), top_contributors(tri_contrib));
    contributors.insert("vertices".to_owned(), top_contributors(vert_contrib));
    contributors.insert("draw_calls".to_owned(), top_contributors(draw_contrib));
    contributors.insert("instances".to_owned(), top_contributors(inst_contrib));
    contributors.insert("lights".to_owned(), top_contributors(light_contrib));
    contributors.insert("texture_bytes".to_owned(), top_contributors(tex_contrib));
    contributors.insert("mesh_bytes".to_owned(), top_contributors(mesh_byte_contrib));
    contributors.insert("entities".to_owned(), top_contributors(entity_contrib));
    contributors.insert("cooked_bytes".to_owned(), Vec::new());

    SceneMetrics {
        stats: DeterministicStats {
            triangles,
            vertices,
            draw_calls,
            instances,
            lights,
            texture_bytes,
            mesh_bytes,
            entities,
            cooked_bytes: cooked_total,
        },
        contributors,
    }
}

/// Checks one named [`BudgetSpec`] against computed [`SceneMetrics`] and optional timing summaries.
///
/// Timing limits (`tick_p95_ms`, `frame_p95_ms`) are checked **only** when `timing` is `Some`.
/// `cooked_bytes` is checked only when `check_cooked` is `true`.
pub fn check_budget(
    name: &str,
    spec: &BudgetSpec,
    metrics: &SceneMetrics,
    check_cooked: bool,
    timing: Option<(&TimingStats, &TimingStats)>,
) -> Vec<BudgetViolation> {
    let mut violations = Vec::new();
    let check_u64 =
        |metric: &str, limit: Option<u64>, actual: u64, out: &mut Vec<BudgetViolation>| {
            if let Some(lim) = limit {
                if actual > lim {
                    let top = metrics
                        .contributors
                        .get(metric)
                        .cloned()
                        .unwrap_or_default();
                    out.push(BudgetViolation {
                        budget: name.to_owned(),
                        metric: metric.to_owned(),
                        limit: MetricValue::Count(lim),
                        actual: MetricValue::Count(actual),
                        top_contributors: top,
                    });
                }
            }
        };

    let s = &metrics.stats;
    check_u64("triangles", spec.triangles, s.triangles, &mut violations);
    check_u64("vertices", spec.vertices, s.vertices, &mut violations);
    check_u64("draw_calls", spec.draw_calls, s.draw_calls, &mut violations);
    check_u64("instances", spec.instances, s.instances, &mut violations);
    check_u64("lights", spec.lights, s.lights, &mut violations);
    check_u64(
        "texture_bytes",
        spec.texture_bytes,
        s.texture_bytes,
        &mut violations,
    );
    check_u64("mesh_bytes", spec.mesh_bytes, s.mesh_bytes, &mut violations);
    check_u64("entities", spec.entities, s.entities, &mut violations);
    if check_cooked {
        check_u64(
            "cooked_bytes",
            spec.cooked_bytes,
            s.cooked_bytes,
            &mut violations,
        );
    }

    if let Some((tick_ms, frame_ms)) = timing {
        if let (Some(limit), Some(actual)) = (spec.tick_p95_ms, tick_ms.p95_ms) {
            if actual > limit {
                violations.push(BudgetViolation {
                    budget: name.to_owned(),
                    metric: "tick_p95_ms".to_owned(),
                    limit: MetricValue::Ms(limit),
                    actual: MetricValue::Ms(actual),
                    top_contributors: Vec::new(),
                });
            }
        }
        if let (Some(limit), Some(actual)) = (spec.frame_p95_ms, frame_ms.p95_ms) {
            if actual > limit {
                violations.push(BudgetViolation {
                    budget: name.to_owned(),
                    metric: "frame_p95_ms".to_owned(),
                    limit: MetricValue::Ms(limit),
                    actual: MetricValue::Ms(actual),
                    top_contributors: Vec::new(),
                });
            }
        }
    }

    violations
}

/// Checks all named budgets defined on `scene` without timing or cooked-byte evaluation.
pub fn check_scene_budgets(scene: &Scene, metrics: &SceneMetrics) -> Vec<BudgetViolation> {
    let mut all = Vec::new();
    for (name, spec) in &scene.budgets {
        all.extend(check_budget(name, spec, metrics, false, None));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_1024_rgba8_full_mip_chain_is_5592404_bytes() {
        assert_eq!(texture_mip_bytes(1024, 1024, 11, 4), 5_592_404);
    }

    #[test]
    fn timing_stats_discard_ten_warmup_samples() {
        let mut samples = vec![999.0; 10];
        samples.extend([1.0, 2.0, 3.0, 4.0, 5.0]);
        let stats = TimingStats::from_samples_ms(&samples);
        assert_eq!(stats.warmup_discarded, 10);
        assert_eq!(stats.samples, 5);
        assert_eq!(stats.median_ms, Some(3.0));
        assert_eq!(stats.p95_ms, Some(5.0));
        assert_eq!(stats.max_ms, Some(5.0));
    }

    #[test]
    fn timing_stats_empty_returns_nulls() {
        let stats = TimingStats::from_samples_ms(&[]);
        assert_eq!(stats.samples, 0);
        assert_eq!(stats.warmup_discarded, 0);
        assert_eq!(stats.median_ms, None);
        assert_eq!(stats.p95_ms, None);
        assert_eq!(stats.max_ms, None);
    }

    #[test]
    fn regression_405_texture_mip_bytes_clamps_excessive_mip_count() {
        // 1024x1024 RGBA8 has at most 11 mip levels (down to 1x1) = 5,592,404 bytes.
        assert_eq!(texture_mip_bytes(1024, 1024, 1_000, 4), 5_592_404);
        assert_eq!(texture_mip_bytes(1024, 1024, u32::MAX, 4), 5_592_404);
    }
}
