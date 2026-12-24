//! Primitive edits. Each one makes all its checks first, and then cannot fail.
use super::build::{check_count, check_face_size, is_finite, repeated};
use super::ids::MAX_NUMBER;
use super::layers::mean;
use super::*;

/// Primitive edits. Each one succeeds as a whole or changes nothing.
impl Mesh {
    pub fn set_position(&mut self, vertex: Vertex, position: [f64; 3]) -> Result<()> {
        self.check(vertex)?;
        check_position(&position)?;
        self.positions[vertex.index()] = position;
        Ok(())
    }

    pub fn add_vertex(&mut self, position: [f64; 3]) -> Result<Vertex> {
        check_position(&position)?;
        self.check_room(Domain::Vertex, 1)?;
        Ok(Vertex(self.new_vertex(position)))
    }

    /// Returns the edge that already joins the vertices, if there is one.
    pub fn add_edge(&mut self, a: Vertex, b: Vertex) -> Result<Edge> {
        self.check(a)?;
        self.check(b)?;
        if a == b {
            let message = format!("an edge cannot join vertex {} with itself", self.id(a));
            return fail(ErrorCode::InvalidEdit, message);
        }
        if let Some(edge) = self.edge_between(a, b) {
            return Ok(edge);
        }
        self.check_room(Domain::Edge, 1)?;
        Ok(Edge(self.new_edge([a.0, b.0])))
    }

    /// Makes the edges that are missing.
    pub fn add_face(&mut self, vertices: &[Vertex]) -> Result<Face> {
        let count = vertices.len();
        check_face_size(count, || "the new face".into())?;
        vertices.iter().try_for_each(|v| self.check(*v))?;
        let ring: Vec<_> = vertices.iter().map(|v| v.0).collect();
        if let Some(k) = repeated(&ring) {
            let id = self.id(vertices[k]);
            let message = format!("the new face has vertex {id} twice in a row, at corner {k}");
            return fail(ErrorCode::InvalidFace, message);
        }
        let sides = || (0..count).map(|k| [ring[k], ring[(k + 1) % count]]);
        let mut missing: Vec<_> = sides()
            .filter(|[a, b]| self.joining(*a, *b).is_none())
            .map(|[a, b]| (a.min(b), a.max(b)))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        self.check_room(Domain::Edge, missing.len())?;
        self.check_room(Domain::Face, 1)?;
        self.check_room(Domain::Corner, count)?;

        let face = self.new_face();
        let corners: Vec<_> = sides()
            .map(|[a, b]| {
                let edge = self.joining(a, b).unwrap_or_else(|| self.new_edge([a, b]));
                self.new_corner(face, a, edge)
            })
            .collect();
        self.close_ring(face, &corners);
        Ok(Face(face))
    }

    /// Only for a vertex without edges.
    pub fn remove_vertex(&mut self, vertex: Vertex) -> Result<()> {
        self.check(vertex)?;
        if self.vertex_edge[vertex.index()] != NONE {
            let message = format!("vertex {} still has an edge", self.id(vertex));
            return fail(ErrorCode::ElementInUse, message);
        }
        self.drop_place(Domain::Vertex, vertex.0);
        Ok(())
    }

    /// Only for an edge without faces. Its vertices stay.
    pub fn remove_edge(&mut self, edge: Edge) -> Result<()> {
        self.check(edge)?;
        if self.edge_corner[edge.index()] != NONE {
            let message = format!("edge {} still has a face", self.id(edge));
            return fail(ErrorCode::ElementInUse, message);
        }
        self.drop_edge(edge.0);
        Ok(())
    }

    /// The edges and vertices of the face stay.
    pub fn remove_face(&mut self, face: Face) -> Result<()> {
        self.check(face)?;
        self.drop_face(face.0);
        Ok(())
    }

