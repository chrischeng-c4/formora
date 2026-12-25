//! Reference and value checks. Every error names the element that is wrong.
use super::editing::{Component, Editing, Elements, FaceRef};
use super::{IntegerAttributes, MAX_POLYGON_CORNERS, MeshAsset, Named, valid_name};
use crate::scene::{Result, valid_id};
use crate::scene::{SceneError, fail};
use std::collections::{BTreeMap, BTreeSet};

fn unit_or_zero(n: &[f64; 3]) -> bool {
    let length_squared = n.iter().map(|x| x * x).sum::<f64>();
    // A tiny nonzero normal has the square zero, but it is not a zero normal.
    n.iter().all(|x| *x == 0.) || (length_squared - 1.).abs() <= 1e-6
}

fn unit_range(values: &[f64]) -> bool {
    values.iter().all(|v| (0.0..=1.0).contains(v))
}

/// Saved scenes can name a triangle side that has no stored edge. The name is a
/// digest of the side, so it cannot be traced back to one.
fn generated_edge(asset: &MeshAsset, id: &str) -> bool {
    !asset.triangles.is_empty()
        && id
            .strip_prefix("edge_")
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn has_edge(asset: &MeshAsset, id: &str) -> bool {
    asset.edges.contains_key(id) || generated_edge(asset, id)
}

/// The data that a polygon and a triangle have in common, one item for each corner.
struct Face<'a, V, U, N, C> {
    kind: &'a str,
    id: &'a str,
    vertices: &'a [V],
    uv_layers: &'a BTreeMap<String, U>,
    corner_normals: Option<&'a N>,
    corner_colors: Option<&'a C>,
    material_slot: Option<usize>,
}

impl<V, U, N, C> Face<'_, V, U, N, C>
where
    V: AsRef<str>,
    U: AsRef<[[f64; 2]]>,
    N: AsRef<[[f64; 3]]>,
    C: AsRef<[[f64; 4]]>,
{
    fn validate(&self, asset: &MeshAsset, layout: Option<&BTreeSet<&str>>) -> Result<()> {
        let (kind, id) = (self.kind, self.id);
        let count = self.vertices.len();
        if count == 3 {
            let v0 = self.vertices[0].as_ref();
            if !asset.vertices.contains_key(v0) {
                return fail(format!("{kind} {id}: unknown vertex {v0}"));
            }
            let v1 = self.vertices[1].as_ref();
            if !asset.vertices.contains_key(v1) {
                return fail(format!("{kind} {id}: unknown vertex {v1}"));
            }
            if v1 == v0 {
                return fail(format!("{kind} {id}: vertex {v1} is used more than once"));
            }
            let v2 = self.vertices[2].as_ref();
            if !asset.vertices.contains_key(v2) {
                return fail(format!("{kind} {id}: unknown vertex {v2}"));
            }
            if v2 == v0 || v2 == v1 {
                return fail(format!("{kind} {id}: vertex {v2} is used more than once"));
            }
        } else {
            let mut seen = BTreeSet::new();
            for vertex in self.vertices {
                let vertex = vertex.as_ref();
                if !asset.vertices.contains_key(vertex) {
                    return fail(format!("{kind} {id}: unknown vertex {vertex}"));
                }
                if !seen.insert(vertex) {
                    return fail(format!(
                        "{kind} {id}: vertex {vertex} is used more than once"
                    ));
                }
            }
        }
        if let Some(slot) = self.material_slot {
            if slot >= asset.material_slots.len() {
                return fail(format!("{kind} {id}: material slot {slot} does not exist"));
            }
        }
        for (name, uvs) in self.uv_layers {
            let uvs = uvs.as_ref();
            if !valid_name(name) {
                return fail(format!("{kind} {id}: UV layer names need 1 to 128 bytes"));
            }
            if uvs.len() != count || !uvs.iter().flatten().all(|n| n.is_finite()) {
                return fail(format!(
                    "{kind} {id}: UV layer {name} needs {count} finite [u, v] pairs"
                ));
            }
        }
        if let Some(layout) = layout {
            if !(self.uv_layers.is_empty() && layout.is_empty()) {
                let names: BTreeSet<_> = self.uv_layers.keys().map(String::as_str).collect();
                if let Some(name) = names.symmetric_difference(layout).next() {
                    return fail(format!(
                        "{kind} {id}: UV layer {name} must be in both the face and uv_layout"
                    ));
                }
            }
        }
        if let Some(normals) = self.corner_normals {
            let normals = normals.as_ref();
            if normals.len() != count || !normals.iter().all(unit_or_zero) {
                return fail(format!(
                    "{kind} {id}: corner_normals needs {count} unit or zero vectors"
                ));
            }
        }
        if let Some(colors) = self.corner_colors {
            let colors = colors.as_ref();
            if colors.len() != count || !colors.iter().all(|c| unit_range(c)) {
                return fail(format!(
                    "{kind} {id}: corner_colors needs {count} RGBA colors from 0 to 1"
                ));
            }
        }
        Ok(())
    }
}

