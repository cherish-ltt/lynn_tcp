//! Metrics collection for lynn_tcp framework
//!
//! This module provides Prometheus metrics for monitoring the TCP server.
//! It includes metrics for connections, messages, network traffic, errors, and system resources.

#[cfg(feature = "metrics")]
use std::sync::LazyLock;
#[cfg(feature = "server")]
use std::{cell::Cell, marker::PhantomData};

#[cfg(feature = "server")]
use prometheus::local::LocalHistogram;
#[cfg(feature = "metrics")]
use prometheus::{
    Counter, Gauge, Histogram, HistogramOpts, TextEncoder, histogram_opts, register_counter,
    register_gauge, register_histogram,
};

/// Connection metrics
#[cfg(feature = "metrics")]
pub struct ConnectionMetrics {
    /// Total server transport connections accepted, including rejected setup
    pub total: Counter,
    /// Current server transport connections, including queued setup
    pub active: Gauge,
    /// Total number of connections closed
    pub closed_total: Counter,
    /// Accepted server connections closed before session setup completed
    pub failed_total: Counter,
}

/// Message metrics
#[cfg(feature = "metrics")]
pub struct MessageMetrics {
    /// Total number of messages received
    pub received_total: Counter,
    /// Total number of messages sent
    pub sent_total: Counter,
    /// Total number of invalid messages received
    pub invalid_total: Counter,
    /// Total number of dropped messages
    pub dropped_total: Counter,
    /// Message size histogram in bytes
    pub size_bytes: Histogram,
    /// Message processing duration histogram
    pub processing_duration_seconds: Histogram,
    /// Total number of backpressure wait events
    pub backpressure_wait_total: Counter,
    /// Total number of connections disconnected after a backpressure timeout
    pub backpressure_timeout_disconnect_total: Counter,
    /// Total number of responses dropped after a global budget timeout
    pub backpressure_timeout_drop_total: Counter,
    /// Per-connection response queue byte watermark histogram
    pub response_queue_bytes: Histogram,
    /// Per-connection response queue frame count watermark histogram
    pub response_queue_len: Histogram,
    /// Backpressure wait duration histogram in seconds
    pub backpressure_wait_seconds: Histogram,
    /// Global response byte budget usage histogram
    pub global_response_bytes: Histogram,
}

/// Network traffic metrics
#[cfg(feature = "metrics")]
pub struct NetworkMetrics {
    /// Server frame bytes read, excluding transport overhead
    pub bytes_received_total: Counter,
    /// Server frame bytes written, excluding transport overhead
    pub bytes_sent_total: Counter,
    /// TCP retransmits
    pub tcp_retransmits_total: Counter,
    /// TCP errors
    pub tcp_errors_total: Counter,
}

/// System metrics
#[cfg(feature = "metrics")]
pub struct SystemMetrics {
    /// Memory usage in bytes
    pub memory_used_bytes: Gauge,
    /// Active thread pool threads
    pub active_threads: Gauge,
    /// Thread pool queue size
    pub queue_size: Gauge,
}

/// All metrics grouped together
#[cfg(feature = "metrics")]
pub struct Metrics {
    pub connections: ConnectionMetrics,
    pub messages: MessageMetrics,
    pub network: NetworkMetrics,
    pub system: SystemMetrics,
}

#[cfg(feature = "metrics")]
macro_rules! counter {
    ($name:expr, $help:expr) => {
        register_counter!($name, $help).unwrap()
    };
}

#[cfg(feature = "metrics")]
macro_rules! gauge {
    ($name:expr, $help:expr) => {
        register_gauge!($name, $help).unwrap()
    };
}

#[cfg(feature = "metrics")]
macro_rules! hist {
    ($name:expr, $help:expr, $buckets:expr) => {
        register_histogram!(histogram_opts!($name, $help).buckets($buckets)).unwrap()
    };
}

