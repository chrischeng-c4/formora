//! Static USD ASCII export of a scene. See `docs/usd-export.md` for the profile.
use crate::error::Code;
use crate::evaluated::Element;
use crate::json::pointer;
use crate::mesh::MeshAsset;
use crate::operation::Registry;
use crate::scene::{EntityKind, Geometry, Scene};
use formora_core::files::same_file;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fmt::{Display, LowerExp, Write as _};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;

const OPERATION: &str = "usd.export";
/// The color of a surface without a material, as in the preview.
const PREVIEW_GRAY: [f32; 4] = [0.65, 0.68, 0.72, 1.0];
/// Indentation grows with depth, so without a limit a deep hierarchy is mostly spaces.
const MAX_INDENT: usize = 16;
static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    /// The file to write. It ends in `.usda` or `.usdz`.
    pub output: String,
    /// Entity IDs, each written with its descendants. Without it, the whole scene.
    pub ids: Option<Vec<String>>,
    /// Replace an existing output. The scene file is never replaced.
    #[serde(default)]
    pub overwrite: bool,
}

/// What the file describes. An asset that two entities use counts twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Counts {
    pub entities: usize,
    pub meshes: usize,
    pub points: usize,
    pub faces: usize,
    pub materials: usize,
    pub cameras: usize,
    pub lights: usize,
}

/// Data of the scene that the file does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    /// An entity or mesh asset ID. `None` for the scene.
    pub id: Option<String>,
    pub field: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub path: String,
    pub hint: String,
}

impl Error {
    fn new(
        code: Code,
        path: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            code: code.as_str(),
            message: message.into(),
            path: path.into(),
            hint: hint.into(),
        }
    }
}

#[derive(Debug)]
pub struct Document {
    pub text: String,
    pub counts: Counts,
    pub warnings: Vec<Warning>,
}

fn invalid_scene(message: impl Display) -> Error {
    Error::new(
        Code::SceneInvalid,
        "/scene",
        message.to_string(),
        "check the file with scene diagnose",
    )
}

// ---- values ----

trait Literal {
    fn write(&self, out: &mut String);
}

/// The shortest text that reads back as the same number. Very large and very small
/// numbers take an exponent: USD warns about a long integer literal.
fn number<T: Copy + Display + LowerExp + Into<f64>>(out: &mut String, value: T) {
    let size = value.into().abs();
    let written = if size != 0.0 && !(1e-7..1e16).contains(&size) {
        write!(out, "{value:e}")
    } else {
        write!(out, "{value}")
    };
    written.expect("a String accepts text");
}

impl Literal for f32 {
    fn write(&self, out: &mut String) {
        number(out, *self);
    }
}

impl Literal for f64 {
    fn write(&self, out: &mut String) {
        number(out, *self);
    }
}

impl Literal for usize {
    fn write(&self, out: &mut String) {
        write!(out, "{self}").expect("a String accepts text");
    }
}

impl<T: Literal, const N: usize> Literal for [T; N] {
    fn write(&self, out: &mut String) {
        out.push('(');
        for (i, value) in self.iter().enumerate() {
            if i != 0 {
                out.push_str(", ");
            }
            value.write(out);
        }
        out.push(')');
    }
}

fn text(value: &impl Literal) -> String {
    let mut out = String::new();
    value.write(&mut out);
    out
}

/// A USD string literal. USD reads exactly two hex digits after `\x`.
fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => {
                write!(out, "\\x{:02x}", u32::from(c)).expect("a String accepts text");
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The ID itself when USD accepts it. Hex is used otherwise, so that two IDs never
/// give one name: no name that is kept starts with `id_`.
fn prim_name(id: &str) -> String {
    let kept = id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !id.starts_with("id_")
        && !["Materials", "Geometry", "Camera", "Light", "Instance"].contains(&id);
    if kept { id.to_owned() } else { hex_name(id) }
}

fn hex_name(id: &str) -> String {
    let mut name = String::from("id_");
    for byte in id.bytes() {
        write!(name, "{byte:02x}").expect("a String accepts text");
    }
    name
}

/// The primvar name of a UV layer. The names that the profile uses itself are encoded.
fn layer_name(layer: &str) -> String {
    if ["st", "normals", "displayColor", "displayOpacity"].contains(&layer) {
        hex_name(layer)
    } else {
        prim_name(layer)
    }
}

/// A value that the USD schema stores as `float`.
fn single(value: f64, path: impl FnOnce() -> String) -> Result<f32, Error> {
    let rounded = value as f32;
    if rounded.is_finite() {
        Ok(rounded)
    } else {
        Err(Error::new(
            Code::UsdValueOutOfRange,
            path(),
            format!("{value:e} is too large for a USD float"),
            "make the value smaller",
        ))
    }
}

fn singles<const N: usize>(values: [f64; N], path: impl Fn() -> String) -> Result<[f32; N], Error> {
    let mut out = [0.0; N];
    for (out, value) in out.iter_mut().zip(values) {
        *out = single(value, &path)?;
    }
    Ok(out)
}

// ---- meshes ----

/// The data that a stored triangle and a polygon have in common.
struct Face<'a> {
    /// The JSON pointer below the asset.
    path: String,
    vertices: &'a [String],
    uv: BTreeMap<&'a str, &'a [[f64; 2]]>,
    corner_normals: Option<&'a [[f64; 3]]>,
    colors: Option<&'a [[f64; 4]]>,
    normal: Option<[f64; 3]>,
    slot: Option<usize>,
}