impl MeshAsset {
    pub fn validate(&self) -> Result<()> {
        for (id, position) in &self.vertices {
            if !valid_id(id) || !position.iter().all(|n| n.is_finite()) {
                return fail(format!("vertex {id}: needs a valid ID and finite numbers"));
            }
        }
        let layout = self.validate_uv_layout()?;
        self.validate_faces(layout.as_ref())?;
        let slots = self.material_slots.len();
        // Without slots, index 0 means that no slot is active.
        if self.active_material_index >= slots.max(1) {
            return fail(format!(
                "active_material_index {} is outside the {slots} material slots",
                self.active_material_index
            ));
        }
        self.validate_vertex_groups()?;
        for id in &self.edge_seams {
            if !has_edge(self, id) {
                return fail(format!("edge_seams: unknown edge {id}"));
            }
        }
        for id in &self.smooth_triangles {
            if !self.triangles.contains_key(id) {
                return fail(format!("smooth_triangles: unknown triangle {id}"));
            }
        }
        if let Some(attributes) = &self.integer_attributes {
            attributes.validate(self)?;
        }
        if let Some(editing) = &self.editing {
            editing.validate(self)?;
        }
        if let Some(recipe) = &self.recipe {
            if !recipe.primitive.get("kind").is_some_and(|k| k.is_string()) {
                return fail("recipe: primitive needs a kind");
            }
        }
        for code in &self.diagnostics {
            if !valid_id(code) {
                return fail(format!("diagnostics: invalid code {code:?}"));
            }
        }
        Ok(())
    }

    fn validate_uv_layout(&self) -> Result<Option<BTreeSet<&str>>> {
        let Some(layout) = &self.uv_layout else {
            return Ok(None);
        };
        let mut names = BTreeSet::new();
        for name in &layout.layers {
            if !valid_name(name) || !names.insert(name.as_str()) {
                return fail(format!("uv_layout: empty, long or repeated layer {name:?}"));
            }
        }
        match &layout.active {
            Some(active) if !names.contains(active.as_str()) => {
                fail(format!("uv_layout: unknown active layer {active}"))
            }
            _ => Ok(Some(names)),
        }
    }

