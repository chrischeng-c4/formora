//! Vertices, edges, faces and corners with stable IDs and named layers. See `docs/mesh.md`.
//!
//! `ids` names the elements, `build` connects them, `edits` changes them, `layers` holds
//! their values, `encoding` stores them and `conversion` reads and writes the older asset.
use super::MAX_POLYGON_CORNERS;
use ids::Ids;
use layers::Layers;
use std::fmt;

mod build;
mod conversion;
mod edits;
mod encoding;
mod ids;
mod layers;

pub use conversion::AssetRest;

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
    /// The unified operation error code in [`crate::error::Code`].
    pub const fn as_code(self) -> crate::error::Code {
        use crate::error::Code;
        match self {
            Self::AttributeExists => Code::MeshAttributeExists,
            Self::AttributeMismatch => Code::MeshAttributeMismatch,
            Self::AttributeNotFound => Code::MeshAttributeNotFound,
            Self::ElementInUse => Code::MeshElementInUse,
            Self::InvalidAsset => Code::MeshInvalidAsset,
            Self::InvalidEdit => Code::MeshInvalidEdit,
            Self::InvalidEncoding => Code::MeshInvalidEncoding,
            Self::InvalidFace => Code::MeshInvalidFace,
            Self::InvalidReference => Code::MeshInvalidReference,
            Self::InvalidValue => Code::MeshInvalidValue,
            Self::LimitExceeded => Code::MeshLimitExceeded,
            Self::NotRepresentable => Code::MeshNotRepresentable,
            Self::UnsupportedVersion => Code::MeshUnsupportedVersion,
        }
    }

    /// The name that the operations report.
    pub const fn as_str(self) -> &'static str {
        self.as_code().as_str()
    }
}

impl From<ErrorCode> for crate::error::Code {
    fn from(code: ErrorCode) -> Self {
        code.as_code()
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

fn fail<T>(code: ErrorCode, message: impl Into<String>) -> Result<T> {
    let message = message.into();
    Err(MeshError { code, message })
}

/// No edge, corner or next element.
const NONE: u32 = u32::MAX;
/// Marks a removed element in the array that [`Mesh::contains`] reads.
const GONE: u32 = u32::MAX - 1;

macro_rules! handles {
    ($($name:ident)*) => {
        $(
            /// A place in the arrays of one mesh. It stays valid until the element is removed,
            /// and is not stored. Use the ID outside the program.
            #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
            pub struct $name(u32);

            impl $name {
                /// The place in the arrays, less than [`Mesh::places`]. An algorithm can keep
                /// its own data for each element in an array of that length.
                pub fn index(self) -> usize {
                    self.0 as usize
                }
            }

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

        impl Element {
            pub fn domain(self) -> Domain {
                match self {
                    $(Self::$name(_) => Domain::$name,)*
                }
            }

            fn slot(self) -> u32 {
                match self {
                    $(Self::$name(handle) => handle.0,)*
                }
            }
        }
    };
}
handles!(Vertex Edge Face Corner);

impl Domain {
    fn name(self) -> &'static str {
        ["vertex", "edge", "face", "corner"][self as usize]
    }

    fn prefix(self) -> char {
        ['v', 'e', 'f', 'c'][self as usize]
    }

    fn limit(self) -> usize {
        [MAX_VERTICES, MAX_EDGES, MAX_FACES, MAX_CORNERS][self as usize]
    }
}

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
///
/// Each array has one item for each place. A removed element leaves its place empty, so that
/// the order of the places is the order of creation and a handle never gets another meaning.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    /// One for each [`Domain`].
    ids: [Ids; 4],
    positions: Vec<[f64; 3]>,
    /// The first edge in the list of the vertex, or [`NONE`].
    vertex_edge: Vec<u32>,
    edge_ends: Vec<[u32; 2]>,
    /// The next edge in the list of each end.
    edge_next: Vec<[u32; 2]>,
    /// The first corner in the list of the edge, or [`NONE`].
    edge_corner: Vec<u32>,
    face_corner: Vec<u32>,
    corner_vertex: Vec<u32>,
    corner_edge: Vec<u32>,
    corner_face: Vec<u32>,
    corner_next: Vec<u32>,
    /// The next corner in the list of the same edge.
    corner_twin: Vec<u32>,
    /// The corner before it in that list. An edit can take all corners from an edge with very
    /// many faces, so it must not search for each one.
    corner_twin_before: Vec<u32>,
    layers: Layers,
}

impl PartialEq for Mesh {
    fn eq(&self, other: &Self) -> bool {
        self.encode() == other.encode()
    }
}

/// Reading. A reader panics for a handle of a removed element, as a slice does.
impl Mesh {
    pub fn count(&self, domain: Domain) -> usize {
        self.ids[domain as usize].live as usize
    }