/// Stored triangles by ID, then polygons by ID.
fn faces(asset: &MeshAsset) -> Vec<Face<'_>> {
    let triangles = asset.triangles.iter().map(|(id, face)| Face {
        path: format!("triangles/{id}"),
        vertices: &face.vertices,
        uv: face
            .uv_layers
            .iter()
            .map(|(name, uv)| (name.as_str(), uv.as_slice()))
            .collect(),
        corner_normals: face.corner_normals.as_ref().map(|n| n.as_slice()),
        colors: face.corner_colors.as_ref().map(|c| c.as_slice()),
        normal: None,
        slot: face.material_slot,
    });
    let polygons = asset.polygons.iter().map(|(id, face)| Face {
        path: format!("polygons/{id}"),
        vertices: &face.vertices,
        uv: face
            .uv_layers
            .iter()
            .map(|(name, uv)| (name.as_str(), uv.as_slice()))
            .collect(),
        corner_normals: face.corner_normals.as_deref(),
        colors: face.corner_colors.as_deref(),
        normal: face.normal,
        slot: face.material_slot,
    });
    triangles.chain(polygons).collect()
}

/// The UV layers, each with whether every face has it.
fn uv_layers<'a>(faces: &[Face<'a>]) -> BTreeMap<&'a str, bool> {
    let mut count = BTreeMap::new();
    for face in faces {
        for layer in face.uv.keys() {
            *count.entry(*layer).or_insert(0) += 1;
        }
    }
    count
        .into_iter()
        .map(|(layer, count)| (layer, count == faces.len()))
        .collect()
}

/// Newell's method. It also gives the right side for a concave or uneven outline.
/// A face without area gets zero.
fn newell(points: &[DVec3]) -> DVec3 {
    // Relative to one corner, so that a face far from the origin keeps its precision.
    let origin = points[0];
    let mut sum = DVec3::ZERO;
    for (i, point) in points.iter().enumerate() {
        let a = *point - origin;
        let b = points[(i + 1) % points.len()] - origin;
        sum += DVec3::new(
            (a.y - b.y) * (a.z + b.z),
            (a.z - b.z) * (a.x + b.x),
            (a.x - b.x) * (a.y + b.y),
        );
    }
    sum.normalize_or_zero()
}

struct Mesh<'a> {
    asset_id: Option<&'a str>,
    points: Vec<[f32; 3]>,
    counts: Vec<usize>,
    indices: Vec<usize>,
    normals: Vec<[f32; 3]>,
    /// Primvar name and values.
    uv: Vec<(String, Vec<[f32; 2]>)>,
    /// One RGBA for each corner, if any face has corner colors.
    colors: Option<Vec<[f32; 4]>>,
    /// The faces of each material slot that is used.
    slots: BTreeMap<usize, Vec<usize>>,
}

/// A cube or plane. The corners are in the order of `builtin_v0…`: bit 0 of the
/// index selects +X, bit 1 +Y and bit 2 +Z.
fn primitive<'a>(id: &str, geometry: &Geometry) -> Result<Mesh<'a>, Error> {
    type Quad = ([usize; 4], [f32; 3]);
    const CUBE: [Quad; 6] = [
        ([0, 2, 3, 1], [0., 0., -1.]),
        ([4, 5, 7, 6], [0., 0., 1.]),
        ([0, 1, 5, 4], [0., -1., 0.]),
        ([2, 6, 7, 3], [0., 1., 0.]),
        ([0, 4, 6, 2], [-1., 0., 0.]),
        ([1, 3, 7, 5], [1., 0., 0.]),
    ];
    const PLANE: [Quad; 1] = [([0, 1, 3, 2], [0., 0., 1.])];
    let (size, corners, quads): ([f64; 3], usize, &[Quad]) = match geometry {
        Geometry::Cube { size } => (*size, 8, &CUBE),
        Geometry::Plane { size: [x, y] } => ([*x, *y, 0.0], 4, &PLANE),
        Geometry::Asset { .. } => unreachable!("an asset is not a primitive"),
    };
    let points = (0..corners)
        .map(|i| {
            let corner = std::array::from_fn(|axis| {
                let half = size[axis] * 0.5;
                // A plane has no height, and its points must not be -0.
                if (i >> axis) & 1 == 1 || half == 0.0 {
                    half
                } else {
                    -half
                }
            });
            singles(corner, || format!("/entities/{id}/content/geometry/size"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Mesh {
        asset_id: None,
        points,
        counts: vec![4; quads.len()],
        indices: quads.iter().flat_map(|(face, _)| *face).collect(),
        normals: quads.iter().flat_map(|(_, n)| [*n; 4]).collect(),
        uv: Vec::new(),
        colors: None,
        slots: BTreeMap::new(),
    })
}

/// `material` is the material of the entity, which replaces every slot.
fn asset_mesh<'a>(
    scene: &Scene,
    asset_id: &'a str,
    asset: &MeshAsset,
    material: Option<&str>,
) -> Result<Mesh<'a>, Error> {
    let root = format!("/mesh_assets/{asset_id}");
    let mut points = Vec::with_capacity(asset.vertices.len());
    let mut index = BTreeMap::new();
    for (i, (id, position)) in asset.vertices.iter().enumerate() {
        points.push(singles(*position, || format!("{root}/vertices/{id}"))?);
        index.insert(id.as_str(), i);
    }
    let faces = faces(asset);
    let mut mesh = Mesh {
        asset_id: Some(asset_id),
        points,
        counts: Vec::with_capacity(faces.len()),
        indices: Vec::new(),
        normals: Vec::new(),
        uv: Vec::new(),
        colors: None,
        slots: BTreeMap::new(),
    };
    let colored = faces.iter().any(|face| face.colors.is_some());
    let mut colors = Vec::new();
    for (number, face) in faces.iter().enumerate() {
        mesh.counts.push(face.vertices.len());
        mesh.indices
            .extend(face.vertices.iter().map(|v| index[v.as_str()]));
        let flat = face
            .normal
            .map(DVec3::from_array)
            .filter(|n| *n != DVec3::ZERO)
            .unwrap_or_else(|| {
                let corners: Vec<_> = face
                    .vertices
                    .iter()
                    .map(|v| DVec3::from_array(asset.vertices[v]))
                    .collect();
                newell(&corners)
            })
            .to_array();
        for corner in 0..face.vertices.len() {
            let normal = face
                .corner_normals
                .map(|normals| normals[corner])
                .filter(|normal| *normal != [0.; 3])
                .unwrap_or(flat);
            // Unit vectors or zero, so they are always in range.
            mesh.normals.push(normal.map(|n| n as f32));
        }
        if let Some(slot) = face.slot {
            mesh.slots.entry(slot).or_default().push(number);
        }
        if colored {
            match face.colors {
                Some(face) => colors.extend(face.iter().map(|c| c.map(|n| n as f32))),
                None => {
                    let base = material
                        .or_else(|| face.slot.and_then(|s| asset.material_slots[s].as_deref()))
                        .map_or(PREVIEW_GRAY, |id| {
                            scene.materials[id].base_color.map(|n| n as f32)
                        });
                    colors.extend(std::iter::repeat_n(base, face.vertices.len()));
                }
            }
        }
    }
    mesh.colors = colored.then_some(colors);

    let complete: Vec<_> = uv_layers(&faces)
        .into_iter()
        .filter_map(|(layer, complete)| complete.then_some(layer))
        .collect();
    let active = asset
        .uv_layout
        .as_ref()
        .and_then(|layout| layout.active.as_deref())
        .or_else(|| complete.first().copied());
    for layer in complete {
        let mut values = Vec::new();
        for face in &faces {
            for uv in face.uv[layer] {
                values.push(singles(*uv, || {
                    pointer(&format!("{root}/{}/uv_layers", face.path), layer)
                })?);
            }
        }
        let is_active = active == Some(layer);
        // The active layer `st` needs no second primvar with an encoded name.
        if !(is_active && layer == "st") {
            mesh.uv.push((layer_name(layer), values.clone()));
        }
        if is_active {
            mesh.uv.push(("st".into(), values));
        }
    }
    Ok(mesh)
}

/// The material slots that a face uses.
fn used_slots(asset: &MeshAsset) -> BTreeSet<usize> {
    let triangles = asset.triangles.values().map(|face| face.material_slot);
    let polygons = asset.polygons.values().map(|face| face.material_slot);
    triangles.chain(polygons).flatten().collect()
}

// ---- selection ----

/// The elements of the file as a forest. The roots are placed in world space.
struct Selection<'a> {
    roots: Vec<&'a str>,
    children: BTreeMap<&'a str, Vec<&'a str>>,
    all: BTreeSet<&'a str>,
}