    /// Puts a vertex at the part `at` of the way along the edge, also in each of its faces.
    /// The edge keeps the first half, and the new edge is the second one.
    pub fn split_edge(&mut self, edge: Edge, at: f64) -> Result<(Vertex, Edge)> {
        self.check(edge)?;
        if !(at > 0. && at < 1.) {
            let message = format!("the place {at} on an edge must be more than 0 and less than 1");
            return fail(ErrorCode::InvalidValue, message);
        }
        let corners = self.edge_corners(edge);
        let mut faces: Vec<_> = corners.iter().map(|c| self.corner_face(*c)).collect();
        faces.sort_unstable();
        for uses in faces.chunk_by(|a, b| a == b) {
            let count = self.ring(uses[0].0).count() + uses.len();
            check_face_size(count, || format!("the split face {}", self.id(uses[0])))?;
        }
        self.check_room(Domain::Vertex, 1)?;
        self.check_room(Domain::Edge, 1)?;
        self.check_room(Domain::Corner, corners.len())?;

        let edge = edge.0;
        let [first, second] = self.edge_ends[edge as usize];
        let ends = [(first, 1. - at), (second, at)];
        let middle = self.new_vertex(mean(&self.positions, &ends));
        self.mix(Domain::Vertex, middle, &ends);
        self.unlink_edge(edge, 1);
        self.edge_ends[edge as usize][1] = middle;
        self.link_edge(edge, 1);
        let half = self.new_edge([middle, second]);
        self.copy_values(Domain::Edge, edge, half);
        for Corner(corner) in corners {
            let next = self.corner_next[corner as usize];
            // The side goes from the first to the second vertex, or back.
            let forward = self.corner_vertex[corner as usize] == first;
            let (sides, to_next) = match forward {
                true => ([edge, half], at),
                false => ([half, edge], 1. - at),
            };
            self.unlink_corner(corner);
            self.corner_edge[corner as usize] = sides[0];
            self.link_corner(corner);
            let new = self.new_corner(self.corner_face[corner as usize], middle, sides[1]);
            self.corner_next[corner as usize] = new;
            self.corner_next[new as usize] = next;
            let sources = [(corner, 1. - to_next), (next, to_next)];
            self.mix(Domain::Corner, new, &sources);
        }
        Ok((Vertex(middle), Edge(half)))
    }

    /// Cuts a face between two of its corners. The face keeps the corners from `from` to `to`.
    pub fn split_face(&mut self, from: Corner, to: Corner) -> Result<(Edge, Face)> {
        self.check(from)?;
        self.check(to)?;
        let refuse = |what: &str| {
            let [from, to] = [from, to].map(|c| self.id(c));
            let message = format!("cannot split a face from corner {from} to {to}: {what}");
            fail(ErrorCode::InvalidEdit, message)
        };
        let face = self.corner_face[from.index()];
        if self.corner_face[to.index()] != face {
            return refuse("they are corners of different faces");
        }
        let (from, to) = (from.0, to.0);
        let next = |c: u32| self.corner_next[c as usize];
        if from == to || next(from) == to || next(to) == from {
            return refuse("there must be another corner between them on both sides");
        }
        let ends = [to, from].map(|c| self.corner_vertex[c as usize]);
        if ends[0] == ends[1] {
            return refuse("they are at the same vertex");
        }
        let edge = self.joining(ends[0], ends[1]);
        self.check_room(Domain::Edge, usize::from(edge.is_none()))?;
        self.check_room(Domain::Face, 1)?;
        self.check_room(Domain::Corner, 2)?;

        let mut ring: Vec<_> = self.ring(face).collect();
        let start = ring.iter().position(|c| *c == from).expect("in its face");
        ring.rotate_left(start);
        let end = ring
            .iter()
            .position(|c| *c == to)
            .expect("in the same face");
        let rest = ring.split_off(end + 1);

        let edge = edge.unwrap_or_else(|| self.new_edge(ends));
        let new = self.new_face();
        self.copy_values(Domain::Face, face, new);
        let first = self.new_corner(new, ends[0], self.corner_edge[to as usize]);
        self.copy_values(Domain::Corner, to, first);
        let last = self.new_corner(new, ends[1], edge);
        self.copy_values(Domain::Corner, from, last);
        for corner in &rest {
            self.corner_face[*corner as usize] = new;
        }
        self.unlink_corner(to);
        self.corner_edge[to as usize] = edge;
        self.link_corner(to);
        let old_first = self.face_corner[face as usize];
        if let Some(k) = ring.iter().position(|c| *c == old_first) {
            ring.rotate_left(k);
        }
        self.close_ring(face, &ring);
        self.close_ring(new, &[&[first], &rest[..], &[last]].concat());
        Ok((Edge(edge), Face(new)))
    }

