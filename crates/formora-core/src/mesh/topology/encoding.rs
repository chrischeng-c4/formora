//! The stored form of a mesh, see the table in `docs/mesh.md`.
use super::build::{check_count, check_face_size, is_finite};
use super::ids::{Id, Ids, MAX_NUMBER, is_name};
use super::layers::{Column, Texts};
use super::*;
use crate::mesh::topology::ErrorCode::*;

const MAGIC: &[u8; 8] = b"FORMESH\0";
const VERSION: u32 = 1;
/// In the place of the first number of a run, for elements with names.
const NAMES: u64 = u64::MAX;
const DOMAINS: [Domain; 4] = [Domain::Vertex, Domain::Edge, Domain::Face, Domain::Corner];
const KINDS: [AttributeType; 7] = [
    AttributeType::Bool,
    AttributeType::I64,
    AttributeType::F64,
    AttributeType::Vec2,
    AttributeType::Vec3,
    AttributeType::Vec4,
    AttributeType::String,
];

/// Bytes of one value in the stored form.
fn width(kind: AttributeType) -> usize {
    [1, 8, 8, 16, 24, 32, 4][kind as usize]
}

/// The position of each element in the order of the mesh, by place.
fn positions(order: &[u32], places: usize) -> Vec<u32> {
    let mut positions = vec![NONE; places];
    (0..)
        .zip(order)
        .for_each(|(i, slot)| positions[*slot as usize] = i);
    positions
}

fn put_u32s(out: &mut Vec<u8>, values: impl IntoIterator<Item = u32>) {
    values
        .into_iter()
        .for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
}

fn put_f64s<const N: usize>(out: &mut Vec<u8>, order: &[u32], values: &[[f64; N]]) {
    for slot in order {
        for number in values[*slot as usize] {
            out.extend_from_slice(&number.to_le_bytes());
        }
    }
}

fn put_ids(out: &mut Vec<u8>, ids: &Ids, order: &[u32]) {
    let mut runs: Vec<(u64, u32)> = Vec::new();
    let mut names = Vec::new();
    for slot in order {
        let id = ids.get(*slot);
        let first = match id {
            Id::Number(number) => number,
            Id::Name(name) => {
                names.push(name.len() as u8);
                names.extend_from_slice(name.as_bytes());
                NAMES
            }
        };
        match runs.last_mut() {
            Some((start, count)) if continues(*start, *count, first) => *count += 1,
            _ => runs.push((first, 1)),
        }
    }
    put_u32s(out, [runs.len() as u32]);
    for (first, count) in runs {
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
    }
    out.extend(names);
}

/// Whether a run could include the next one.
fn continues(first: u64, count: u32, next: u64) -> bool {
    match first {
        NAMES => next == NAMES,
        _ => first + u64::from(count) == next,
    }
}

fn put_texts(out: &mut Vec<u8>, order: &[u32], texts: &Texts) {
    let mut used: Vec<_> = order.iter().map(|s| texts.places[*s as usize]).collect();
    let numbers = used.clone();
    used.sort_unstable();
    used.dedup();
    used.sort_unstable_by_key(|n| texts.text(*n));
    put_u32s(out, [used.len() as u32]);
    let mut rank = vec![0; used.iter().max().map_or(0, |n| *n as usize + 1)];
    for (i, number) in (0..).zip(&used) {
        rank[*number as usize] = i;
        let text = texts.text(*number);
        put_u32s(out, [text.len() as u32]);
        out.extend_from_slice(text.as_bytes());
    }
    put_u32s(out, numbers.into_iter().map(|n| rank[n as usize]));
}

fn put_column(out: &mut Vec<u8>, order: &[u32], column: &Column) {
    match column {
        Column::Bool(values) => out.extend(order.iter().map(|s| u8::from(values[*s as usize]))),
        Column::I64(values) => order
            .iter()
            .for_each(|s| out.extend_from_slice(&values[*s as usize].to_le_bytes())),
        Column::F64(values) => put_f64s(out, order, values),
        Column::Vec2(values) => put_f64s(out, order, values),
        Column::Vec3(values) => put_f64s(out, order, values),
        Column::Vec4(values) => put_f64s(out, order, values),
        Column::String(texts) => put_texts(out, order, texts),
    }
}

/// What the numbers of elements need without IDs, names and layers.
fn body_size([vertices, edges, faces, corners]: [usize; 4]) -> usize {
    24 * vertices + 8 * edges + 4 * faces + 8 * corners
}

