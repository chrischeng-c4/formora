//! Bridge converting skins, morph targets, and animations between `formora_core::scene::Scene`
//! and `crate::IoScene`, including baking of non-glTF drivers, constraints, and state machines.
use crate::{
    IoAnimChannel, IoAnimInterp, IoAnimPath, IoAnimation, IoMesh, IoMorphTarget, IoNode, IoScene,
    IoSkin, norm_f64,
};
use formora_core::anim::{
    Action, Channel, Extrapolation, Interpolation, Keyframe, PropertyTarget, parse_target,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::motion::{Bone, BonePose, Rig, RigData, SkinBinding, SkinMethod};
use formora_core::operation::Warning;
use formora_core::scene::Scene;
use formora_core::shapekey::{
    DEFAULT_MAX_VALUE, DEFAULT_MIN_VALUE, MeshShapeKeys, ShapeKey, ShapeKeyDeltaHandle,
    SparseDelta, topology_sha256,
};
use glam::{DMat3, DMat4, DQuat, DVec3};
use std::collections::{BTreeMap, BTreeSet};

/// Compute the `Bone::roll` angle (radians) that makes `Bone::rest_world_matrix` produce
/// local `+X` aligned with `x_target` given orthonormal bone axis `y`.
pub(crate) fn roll_from_basis(y: DVec3, x_target: DVec3) -> f64 {
    let y = y.normalize_or(DVec3::Y);
    let hint = if libm::fabs(y.y) < 0.999 {
        DVec3::new(0.0, -1.0, 0.0)
    } else {
        DVec3::new(0.0, 0.0, 1.0)
    };
    let x0 = y.cross(hint).normalize_or(DVec3::X);
    let z0 = x0.cross(y).normalize_or(DVec3::Z);
    let x_proj = (x_target - y * x_target.dot(y)).normalize_or(x0);
    norm_f64(libm::atan2(x_proj.dot(z0), x_proj.dot(x0)))
}

/// Decompose a `DMat4` safely into `(translation, unit_rotation, scale)`.
pub(crate) fn decompose_mat4(m: DMat4) -> (DVec3, DQuat, DVec3) {
    let det = m.determinant();
    if det.is_finite() && det.abs() > 1e-12 {
        let (s, r, t) = m.to_scale_rotation_translation();
        if s.is_finite() && r.is_finite() && t.is_finite() {
            return (t, r.normalize(), s);
        }
    }
    let t = m.w_axis.truncate();
    let cx = m.x_axis.truncate();
    let cy = m.y_axis.truncate();
    let cz = m.z_axis.truncate();
    let sx = cx.length().max(1e-12);
    let sy = cy.length().max(1e-12);
    let sz = cz.length().max(1e-12);
    let rot = DQuat::from_mat3(&DMat3::from_cols(cx / sx, cy / sy, cz / sz)).normalize();
    (t, rot, DVec3::new(sx, sy, sz))
}

fn node_local_mat(node: &IoNode) -> DMat4 {
    let q = DQuat::from_array(node.rotation);
    let q = if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        DQuat::IDENTITY
    };
    DMat4::from_scale_rotation_translation(
        DVec3::from_array(node.scale),
        q,
        DVec3::from_array(node.translation),
    )
}

fn node_world_mats(nodes: &[IoNode]) -> Vec<DMat4> {
    let mut cache: Vec<Option<DMat4>> = vec![None; nodes.len()];
    fn resolve(i: usize, nodes: &[IoNode], cache: &mut [Option<DMat4>], depth: usize) -> DMat4 {
        if let Some(m) = cache[i] {
            return m;
        }
        if depth > 1024 {
            return DMat4::IDENTITY;
        }
        let local = node_local_mat(&nodes[i]);
        let world = match nodes[i].parent {
            Some(p) if p < nodes.len() => resolve(p, nodes, cache, depth + 1) * local,
            _ => local,
        };
        cache[i] = Some(world);
        world
    }
    for i in 0..nodes.len() {
        resolve(i, nodes, &mut cache, 0);
    }
    cache
        .into_iter()
        .map(|m| m.unwrap_or(DMat4::IDENTITY))
        .collect()
}

/// Evaluate a scalar `Channel` at `time` (seconds) using constant, linear, or 2D cubic Bezier
/// interpolation and hold/cycle/cycle_offset extrapolation.
pub(crate) fn sample_scalar_channel(ch: &Channel, time: f64) -> f64 {
    let keys = &ch.keys;
    if keys.is_empty() {
        return 0.0;
    }
    if keys.len() == 1 {
        return keys[0].value;
    }
    let first = &keys[0];
    let last = &keys[keys.len() - 1];
    let period = last.time - first.time;
    let (t, offset) = if period <= 0.0 {
        (first.time, 0.0)
    } else if time < first.time || time > last.time {
        match ch.extrapolation {
            Extrapolation::Hold => (time.clamp(first.time, last.time), 0.0),
            Extrapolation::Cycle => {
                let wrapped = first.time + (time - first.time).rem_euclid(period);
                (wrapped, 0.0)
            }
            Extrapolation::CycleOffset => {
                let cycles = libm::floor((time - first.time) / period);
                let wrapped = first.time + (time - first.time).rem_euclid(period);
                (wrapped, cycles * (last.value - first.value))
            }
        }
    } else {
        (time, 0.0)
    };
    if t <= first.time {
        return first.value + offset;
    }
    if t >= last.time {
        return last.value + offset;
    }
    let ri = keys.partition_point(|k| k.time <= t);
    if ri == 0 {
        return first.value + offset;
    }
    let k0 = &keys[ri - 1];
    let k1 = &keys[ri];
    let dt = k1.time - k0.time;
    if dt <= 0.0 {
        return k0.value + offset;
    }
    let val = match k0.interpolation {
        Interpolation::Constant => k0.value,
        Interpolation::Linear => {
            let u = (t - k0.time) / dt;
            k0.value + (k1.value - k0.value) * u
        }
        Interpolation::Bezier => {
            let [dt_out, dv_out] = k0.out_tangent.unwrap_or([dt / 3.0, 0.0]);
            let [dt_in, dv_in] = k1.in_tangent.unwrap_or([dt / 3.0, 0.0]);
            let t1 = k0.time + dt_out.clamp(0.0, dt);
            let t2 = k1.time - dt_in.clamp(0.0, dt);
            let v1 = k0.value + dv_out;
            let v2 = k1.value - dv_in;
            // Solve cubic Bezier t(u) == t by bisection.
            let mut lo = 0.0_f64;
            let mut hi = 1.0_f64;
            for _ in 0..48 {
                let u = 0.5 * (lo + hi);
                let omu = 1.0 - u;
                let tu = omu * omu * omu * k0.time
                    + 3.0 * omu * omu * u * t1
                    + 3.0 * omu * u * u * t2
                    + u * u * u * k1.time;
                if tu < t {
                    lo = u;
                } else {
                    hi = u;
                }
                if (hi - lo) < 1e-12 {
                    break;
                }
            }
            let u = 0.5 * (lo + hi);
            let omu = 1.0 - u;
            omu * omu * omu * k0.value
                + 3.0 * omu * omu * u * v1
                + 3.0 * omu * u * u * v2
                + u * u * u * k1.value
        }
    };
    val + offset
}