    /// Puts `keep` in the place of `gone`. Everything at `keep` stays as it is.
    pub fn join_vertices(&mut self, keep: Vertex, gone: Vertex) -> Result<()> {
        self.check(keep)?;
        self.check(gone)?;
        if keep == gone {
            let message = format!("vertex {} cannot join itself", self.id(keep));
            return fail(ErrorCode::InvalidEdit, message);
        }
        let (keep, gone) = (keep.0, gone.0);
        let moved: Vec<_> = self
            .edges_at(gone)
            .flat_map(|e| self.corners_on(e))
            .filter(|c| self.corner_vertex[*c as usize] == gone)
            .collect();
        let mut faces: Vec<_> = moved
            .iter()
            .map(|c| self.corner_face[*c as usize])
            .collect();
        faces.sort_unstable();
        faces.dedup();
        for face in faces {
            self.join_corners(face, keep, gone);
        }
        for corner in moved {
            if self.contains(Corner(corner)) {
                self.corner_vertex[corner as usize] = keep;
            }
        }
        let edges: Vec<_> = self.edges_at(gone).collect();
        for edge in edges {
            let end = self.end_at(edge, gone);
            let other = self.edge_ends[edge as usize][1 - end];
            if other == keep {
                self.drop_edge(edge);
            } else if let Some(kept) = self.joining(keep, other) {
                let corners: Vec<_> = self.corners_on(edge).collect();
                self.edge_corner[edge as usize] = NONE;
                for corner in corners {
                    self.corner_edge[corner as usize] = kept;
                    self.link_corner(corner);
                }
                self.drop_edge(edge);
            } else {
                self.unlink_edge(edge, end);
                self.edge_ends[edge as usize][end] = keep;
                self.link_edge(edge, end);
            }
        }
        self.drop_place(Domain::Vertex, gone);
        Ok(())
    }

    /// Leaves one corner of each group that follows each other at the two vertices.
    fn join_corners(&mut self, face: u32, keep: u32, gone: u32) {
        let mut ring: Vec<_> = self.ring(face).collect();
        let vertex = |c: u32| self.corner_vertex[c as usize];
        let joined = |c: u32| vertex(c) == keep || vertex(c) == gone;
        let Some(start) = ring.iter().position(|c| !joined(*c)) else {
            return self.drop_face(face);
        };
        // No group goes over the end of the list now.
        ring.rotate_left(start);
        let ids = &self.ids[Domain::Corner as usize];
        let mut first = self.face_corner[face as usize];
        let mut stay = Vec::with_capacity(ring.len());
        let mut removed = Vec::new();
        for group in ring.chunk_by(|a, b| joined(*a) && joined(*b)) {
            let corner = *group
                .iter()
                .min_by_key(|c| (vertex(**c) == gone, ids.get(**c)))
                .expect("a group is not empty");
            // The side that leaves the group. The others are the edge between the vertices.
            let edge = self.corner_edge[group[group.len() - 1] as usize];
            stay.push((corner, edge));
            removed.extend(group.iter().copied().filter(|c| *c != corner));
            if group.contains(&first) {
                first = corner;
            }
        }
        if stay.len() < 3 {
            return self.drop_face(face);
        }
        if removed.is_empty() {
            return;
        }
        self.reform(face, &ring, &stay, first);
    }

