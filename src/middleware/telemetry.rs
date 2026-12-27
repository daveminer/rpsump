use std::str::FromStr;

use anyhow::Error;
use opentelemetry::{global, trace::TracerProvider as _};
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithTonicConfig};
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracerProvider, Resource};
use tokio::time::Duration;
use tonic::metadata::{MetadataKey, MetadataMap};
use tracing::Subscriber;
use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    fmt::{self, MakeWriter},
    prelude::*,
    registry::LookupSpan,
    EnvFilter, Layer, Registry,
};

use crate::config::Settings;

/// Configure a global `tracing` subscriber. `actix-web-opentelemetry` will use this
/// for spanning on requests.
pub fn init_tracer(settings: &Settings) -> Result<SdkTracerProvider, Error> {
    global::set_text_map_propagator(TraceContextPropagator::new());

    let exporter = SpanExporter::builder()
        .with_tonic()
        .with_metadata(headers(settings))
        .with_endpoint(&settings.telemetry.receiver_url)
        .with_timeout(Duration::from_secs(10))
        .build()?;

    // Export traces in batches
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name("rpsump").build())
        .build();

    let tracer = provider.tracer("rpsump");
    global::set_tracer_provider(provider.clone());

    // TODO: remove add_directive
    let env_filter = EnvFilter::new("info").add_directive("my_crate::internal=off".parse()?);

    Registry::default()
        .with(env_filter)
        .with(hardware_log(std::io::stdout))
        .with(tracing_opentelemetry::layer().with_tracer(tracer))
        .init();

    Ok(provider)
}

/// Writes what the pump, pool, sump and garden code reports to stdout, which
/// systemd keeps in the journal. The exporter drops anything logged outside a
/// request, and their background tasks do nearly all of that.
fn hardware_log<S, W>(writer: W) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        // The journal adds its own.
        .without_time()
        .with_filter(Targets::new().with_target("rpsump::hydro", LevelFilter::INFO))
}

// Configure the headers for the telemetry exporter, including external receiver
// authentication
fn headers(settings: &Settings) -> MetadataMap {
    let mut metadata = MetadataMap::with_capacity(1);
    metadata.insert(
        MetadataKey::from_str("x-honeycomb-team").unwrap(),
        settings.telemetry.api_key.parse().unwrap(),
    );

    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct Output(Arc<Mutex<Vec<u8>>>);

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writes_hardware_events_and_nothing_else() {
        let output = Output::default();
        let writer = output.clone();
        let subscriber = Registry::default().with(hardware_log(move || writer.clone()));

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "rpsump::hydro::pool_heat", "Thermostat (dry run): Heat");
            tracing::debug!(target: "rpsump::hydro::pool_heat", "too detailed");
            tracing::info!(target: "rpsump::controllers::auth", "not hardware");
        });

        let written = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            written.trim(),
            "INFO rpsump::hydro::pool_heat: Thermostat (dry run): Heat"
        );
    }
}
