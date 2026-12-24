//! Making a whole mesh. The links between the elements take linear time.
use super::ids::Ids;
use super::*;

/// The edge of each side, where a side is a pair of vertices. A pair that `edges` does not have
/// is added to it, in the order of the sides. None when `edges` has a pair twice.
///
/// Items are the edges and then the sides. They are sorted into one bucket for each smaller
/// vertex, and `seen` finds the first item with the same larger vertex. So the time does not
/// depend on how many edges a vertex has, and there is no hash whose order could show.
fn number_sides(
    vertices: usize,
    edges: &mut Vec<[u32; 2]>,
    sides: usize,
    side: impl Fn(usize) -> [u32; 2],
) -> Option<Vec<u32>> {
    let known = edges.len();
    let pair = |item: usize| {
        let [a, b] = match item.checked_sub(known) {
            None => edges[item],
            Some(s) => side(s),
        };
        if a < b { (a, b) } else { (b, a) }
    };
    let mut starts = vec![0_u32; vertices + 1];
    (0..known + sides).for_each(|i| starts[pair(i).0 as usize + 1] += 1);
    (0..vertices).for_each(|v| starts[v + 1] += starts[v]);
    let mut sorted = vec![0_u32; known + sides];
    for item in 0..known + sides {
        let place = &mut starts[pair(item).0 as usize];
        sorted[*place as usize] = item as u32;
        *place += 1;
    }
    let mut seen = vec![NONE; vertices];
    let mut result = vec![0_u32; sides];
    for item in sorted {
        let (low, high) = pair(item as usize);
        let before = &mut seen[high as usize];
        // An item of an earlier bucket has another smaller vertex.
        if *before == NONE || pair(*before as usize).0 != low {
            *before = item;
        }
        match (item as usize).checked_sub(known) {
            Some(s) => result[s] = *before,
            None if *before != item => return None,
            None => {}
        }
    }
    for s in 0..sides {
        let first = result[s] as usize;
        result[s] = match first.checked_sub(known) {
            None => first as u32,
            Some(earlier) if earlier < s => result[earlier],
            Some(_) => {
                edges.push(side(s));
                edges.len() as u32 - 1
            }
        };
    }
    Some(result)
}

impl Mesh {
    /// Faces are lists of indices into `positions`, counterclockwise.
    pub fn from_faces<F: AsRef<[u32]>>(positions: &[[f64; 3]], faces: &[F]) -> Result<Self> {
        let corners = faces
            .iter()
            .fold(0_usize, |n, f| n.saturating_add(f.as_ref().len()));
        check_counts(positions.len(), 0, faces.len(), corners)?;
        if let Some(i) = positions.iter().position(|p| !is_finite(p)) {
            return fail(
                ErrorCode::InvalidValue,
                format!("positions[{i}] must have finite numbers"),
            );
        }
        for (i, face) in faces.iter().enumerate() {
            let face = face.as_ref();
            check_face_size(face.len(), || format!("faces[{i}]"))?;
            if let Some(k) = face.iter().position(|v| *v as usize >= positions.len()) {
                let (v, count) = (face[k], positions.len());
                let message = format!("faces[{i}][{k}] is {v}, but there are {count} positions");
                return fail(ErrorCode::InvalidReference, message);
            }
            if let Some(k) = repeated(face) {
                let message = format!("faces[{i}][{k}] is the same vertex as the corner after it");
                return fail(ErrorCode::InvalidFace, message);
            }
        }
        let sizes = faces.iter().map(|f| f.as_ref().len() as u32).collect();
        let vertices = faces.iter().flat_map(|f| f.as_ref()).copied().collect();
        Ok(
            Self::connect(positions.to_vec(), Vec::new(), sizes, vertices)
                .expect("there are no edges that could be equal"),
        )
    }

    /// A mesh with new IDs from checked parts: every reference is good, no edge or side joins a
    /// vertex with itself, and `sizes` adds up to the number of corners. Sides without an edge
    /// get one. None when two edges join the same vertices.
    pub(super) fn connect(
        positions: Vec<[f64; 3]>,
        mut edge_ends: Vec<[u32; 2]>,
        sizes: Vec<u32>,
        corner_vertex: Vec<u32>,
    ) -> Option<Self> {
        let corners = corner_vertex.len();
        let mut corner_next: Vec<_> = (1..=corners as u32).collect();
        let mut corner_face = vec![0; corners];
        let mut face_corner = sizes;
        let mut start = 0;
        for (face, corner) in face_corner.iter_mut().enumerate() {
            let end = start + *corner;
            *corner = start;
            corner_face[start as usize..end as usize].fill(face as u32);
            corner_next[end as usize - 1] = start;
            start = end;
        }
        let side = |c: usize| [c, corner_next[c] as usize].map(|c| corner_vertex[c]);
        let corner_edge = number_sides(positions.len(), &mut edge_ends, corners, side)?;
        edge_ends.shrink_to_fit();
        let counts = [positions.len(), edge_ends.len(), face_corner.len(), corners];
        let mut mesh = Self {
            ids: counts.map(Ids::counted),
            vertex_edge: vec![NONE; positions.len()],
            edge_next: vec![[NONE; 2]; edge_ends.len()],
            edge_corner: vec![NONE; edge_ends.len()],
            corner_twin: vec![NONE; corners],
            corner_twin_before: vec![NONE; corners],
            positions,
            edge_ends,
            face_corner,
            corner_vertex,
            corner_edge,
            corner_face,
            corner_next,
            layers: Layers::new(),
        };
        // Backwards, because a new item becomes the first of its list.
        for edge in (0..mesh.edge_ends.len() as u32).rev() {
            mesh.link_edge(edge, 0);
            mesh.link_edge(edge, 1);
        }
        (0..corners as u32).rev().for_each(|c| mesh.link_corner(c));
        Some(mesh)
    }
}

pub fn is_finite(position: &[f64; 3]) -> bool {
    position.iter().all(|n| n.is_finite())
}

/// The first corner with the same vertex as the next one.
pub fn repeated(face: &[u32]) -> Option<usize> {
    let count = face.len();
    (0..count).find(|k| face[*k] == face[(k + 1) % count])
}

pub fn check_face_size(corners: usize, face: impl Fn() -> String) -> Result<()> {
    if corners < 3 {
        let message = format!("{} has {corners} corners, but a face needs 3", face());
        return fail(ErrorCode::InvalidFace, message);
    }
    if corners > MAX_FACE_CORNERS {
        let face = face();
        let message = format!("{face} has {corners} corners, the limit is {MAX_FACE_CORNERS}");
        return fail(ErrorCode::LimitExceeded, message);
    }
    Ok(())
}

pub fn check_counts(vertices: usize, edges: usize, faces: usize, corners: usize) -> Result<()> {
    let counts = [
        (Domain::Vertex, vertices),
        (Domain::Edge, edges),
        (Domain::Face, faces),
        (Domain::Corner, corners),
    ];
    for (domain, count) in counts {
        check_count(domain, count)?;
    }
    Ok(())
}

pub fn check_count(domain: Domain, count: usize) -> Result<()> {
    if count <= domain.limit() {
        return Ok(());
    }
    let (name, limit) = (domain.name(), domain.limit());
    let message = format!("the {name} count {count} is over the limit of {limit}");
    fail(ErrorCode::LimitExceeded, message)
}