    /// Makes one face of the two at this edge. The one with the smaller ID stays.
    pub fn join_faces(&mut self, edge: Edge) -> Result<Face> {
        self.check(edge)?;
        let refuse = |what: &str| {
            let id = self.id(edge);
            let message = format!("cannot join the faces at edge {id}: {what}");
            fail(ErrorCode::InvalidEdit, message)
        };
        let mut sides = self.edge_corners(edge);
        if sides.len() != 2 {
            return refuse("it must have exactly two sides of faces");
        }
        let ids = &self.ids[Domain::Face as usize];
        sides.sort_by_key(|c| ids.get(self.corner_face[c.index()]));
        let [face, other] = [sides[0], sides[1]].map(|c| self.corner_face[c.index()]);
        if face == other {
            return refuse("both sides are of one face");
        }
        if self.corner_vertex(sides[0]) == self.corner_vertex(sides[1]) {
            return refuse("the faces run along it in the same direction");
        }

        // The sides that both faces have, from position `i` in one and `j` in the other.
        // The direction is opposite, so the end of the one is the start of the other.
        let rings = [face, other].map(|f| self.ring(f).collect::<Vec<_>>());
        let [a, b] = &rings;
        let at = |ring: &[u32], corner: Corner| {
            let found = ring.iter().position(|c| *c == corner.0);
            found.expect("a corner of the face")
        };
        let (mut i, mut j, mut shared) = (at(a, sides[0]), at(b, sides[1]), 1);
        let same_side = |x: usize, y: usize| {
            let [x, y] = [a[x % a.len()], b[y % b.len()]];
            self.corner_edge[x as usize] == self.corner_edge[y as usize]
        };
        let shortest = a.len().min(b.len());
        while shared < shortest && same_side(i + shared, j + b.len() - 1) {
            j = (j + b.len() - 1) % b.len();
            shared += 1;
        }
        while shared < shortest && same_side(i + a.len() - 1, j + shared) {
            i = (i + a.len() - 1) % a.len();
            shared += 1;
        }
        let count = a.len() + b.len() - 2 * shared;
        if count < 3 {
            return refuse("fewer than 3 corners would remain");
        }
        check_face_size(count, || format!("the joined face {}", self.id(Face(face))))?;

        let [a_start, a_end] = [i, i + shared].map(|k| a[k % a.len()]);
        let [b_start, b_end] = [j, j + shared].map(|k| b[k % b.len()]);
        let with_edge = |c: u32| (c, self.corner_edge[c as usize]);
        let rest = |ring: &[u32], start: usize| -> Vec<_> {
            (start + shared..start + ring.len())
                .map(|k| with_edge(ring[k % ring.len()]))
                .collect()
        };
        let (mut stay, mut rest_b) = (rest(a, i), rest(b, j));
        // Where the outline goes over to the other face, the corner of this face stays.
        let meetings: Vec<Vec<u32>> = if stay.is_empty() {
            rest_b[0].0 = a_start;
            vec![vec![a_start, b_start, b_end]]
        } else if rest_b.is_empty() {
            vec![vec![a_end, a_start, b_start]]
        } else {
            rest_b[0].0 = a_start;
            vec![vec![a_end, b_start], vec![a_start, b_end]]
        };
        stay.extend(rest_b);
        let old_first = self.face_corner[face as usize];
        let first = match stay.iter().any(|(c, _)| *c == old_first) {
            true => old_first,
            false => stay[0].0,
        };
        let between: Vec<_> = (i..i + shared)
            .map(|k| self.corner_edge[a[k % a.len()] as usize])
            .collect();

        for corners in meetings {
            let sources: Vec<_> = corners.iter().map(|c| (*c, 1.)).collect();
            self.mix(Domain::Corner, corners[0], &sources);
        }
        self.mix(Domain::Face, face, &[(face, 1.), (other, 1.)]);
        self.reform(face, &rings.concat(), &stay, first);
        for edge in between {
            // Another face can still use it, and a side can be there twice.
            if self.edge_corner[edge as usize] == NONE {
                self.drop_edge(edge);
            }
        }
        self.drop_place(Domain::Face, other);
        Ok(Face(face))
    }
}

fn check_position(position: &[f64; 3]) -> Result<()> {
    match is_finite(position) {
        true => Ok(()),
        false => fail(ErrorCode::InvalidValue, "a position must be finite"),
    }
}

/// Checks for the edits.
impl Mesh {
    pub(super) fn check(&self, element: impl Into<Element>) -> Result<()> {
        let element = element.into();
        if self.contains(element) {
            return Ok(());
        }
        let message = format!("the {} is not in the mesh", element.domain().name());
        fail(ErrorCode::InvalidReference, message)
    }

    /// Room for new elements: within the limit, with free ID numbers and places.
    fn check_room(&self, domain: Domain, more: usize) -> Result<()> {
        check_count(domain, self.count(domain) + more)?;
        let ids = &self.ids[domain as usize];
        let name = domain.name();
        if ids.next + more as u64 > MAX_NUMBER + 1 {
            let message = format!("no {name} ID number is left");
            return fail(ErrorCode::LimitExceeded, message);
        }
        if ids.slots as usize + more > GONE as usize {
            let message = format!("too many {name} edits: encode the mesh and decode it again");
            return fail(ErrorCode::LimitExceeded, message);
        }
        Ok(())
    }
}

/// Changes without checks. Between two of them, the mesh can break its rules.
impl Mesh {
    fn add_place(&mut self, domain: Domain) -> u32 {
        self.grow_layers(domain);
        self.ids[domain as usize].push()
    }

    fn new_vertex(&mut self, position: [f64; 3]) -> u32 {
        self.positions.push(position);
        self.vertex_edge.push(NONE);
        self.add_place(Domain::Vertex)
    }

    fn new_edge(&mut self, ends: [u32; 2]) -> u32 {
        self.edge_ends.push(ends);
        self.edge_next.push([NONE; 2]);
        self.edge_corner.push(NONE);
        let edge = self.add_place(Domain::Edge);
        self.link_edge(edge, 0);
        self.link_edge(edge, 1);
        edge
    }

