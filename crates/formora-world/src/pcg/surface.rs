//! Lock-free (`Send + Sync`) surface sampling over tiled terrains and `formora-mesh` geometry.
use crate::grid::{
    decode_tile, normal_and_slope, sample_bilinear_scalar, sample_bilinear_tile,
    world_to_tile_local,
};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::pcg::PcgSourceKind;
use formora_core::project::AssetId;
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::terrain::{TerrainData, tile_key};
use formora_core::transforms;
use formora_mesh::surfaces::Surfaces;
use glam::DMat4;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Sampled surface state at world `(wx, wy)`.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceHit {
    pub height: f64,
    pub normal: [f64; 3],
    pub slope_degrees: f64,
}

/// Precomputed world-space triangle for vertical Z-up ray sampling on mesh surfaces.
#[derive(Debug, Clone, Copy)]
pub struct MeshTri {
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
    normal: [f64; 3],
    slope_degrees: f64,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

/// Immutable, thread-safe surface sampler shared across chunk evaluation workers.
pub enum SurfaceSampler {
    Terrain {
        terrain: TerrainData,
        composite: Vec<Vec<f32>>,
        materials: BTreeMap<String, Vec<Option<Vec<f32>>>>,
    },
    Mesh {
        bounds: [f64; 4], // [min_x, min_y, max_x, max_y]
        tris: Vec<MeshTri>,
        cell_size: f64,
        grid_min: [f64; 2],
        grid_nx: usize,
        grid_ny: usize,
        cells: Vec<Vec<usize>>,
    },
}

impl SurfaceSampler {
    /// Loads a terrain sampler, preloading only composite tiles and referenced material layers.
    pub fn from_terrain(
        terrain_id: &str,
        terrain: &TerrainData,
        referenced_layers: &BTreeSet<String>,
        read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
    ) -> Result<Self> {
        let tps = terrain.tiles_per_side as usize;
        let n = terrain.samples_per_tile();
        let mut composite = Vec::with_capacity(tps * tps);
        for ty in 0..terrain.tiles_per_side {
            for tx in 0..terrain.tiles_per_side {
                let key = tile_key(tx, ty);
                let hash = terrain.composite_tiles.get(&key).ok_or_else(|| {
                    Error::new(
                        Code::ProjectCorrupt,
                        "",
                        format!("terrain {terrain_id}: missing composite tile {key}"),
                    )
                })?;
                let id: AssetId = hash.parse()?;
                let bytes = read_asset(&id)?;
                composite.push(decode_tile(&bytes, n, &format!("{terrain_id}/{key}"))?);
            }
        }
        let mut materials = BTreeMap::new();
        for layer_name in referenced_layers {
            let Some(layer) = terrain.material_layers.get(layer_name) else {
                continue;
            };
            let mut tiles = Vec::with_capacity(tps * tps);
            for ty in 0..terrain.tiles_per_side {
                for tx in 0..terrain.tiles_per_side {
                    let key = tile_key(tx, ty);
                    if let Some(hash) = layer.tiles.get(&key) {
                        let id: AssetId = hash.parse()?;
                        let bytes = read_asset(&id)?;
                        tiles.push(Some(decode_tile(
                            &bytes,
                            n,
                            &format!("{terrain_id}/{layer_name}/{key}"),
                        )?));
                    } else {
                        tiles.push(None);
                    }
                }
            }
            materials.insert(layer_name.clone(), tiles);
        }
        Ok(Self::Terrain {
            terrain: terrain.clone(),
            composite,
            materials,
        })
    }

