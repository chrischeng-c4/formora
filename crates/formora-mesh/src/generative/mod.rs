//! Generative mesh operations: `curve.create`, `curve.to_mesh`, `text.to_mesh`, and `volume.to_mesh`.
//! See `docs/mesh-generative.md`.
pub mod curve;
pub mod text;
pub mod volume;

use self::curve::{CurveSample, SpinOptions, sample_curve, spin_curve, sweep_profile, sweep_tube};
use self::text::{MAX_FONT_BYTES, text_to_mesh};
use self::volume::{VolumeBounds, VolumeNode, volume_to_mesh};
use formora_core::curve::{Curve, CurveKind, CurvePoint, DEFAULT_CURVE_TOLERANCE, validate_curve};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::operation::{EditContext, Operation, RegistrationError, Registry, Result};
use formora_core::scene::{Entity, EntityKind, Geometry, Transform, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;

/// Register `curve.create`, `curve.to_mesh`, `text.to_mesh`, and `volume.to_mesh`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let example_curve = json!({
        "curve": "rail",
        "kind": "poly",
        "points": [
            {"position": [0.0, 0.0, 0.0]},
            {"position": [0.0, 0.0, 1.0]}
        ]
    });
    for op in [
        Operation::edit(
            "curve.create",
            "Create a persistent poly or Bezier curve in the project",
            curve_create,
        )
        .example(example_curve.clone()),
        Operation::edit(
            "curve.to_mesh",
            "Sweep, profile-extrude, or spin a stored curve into a mesh and entity",
            curve_to_mesh,
        )
        .example_after(
            [("curve.create", example_curve)],
            json!({
                "curve": "rail",
                "mesh": "rail_mesh",
                "bevel_radius": 0.02,
                "segments": 16
            }),
        ),
        Operation::edit(
            "text.to_mesh",
            "Extrude a UTF-8 string into a closed manifold mesh using a TrueType .ttf font",
            text_to_mesh_op,
        )
        .example(json!({
            "mesh": "label",
            "text": "O",
            "font": "font.ttf",
            "size": 0.1,
            "extrude": 0.01
        })),
        Operation::edit(
            "volume.to_mesh",
            "Extract a watertight mesh from an SDF, CSG, or metaball implicit volume",
            volume_to_mesh_op,
        )
        .example(json!({
            "mesh": "organic",
            "voxel_size": 0.1,
            "shape": {
                "type": "sphere",
                "center": [0.0, 0.0, 0.0],
                "radius": 0.5
            }
        })),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- common output ----

#[derive(Serialize, JsonSchema)]
struct MeshCreated {
    /// The mesh asset ID.
    mesh: String,
    /// The created scene entity ID (equal to `mesh`).
    entity: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
}

fn store_generated_mesh(
    edit: &mut EditContext<'_>,
    mesh_id: &str,
    mesh: Mesh,
) -> Result<MeshCreated> {
    check_new_id("/mesh", mesh_id)?;
    if edit.scene().mesh_assets.contains_key(mesh_id) {
        return Err(Error::new(
            Code::MeshAlreadyExists,
            "/mesh",
            format!("mesh {} already exists", quoted(mesh_id)),
        ));
    }
    if edit.scene().entities.contains_key(mesh_id) {
        return Err(Error::new(
            Code::EntityExists,
            "/mesh",
            format!("entity {} already exists", quoted(mesh_id)),
        ));
    }
    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let handle = MeshHandle::from_topology(mesh, None);
    let sha = handle.id().to_string();
    let scene = edit.scene_mut();
    scene.mesh_assets.insert(mesh_id.to_owned(), handle);
    scene.entities.insert(
        mesh_id.to_owned(),
        Entity {
            name: mesh_id.to_owned(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset {
                    id: mesh_id.to_owned(),
                },
                material: None,
            },
        },
    );
    Ok(MeshCreated {
        mesh: mesh_id.to_owned(),
        entity: mesh_id.to_owned(),
        asset: sha,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic,
    })
}

// ---- curve.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CurveCreateInput {
    /// New curve ID (`1..=128` of `A-Z a-z 0-9 _ -`).
    curve: String,
    /// Interpolation kind (`poly` or `bezier`). Defaults to `bezier`.
    #[serde(default)]
    kind: CurveKind,
    /// Ordered control points (`2..=100_000`).
    points: Vec<CurvePoint>,
    /// Whether the curve loops back to its first point.
    #[serde(default)]
    closed: bool,
    /// Adaptive chord-error tolerance in metres. Defaults to `0.001`.
    #[serde(default = "default_tolerance")]
    tolerance: f64,
}

