use opentelemetry_sdk::Resource;
use opentelemetry_sdk::resource::EnvResourceDetector;
use std::env;
use std::io::{IsTerminal, Write};
use tracing_subscriber::{
    Layer, Registry,
    filter::{LevelFilter, Targets},
    layer::SubscriberExt,
    registry::LookupSpan,
};

pub const SERVICE_NAME: &str = "web_server";

fn warn_startup(msg: &str) {
    #[allow(clippy::print_stderr)]
    {
        let _ = writeln!(std::io::stderr(), "Warning: {msg}");
    }
}

fn service_instance_id(port: u16) -> String {
    env::var("OTEL_SERVICE_INSTANCE_ID")
        .or_else(|_| env::var("SERVICE_INSTANCE_ID"))
        .unwrap_or_else(|_| {
            let host = env::var("HOSTNAME").unwrap_or_else(|_| "localhost".to_string());
            format!("{host}:{port}:{}", std::process::id())
        })
}

/// Colored multi-line output in a terminal; one plain line per event under
/// systemd, so the journal and Loki hold whole events without color escapes.
fn console_layer<S>() -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    if std::io::stdout().is_terminal() {
        tracing_subscriber::fmt::layer().pretty().boxed()
    } else {
        tracing_subscriber::fmt::layer()
            .compact()
            .with_ansi(false)
            .boxed()
    }
}

/// Stderr-only logging for short-lived child processes (and the fallback when
/// OTLP export cannot start). Children inherit the service's stderr, so their
/// errors land in the same journal as the parent's.
pub fn init_stderr_logging() {
    let subscriber = Registry::default()
        .with(LevelFilter::INFO)
        .with(console_layer());
    let _ = tracing::subscriber::set_global_default(subscriber);
}

/// Creates the failure counters with each known series at zero. A series that
/// first appears at 1 has no earlier sample, so `increase()` and `rate()` never
/// count that first failure, and a panel or alert on a rare failure misses it.
/// Call after [`init_telemetry`]: an instrument created before the meter
/// provider is installed stays a no-op for the life of the process.
pub fn start_failure_counters_at_zero() {
    crate::grpc_client::start_failure_counter_at_zero();
    crate::media_archive::start_failure_counters_at_zero();
    crate::realtime::start_failure_counters_at_zero();
}

pub fn init_telemetry(port: u16) {
    let otlp_exporter = match opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .build()
    {
        Ok(e) => e,
        Err(e) => {
            warn_startup(&format!(
                "failed to create OTLP span exporter, traces disabled: {e}"
            ));
            init_stderr_logging();
            return;
        }
    };

    let metrics_exporter = match opentelemetry_otlp::MetricExporter::builder()
        .with_tonic()
        .build()
    {
        Ok(e) => e,
        Err(e) => {
            warn_startup(&format!(
                "failed to create OTLP metric exporter, metrics disabled: {e}"
            ));
            init_stderr_logging();
            return;
        }
    };

    // OTEL_RESOURCE_ATTRIBUTES adds attributes per environment, such as
    // deployment.environment=staging; the attributes set here take precedence.
    let resource = Resource::builder_empty()
        .with_detector(Box::new(EnvResourceDetector::new()))
        .with_attributes([
            opentelemetry::KeyValue::new("service.name", SERVICE_NAME),
            opentelemetry::KeyValue::new("service.instance.id", service_instance_id(port)),
            opentelemetry::KeyValue::new("service.port", i64::from(port)),
        ])
        .build();

    let tracer_provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(otlp_exporter)
        .with_resource(resource.clone())
        .build();

    let meter_provider = opentelemetry_sdk::metrics::SdkMeterProvider::builder()
        .with_reader(opentelemetry_sdk::metrics::PeriodicReader::builder(metrics_exporter).build())
        .with_resource(resource)
        .build();

    opentelemetry::global::set_tracer_provider(tracer_provider);
    opentelemetry::global::set_meter_provider(meter_provider);

    let tracer = opentelemetry::global::tracer(SERVICE_NAME);
    // Traces carry only this crate's spans: the request and its segments.
    // Library spans (h2 frames, connection pools) were most of the volume
    // and explained nothing about a request.
    let telemetry = tracing_opentelemetry::layer()
        .with_tracer(tracer)
        .with_filter(Targets::new().with_target("web_server", LevelFilter::INFO));

    // The level cap must be global, not per-layer: the OpenTelemetry layer is
    // otherwise enabled for every dependency's DEBUG/TRACE span and event, and
    // per-layer filtering alone still let aws-smithy TRACE events (20+ KB of
    // RuntimeComponents Debug output each) through to the fmt output.
    let subscriber = Registry::default()
        .with(LevelFilter::INFO)
        .with(telemetry)
        .with(console_layer());

    if let Err(e) = tracing::subscriber::set_global_default(subscriber) {
        warn_startup(&format!("failed to set global tracing subscriber: {e}"));
    }
}
