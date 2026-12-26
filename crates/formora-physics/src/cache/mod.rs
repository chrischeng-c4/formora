//! Simulation cache operations: `sim.bake`, `sim.status`, `sim.frame_get`, `sim.compare`,
//! `sim.export`, and `sim.free`. See `docs/sim-cache.md`.
mod bake;
mod export;

use crate::Error as PhysicsError;
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, cache_not_found, cache_stale, check_cache_id, decode_channel,
    frame_missing, is_manifest_stale, map_corrupt, parse_cache_asset_id,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Registers the six `sim.*` operations on `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = |id: &str, z: f64| {
        (
            "scene.create",
            json!({"id": id, "kind": "cube", "translation": [0.0, 0.0, z]}),
        )
    };
    let body = |id: &str, kind: &str| ("physics.body_set", json!({"entity": id, "kind": kind}));
    let box_col = |id: &str| {
        (
            "physics.collider_set",
            json!({"entity": id, "shape": {"type": "box", "half_extents": [0.5, 0.5, 0.5]}}),
        )
    };
    let bake_ex = |cache: &str| {
        (
            "sim.bake",
            json!({"cache": cache, "start": 1, "end": 5, "seed": 42}),
        )
    };

    for operation in [
        Operation::edit(
            "sim.bake",
            "Bake simulation frames into content-addressed cache assets with checkpoints",
            bake::run,
        )
        .example_after(
            [cube("box", 2.0), body("box", "dynamic"), box_col("box")],
            json!({"cache": "main", "start": 1, "end": 5, "seed": 42}),
        ),
        Operation::query(
            "sim.status",
            "List simulation caches with frame ranges, byte sizes, seed, and staleness",
            status,
        )
        .example(json!({})),
        Operation::query(
            "sim.frame_get",
            "Read a cached simulation frame channel summary, hash, and paginated items",
            frame_get,
        )
        .example_after(
            [
                cube("box", 2.0),
                body("box", "dynamic"),
                box_col("box"),
                bake_ex("main"),
            ],
            json!({"cache": "main", "frame": 1}),
        ),
        Operation::query(
            "sim.compare",
            "Compare two simulation caches within a tolerance (exit 2 on mismatch)",
            compare,
        )
        .example_after(
            [
                cube("box", 2.0),
                body("box", "dynamic"),
                box_col("box"),
                bake_ex("a"),
                bake_ex("b"),
            ],
            json!({"a": "a", "b": "b", "tolerance": 0.0}),
        ),
        Operation::external(
            "sim.export",
            "Export a cached simulation frame as OBJ, PLY, or raw voxel bytes",
            export::run,
        )
        .example_after(
            [
                cube("box", 2.0),
                body("box", "dynamic"),
                box_col("box"),
                bake_ex("main"),
            ],
            json!({"cache": "main", "frame": 1, "format": "obj", "output": "box.obj", "entity": "box"}),
        ),
        Operation::edit(
            "sim.free",
            "Remove a simulation cache reference from the project",
            free,
        )
        .example_after(
            [
                cube("box", 2.0),
                body("box", "dynamic"),
                box_col("box"),
                bake_ex("main"),
            ],
            json!({"cache": "main"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

pub(crate) fn to_core_error(err: PhysicsError) -> Error {
    let code = Code::from_name(err.code.as_str()).unwrap_or(Code::PhysicsInvalidValue);
    Error::new(code, err.path, err.message)
}

// ---- sim.status ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimStatus {
    /// Optional cache ID filter.
    #[serde(default)]
    cache: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct CacheStatusEntry {
    id: String,
    start_frame: u32,
    end_frame: u32,
    frame_count: usize,
    total_bytes: u64,
    max_bytes: u64,
    seed: u64,
    fps: f64,
    substeps: u32,
    solver_version: String,
    input_hash: String,
    stale: bool,
    last_checkpoint_frame: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct SimStatusOutput {
    caches: Vec<CacheStatusEntry>,
}

fn status(cx: &mut QueryContext, input: SimStatus) -> Result<SimStatusOutput> {
    let scene = cx.scene()?;
    let mut caches = Vec::new();
    if let Some(id) = input.cache {
        check_cache_id(&id, "/cache")?;
        let manifest = scene
            .sim_caches
            .get(&id)
            .ok_or_else(|| cache_not_found(&id, "/cache"))?;
        caches.push(entry_for(&id, scene, manifest));
    } else {
        for (id, manifest) in &scene.sim_caches {
            caches.push(entry_for(id, scene, manifest));
        }
    }
    Ok(SimStatusOutput { caches })
}

fn entry_for(
    id: &str,
    scene: &formora_core::scene::Scene,
    m: &formora_core::sim_cache::SimCacheManifest,
) -> CacheStatusEntry {
    CacheStatusEntry {
        id: id.into(),
        start_frame: m.start_frame,
        end_frame: m.end_frame,
        frame_count: m.frames.len(),
        total_bytes: m.total_bytes,
        max_bytes: m.max_bytes,
        seed: m.seed,
        fps: m.fps,
        substeps: m.substeps,
        solver_version: m.solver_version.clone(),
        input_hash: m.input_hash.clone(),
        stale: is_manifest_stale(scene, m),
        last_checkpoint_frame: m.checkpoints.keys().last().copied(),
    }
}

// ---- sim.frame_get ----

fn default_cache() -> String {
    "main".into()
}
fn default_channel() -> String {
    ChannelKind::RigidBodies.as_str().into()
}
fn default_limit() -> usize {
    100
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimFrameGet {
    /// Cache identifier (default `"main"`).
    #[serde(default = "default_cache")]
    cache: String,
    /// Frame number to inspect (1-indexed).
    frame: u32,
    /// Optional entity or channel item ID filter.
    #[serde(default)]
    entity: Option<String>,
    /// Channel name (default `"rigid_bodies"`).
    #[serde(default = "default_channel")]
    channel: String,
    /// Pagination offset into the items list (default `0`).
    #[serde(default)]
    offset: usize,
    /// Maximum number of items to return (default `100`).
    #[serde(default = "default_limit")]
    limit: usize,
    /// Allow reading from a stale cache.
    #[serde(default)]
    allow_stale: bool,
}

#[derive(Serialize, JsonSchema)]
struct SimFrameGetOutput {
    cache: String,
    frame: u32,
    channel: String,
    stale: bool,
    hash: String,
    total: usize,
    offset: usize,
    limit: usize,
    summary: Value,
    items: Vec<Value>,
}

fn frame_get(cx: &mut QueryContext, input: SimFrameGet) -> Result<SimFrameGetOutput> {
    check_cache_id(&input.cache, "/cache")?;
    let scene = cx.scene()?;
    let manifest = scene
        .sim_caches
        .get(&input.cache)
        .ok_or_else(|| cache_not_found(&input.cache, "/cache"))?;
    let stale = is_manifest_stale(scene, manifest);
    if stale && !input.allow_stale {
        return Err(cache_stale(&input.cache, "/cache"));
    }
    let frame_map = manifest
        .frames
        .get(&input.frame)
        .ok_or_else(|| frame_missing(&input.cache, input.frame, "/frame"))?;
    let asset_id_str = frame_map.get(&input.channel).ok_or_else(|| {
        Error::new(
            Code::SimFrameMissing,
            "/channel",
            format!("frame {} has no channel \"{}\"", input.frame, input.channel),
        )
    })?;
    let asset_id = parse_cache_asset_id(asset_id_str, "/channel")?;
    let raw = cx
        .asset(&asset_id)
        .map_err(|e| map_corrupt("/channel", e))?;
    let decoded = decode_channel(&raw, "/channel")?;

    let (all_items, summary): (Vec<Value>, Value) = match decoded {
        ChannelData::RigidBodies(bodies) => {
            let items: Vec<Value> = bodies
                .into_iter()
                .filter(|(id, _)| input.entity.as_ref().is_none_or(|f| f == id))
                .map(|(id, s)| {
                    json!({
                        "entity": id,
                        "position": s.position,
                        "rotation": s.rotation,
                        "linear_velocity": s.linear_velocity,
                        "angular_velocity": s.angular_velocity,
                        "asleep": s.asleep,
                    })
                })
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
        ChannelData::Events(events) => {
            let items: Vec<Value> = events
                .into_iter()
                .filter(|e| input.entity.as_ref().is_none_or(|f| f == &e.a || f == &e.b))
                .map(|e| json!(e))
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
        ChannelData::VertexPositions(map) => {
            let items: Vec<Value> = map
                .into_iter()
                .filter(|(id, _)| input.entity.as_ref().is_none_or(|f| f == id))
                .map(|(id, v)| json!({"entity": id, "vertex_count": v.len()}))
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
        ChannelData::VariableMesh(map) => {
            let items: Vec<Value> = map
                .into_iter()
                .filter(|(id, _)| input.entity.as_ref().is_none_or(|f| f == id))
                .map(|(id, m)| json!({"entity": id, "vertices": m.positions.len(), "triangles": m.triangles.len()}))
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
        ChannelData::Points(map) => {
            let items: Vec<Value> = map
                .into_iter()
                .filter(|(id, _)| input.entity.as_ref().is_none_or(|f| f == id))
                .map(|(id, p)| json!({"id": id, "point_count": p.positions.len()}))
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
        ChannelData::Voxels(map) => {
            let items: Vec<Value> = map
                .into_iter()
                .filter(|(id, _)| input.entity.as_ref().is_none_or(|f| f == id))
                .map(|(id, g)| json!({"id": id, "dims": g.dims, "voxel_size": g.voxel_size, "channel": g.channel}))
                .collect();
            let sum = json!({"count": items.len()});
            (items, sum)
        }
    };

    let total = all_items.len();
    let start = input.offset.min(total);
    let end = start.saturating_add(input.limit).min(total);
    Ok(SimFrameGetOutput {
        cache: input.cache,
        frame: input.frame,
        channel: input.channel,
        stale,
        hash: asset_id_str.clone(),
        total,
        offset: input.offset,
        limit: input.limit,
        summary,
        items: all_items[start..end].to_vec(),
    })
}

// ---- sim.compare ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimCompare {
    /// First cache identifier.
    a: String,
    /// Second cache identifier.
    b: String,
    /// Maximum allowed absolute difference per component (default `0.0`).
    #[serde(default)]
    tolerance: f64,
    /// Optional channel name to compare; compares all channels when omitted.
    #[serde(default)]
    channel: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct SimCompareDiff {
    frame: u32,
    channel: String,
    entity: Option<String>,
    /// Numeric error when both entries exist; omitted when missing on one side.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<f64>,
    message: String,
}

#[derive(Serialize, JsonSchema)]
struct SimCompareOutput {
    a: String,
    b: String,
    tolerance: f64,
    passed: bool,
    frame_count: usize,
    /// Maximum finite numeric error; omitted when a frame/channel/entity was missing on one side.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_error: Option<f64>,
    differences: Vec<SimCompareDiff>,
}

const MAX_DIFFS: usize = 100;

fn compare(cx: &mut QueryContext, input: SimCompare) -> Result<SimCompareOutput> {
    check_cache_id(&input.a, "/a")?;
    check_cache_id(&input.b, "/b")?;
    if !input.tolerance.is_finite() || input.tolerance < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/tolerance",
            "tolerance must be finite and >= 0",
        ));
    }
    let scene = cx.scene()?;
    let ma = scene
        .sim_caches
        .get(&input.a)
        .ok_or_else(|| cache_not_found(&input.a, "/a"))?;
    let mb = scene
        .sim_caches
        .get(&input.b)
        .ok_or_else(|| cache_not_found(&input.b, "/b"))?;

    let frames: BTreeSet<u32> = ma.frames.keys().chain(mb.frames.keys()).copied().collect();

    let mut max_error: Option<f64> = Some(0.0_f64);
    let mut differences: Vec<SimCompareDiff> = Vec::new();
    let mut passed = true;

    let mut record =
        |frame: u32, channel: &str, entity: Option<String>, error: Option<f64>, msg: String| {
            match error {
                Some(val) if val.is_finite() => {
                    if let Some(cur) = max_error.as_mut() {
                        if val > *cur {
                            *cur = val;
                        }
                    }
                }
                _ => {
                    max_error = None;
                }
            }
            passed = false;
            if differences.len() < MAX_DIFFS {
                differences.push(SimCompareDiff {
                    frame,
                    channel: channel.into(),
                    entity,
                    error: error.filter(|v| v.is_finite()),
                    message: msg,
                });
            }
        };

    for &frame in &frames {
        let (Some(fa), Some(fb)) = (ma.frames.get(&frame), mb.frames.get(&frame)) else {
            record(
                frame,
                "",
                None,
                None,
                "frame present in only one cache".into(),
            );
            continue;
        };
        let channels: BTreeSet<String> = match &input.channel {
            Some(ch) => [ch.clone()].into_iter().collect(),
            None => fa.keys().chain(fb.keys()).cloned().collect(),
        };
        for ch in channels {
            let (Some(id_a), Some(id_b)) = (fa.get(&ch), fb.get(&ch)) else {
                record(
                    frame,
                    &ch,
                    None,
                    None,
                    "channel present in only one cache".into(),
                );
                continue;
            };
            // Fast path: identical content-addressed asset hash => zero difference!
            if id_a == id_b {
                continue;
            }
            let raw_a = cx
                .asset(&parse_cache_asset_id(id_a, "/a")?)
                .map_err(|e| map_corrupt("/a", e))?;
            let raw_b = cx
                .asset(&parse_cache_asset_id(id_b, "/b")?)
                .map_err(|e| map_corrupt("/b", e))?;
            let da = decode_channel(&raw_a, "/a")?;
            let db = decode_channel(&raw_b, "/b")?;
            match (da, db) {
                (ChannelData::RigidBodies(ba), ChannelData::RigidBodies(bb)) => {
                    let ids: BTreeSet<String> = ba.keys().chain(bb.keys()).cloned().collect();
                    for id in ids {
                        let (Some(sa), Some(sb)) = (ba.get(&id), bb.get(&id)) else {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "body present in only one cache".into(),
                            );
                            continue;
                        };
                        let err = max_vec3_diff(sa.position, sb.position)
                            .max(max_vec4_diff(sa.rotation, sb.rotation))
                            .max(max_vec3_diff(sa.linear_velocity, sb.linear_velocity))
                            .max(max_vec3_diff(sa.angular_velocity, sb.angular_velocity));
                        if err > input.tolerance {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                Some(err),
                                format!("rigid body state differs by {err}"),
                            );
                        }
                    }
                }
                (ChannelData::VertexPositions(va), ChannelData::VertexPositions(vb)) => {
                    let ids: BTreeSet<String> = va.keys().chain(vb.keys()).cloned().collect();
                    for id in ids {
                        let (Some(pa), Some(pb)) = (va.get(&id), vb.get(&id)) else {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "entity present in only one cache".into(),
                            );
                            continue;
                        };
                        if pa.len() != pb.len() {
                            record(frame, &ch, Some(id), None, "vertex count differs".into());
                            continue;
                        }
                        let err = pa
                            .iter()
                            .zip(pb.iter())
                            .fold(0.0_f64, |m, (x, y)| m.max(max_vec3_diff(*x, *y)));
                        if err > input.tolerance {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                Some(err),
                                format!("vertex positions differ by {err}"),
                            );
                        }
                    }
                }
                (ChannelData::VariableMesh(va), ChannelData::VariableMesh(vb)) => {
                    let ids: BTreeSet<String> = va.keys().chain(vb.keys()).cloned().collect();
                    for id in ids {
                        let (Some(ma), Some(mb)) = (va.get(&id), vb.get(&id)) else {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "variable mesh present in only one cache".into(),
                            );
                            continue;
                        };
                        if ma.positions.len() != mb.positions.len() || ma.triangles != mb.triangles
                        {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "variable mesh topology differs".into(),
                            );
                            continue;
                        }
                        let err = ma
                            .positions
                            .iter()
                            .zip(mb.positions.iter())
                            .fold(0.0_f64, |m, (x, y)| m.max(max_vec3_diff(*x, *y)));
                        if err > input.tolerance {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                Some(err),
                                format!("variable mesh positions differ by {err}"),
                            );
                        }
                    }
                }
                (ChannelData::Points(pa), ChannelData::Points(pb)) => {
                    let ids: BTreeSet<String> = pa.keys().chain(pb.keys()).cloned().collect();
                    for id in ids {
                        let (Some(ca), Some(cb)) = (pa.get(&id), pb.get(&id)) else {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "point cloud present in only one cache".into(),
                            );
                            continue;
                        };
                        if ca.positions.len() != cb.positions.len() {
                            record(frame, &ch, Some(id), None, "point count differs".into());
                            continue;
                        }
                        let err = ca
                            .positions
                            .iter()
                            .zip(cb.positions.iter())
                            .fold(0.0_f64, |m, (x, y)| m.max(max_vec3_diff(*x, *y)));
                        if err > input.tolerance {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                Some(err),
                                format!("point positions differ by {err}"),
                            );
                        }
                    }
                }
                (ChannelData::Voxels(va), ChannelData::Voxels(vb)) => {
                    let ids: BTreeSet<String> = va.keys().chain(vb.keys()).cloned().collect();
                    for id in ids {
                        let (Some(ga), Some(gb)) = (va.get(&id), vb.get(&id)) else {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "voxel grid present in only one cache".into(),
                            );
                            continue;
                        };
                        if ga.dims != gb.dims || ga.values.len() != gb.values.len() {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                None,
                                "voxel grid dimensions differ".into(),
                            );
                            continue;
                        }
                        let err = ga
                            .values
                            .iter()
                            .zip(gb.values.iter())
                            .fold(0.0_f64, |m, (x, y)| m.max(f64::from((x - y).abs())));
                        if err > input.tolerance {
                            record(
                                frame,
                                &ch,
                                Some(id),
                                Some(err),
                                format!("voxel values differ by {err}"),
                            );
                        }
                    }
                }
                (da, db) => {
                    if da != db {
                        record(
                            frame,
                            &ch,
                            None,
                            Some(1.0),
                            "channel payload differs".into(),
                        );
                    }
                }
            }
        }
    }

    Ok(SimCompareOutput {
        a: input.a,
        b: input.b,
        tolerance: input.tolerance,
        passed,
        frame_count: frames.len(),
        max_error,
        differences,
    })
}

fn max_vec3_diff(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
}

fn max_vec4_diff(a: [f64; 4], b: [f64; 4]) -> f64 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
        .max((a[3] - b[3]).abs())
}

// ---- sim.free ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimFree {
    /// Cache identifier to remove (default `"main"`).
    #[serde(default = "default_cache")]
    cache: String,
}

#[derive(Serialize, JsonSchema)]
struct SimFreeOutput {
    cache: String,
    freed_bytes: u64,
}

fn free(cx: &mut EditContext, input: SimFree) -> Result<SimFreeOutput> {
    check_cache_id(&input.cache, "/cache")?;
    let removed = cx
        .scene_mut()
        .sim_caches
        .remove(&input.cache)
        .ok_or_else(|| cache_not_found(&input.cache, "/cache"))?;
    Ok(SimFreeOutput {
        cache: input.cache,
        freed_bytes: removed.total_bytes,
    })
}