#[derive(Serialize, JsonSchema)]
struct CurveCreated {
    /// Stored curve ID.
    curve: String,
    /// Interpolation kind.
    kind: CurveKind,
    /// Number of control points.
    points: usize,
    /// Number of adaptive sampled points.
    sampled_points: usize,
    /// Whether the curve is closed.
    closed: bool,
    /// Chord-error tolerance used for sampling.
    tolerance: f64,
    /// Adaptively sampled points along the curve.
    samples: Vec<CurveSample>,
}

fn default_tolerance() -> f64 {
    DEFAULT_CURVE_TOLERANCE
}

fn curve_create(edit: &mut EditContext<'_>, input: CurveCreateInput) -> Result<CurveCreated> {
    check_new_id("/curve", &input.curve)?;
    if edit.scene().curves.contains_key(&input.curve) {
        return Err(Error::new(
            Code::CurveExists,
            "/curve",
            format!("curve {} already exists", quoted(&input.curve)),
        ));
    }
    let curve = Curve {
        kind: input.kind,
        points: input.points,
        closed: input.closed,
        tolerance: input.tolerance,
    };
    validate_curve(&input.curve, &curve)
        .map_err(|e| Error::new(Code::CurveInvalid, "/points", e.0))?;
    let samples = sample_curve(&curve, curve.tolerance)?;
    let control_count = curve.points.len();
    let sampled_points = samples.len();
    let closed = curve.closed;
    let tolerance = curve.tolerance;
    let kind = curve.kind;
    edit.scene_mut().curves.insert(input.curve.clone(), curve);
    Ok(CurveCreated {
        curve: input.curve,
        kind,
        points: control_count,
        sampled_points,
        closed,
        tolerance,
        samples,
    })
}

// ---- curve.to_mesh ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CurveToMeshInput {
    /// Existing curve ID.
    curve: String,
    /// New mesh asset and entity ID.
    mesh: String,
    /// Circular tube radius in metres (used when `profile` and `spin` are omitted). Defaults to `0.02`.
    #[serde(default = "default_bevel_radius")]
    bevel_radius: f64,
    /// Radial segments for tube mode (`3..=4096`). Defaults to `16`.
    #[serde(default = "default_segments")]
    segments: u32,
    /// Optional 2D cross-section profile points (`[[x, y], ...]`).
    #[serde(default)]
    profile: Option<Vec<[f64; 2]>>,
    /// Cap open ends of closed cross-section sweeps. Defaults to `true`.
    #[serde(default = "default_true")]
    cap: bool,
    /// Optional chord-error tolerance override in metres.
    #[serde(default)]
    tolerance: Option<f64>,
    /// Optional rotational spin options.
    #[serde(default)]
    spin: Option<SpinOptions>,
}

fn default_bevel_radius() -> f64 {
    0.02
}

fn default_segments() -> u32 {
    16
}

fn default_true() -> bool {
    true
}

fn curve_to_mesh(edit: &mut EditContext<'_>, input: CurveToMeshInput) -> Result<MeshCreated> {
    let curve = edit
        .scene()
        .curves
        .get(&input.curve)
        .ok_or_else(|| {
            Error::new(
                Code::CurveNotFound,
                "/curve",
                format!("curve {} does not exist", quoted(&input.curve)),
            )
        })?
        .clone();
    let tol = input.tolerance.unwrap_or(curve.tolerance);
    if input.spin.is_some() && input.profile.is_some() {
        return Err(Error::new(
            Code::CurveInvalid,
            "/spin",
            "cannot specify both `spin` and `profile` on curve.to_mesh",
        ));
    }
    let mesh = if let Some(spin) = &input.spin {
        spin_curve(&curve, spin, tol)?
    } else if let Some(profile) = &input.profile {
        sweep_profile(&curve, profile, true, input.cap, tol)?
    } else {
        sweep_tube(&curve, input.bevel_radius, input.segments, input.cap, tol)?
    };
    store_generated_mesh(edit, &input.mesh, mesh)
}