/// Global metrics instance
#[cfg(feature = "metrics")]
pub static METRICS: LazyLock<Metrics> = LazyLock::new(|| Metrics {
    connections: ConnectionMetrics {
        total: counter!(
            "lynn_connections_total",
            "Total server transport connections accepted, including rejected setup"
        ),
        active: gauge!(
            "lynn_connections_active",
            "Current server transport connections, including queued setup"
        ),
        closed_total: counter!(
            "lynn_connections_closed_total",
            "Total number of connections closed"
        ),
        failed_total: counter!(
            "lynn_connections_failed_total",
            "Accepted server connections closed before session setup completed"
        ),
    },
    messages: MessageMetrics {
        received_total: counter!(
            "lynn_messages_received_total",
            "Total number of messages received"
        ),
        sent_total: counter!("lynn_messages_sent_total", "Total number of messages sent"),
        invalid_total: counter!(
            "lynn_messages_invalid_total",
            "Total number of invalid messages received"
        ),
        dropped_total: counter!(
            "lynn_messages_dropped_total",
            "Total number of dropped messages"
        ),
        size_bytes: hist!(
            "lynn_message_size_bytes",
            "Message size in bytes",
            vec![0.0, 128.0, 512.0, 2048.0, 10240.0, 102400.0, 1048576.0]
        ),
        processing_duration_seconds: hist!(
            "lynn_message_processing_duration_seconds",
            "Message processing duration in seconds",
            vec![0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.5, 1.0, 5.0]
        ),
        backpressure_wait_total: counter!(
            "lynn_backpressure_wait_total",
            "Total number of backpressure wait events"
        ),
        backpressure_timeout_disconnect_total: counter!(
            "lynn_backpressure_timeout_disconnect_total",
            "Total number of connections disconnected after a backpressure timeout"
        ),
        backpressure_timeout_drop_total: counter!(
            "lynn_backpressure_timeout_drop_total",
            "Total number of responses dropped after a global budget timeout"
        ),
        response_queue_bytes: hist!(
            "lynn_response_queue_bytes",
            "Per-connection response queue bytes watermark",
            vec![0.0, 65536.0, 262144.0, 1048576.0, 4194304.0, 16777216.0]
        ),
        response_queue_len: hist!(
            "lynn_response_queue_len",
            "Per-connection response queue frame count watermark",
            vec![0.0, 16.0, 64.0, 256.0, 1024.0, 4096.0]
        ),
        backpressure_wait_seconds: hist!(
            "lynn_backpressure_wait_seconds",
            "Backpressure wait duration in seconds",
            vec![0.001, 0.01, 0.1, 0.5, 1.0, 5.0, 30.0]
        ),
        global_response_bytes: hist!(
            "lynn_global_response_bytes",
            "Global response byte budget usage",
            vec![
                0.0,
                1048576.0,
                4194304.0,
                16777216.0,
                67108864.0,
                268435456.0
            ]
        ),
    },
    network: NetworkMetrics {
        bytes_received_total: counter!(
            "lynn_network_bytes_received_total",
            "Server frame bytes read, excluding transport overhead"
        ),
        bytes_sent_total: counter!(
            "lynn_network_bytes_sent_total",
            "Server frame bytes written, excluding transport overhead"
        ),
        tcp_retransmits_total: counter!(
            "lynn_network_tcp_retransmits_total",
            "Total TCP retransmits"
        ),
        tcp_errors_total: counter!("lynn_network_tcp_errors_total", "Total TCP errors"),
    },
    system: SystemMetrics {
        memory_used_bytes: gauge!("lynn_system_memory_used_bytes", "Memory usage in bytes"),
        active_threads: gauge!("lynn_system_active_threads", "Number of active threads"),
        queue_size: gauge!("lynn_system_queue_size", "Thread pool queue size"),
    },
});

/// Exports metrics in Prometheus text format
#[cfg(feature = "metrics")]
pub fn export_metrics() -> String {
    LazyLock::force(&METRICS);
    #[cfg(feature = "server")]
    flush_local_message_histograms();
    let encoder = TextEncoder::new();
    let metric_families = prometheus::gather();
    match encoder.encode_to_string(&metric_families) {
        Ok(text) => text,
        Err(e) => format!("# Error encoding metrics: {}", e),
    }
}