    /// More than the index of every handle, see [`Vertex::index`]. Removed elements count too.
    pub fn places(&self, domain: Domain) -> usize {
        self.ids[domain as usize].slots as usize
    }

    /// In the order of creation, like [`Mesh::edges`] and [`Mesh::faces`].
    pub fn vertices(&self) -> impl Iterator<Item = Vertex> {
        live(&self.vertex_edge).map(Vertex)
    }

    pub fn edges(&self) -> impl Iterator<Item = Edge> {
        live(&self.edge_corner).map(Edge)
    }

    pub fn faces(&self) -> impl Iterator<Item = Face> {
        live(&self.face_corner).map(Face)
    }

    /// Counterclockwise from the first corner of the face.
    pub fn face_corners(&self, face: Face) -> impl Iterator<Item = Corner> {
        self.ring(self.live_slot(face)).map(Corner)
    }

    /// The corner after this one in its face.
    pub fn next_corner(&self, corner: Corner) -> Corner {
        Corner(self.corner_next[self.live_slot(corner) as usize])
    }

    pub fn contains(&self, element: impl Into<Element>) -> bool {
        let element = element.into();
        let marks = match element {
            Element::Vertex(_) => &self.vertex_edge,
            Element::Edge(_) => &self.edge_corner,
            Element::Face(_) => &self.face_corner,
            Element::Corner(_) => &self.corner_face,
        };
        marks
            .get(element.slot() as usize)
            .is_some_and(|mark| *mark != GONE)
    }

    pub fn id(&self, element: impl Into<Element>) -> String {
        let element = element.into();
        self.id_text(element.domain(), self.live_slot(element))
    }

    pub fn vertex(&self, id: &str) -> Result<Vertex> {
        self.find(Domain::Vertex, id, Vertex)
    }

    pub fn edge(&self, id: &str) -> Result<Edge> {
        self.find(Domain::Edge, id, Edge)
    }

    pub fn face(&self, id: &str) -> Result<Face> {
        self.find(Domain::Face, id, Face)
    }

    pub fn corner(&self, id: &str) -> Result<Corner> {
        self.find(Domain::Corner, id, Corner)
    }

    pub fn position(&self, vertex: Vertex) -> [f64; 3] {
        self.positions[self.live_slot(vertex) as usize]
    }

    /// In the direction in which the edge was made.
    pub fn edge_vertices(&self, edge: Edge) -> [Vertex; 2] {
        self.edge_ends[self.live_slot(edge) as usize].map(Vertex)
    }

    pub fn corner_vertex(&self, corner: Corner) -> Vertex {
        Vertex(self.corner_vertex[self.live_slot(corner) as usize])
    }

    /// The side from this corner to the next one of the face.
    pub fn corner_edge(&self, corner: Corner) -> Edge {
        Edge(self.corner_edge[self.live_slot(corner) as usize])
    }

    pub fn corner_face(&self, corner: Corner) -> Face {
        Face(self.corner_face[self.live_slot(corner) as usize])
    }

