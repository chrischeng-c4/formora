//! The older [`MeshAsset`] as a [`Mesh`], and back.
use super::build::check_counts;
use super::ids::Ids;
use super::layers::{Column, Texts};
use super::*;
use crate::mesh::editing::Editing;
use crate::mesh::{IntegerAttributes, MeshAsset, Named, Polygon, PrimitiveRecipe};
use crate::mesh::{Triangle, UvLayout};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

/// The parts of a [`MeshAsset`] that do not belong to one element each.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AssetRest {
    pub material_slots: Vec<Option<String>>,
    pub active_material_index: usize,
    pub uv_layout: Option<UvLayout>,
    pub recipe: Option<PrimitiveRecipe>,
    pub diagnostics: Vec<String>,
    pub editing: Option<Editing>,
    pub vertex_groups: Vec<String>,
    pub vertex_weights: Option<Named<Named<f64>>>,
    /// Seams with a generated name that no stored edge has.
    pub unknown_seams: BTreeSet<String>,
}

/// What polygons and triangles have in common.
struct OldFace<'a> {
    id: &'a str,
    vertices: &'a [String],
    uvs: BTreeMap<&'a str, &'a [[f64; 2]]>,
    normals: Option<&'a [[f64; 3]]>,
    colors: Option<&'a [[f64; 4]]>,
    normal: Option<[f64; 3]>,
    slot: Option<usize>,
    smooth: bool,
}

fn uv_slices<T: AsRef<[[f64; 2]]>>(uvs: &BTreeMap<String, T>) -> BTreeMap<&str, &[[f64; 2]]> {
    if uvs.is_empty() {
        return BTreeMap::new();
    }
    uvs.iter()
        .map(|(name, uvs)| (name.as_str(), uvs.as_ref()))
        .collect()
}

/// Polygons, and then triangles.
fn old_faces(asset: &MeshAsset) -> Vec<OldFace<'_>> {
    let mut out = Vec::with_capacity(asset.polygons.len() + asset.triangles.len());
    out.extend(asset.polygons.iter().map(|(id, face)| OldFace {
        id,
        vertices: &face.vertices,
        uvs: uv_slices(&face.uv_layers),
        normals: face.corner_normals.as_deref(),
        colors: face.corner_colors.as_deref(),
        normal: face.normal,
        slot: face.material_slot,
        smooth: face.smooth,
    }));
    let has_smooth = !asset.smooth_triangles.is_empty();
    out.extend(asset.triangles.iter().map(|(id, face)| OldFace {
        id,
        vertices: &face.vertices,
        uvs: uv_slices(&face.uv_layers),
        normals: face.corner_normals.as_ref().map(|n| &n[..]),
        colors: face.corner_colors.as_ref().map(|c| &c[..]),
        normal: None,
        slot: face.material_slot,
        smooth: has_smooth && asset.smooth_triangles.contains(id),
    }));
    out
}

/// The layers of the new mesh.
struct Target(Mesh);

impl Target {
    /// Integers of the first elements of a domain, or of those from `start` on.
    fn integers(
        &mut self,
        prefix: &str,
        domain: Domain,
        start: usize,
        attributes: &Named<Named<i32>>,
    ) -> Result<()> {
        for (name, values) in &attributes.0 {
            let mut column = vec![0; self.0.places(domain)];
            // Both are in the order of the ID texts, and the attribute covers every element.
            for (place, value) in column[start..].iter_mut().zip(values.0.values()) {
                *place = i64::from(*value);
            }
            let name = format!("{prefix}:{name}");
            self.0.insert_layer(&name, domain, Column::I64(column))?;
        }
        Ok(())
    }

    /// A layer of bools, if one is true.
    fn flags(&mut self, name: &str, domain: Domain, flags: Vec<bool>) -> Result<()> {
        match flags.contains(&true) {
            true => self.0.insert_layer(name, domain, Column::Bool(flags)),
            false => Ok(()),
        }
    }