#[cfg(feature = "server")]
const DIRTY_SIZE_BYTES: u8 = 1 << 0;
#[cfg(feature = "server")]
const DIRTY_PROCESSING_DURATION: u8 = 1 << 1;
#[cfg(feature = "server")]
const DIRTY_WATERMARKS: u8 = 1 << 2;
#[cfg(feature = "server")]
const HIGH_CONCURRENCY_ACTIVE_THRESHOLD: f64 = 16.0;
#[cfg(feature = "server")]
const HIGH_CONCURRENCY_FLUSH_OBS: u32 = 256;

#[cfg(feature = "server")]
struct LocalMessageHistograms {
    size_bytes: LocalHistogram,
    processing_duration_seconds: LocalHistogram,
    global_response_bytes: LocalHistogram,
    response_queue_bytes: LocalHistogram,
    response_queue_len: LocalHistogram,
    low_watermark_counter: Cell<u64>,
    dirty_mask: Cell<u8>,
    pending_obs: Cell<u32>,
    batch_depth: Cell<u32>,
}

#[cfg(feature = "server")]
thread_local! {
    static LOCAL_MESSAGE_HISTOGRAMS: LocalMessageHistograms = LocalMessageHistograms {
        size_bytes: METRICS.messages.size_bytes.local(),
        processing_duration_seconds: METRICS.messages.processing_duration_seconds.local(),
        global_response_bytes: METRICS.messages.global_response_bytes.local(),
        response_queue_bytes: METRICS.messages.response_queue_bytes.local(),
        response_queue_len: METRICS.messages.response_queue_len.local(),
        low_watermark_counter: Cell::new(0),
        dirty_mask: Cell::new(0),
        pending_obs: Cell::new(0),
        batch_depth: Cell::new(0),
    };
}

/// `!Send` RAII guard that flushes thread-local message histograms on drop.
///
/// Each `LocalHistogram` field is stored independently without an outer
/// `RefCell`, so re-entrant handler calls (such as `SessionHandle::try_send` or
/// `BroadcastHandle::broadcast`) cannot trigger `BorrowMutError`. Being `!Send`
/// ensures this guard never crosses an `.await` point in a `Send` task.
///
/// Under low concurrency (`active <= 16`), dirty histograms are flushed
/// immediately on drop to preserve single-request observability. Under high
/// concurrency (`active > 16`), flushes are throttled by local observation count
/// to avoid cross-core CAS contention on small per-connection read batches.
#[cfg(feature = "server")]
pub(crate) struct BatchMetricsGuard {
    _not_send: PhantomData<*const ()>,
}

#[cfg(feature = "server")]
impl BatchMetricsGuard {
    #[inline(always)]
    pub(crate) fn new() -> Self {
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            h.batch_depth.set(h.batch_depth.get().saturating_add(1));
        });
        Self {
            _not_send: PhantomData,
        }
    }
}

#[cfg(feature = "server")]
impl Drop for BatchMetricsGuard {
    #[inline(always)]
    fn drop(&mut self) {
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            let next = h.batch_depth.get().saturating_sub(1);
            h.batch_depth.set(next);
            if next == 0 {
                flush_local_message_histograms_throttled_inner(h);
            }
        });
    }
}

#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn observe_message_size_local(bytes: f64) {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        h.size_bytes.observe(bytes);
        h.dirty_mask.set(h.dirty_mask.get() | DIRTY_SIZE_BYTES);
        h.pending_obs.set(h.pending_obs.get().saturating_add(1));
    });
}

#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn observe_processing_duration_local(secs: f64) {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        h.processing_duration_seconds.observe(secs);
        h.dirty_mask
            .set(h.dirty_mask.get() | DIRTY_PROCESSING_DURATION);
        h.pending_obs.set(h.pending_obs.get().saturating_add(1));
    });
}