/// Write canonical `weight:<bone>` layers on `mesh` from `io.skin_weights` and `bone_names`.
pub(crate) fn write_skin_weights_to_mesh(
    mesh: &mut Mesh,
    io: &IoMesh,
    bone_names: &[String],
    err_path: &str,
) -> Result<(), Error> {
    let Some(ref per_vert) = io.skin_weights else {
        return Ok(());
    };
    let mut used_bones: BTreeSet<usize> = BTreeSet::new();
    for influences in per_vert {
        for &(ji, w) in influences {
            if w > 0.0 && (ji as usize) < bone_names.len() {
                used_bones.insert(ji as usize);
            }
        }
    }
    let verts: Vec<_> = mesh.vertices().collect();
    for bi in used_bones {
        let layer_name = format!("weight:{}", bone_names[bi]);
        if mesh.layers().iter().all(|l| l.name != layer_name) {
            mesh.add_layer(&layer_name, Domain::Vertex, AttributeType::F64)
                .map_err(|e| Error::new(Code::IoInvalidFile, err_path, e.message))?;
        }
    }
    for (vi, v) in verts.iter().enumerate() {
        let Some(influences) = per_vert.get(vi) else {
            continue;
        };
        let mut accum: BTreeMap<usize, f64> = BTreeMap::new();
        for &(ji, w) in influences {
            let idx = ji as usize;
            if w > 0.0 && w.is_finite() && idx < bone_names.len() {
                *accum.entry(idx).or_insert(0.0) += w;
            }
        }
        let sum: f64 = accum.values().sum();
        if sum > 0.0 {
            for (bi, w) in accum {
                let layer_name = format!("weight:{}", bone_names[bi]);
                mesh.set_value(&layer_name, *v, Attr::F64(norm_f64(w / sum)))
                    .map_err(|e| Error::new(Code::IoInvalidFile, err_path, e.message))?;
            }
        }
    }
    Ok(())
}

/// Convert imported `IoSkin`s, morph targets, and `IoAnimation`s into `Scene` rigs,
/// `skin_bindings`, `shape_keys`, and `actions`.
pub(crate) type ImportedAnimItems = (Vec<String>, Vec<String>, Vec<String>);

