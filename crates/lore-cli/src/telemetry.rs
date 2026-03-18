//! OpenTelemetry setup for lore.
//!
//! When OTEL_EXPORTER_OTLP_ENDPOINT is set, traces are exported via OTLP.
//! Otherwise, only the fmt subscriber is used (logs to stderr).

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Initialize the tracing subscriber with optional OpenTelemetry export.
///
/// Returns an optional guard that shuts down the OTel pipeline on drop.
pub fn init() -> Option<OtelGuard> {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,lore=debug"));

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .compact();

    // Check if OTLP endpoint is configured.
    if std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok() {
        match init_otlp() {
            Ok((tracer, provider)) => {
                let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(fmt_layer)
                    .with(otel_layer)
                    .init();

                return Some(OtelGuard { provider });
            }
            Err(e) => {
                eprintln!("warning: failed to init OTel, falling back to fmt: {e}");
            }
        }
    }

    // Fallback: fmt-only subscriber.
    tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_layer)
        .init();

    None
}

fn init_otlp() -> Result<
    (opentelemetry_sdk::trace::SdkTracer, opentelemetry_sdk::trace::SdkTracerProvider),
    Box<dyn std::error::Error>,
> {
    use opentelemetry::trace::TracerProvider;
    use opentelemetry_otlp::SpanExporter;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use opentelemetry_sdk::Resource;

    let exporter = SpanExporter::builder()
        .with_tonic()
        .build()?;

    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(
            Resource::builder()
                .with_service_name("lore")
                .build(),
        )
        .build();

    let tracer = provider.tracer("lore");

    Ok((tracer, provider))
}

/// Guard that flushes and shuts down the OTel pipeline on drop.
pub struct OtelGuard {
    provider: opentelemetry_sdk::trace::SdkTracerProvider,
}

impl Drop for OtelGuard {
    fn drop(&mut self) {
        if let Err(e) = self.provider.shutdown() {
            eprintln!("otel shutdown error: {e}");
        }
    }
}