/// Storage.
impl Mesh {
    pub fn encode(&self) -> Vec<u8> {
        let faces: Vec<u32> = live(&self.face_corner).collect();
        let order: [Vec<u32>; 4] = [
            live(&self.vertex_edge).collect(),
            live(&self.edge_corner).collect(),
            faces.iter().flat_map(|f| self.ring(*f)).collect(),
            faces,
        ];
        let [vertices, edges, corners, faces] = &order;
        let order = [vertices, edges, faces, corners];
        let counts = order.map(|o| o.len());
        let layers = self.layers.iter().map(|(name, (domain, column))| {
            name.len() + 4 + counts[*domain as usize] * width(column.kind())
        });
        let mut out = Vec::with_capacity(256 + body_size(counts) + layers.sum::<usize>());

        out.extend_from_slice(MAGIC);
        put_u32s(&mut out, [VERSION]);
        put_u32s(&mut out, counts.map(|n| n as u32));
        put_u32s(&mut out, [self.layers.len() as u32]);
        for ids in &self.ids {
            out.extend_from_slice(&ids.next.to_le_bytes());
        }
        put_f64s(&mut out, vertices, &self.positions);
        let vertex_at = positions(vertices, self.positions.len());
        let ends = edges.iter().flat_map(|e| self.edge_ends[*e as usize]);
        put_u32s(&mut out, ends.map(|v| vertex_at[v as usize]));
        let sizes = faces.iter().map(|f| self.ring(*f).count() as u32);
        put_u32s(&mut out, sizes);
        let of_corners = |values: &[u32], places: Vec<u32>, out: &mut Vec<u8>| {
            let places = corners.iter().map(|c| places[values[*c as usize] as usize]);
            put_u32s(out, places);
        };
        of_corners(&self.corner_vertex, vertex_at, &mut out);
        let edge_at = positions(edges, self.edge_ends.len());
        of_corners(&self.corner_edge, edge_at, &mut out);
        for (ids, order) in self.ids.iter().zip(order) {
            put_ids(&mut out, ids, order);
        }
        for (name, (domain, column)) in &self.layers {
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend([*domain as u8, column.kind() as u8]);
            put_column(&mut out, order[*domain as usize], column);
        }
        out
    }

    /// Accepts only bytes that [`Mesh::encode`] can write.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut input = Input(bytes);
        if input.take(8)? != MAGIC {
            return fail(InvalidEncoding, "the data does not start like a mesh");
        }
        let version = input.u32()?;
        if version != VERSION {
            let message = format!("version {version} is unknown, this program reads {VERSION}");
            return fail(UnsupportedVersion, message);
        }
        let mut counts = [0; 4];
        for (domain, count) in DOMAINS.into_iter().zip(&mut counts) {
            *count = input.u32()? as usize;
            check_count(domain, *count)?;
        }
        let layers = input.u32()? as usize;
        if layers > MAX_LAYERS {
            let message = format!("{layers} layers are over the limit of {MAX_LAYERS}");
            return fail(LimitExceeded, message);
        }
        let mut next = [0; 4];
        for next in &mut next {
            *next = input.u64()?;
            if *next > MAX_NUMBER + 1 {
                return fail(InvalidEncoding, "the counter of an ID is too large");
            }
        }
        if input.0.len() < body_size(counts) {
            return ended();
        }

        let mut mesh = input.elements(counts)?;
        for (domain, next) in DOMAINS.into_iter().zip(next) {
            mesh.ids[domain as usize] = input.ids(domain, counts[domain as usize], next)?;
        }
        for _ in 0..layers {
            let length = usize::from(input.u16()?);
            let name = text(input.take(length)?)?;
            let sorted = |(last, _): (&String, _)| last.as_str() < name;
            if !mesh.layers.last_key_value().is_none_or(sorted) {
                return fail(InvalidEncoding, "the layers are not sorted by name");
            }
            let [domain, kind] = [input.u8()?, input.u8()?].map(usize::from);
            let (Some(domain), Some(kind)) = (DOMAINS.get(domain), KINDS.get(kind)) else {
                let message = format!("layer {}: unknown domain or type", short(name));
                return fail(InvalidEncoding, message);
            };
            let column = input.column(*kind, counts[*domain as usize]);
            let column = column.map_err(|mut error| {
                error.message = format!("layer {}: {}", short(name), error.message);
                error
            })?;
            mesh.insert_layer(name, *domain, column)?;
        }
        if !input.0.is_empty() {
            return fail(InvalidEncoding, "there are more bytes after the mesh");
        }
        Ok(mesh)
    }
}