    /// Builds a thread-safe vertical-ray sampler from a scene entity or mesh asset ID.
    pub fn from_mesh_or_entity(scene: &Scene, id: &str) -> Result<(PcgSourceKind, Self)> {
        let mut surfaces = Surfaces::new(scene);
        let (kind, raw_tris, xform) = if let Some(entity) = scene.entities.get(id) {
            let EntityKind::Mesh { ref geometry, .. } = entity.content else {
                return Err(Error::new(
                    Code::PcgInvalidParameter,
                    "/mesh",
                    format!("entity {id:?} is not a mesh entity"),
                ));
            };
            let tris = surfaces
                .triangles(geometry)
                .map_err(|e| Error::new(Code::SceneInvalid, "/mesh", e.0))?;
            let world_mats = transforms::world_matrices(scene)
                .map_err(|e| Error::new(Code::SceneInvalid, "/mesh", e.0))?;
            let mat = world_mats.get(id).copied().unwrap_or(DMat4::IDENTITY);
            (PcgSourceKind::Entity, tris, mat)
        } else if scene.mesh_assets.contains_key(id) {
            let geom = Geometry::Asset { id: id.to_owned() };
            let tris = surfaces
                .triangles(&geom)
                .map_err(|e| Error::new(Code::SceneInvalid, "/mesh", e.0))?;
            (PcgSourceKind::Mesh, tris, DMat4::IDENTITY)
        } else {
            return Err(Error::new(
                Code::PcgNotFound,
                "/mesh",
                format!("mesh or entity {id:?} does not exist"),
            ));
        };

        let mut tris = Vec::with_capacity(raw_tris.len());
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for t in raw_tris.iter() {
            let a = xform.transform_point3(t.points[0]);
            let b = xform.transform_point3(t.points[1]);
            let c = xform.transform_point3(t.points[2]);
            let e1 = b - a;
            let e2 = c - a;
            let mut n = e1.cross(e2);
            let len = n.length();
            if len <= 1e-12 {
                continue;
            }
            n /= len;
            // Only upward-facing or nearly horizontal triangles act as scatter surfaces.
            if n.z < 0.0 {
                n = -n;
            }
            if n.z <= 1e-6 {
                continue;
            }
            let slope_degrees = libm::acos(n.z.clamp(0.0, 1.0)) * (180.0 / core::f64::consts::PI);
            let tx0 = a.x.min(b.x).min(c.x);
            let ty0 = a.y.min(b.y).min(c.y);
            let tx1 = a.x.max(b.x).max(c.x);
            let ty1 = a.y.max(b.y).max(c.y);
            min_x = min_x.min(tx0);
            min_y = min_y.min(ty0);
            max_x = max_x.max(tx1);
            max_y = max_y.max(ty1);
            tris.push(MeshTri {
                a: a.to_array(),
                b: b.to_array(),
                c: c.to_array(),
                normal: n.to_array(),
                slope_degrees,
                min_x: tx0,
                min_y: ty0,
                max_x: tx1,
                max_y: ty1,
            });
        }

        if tris.is_empty() {
            return Err(Error::new(
                Code::PcgInvalidParameter,
                "/mesh",
                format!("mesh {id:?} has no upward-facing triangles to scatter on"),
            ));
        }

        let span_x = (max_x - min_x).max(1e-3);
        let span_y = (max_y - min_y).max(1e-3);
        let target_cells = (tris.len() as f64).clamp(1.0, 16_384.0);
        let area = span_x * span_y;
        let cell_size = libm::sqrt(area / target_cells).max(span_x.max(span_y) / 128.0);
        let grid_nx = (libm::ceil(span_x / cell_size) as usize).clamp(1, 256);
        let grid_ny = (libm::ceil(span_y / cell_size) as usize).clamp(1, 256);
        let mut cells = vec![Vec::new(); grid_nx * grid_ny];
        for (idx, tri) in tris.iter().enumerate() {
            let x0 = ((libm::floor((tri.min_x - min_x) / cell_size)) as isize)
                .clamp(0, (grid_nx - 1) as isize) as usize;
            let x1 = ((libm::floor((tri.max_x - min_x) / cell_size)) as isize)
                .clamp(0, (grid_nx - 1) as isize) as usize;
            let y0 = ((libm::floor((tri.min_y - min_y) / cell_size)) as isize)
                .clamp(0, (grid_ny - 1) as isize) as usize;
            let y1 = ((libm::floor((tri.max_y - min_y) / cell_size)) as isize)
                .clamp(0, (grid_ny - 1) as isize) as usize;
            for gy in y0..=y1 {
                for gx in x0..=x1 {
                    cells[gy * grid_nx + gx].push(idx);
                }
            }
        }
        Ok((
            kind,
            Self::Mesh {
                bounds: [min_x, min_y, max_x, max_y],
                tris,
                cell_size,
                grid_min: [min_x, min_y],
                grid_nx,
                grid_ny,
                cells,
            },
        ))
    }