    /// In the order of the mesh.
    pub fn vertex_edges(&self, vertex: Vertex) -> Vec<Edge> {
        let mut edges: Vec<_> = self.edges_at(self.live_slot(vertex)).map(Edge).collect();
        edges.sort_unstable();
        edges
    }

    /// The corners whose side is this edge, in ID order.
    pub fn edge_corners(&self, edge: Edge) -> Vec<Corner> {
        let mut corners: Vec<_> = self.corners_on(self.live_slot(edge)).map(Corner).collect();
        let ids = &self.ids[Domain::Corner as usize];
        corners.sort_unstable_by(|a, b| ids.get(a.0).cmp(&ids.get(b.0)));
        corners
    }

    /// Each face once, in the order of the mesh.
    pub fn edge_faces(&self, edge: Edge) -> Vec<Face> {
        let corners = self.corners_on(self.live_slot(edge));
        let mut faces: Vec<_> = corners
            .map(|c| Face(self.corner_face[c as usize]))
            .collect();
        faces.sort_unstable();
        faces.dedup();
        faces
    }

    pub fn edge_between(&self, a: Vertex, b: Vertex) -> Option<Edge> {
        self.joining(self.live_slot(a), self.live_slot(b)).map(Edge)
    }
}

fn live(marks: &[u32]) -> impl Iterator<Item = u32> {
    (0..)
        .zip(marks)
        .filter(|(_, m)| **m != GONE)
        .map(|(i, _)| i)
}

/// The start of a text that a caller gave, for a message.
fn short(text: &str) -> String {
    format!("{:?}", text.chars().take(64).collect::<String>())
}

/// The links, by place.
impl Mesh {
    fn live_slot(&self, element: impl Into<Element>) -> u32 {
        let element = element.into();
        assert!(self.contains(element), "{element:?} was removed");
        element.slot()
    }

    fn id_text(&self, domain: Domain, slot: u32) -> String {
        self.ids[domain as usize].text(domain, slot)
    }

    fn find<T: Into<Element> + Copy>(
        &self,
        domain: Domain,
        id: &str,
        handle: impl Fn(u32) -> T,
    ) -> Result<T> {
        let found = self.ids[domain as usize].find(domain, id).map(handle);
        match found.filter(|element| self.contains(*element)) {
            Some(element) => Ok(element),
            None => fail(
                ErrorCode::InvalidReference,
                format!("the mesh has no {} {}", domain.name(), short(id)),
            ),
        }
    }

    fn edges_at(&self, vertex: u32) -> impl Iterator<Item = u32> {
        list(self.vertex_edge[vertex as usize], move |edge| {
            self.edge_next[edge as usize][self.end_at(edge, vertex)]
        })
    }

    fn corners_on(&self, edge: u32) -> impl Iterator<Item = u32> {
        list(self.edge_corner[edge as usize], |corner| {
            self.corner_twin[corner as usize]
        })
    }

    fn ring(&self, face: u32) -> impl Iterator<Item = u32> {
        let first = self.face_corner[face as usize];
        list(first, move |corner| {
            let next = self.corner_next[corner as usize];
            if next == first { NONE } else { next }
        })
    }

    /// Which end of the edge is at the vertex.
    fn end_at(&self, edge: u32, vertex: u32) -> usize {
        usize::from(self.edge_ends[edge as usize][1] == vertex)
    }

    /// The edge between two vertices. Reads both lists in turn, so that a vertex with very
    /// many edges costs nothing when the other one has few.
    fn joining(&self, a: u32, b: u32) -> Option<u32> {
        let wanted = |edge: &u32| {
            let ends = self.edge_ends[*edge as usize];
            ends == [a, b] || ends == [b, a]
        };
        self.edges_at(a)
            .zip(self.edges_at(b))
            .find_map(|(x, y)| [x, y].into_iter().find(wanted))
    }
}

fn list(first: u32, next: impl Fn(u32) -> u32) -> impl Iterator<Item = u32> {
    let some = |slot: u32| (slot != NONE).then_some(slot);
    std::iter::successors(some(first), move |slot| some(next(*slot)))
}
