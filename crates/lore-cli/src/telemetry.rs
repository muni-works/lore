//! OpenTelemetry setup for lore.
//!
//! When OTEL_EXPORTER_OTLP_ENDPOINT is set, traces and metrics are exported via OTLP:
//! gRPC (tonic) by default, or OTLP/HTTP protobuf with
//! `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`. HTTP uses a blocking client on the
//! exporters' own threads, so it works from lore's synchronous commands (`vec-build`);
//! gRPC needs a tokio runtime around the export. Otherwise only the fmt subscriber is
//! used (logs to stderr).
//!
//! Daemonized commands call [`init`] after the fork (see `run_daemon`): exporter threads
//! started before it wouldn't exist in the child.

use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::TraceContextExt;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Initialize the tracing subscriber with optional OpenTelemetry export.
///
/// Returns an optional guard that shuts down the OTel pipeline on drop.
pub fn init() -> Option<OtelGuard> {
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,lore=debug"));

    let fmt_layer = tracing_subscriber::fmt::layer().with_target(true).compact();

    // Check if OTLP endpoint is configured.
    if std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok() {
        match init_otlp() {
            Ok((tracer, provider, meters)) => {
                let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);

                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(fmt_layer)
                    .with(otel_layer)
                    .init();

                return Some(OtelGuard { provider, meters });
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

fn http() -> bool {
    std::env::var("OTEL_EXPORTER_OTLP_PROTOCOL").is_ok_and(|p| p.starts_with("http"))
}

#[allow(clippy::type_complexity)]
fn init_otlp() -> Result<
    (
        opentelemetry_sdk::trace::SdkTracer,
        opentelemetry_sdk::trace::SdkTracerProvider,
        opentelemetry_sdk::metrics::SdkMeterProvider,
    ),
    Box<dyn std::error::Error>,
> {
    use opentelemetry::trace::TracerProvider;
    use opentelemetry_otlp::{MetricExporter, SpanExporter, WithExportConfig};
    use opentelemetry_sdk::Resource;
    use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
    use opentelemetry_sdk::trace::SdkTracerProvider;

    let resource = Resource::builder().with_service_name("lore").build();
    let (spans, metrics) = if http() {
        // The SDK's HTTP exporter wants the per-signal URL when given an endpoint.
        let base = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
        let base = base.trim_end_matches('/');
        (
            SpanExporter::builder()
                .with_http()
                .with_endpoint(format!("{base}/v1/traces"))
                .build()?,
            MetricExporter::builder()
                .with_http()
                .with_endpoint(format!("{base}/v1/metrics"))
                .build()?,
        )
    } else {
        (
            SpanExporter::builder().with_tonic().build()?,
            MetricExporter::builder().with_tonic().build()?,
        )
    };

    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(spans)
        .with_resource(resource.clone())
        .build();
    let meters = SdkMeterProvider::builder()
        .with_reader(PeriodicReader::builder(metrics).build())
        .with_resource(resource)
        .build();
    opentelemetry::global::set_meter_provider(meters.clone());
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );

    let tracer = provider.tracer("lore");

    Ok((tracer, provider, meters))
}

/// The W3C `traceparent` for `span`, to send with a request so the server's spans are its
/// children. `None` when the span isn't exported (no OTLP endpoint, or filtered out).
pub fn traceparent(span: &tracing::Span) -> Option<String> {
    let cx = span.context();
    if !cx.span().span_context().is_valid() {
        return None;
    }
    let mut carrier = std::collections::HashMap::new();
    opentelemetry_sdk::propagation::TraceContextPropagator::new().inject_context(&cx, &mut carrier);
    carrier.remove("traceparent")
}

/// Guard that flushes and shuts down the OTel pipeline on drop.
pub struct OtelGuard {
    provider: opentelemetry_sdk::trace::SdkTracerProvider,
    meters: opentelemetry_sdk::metrics::SdkMeterProvider,
}

impl Drop for OtelGuard {
    fn drop(&mut self) {
        if let Err(e) = self.meters.shutdown() {
            eprintln!("otel metrics shutdown error: {e}");
        }
        if let Err(e) = self.provider.shutdown() {
            eprintln!("otel shutdown error: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry::trace::TracerProvider as _;

    #[test]
    fn traceparent_carries_the_span() {
        // No export: a span with no OTel context gives no header.
        assert_eq!(traceparent(&tracing::Span::none()), None);

        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
        let sub = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("t")));
        tracing::subscriber::with_default(sub, || {
            let span = tracing::info_span!("vec.embed");
            let tp = traceparent(&span).expect("a traceparent");
            let sc = span.context().span().span_context().clone();
            assert_eq!(tp, format!("00-{}-{}-01", sc.trace_id(), sc.span_id()),);
        });
    }
}
