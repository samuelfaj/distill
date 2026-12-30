//! Starts a span processor with the first span that may leave the process.
//!
//! The batch processor owns a thread and a queue it allocates in full, which every session that exports nothing would
//! carry for its whole life.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::Duration;

use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Span, SpanData, SpanProcessor};

/// How long a span waits for the export gate to open (sign-in and telemetry mode settle during startup).
/// Matches the batch processor's default export delay, after which it would have dropped the span at the closed gate.
const GATE_WAIT: Duration = Duration::from_secs(5);
const MAX_WAITING: usize = 2048;

pub(crate) struct OnDemandProcessor<P> {
    gate_open: Box<dyn Fn() -> bool + Send + Sync>,
    start: Box<dyn Fn() -> P + Send + Sync>,
    running: OnceLock<P>,
    waiting: parking_lot::Mutex<VecDeque<SpanData>>,
    resource: Option<Resource>,
}

impl<P: SpanProcessor> OnDemandProcessor<P> {
    pub(crate) fn new(
        gate_open: impl Fn() -> bool + Send + Sync + 'static,
        start: impl Fn() -> P + Send + Sync + 'static,
    ) -> Self {
        Self {
            gate_open: Box::new(gate_open),
            start: Box::new(start),
            running: OnceLock::new(),
            waiting: parking_lot::Mutex::new(VecDeque::new()),
            resource: None,
        }
    }

    /// The running processor, started here if the gate is open; spans that were waiting go through it first.
    fn processor(&self, waiting: &mut VecDeque<SpanData>) -> Option<&P> {
        if self.running.get().is_none() && !(self.gate_open)() {
            return None;
        }
        let processor = self.running.get_or_init(|| {
            let mut processor = (self.start)();
            if let Some(resource) = &self.resource {
                processor.set_resource(resource);
            }
            processor
        });
        for span in waiting.drain(..) {
            processor.on_end(span);
        }
        Some(processor)
    }
}

impl<P> std::fmt::Debug for OnDemandProcessor<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnDemandProcessor")
            .field("running", &self.running.get().is_some())
            .finish_non_exhaustive()
    }
}

impl<P: SpanProcessor> SpanProcessor for OnDemandProcessor<P> {
    fn on_start(&self, span: &mut Span, cx: &opentelemetry::Context) {
        if let Some(processor) = self.running.get() {
            processor.on_start(span, cx);
        }
    }

    fn on_end(&self, span: SpanData) {
        if let Some(processor) = self.running.get() {
            processor.on_end(span);
            return;
        }
        let mut waiting = self.waiting.lock();
        if let Some(processor) = self.processor(&mut waiting) {
            processor.on_end(span);
            return;
        }
        while waiting
            .front()
            .is_some_and(|s| s.end_time.elapsed().is_ok_and(|age| age > GATE_WAIT))
            || waiting.len() >= MAX_WAITING
        {
            waiting.pop_front();
        }
        waiting.push_back(span);
    }

    fn force_flush(&self) -> OTelSdkResult {
        let mut waiting = self.waiting.lock();
        if waiting.is_empty() && self.running.get().is_none() {
            return Ok(());
        }
        self.processor(&mut waiting)
            .map_or(Ok(()), SpanProcessor::force_flush)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.running
            .get()
            .map_or(Ok(()), |processor| processor.shutdown_with_timeout(timeout))
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.resource = Some(resource.clone());
        if let Some(processor) = self.running.get_mut() {
            processor.set_resource(resource);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use opentelemetry::trace::{Tracer as _, TracerProvider as _};
    use opentelemetry_sdk::trace::SdkTracerProvider;

    use super::*;

    #[derive(Debug, Clone, Default)]
    struct Recorder(Arc<parking_lot::Mutex<Vec<String>>>);

    impl SpanProcessor for Recorder {
        fn on_start(&self, _span: &mut Span, _cx: &opentelemetry::Context) {}
        fn on_end(&self, span: SpanData) {
            self.0.lock().push(span.name.to_string());
        }
        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }
        fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
            Ok(())
        }
    }

    fn provider(
        gate: &Arc<AtomicBool>,
        starts: &Arc<AtomicUsize>,
        recorder: &Recorder,
    ) -> SdkTracerProvider {
        let (gate, starts, recorder) = (gate.clone(), starts.clone(), recorder.clone());
        SdkTracerProvider::builder()
            .with_span_processor(OnDemandProcessor::new(
                move || gate.load(Ordering::SeqCst),
                move || {
                    starts.fetch_add(1, Ordering::SeqCst);
                    recorder.clone()
                },
            ))
            .build()
    }

    /// A session that exports nothing must never pay for the exporter's thread and queue.
    #[test]
    fn a_closed_gate_never_starts_the_exporter() {
        let (gate, starts, recorder) = (Arc::default(), Arc::default(), Recorder::default());
        let provider = provider(&gate, &starts, &recorder);
        for _ in 0..(MAX_WAITING + 10) {
            drop(provider.tracer("t").start("span"));
        }
        provider.force_flush().expect("flush");
        provider.shutdown().expect("shutdown");
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(recorder.0.lock().is_empty());
    }

    /// Sign-in finishes after the first startup spans end; those spans must still be exported, in order.
    #[test]
    fn spans_that_ended_before_the_gate_opened_are_exported_first() {
        let (gate, starts, recorder) = (Arc::default(), Arc::default(), Recorder::default());
        let provider = provider(&gate, &starts, &recorder);
        let tracer = provider.tracer("t");
        drop(tracer.start("early-1"));
        drop(tracer.start("early-2"));
        gate.store(true, Ordering::SeqCst);
        drop(tracer.start("late-1"));
        drop(tracer.start("late-2"));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(
            *recorder.0.lock(),
            ["early-1", "early-2", "late-1", "late-2"]
        );
    }

    /// The gate can open after the last span of a short run; the flush at exit is what exports it.
    #[test]
    fn a_flush_exports_spans_still_waiting() {
        let (gate, starts, recorder) = (Arc::default(), Arc::default(), Recorder::default());
        let provider = provider(&gate, &starts, &recorder);
        drop(provider.tracer("t").start("only"));
        gate.store(true, Ordering::SeqCst);
        provider.force_flush().expect("flush");
        assert_eq!(*recorder.0.lock(), ["only"]);
    }
}