    /// Without corners until [`Mesh::close_ring`].
    fn new_face(&mut self) -> u32 {
        self.face_corner.push(NONE);
        self.add_place(Domain::Face)
    }

    /// Without a next corner until the caller sets it.
    fn new_corner(&mut self, face: u32, vertex: u32, edge: u32) -> u32 {
        self.corner_vertex.push(vertex);
        self.corner_edge.push(edge);
        self.corner_face.push(face);
        self.corner_next.push(NONE);
        self.corner_twin.push(NONE);
        self.corner_twin_before.push(NONE);
        let corner = self.add_place(Domain::Corner);
        self.link_corner(corner);
        corner
    }

    fn close_ring(&mut self, face: u32, ring: &[u32]) {
        for (k, corner) in ring.iter().enumerate() {
            self.corner_next[*corner as usize] = ring[(k + 1) % ring.len()];
        }
        self.face_corner[face as usize] = ring[0];
    }

    /// Gives the face the corners of `stay` with their edges, and removes the others of `old`.
    fn reform(&mut self, face: u32, old: &[u32], stay: &[(u32, u32)], first: u32) {
        old.iter().for_each(|c| self.unlink_corner(*c));
        // The next corner tells which ones stay, because `stay` can be long.
        old.iter()
            .for_each(|c| self.corner_next[*c as usize] = NONE);
        let ring: Vec<_> = stay.iter().map(|(corner, _)| *corner).collect();
        self.close_ring(face, &ring);
        self.face_corner[face as usize] = first;
        for (corner, edge) in stay {
            self.corner_edge[*corner as usize] = *edge;
            self.corner_face[*corner as usize] = face;
            self.link_corner(*corner);
        }
        for corner in old {
            if self.corner_next[*corner as usize] == NONE {
                self.drop_place(Domain::Corner, *corner);
            }
        }
    }

    fn drop_edge(&mut self, edge: u32) {
        self.unlink_edge(edge, 0);
        self.unlink_edge(edge, 1);
        self.drop_place(Domain::Edge, edge);
    }

    fn drop_face(&mut self, face: u32) {
        let ring: Vec<_> = self.ring(face).collect();
        for corner in ring {
            self.unlink_corner(corner);
            self.drop_place(Domain::Corner, corner);
        }
        self.drop_place(Domain::Face, face);
    }

    /// Removes the element itself. Nothing may link to it.
    fn drop_place(&mut self, domain: Domain, slot: u32) {
        let marks = match domain {
            Domain::Vertex => &mut self.vertex_edge,
            Domain::Edge => &mut self.edge_corner,
            Domain::Face => &mut self.face_corner,
            Domain::Corner => &mut self.corner_face,
        };
        marks[slot as usize] = GONE;
        self.ids[domain as usize].live -= 1;
        self.forget_values(domain, slot);
    }

    pub(super) fn link_edge(&mut self, edge: u32, end: usize) {
        let vertex = self.edge_ends[edge as usize][end] as usize;
        self.edge_next[edge as usize][end] = self.vertex_edge[vertex];
        self.vertex_edge[vertex] = edge;
    }

    fn unlink_edge(&mut self, edge: u32, end: usize) {
        let vertex = self.edge_ends[edge as usize][end];
        let next = self.edge_next[edge as usize][end];
        let before = self
            .edges_at(vertex)
            .take_while(|e| *e != edge)
            .last()
            .map(|e| (e, self.end_at(e, vertex)));
        match before {
            Some((before, end)) => self.edge_next[before as usize][end] = next,
            None => self.vertex_edge[vertex as usize] = next,
        }
    }

    pub(super) fn link_corner(&mut self, corner: u32) {
        let edge = self.corner_edge[corner as usize] as usize;
        let next = self.edge_corner[edge];
        self.corner_twin[corner as usize] = next;
        self.corner_twin_before[corner as usize] = NONE;
        if next != NONE {
            self.corner_twin_before[next as usize] = corner;
        }
        self.edge_corner[edge] = corner;
    }

    fn unlink_corner(&mut self, corner: u32) {
        let edge = self.corner_edge[corner as usize];
        let next = self.corner_twin[corner as usize];
        let before = self.corner_twin_before[corner as usize];
        match before {
            NONE => self.edge_corner[edge as usize] = next,
            _ => self.corner_twin[before as usize] = next,
        }
        if next != NONE {
            self.corner_twin_before[next as usize] = before;
        }
    }
}
