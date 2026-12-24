//! Triangle-aligned vertex uploads and the order of the draws over them.
use super::math::Vertex;
use crate::geometry::MeshRanges;
use crate::scene::{Result, SceneError, fail};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use wgpu::util::DeviceExt;

const TRIANGLE_BYTES: u64 = 3 * std::mem::size_of::<Vertex>() as u64;

/// One vertex stream in as many device buffers as its size needs.
pub(super) struct VertexBuffers {
    source: Arc<Vec<Vertex>>,
    limit: u64,
    ranges: Vec<Range<u32>>,
    buffers: Vec<wgpu::Buffer>,
}

impl VertexBuffers {
    pub(super) fn new(device: &wgpu::Device, source: Arc<Vec<Vertex>>, limit: u64) -> Result<Self> {
        let count = u32::try_from(source.len()).map_err(|e| SceneError(e.to_string()))?;
        let ranges = triangle_ranges(count, limit)?;
        let buffers = ranges
            .iter()
            .map(|range| {
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Scene triangles"),
                    contents: bytemuck::cast_slice(
                        &source[range.start as usize..range.end as usize],
                    ),
                    usage: wgpu::BufferUsages::VERTEX,
                })
            })
            .collect();
        Ok(Self {
            source,
            limit,
            ranges,
            buffers,
        })
    }

    /// True when a new upload of `source` would give the same buffers.
    pub(super) fn matches(&self, source: &Arc<Vec<Vertex>>, limit: u64) -> bool {
        self.limit == limit && Arc::ptr_eq(&self.source, source)
    }

    pub(super) fn count(&self) -> usize {
        self.buffers.len()
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, range: Range<u32>) {
        for (index, local) in segments(&self.ranges, range) {
            pass.set_vertex_buffer(0, self.buffers[index].slice(..));
            pass.draw(local, 0..1);
        }
    }
}

/// The vertex ranges of the buffers for `count` vertices and buffers of `limit` bytes.
pub(super) fn triangle_ranges(count: u32, limit: u64) -> Result<Vec<Range<u32>>> {
    if limit < TRIANGLE_BYTES {
        return fail(format!(
            "vertex buffer limit must hold a triangle of {TRIANGLE_BYTES} bytes"
        ));
    }
    if count % 3 != 0 {
        return fail("vertex buffer stream must hold whole triangles");
    }
    let capacity = (limit / TRIANGLE_BYTES)
        .saturating_mul(3)
        .min(u64::from(u32::MAX)) as u32;
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < count {
        let end = count.min(start.saturating_add(capacity));
        ranges.push(start..end);
        start = end;
    }
    Ok(ranges)
}

/// The parts of a global range: buffer index and range inside that buffer.
fn segments(chunks: &[Range<u32>], range: Range<u32>) -> Vec<(usize, Range<u32>)> {
    chunks
        .iter()
        .enumerate()
        .filter_map(|(index, chunk)| {
            let start = range.start.max(chunk.start);
            let end = range.end.min(chunk.end);
            (start < end).then(|| (index, start - chunk.start..end - chunk.start))
        })
        .collect()
}

/// The mesh ranges and the annotation range of one prepared layer.
pub(super) type LayerRanges<'a> = (&'a MeshRanges, &'a Range<u32>);

/// What to draw, as layer index and range: the meshes of all layers in entity ID order,
/// then the annotations in layer order. Neighbors in one layer become one range.
pub(super) fn draw_order(layers: &[LayerRanges<'_>]) -> Result<Vec<(usize, Range<u32>)>> {
    let mut meshes = BTreeMap::new();
    for (index, (ranges, _)) in layers.iter().enumerate() {
        for (id, range) in *ranges {
            if meshes.insert(id, (index, range.clone())).is_some() {
                return fail(format!("duplicate prepared mesh entity: {id}"));
            }
        }
    }
    let annotations = layers
        .iter()
        .enumerate()
        .map(|(index, (_, range))| (index, (*range).clone()));
    let mut order: Vec<(usize, Range<u32>)> = Vec::new();
    for (index, range) in meshes.into_values().chain(annotations) {
        match order.last_mut() {
            _ if range.is_empty() => {}
            Some((last, previous)) if *last == index && previous.end == range.start => {
                previous.end = range.end;
            }
            _ => order.push((index, range)),
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_above_the_default_device_limit_keeps_every_vertex() {
        // 268435456 / 48 = 5592405 vertices, which is a multiple of 3.
        let ranges = triangle_ranges(9_000_000, 268_435_456).unwrap();
        assert_eq!(ranges, [0..5_592_405, 5_592_405..9_000_000]);
    }

    #[test]
    fn capacity_is_rounded_down_to_whole_triangles() {
        assert!(triangle_ranges(0, 144).unwrap().is_empty());
        assert_eq!(triangle_ranges(6, 144).unwrap(), [0..3, 3..6]);
        assert_eq!(triangle_ranges(6, 287).unwrap(), [0..3, 3..6]);
        assert_eq!(triangle_ranges(6, 288).unwrap(), vec![0..6]);
        // 500 / 48 = 10 vertices, so 9.
        assert_eq!(triangle_ranges(15, 500).unwrap(), [0..9, 9..15]);
    }

    #[test]
    fn short_limits_and_partial_triangles_are_errors() {
        for limit in [0, 1, 48, 143] {
            assert!(triangle_ranges(3, limit).is_err(), "{limit}");
        }
        for count in [1, 2, 4, u32::MAX - 1] {
            assert!(triangle_ranges(count, 1024).is_err(), "{count}");
        }
    }

    #[test]
    fn the_largest_counts_do_not_overflow() {
        // u32::MAX = 3 * 1431655765.
        assert_eq!(
            triangle_ranges(u32::MAX, u64::MAX).unwrap(),
            vec![0..u32::MAX]
        );
        let ranges = triangle_ranges(u32::MAX, 268_435_456).unwrap();
        assert_eq!(ranges.last().unwrap().end, u32::MAX);
        assert!(ranges.windows(2).all(|w| w[0].end == w[1].start));
    }

    #[test]
    fn global_ranges_cross_buffers_in_source_order() {
        let chunks = [0..6, 6..12, 12..15];
        assert_eq!(segments(&chunks, 3..15), [(0, 3..6), (1, 0..6), (2, 0..3)]);
        assert_eq!(segments(&chunks, 9..15), [(1, 3..6), (2, 0..3)]);
        assert_eq!(segments(&chunks, 6..12), [(1, 0..6)]);
        assert!(segments(&chunks, 6..6).is_empty());
    }

    #[test]
    fn layers_merge_by_entity_id_before_the_annotations() {
        let ranges = |items: &[(&str, Range<u32>)]| {
            items
                .iter()
                .map(|(id, range)| (id.to_string(), range.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let a = ranges(&[("a", 0..3), ("c", 3..6), ("d", 6..9)]);
        let b = ranges(&[("b", 0..6), ("empty", 6..6), ("z", 6..9)]);
        assert_eq!(
            draw_order(&[(&b, &(9..15)), (&a, &(9..12))]).unwrap(),
            // "c" and "d" are one range; so are the meshes and annotations of "b" after "z".
            [(1, 0..3), (0, 0..6), (1, 3..9), (0, 6..15), (1, 9..12)]
        );
        assert!(draw_order(&[]).unwrap().is_empty());
        let empty = ranges(&[("x", 0..0)]);
        let error = draw_order(&[(&empty, &(0..0)), (&empty, &(0..0))]).unwrap_err();
        assert_eq!(error.0, "duplicate prepared mesh entity: x");
    }
}