type Elements = BTreeMap<String, Element>;

/// Whether the element is a copy that an instance makes: no authored ID has a `/`.
fn is_copy(id: &str) -> bool {
    id.contains('/')
}

fn select<'a>(elements: &'a Elements, ids: Option<&[String]>) -> Result<Selection<'a>, Error> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, element) in elements {
        if let Some(parent) = &element.parent {
            children.entry(parent).or_default().push(id);
        }
    }
    let roots: Vec<&str> = match ids {
        None => elements
            .iter()
            .filter(|(_, element)| element.parent.is_none())
            .map(|(id, _)| id.as_str())
            .collect(),
        Some([]) => {
            return Err(Error::new(
                Code::UsdInvalidRequest,
                "/ids",
                "the list of entity IDs is empty",
                "name an entity, or leave ids out to export the whole scene",
            ));
        }
        Some(ids) => {
            let mut named = BTreeSet::new();
            for (i, id) in ids.iter().enumerate() {
                // The names are entity IDs, so a copy cannot be named by itself.
                let Some((id, _)) = elements.get_key_value(id).filter(|_| !is_copy(id)) else {
                    return Err(Error::new(
                        Code::EntityNotFound,
                        format!("/ids/{i}"),
                        format!("entity {} does not exist", crate::error::quoted(id)),
                        "list the entities with scene inspect",
                    ));
                };
                named.insert(id.as_str());
            }
            let below_another = |id: &str| {
                let mut parent = elements[id].parent.as_deref();
                while let Some(id) = parent {
                    if named.contains(id) {
                        return true;
                    }
                    parent = elements[id].parent.as_deref();
                }
                false
            };
            named
                .iter()
                .copied()
                .filter(|id| !below_another(id))
                .collect()
        }
    };
    let mut all = BTreeSet::new();
    let mut open = roots.clone();
    while let Some(id) = open.pop() {
        all.insert(id);
        open.extend(children.get(id).into_iter().flatten());
    }
    Ok(Selection {
        roots,
        children,
        all,
    })
}

/// A mesh asset with the materials of the entities that use it. `None` stands for an entity
/// that keeps the slot materials.
struct UsedAsset<'a> {
    mesh: &'a MeshAsset,
    materials: BTreeSet<Option<&'a str>>,
}

/// The mesh assets of the entities `ids`. A mesh can be shared by many entities, so work on
/// it starts here and is done once.
type UsedAssets<'a> = BTreeMap<&'a str, UsedAsset<'a>>;

/// Reads the meshes that nobody has read yet. `data` has the meshes and materials.
fn used_assets<'a>(
    data: &'a Scene,
    elements: &'a Elements,
    ids: &BTreeSet<&str>,
) -> Result<UsedAssets<'a>, Error> {
    let mut used = UsedAssets::new();
    for id in ids {
        if let EntityKind::Mesh {
            geometry: Geometry::Asset { id: asset },
            material,
        } = &elements[*id].content
        {
            let used = match used.entry(asset.as_str()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(UsedAsset {
                    mesh: data.mesh(asset).map_err(|error| match error.code {
                        Code::SceneInvalid => invalid_scene(error.message),
                        _ => Error::new(error.code, error.path, error.message, error.hint),
                    })?,
                    materials: BTreeSet::new(),
                }),
            };
            used.materials.insert(material.as_deref());
        }
    }
    Ok(used)
}