#[allow(clippy::too_many_arguments)]
pub(crate) fn import_skins_morphs_anims(
    scene: &mut Scene,
    io: &IoScene,
    entity_ids: &[String],
    mesh_ids: &[String],
    prefix: &str,
    used_rigs: &mut BTreeSet<String>,
    used_actions: &mut BTreeSet<String>,
) -> Result<ImportedAnimItems, Error> {
    let mut imported_rigs = Vec::new();
    let mut imported_actions = Vec::new();
    let mut imported_shape_keys = Vec::new();

    let world_mats = node_world_mats(&io.nodes);
    // Map node_idx -> (rig_id, bone_name, rest_local_of_bone)
    let mut node_to_bone: BTreeMap<usize, (String, String, DMat4, DMat4)> = BTreeMap::new();
    // Map skin_idx -> (rig_id, ordered bone names)
    let mut skin_rig_info: Vec<(String, Vec<String>)> = Vec::with_capacity(io.skins.len());

    // 1. Skins -> Rigs
    for (si, skin) in io.skins.iter().enumerate() {
        let rig_base = crate::sanitize_id(
            &format!("{prefix}{}", skin.name),
            &format!("{prefix}rig_{si}"),
        );
        let rig_id = crate::unique_id(&rig_base, used_rigs);
        let joint_set: BTreeSet<usize> = skin.joints.iter().copied().collect();

        // Assign unique sanitized bone names per joint in this skin.
        let mut used_bones: BTreeSet<String> = BTreeSet::new();
        let mut joint_bone_names: BTreeMap<usize, String> = BTreeMap::new();
        let mut ordered_bone_names: Vec<String> = Vec::with_capacity(skin.joints.len());
        for (ji, &node_idx) in skin.joints.iter().enumerate() {
            let raw = io
                .nodes
                .get(node_idx)
                .map(|n| n.name.as_str())
                .unwrap_or("bone");
            let base = crate::sanitize_id(raw, &format!("bone_{ji}"));
            let bname = crate::unique_id(&base, &mut used_bones);
            joint_bone_names.insert(node_idx, bname.clone());
            ordered_bone_names.push(bname);
        }

        // First child joint index map for sensible bone lengths.
        let mut first_child_pos: BTreeMap<usize, DVec3> = BTreeMap::new();
        for &node_idx in &skin.joints {
            if let Some(p) = io.nodes.get(node_idx).and_then(|n| n.parent) {
                if joint_set.contains(&p) && !first_child_pos.contains_key(&p) {
                    first_child_pos.insert(p, world_mats[node_idx].w_axis.truncate());
                }
            }
        }

        let mut bones: BTreeMap<String, Bone> = BTreeMap::new();
        for (ji, &node_idx) in skin.joints.iter().enumerate() {
            let bname = &ordered_bone_names[ji];
            let parent_bone = io
                .nodes
                .get(node_idx)
                .and_then(|n| n.parent)
                .and_then(|p| joint_bone_names.get(&p).cloned());
            let w = world_mats[node_idx];
            let head = w.w_axis.truncate();
            let y_axis = w.y_axis.truncate().normalize_or(DVec3::Y);
            let x_axis = w.x_axis.truncate().normalize_or(DVec3::X);
            let len = first_child_pos
                .get(&node_idx)
                .map(|cp| (*cp - head).length())
                .filter(|l| l.is_finite() && *l > 1e-4)
                .unwrap_or(0.1);
            let tail = head + y_axis * len;
            let roll = roll_from_basis(y_axis, x_axis);
            bones.insert(
                bname.clone(),
                Bone {
                    parent: parent_bone,
                    head: head.to_array().map(norm_f64),
                    tail: tail.to_array().map(norm_f64),
                    roll,
                },
            );
        }

        let (compiled, sorted_names) = Rig::from_bones(&bones)?;
        let bone_idx_map: BTreeMap<&str, usize> = sorted_names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();
        let rest_locals = compiled.rest_local_matrices();

        // Compute resting local pose deltas so bone rest matches glTF node rest transform exactly.
        let mut pose: BTreeMap<String, BonePose> = BTreeMap::new();
        for (ji, &node_idx) in skin.joints.iter().enumerate() {
            let bname = &ordered_bone_names[ji];
            let bi = bone_idx_map[bname.as_str()];
            let l_rest = rest_locals[bi];
            let l_node = node_local_mat(&io.nodes[node_idx]);
            // If parent node is NOT in the skin, bake parent world into node local.
            let parent_in_skin = io.nodes[node_idx]
                .parent
                .map(|p| joint_set.contains(&p))
                .unwrap_or(false);
            let l_total = if parent_in_skin {
                l_node
            } else {
                world_mats[node_idx]
            };
            let delta = l_rest.inverse() * l_total;
            let (dt, dr, ds) = decompose_mat4(delta);
            let bp = BonePose {
                translation: dt.to_array().map(norm_f64),
                rotation: dr.to_array().map(norm_f64),
                scale: ds.to_array().map(norm_f64),
            };
            let is_near_id = dt.length() < 1e-9
                && (dr.w.abs() - 1.0).abs() < 1e-9
                && (ds - DVec3::ONE).length() < 1e-9;
            if !is_near_id {
                pose.insert(bname.clone(), bp);
            }
            let parent_offset = if parent_in_skin {
                DMat4::IDENTITY
            } else {
                io.nodes[node_idx]
                    .parent
                    .map_or(DMat4::IDENTITY, |p| world_mats[p])
            };
            node_to_bone.insert(
                node_idx,
                (rig_id.clone(), bname.clone(), l_rest, parent_offset),
            );
        }

        scene.rigs.insert(rig_id.clone(), RigData { bones, pose });
        imported_rigs.push(rig_id.clone());
        skin_rig_info.push((rig_id, ordered_bone_names));
    }

    // 2. Bind skinned meshes & write canonical `weight:<bone>` layers.
    for (ni, node) in io.nodes.iter().enumerate() {
        let (Some(mesh_idx), Some(skin_idx)) = (node.mesh, node.skin) else {
            continue;
        };
        let (Some(mesh_id), Some((rig_id, ordered_bones))) =
            (mesh_ids.get(mesh_idx), skin_rig_info.get(skin_idx))
        else {
            continue;
        };
        let io_mesh = &io.meshes[mesh_idx];
        let Some(handle) = scene.mesh_assets.get(mesh_id).cloned() else {
            continue;
        };
        let (topo_ref, rest_ref) = handle.topology()?;
        let mut topo = topo_ref.clone();
        write_skin_weights_to_mesh(&mut topo, io_mesh, ordered_bones, "/file")?;
        let new_handle =
            formora_core::mesh::MeshHandle::from_topology(topo.clone(), rest_ref.clone());
        let asset = new_handle.get()?;
        let vertex_count = asset.vertices.len() as u32;
        let topo_sha = topology_sha256(asset);
        let mut inverse_bind = BTreeMap::new();
        for (ji, bname) in ordered_bones.iter().enumerate() {
            if let Some(&mat) = io.skins[skin_idx].inverse_bind.get(ji) {
                inverse_bind.insert(bname.clone(), mat);
            }
        }
        scene.mesh_assets.insert(mesh_id.clone(), new_handle);
        scene.skin_bindings.insert(
            mesh_id.clone(),
            SkinBinding {
                rig: rig_id.clone(),
                method: SkinMethod::Linear,
                vertex_count,
                topology_sha256: topo_sha,
                inverse_bind,
            },
        );
        let _ = ni;
    }

    // 3. Morph targets -> `Scene::shape_keys`.
    let mut mesh_morph_names: Vec<Vec<String>> = Vec::with_capacity(io.meshes.len());
    for (mi, io_mesh) in io.meshes.iter().enumerate() {
        let mut names = Vec::with_capacity(io_mesh.morph_targets.len());
        if io_mesh.morph_targets.is_empty() {
            mesh_morph_names.push(names);
            continue;
        }
        let Some(mesh_id) = mesh_ids.get(mi) else {
            mesh_morph_names.push(names);
            continue;
        };
        let Some(handle) = scene.mesh_assets.get(mesh_id) else {
            mesh_morph_names.push(names);
            continue;
        };
        let asset = handle.get()?;
        let basis_vertex_count = asset.vertices.len() as u32;
        let topo_sha = topology_sha256(asset);
        let mut keys_map = BTreeMap::new();
        let mut used_knames = BTreeSet::new();
        for (ti, target) in io_mesh.morph_targets.iter().enumerate() {
            let base = crate::sanitize_id(&target.name, &format!("morph_{ti}"));
            let kname = crate::unique_id(&base, &mut used_knames);
            let mut sparse = Vec::new();
            for (vi, &d) in target.deltas.iter().enumerate() {
                if vi >= basis_vertex_count as usize {
                    break;
                }
                let dx = norm_f64(d[0]);
                let dy = norm_f64(d[1]);
                let dz = norm_f64(d[2]);
                if dx != 0.0 || dy != 0.0 || dz != 0.0 {
                    sparse.push(SparseDelta {
                        vertex: vi as u32,
                        delta: [dx, dy, dz],
                    });
                }
            }
            let delta_count = sparse.len() as u32;
            let delta_handle = ShapeKeyDeltaHandle::from_data(basis_vertex_count, &sparse)?;
            let w = if target.weight.is_finite() {
                target.weight.clamp(DEFAULT_MIN_VALUE, DEFAULT_MAX_VALUE)
            } else {
                0.0
            };
            keys_map.insert(
                kname.clone(),
                ShapeKey {
                    value: w,
                    min: DEFAULT_MIN_VALUE,
                    max: DEFAULT_MAX_VALUE,
                    muted: false,
                    asset: delta_handle,
                    delta_count,
                },
            );
            imported_shape_keys.push(format!("{mesh_id}/{kname}"));
            names.push(kname);
        }
        scene.shape_keys.insert(
            mesh_id.clone(),
            MeshShapeKeys {
                basis_vertex_count,
                topology_sha256: topo_sha,
                keys: keys_map,
            },
        );
        mesh_morph_names.push(names);
    }

    // 4. Animations -> `Scene::actions`.
    for (ai, anim) in io.animations.iter().enumerate() {
        let base = crate::sanitize_id(
            &format!("{prefix}{}", anim.name),
            &format!("{prefix}anim_{ai}"),
        );
        let action_id = crate::unique_id(&base, used_actions);
        let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;

        for ch in &anim.channels {
            if ch.times.is_empty() {
                continue;
            }
            start = start.min(ch.times[0]);
            end = end.max(*ch.times.last().unwrap_or(&ch.times[0]));
            let bone_info = node_to_bone.get(&ch.target_node);
            match ch.path {
                IoAnimPath::Translation | IoAnimPath::Scale => {
                    let is_trans = ch.path == IoAnimPath::Translation;
                    let (prefix_ptr, rest_inv) =
                        if let Some((rid, bname, l_rest, p_off)) = bone_info {
                            let base_ptr = format!(
                                "/rigs/{rid}/bones/{bname}/{}",
                                if is_trans { "translation" } else { "scale" }
                            );
                            (base_ptr, Some((*l_rest, *p_off)))
                        } else if let Some(eid) = entity_ids.get(ch.target_node) {
                            let base_ptr = format!(
                                "/entities/{eid}/{}",
                                if is_trans { "translation" } else { "scale" }
                            );
                            (base_ptr, None)
                        } else {
                            continue;
                        };
                    let n_keys = ch.times.len();
                    let mut per_axis: [Vec<Keyframe>; 3] = [Vec::new(), Vec::new(), Vec::new()];
                    for ki in 0..n_keys {
                        let t = ch.times[ki];
                        let (val3, in_d, out_d) = extract_vec3_key(ch, ki);
                        let (val3, in_d, out_d) = if let Some((l_rest, p_off)) = rest_inv {
                            let node_trs = &io.nodes[ch.target_node];
                            let (tt, tr, ts) = if is_trans {
                                (
                                    DVec3::from_array(val3),
                                    DQuat::from_array(node_trs.rotation).normalize(),
                                    DVec3::from_array(node_trs.scale),
                                )
                            } else {
                                (
                                    DVec3::from_array(node_trs.translation),
                                    DQuat::from_array(node_trs.rotation).normalize(),
                                    DVec3::from_array(val3),
                                )
                            };
                            let l_total =
                                p_off * DMat4::from_scale_rotation_translation(ts, tr, tt);
                            let (dt, _, ds) = decompose_mat4(l_rest.inverse() * l_total);
                            let mapped = if is_trans {
                                dt.to_array()
                            } else {
                                ds.to_array()
                            };
                            (mapped, in_d, out_d)
                        } else {
                            (val3, in_d, out_d)
                        };
                        let interp = match ch.interpolation {
                            IoAnimInterp::Linear => Interpolation::Linear,
                            IoAnimInterp::Step => Interpolation::Constant,
                            IoAnimInterp::CubicSpline => Interpolation::Bezier,
                        };
                        let h_prev = if ki > 0 { t - ch.times[ki - 1] } else { 0.0 };
                        let h_next = if ki + 1 < n_keys {
                            ch.times[ki + 1] - t
                        } else {
                            0.0
                        };
                        for axis in 0..3 {
                            let in_tangent = in_d.map(|d| [h_prev / 3.0, d[axis] * h_prev / 3.0]);
                            let out_tangent = out_d.map(|d| [h_next / 3.0, d[axis] * h_next / 3.0]);
                            per_axis[axis].push(Keyframe {
                                time: t,
                                value: norm_f64(val3[axis]),
                                interpolation: interp,
                                in_tangent,
                                out_tangent,
                            });
                        }
                    }
                    for (axis, keys) in per_axis.into_iter().enumerate() {
                        channels.insert(
                            format!("{prefix_ptr}/{axis}"),
                            Channel {
                                extrapolation: Extrapolation::Hold,
                                keys,
                            },
                        );
                    }
                }
                IoAnimPath::Rotation => {
                    let (prefix_ptr, rest_inv) =
                        if let Some((rid, bname, l_rest, p_off)) = bone_info {
                            (
                                format!("/rigs/{rid}/bones/{bname}/rotation"),
                                Some((*l_rest, *p_off)),
                            )
                        } else if let Some(eid) = entity_ids.get(ch.target_node) {
                            (format!("/entities/{eid}/rotation"), None)
                        } else {
                            continue;
                        };
                    let n_keys = ch.times.len();
                    let mut per_comp: [Vec<Keyframe>; 4] =
                        [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
                    let mut prev_q: Option<DQuat> = None;
                    for ki in 0..n_keys {
                        let t = ch.times[ki];
                        let (val4, in_d, out_d) = extract_vec4_key(ch, ki);
                        let mut q = if let Some((l_rest, p_off)) = rest_inv {
                            let node_trs = &io.nodes[ch.target_node];
                            let l_total = p_off
                                * DMat4::from_scale_rotation_translation(
                                    DVec3::from_array(node_trs.scale),
                                    DQuat::from_array(val4).normalize(),
                                    DVec3::from_array(node_trs.translation),
                                );
                            let (_, dr, _) = decompose_mat4(l_rest.inverse() * l_total);
                            dr.normalize()
                        } else {
                            DQuat::from_array(val4).normalize()
                        };
                        let mut flip = 1.0_f64;
                        if let Some(p) = prev_q {
                            if p.dot(q) < 0.0 {
                                q = -q;
                                flip = -1.0;
                            }
                        }
                        prev_q = Some(q);
                        let q_arr = q.to_array();
                        let interp = match ch.interpolation {
                            IoAnimInterp::Linear => Interpolation::Linear,
                            IoAnimInterp::Step => Interpolation::Constant,
                            IoAnimInterp::CubicSpline => Interpolation::Bezier,
                        };
                        let h_prev = if ki > 0 { t - ch.times[ki - 1] } else { 0.0 };
                        let h_next = if ki + 1 < n_keys {
                            ch.times[ki + 1] - t
                        } else {
                            0.0
                        };
                        for comp in 0..4 {
                            let in_tangent = if rest_inv.is_none() {
                                in_d.map(|d| [h_prev / 3.0, flip * d[comp] * h_prev / 3.0])
                            } else {
                                None
                            };
                            let out_tangent = if rest_inv.is_none() {
                                out_d.map(|d| [h_next / 3.0, flip * d[comp] * h_next / 3.0])
                            } else {
                                None
                            };
                            per_comp[comp].push(Keyframe {
                                time: t,
                                value: norm_f64(q_arr[comp]),
                                interpolation: interp,
                                in_tangent,
                                out_tangent,
                            });
                        }
                    }
                    for (comp, keys) in per_comp.into_iter().enumerate() {
                        channels.insert(
                            format!("{prefix_ptr}/{comp}"),
                            Channel {
                                extrapolation: Extrapolation::Hold,
                                keys,
                            },
                        );
                    }
                }
                IoAnimPath::Weights => {
                    let Some(mesh_idx) = io.nodes.get(ch.target_node).and_then(|n| n.mesh) else {
                        continue;
                    };
                    let (Some(mesh_id), Some(knames)) =
                        (mesh_ids.get(mesh_idx), mesh_morph_names.get(mesh_idx))
                    else {
                        continue;
                    };
                    let tc = knames.len();
                    if tc == 0 {
                        continue;
                    }
                    let n_keys = ch.times.len();
                    let interp = match ch.interpolation {
                        IoAnimInterp::Linear => Interpolation::Linear,
                        IoAnimInterp::Step => Interpolation::Constant,
                        IoAnimInterp::CubicSpline => Interpolation::Bezier,
                    };
                    for (ti, kname) in knames.iter().enumerate() {
                        let mut keys = Vec::with_capacity(n_keys);
                        for ki in 0..n_keys {
                            let t = ch.times[ki];
                            let (val, in_d, out_d) = extract_scalar_key(ch, ki, ti, tc);
                            let h_prev = if ki > 0 { t - ch.times[ki - 1] } else { 0.0 };
                            let h_next = if ki + 1 < n_keys {
                                ch.times[ki + 1] - t
                            } else {
                                0.0
                            };
                            keys.push(Keyframe {
                                time: t,
                                value: norm_f64(val),
                                interpolation: interp,
                                in_tangent: in_d.map(|d| [h_prev / 3.0, d * h_prev / 3.0]),
                                out_tangent: out_d.map(|d| [h_next / 3.0, d * h_next / 3.0]),
                            });
                        }
                        channels.insert(
                            format!("/shape_keys/{mesh_id}/keys/{kname}/value"),
                            Channel {
                                extrapolation: Extrapolation::Hold,
                                keys,
                            },
                        );
                    }
                }
            }
        }

        if !channels.is_empty() {
            if !start.is_finite() || !end.is_finite() || end < start {
                start = 0.0;
                end = 0.0;
            }
            scene.actions.insert(
                action_id.clone(),
                Action {
                    fps: 30.0,
                    start,
                    end,
                    loop_playback: false,
                    channels,
                    events: Vec::new(),
                },
            );
            imported_actions.push(action_id);
        }
    }

    Ok((imported_rigs, imported_actions, imported_shape_keys))
}

fn extract_vec3_key(
    ch: &IoAnimChannel,
    ki: usize,
) -> ([f64; 3], Option<[f64; 3]>, Option<[f64; 3]>) {
    if ch.interpolation == IoAnimInterp::CubicSpline {
        let base = ki * 9;
        let a = [ch.values[base], ch.values[base + 1], ch.values[base + 2]];
        let v = [
            ch.values[base + 3],
            ch.values[base + 4],
            ch.values[base + 5],
        ];
        let b = [
            ch.values[base + 6],
            ch.values[base + 7],
            ch.values[base + 8],
        ];
        (v, Some(a), Some(b))
    } else {
        let base = ki * 3;
        (
            [ch.values[base], ch.values[base + 1], ch.values[base + 2]],
            None,
            None,
        )
    }
}

fn extract_vec4_key(
    ch: &IoAnimChannel,
    ki: usize,
) -> ([f64; 4], Option<[f64; 4]>, Option<[f64; 4]>) {
    if ch.interpolation == IoAnimInterp::CubicSpline {
        let base = ki * 12;
        let a = [
            ch.values[base],
            ch.values[base + 1],
            ch.values[base + 2],
            ch.values[base + 3],
        ];
        let v = [
            ch.values[base + 4],
            ch.values[base + 5],
            ch.values[base + 6],
            ch.values[base + 7],
        ];
        let b = [
            ch.values[base + 8],
            ch.values[base + 9],
            ch.values[base + 10],
            ch.values[base + 11],
        ];
        (v, Some(a), Some(b))
    } else {
        let base = ki * 4;
        (
            [
                ch.values[base],
                ch.values[base + 1],
                ch.values[base + 2],
                ch.values[base + 3],
            ],
            None,
            None,
        )
    }
}

fn extract_scalar_key(
    ch: &IoAnimChannel,
    ki: usize,
    target_idx: usize,
    target_count: usize,
) -> (f64, Option<f64>, Option<f64>) {
    if ch.interpolation == IoAnimInterp::CubicSpline {
        let base = ki * 3 * target_count;
        (
            ch.values[base + target_count + target_idx],
            Some(ch.values[base + target_idx]),
            Some(ch.values[base + 2 * target_count + target_idx]),
        )
    } else {
        let base = ki * target_count;
        (ch.values[base + target_idx], None, None)
    }
}

/// Export skin weights (top 8 influences per vertex), morph targets, rigs, and requested actions
/// from `scene` into `io`. Returns any operation warnings (e.g. `io.baked`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn export_skins_morphs_anims(
    scene: &Scene,
    io: &mut IoScene,
    exported_entities: &BTreeMap<String, usize>,
    exported_meshes: &BTreeMap<String, usize>,
    actions_arg: Option<&[String]>,
    bake_fps: f64,
) -> Result<Vec<Warning>, Error> {
    let mut warnings = Vec::new();
    let mut bone_node_map: BTreeMap<(String, String), (usize, DMat4)> = BTreeMap::new();
    let mut rig_skin_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut mesh_morph_names: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    // 1. Export morph targets (shape keys) for exported mesh assets.
    for (mesh_id, &io_mesh_idx) in exported_meshes {
        let Some(msk) = scene.shape_keys.get(mesh_id) else {
            continue;
        };
        let v_count = io.meshes[io_mesh_idx].positions.len();
        let mut names = Vec::with_capacity(msk.keys.len());
        for (kname, sk) in &msk.keys {
            let mut deltas = vec![[0.0_f64; 3]; v_count];
            if let Ok(data) = sk.asset.get() {
                for entry in &data.deltas {
                    if let Some(slot) = deltas.get_mut(entry.vertex as usize) {
                        *slot = entry.delta;
                    }
                }
            }
            io.meshes[io_mesh_idx].morph_targets.push(IoMorphTarget {
                name: kname.clone(),
                deltas,
                weight: sk.value,
            });
            names.push(kname.clone());
        }
        mesh_morph_names.insert(io_mesh_idx, names);
    }

    // 2. Export skins & rig bone nodes for exported skinned mesh assets.
    for (mesh_id, &io_mesh_idx) in exported_meshes {
        let Some(binding) = scene.skin_bindings.get(mesh_id) else {
            continue;
        };
        let Some(rig_data) = scene.rigs.get(&binding.rig) else {
            continue;
        };
        let (compiled, bone_names) = Rig::from_bones(&rig_data.bones)?;
        let rest_locals = compiled.rest_local_matrices();
        let name_to_bi: BTreeMap<&str, usize> = bone_names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();

        let skin_idx = if let Some(&existing) = rig_skin_idx.get(&binding.rig) {
            existing
        } else {
            let mut joint_node_indices = Vec::with_capacity(bone_names.len());
            let mut inverse_bind = Vec::with_capacity(bone_names.len());
            let mut local_bone_node: BTreeMap<String, usize> = BTreeMap::new();
            for (bi, bname) in bone_names.iter().enumerate() {
                let l_rest = rest_locals[bi];
                let (t, r, s) = decompose_mat4(l_rest);
                let node_idx = io.nodes.len();
                io.nodes.push(IoNode {
                    name: bname.clone(),
                    parent: None,
                    mesh: None,
                    skin: None,
                    translation: t.to_array().map(norm_f64),
                    rotation: r.to_array().map(norm_f64),
                    scale: s.to_array().map(norm_f64),
                });
                joint_node_indices.push(node_idx);
                let inv = binding.inverse_bind.get(bname).copied().unwrap_or_else(|| {
                    compiled.rest_world_matrices()[bi]
                        .inverse()
                        .to_cols_array_2d()
                });
                inverse_bind.push(inv);
                local_bone_node.insert(bname.clone(), node_idx);
                bone_node_map.insert((binding.rig.clone(), bname.clone()), (node_idx, l_rest));
            }
            for bname in &bone_names {
                if let Some(parent_name) = &rig_data.bones[bname].parent {
                    let child_ni = local_bone_node[bname];
                    if let Some(&parent_ni) = local_bone_node.get(parent_name) {
                        io.nodes[child_ni].parent = Some(parent_ni);
                    }
                }
            }
            let s_idx = io.skins.len();
            io.skins.push(IoSkin {
                name: binding.rig.clone(),
                joints: joint_node_indices,
                inverse_bind,
            });
            rig_skin_idx.insert(binding.rig.clone(), s_idx);
            s_idx
        };

        // Attach skin index to every exported node referencing this mesh.
        for node in &mut io.nodes {
            if node.mesh == Some(io_mesh_idx) {
                node.skin = Some(skin_idx);
            }
        }

        // Read canonical `weight:<bone>` layers from the mesh asset into `io.meshes[io_mesh_idx].skin_weights`.
        if let Some(handle) = scene.mesh_assets.get(mesh_id) {
            if let Ok((topo, _)) = handle.topology() {
                let verts: Vec<_> = topo.vertices().collect();
                let mut per_vert: Vec<Vec<(u16, f64)>> = Vec::with_capacity(verts.len());
                for v in &verts {
                    let mut inf: Vec<(u16, f64)> = Vec::new();
                    for bname in &bone_names {
                        let layer_name = format!("weight:{bname}");
                        if let Ok(Attr::F64(w)) = topo.value(&layer_name, *v) {
                            if w > 0.0 && w.is_finite() {
                                let ji = name_to_bi[bname.as_str()] as u16;
                                inf.push((ji, w));
                            }
                        }
                    }
                    inf.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    inf.truncate(8);
                    let sum: f64 = inf.iter().map(|(_, w)| *w).sum();
                    if sum > 0.0 {
                        for (_, w) in &mut inf {
                            *w = norm_f64(*w / sum);
                        }
                    }
                    per_vert.push(inf);
                }
                io.meshes[io_mesh_idx].skin_weights = Some(per_vert);
            }
        }
    }

    // 3. Export actions (explicitly requested via `--actions`, or skip when omitted).
    let Some(req_actions) = actions_arg else {
        return Ok(warnings);
    };
    let mut baked_any = false;
    let has_non_gltf =
        !scene.drivers.is_empty() || !scene.constraints.is_empty() || !scene.anim_graphs.is_empty();

    for (ai, action_name) in req_actions.iter().enumerate() {
        let action = scene.actions.get(action_name).ok_or_else(|| {
            Error::new(
                Code::AnimActionNotFound,
                format!("/actions/{ai}"),
                format!("action {} does not exist", quoted(action_name)),
            )
        })?;
        let duration = (action.end - action.start).max(0.0);
        let sample_count = if duration <= 0.0 {
            1usize
        } else {
            (libm::ceil(duration * bake_fps) as usize).max(1) + 1
        };
        let times: Vec<f64> = if sample_count == 1 {
            vec![action.start]
        } else {
            (0..sample_count)
                .map(|i| action.start + duration * (i as f64 / (sample_count - 1) as f64))
                .collect()
        };

        // Group channels by (node, path) deterministically.
        let mut bone_groups: BTreeMap<(String, String), BTreeSet<&str>> = BTreeMap::new();
        let mut entity_groups: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        let mut morph_groups: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();

        for ptr in action.channels.keys() {
            match parse_target(ptr) {
                Some(PropertyTarget::RigBoneTranslation { rig, bone, .. }) => {
                    if bone_node_map.contains_key(&(rig.clone(), bone.clone())) {
                        bone_groups.entry((rig, bone)).or_default().insert("t");
                    }
                }
                Some(PropertyTarget::RigBoneRotationQuat { rig, bone, .. })
                | Some(PropertyTarget::RigBoneRotationEulerDegrees { rig, bone, .. }) => {
                    if bone_node_map.contains_key(&(rig.clone(), bone.clone())) {
                        bone_groups.entry((rig, bone)).or_default().insert("r");
                    }
                }
                Some(PropertyTarget::RigBoneScale { rig, bone, .. }) => {
                    if bone_node_map.contains_key(&(rig.clone(), bone.clone())) {
                        bone_groups.entry((rig, bone)).or_default().insert("s");
                    }
                }
                Some(PropertyTarget::EntityTranslation { id, .. }) => {
                    if exported_entities.contains_key(&id) {
                        entity_groups.entry(id).or_default().insert("t");
                    }
                }
                Some(PropertyTarget::EntityRotationQuat { id, .. })
                | Some(PropertyTarget::EntityRotationEulerDegrees { id, .. }) => {
                    if exported_entities.contains_key(&id) {
                        entity_groups.entry(id).or_default().insert("r");
                    }
                }
                Some(PropertyTarget::EntityScale { id, .. }) => {
                    if exported_entities.contains_key(&id) {
                        entity_groups.entry(id).or_default().insert("s");
                    }
                }
                Some(PropertyTarget::ShapeKeyValue { mesh, key }) => {
                    if let Some(&io_mi) = exported_meshes.get(&mesh) {
                        if let Some(mnames) = mesh_morph_names.get(&io_mi) {
                            if let Some(ki) = mnames.iter().position(|n| n == &key) {
                                morph_groups.entry(mesh).or_default().push((ki, key));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let mut io_channels = Vec::new();

        // Bone channels (combine L_rest * L_pose(t) so glTF gets exact total local transform).
        for ((rig_id, bone_name), kinds) in bone_groups {
            let (node_idx, l_rest) = bone_node_map[&(rig_id.clone(), bone_name.clone())];
            let base = format!("/rigs/{rig_id}/bones/{bone_name}");
            let rest_pose = scene
                .rigs
                .get(&rig_id)
                .and_then(|r| r.pose.get(&bone_name))
                .cloned()
                .unwrap_or_default();
            let mut t_vals = Vec::with_capacity(times.len() * 3);
            let mut r_vals = Vec::with_capacity(times.len() * 4);
            let mut s_vals = Vec::with_capacity(times.len() * 3);
            let mut prev_q: Option<DQuat> = None;

            for &t in &times {
                let mut pose_t = DVec3::from_array(rest_pose.translation);
                for a in 0..3 {
                    if let Some(ch) = action.channels.get(&format!("{base}/translation/{a}")) {
                        pose_t[a] = sample_scalar_channel(ch, t);
                    }
                }
                let mut pose_s = DVec3::from_array(rest_pose.scale);
                for a in 0..3 {
                    if let Some(ch) = action.channels.get(&format!("{base}/scale/{a}")) {
                        pose_s[a] = sample_scalar_channel(ch, t);
                    }
                }
                let pose_r = if action
                    .channels
                    .contains_key(&format!("{base}/rotation_euler_degrees/0"))
                    || action
                        .channels
                        .contains_key(&format!("{base}/rotation_euler_degrees/1"))
                    || action
                        .channels
                        .contains_key(&format!("{base}/rotation_euler_degrees/2"))
                {
                    baked_any = true;
                    let mut deg = [0.0_f64; 3];
                    for (a, d) in deg.iter_mut().enumerate() {
                        if let Some(ch) = action
                            .channels
                            .get(&format!("{base}/rotation_euler_degrees/{a}"))
                        {
                            *d = sample_scalar_channel(ch, t);
                        }
                    }
                    formora_core::motion::euler_degrees_to_quat(deg)
                } else {
                    let mut q = rest_pose.rotation;
                    for (c, qc) in q.iter_mut().enumerate() {
                        if let Some(ch) = action.channels.get(&format!("{base}/rotation/{c}")) {
                            *qc = sample_scalar_channel(ch, t);
                        }
                    }
                    DQuat::from_array(q).normalize()
                };
                let l_total =
                    l_rest * DMat4::from_scale_rotation_translation(pose_s, pose_r, pose_t);
                let (wt, mut wr, ws) = decompose_mat4(l_total);
                if let Some(p) = prev_q {
                    if p.dot(wr) < 0.0 {
                        wr = -wr;
                    }
                }
                prev_q = Some(wr);
                t_vals.extend_from_slice(&wt.to_array().map(norm_f64));
                r_vals.extend_from_slice(&wr.to_array().map(norm_f64));
                s_vals.extend_from_slice(&ws.to_array().map(norm_f64));
            }
            if kinds.contains("t") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Translation,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: t_vals,
                });
            }
            if kinds.contains("r") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Rotation,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: r_vals,
                });
            }
            if kinds.contains("s") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Scale,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: s_vals,
                });
            }
        }

        // Entity channels.
        for (eid, kinds) in entity_groups {
            let node_idx = exported_entities[&eid];
            let base = format!("/entities/{eid}");
            let entity = &scene.entities[&eid];
            let mut t_vals = Vec::with_capacity(times.len() * 3);
            let mut r_vals = Vec::with_capacity(times.len() * 4);
            let mut s_vals = Vec::with_capacity(times.len() * 3);
            let mut prev_q: Option<DQuat> = None;

            for &t in &times {
                let mut tr = entity.transform.translation;
                for (a, v) in tr.iter_mut().enumerate() {
                    if let Some(ch) = action.channels.get(&format!("{base}/translation/{a}")) {
                        *v = sample_scalar_channel(ch, t);
                    }
                }
                let mut sc = entity.transform.scale;
                for (a, v) in sc.iter_mut().enumerate() {
                    if let Some(ch) = action.channels.get(&format!("{base}/scale/{a}")) {
                        *v = sample_scalar_channel(ch, t);
                    }
                }
                let mut q = entity.transform.rotation.quaternion().normalize();
                if (0..4).any(|c| {
                    action
                        .channels
                        .contains_key(&format!("{base}/rotation/{c}"))
                }) {
                    let mut qa = q.to_array();
                    for (c, qc) in qa.iter_mut().enumerate() {
                        if let Some(ch) = action.channels.get(&format!("{base}/rotation/{c}")) {
                            *qc = sample_scalar_channel(ch, t);
                        }
                    }
                    q = DQuat::from_array(qa).normalize();
                } else if (0..3).any(|a| {
                    action
                        .channels
                        .contains_key(&format!("{base}/rotation_euler_degrees/{a}"))
                }) {
                    baked_any = true;
                    let mut deg = [0.0_f64; 3];
                    for (a, d) in deg.iter_mut().enumerate() {
                        if let Some(ch) = action
                            .channels
                            .get(&format!("{base}/rotation_euler_degrees/{a}"))
                        {
                            *d = sample_scalar_channel(ch, t);
                        }
                    }
                    q = formora_core::motion::euler_degrees_to_quat(deg);
                }
                if let Some(p) = prev_q {
                    if p.dot(q) < 0.0 {
                        q = -q;
                    }
                }
                prev_q = Some(q);
                t_vals.extend_from_slice(&tr.map(norm_f64));
                r_vals.extend_from_slice(&q.to_array().map(norm_f64));
                s_vals.extend_from_slice(&sc.map(norm_f64));
            }
            if kinds.contains("t") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Translation,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: t_vals,
                });
            }
            if kinds.contains("r") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Rotation,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: r_vals,
                });
            }
            if kinds.contains("s") {
                io_channels.push(IoAnimChannel {
                    target_node: node_idx,
                    path: IoAnimPath::Scale,
                    interpolation: IoAnimInterp::Linear,
                    times: times.clone(),
                    values: s_vals,
                });
            }
        }

        // Morph weight channels.
        for (mesh_id, _) in morph_groups {
            let io_mi = exported_meshes[&mesh_id];
            let mnames = &mesh_morph_names[&io_mi];
            let Some(node_idx) = io.nodes.iter().position(|n| n.mesh == Some(io_mi)) else {
                continue;
            };
            let mut w_vals = Vec::with_capacity(times.len() * mnames.len());
            for &t in &times {
                for kname in mnames {
                    let ptr = format!("/shape_keys/{mesh_id}/keys/{kname}/value");
                    let v = action
                        .channels
                        .get(&ptr)
                        .map(|ch| sample_scalar_channel(ch, t))
                        .unwrap_or_else(|| {
                            scene
                                .shape_keys
                                .get(&mesh_id)
                                .and_then(|m| m.keys.get(kname))
                                .map_or(0.0, |sk| sk.value)
                        });
                    w_vals.push(norm_f64(v));
                }
            }
            io_channels.push(IoAnimChannel {
                target_node: node_idx,
                path: IoAnimPath::Weights,
                interpolation: IoAnimInterp::Linear,
                times: times.clone(),
                values: w_vals,
            });
        }

        io.animations.push(IoAnimation {
            name: action_name.clone(),
            channels: io_channels,
        });
    }

    if has_non_gltf || baked_any {
        warnings.push(Warning {
            code: Code::IoBaked,
            path: "/actions".into(),
            message: format!(
                "non-glTF drivers, constraints, or state machines were baked at {bake_fps} fps"
            ),
        });
    }

    Ok(warnings)
}