    /// Data that a face has for all of its corners or not at all.
    fn optional<'a, const N: usize>(
        &mut self,
        name: &str,
        faces: &'a [OldFace<'a>],
        column: fn(Vec<[f64; N]>) -> Column,
        of: impl Fn(&'a OldFace<'a>) -> Option<&'a [[f64; N]]>,
    ) -> Result<()> {
        if !faces.iter().any(|f| of(f).is_some()) {
            return Ok(());
        }
        let has: Vec<_> = faces.iter().map(|f| of(f).is_some()).collect();
        let mut values = Vec::with_capacity(self.0.places(Domain::Corner));
        for face in faces {
            match of(face) {
                Some(data) => values.extend_from_slice(data),
                None => values.resize(values.len() + face.vertices.len(), [0.; N]),
            }
        }
        self.0.insert_layer(name, Domain::Corner, column(values))?;
        self.has(name, has)
    }

    fn has(&mut self, name: &str, has: Vec<bool>) -> Result<()> {
        match has.contains(&false) {
            true => self.flags(&format!("has:{name}"), Domain::Face, has),
            false => Ok(()),
        }
    }
}

impl Mesh {
    pub fn from_asset(asset: &MeshAsset) -> Result<(Self, AssetRest)> {
        if let Err(error) = asset.validate() {
            return fail(ErrorCode::InvalidAsset, error.to_string());
        }
        Self::from_validated_asset(asset)
    }