/// The IDs of the materials that the meshes of the elements `ids` bind.
fn bound_materials<'a>(
    elements: &'a Elements,
    ids: &BTreeSet<&str>,
    used: &UsedAssets<'a>,
) -> BTreeSet<&'a str> {
    let mut bound = BTreeSet::new();
    for id in ids {
        if let EntityKind::Mesh { material, .. } = &elements[*id].content {
            bound.extend(material.as_deref());
        }
    }
    for UsedAsset { mesh, materials } in used.values() {
        if materials.contains(&None) {
            let asset = *mesh;
            let slots = used_slots(asset).into_iter();
            bound.extend(slots.filter_map(|slot| asset.material_slots[slot].as_deref()));
        }
    }
    bound
}

// ---- warnings ----

#[derive(Default)]
struct Warnings(BTreeMap<(Option<String>, &'static str), Warning>);

impl Warnings {
    fn add(&mut self, code: Code, id: Option<&str>, field: &'static str, message: &str) {
        let id = id.map(str::to_owned);
        self.0.insert(
            (id.clone(), field),
            Warning {
                code: code.as_str(),
                id,
                field,
                message: message.to_owned(),
            },
        );
    }

    fn ignored(&mut self, id: Option<&str>, field: &'static str, message: &str) {
        self.add(Code::UsdIgnored, id, field, message);
    }
}

/// Whether `object_context` holds more than the value that moves entities.
fn has_other_object_state(context: &Value) -> bool {
    let only = |value: &Value, key: &str| {
        value
            .as_object()
            .is_some_and(|map| map.keys().all(|k| k == key))
    };
    !(only(context, "states")
        && context.get("states").is_none_or(|states| {
            states
                .as_object()
                .is_some_and(|map| map.values().all(|s| only(s, "parent_inverse")))
        }))
}

fn warnings(
    scene: &Scene,
    elements: &Elements,
    selection: &Selection<'_>,
    used: &UsedAssets<'_>,
    whole: bool,
) -> Vec<Warning> {
    let mut found = Warnings::default();
    if scene.time_seconds != 0.0 {
        found.ignored(
            None,
            "time_seconds",
            "the file holds the current pose, not the scene time",
        );
    }
    if scene.authoring_context.is_some() {
        found.ignored(None, "authoring_context", "editor state is not written");
    }
    if scene
        .object_context
        .as_ref()
        .is_some_and(has_other_object_state)
    {
        found.ignored(
            None,
            "object_context",
            "only parent_inverse has an effect; other object state is not written",
        );
    }
    if !scene.collections.is_empty() {
        found.ignored(
            None,
            "collections",
            "collections are not written; instances are written as their copies",
        );
    }
    // The entities that the file shows, by themselves or as copies.
    let shown: BTreeSet<&str> = selection
        .all
        .iter()
        .map(|id| elements[*id].entity.as_str())
        .collect();
    let exported = |id: &str| shown.contains(id);
    if let Some(camera) = scene.active_camera.as_deref().filter(|id| exported(id)) {
        found.ignored(
            Some(camera),
            "active_camera",
            "the file does not say which camera is active",
        );
    }
    for door in scene.doors.values().filter(|door| exported(&door.entity)) {
        found.ignored(
            Some(&door.entity),
            "door",
            "the current rotation is written; the door does not move",
        );
    }
    for note in &scene.annotations {
        let id = note.entity.as_deref();
        // An annotation without an entity belongs to the scene, not to a selection.
        if id.map_or(whole, exported) {
            found.ignored(id, "annotations", "annotations are not written");
        }
    }

    for element in selection.all.iter().map(|id| &elements[*id]) {
        if element.name.contains('\0') {
            found.ignored(
                Some(&element.entity),
                "name",
                "USD ends a string at a NUL, so other programs read a shorter name",
            );
        }
    }

    for (id, UsedAsset { mesh, materials }) in used {
        let asset = *mesh;
        let replaced = materials.iter().any(Option::is_some);
        let shaded = faces(asset).iter().any(|face| {
            face.colors.is_some()
                && (replaced || face.slot.is_some_and(|s| asset.material_slots[s].is_some()))
        });
        if shaded {
            found.add(
                Code::UsdCornerColorsNotShaded,
                Some(id),
                "corner_colors",
                "the colors are in displayColor, but the USD material does not read them",
            );
        }
        let slots = used_slots(asset);
        let lost = asset.material_slots.iter().enumerate().any(|(slot, own)| {
            own.as_deref().is_some_and(|own| {
                !slots.contains(&slot) || materials.iter().flatten().any(|m| *m != own)
            })
        });
        if lost {
            found.ignored(
                Some(id),
                "material_slots",
                "a slot material that no face uses, or that an entity material replaces, is not written",
            );
        }
        asset_warnings(&mut found, id, asset);
    }
    if whole {
        for id in scene.mesh_assets.keys() {
            if !used.contains_key(id.as_str()) {
                found.ignored(
                    Some(id),
                    "mesh_asset",
                    "no entity uses the mesh, so it is not written",
                );
            }
        }
    }
    found.0.into_values().collect()
}

fn asset_warnings(found: &mut Warnings, id: &str, asset: &MeshAsset) {
    let mut ignored = |present: bool, field, message| {
        if present {
            found.ignored(Some(id), field, message);
        }
    };
    ignored(
        asset.recipe.is_some(),
        "recipe",
        "the mesh is written, not how it was made",
    );
    ignored(
        asset.editing.is_some(),
        "editing",
        "selection and visibility state is not written",
    );
    ignored(
        !asset.diagnostics.is_empty(),
        "diagnostics",
        "generator codes are not written",
    );
    ignored(
        !asset.vertex_groups.is_empty(),
        "vertex_groups",
        "vertex groups are not written",
    );
    ignored(
        asset.vertex_weights.is_some(),
        "vertex_weights",
        "vertex weights are not written",
    );
    ignored(
        !asset.edge_seams.is_empty(),
        "edge_seams",
        "edge seams are not written",
    );
    ignored(
        asset.integer_attributes.is_some(),
        "integer_attributes",
        "integer attributes are not written",
    );
    ignored(
        !asset.smooth_triangles.is_empty(),
        "smooth_triangles",
        "the smooth flag of triangles is not written",
    );
    ignored(
        asset.active_material_index != 0,
        "active_material_index",
        "the active material slot is not written",
    );
    let faces = faces(asset);
    let side = |a, b| if a < b { (a, b) } else { (b, a) };
    let sides: BTreeSet<_> = faces
        .iter()
        .flat_map(|face| {
            let next = face.vertices.iter().cycle().skip(1);
            face.vertices.iter().zip(next).map(|(a, b)| side(a, b))
        })
        .collect();
    ignored(
        asset
            .edges
            .values()
            .any(|[a, b]| !sides.contains(&side(a, b))),
        "edges",
        "edges that are not the side of a face are not written",
    );
    ignored(
        asset
            .polygons
            .values()
            .any(|p| p.smooth && p.corner_normals.is_none()),
        "smooth",
        "a smooth polygon without corner normals is written flat",
    );
    ignored(
        uv_layers(&faces).values().any(|complete| !complete),
        "uv_layers",
        "a UV layer that is not on every face is not written",
    );
}

// ---- text ----

struct Writer {
    out: String,
    max_bytes: usize,
    depth: usize,
    counts: Counts,
}

impl Writer {
    fn check(&self) -> Result<(), Error> {
        if self.out.len() <= self.max_bytes {
            return Ok(());
        }
        Err(Error::new(
            Code::LimitExceeded,
            "/output",
            format!("the file would be larger than {} bytes", self.max_bytes),
            "export fewer entities with ids",
        ))
    }

    fn indent(&mut self) {
        for _ in 0..self.depth.min(MAX_INDENT) {
            self.out.push_str("    ");
        }
    }

    fn line(&mut self, line: &str) -> Result<(), Error> {
        self.indent();
        self.out.push_str(line);
        self.out.push('\n');
        self.check()
    }

    fn open(&mut self, kind: &str, name: &str, api: Option<&str>) -> Result<(), Error> {
        match api {
            Some(api) => {
                self.line(&format!("def {kind} \"{name}\" ("))?;
                self.line(&format!("    prepend apiSchemas = [\"{api}\"]"))?;
                self.line(")")?;
            }
            None => self.line(&format!("def {kind} \"{name}\""))?,
        }
        self.line("{")?;
        self.depth += 1;
        Ok(())
    }

    fn close(&mut self) -> Result<(), Error> {
        self.depth -= 1;
        self.line("}")
    }

    fn value(&mut self, declaration: &str, value: &impl Literal) -> Result<(), Error> {
        self.line(&format!("{declaration} = {}", text(value)))
    }

    /// One array attribute. The size is checked for each element, because one mesh
    /// can be most of the file.
    fn array<T: Literal>(
        &mut self,
        declaration: &str,
        values: &[T],
        face_varying: bool,
    ) -> Result<(), Error> {
        self.indent();
        self.out.push_str(declaration);
        self.out.push_str(" = [");
        for (i, value) in values.iter().enumerate() {
            if i != 0 {
                self.out.push_str(", ");
            }
            value.write(&mut self.out);
            self.check()?;
        }
        if face_varying {
            self.out.push_str("] (\n");
            self.indent();
            self.out.push_str("    interpolation = \"faceVarying\"\n");
            self.indent();
            self.out.push_str(")\n");
        } else {
            self.out.push_str("]\n");
        }
        self.check()
    }

    fn binding(&mut self, material: &str) -> Result<(), Error> {
        self.line(&format!(
            "rel material:binding = </Formora/Materials/{}>",
            prim_name(material)
        ))
    }

    fn materials(&mut self, scene: &Scene, ids: &BTreeSet<&str>) -> Result<(), Error> {
        self.open("Scope", "Materials", None)?;
        let by_name: BTreeMap<_, _> = ids.iter().map(|id| (prim_name(id), *id)).collect();
        for (name, id) in by_name {
            let material = &scene.materials[id];
            let mut diffuse = [
                material.base_color[0],
                material.base_color[1],
                material.base_color[2],
            ];
            let mut opacity = material.base_color[3];
            let mut metallic = material.metallic;
            let mut roughness = material.roughness;
            let mut extra_ior: Option<f64> = None;
            let mut extra_emission: Option<[f64; 3]> = None;

            if scene.material_graphs.contains_key(id) {
                if let Ok(resolved) = formora_core::material_graph::resolve_material(
                    &scene.materials,
                    &scene.material_graphs,
                    id,
                ) {
                    let extract = |node_id: Option<&str>| -> Option<
                        formora_core::material_graph::ParamValue,
                    > {
                        let nid = node_id?;
                        let node = resolved.graph.nodes.get(nid)?;
                        match node.node_type.as_str() {
                            "constant" => node.params.get("value").and_then(|v| {
                                formora_core::material_graph::ParamValue::from_json(v, "").ok()
                            }),
                            "param" => {
                                let pname = node.params.get("name")?.as_str()?;
                                resolved.params.get(pname).cloned()
                            }
                            _ => None,
                        }
                    };
                    if let Some(val) = extract(resolved.graph.outputs.base_color.as_deref()) {
                        if let Some(formora_core::material_graph::ParamValue::Vec3(rgb)) =
                            val.coerce_to(formora_core::material_graph::ValueType::Vec3)
                        {
                            diffuse = rgb.map(|v| v.clamp(0.0, 1.0));
                        }
                    }
                    if let Some(formora_core::material_graph::ParamValue::Float(a)) =
                        extract(resolved.graph.outputs.opacity.as_deref())
                    {
                        opacity = a.clamp(0.0, 1.0);
                    }
                    if let Some(formora_core::material_graph::ParamValue::Float(m)) =
                        extract(resolved.graph.outputs.metallic.as_deref())
                    {
                        metallic = m.clamp(0.0, 1.0);
                    }
                    if let Some(formora_core::material_graph::ParamValue::Float(r)) =
                        extract(resolved.graph.outputs.roughness.as_deref())
                    {
                        roughness = r.clamp(0.0, 1.0);
                    }
                    if let Some(formora_core::material_graph::ParamValue::Float(ior)) =
                        extract(resolved.graph.outputs.ior.as_deref())
                    {
                        if ior.is_finite() && ior > 0.0 {
                            extra_ior = Some(ior);
                        }
                    }
                    if let Some(val) = extract(resolved.graph.outputs.emission.as_deref()) {
                        if let Some(formora_core::material_graph::ParamValue::Vec3(rgb)) =
                            val.coerce_to(formora_core::material_graph::ValueType::Vec3)
                        {
                            if rgb.iter().all(|v| v.is_finite()) {
                                extra_emission = Some(rgb);
                            }
                        }
                    }
                }
            }

            let [r, g, b] = diffuse.map(|n| n as f32);
            let a = opacity as f32;
            self.open("Material", &name, None)?;
            self.line(&format!("custom string formora:id = {}", quoted(id)))?;
            self.line(&format!(
                "token outputs:surface.connect = </Formora/Materials/{name}/Surface.outputs:surface>"
            ))?;
            self.open("Shader", "Surface", None)?;
            self.line("uniform token info:id = \"UsdPreviewSurface\"")?;
            self.value("color3f inputs:diffuseColor", &[r, g, b])?;
            if let Some(em) = extra_emission {
                self.value("color3f inputs:emissiveColor", &em.map(|n| n as f32))?;
            }
            if let Some(ior) = extra_ior {
                self.value("float inputs:ior", &(ior as f32))?;
            }
            self.value("float inputs:metallic", &(metallic as f32))?;
            self.value("float inputs:opacity", &a)?;
            self.value("float inputs:roughness", &(roughness as f32))?;
            self.line("token outputs:surface")?;
            self.close()?;
            self.close()?;
            self.counts.materials += 1;
        }
        self.close()
    }

    fn mesh(
        &mut self,
        mesh: &Mesh<'_>,
        material: Option<&str>,
        slots: &[Option<String>],
        visible: bool,
    ) -> Result<(), Error> {
        let api = material.map(|_| "MaterialBindingAPI");
        self.open("Mesh", "Geometry", api)?;
        self.visibility(visible)?;
        if let Some(id) = mesh.asset_id {
            self.line(&format!("custom string formora:meshId = {}", quoted(id)))?;
        }
        self.line("uniform bool doubleSided = 0")?;
        if let Some(first) = mesh.points.first() {
            let extent = mesh.points.iter().fold([*first; 2], |[low, high], point| {
                [
                    std::array::from_fn(|axis| low[axis].min(point[axis])),
                    std::array::from_fn(|axis| high[axis].max(point[axis])),
                ]
            });
            self.array("float3[] extent", &extent, false)?;
        }
        self.array("int[] faceVertexCounts", &mesh.counts, false)?;
        self.array("int[] faceVertexIndices", &mesh.indices, false)?;
        if let Some(material) = material {
            self.binding(material)?;
        }
        self.array("normal3f[] normals", &mesh.normals, true)?;
        self.line("uniform token orientation = \"rightHanded\"")?;
        self.array("point3f[] points", &mesh.points, false)?;
        if let Some(colors) = &mesh.colors {
            let rgb: Vec<_> = colors.iter().map(|c| [c[0], c[1], c[2]]).collect();
            self.array("color3f[] primvars:displayColor", &rgb, true)?;
            if colors.iter().any(|c| c[3] != 1.0) {
                let alpha: Vec<_> = colors.iter().map(|c| c[3]).collect();
                self.array("float[] primvars:displayOpacity", &alpha, true)?;
            }
        }
        for (name, values) in &mesh.uv {
            self.array(&format!("texCoord2f[] primvars:{name}"), values, true)?;
        }
        if !mesh.slots.is_empty() {
            let covered: usize = mesh.slots.values().map(Vec::len).sum();
            let family = if covered == mesh.counts.len() {
                "partition"
            } else {
                "nonOverlapping"
            };
            self.line(&format!(
                "uniform token subsetFamily:materialBind:familyType = \"{family}\""
            ))?;
        }
        self.line("uniform token subdivisionScheme = \"none\"")?;
        let by_name: BTreeMap<_, _> = mesh
            .slots
            .iter()
            .map(|(slot, faces)| (format!("slot_{slot}"), (*slot, faces)))
            .collect();
        for (name, (slot, faces)) in by_name {
            let bound = material.or_else(|| slots[slot].as_deref());
            self.open("GeomSubset", &name, bound.map(|_| "MaterialBindingAPI"))?;
            self.line("uniform token elementType = \"face\"")?;
            self.line("uniform token familyName = \"materialBind\"")?;
            self.array("int[] indices", faces, false)?;
            if let Some(bound) = bound {
                self.binding(bound)?;
            }
            self.close()?;
        }
        self.close()?;
        self.counts.meshes += 1;
        self.counts.points += mesh.points.len();
        self.counts.faces += mesh.counts.len();
        Ok(())
    }

    /// Says that a hidden prim of content is not drawn. USD passes this on to the prims
    /// below, so it does not stand on the `Xform`.
    fn visibility(&mut self, visible: bool) -> Result<(), Error> {
        if visible {
            return Ok(());
        }
        self.line("token visibility = \"invisible\"")
    }

    /// The prim below an entity that holds its mesh, camera or light.
    fn content(
        &mut self,
        data: &Scene,
        used: &UsedAssets<'_>,
        element: &Element,
    ) -> Result<(), Error> {
        let id = &element.entity;
        let visible = element.visible;
        let path = |field: &str| format!("/entities/{id}/content/{field}");
        match &element.content {
            // The copies of an instance are elements of their own.
            EntityKind::Empty | EntityKind::Instance { .. } => Ok(()),
            EntityKind::Mesh { geometry, material } => {
                let material = material.as_deref();
                match geometry {
                    Geometry::Asset { id: asset_id } => {
                        let asset = used[asset_id.as_str()].mesh;
                        let mesh = asset_mesh(data, asset_id, asset, material)?;
                        self.mesh(&mesh, material, &asset.material_slots, visible)
                    }
                    _ => self.mesh(&primitive(id, geometry)?, material, &[], visible),
                }
            }
            EntityKind::Camera {
                vertical_fov_degrees,
                near,
                far,
            } => {
                let near = single(*near, || path("near"))?;
                let far = single(*far, || path("far"))?;
                // Half of the 24 mm aperture, over the tangent of half the angle.
                let focal = 12.0 / (vertical_fov_degrees.to_radians() * 0.5).tan();
                let focal = single(focal, || path("vertical_fov_degrees"))?;
                self.open("Camera", "Camera", None)?;
                self.visibility(visible)?;
                self.value("float2 clippingRange", &[near, far])?;
                self.value("float focalLength", &focal)?;
                self.line("float horizontalAperture = 36")?;
                self.line("token projection = \"perspective\"")?;
                self.line("float verticalAperture = 24")?;
                self.counts.cameras += 1;
                self.close()
            }
            EntityKind::Light { color, intensity } => {
                let color = singles(*color, || path("color"))?;
                let intensity = single(*intensity, || path("intensity"))?;
                self.open("SphereLight", "Light", None)?;
                self.visibility(visible)?;
                self.value("color3f inputs:color", &color)?;
                self.value("float inputs:intensity", &intensity)?;
                self.line("float inputs:radius = 0")?;
                self.line("bool treatAsPoint = 1")?;
                self.counts.lights += 1;
                self.close()
            }
        }
    }

    /// Opens the `Xform` of an element. The caller writes what is below and closes it.
    fn entity(
        &mut self,
        name: &str,
        id: &str,
        element: &Element,
        matrix: DMat4,
    ) -> Result<(), Error> {
        self.open("Xform", name, None)?;
        self.line(&format!("custom string formora:id = {}", quoted(id)))?;
        self.line(&format!(
            "custom string formora:name = {}",
            quoted(&element.name)
        ))?;
        // USD multiplies row vectors, so its rows are the columns of this matrix.
        let rows = matrix.to_cols_array_2d();
        self.line(&format!(
            "matrix4d xformOp:transform = ({}, {}, {}, {})",
            text(&rows[0]),
            text(&rows[1]),
            text(&rows[2]),
            text(&rows[3])
        ))?;
        self.line("uniform token[] xformOpOrder = [\"xformOp:transform\"]")?;
        self.counts.entities += 1;
        Ok(())
    }
}

/// A step of the walk. It uses a stack, because a hierarchy can be deep.
enum Step<'a> {
    Materials,
    /// An element and whether it is placed in world space.
    Entity(&'a str, bool),
    /// The copies of an instance.
    Instance(&'a str),
    Content(&'a str),
    Close,
}

/// The export reads the evaluated scene, so its errors are those of an evaluation.
fn not_evaluated(error: crate::error::Error) -> Error {
    match error.code {
        Code::SceneInvalid => invalid_scene(error.message),
        code => Error::new(code, "", error.message, error.hint),
    }
}

/// The USD text of the whole scene, or of the entities `ids` with their descendants.
pub fn document(
    scene: &Scene,
    ids: Option<&[String]>,
    max_bytes: usize,
) -> Result<Document, Error> {
    evaluated_document(&Registry::new(), scene, ids, max_bytes)
}

/// [`document`] with the evaluators of `registry`.
fn evaluated_document(
    registry: &Registry,
    scene: &Scene,
    ids: Option<&[String]>,
    max_bytes: usize,
) -> Result<Document, Error> {
    let evaluated = registry.evaluate(scene).map_err(not_evaluated)?;
    let elements = &evaluated.elements;
    let meshes = evaluated.meshes.iter();
    // The meshes and materials alone, so that a mesh is read and checked as one of a scene.
    let data = Scene {
        materials: evaluated.materials.clone(),
        material_graphs: evaluated.material_graphs.clone(),
        mesh_assets: meshes
            .map(|(id, mesh)| (id.clone(), mesh.mesh.clone()))
            .collect(),
        ..Scene::default()
    };
    let selection = select(elements, ids)?;
    let whole = ids.is_none();

    let used = used_assets(&data, elements, &selection.all)?;
    let materials = if whole {
        data.materials.keys().map(String::as_str).collect()
    } else {
        bound_materials(elements, &selection.all, &used)
    };

    let mut writer = Writer {
        out: "#usda 1.0\n(\n    defaultPrim = \"Formora\"\n    metersPerUnit = 1\n    upAxis = \"Z\"\n)\n\n".into(),
        max_bytes,
        depth: 0,
        counts: Counts::default(),
    };
    writer.open("Xform", "Formora", None)?;
    let mut top: BTreeMap<_, _> = selection
        .roots
        .iter()
        .map(|id| (prim_name(id), Step::Entity(id, true)))
        .collect();
    if !materials.is_empty() {
        top.insert("Materials".into(), Step::Materials);
    }
    let mut stack = vec![(String::new(), Step::Close)];
    // Last first, so that the stack gives the prims of one level in name order.
    stack.extend(top.into_iter().rev());
    while let Some((name, step)) = stack.pop() {
        let children = |id: &str| selection.children.get(id).into_iter().flatten().copied();
        match step {
            Step::Materials => writer.materials(&data, &materials)?,
            Step::Content(id) => writer.content(&data, &used, &elements[id])?,
            Step::Close => writer.close()?,
            Step::Entity(id, root) => {
                let element = &elements[id];
                let matrix = if root {
                    element.world_matrix()
                } else {
                    element.local_matrix()
                };
                writer.entity(&name, id, element, matrix)?;
                // The copies of an instance stand one level further down.
                let mut below: BTreeMap<_, _> = children(id)
                    .filter(|child| !is_copy(child))
                    .map(|child| (prim_name(child), Step::Entity(child, false)))
                    .collect();
                let content = match element.content {
                    EntityKind::Empty => None,
                    EntityKind::Mesh { .. } => Some(("Geometry", Step::Content(id))),
                    EntityKind::Camera { .. } => Some(("Camera", Step::Content(id))),
                    EntityKind::Light { .. } => Some(("Light", Step::Content(id))),
                    EntityKind::Instance { .. } => Some(("Instance", Step::Instance(id))),
                };
                if let Some((content, step)) = content {
                    below.insert(content.into(), step);
                }
                stack.push((String::new(), Step::Close));
                stack.extend(below.into_iter().rev());
            }
            Step::Instance(id) => {
                writer.open("Xform", "Instance", None)?;
                let copies: BTreeMap<_, _> = children(id)
                    .filter(|child| is_copy(child))
                    .map(|child| {
                        let name = prim_name(&elements[child].entity);
                        (name, Step::Entity(child, false))
                    })
                    .collect();
                stack.push((String::new(), Step::Close));
                stack.extend(copies.into_iter().rev());
            }
        }
    }
    Ok(Document {
        warnings: warnings(scene, elements, &selection, &used, whole),
        text: writer.out,
        counts: writer.counts,
    })
}

// ---- files ----

fn output_exists() -> Error {
    Error::new(
        Code::UsdOutputExists,
        "/output",
        "the output exists",
        "choose another name, or set overwrite to true",
    )
}

fn write_failed(error: io::Error) -> Error {
    Error::new(
        Code::UsdWriteFailed,
        "/output",
        format!("cannot write the output: {error}"),
        "name a file in a folder that exists and that you can write",
    )
}

/// Writes next to the target and then moves, so that the target is old or new, never
/// part of a file.
fn write_atomic(output: &Path, bytes: &[u8], overwrite: bool) -> Result<(), Error> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = parent.join(format!(
        ".formora-usd-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(write_failed)?;
    let moved = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if overwrite {
            fs::rename(&temporary, output)
        } else {
            // A link fails if another process made the target in the meantime.
            fs::hard_link(&temporary, output)
        }
    })();
    if !overwrite || moved.is_err() {
        // Best effort: the result of the export does not depend on it.
        let _ = fs::remove_file(&temporary);
    }
    moved.map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists if !overwrite => output_exists(),
        _ => write_failed(e),
    })
}

/// The file that an export wrote.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Exported {
    #[serde(flatten)]
    pub counts: Counts,
    /// The USD file.
    pub output: String,
    /// The size of the file.
    pub bytes: usize,
    /// SHA-256 of the file, as lowercase hexadecimal digits.
    pub sha256: String,
}