    fn validate_faces(&self, layout: Option<&BTreeSet<&str>>) -> Result<()> {
        fn pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
            if a < b { (a, b) } else { (b, a) }
        }
        let mut edges: BTreeMap<(&str, &str), &str> = BTreeMap::new();
        for (id, [a, b]) in &self.edges {
            if !valid_id(id) {
                return fail(format!("edge {id}: invalid ID"));
            }
            if let Some(vertex) = [a, b].into_iter().find(|v| !self.vertices.contains_key(*v)) {
                return fail(format!("edge {id}: unknown vertex {vertex}"));
            }
            if a == b {
                return fail(format!("edge {id}: starts and ends at vertex {a}"));
            }
            if let Some(other) = edges.insert(pair(a, b), id) {
                return fail(format!(
                    "edge {id}: joins the same vertices as edge {other}"
                ));
            }
        }
        // Polygon UVs always need a layout. It fixes the order of the layers.
        let no_layers = BTreeSet::new();
        let polygon_layout = Some(layout.unwrap_or(&no_layers));
        for (id, polygon) in &self.polygons {
            let vertices = &polygon.vertices;
            if !valid_id(id) || vertices.len() < 3 {
                return fail(format!(
                    "polygon {id}: needs a valid ID and 3 vertices or more"
                ));
            }
            if vertices.len() > MAX_POLYGON_CORNERS {
                return fail(format!(
                    "polygon {id}: has {} vertices, the limit is {MAX_POLYGON_CORNERS}",
                    vertices.len()
                ));
            }
            Face {
                kind: "polygon",
                id,
                vertices,
                uv_layers: &polygon.uv_layers,
                corner_normals: polygon.corner_normals.as_ref(),
                corner_colors: polygon.corner_colors.as_ref(),
                material_slot: polygon.material_slot,
            }
            .validate(self, polygon_layout)?;
            for (i, a) in vertices.iter().enumerate() {
                let b = &vertices[(i + 1) % vertices.len()];
                if !edges.contains_key(&pair(a, b)) {
                    return fail(format!("polygon {id}: no edge joins vertices {a} and {b}"));
                }
            }
            if polygon.normal.is_some_and(|n| !unit_or_zero(&n)) {
                return fail(format!(
                    "polygon {id}: normal must be a unit or zero vector"
                ));
            }
        }
        for (id, triangle) in &self.triangles {
            if !valid_id(id) {
                return fail(format!("triangle {id}: invalid ID"));
            }
            Face {
                kind: "triangle",
                id,
                vertices: &triangle.vertices,
                uv_layers: &triangle.uv_layers,
                corner_normals: triangle.corner_normals.as_ref(),
                corner_colors: triangle.corner_colors.as_ref(),
                material_slot: triangle.material_slot,
            }
            .validate(self, layout)?;
        }
        Ok(())
    }

    fn validate_vertex_groups(&self) -> Result<()> {
        let mut groups = BTreeSet::new();
        for name in &self.vertex_groups {
            if !valid_name(name) || !groups.insert(name) {
                return fail(format!("empty, long or repeated vertex group {name:?}"));
            }
        }
        let Some(weights) = &self.vertex_weights else {
            return Ok(());
        };
        for (vertex, weights) in &weights.0 {
            if !self.vertices.contains_key(vertex) {
                return fail(format!("vertex_weights: unknown vertex {vertex}"));
            }
            for (group, weight) in &weights.0 {
                if !groups.contains(group) || !unit_range(&[*weight]) {
                    return fail(format!(
                        "vertex_weights: vertex {vertex} needs a known group and a weight from 0 to 1: {group}"
                    ));
                }
            }
        }
        Ok(())
    }
}

impl IntegerAttributes {
    fn validate(&self, asset: &MeshAsset) -> Result<()> {
        fn check<T>(
            domain: &str,
            layers: &Named<Named<i32>>,
            elements: &BTreeMap<String, T>,
        ) -> Result<()> {
            for (name, values) in &layers.0 {
                if !valid_name(name) {
                    return fail("integer attribute names need 1 to 128 bytes");
                }
                if let Some(id) = values.0.keys().find(|id| !elements.contains_key(*id)) {
                    return fail(format!("integer attribute {name}: unknown {domain} {id}"));
                }
                if let Some(id) = elements.keys().find(|id| !values.0.contains_key(*id)) {
                    return fail(format!(
                        "integer attribute {name}: no value for {domain} {id}"
                    ));
                }
            }
            Ok(())
        }
        check("vertex", &self.vertices, &asset.vertices)?;
        check("edge", &self.edges, &asset.edges)?;
        check("polygon", &self.polygons, &asset.polygons)?;
        check("triangle", &self.triangles, &asset.triangles)
    }
}

