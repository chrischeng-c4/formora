//! Safe-Rust RAII heap accounting for streaming resident payloads (`unsafe_code = "forbid"`).
//! Tracks exact `Vec::capacity()` allocations and releases them deterministically in `Drop`.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
struct HeapCounterInner {
    live_bytes: AtomicU64,
    peak_bytes: AtomicU64,
}

/// Shared atomic tracker of live and peak heap bytes owned by [`TrackedBytes`] buffers.
#[derive(Debug, Clone, Default)]
pub struct HeapCounter {
    inner: Arc<HeapCounterInner>,
}

impl HeapCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current live bytes across all active [`TrackedBytes`] sharing this counter.
    pub fn live_bytes(&self) -> u64 {
        self.inner.live_bytes.load(Ordering::SeqCst)
    }

    /// High-water mark of live bytes observed since creation.
    pub fn peak_bytes(&self) -> u64 {
        self.inner.peak_bytes.load(Ordering::SeqCst)
    }

    fn record_alloc(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let prev = self.inner.live_bytes.fetch_add(bytes, Ordering::SeqCst);
        let now = prev.saturating_add(bytes);
        let mut peak = self.inner.peak_bytes.load(Ordering::SeqCst);
        while now > peak {
            match self.inner.peak_bytes.compare_exchange_weak(
                peak,
                now,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }
    }

    fn record_free(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.inner.live_bytes.fetch_sub(bytes, Ordering::SeqCst);
    }
}

/// Owned byte buffer whose exact `Vec::capacity()` is accounted in [`HeapCounter`] until dropped.
#[derive(Debug)]
pub struct TrackedBytes {
    data: Vec<u8>,
    tracked: u64,
    counter: HeapCounter,
}

impl TrackedBytes {
    /// Allocates a zero-initialized buffer of `len` bytes and records its capacity.
    pub fn allocate(len: usize, counter: &HeapCounter) -> Self {
        let data = vec![0_u8; len];
        Self::from_vec(data, counter)
    }

    /// Wraps an existing `Vec<u8>` and records its capacity.
    pub fn from_vec(data: Vec<u8>, counter: &HeapCounter) -> Self {
        let tracked = data.capacity() as u64;
        counter.record_alloc(tracked);
        Self {
            data,
            tracked,
            counter: counter.clone(),
        }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn capacity_bytes(&self) -> u64 {
        self.tracked
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for TrackedBytes {
    fn drop(&mut self) {
        self.counter.record_free(self.tracked);
    }
}

/// Best-effort diagnostic sample of current process OS RSS in bytes.
/// Excluded from deterministic `report.json` output unless explicitly requested.
pub fn sample_os_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let rss_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        return Some(rss_pages.saturating_mul(4096));
    }
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        let rss_kib: u64 = text.trim().parse().ok()?;
        Some(rss_kib.saturating_mul(1024))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_bytes_updates_live_and_peak_and_releases_on_drop() {
        let counter = HeapCounter::new();
        assert_eq!(counter.live_bytes(), 0);
        assert_eq!(counter.peak_bytes(), 0);

        let a = TrackedBytes::allocate(1024, &counter);
        let cap_a = a.capacity_bytes();
        assert!(cap_a >= 1024);
        assert_eq!(counter.live_bytes(), cap_a);
        assert_eq!(counter.peak_bytes(), cap_a);

        {
            let b = TrackedBytes::allocate(2048, &counter);
            let cap_b = b.capacity_bytes();
            assert_eq!(counter.live_bytes(), cap_a + cap_b);
            assert_eq!(counter.peak_bytes(), cap_a + cap_b);
        }

        // Dropping b decreases live while peak retains high-water mark.
        assert_eq!(counter.live_bytes(), cap_a);
        assert!(counter.peak_bytes() >= cap_a + 2048);

        drop(a);
        assert_eq!(counter.live_bytes(), 0);
    }
}