/// Writes the file for a scene, with the evaluators of `registry`. `source` is where the
/// scene is saved, if it is.
pub fn write(
    registry: &Registry,
    scene: &Scene,
    source: Option<&Path>,
    request: &ExportRequest,
) -> Result<(Exported, Vec<Warning>), Error> {
    let output = Path::new(&request.output);
    let is_usda = request.output.ends_with(".usda");
    let is_usdz = request.output.ends_with(".usdz");
    if !is_usda && !is_usdz {
        return Err(Error::new(
            Code::UsdUnsupportedFormat,
            "/output",
            "the output does not end in .usda or .usdz",
            "name a file that ends in .usda or .usdz",
        ));
    }
    if source.is_some_and(|source| same_file(source, output)) {
        return Err(Error::new(
            Code::UsdOutputIsSource,
            "/output",
            "the output is the scene file",
            "choose another name; the scene file is never replaced",
        ));
    }
    // A link to nothing also counts: it is something that would be replaced.
    if !request.overwrite && output.symlink_metadata().is_ok() {
        return Err(output_exists());
    }
    let ids = request.ids.as_deref();
    let document = evaluated_document(registry, scene, ids, MAX_OUTPUT_BYTES)?;
    let bytes: Vec<u8> = if is_usdz {
        // Fixed root layer name keeps repeated exports bit-identical regardless of output filename.
        formora_io::usd::usdz::write_usdz(&[("scene.usda", document.text.as_bytes())])
            .map_err(|e| Error::new(e.code, e.path, e.message, e.hint))?
    } else {
        document.text.as_bytes().to_vec()
    };
    write_atomic(output, &bytes, request.overwrite)?;
    let exported = Exported {
        counts: document.counts,
        output: request.output.clone(),
        bytes: bytes.len(),
        sha256: format!("{:x}", Sha256::digest(&bytes)),
    };
    Ok((exported, document.warnings))
}

fn failure(error: Error) -> Value {
    json!({"ok": false, "operation": OPERATION, "error": error})
}

/// Writes the file for a scene that was read from `source`, and returns the result
/// document. The scene file does not change.
pub fn export(scene: &Scene, source: &Path, request: &ExportRequest) -> Value {
    match write(&Registry::new(), scene, Some(source), request) {
        Ok((exported, warnings)) => json!({
            "ok": true,
            "operation": OPERATION,
            "revision": scene.revision,
            "changes": {},
            "result": exported,
            "warnings": warnings,
        }),
        Err(error) => failure(error),
    }
}

/// [`export`] of a scene file. It takes no lock: reading does not need one.
pub fn export_file(source: &Path, request: &ExportRequest) -> Value {
    let scene = fs::read(source)
        .map_err(|e| {
            // Only the old command has this code.
            Error {
                code: "scene.unreadable",
                message: format!("cannot read the scene: {e}"),
                path: "/scene".into(),
                hint: "name a scene file that exists and that you can read".into(),
            }
        })
        .and_then(|bytes| serde_json::from_slice::<Scene>(&bytes).map_err(invalid_scene));
    match scene {
        Ok(scene) => export(&scene, source, request),
        Err(error) => failure(error),
    }
}