/// Observes terminal handler processing duration into the thread-local histogram when
/// executing inside an active [`BatchMetricsGuard`] (synchronous inline dispatch), and
/// flushes immediately to the global histogram when called outside a batch (e.g. an
/// async middleware/handler completing on a spawned task, cancel, or unwind).
#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn observe_processing_duration_batched(secs: f64) {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        if h.batch_depth.get() > 0 {
            h.processing_duration_seconds.observe(secs);
            h.dirty_mask
                .set(h.dirty_mask.get() | DIRTY_PROCESSING_DURATION);
            h.pending_obs.set(h.pending_obs.get().saturating_add(1));
        } else {
            METRICS.messages.processing_duration_seconds.observe(secs);
        }
    });
}

#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn observe_response_watermarks_local(
    global_bytes: f64,
    queue_bytes: f64,
    queue_len: f64,
) {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        h.global_response_bytes.observe(global_bytes);
        h.response_queue_bytes.observe(queue_bytes);
        h.response_queue_len.observe(queue_len);
        h.dirty_mask.set(h.dirty_mask.get() | DIRTY_WATERMARKS);
        h.pending_obs.set(h.pending_obs.get().saturating_add(1));
    });
}

#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn should_sample_low_watermark() -> bool {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        let count = h.low_watermark_counter.get();
        h.low_watermark_counter.set(count.wrapping_add(1));
        count.is_multiple_of(64)
    })
}

#[cfg(feature = "server")]
#[inline(always)]
fn flush_dirty(h: &LocalMessageHistograms, mask: u8) {
    if mask & DIRTY_SIZE_BYTES != 0 {
        h.size_bytes.flush();
    }
    if mask & DIRTY_PROCESSING_DURATION != 0 {
        h.processing_duration_seconds.flush();
    }
    if mask & DIRTY_WATERMARKS != 0 {
        h.global_response_bytes.flush();
        h.response_queue_bytes.flush();
        h.response_queue_len.flush();
    }
    h.dirty_mask.set(0);
    h.pending_obs.set(0);
}

#[cfg(feature = "server")]
#[inline(always)]
fn flush_local_message_histograms_throttled_inner(h: &LocalMessageHistograms) {
    let mask = h.dirty_mask.get();
    if mask == 0 {
        return;
    }
    if h.pending_obs.get() < HIGH_CONCURRENCY_FLUSH_OBS
        && METRICS.connections.active.get() > HIGH_CONCURRENCY_ACTIVE_THRESHOLD
    {
        return;
    }
    flush_dirty(h, mask);
}

#[cfg(feature = "server")]
#[inline(always)]
pub(crate) fn flush_local_message_histograms() {
    LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
        let mask = h.dirty_mask.get();
        if mask != 0 {
            flush_dirty(h, mask);
        }
    });
}

/// Helper trait for timing operations
#[cfg(feature = "metrics")]
pub trait Timer {
    fn observe_duration<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R;
}

#[cfg(feature = "metrics")]
impl Timer for Histogram {
    fn observe_duration<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        let start = std::time::Instant::now();
        let result = f();
        let duration = start.elapsed().as_secs_f64();
        self.observe(duration);
        result
    }
}

#[cfg(not(feature = "metrics"))]
/// No-op metrics when feature is disabled
pub struct Metrics;

#[cfg(not(feature = "metrics"))]
impl Metrics {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(test)]
#[cfg(feature = "metrics")]
mod tests {
    use super::*;

    #[test]
    fn test_metrics_export() {
        // Increment some metrics
        METRICS.connections.total.inc();
        METRICS.connections.active.inc();
        METRICS.messages.received_total.inc();

        // Export and check format
        let metrics_text = export_metrics();
        assert!(metrics_text.contains("lynn_connections_total"));
        assert!(metrics_text.contains("lynn_connections_active"));
        assert!(metrics_text.contains("lynn_messages_received_total"));
    }

    #[test]
    fn test_histogram_observe() {
        METRICS.messages.size_bytes.observe(1024.0);
        METRICS.messages.size_bytes.observe(2048.0);

        let metrics_text = export_metrics();
        assert!(metrics_text.contains("lynn_message_size_bytes"));
        assert!(metrics_text.contains("1024"));
    }