    /// Converts an asset that has already passed [`MeshAsset::validate`].
    pub(crate) fn from_validated_asset(asset: &MeshAsset) -> Result<(Self, AssetRest)> {
        let faces = old_faces(asset);
        let corners = faces.iter().map(|f| f.vertices.len()).sum();
        let (vertices, edges) = (asset.vertices.len(), asset.edges.len());
        check_counts(vertices, edges, faces.len(), corners)?;

        let vertex_ids: Vec<&str> = asset.vertices.keys().map(String::as_str).collect();
        let place = |id: &String| {
            vertex_ids
                .binary_search(&id.as_str())
                .expect("the asset was validated") as u32
        };
        let mesh = Self::connect(
            asset.vertices.values().copied().collect(),
            asset
                .edges
                .values()
                .map(|e| [0, 1].map(|k| place(&e[k])))
                .collect(),
            faces.iter().map(|f| f.vertices.len() as u32).collect(),
            faces
                .iter()
                .flat_map(|f| f.vertices.iter().map(place))
                .collect(),
        );
        let mut mesh = mesh.expect("the asset was validated");
        let all_edges = mesh.places(Domain::Edge);
        // Triangles can need more edges than the asset has.
        check_counts(vertices, all_edges, faces.len(), corners)?;

        let polygons = asset.polygons.len();
        let renamed =
            |i: usize| polygons > 0 && i >= polygons && asset.polygons.contains_key(faces[i].id);
        let ids = [
            Ids::from_texts(
                Domain::Vertex,
                asset.vertices.keys().map(|id| Some(id.as_str())),
            ),
            Ids::from_texts(
                Domain::Edge,
                asset
                    .edges
                    .keys()
                    .map(|id| Some(id.as_str()))
                    .chain(std::iter::repeat_n(None, all_edges - edges)),
            ),
            Ids::from_texts(
                Domain::Face,
                (0..faces.len()).map(|i| (!renamed(i)).then_some(faces[i].id)),
            ),
        ];
        for (old, new) in mesh.ids.iter_mut().zip(ids) {
            *old = new.or_else(|message| fail(ErrorCode::LimitExceeded, message))?;
        }

        let mut target = Target(mesh);
        if faces.iter().any(|f| !f.uvs.is_empty()) {
            let uv_names: BTreeSet<&str> =
                faces.iter().flat_map(|f| f.uvs.keys().copied()).collect();
            for name in uv_names {
                let layer = format!("uv:{name}");
                target.optional(&layer, &faces, Column::Vec2, |f| f.uvs.get(name).copied())?;
            }
        }
        target.optional("normal", &faces, Column::Vec3, |f| f.normals)?;
        target.optional("color", &faces, Column::Vec4, |f| f.colors)?;
        if faces.iter().any(|f| f.normal.is_some()) {
            let normals = faces.iter().map(|f| f.normal.unwrap_or_default()).collect();
            let has = faces.iter().map(|f| f.normal.is_some()).collect();
            target
                .0
                .insert_layer("face_normal", Domain::Face, Column::Vec3(normals))?;
            target.has("face_normal", has)?;
        }
        if faces.iter().any(|f| f.slot.is_some()) {
            let slots = faces.iter().map(|f| f.slot.map_or(-1, |n| n as i64));
            let slots = Column::I64(slots.collect());
            target
                .0
                .insert_layer("material_slot", Domain::Face, slots)?;
        }
        if faces.iter().any(|f| f.smooth) {
            let smooth = faces.iter().map(|f| f.smooth).collect();
            target.flags("smooth", Domain::Face, smooth)?;
        }
        if polygons < faces.len() {
            let triangle = (0..faces.len()).map(|i| i >= polygons).collect();
            target.flags("triangle", Domain::Face, triangle)?;
        }
        if all_edges > edges {
            let implied = (0..all_edges).map(|i| i >= edges).collect();
            target.flags("implied", Domain::Edge, implied)?;
        }
        if !asset.edge_seams.is_empty() {
            let mut seams: Vec<_> = asset
                .edges
                .keys()
                .map(|e| asset.edge_seams.contains(e))
                .collect();
            seams.resize(all_edges, false);
            target.flags("seam", Domain::Edge, seams)?;
        }
        if polygons > 0 && (polygons..faces.len()).any(renamed) {
            let mut texts = Texts::new(faces.len());
            for i in (0..faces.len()).filter(|i| renamed(*i)) {
                let number = texts.number(faces[i].id);
                texts.set(i, number);
            }
            target
                .0
                .insert_layer("triangle_id", Domain::Face, Column::String(texts))?;
        }
        if let Some(integers) = &asset.integer_attributes {
            target.integers("vertex", Domain::Vertex, 0, &integers.vertices)?;
            target.integers("edge", Domain::Edge, 0, &integers.edges)?;
            target.integers("polygon", Domain::Face, 0, &integers.polygons)?;
            target.integers("triangle", Domain::Face, polygons, &integers.triangles)?;
        }

        let known = |id: &&String| asset.edges.contains_key(*id);
        let rest = AssetRest {
            material_slots: asset.material_slots.clone(),
            active_material_index: asset.active_material_index,
            uv_layout: asset.uv_layout.clone(),
            recipe: asset.recipe.clone(),
            diagnostics: asset.diagnostics.clone(),
            editing: asset.editing.clone(),
            vertex_groups: asset.vertex_groups.clone(),
            vertex_weights: asset.vertex_weights.clone(),
            unknown_seams: asset
                .edge_seams
                .iter()
                .filter(|id| !known(id))
                .cloned()
                .collect(),
        };
        Ok((target.0, rest))
    }
}

/// The layers of a mesh that have a place in the older asset.
#[derive(Default)]
struct Known<'a> {
    uvs: Vec<(&'a str, &'a [[f64; 2]])>,
    normal: Option<&'a [[f64; 3]]>,
    color: Option<&'a [[f64; 4]]>,
    face_normal: Option<&'a [[f64; 3]]>,
    material_slot: Option<&'a [i64]>,
    smooth: Option<&'a [bool]>,
    seam: Option<&'a [bool]>,
    triangle: Option<&'a [bool]>,
    implied: Option<&'a [bool]>,
    triangle_id: Option<&'a Texts>,
    /// Name of a layer to the faces that have its data.
    has: BTreeMap<&'a str, &'a [bool]>,
    vertices: Integers<'a>,
    edges: Integers<'a>,
    polygons: Integers<'a>,
    triangles: Integers<'a>,
    weights: Vec<(&'a str, &'a [[f64; 1]])>,
}

/// Attribute name, layer name and values.
type Integers<'a> = Vec<(&'a str, &'a str, &'a [i64])>;

fn refuse<T>(message: String) -> Result<T> {
    fail(ErrorCode::NotRepresentable, message)
}