impl Editing {
    fn validate(&self, asset: &MeshAsset) -> Result<()> {
        let unknown = |what: String| Err(SceneError(format!("editing: unknown {what}")));
        let vertex = |id: &String| match asset.vertices.contains_key(id) {
            true => Ok(()),
            false => unknown(format!("vertex {id}")),
        };
        let edge = |id: &String| match has_edge(asset, id) {
            true => Ok(()),
            false => unknown(format!("edge {id}")),
        };
        let face = |face: &FaceRef| match face {
            FaceRef::Polygon(id) if !asset.polygons.contains_key(id) => {
                unknown(format!("polygon {id}"))
            }
            FaceRef::Triangle(id) if !asset.triangles.contains_key(id) => {
                unknown(format!("triangle {id}"))
            }
            _ => Ok(()),
        };
        if self.mode.is_empty() {
            return fail("editing: mode must name a domain");
        }
        for Elements {
            vertices,
            edges,
            faces,
        } in [&self.selected, &self.hidden]
        {
            vertices.iter().try_for_each(vertex)?;
            edges.iter().try_for_each(edge)?;
            faces.iter().try_for_each(face)?;
        }
        for component in &self.history {
            match component {
                Component::Vertex { id } => vertex(id)?,
                Component::Edge { id } => edge(id)?,
                Component::Face { face: id } => face(id)?,
            }
        }
        self.active_face.iter().try_for_each(face)?;
        let both = |what: String| fail(format!("editing: {what} is both selected and hidden"));
        if let Some(id) = self
            .selected
            .vertices
            .intersection(&self.hidden.vertices)
            .next()
        {
            return both(format!("vertex {id}"));
        }
        if let Some(id) = self.selected.edges.intersection(&self.hidden.edges).next() {
            return both(format!("edge {id}"));
        }
        if let Some(FaceRef::Polygon(id) | FaceRef::Triangle(id)) =
            self.selected.faces.intersection(&self.hidden.faces).next()
        {
            return both(format!("face {id}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{Triangle, UvLayout};

    fn base_asset() -> MeshAsset {
        MeshAsset {
            vertices: BTreeMap::from([
                ("v0".into(), [0.0, 0.0, 0.0]),
                ("v1".into(), [1.0, 0.0, 0.0]),
                ("v2".into(), [0.0, 1.0, 0.0]),
            ]),
            ..MeshAsset::default()
        }
    }

    fn triangle_with(vertices: [&str; 3]) -> Triangle {
        Triangle {
            vertices: vertices.map(String::from),
            uv_layers: BTreeMap::new(),
            corner_normals: None,
            corner_colors: None,
            material_slot: None,
        }
    }

    #[test]
    fn triangle_vertex_checks_preserve_exact_error_order_and_text() {
        for (vertices, expected) in [
            (
                ["v_missing", "v0", "v0"],
                "triangle t0: unknown vertex v_missing",
            ),
            (
                ["v0", "v0", "v_missing"],
                "triangle t0: vertex v0 is used more than once",
            ),
            (
                ["v0", "v_missing", "v0"],
                "triangle t0: unknown vertex v_missing",
            ),
            (
                ["v0", "v1", "v_missing"],
                "triangle t0: unknown vertex v_missing",
            ),
            (
                ["v0", "v1", "v0"],
                "triangle t0: vertex v0 is used more than once",
            ),
            (
                ["v0", "v1", "v1"],
                "triangle t0: vertex v1 is used more than once",
            ),
        ] {
            let mut asset = base_asset();
            asset.triangles.insert("t0".into(), triangle_with(vertices));
            let error = asset.validate().unwrap_err();
            assert_eq!(error.0, expected, "vertices={vertices:?}");
        }
    }

    #[test]
    fn uv_layout_checks_empty_and_mismatched_layers() {
        let mut empty = base_asset();
        empty.uv_layout = Some(UvLayout {
            layers: Vec::new(),
            active: None,
        });
        empty
            .triangles
            .insert("t0".into(), triangle_with(["v0", "v1", "v2"]));
        assert!(empty.validate().is_ok());

        let mut extra_on_face = base_asset();
        extra_on_face.uv_layout = Some(UvLayout {
            layers: Vec::new(),
            active: None,
        });
        let mut tri = triangle_with(["v0", "v1", "v2"]);
        tri.uv_layers
            .insert("uv0".into(), [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        extra_on_face.triangles.insert("t0".into(), tri);
        assert_eq!(
            extra_on_face.validate().unwrap_err().0,
            "triangle t0: UV layer uv0 must be in both the face and uv_layout"
        );

        let mut missing_on_face = base_asset();
        missing_on_face.uv_layout = Some(UvLayout {
            layers: vec!["uv0".into()],
            active: None,
        });
        missing_on_face
            .triangles
            .insert("t0".into(), triangle_with(["v0", "v1", "v2"]));
        assert_eq!(
            missing_on_face.validate().unwrap_err().0,
            "triangle t0: UV layer uv0 must be in both the face and uv_layout"
        );
    }
}