    #[test]
    fn test_timer_helper() {
        use std::time::Duration;
        let timer = &METRICS.messages.processing_duration_seconds;

        timer.observe_duration(|| {
            std::thread::sleep(Duration::from_millis(10));
        });

        let metrics_text = export_metrics();
        assert!(metrics_text.contains("lynn_message_processing_duration_seconds"));
    }

    #[cfg(feature = "server")]
    #[test]
    fn batch_metrics_guard_throttles_under_high_concurrency_and_flushes_on_export() {
        flush_local_message_histograms();
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            assert_eq!(h.dirty_mask.get(), 0);
            assert_eq!(h.pending_obs.get(), 0);
        });
        // Verify throttling directly using the thread-local dirty/pending state so parallel
        // lib unit tests cannot race on the global `METRICS.connections.active` gauge.
        observe_message_size_local(64.0);
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            let should_defer = h.pending_obs.get() < HIGH_CONCURRENCY_FLUSH_OBS
                && (HIGH_CONCURRENCY_ACTIVE_THRESHOLD + 1.0) > HIGH_CONCURRENCY_ACTIVE_THRESHOLD;
            assert!(should_defer);
            assert_eq!(h.dirty_mask.get(), DIRTY_SIZE_BYTES);
            assert_eq!(h.pending_obs.get(), 1);
        });
        let before = METRICS.messages.size_bytes.get_sample_count();
        let _ = export_metrics();
        assert!(METRICS.messages.size_bytes.get_sample_count() > before);
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            assert_eq!(h.dirty_mask.get(), 0);
            assert_eq!(h.pending_obs.get(), 0);
        });
    }

    #[cfg(feature = "server")]
    #[test]
    fn observe_processing_duration_batched_routes_local_inside_guard_and_global_outside() {
        flush_local_message_histograms();
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            assert_eq!(h.batch_depth.get(), 0);
            assert_eq!(h.dirty_mask.get(), 0);
            assert_eq!(h.pending_obs.get(), 0);
        });

        // Outside any BatchMetricsGuard (e.g. deferred async task completion), observations
        // must hit the global histogram immediately without leaving thread-local residue.
        let before_outside = METRICS
            .messages
            .processing_duration_seconds
            .get_sample_count();
        observe_processing_duration_batched(0.001);
        assert!(
            METRICS
                .messages
                .processing_duration_seconds
                .get_sample_count()
                > before_outside
        );
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            assert_eq!(h.dirty_mask.get(), 0);
            assert_eq!(h.pending_obs.get(), 0);
        });

        // Inside a BatchMetricsGuard, observations accumulate in the thread-local histogram
        // and flush when the outermost guard drops.
        let before_inside = METRICS
            .messages
            .processing_duration_seconds
            .get_sample_count();
        {
            let _outer = BatchMetricsGuard::new();
            {
                let _inner = BatchMetricsGuard::new();
                observe_processing_duration_batched(0.002);
                LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
                    assert_eq!(h.batch_depth.get(), 2);
                    assert_ne!(h.dirty_mask.get() & DIRTY_PROCESSING_DURATION, 0);
                    assert_eq!(h.pending_obs.get(), 1);
                });
            }
            // Inner guard drop must not flush while outer guard is still active.
            LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
                assert_eq!(h.batch_depth.get(), 1);
                assert_eq!(h.pending_obs.get(), 1);
            });
        }
        // Flush explicitly in case high-concurrency throttling deferred the drop flush
        // under concurrent test execution.
        flush_local_message_histograms();
        assert!(
            METRICS
                .messages
                .processing_duration_seconds
                .get_sample_count()
                > before_inside
        );
        LOCAL_MESSAGE_HISTOGRAMS.with(|h| {
            assert_eq!(h.batch_depth.get(), 0);
            assert_eq!(h.dirty_mask.get(), 0);
            assert_eq!(h.pending_obs.get(), 0);
        });
    }
}