    /// World-space `[min_x, min_y, max_x, max_y]` bounds in meters.
    pub fn bounds(&self) -> [f64; 4] {
        match self {
            Self::Terrain { terrain, .. } => {
                let [min_x, max_x, min_y, max_y] = terrain.bounds();
                [min_x, min_y, max_x, max_y]
            }
            Self::Mesh { bounds, .. } => *bounds,
        }
    }

    /// Terrain stencil radius in meters (`2 * spacing_m` for terrain, `0.0` for mesh).
    pub fn terrain_stencil_m(&self) -> f64 {
        match self {
            Self::Terrain { terrain, .. } => 2.0 * terrain.spacing_m,
            Self::Mesh { .. } => 0.0,
        }
    }

    /// Samples `(height, upward_normal, slope_degrees)` at world `(wx, wy)`.
    pub fn sample(&self, wx: f64, wy: f64) -> Option<SurfaceHit> {
        match self {
            Self::Terrain {
                terrain, composite, ..
            } => {
                let (tx, ty, lx_f, ly_f) = world_to_tile_local(terrain, wx, wy)?;
                let tps = terrain.tiles_per_side as usize;
                let tile = &composite[(ty as usize) * tps + (tx as usize)];
                let (height, _, _) =
                    sample_bilinear_tile(tile, terrain.tile_samples, terrain.spacing_m, lx_f, ly_f);

                let [min_x, _, min_y, _] = terrain.bounds();
                let max_g = terrain.total_samples - 1;
                let gx_f = ((wx - min_x) / terrain.spacing_m).clamp(0.0, max_g as f64);
                let gy_f = ((wy - min_y) / terrain.spacing_m).clamp(0.0, max_g as f64);
                let ix = (libm::floor(gx_f) as u32).min(max_g - 1);
                let iy = (libm::floor(gy_f) as u32).min(max_g - 1);
                let u = (gx_f - (ix as f64)).clamp(0.0, 1.0);
                let v = (gy_f - (iy as f64)).clamp(0.0, 1.0);

                let tq = terrain.tile_quads();
                let ts = terrain.tile_samples as usize;
                let sample_g = |gx: u32, gy: u32| -> f64 {
                    let tx_i = (gx / tq).min(terrain.tiles_per_side - 1) as usize;
                    let ty_i = (gy / tq).min(terrain.tiles_per_side - 1) as usize;
                    let lx = (gx - (tx_i as u32) * tq) as usize;
                    let ly = (gy - (ty_i as u32) * tq) as usize;
                    f64::from(composite[ty_i * tps + tx_i][ly * ts + lx])
                };
                let grad_at = |gx: u32, gy: u32| -> (f64, f64) {
                    let xm = gx.saturating_sub(1);
                    let xp = (gx + 1).min(max_g);
                    let ym = gy.saturating_sub(1);
                    let yp = (gy + 1).min(max_g);
                    let dz_dx = (sample_g(xp, gy) - sample_g(xm, gy))
                        / (((xp - xm) as f64) * terrain.spacing_m);
                    let dz_dy = (sample_g(gx, yp) - sample_g(gx, ym))
                        / (((yp - ym) as f64) * terrain.spacing_m);
                    (dz_dx, dz_dy)
                };

                let (gx00, gy00) = grad_at(ix, iy);
                let (gx10, gy10) = grad_at(ix + 1, iy);
                let (gx01, gy01) = grad_at(ix, iy + 1);
                let (gx11, gy11) = grad_at(ix + 1, iy + 1);

                let dz_dx = (1.0 - u) * (1.0 - v) * gx00
                    + u * (1.0 - v) * gx10
                    + (1.0 - u) * v * gx01
                    + u * v * gx11;
                let dz_dy = (1.0 - u) * (1.0 - v) * gy00
                    + u * (1.0 - v) * gy10
                    + (1.0 - u) * v * gy01
                    + u * v * gy11;
                let (normal, slope_degrees) = normal_and_slope(dz_dx, dz_dy);
                Some(SurfaceHit {
                    height,
                    normal,
                    slope_degrees,
                })
            }
            Self::Mesh {
                bounds,
                tris,
                cell_size,
                grid_min,
                grid_nx,
                grid_ny,
                cells,
            } => {
                if wx < bounds[0] || wx > bounds[2] || wy < bounds[1] || wy > bounds[3] {
                    return None;
                }
                let gx = ((libm::floor((wx - grid_min[0]) / cell_size)) as isize)
                    .clamp(0, (*grid_nx - 1) as isize) as usize;
                let gy = ((libm::floor((wy - grid_min[1]) / cell_size)) as isize)
                    .clamp(0, (*grid_ny - 1) as isize) as usize;
                let mut best: Option<SurfaceHit> = None;
                for &ti in &cells[gy * grid_nx + gx] {
                    let tri = &tris[ti];
                    if wx < tri.min_x || wx > tri.max_x || wy < tri.min_y || wy > tri.max_y {
                        continue;
                    }
                    if let Some(z) = tri_height_2d(tri, wx, wy) {
                        if best.is_none_or(|b| z > b.height) {
                            best = Some(SurfaceHit {
                                height: z,
                                normal: tri.normal,
                                slope_degrees: tri.slope_degrees,
                            });
                        }
                    }
                }
                best
            }
        }
    }

