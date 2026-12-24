//! Vertices, edges, faces and corners with stable IDs and named layers. See `docs/mesh.md`.
//!
//! The signatures are fixed by the tests. The bodies follow in the next step of #133.
use super::{MAX_POLYGON_CORNERS, Named};
use super::{MeshAsset, PrimitiveRecipe, UvLayout, editing::Editing};
use std::collections::BTreeSet;
use std::fmt;

pub const MAX_FACES: usize = 2_000_000;
/// Enough for [`MAX_FACES`] quads that share nothing.
pub const MAX_VERTICES: usize = 8_000_000;
pub const MAX_EDGES: usize = 8_000_000;
pub const MAX_CORNERS: usize = 8_000_000;
pub const MAX_FACE_CORNERS: usize = MAX_POLYGON_CORNERS;
/// On all domains together.
pub const MAX_LAYERS: usize = 64;
/// Bytes of a layer name. Names of old layers have up to 128 and get a prefix.
pub const MAX_LAYER_NAME: usize = 160;
/// Bytes of one string value.
pub const MAX_TEXT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorCode {
    AttributeExists,
    AttributeMismatch,
    AttributeNotFound,
    ElementInUse,
    InvalidAsset,
    InvalidEdit,
    InvalidEncoding,
    InvalidFace,
    InvalidReference,
    InvalidValue,
    LimitExceeded,
    NotRepresentable,
    UnsupportedVersion,
}

impl ErrorCode {
    /// The name that the operations will report.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AttributeExists => "mesh.attribute_exists",
            Self::AttributeMismatch => "mesh.attribute_mismatch",
            Self::AttributeNotFound => "mesh.attribute_not_found",
            Self::ElementInUse => "mesh.element_in_use",
            Self::InvalidAsset => "mesh.invalid_asset",
            Self::InvalidEdit => "mesh.invalid_edit",
            Self::InvalidEncoding => "mesh.invalid_encoding",
            Self::InvalidFace => "mesh.invalid_face",
            Self::InvalidReference => "mesh.invalid_reference",
            Self::InvalidValue => "mesh.invalid_value",
            Self::LimitExceeded => "mesh.limit_exceeded",
            Self::NotRepresentable => "mesh.not_representable",
            Self::UnsupportedVersion => "mesh.unsupported_version",
        }
    }
}

/// Why a call failed. The mesh is then unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshError {
    pub code: ErrorCode,
    /// Names the element, layer or position in the input.
    pub message: String,
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for MeshError {}

pub type Result<T> = std::result::Result<T, MeshError>;