fn ended<T>() -> Result<T> {
    fail(InvalidEncoding, "the data ends too early")
}

fn text(bytes: &[u8]) -> Result<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(_) => fail(InvalidEncoding, "a text is not UTF-8"),
    }
}

/// The bytes that are not read yet. Every list is taken as bytes before memory is reserved for
/// its items, so a wrong count cannot reserve more than a few times the size of the input.
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        match self.0.split_at_checked(count) {
            Some((taken, rest)) => {
                self.0 = rest;
                Ok(taken)
            }
            None => ended(),
        }
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_le_bytes)
    }

    /// `count` items of `N` bytes. Counts are u32, so their product fits in 64 bits.
    fn items<const N: usize>(
        &mut self,
        count: usize,
    ) -> Result<impl Iterator<Item = [u8; N]> + use<'a, N>> {
        let items = self.take(count.saturating_mul(N))?.chunks_exact(N);
        Ok(items.map(|item| item.try_into().expect("N bytes")))
    }

    fn u32s(&mut self, count: usize) -> Result<Vec<u32>> {
        Ok(self.items(count)?.map(u32::from_le_bytes).collect())
    }

    fn vectors<const N: usize>(&mut self, count: usize) -> Result<Vec<[f64; N]>> {
        let bytes = self.take(count.saturating_mul(8 * N))?;
        let number = |b: &[u8]| f64::from_le_bytes(b.try_into().expect("8 bytes"));
        Ok(bytes
            .chunks_exact(8 * N)
            .map(|item| std::array::from_fn(|k| number(&item[8 * k..8 * k + 8])))
            .collect())
    }

    fn elements(&mut self, [vertices, edges, faces, corners]: [usize; 4]) -> Result<Mesh> {
        let positions = self.vectors::<3>(vertices)?;
        if let Some(i) = positions.iter().position(|p| !is_finite(p)) {
            return fail(InvalidValue, format!("position {i} is not finite"));
        }
        let place = |kind: &str, i: usize, n: u32, count: usize| match (n as usize) < count {
            true => Ok(()),
            false => fail(
                InvalidReference,
                format!("{kind} {i} names place {n}, but there are {count}"),
            ),
        };
        let ends: Vec<[u32; 2]> = self
            .u32s(2 * edges)?
            .chunks_exact(2)
            .map(|pair| [pair[0], pair[1]])
            .collect();
        for (i, [a, b]) in ends.iter().enumerate() {
            place("an end of edge", i, *a, vertices)?;
            place("an end of edge", i, *b, vertices)?;
            if a == b {
                let message = format!("edge {i} starts and ends at one vertex");
                return fail(InvalidEncoding, message);
            }
        }
        let sizes = self.u32s(faces)?;
        let mut total = 0;
        for (i, size) in sizes.iter().enumerate() {
            if let Err(mut error) = check_face_size(*size as usize, || format!("face {i}")) {
                if error.code == InvalidFace {
                    error.code = InvalidEncoding;
                }
                return Err(error);
            }
            total += *size as usize;
        }
        if total != corners {
            let message = format!("the faces have {total} corners, but the mesh has {corners}");
            return fail(InvalidEncoding, message);
        }
        let corner_vertex = self.u32s(corners)?;
        let corner_edge = self.u32s(corners)?;
        for i in 0..corners {
            place("the vertex of corner", i, corner_vertex[i], vertices)?;
            place("the edge of corner", i, corner_edge[i], edges)?;
        }
        let mut start = 0;
        for (i, size) in sizes.iter().enumerate() {
            let end = start + *size as usize;
            if super::build::repeated(&corner_vertex[start..end]).is_some() {
                let message = format!("face {i} has a vertex twice in a row");
                return fail(InvalidEncoding, message);
            }
            start = end;
        }
        // The edge of each corner follows from the others, so it is only compared.
        match Mesh::connect(positions, ends, sizes, corner_vertex) {
            None => fail(InvalidEncoding, "two edges join the same vertices"),
            Some(mesh) if mesh.edge_ends.len() != edges || mesh.corner_edge != corner_edge => fail(
                InvalidEncoding,
                "a corner names an edge that is not its side",
            ),
            Some(mesh) => Ok(mesh),
        }
    }

    fn ids(&mut self, domain: Domain, elements: usize, next: u64) -> Result<Ids> {
        let kind = domain.name();
        let wrong = |what: &str| fail(InvalidEncoding, format!("the {kind} IDs: {what}"));
        let count = self.u32()? as usize;
        let runs = self.items::<12>(count)?.map(|item| {
            let (first, count) = item.split_at(8);
            (
                u64::from_le_bytes(first.try_into().expect("8 bytes")),
                u32::from_le_bytes(count.try_into().expect("4 bytes")),
            )
        });
        let mut ids = Ids::default();
        let mut last = None;
        for (first, count) in runs {
            if count == 0 || count as usize > elements - ids.slots as usize {
                return wrong("a run has a wrong length");
            }
            if last.is_some_and(|(start, count)| continues(start, count, first)) {
                return wrong("two runs could be one");
            }
            last = Some((first, count));
            if first != NAMES {
                // Before the sum, because the first number can be close to 2^64.
                if first >= next || next - first < u64::from(count) {
                    return wrong("a number is not less than the counter");
                }
                ids.add_numbers(first, count);
                continue;
            }
            // The names follow after all runs. Their places are known now.
            ids.reserve_names(count);
        }
        if ids.slots as usize != elements {
            return wrong("the runs do not cover all elements");
        }
        ids.next = next;
        for index in 0..ids.names() {
            let length = usize::from(self.u8()?);
            let name = text(self.take(length)?)?;
            if !is_name(domain, name) {
                return wrong(&format!("{} is not a name", short(name)));
            }
            ids.set_name(index, name);
        }
        match ids.sort() {
            Ok(()) => Ok(ids),
            Err(message) => wrong(message),
        }
    }

    fn column(&mut self, kind: AttributeType, count: usize) -> Result<Column> {
        let column = match kind {
            AttributeType::Bool => {
                let bytes = self.take(count)?;
                if bytes.iter().any(|b| *b > 1) {
                    return fail(InvalidEncoding, "a bool is not 0 or 1");
                }
                Column::Bool(bytes.iter().map(|b| *b == 1).collect())
            }
            AttributeType::I64 => Column::I64(self.items(count)?.map(i64::from_le_bytes).collect()),
            AttributeType::F64 => Column::F64(self.finite(count)?),
            AttributeType::Vec2 => Column::Vec2(self.finite(count)?),
            AttributeType::Vec3 => Column::Vec3(self.finite(count)?),
            AttributeType::Vec4 => Column::Vec4(self.finite(count)?),
            AttributeType::String => Column::String(self.texts(count)?),
        };
        Ok(column)
    }

    fn finite<const N: usize>(&mut self, count: usize) -> Result<Vec<[f64; N]>> {
        let values = self.vectors(count)?;
        match values.as_flattened().iter().all(|n| n.is_finite()) {
            true => Ok(values),
            false => fail(InvalidValue, "a value is not finite"),
        }
    }

    fn texts(&mut self, count: usize) -> Result<Texts> {
        let different = self.u32()? as usize;
        // Each text has a length and is used, so both checks bound the memory.
        if different > count || different > self.0.len() / 4 {
            return fail(InvalidEncoding, "there are more texts than values");
        }
        let mut table: Vec<&str> = Vec::with_capacity(different);
        for _ in 0..different {
            let length = self.u32()? as usize;
            if length > MAX_TEXT {
                let message = format!("a text has {length} bytes, the limit is {MAX_TEXT}");
                return fail(InvalidEncoding, message);
            }
            let text = text(self.take(length)?)?;
            if table.last().is_some_and(|last| *last >= text) {
                return fail(InvalidEncoding, "the texts are not sorted");
            }
            table.push(text);
        }
        let values = self.u32s(count)?;
        let mut used = vec![false; different];
        for value in &values {
            match used.get_mut(*value as usize) {
                Some(used) => *used = true,
                None => return fail(InvalidEncoding, "a value names a text that is not there"),
            }
        }
        if used.contains(&false) {
            return fail(InvalidEncoding, "no value uses one of the texts");
        }
        let mut texts = Texts::new(count);
        let numbers: Vec<_> = table.iter().map(|text| texts.number(text)).collect();
        for (place, value) in values.into_iter().enumerate() {
            texts.set(place, numbers[value as usize]);
        }
        Ok(texts)
    }
}
