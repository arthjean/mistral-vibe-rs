use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use opentelemetry::trace::noop::NoopTracerProvider;
use opentelemetry::trace::{Span as _, Tracer as _, TracerProvider as _};
use opentelemetry::{KeyValue, global};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SdkTracerProvider, SimpleSpanProcessor, SpanData, SpanExporter};

use super::redaction::{RedactingSpanExporter, RedactionPolicy};
use crate::sync::lock;

static OWNED: Mutex<bool> = Mutex::new(false);
static RELEASED: Condvar = Condvar::new();

pub(crate) fn exclusive() -> Exclusive {
    let mut owned = lock(&OWNED);
    while *owned {
        owned = RELEASED.wait(owned).unwrap_or_else(PoisonError::into_inner);
    }
    *owned = true;
    Exclusive
}

pub(crate) struct Exclusive;

impl Drop for Exclusive {
    fn drop(&mut self) {
        let mut owned = lock(&OWNED);
        *owned = false;
        drop(owned);
        RELEASED.notify_one();
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Collector {
    spans: Arc<Mutex<Vec<(ThreadId, SpanData)>>>,
}

impl Collector {
    pub(crate) fn spans(&self) -> Vec<SpanData> {
        let current = std::thread::current().id();
        lock(&self.spans)
            .iter()
            .filter(|(thread, _)| *thread == current)
            .map(|(_, span)| span.clone())
            .collect()
    }

    pub(crate) fn clear(&self) {
        let current = std::thread::current().id();
        lock(&self.spans).retain(|(thread, _)| *thread != current);
    }

    fn exporter(&self) -> CollectingSpanExporter {
        CollectingSpanExporter {
            spans: Arc::clone(&self.spans),
        }
    }
}

#[derive(Debug)]
struct CollectingSpanExporter {
    spans: Arc<Mutex<Vec<(ThreadId, SpanData)>>>,
}

impl SpanExporter for CollectingSpanExporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let current = std::thread::current().id();
        lock(&self.spans).extend(batch.into_iter().map(|span| (current, span)));
        Ok(())
    }
}

pub(crate) struct Harness {
    provider: SdkTracerProvider,
    collector: Collector,
}

impl Harness {
    pub(crate) fn install() -> Self {
        let collector = Collector::default();
        let provider = SdkTracerProvider::builder()
            .with_span_processor(SimpleSpanProcessor::new(collector.exporter()))
            .build();
        global::set_tracer_provider(provider.clone());
        Self {
            provider,
            collector,
        }
    }

    pub(crate) fn install_redacting(policy: RedactionPolicy) -> Self {
        let collector = Collector::default();
        let provider = SdkTracerProvider::builder()
            .with_span_processor(SimpleSpanProcessor::new(RedactingSpanExporter::new(
                collector.exporter(),
                policy,
            )))
            .build();
        global::set_tracer_provider(provider.clone());
        Self {
            provider,
            collector,
        }
    }

    pub(crate) fn record(&self, name: &'static str, attributes: Vec<KeyValue>) {
        let tracer = self.provider.tracer(super::TRACER_NAME);
        let mut span = tracer
            .span_builder(name)
            .with_attributes(attributes)
            .start(&tracer);
        span.end();
    }

    pub(crate) fn drain(&self) -> Vec<SpanData> {
        let _ = self.provider.force_flush();
        let spans = self.collector.spans();
        self.collector.clear();
        spans
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.provider.shutdown_with_timeout(Duration::from_secs(1));
        uninstall();
    }
}

pub(crate) fn uninstall() {
    global::set_tracer_provider(NoopTracerProvider::new());
}