    /// Samples a named material layer weight in `[0.0, 1.0]` at world `(wx, wy)`.
    pub fn sample_layer(&self, layer: &str, wx: f64, wy: f64) -> f64 {
        match self {
            Self::Terrain {
                terrain, materials, ..
            } => {
                let Some(tiles) = materials.get(layer) else {
                    return 0.0;
                };
                let Some((tx, ty, lx_f, ly_f)) = world_to_tile_local(terrain, wx, wy) else {
                    return 0.0;
                };
                let tps = terrain.tiles_per_side as usize;
                let Some(ref tile) = tiles[(ty as usize) * tps + (tx as usize)] else {
                    return 0.0;
                };
                sample_bilinear_scalar(tile, terrain.tile_samples, lx_f, ly_f)
            }
            Self::Mesh { .. } => {
                if layer == "base" {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

/// Evaluates `z` on a triangle's XY projection if `(wx, wy)` lies inside or on the triangle edge.
fn tri_height_2d(tri: &MeshTri, wx: f64, wy: f64) -> Option<f64> {
    let v0x = tri.b[0] - tri.a[0];
    let v0y = tri.b[1] - tri.a[1];
    let v1x = tri.c[0] - tri.a[0];
    let v1y = tri.c[1] - tri.a[1];
    let v2x = wx - tri.a[0];
    let v2y = wy - tri.a[1];
    let denom = v0x * v1y - v1x * v0y;
    if denom.abs() <= 1e-18 {
        return None;
    }
    let inv = 1.0 / denom;
    let u = (v2x * v1y - v1x * v2y) * inv;
    let v = (v0x * v2y - v2x * v0y) * inv;
    let w = 1.0 - u - v;
    const EPS: f64 = -1e-9;
    if u >= EPS && v >= EPS && w >= EPS {
        Some(w * tri.a[2] + u * tri.b[2] + v * tri.c[2])
    } else {
        None
    }
}