macro_rules! handles {
    ($($name:ident)*) => {
        $(
            /// A place in the arrays of one mesh. It stays valid until the element is removed,
            /// and is not stored. Use the ID outside the program.
            #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
            pub struct $name(u32);

            impl From<$name> for Element {
                fn from(handle: $name) -> Self {
                    Self::$name(handle)
                }
            }
        )*

        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Domain {
            $($name,)*
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Element {
            $($name($name),)*
        }
    };
}
handles!(Vertex Edge Face Corner);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AttributeType {
    Bool,
    I64,
    F64,
    Vec2,
    Vec3,
    Vec4,
    String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    I64(i64),
    F64(f64),
    Vec2([f64; 2]),
    Vec3([f64; 3]),
    Vec4([f64; 4]),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub name: String,
    pub domain: Domain,
    pub kind: AttributeType,
}

/// Two meshes are equal when they encode to the same bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mesh {}

/// The parts of a [`MeshAsset`] that do not belong to one element each.
#[derive(Debug, Clone, Default, PartialEq)]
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

fn missing<T>() -> T {
    todo!("#133: mesh topology")
}

/// Building and reading. A reader panics for a handle of a removed element, as a slice does.
impl Mesh {
    /// Faces are lists of indices into `positions`, counterclockwise.
    pub fn from_faces<F: AsRef<[u32]>>(_positions: &[[f64; 3]], _faces: &[F]) -> Result<Self> {
        missing()
    }

    pub fn count(&self, _domain: Domain) -> usize {
        missing()
    }

    /// In the order of creation, like [`Mesh::edges`] and [`Mesh::faces`].
    pub fn vertices(&self) -> impl Iterator<Item = Vertex> {
        missing::<std::iter::Empty<_>>()
    }

    pub fn edges(&self) -> impl Iterator<Item = Edge> {
        missing::<std::iter::Empty<_>>()
    }

    pub fn faces(&self) -> impl Iterator<Item = Face> {
        missing::<std::iter::Empty<_>>()
    }

    /// Counterclockwise from the first corner of the face.
    pub fn face_corners(&self, _face: Face) -> impl Iterator<Item = Corner> {
        missing::<std::iter::Empty<_>>()
    }

    pub fn contains(&self, _element: impl Into<Element>) -> bool {
        missing()
    }

    pub fn id(&self, _element: impl Into<Element>) -> String {
        missing()
    }

    pub fn vertex(&self, _id: &str) -> Result<Vertex> {
        missing()
    }

    pub fn edge(&self, _id: &str) -> Result<Edge> {
        missing()
    }

    pub fn face(&self, _id: &str) -> Result<Face> {
        missing()
    }

    pub fn corner(&self, _id: &str) -> Result<Corner> {
        missing()
    }

    pub fn position(&self, _vertex: Vertex) -> [f64; 3] {
        missing()
    }

    pub fn set_position(&mut self, _vertex: Vertex, _position: [f64; 3]) -> Result<()> {
        missing()
    }

    /// In the direction in which the edge was made.
    pub fn edge_vertices(&self, _edge: Edge) -> [Vertex; 2] {
        missing()
    }

    pub fn corner_vertex(&self, _corner: Corner) -> Vertex {
        missing()
    }

    /// The side from this corner to the next one of the face.
    pub fn corner_edge(&self, _corner: Corner) -> Edge {
        missing()
    }

    pub fn corner_face(&self, _corner: Corner) -> Face {
        missing()
    }

    /// In the order of the mesh.
    pub fn vertex_edges(&self, _vertex: Vertex) -> Vec<Edge> {
        missing()
    }

    /// The corners whose side is this edge, in ID order.
    pub fn edge_corners(&self, _edge: Edge) -> Vec<Corner> {
        missing()
    }

    /// Each face once, in the order of the mesh.
    pub fn edge_faces(&self, _edge: Edge) -> Vec<Face> {
        missing()
    }

    pub fn edge_between(&self, _a: Vertex, _b: Vertex) -> Option<Edge> {
        missing()
    }
}

/// Primitive edits. Each one succeeds as a whole or changes nothing.
impl Mesh {
    pub fn add_vertex(&mut self, _position: [f64; 3]) -> Result<Vertex> {
        missing()
    }

    /// Returns the edge that already joins the vertices, if there is one.
    pub fn add_edge(&mut self, _a: Vertex, _b: Vertex) -> Result<Edge> {
        missing()
    }

    /// Makes the edges that are missing.
    pub fn add_face(&mut self, _vertices: &[Vertex]) -> Result<Face> {
        missing()
    }

    /// Only for a vertex without edges.
    pub fn remove_vertex(&mut self, _vertex: Vertex) -> Result<()> {
        missing()
    }

    /// Only for an edge without faces. Its vertices stay.
    pub fn remove_edge(&mut self, _edge: Edge) -> Result<()> {
        missing()
    }

    /// The edges and vertices of the face stay.
    pub fn remove_face(&mut self, _face: Face) -> Result<()> {
        missing()
    }

    /// Puts a vertex at the part `at` of the way along the edge, also in each of its faces.
    /// The edge keeps the first half, and the new edge is the second one.
    pub fn split_edge(&mut self, _edge: Edge, _at: f64) -> Result<(Vertex, Edge)> {
        missing()
    }

    /// Cuts a face between two of its corners. The face keeps the corners from `from` to `to`.
    pub fn split_face(&mut self, _from: Corner, _to: Corner) -> Result<(Edge, Face)> {
        missing()
    }

    /// Puts `keep` in the place of `gone`. Everything at `keep` stays as it is.
    pub fn join_vertices(&mut self, _keep: Vertex, _gone: Vertex) -> Result<()> {
        missing()
    }

    /// Makes one face of the two at this edge. The one with the smaller ID stays.
    pub fn join_faces(&mut self, _edge: Edge) -> Result<Face> {
        missing()
    }
}

/// Named layers. A layer has a value for every element of its domain.
impl Mesh {
    /// In name order.
    pub fn layers(&self) -> Vec<Layer> {
        missing()
    }

    /// The values are false, 0 or the empty text.
    pub fn add_layer(&mut self, _name: &str, _domain: Domain, _kind: AttributeType) -> Result<()> {
        missing()
    }

    pub fn remove_layer(&mut self, _name: &str) -> Result<()> {
        missing()
    }

    pub fn value(&self, _layer: &str, _element: impl Into<Element>) -> Result<Value> {
        missing()
    }

    pub fn set_value(
        &mut self,
        _layer: &str,
        _element: impl Into<Element>,
        _value: Value,
    ) -> Result<()> {
        missing()
    }

    /// Sets all layers of `target` from weighted elements of the same domain. Positions stay.
    pub fn blend<E: Into<Element> + Copy>(
        &mut self,
        _target: E,
        _sources: &[(E, f64)],
    ) -> Result<()> {
        missing()
    }
}

/// Storage.
impl Mesh {
    pub fn encode(&self) -> Vec<u8> {
        missing()
    }

    /// Accepts only bytes that [`Mesh::encode`] can write.
    pub fn decode(_bytes: &[u8]) -> Result<Self> {
        missing()
    }

    pub fn from_asset(_asset: &MeshAsset) -> Result<(Self, AssetRest)> {
        missing()
    }

    pub fn to_asset(&self, _rest: &AssetRest) -> Result<MeshAsset> {
        missing()
    }
}