impl<'a> Known<'a> {
    fn new(layers: &'a Layers) -> Result<Self> {
        use Column::*;
        use Domain::{Edge, Face, Vertex};
        let mut known = Self::default();
        for (name, (domain, column)) in layers {
            match (name.split_once(':'), domain, column) {
                (Some(("uv", uv)), Domain::Corner, Vec2(values)) => known.uvs.push((uv, values)),
                (Some(("has", of)), Face, Bool(values)) if layers.contains_key(of) => {
                    known.has.insert(of, values);
                }
                (Some(("vertex", x)), Vertex, I64(values)) => {
                    known.vertices.push((x, name, values));
                }
                (Some(("edge", x)), Edge, I64(values)) => known.edges.push((x, name, values)),
                (Some(("polygon", x)), Face, I64(values)) => {
                    known.polygons.push((x, name, values));
                }
                (Some(("triangle", x)), Face, I64(values)) => {
                    known.triangles.push((x, name, values));
                }
                (Some(("weight", group)), Vertex, F64(values)) => {
                    known.weights.push((group, values));
                }
                (None, _, _) => match (name.as_str(), domain, column) {
                    ("normal", Domain::Corner, Vec3(values)) => known.normal = Some(values),
                    ("uv", Domain::Corner, Vec2(values)) if !layers.contains_key("uv:uv") => {
                        known.uvs.push(("uv", values));
                    }
                    ("color", Domain::Corner, Vec4(values)) => known.color = Some(values),
                    ("face_normal", Face, Vec3(values)) => known.face_normal = Some(values),
                    ("material_slot", Face, I64(values)) => known.material_slot = Some(values),
                    ("smooth", Face, Bool(values)) => known.smooth = Some(values),
                    ("seam", Edge, Bool(values)) => known.seam = Some(values),
                    ("sharp", Edge, Bool(_)) => {}
                    ("triangle", Face, Bool(values)) => known.triangle = Some(values),
                    ("implied", Edge, Bool(values)) => known.implied = Some(values),
                    ("triangle_id", Face, String(texts)) => known.triangle_id = Some(texts),
                    // Sculpt mask lives in native FORMESH assets and has no legacy MeshAsset field.
                    ("sculpt_mask", Vertex, F64(_)) => {}
                    _ => return no_place(name),
                },
                _ => return no_place(name),
            }
        }
        Ok(known)
    }

    fn has(&self, layer: &str, face: usize) -> bool {
        self.has.get(layer).is_none_or(|has| has[face])
    }
}

fn no_place<T>(layer: &str) -> Result<T> {
    refuse(format!(
        "a mesh asset has no place for layer {}",
        short(layer)
    ))
}

fn flag(flags: Option<&[bool]>, place: u32) -> bool {
    flags.is_some_and(|flags| flags[place as usize])
}

/// Integers of one kind of element, given as places with their IDs.
fn old_integers(
    kind: &str,
    layers: &Integers,
    elements: &[(u32, &str)],
) -> Result<Named<Named<i32>>> {
    let mut attributes = BTreeMap::new();
    for (name, _, values) in layers {
        let mut of_name = BTreeMap::new();
        for (place, id) in elements {
            let value = values[*place as usize];
            let Ok(value) = i32::try_from(value) else {
                return refuse(format!(
                    "{kind} {id}: integer {value} of {} does not fit in 32 bits",
                    short(name)
                ));
            };
            of_name.insert(id.to_string(), value);
        }
        attributes.insert(name.to_string(), Named(of_name));
    }
    Ok(Named(attributes))
}

/// An integer that an asset has only for the other kind of face.
fn check_lost(layers: &Integers, kind: &str, faces: &[(u32, &str)]) -> Result<()> {
    for (_, layer, values) in layers {
        if let Some((_, id)) = faces.iter().find(|(f, _)| values[*f as usize] != 0) {
            let layer = short(layer);
            return refuse(format!("{kind} {id} has no place for its value of {layer}"));
        }
    }
    Ok(())
}

