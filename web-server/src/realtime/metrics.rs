//! Realtime health, reported through the existing OpenTelemetry exporter.
//! None of it affects `/readyz`: a database hiccup degrades realtime to the
//! clients' polling fallback, it does not take the instance out of service.

use std::sync::OnceLock;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Histogram};

use super::protocol::ResyncReason;

pub(super) struct Metrics {
    /// 1 while LISTEN is active, 0 while the listener reconnects.
    pub listener_connected: Gauge<u64>,
    pub listener_reconnects: Counter<u64>,
    /// Self-NOTIFY round trip: database to this listener.
    pub db_roundtrip_seconds: Histogram<f64>,
    /// From receiving a batch's first notification to queueing its messages.
    pub delivery_seconds: Histogram<f64>,
    pub resyncs: Counter<u64>,
    pub queue_overflows: Counter<u64>,
    pub authorization_recomputes: Counter<u64>,
    /// Re-authorized subscriptions, by what changed for them.
    pub access_changes: Counter<u64>,
    /// `pg_notification_queue_usage()`: a full queue fails every notifying
    /// commit, so alert well before 1.
    pub notification_queue_usage: Gauge<f64>,
}

/// Latency buckets in seconds; the SDK's defaults are sized for milliseconds
/// and put every realtime sample in the first bucket. Delivery includes the
/// listener's 100 ms coalescing window.
const LATENCY_BOUNDARIES: [f64; 13] = [
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.15, 0.25, 0.5, 1.0, 2.5,
];

pub(super) fn metrics() -> &'static Metrics {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    METRICS.get_or_init(|| {
        let meter = opentelemetry::global::meter(crate::telemetry::SERVICE_NAME);
        let metrics = Metrics {
            listener_connected: meter
                .u64_gauge("realtime_listener_connected")
                .with_description("1 while the realtime database listener is active")
                .build(),
            listener_reconnects: meter
                .u64_counter("realtime_listener_reconnects")
                .with_description("Realtime listener rebuilds after a lost connection")
                .build(),
            db_roundtrip_seconds: meter
                .f64_histogram("realtime_db_roundtrip_seconds")
                .with_description("NOTIFY round trip from the database to the realtime listener")
                .with_boundaries(LATENCY_BOUNDARIES.to_vec())
                .build(),
            delivery_seconds: meter
                .f64_histogram("realtime_delivery_seconds")
                .with_description("Time from receiving a notification batch to queueing its events")
                .with_boundaries(LATENCY_BOUNDARIES.to_vec())
                .build(),
            resyncs: meter
                .u64_counter("realtime_resyncs")
                .with_description("resync_required messages sent, by reason")
                .build(),
            queue_overflows: meter
                .u64_counter("realtime_queue_overflows")
                .with_description("Connections whose outbound queue overflowed")
                .build(),
            authorization_recomputes: meter
                .u64_counter("realtime_authorization_recomputes")
                .with_description("Subscription authorizations computed")
                .build(),
            access_changes: meter
                .u64_counter("realtime_access_changes")
                .with_description("Re-authorized subscriptions, by outcome")
                .build(),
            notification_queue_usage: meter
                .f64_gauge("pg_notification_queue_usage")
                .with_description("Fraction of PostgreSQL's NOTIFY queue in use")
                .build(),
        };
        metrics.listener_reconnects.add(0, &[]);
        metrics.queue_overflows.add(0, &[]);
        for reason in [
            ResyncReason::ListenerReconnected,
            ResyncReason::QueueOverflow,
            ResyncReason::Permissions,
        ] {
            metrics
                .resyncs
                .add(0, &[KeyValue::new("reason", reason_label(reason))]);
        }
        metrics
    })
}

/// See [`crate::telemetry::start_failure_counters_at_zero`].
pub(crate) fn start_failure_counters_at_zero() {
    metrics();
}

fn reason_label(reason: ResyncReason) -> &'static str {
    match reason {
        ResyncReason::ListenerReconnected => "listener_reconnected",
        ResyncReason::QueueOverflow => "queue_overflow",
        ResyncReason::Permissions => "permissions",
    }
}

pub(super) fn resync(reason: ResyncReason, count: u64) {
    metrics()
        .resyncs
        .add(count, &[KeyValue::new("reason", reason_label(reason))]);
}

/// One re-authorized subscription, by outcome: `granted`, `changed`,
/// `revoked` or `unchanged`. Only the first three send anything.
pub(super) fn access_change(outcome: &'static str) {
    metrics()
        .access_changes
        .add(1, &[KeyValue::new("outcome", outcome)]);
}