// ---- text.to_mesh ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextToMeshInput {
    /// New mesh asset and entity ID.
    mesh: String,
    /// Non-empty UTF-8 string to extrude along `+X`.
    text: String,
    /// Path to a TrueType `.ttf` font file.
    font: String,
    /// Em/cap size in metres (`> 0.0`). Defaults to `0.1`.
    #[serde(default = "default_text_size")]
    size: f64,
    /// Extrusion depth along `+Z` in metres (`>= 0.0`). Defaults to `0.01`.
    #[serde(default = "default_text_extrude")]
    extrude: f64,
    /// Curve flattening chord-error tolerance in metres. Defaults to `0.001`.
    #[serde(default = "default_tolerance")]
    tolerance: f64,
}

#[derive(Serialize, JsonSchema)]
struct TextMeshCreated {
    /// The mesh asset ID.
    mesh: String,
    /// The created scene entity ID (equal to `mesh`).
    entity: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
    /// Number of glyphs that emitted geometry.
    glyphs: usize,
}

fn default_text_size() -> f64 {
    0.1
}

fn default_text_extrude() -> f64 {
    0.01
}

fn text_to_mesh_op(edit: &mut EditContext<'_>, input: TextToMeshInput) -> Result<TextMeshCreated> {
    let meta = fs::metadata(&input.font).map_err(|e| {
        Error::new(
            Code::TextInvalidFont,
            "/font",
            format!("could not stat font file {}: {e}", quoted(&input.font)),
        )
    })?;
    if meta.len() > MAX_FONT_BYTES as u64 {
        return Err(Error::new(
            Code::TextInvalidFont,
            "/font",
            format!("font file {} exceeds 64 MiB limit", quoted(&input.font)),
        ));
    }
    let font_bytes = fs::read(&input.font).map_err(|e| {
        Error::new(
            Code::TextInvalidFont,
            "/font",
            format!("could not read font file {}: {e}", quoted(&input.font)),
        )
    })?;
    let (mesh, glyphs) = text_to_mesh(
        &input.text,
        &font_bytes,
        input.size,
        input.extrude,
        input.tolerance,
    )?;
    let created = store_generated_mesh(edit, &input.mesh, mesh)?;
    Ok(TextMeshCreated {
        mesh: created.mesh,
        entity: created.entity,
        asset: created.asset,
        vertices: created.vertices,
        edges: created.edges,
        faces: created.faces,
        corners: created.corners,
        euler_characteristic: created.euler_characteristic,
        glyphs,
    })
}

// ---- volume.to_mesh ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VolumeToMeshInput {
    /// New mesh asset and entity ID.
    mesh: String,
    /// Implicit volume SDF / CSG / metaball expression tree.
    shape: VolumeNode,
    /// Grid voxel size in metres (`> 0.0`). Defaults to `0.02`.
    #[serde(default = "default_voxel_size")]
    voxel_size: f64,
    /// Extra padding around inferred bounds in metres. Defaults to `2 * voxel_size`.
    #[serde(default)]
    padding: Option<f64>,
    /// Optional explicit world-space evaluation bounds.
    #[serde(default)]
    bounds: Option<VolumeBounds>,
}

#[derive(Serialize, JsonSchema)]
struct VolumeMeshCreated {
    /// The mesh asset ID.
    mesh: String,
    /// The created scene entity ID (equal to `mesh`).
    entity: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices.
    vertices: usize,
    /// Number of edges.
    edges: usize,
    /// Number of faces.
    faces: usize,
    /// Number of corners.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
    /// Voxel grid dimensions `[nx, ny, nz]`.
    grid: [usize; 3],
}

fn default_voxel_size() -> f64 {
    0.02
}

fn volume_to_mesh_op(
    edit: &mut EditContext<'_>,
    input: VolumeToMeshInput,
) -> Result<VolumeMeshCreated> {
    let (mesh, grid) = volume_to_mesh(&input.shape, input.voxel_size, input.padding, input.bounds)?;
    let created = store_generated_mesh(edit, &input.mesh, mesh)?;
    Ok(VolumeMeshCreated {
        mesh: created.mesh,
        entity: created.entity,
        asset: created.asset,
        vertices: created.vertices,
        edges: created.edges,
        faces: created.faces,
        corners: created.corners,
        euler_characteristic: created.euler_characteristic,
        grid,
    })
}