impl Mesh {
    pub fn to_asset(&self, rest: &AssetRest) -> Result<MeshAsset> {
        let known = Known::new(&self.layers)?;
        let ids = |domain: Domain, marks: &[u32]| -> Vec<(u32, String)> {
            let id = |slot| (slot, self.id_text(domain, slot));
            live(marks).map(id).collect()
        };
        let vertices = ids(Domain::Vertex, &self.vertex_edge);
        let mut asset = MeshAsset {
            vertices: vertices
                .iter()
                .map(|(v, id)| (id.clone(), self.positions[*v as usize]))
                .collect(),
            material_slots: rest.material_slots.clone(),
            active_material_index: rest.active_material_index,
            uv_layout: rest.uv_layout.clone(),
            recipe: rest.recipe.clone(),
            diagnostics: rest.diagnostics.clone(),
            editing: rest.editing.clone(),
            vertex_groups: rest.vertex_groups.clone(),
            vertex_weights: rest.vertex_weights.clone(),
            edge_seams: rest.unknown_seams.clone(),
            ..Default::default()
        };

        let (mut polygons, mut triangles) = (Vec::new(), Vec::new());
        let mut has_side = vec![false; self.edge_ends.len()];
        for (face, id) in ids(Domain::Face, &self.face_corner) {
            let corners: Vec<_> = self.ring(face).map(|c| c as usize).collect();
            if flag(known.triangle, face) && corners.len() == 3 {
                let id = self.add_triangle(&mut asset, &known, face, id, &corners)?;
                triangles.push((face, id));
            } else {
                for corner in &corners {
                    has_side[self.corner_edge[*corner] as usize] = true;
                }
                self.add_polygon(&mut asset, &known, face, id.clone(), &corners)?;
                polygons.push((face, id));
            }
        }
        if asset.uv_layout.is_none() && asset.polygons.values().any(|p| !p.uv_layers.is_empty()) {
            asset.uv_layout = Some(UvLayout {
                layers: known.uvs.iter().map(|(name, _)| name.to_string()).collect(),
                active: None,
            });
        }

        let mut edges = ids(Domain::Edge, &self.edge_corner);
        edges.retain(|(edge, _)| {
            let place = *edge as usize;
            let has_data = flag(known.seam, *edge)
                || known.edges.iter().any(|(_, _, values)| values[place] != 0);
            !flag(known.implied, *edge) || has_side[place] || has_data
        });
        for (edge, id) in &edges {
            let ends = self.edge_ends[*edge as usize].map(|v| self.id_text(Domain::Vertex, v));
            asset.edges.insert(id.clone(), ends);
            if flag(known.seam, *edge) {
                asset.edge_seams.insert(id.clone());
            }
        }

        fn borrowed(ids: &[(u32, String)]) -> Vec<(u32, &str)> {
            ids.iter()
                .map(|(place, id)| (*place, id.as_str()))
                .collect()
        }
        let [vertices, edges, polygons, triangles] =
            [&vertices, &edges, &polygons, &triangles].map(|ids| borrowed(ids));
        check_lost(&known.polygons, "triangle", &triangles)?;
        check_lost(&known.triangles, "polygon", &polygons)?;
        let integers = IntegerAttributes {
            vertices: old_integers("vertex", &known.vertices, &vertices)?,
            edges: old_integers("edge", &known.edges, &edges)?,
            polygons: old_integers("polygon", &known.polygons, &polygons)?,
            triangles: old_integers("triangle", &known.triangles, &triangles)?,
        };
        asset.integer_attributes = (integers != IntegerAttributes::default()).then_some(integers);
        if !known.weights.is_empty() {
            let mut weights = asset.vertex_weights.take().unwrap_or_default();
            for (group, values) in &known.weights {
                if !asset.vertex_groups.iter().any(|g| g == group) {
                    asset.vertex_groups.push((*group).to_owned());
                }
                for (place, vid) in &vertices {
                    let w = values[*place as usize][0];
                    if w != 0.0 {
                        weights
                            .0
                            .entry((*vid).to_owned())
                            .or_default()
                            .0
                            .insert((*group).to_owned(), w);
                    } else if let Some(entry) = weights.0.get_mut(*vid) {
                        entry.0.remove(*group);
                        if entry.0.is_empty() {
                            weights.0.remove(*vid);
                        }
                    }
                }
            }
            if !weights.0.is_empty() {
                asset.vertex_weights = Some(weights);
            }
        }
        // The older format has rules that a mesh does not have, for example unit normals.
        match asset.validate() {
            Ok(()) => Ok(asset),
            Err(error) => refuse(error.to_string()),
        }
    }

