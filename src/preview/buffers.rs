//! Triangle-aligned vertex uploads and the translation of global draw ranges.
use crate::scene::Result;
use std::ops::Range;

/// The vertex ranges of the buffers for `count` vertices and buffers of `limit` bytes.
#[cfg_attr(not(test), allow(dead_code))]
fn triangle_ranges(count: u32, limit: u64) -> Result<Vec<Range<u32>>> {
    let _ = (count, limit);
    todo!("split a vertex stream")
}

/// The parts of a global range: buffer index and range inside that buffer.
#[cfg_attr(not(test), allow(dead_code))]
fn segments(chunks: &[Range<u32>], range: Range<u32>) -> Vec<(usize, Range<u32>)> {
    let _ = (chunks, range);
    todo!("translate a global range")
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
}
