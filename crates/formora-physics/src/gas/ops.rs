//! Registered gas simulation operations: `gas.domain_set` and `fluid.inspect`.
//! See `docs/gas-smoke-fire.md`.
use formora_core::error::{Code, Error};
use formora_core::gas::{
    AMBIENT_TEMPERATURE_K, DEFAULT_MAX_PRESSURE_ITERATIONS, DEFAULT_PRESSURE_TOLERANCE,
    GasBoundaries, GasDomain, GasInflow,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use formora_core::sim_cache::{
    ChannelData, ChannelKind, cache_not_found, cache_stale, check_cache_id, decode_channel,
    frame_missing, is_manifest_stale, map_corrupt, parse_cache_asset_id,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Registers `gas.domain_set` and `fluid.inspect`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let domain_ex = json!({
        "id": "smoke",
        "bounds": [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
        "voxel_size": 0.25,
        "inflows": [{
            "shape": {"type": "sphere", "radius": 0.3},
            "position": [0.0, 0.0, 0.5],
            "density": 1.0,
            "temperature": 600.0,
            "fuel": 0.0
        }]
    });
    for operation in [
        Operation::edit(
            "gas.domain_set",
            "Create, update, or remove a gas (smoke and fire) simulation domain",
            domain_set,
        )
        .example(domain_ex.clone()),
        Operation::query(
            "fluid.inspect",
            "Inspect density, volume, speed, divergence, and bounds for a baked fluid frame",
            fluid_inspect,
        )
        .example_after(
            [
                ("gas.domain_set", domain_ex),
                (
                    "sim.bake",
                    json!({"cache": "main", "ids": ["smoke"], "start": 1, "end": 2, "seed": 3}),
                ),
            ],
            json!({"cache": "main", "domain": "smoke", "frame": 2}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- gas.domain_set ----

fn default_ambient() -> f64 {
    AMBIENT_TEMPERATURE_K
}
fn default_buoyancy_alpha() -> f64 {
    0.25
}
fn default_buoyancy_beta() -> f64 {
    0.035
}
fn default_vorticity() -> f64 {
    0.5
}
fn default_combustion_rate() -> f64 {
    1.5
}
fn default_ignition_temp() -> f64 {
    450.0
}
fn default_burn_temp_gain() -> f64 {
    900.0
}
fn default_burn_smoke_gain() -> f64 {
    1.0
}
fn default_burn_flame_gain() -> f64 {
    2.0
}
fn default_flame_decay() -> f64 {
    2.0
}
fn default_pressure_tolerance() -> f64 {
    DEFAULT_PRESSURE_TOLERANCE
}
fn default_max_pressure_iterations() -> u32 {
    DEFAULT_MAX_PRESSURE_ITERATIONS
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GasDomainSet {
    /// Domain identifier.
    id: String,
    /// Remove this domain instead of creating or updating it.
    #[serde(default)]
    remove: bool,
    /// Axis-aligned bounding box `[[min_x, min_y, min_z], [max_x, max_y, max_z]]` in metres.
    #[serde(default)]
    bounds: Option<[[f64; 3]; 2]>,
    /// Cubic cell edge length in metres (`> 0`).
    #[serde(default)]
    voxel_size: Option<f64>,
    /// Per-face boundary flags (`open` or `closed`, default all `closed`).
    #[serde(default)]
    boundaries: GasBoundaries,
    /// Continuous inflow sources applied every frame.
    #[serde(default)]
    inflows: Vec<GasInflow>,
    /// One-time initial regions seeded before frame 1.
    #[serde(default)]
    initial: Vec<GasInflow>,
    /// Ambient temperature in kelvin (default `293.15`).
    #[serde(default = "default_ambient")]
    ambient_temperature: f64,
    /// Exponential density decay rate per second (default `0.0`).
    #[serde(default)]
    dissipation: f64,
    /// Exponential cooling rate toward `ambient_temperature` per second (default `0.0`).
    #[serde(default)]
    temperature_cooling: f64,
    /// Downward smoke weight coefficient in m/s² per unit density (default `0.25`).
    #[serde(default = "default_buoyancy_alpha")]
    buoyancy_alpha: f64,
    /// Upward thermal lift coefficient in m/s² per kelvin above ambient (default `0.035`, ≈ `g / T_ambient`).
    #[serde(default = "default_buoyancy_beta")]
    buoyancy_beta: f64,
    /// Vorticity confinement strength (default `0.5`).
    #[serde(default = "default_vorticity")]
    vorticity: f64,
    /// Fuel burn rate per second above `ignition_temperature` (default `1.5`).
    #[serde(default = "default_combustion_rate")]
    combustion_rate: f64,
    /// Ignition temperature threshold in kelvin (default `450.0`).
    #[serde(default = "default_ignition_temp")]
    ignition_temperature: f64,
    /// Temperature increase in kelvin per unit fuel burned (default `900.0`).
    #[serde(default = "default_burn_temp_gain")]
    burn_temperature_gain: f64,
    /// Smoke density generated per unit fuel burned (default `1.0`).
    #[serde(default = "default_burn_smoke_gain")]
    burn_smoke_gain: f64,
    /// Flame intensity generated per unit fuel burned (default `2.0`).
    #[serde(default = "default_burn_flame_gain")]
    burn_flame_gain: f64,
    /// Exponential flame decay rate per second (default `2.0`).
    #[serde(default = "default_flame_decay")]
    flame_decay: f64,
    /// Target maximum residual divergence in `1/s` (default `0.0005`, must be `< 0.001`).
    #[serde(default = "default_pressure_tolerance")]
    pressure_tolerance: f64,
    /// Maximum Jacobi-PCG iterations per projection step (default `500`).
    #[serde(default = "default_max_pressure_iterations")]
    max_pressure_iterations: u32,
}

#[derive(Serialize, JsonSchema)]
struct GasDomainSetOutput {
    id: String,
    removed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dims: Option<[u32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cell_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voxel_size: Option<f64>,
}

fn domain_set(cx: &mut EditContext, input: GasDomainSet) -> Result<GasDomainSetOutput> {
    check_new_id("/id", &input.id).map_err(|_| {
        Error::new(
            Code::InputInvalid,
            "/id",
            format!("invalid gas domain id \"{}\"", input.id),
        )
    })?;
    if input.remove {
        cx.scene_mut().gas_domains.remove(&input.id);
        return Ok(GasDomainSetOutput {
            id: input.id,
            removed: true,
            dims: None,
            cell_count: None,
            voxel_size: None,
        });
    }
    let bounds = input.bounds.ok_or_else(|| {
        Error::new(
            Code::FluidInvalidBounds,
            "/bounds",
            "bounds is required when creating or updating a gas domain",
        )
    })?;
    let voxel_size = input.voxel_size.ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/voxel_size",
            "voxel_size is required when creating or updating a gas domain",
        )
    })?;
    let domain = GasDomain {
        bounds,
        voxel_size,
        boundaries: input.boundaries,
        inflows: input.inflows,
        initial: input.initial,
        ambient_temperature: input.ambient_temperature,
        dissipation: input.dissipation,
        temperature_cooling: input.temperature_cooling,
        buoyancy_alpha: input.buoyancy_alpha,
        buoyancy_beta: input.buoyancy_beta,
        vorticity: input.vorticity,
        combustion_rate: input.combustion_rate,
        ignition_temperature: input.ignition_temperature,
        burn_temperature_gain: input.burn_temperature_gain,
        burn_smoke_gain: input.burn_smoke_gain,
        burn_flame_gain: input.burn_flame_gain,
        flame_decay: input.flame_decay,
        pressure_tolerance: input.pressure_tolerance,
        max_pressure_iterations: input.max_pressure_iterations,
    };
    let dims = domain.validate_checked("")?;
    let cell_count = u64::from(dims[0]) * u64::from(dims[1]) * u64::from(dims[2]);
    cx.scene_mut().gas_domains.insert(input.id.clone(), domain);
    Ok(GasDomainSetOutput {
        id: input.id,
        removed: false,
        dims: Some(dims),
        cell_count: Some(cell_count),
        voxel_size: Some(voxel_size),
    })
}

// ---- fluid.inspect ----

fn default_cache() -> String {
    "main".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FluidInspect {
    /// Simulation cache identifier (default `"main"`).
    #[serde(default = "default_cache")]
    cache: String,
    /// Gas domain identifier to inspect.
    domain: String,
    /// Baked frame number to inspect (1-indexed).
    frame: u32,
    /// Allow inspecting a stale cache.
    #[serde(default)]
    allow_stale: bool,
}

#[derive(Serialize, JsonSchema)]
struct FluidInspectOutput {
    cache: String,
    domain: String,
    frame: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    dims: Option<[u32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voxel_size: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_density: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_density: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_density: Option<f64>,
    max_speed: f64,
    max_divergence: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    centroid: Option<[f64; 3]>,
    bounds: Option<[[f64; 3]; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    particle_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vertex_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    triangle_count: Option<u64>,
}

fn fluid_inspect(cx: &mut QueryContext, input: FluidInspect) -> Result<FluidInspectOutput> {
    check_cache_id(&input.cache, "/cache")?;
    let scene = cx.scene()?;
    let manifest = scene
        .sim_caches
        .get(&input.cache)
        .ok_or_else(|| cache_not_found(&input.cache, "/cache"))?;
    if is_manifest_stale(scene, manifest) && !input.allow_stale {
        return Err(cache_stale(&input.cache, "/cache"));
    }
    let frame_map = manifest
        .frames
        .get(&input.frame)
        .ok_or_else(|| frame_missing(&input.cache, input.frame, "/frame"))?;

    // Check if this domain belongs to a baked liquid cache.
    if manifest.liquid_domains.iter().any(|id| id == &input.domain)
        || (!frame_map.contains_key(ChannelKind::Voxels.as_str())
            && frame_map.contains_key(ChannelKind::VariableMesh.as_str()))
    {
        let mesh_id_str = frame_map
            .get(ChannelKind::VariableMesh.as_str())
            .ok_or_else(|| {
                Error::new(
                    Code::SimFrameMissing,
                    "/frame",
                    format!("frame {} has no variable_mesh channel", input.frame),
                )
            })?;
        let mesh_asset_id = parse_cache_asset_id(mesh_id_str, "/frame/variable_mesh")?;
        let mesh_raw = cx
            .asset(&mesh_asset_id)
            .map_err(|e| map_corrupt("/frame/variable_mesh", e))?;
        let ChannelData::VariableMesh(meshes) = decode_channel(&mesh_raw, "/frame/variable_mesh")?
        else {
            return Err(Error::new(
                Code::SimCacheCorrupt,
                "/frame/variable_mesh",
                "unexpected channel kind for variable_mesh",
            ));
        };
        let mesh = meshes.get(&input.domain).ok_or_else(|| {
            Error::new(
                Code::SimFrameMissing,
                "/domain",
                format!(
                    "domain \"{}\" not found in frame {} variable_mesh channel",
                    input.domain, input.frame
                ),
            )
        })?;
        let measured = crate::liquid::surface::measure_mesh(&mesh.positions, &mesh.triangles);
        let stats = manifest
            .liquid_stats
            .get(&input.frame)
            .and_then(|m| m.get(&input.domain));
        let particle_count = if let Some(s) = stats {
            s.particle_count
        } else if let Some(pts_str) = frame_map.get(ChannelKind::Points.as_str()) {
            let pid = parse_cache_asset_id(pts_str, "/frame/points")?;
            let raw = cx
                .asset(&pid)
                .map_err(|e| map_corrupt("/frame/points", e))?;
            match decode_channel(&raw, "/frame/points")? {
                ChannelData::Points(clouds) => clouds
                    .get(&input.domain)
                    .map_or(0, |c| c.positions.len() as u64),
                _ => 0,
            }
        } else {
            0
        };
        let bounds = stats.and_then(|s| s.bounds).or_else(|| {
            if mesh.positions.is_empty() {
                None
            } else {
                let mut lo = [f64::INFINITY; 3];
                let mut hi = [f64::NEG_INFINITY; 3];
                for p in &mesh.positions {
                    for a in 0..3 {
                        lo[a] = lo[a].min(p[a]);
                        hi[a] = hi[a].max(p[a]);
                    }
                }
                Some([lo, hi])
            }
        });
        let voxel_size = scene
            .liquid_domains
            .get(&input.domain)
            .map(|d| d.voxel_size);
        return Ok(FluidInspectOutput {
            cache: input.cache,
            domain: input.domain,
            frame: input.frame,
            dims: None,
            voxel_size,
            total_density: None,
            min_density: None,
            max_density: None,
            max_speed: stats.map_or(0.0, |s| s.max_speed),
            max_divergence: stats.map_or(0.0, |s| s.max_divergence),
            centroid: None,
            bounds,
            volume: Some(measured.volume),
            closed: Some(measured.closed),
            particle_count: Some(particle_count),
            vertex_count: Some(mesh.positions.len() as u64),
            triangle_count: Some(mesh.triangles.len() as u64),
        });
    }

    let vox_id_str = frame_map.get(ChannelKind::Voxels.as_str()).ok_or_else(|| {
        Error::new(
            Code::SimFrameMissing,
            "/frame",
            format!("frame {} has no voxels channel", input.frame),
        )
    })?;
    let asset_id = parse_cache_asset_id(vox_id_str, "/frame/voxels")?;
    let raw = cx
        .asset(&asset_id)
        .map_err(|e| map_corrupt("/frame/voxels", e))?;
    let ChannelData::Voxels(grids) = decode_channel(&raw, "/frame/voxels")? else {
        return Err(Error::new(
            Code::SimCacheCorrupt,
            "/frame/voxels",
            "unexpected channel kind for voxels",
        ));
    };
    let grid = grids.get(&input.domain).ok_or_else(|| {
        Error::new(
            Code::SimFrameMissing,
            "/domain",
            format!(
                "domain \"{}\" not found in frame {} voxels channel",
                input.domain, input.frame
            ),
        )
    })?;
    let [nx, ny, nz] = [
        grid.dims[0] as usize,
        grid.dims[1] as usize,
        grid.dims[2] as usize,
    ];
    let dx = grid.voxel_size;
    let origin = grid.origin;

    let mut total_density = 0.0_f64;
    let mut min_density = f64::INFINITY;
    let mut max_density = f64::NEG_INFINITY;
    let mut wx = 0.0_f64;
    let mut wy = 0.0_f64;
    let mut wz = 0.0_f64;
    let mut active_min = [f64::INFINITY; 3];
    let mut active_max = [f64::NEG_INFINITY; 3];
    let mut has_active = false;

    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let val = f64::from(grid.values[i + nx * (j + ny * k)]);
                total_density += val;
                if val < min_density {
                    min_density = val;
                }
                if val > max_density {
                    max_density = val;
                }
                if val > 0.0 {
                    let x = origin[0] + (i as f64 + 0.5) * dx;
                    let y = origin[1] + (j as f64 + 0.5) * dx;
                    let z = origin[2] + (k as f64 + 0.5) * dx;
                    wx += val * x;
                    wy += val * y;
                    wz += val * z;
                }
                if val > 1e-6 {
                    has_active = true;
                    let lo = [
                        origin[0] + i as f64 * dx,
                        origin[1] + j as f64 * dx,
                        origin[2] + k as f64 * dx,
                    ];
                    let hi = [lo[0] + dx, lo[1] + dx, lo[2] + dx];
                    for a in 0..3 {
                        if lo[a] < active_min[a] {
                            active_min[a] = lo[a];
                        }
                        if hi[a] > active_max[a] {
                            active_max[a] = hi[a];
                        }
                    }
                }
            }
        }
    }

    if min_density.is_infinite() {
        min_density = 0.0;
    }
    if max_density.is_infinite() {
        max_density = 0.0;
    }
    let centroid = if total_density > 0.0 {
        [wx / total_density, wy / total_density, wz / total_density]
    } else {
        [
            origin[0] + 0.5 * nx as f64 * dx,
            origin[1] + 0.5 * ny as f64 * dx,
            origin[2] + 0.5 * nz as f64 * dx,
        ]
    };
    let bounds = has_active.then_some([active_min, active_max]);
    let stats = manifest
        .gas_stats
        .get(&input.frame)
        .and_then(|m| m.get(&input.domain));

    Ok(FluidInspectOutput {
        cache: input.cache,
        domain: input.domain,
        frame: input.frame,
        dims: Some(grid.dims),
        voxel_size: Some(dx),
        total_density: Some(total_density),
        min_density: Some(min_density),
        max_density: Some(max_density),
        max_speed: stats.map_or(0.0, |s| s.max_speed),
        max_divergence: stats.map_or(0.0, |s| s.max_divergence),
        centroid: Some(centroid),
        bounds,
        volume: None,
        closed: None,
        particle_count: None,
        vertex_count: None,
        triangle_count: None,
    })
}