    /// The material slot of a face, where -1 is none.
    fn old_slot(&self, known: &Known, face: u32, id: &str) -> Result<Option<usize>> {
        match known.material_slot.map_or(-1, |s| s[face as usize]) {
            -1 => Ok(None),
            slot => match usize::try_from(slot) {
                Ok(slot) => Ok(Some(slot)),
                Err(_) => refuse(format!("face {id}: material slot {slot} does not exist")),
            },
        }
    }

    fn add_polygon(
        &self,
        asset: &mut MeshAsset,
        known: &Known,
        face: u32,
        id: String,
        corners: &[usize],
    ) -> Result<()> {
        let place = face as usize;
        let polygon = Polygon {
            vertices: corners.iter().map(|c| self.old_vertex(*c)).collect(),
            uv_layers: known
                .uvs
                .iter()
                .filter(|(name, _)| known.has(&format!("uv:{name}"), place))
                .map(|(name, uvs)| (name.to_string(), corners.iter().map(|c| uvs[*c]).collect()))
                .collect(),
            corner_normals: known
                .normal
                .filter(|_| known.has("normal", place))
                .map(|normals| corners.iter().map(|c| normals[*c]).collect()),
            corner_colors: known
                .color
                .filter(|_| known.has("color", place))
                .map(|colors| corners.iter().map(|c| colors[*c]).collect()),
            normal: known
                .face_normal
                .filter(|_| known.has("face_normal", place))
                .map(|normals| normals[place]),
            smooth: flag(known.smooth, face),
            material_slot: self.old_slot(known, face, &id)?,
        };
        asset.polygons.insert(id, polygon);
        Ok(())
    }

    /// Returns the ID of the triangle.
    fn add_triangle(
        &self,
        asset: &mut MeshAsset,
        known: &Known,
        face: u32,
        id: String,
        corners: &[usize],
    ) -> Result<String> {
        let place = face as usize;
        if known.face_normal.is_some() && known.has("face_normal", place) {
            return refuse(format!("triangle {id} has no place for a face normal"));
        }
        let corners = [corners[0], corners[1], corners[2]];
        let triangle = Triangle {
            vertices: corners.map(|c| self.old_vertex(c)),
            uv_layers: known
                .uvs
                .iter()
                .filter(|(name, _)| known.has(&format!("uv:{name}"), place))
                .map(|(name, uvs)| (name.to_string(), corners.map(|c| uvs[c])))
                .collect(),
            corner_normals: known
                .normal
                .filter(|_| known.has("normal", place))
                .map(|normals| corners.map(|c| normals[c])),
            corner_colors: known
                .color
                .filter(|_| known.has("color", place))
                .map(|colors| corners.map(|c| colors[c])),
            material_slot: self.old_slot(known, face, &id)?,
        };
        let old_id = known.triangle_id.map_or("", |t| t.text(t.places[place]));
        // A cut triangle has its old ID on both parts, and only the first one can keep it.
        let id = match old_id.is_empty() || asset.triangles.contains_key(old_id) {
            true => id,
            false => old_id.to_string(),
        };
        match asset.triangles.entry(id.clone()) {
            Entry::Vacant(entry) => entry.insert(triangle),
            Entry::Occupied(_) => return refuse(format!("two triangles have the ID {id}")),
        };
        if flag(known.smooth, face) {
            asset.smooth_triangles.insert(id.clone());
        }
        Ok(id)
    }

    fn old_vertex(&self, corner: usize) -> String {
        self.id_text(Domain::Vertex, self.corner_vertex[corner])
    }
}
