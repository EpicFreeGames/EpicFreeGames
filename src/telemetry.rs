use std::{env, time::Duration};

use opentelemetry::{KeyValue, global, trace::TracerProvider as _};
use opentelemetry_otlp::{
    WithExportConfig as _, WithTonicConfig as _, tonic_types::metadata::MetadataMap,
};
use opentelemetry_sdk::{
    Resource,
    metrics::{PeriodicReader, SdkMeterProvider},
    propagation::TraceContextPropagator,
    trace::{Sampler, SdkTracerProvider},
};
use opentelemetry_semantic_conventions::{SCHEMA_URL, attribute::SERVICE_VERSION};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use thiserror::Error;
use tracing_opentelemetry::OpenTelemetryLayer;
use tracing_subscriber::{
    EnvFilter, filter::LevelFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

const MAX_EVENTS_PER_SPAN: u32 = 64 * 1024;
const MAX_ATTRIBUTES_PER_SPAN: u32 = 128;
const METRIC_EXPORT_INTERVAL: Duration = Duration::from_secs(15);

pub struct Telemetry {
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
}

#[derive(Debug, Error)]
pub enum TelemetryError {
    #[error("{0} must be valid Unicode")]
    NotUnicode(&'static str),
    #[error("OTEL_EXPORTER_OTLP_HEADERS contains an invalid header")]
    InvalidHeader,
    #[error("could not build the OTLP exporter")]
    Exporter(#[source] opentelemetry_otlp::ExporterBuildError),
}

fn optional_env(name: &'static str) -> Result<Option<String>, TelemetryError> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(TelemetryError::NotUnicode(name)),
    }
}

impl Telemetry {
    pub fn start() -> Result<Self, TelemetryError> {
        global::set_text_map_propagator(TraceContextPropagator::new());
        let filter = EnvFilter::builder()
            .with_default_directive(LevelFilter::INFO.into())
            .from_env_lossy();
        let Some(endpoint) = optional_env("OTEL_EXPORTER_OTLP_ENDPOINT")? else {
            tracing_subscriber::registry()
                .with(filter)
                .with(tracing_forest::ForestLayer::default())
                .init();
            return Ok(Self {
                tracer_provider: None,
                meter_provider: None,
            });
        };

        let metadata = match optional_env("OTEL_EXPORTER_OTLP_HEADERS")? {
            Some(headers) => parse_otlp_headers(&headers)?,
            None => MetadataMap::new(),
        };

        let span_exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_endpoint(endpoint.clone())
            .with_metadata(metadata.clone())
            .with_timeout(Duration::from_secs(5))
            .build()
            .map_err(TelemetryError::Exporter)?;
        let metric_exporter = opentelemetry_otlp::MetricExporter::builder()
            .with_tonic()
            .with_endpoint(endpoint.clone())
            .with_metadata(metadata)
            .with_timeout(Duration::from_secs(5))
            .build()
            .map_err(TelemetryError::Exporter)?;
        let service_name =
            optional_env("OTEL_SERVICE_NAME")?.unwrap_or_else(|| "epicfreegames".to_owned());
        let resource = Resource::builder()
            .with_schema_url(
                [KeyValue::new(SERVICE_VERSION, env!("CARGO_PKG_VERSION"))],
                SCHEMA_URL,
            )
            .with_service_name(service_name)
            .build();
        let tracer_provider = SdkTracerProvider::builder()
            .with_batch_exporter(span_exporter)
            .with_sampler(Sampler::ParentBased(Box::new(Sampler::AlwaysOn)))
            .with_max_events_per_span(MAX_EVENTS_PER_SPAN)
            .with_max_attributes_per_span(MAX_ATTRIBUTES_PER_SPAN)
            .with_resource(resource.clone())
            .build();
        let metric_reader = PeriodicReader::builder(metric_exporter)
            .with_interval(METRIC_EXPORT_INTERVAL)
            .build();
        let meter_provider = SdkMeterProvider::builder()
            .with_reader(metric_reader)
            .with_resource(resource)
            .build();
        global::set_tracer_provider(tracer_provider.clone());
        global::set_meter_provider(meter_provider.clone());
        let tracer = tracer_provider.tracer("epicfreegames");

        tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .flatten_event(true)
                    .without_time(),
            )
            .with(OpenTelemetryLayer::new(tracer))
            .init();
        tracing::info!(endpoint = %endpoint, "starting OTLP telemetry");

        Ok(Self {
            tracer_provider: Some(tracer_provider),
            meter_provider: Some(meter_provider),
        })
    }

    pub fn exports_otlp(&self) -> bool {
        self.tracer_provider.is_some()
    }

    pub async fn shutdown(mut self) {
        let tracer_provider = self.tracer_provider.take();
        let meter_provider = self.meter_provider.take();
        if tracer_provider.is_none() && meter_provider.is_none() {
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            if let Some(provider) = meter_provider
                && let Err(error) = provider.shutdown()
            {
                eprintln!("OTLP metrics shutdown failed: {error}");
            }
            if let Some(provider) = tracer_provider
                && let Err(error) = provider.shutdown()
            {
                eprintln!("OTLP tracing shutdown failed: {error}");
            }
            let _ = tx.send(());
        });
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => eprintln!("OTLP telemetry shutdown thread exited unexpectedly"),
            Err(_) => eprintln!("OTLP telemetry shutdown timed out"),
        }
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        if tokio::runtime::Handle::try_current().is_ok() {
            return;
        }
        if let Some(provider) = self.meter_provider.take()
            && let Err(error) = provider.shutdown()
        {
            eprintln!("OTLP metrics shutdown failed: {error}");
        }
        if let Some(provider) = self.tracer_provider.take()
            && let Err(error) = provider.shutdown()
        {
            eprintln!("OTLP tracing shutdown failed: {error}");
        }
    }
}

fn parse_otlp_headers(raw: &str) -> Result<MetadataMap, TelemetryError> {
    let mut headers = HeaderMap::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (name, value) = entry.split_once('=').ok_or(TelemetryError::InvalidHeader)?;
        let key = HeaderName::from_bytes(name.trim().to_ascii_lowercase().as_bytes())
            .map_err(|_| TelemetryError::InvalidHeader)?;
        let decoded =
            crate::http::percent_decode(value.trim()).ok_or(TelemetryError::InvalidHeader)?;
        let value = HeaderValue::from_str(&decoded).map_err(|_| TelemetryError::InvalidHeader)?;
        headers.insert(key, value);
    }
    Ok(MetadataMap::from_headers(headers))
}

#[cfg(test)]
mod tests {
    use super::parse_otlp_headers;

    #[test]
    fn parses_multiple_trimmed_and_percent_encoded_otlp_headers() {
        let map = parse_otlp_headers(
            " Authorization = Bearer%20secret%2Btoken , x-honeycomb-team = abc123 ",
        )
        .unwrap();
        assert_eq!(map.get("authorization").unwrap(), "Bearer secret+token");
        assert_eq!(map.get("x-honeycomb-team").unwrap(), "abc123");
    }
}
