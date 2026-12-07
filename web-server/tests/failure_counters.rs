//! The failure counters exist at zero from startup, so `increase()` counts
//! the first failure. This is its own test binary because the global meter
//! provider and the counters' `OnceLock`s live for the whole process: a test
//! elsewhere that touched a counter first would pin it to the no-op meter.

use opentelemetry_sdk::metrics::{
    InMemoryMetricExporter, PeriodicReader, SdkMeterProvider,
    data::{AggregatedMetrics, MetricData},
};

#[test]
fn failure_counters_start_at_zero() {
    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder()
        .with_reader(PeriodicReader::builder(exporter.clone()).build())
        .build();
    opentelemetry::global::set_meter_provider(provider.clone());

    web_server::telemetry::start_failure_counters_at_zero();
    provider.force_flush().expect("flush the meter provider");

    let mut series = Vec::new();
    for resource in exporter
        .get_finished_metrics()
        .expect("read exported metrics")
    {
        for scope in resource.scope_metrics() {
            for metric in scope.metrics() {
                if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                    for point in sum.data_points() {
                        let labels: Vec<String> = point
                            .attributes()
                            .map(|label| format!("{}={}", label.key, label.value))
                            .collect();
                        series.push(format!(
                            "{}{{{}}} {}",
                            metric.name(),
                            labels.join(","),
                            point.value()
                        ));
                    }
                }
            }
        }
    }
    series.sort();

    assert_eq!(
        series,
        [
            "fbi_agent_grpc_failures{operation=jammer_connect} 0",
            "fbi_agent_grpc_failures{operation=jammer_jam_it} 0",
            "media_archive_remote_read_failures{} 0",
            "media_archive_upload_failures{} 0",
            "media_archive_verification_failures{} 0",
            "realtime_listener_reconnects{} 0",
            "realtime_queue_overflows{} 0",
            "realtime_resyncs{reason=listener_reconnected} 0",
            "realtime_resyncs{reason=permissions} 0",
            "realtime_resyncs{reason=queue_overflow} 0",
        ]
    );
}
