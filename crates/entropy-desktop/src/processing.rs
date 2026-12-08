// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background processing bridge connecting application state to the verified
//! async engine without blocking the UI thread.
//!
//! # Architecture and Invariants
//! - **Dedicated Worker Thread**: Owns a multi-threaded Tokio runtime running on
//!   a named background thread (`entropy-processing-worker`).
//! - **Non-Blocking UI Integration**: the frontend drains a bounded Tokio receiver
//!   without blocking its UI thread via [`ProcessingService::try_recv`].
//! - **Strict Thread Separation**: No UI-toolkit objects or handles cross thread
//!   boundaries. The worker communicates purely via standard and Tokio channels.
//! - **Verified Engine Bundle**: Engines are loaded strictly from an absolute
//!   installation root via [`EngineBundle`]. Host `PATH` is never queried.
//! - **Specific-Before-General Backend Registration**: Specialized backends
//!   ([`ImageBackend`], [`MediaBackend`], [`PdfBackend`]) precede general-purpose
//!   utility backends ([`ArchiveBackend`], [`FileUtilitiesBackend`]).
//! - **Bounded Concurrency and History**: All execution flows through
//!   [`BoundedScheduler`], enforcing concurrency permits and bounded history.
//! - **Clean Lifecycle**: Shutdown cancels all in-flight work and joins the
//!   worker thread on [`Drop`] without hanging.

use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc::RecvTimeoutError;
use std::thread::{self, JoinHandle};
#[cfg(test)]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use entropy_core::jobs::{JobError, JobId, JobProgress, JobRequest, JobResult, JobStatus};
use entropy_engine::EngineError;
use entropy_engine::archive::ArchiveBackend;
use entropy_engine::bundle::EngineBundle;
use entropy_engine::file_utils::FileUtilitiesBackend;
use entropy_engine::image_backend::ImageBackend;
use entropy_engine::media::MediaBackend;
use entropy_engine::pdf::PdfBackend;
use entropy_engine::process::ProcessRunner;
use entropy_engine::registry::BackendRegistry;
use entropy_engine::scheduler::{Backend, BoundedScheduler};

pub use std::sync::mpsc::TryRecvError;

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Commands dispatched from the application thread to the processing worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    /// Submit a job request for validation and scheduling.
    Submit(Box<JobRequest>),
    /// Cancel a specific active job by ID.
    Cancel(JobId),
    /// Cancel all currently active and pending jobs.
    CancelAll,
    /// Apply a new execution limit without interrupting running jobs.
    SetConcurrency(usize),
    /// Request snapshot of job execution history.
    RequestHistory,
    /// Clear all recorded job history.
    ClearHistory,
    /// Request clean worker shutdown and resource release.
    Shutdown,
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Events emitted by the processing worker to the application thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// Job was validated and accepted into the scheduler queue.
    Queued(JobId),
    /// Job made monotonic execution progress.
    Progress(JobId, JobProgress),
    /// Job finished execution (completed, failed, or cancelled).
    Finished(JobResult),
    /// Snapshot of recorded job history in response to [`Command::RequestHistory`].
    History(Vec<JobResult>),
    /// Fatal unrecoverable worker or engine failure.
    Fatal(String),
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced when interacting with [`ProcessingService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessingError {
    /// The background processing service worker has stopped or channel is closed.
    ServiceStopped,
    /// The bounded command queue is full; callers may retry after progress is observed.
    QueueFull,
}

impl std::fmt::Display for ProcessingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServiceStopped => write!(f, "processing service worker is stopped"),
            Self::QueueFull => write!(f, "processing queue is full; wait for active jobs"),
        }
    }
}

impl std::error::Error for ProcessingError {}

// ---------------------------------------------------------------------------
// ProcessingService
// ---------------------------------------------------------------------------

/// Asynchronous processing bridge service.
///
/// Owns a command sender to dispatch requests to a background Tokio worker thread
/// and an event receiver from which the frontend can poll processing lifecycle events.
pub struct ProcessingService {
    command_tx: tokio::sync::mpsc::Sender<Command>,
    event_rx: Mutex<tokio::sync::mpsc::Receiver<Event>>,
    worker_thread: Mutex<Option<JoinHandle<()>>>,
    initializing: Arc<AtomicBool>,
    shutdown: CancellationToken,
}

impl ProcessingService {
    /// Start asynchronous verification of the private engine bundle and then
    /// register all processing backends. Expensive hashing never blocks the UI thread.
    ///
    /// # Errors
    /// Returns [`EngineError::ManifestInvalid`] when `install_root` is not absolute.
    pub fn new(
        install_root: impl AsRef<Path>,
        concurrency: usize,
        max_history: usize,
    ) -> Result<Self, EngineError> {
        let install_root = install_root.as_ref();
        if !install_root.is_absolute() {
            return Err(EngineError::ManifestInvalid {
                path: install_root.to_path_buf(),
                reason: "engine bundle install root must be an absolute path".to_string(),
            });
        }

        let install_root = install_root.to_path_buf();
        Ok(Self::spawn_worker_with(true, move || {
            let bundle = Arc::new(EngineBundle::open(&install_root)?);
            BackendRegistry::require_engines(&bundle)?;
            let runner = Arc::new(ProcessRunner::new(Arc::clone(&bundle)));
            let mut registry = BackendRegistry::new();
            registry.register(entropy_engine::office_compress::OfficeCompressBackend::new());
            registry.register(ImageBackend::new_with_runner(Arc::clone(&runner)));
            registry.register(MediaBackend::new(Arc::clone(&runner)));
            registry.register(PdfBackend::new(Arc::clone(&runner)));
            registry.register(entropy_engine::document_backend::DocumentBackend::new());
            registry.register(
                entropy_engine::slide_backend::SlideBackend::new_with_runner(Arc::clone(&runner)),
            );
            registry.register(entropy_engine::spreadsheet_backend::SpreadsheetBackend::new());
            registry.register(entropy_engine::subtitle_backend::SubtitleBackend::new());
            registry.register(ArchiveBackend::new_with_runner(Arc::clone(&runner)));
            registry.register(FileUtilitiesBackend::new());
            let scheduler = Arc::new(BoundedScheduler::new(concurrency, max_history));
            let backend: Arc<dyn Backend> = Arc::new(registry);
            Ok((scheduler, backend))
        }))
    }

    #[cfg(test)]
    /// Helper constructor to start a `ProcessingService` with a custom or fake backend,
    /// avoiding the need for verified engine binaries.
    pub fn with_backend(backend: Arc<dyn Backend>, concurrency: usize, max_history: usize) -> Self {
        let scheduler = Arc::new(BoundedScheduler::new(concurrency, max_history));
        Self::spawn_worker_with(false, move || Ok((scheduler, backend)))
    }

    /// Spawn the worker and initialize its scheduler/backend on that thread.
    fn spawn_worker_with<F>(initializing_now: bool, factory: F) -> Self
    where
        F: FnOnce() -> Result<(Arc<BoundedScheduler>, Arc<dyn Backend>), EngineError>
            + Send
            + 'static,
    {
        Self::spawn_worker_with_event_capacity(initializing_now, factory, 1024)
    }

    fn spawn_worker_with_event_capacity<F>(
        initializing_now: bool,
        factory: F,
        event_capacity: usize,
    ) -> Self
    where
        F: FnOnce() -> Result<(Arc<BoundedScheduler>, Arc<dyn Backend>), EngineError>
            + Send
            + 'static,
    {
        let (command_tx, mut command_rx) = tokio::sync::mpsc::channel::<Command>(256);
        let (event_tx, event_rx) = tokio::sync::mpsc::channel::<Event>(event_capacity);
        let initializing = Arc::new(AtomicBool::new(initializing_now));
        let initializing_worker = Arc::clone(&initializing);
        let shutdown = CancellationToken::new();
        let shutdown_worker = shutdown.clone();

        let event_tx_worker = event_tx;
        let worker_handle = thread::Builder::new()
            .name("entropy-processing-worker".to_string())
            .spawn(move || {
                // Also clear initialization after a factory panic: receiver
                // disconnection must never look like perpetual initialization.
                struct InitializationGuard(Arc<AtomicBool>);
                impl Drop for InitializationGuard {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let initialization_guard = InitializationGuard(initializing_worker);
                let initialized = factory();
                let (scheduler, backend) = match initialized {
                    Ok(initialized) => initialized,
                    Err(error) => {
                        let _ = event_tx_worker.try_send(Event::Fatal(error.to_string()));
                        return;
                    }
                };
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = event_tx_worker.try_send(Event::Fatal(format!(
                            "failed to initialize Tokio runtime: {e}"
                        )));
                        return;
                    }
                };
                drop(initialization_guard);

                runtime.block_on(async move {
                    let mut forwarding = tokio::task::JoinSet::new();
                    loop {
                        let command = tokio::select! {
                            biased;
                            _ = shutdown_worker.cancelled() => break,
                            Some(_) = forwarding.join_next(), if !forwarding.is_empty() => continue,
                            command = command_rx.recv() => match command {
                                Some(command) => command,
                                None => break,
                            },
                        };
                        match command {
                            Command::Submit(request) => {
                                // Reject unsupported requests immediately as structured Finished failure
                                if !backend.supports(&request) {
                                    let fail_result = JobResult {
                                        id: request.id,
                                        status: JobStatus::Failed,
                                        outputs: Vec::new(),
                                        errors: vec![JobError::UnsupportedOperation {
                                            operation: request.operation,
                                            path: request
                                                .inputs
                                                .first()
                                                .cloned()
                                                .unwrap_or_default(),
                                        }],
                                        duration_ms: 0,
                                        size_delta: None,
                                    };
                                    deliver_event(&event_tx_worker, &shutdown_worker, Event::Finished(fail_result)).await;
                                } else {
                                    let job_id = request.id;
                                    if !deliver_event(&event_tx_worker, &shutdown_worker, Event::Queued(job_id)).await {
                                        break;
                                    }

                                    let handle = scheduler.submit(*request, Arc::clone(&backend));
                                    let evt_tx = event_tx_worker.clone();
                                    let event_shutdown = shutdown_worker.clone();
                                    let mut progress_rx = handle.progress_rx;
                                    let mut join_handle = handle.join_handle;

                                    forwarding.spawn(async move {
                                        let result = loop {
                                            tokio::select! {
                                                prog = progress_rx.recv() => {
                                                    match prog {
                                                        Some(p) => {
                                                            deliver_event(&evt_tx, &event_shutdown, Event::Progress(job_id, p)).await;
                                                        }
                                                        None => {
                                                            break join_handle.await;
                                                        }
                                                    }
                                                }
                                                res = &mut join_handle => {
                                                    // Drain any pending progress items before finishing
                                                    while let Ok(p) = progress_rx.try_recv() {
                                                        deliver_event(&evt_tx, &event_shutdown, Event::Progress(job_id, p)).await;
                                                    }
                                                    break res;
                                                }
                                            }
                                        };

                                        match result {
                                            Ok(res) => {
                                                deliver_event(&evt_tx, &event_shutdown, Event::Finished(res)).await;
                                            }
                                            Err(e) => {
                                                let fail_result = JobResult {
                                                    id: job_id,
                                                    status: JobStatus::Failed,
                                                    outputs: Vec::new(),
                                                    errors: vec![JobError::EngineFailed {
                                                        message: format!("task execution failed: {e}"),
                                                    }],
                                                    duration_ms: 0,
                                                    size_delta: None,
                                                };
                                                deliver_event(&evt_tx, &event_shutdown, Event::Finished(fail_result)).await;
                                            }
                                        }
                                    });
                                }
                            }
                            Command::Cancel(id) => {
                                scheduler.cancel(id);
                            }
                            Command::CancelAll => {
                                scheduler.cancel_all();
                            }
                            Command::SetConcurrency(concurrency) => {
                                scheduler.set_concurrency(concurrency);
                            }
                            Command::RequestHistory => {
                                let history = scheduler.history();
                                deliver_event(&event_tx_worker, &shutdown_worker, Event::History(history)).await;
                            }
                            Command::ClearHistory => {
                                scheduler.clear_history();
                            }
                            Command::Shutdown => {
                                shutdown_worker.cancel();
                                break;
                            }
                        }
                    }
                    // Event delivery cannot hold cancellation cleanup hostage.
                    // Close admission, cancel work, then await every forwarding
                    // task (each owns and awaits its scheduler job).
                    command_rx.close();
                    shutdown_worker.cancel();
                    scheduler.cancel_all();
                    while forwarding.join_next().await.is_some() {}
                });

            })
            .expect("failed to spawn entropy-processing-worker thread");

        Self {
            command_tx,
            event_rx: Mutex::new(event_rx),
            worker_thread: Mutex::new(Some(worker_handle)),
            initializing,
            shutdown,
        }
    }

    /// Try to receive the next event without blocking.
    ///
    /// Call this from the UI thread's event loop (e.g. a timeout or idle callback).
    pub fn try_recv(&self) -> Result<Event, TryRecvError> {
        match self.event_rx.lock() {
            Ok(mut rx) => rx.try_recv().map_err(|error| match error {
                tokio::sync::mpsc::error::TryRecvError::Empty => TryRecvError::Empty,
                tokio::sync::mpsc::error::TryRecvError::Disconnected => TryRecvError::Disconnected,
            }),
            Err(_) => Err(TryRecvError::Disconnected),
        }
    }

    /// Wait for the next event on a dedicated non-async frontend thread.
    ///
    /// A frontend must choose one consumer; do not call this from a UI loop or
    /// concurrently with `try_recv`. Shutdown closes the channel and wakes it.
    pub fn blocking_recv(&self) -> Option<Event> {
        self.event_rx.lock().ok()?.blocking_recv()
    }

    #[cfg(test)]
    /// Convenience method to poll an event, returning `None` if empty or disconnected.
    pub fn poll_event(&self) -> Option<Event> {
        self.try_recv().ok()
    }

    /// Whether private engine verification is still running.
    pub fn is_initializing(&self) -> bool {
        self.initializing.load(Ordering::Acquire)
    }
    #[cfg(test)]
    /// Receive the next event with a timeout.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
                Err(TryRecvError::Empty) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Submit a job request for execution.
    pub fn submit(&self, request: JobRequest) -> Result<JobId, ProcessingError> {
        let id = request.id;
        self.send_command(Command::Submit(Box::new(request)))?;
        Ok(id)
    }

    /// Cancel a specific active job by ID.
    pub fn cancel(&self, id: JobId) -> Result<(), ProcessingError> {
        self.send_command(Command::Cancel(id))
    }

    /// Cancel all currently pending and running jobs.
    pub fn cancel_all(&self) -> Result<(), ProcessingError> {
        self.send_command(Command::CancelAll)
    }

    /// Apply the concurrency setting to subsequent execution permits.
    pub fn set_concurrency(&self, concurrency: usize) -> Result<(), ProcessingError> {
        self.send_command(Command::SetConcurrency(concurrency))
    }

    /// Asynchronously request recorded job history. Emits [`Event::History`].
    pub fn request_history(&self) -> Result<(), ProcessingError> {
        self.send_command(Command::RequestHistory)
    }

    /// Clear recorded job history.
    pub fn clear_history(&self) -> Result<(), ProcessingError> {
        self.send_command(Command::ClearHistory)
    }

    fn send_command(&self, command: Command) -> Result<(), ProcessingError> {
        self.command_tx
            .try_send(command)
            .map_err(|error| match error {
                tokio::sync::mpsc::error::TrySendError::Full(_) => ProcessingError::QueueFull,
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    ProcessingError::ServiceStopped
                }
            })
    }

    /// Cancel all active work, close channels, and join the worker thread without hanging.
    pub fn shutdown(&self) {
        // Out-of-band cancellation works even with saturated command/event queues.
        self.shutdown.cancel();
        if let Ok(mut receiver) = self.event_rx.lock() {
            receiver.close();
        }
        if let Ok(mut lock) = self.worker_thread.lock()
            && let Some(handle) = lock.take()
        {
            let _ = handle.join();
        }
    }

    /// Returns `true` if the service command channel is open and able to receive commands.
    pub fn is_running(&self) -> bool {
        !self.shutdown.is_cancelled() && !self.command_tx.is_closed()
    }
}

impl Drop for ProcessingService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl std::fmt::Debug for ProcessingService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessingService")
            .field("is_running", &self.is_running())
            .finish()
    }
}

/// Bounded delivery yields the runtime thread and can always be interrupted by
/// shutdown, including when the UI has stopped polling its event queue.
async fn deliver_event(
    sender: &tokio::sync::mpsc::Sender<Event>,
    shutdown: &CancellationToken,
    event: Event,
) -> bool {
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => false,
        result = sender.send(event) => result.is_ok(),
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use entropy_core::capabilities::OperationId;
    use entropy_core::jobs::{
        CollisionPolicy, OperationOptions, OutputLocation, OutputNaming, OutputSpec,
    };
    use entropy_engine::scheduler::JobContext;
    use std::path::PathBuf;

    /// Fake backend for unit testing without engine binaries.
    struct FakeBackend {
        supported_op: OperationId,
        simulate_delay: Option<Duration>,
        progress_steps: u64,
    }

    impl FakeBackend {
        fn new(supported_op: OperationId) -> Self {
            Self {
                supported_op,
                simulate_delay: None,
                progress_steps: 0,
            }
        }

        fn with_progress(supported_op: OperationId, steps: u64) -> Self {
            Self {
                supported_op,
                simulate_delay: None,
                progress_steps: steps,
            }
        }

        fn with_delay(supported_op: OperationId, delay: Duration) -> Self {
            Self {
                supported_op,
                simulate_delay: Some(delay),
                progress_steps: 0,
            }
        }
    }

    #[async_trait]
    impl Backend for FakeBackend {
        fn supports(&self, request: &JobRequest) -> bool {
            request.operation == self.supported_op
        }

        async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
            if self.progress_steps > 0 {
                for i in 1..=self.progress_steps {
                    if context.is_cancelled() {
                        return JobResult {
                            id: request.id,
                            status: JobStatus::Cancelled,
                            outputs: Vec::new(),
                            errors: vec![JobError::Cancelled],
                            duration_ms: 0,
                            size_delta: None,
                        };
                    }
                    context.send_progress(JobProgress {
                        completed_items: i,
                        total_items: self.progress_steps,
                        fraction: i as f64 / self.progress_steps as f64,
                        current_item: Some(format!("step_{i}")),
                    });
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }

            if let Some(delay) = self.simulate_delay {
                tokio::select! {
                    _ = context.cancellation.cancelled() => {
                        return JobResult {
                            id: request.id,
                            status: JobStatus::Cancelled,
                            outputs: Vec::new(),
                            errors: vec![JobError::Cancelled],
                            duration_ms: 0,
                            size_delta: None,
                        };
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
            }

            if context.is_cancelled() {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Cancelled,
                    outputs: Vec::new(),
                    errors: vec![JobError::Cancelled],
                    duration_ms: 0,
                    size_delta: None,
                };
            }

            JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs: vec![PathBuf::from("/tmp/fake_output.txt")],
                errors: Vec::new(),
                duration_ms: 42,
                size_delta: Some(100),
            }
        }
    }

    fn make_test_request(op: OperationId) -> JobRequest {
        let (operation, options) = match op {
            OperationId::Inspect => (OperationId::Inspect, OperationOptions::Inspect),
            OperationId::FindDuplicates => (
                OperationId::FindDuplicates,
                OperationOptions::FindDuplicates,
            ),
            _ => (OperationId::Inspect, OperationOptions::Inspect),
        };

        JobRequest {
            id: JobId::new(),
            operation,
            inputs: vec![PathBuf::from("/tmp/test_file.png")],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options,
        }
    }

    #[test]
    fn test_queued_progress_finished_ordering() {
        let backend = Arc::new(FakeBackend::with_progress(OperationId::Inspect, 2));
        let service = ProcessingService::with_backend(backend, 2, 10);
        let req = make_test_request(OperationId::Inspect);
        let job_id = req.id;

        service.submit(req).expect("submit failed");

        let ev1 = service
            .recv_timeout(Duration::from_secs(3))
            .expect("missing queued event");
        assert_eq!(ev1, Event::Queued(job_id));

        let ev2 = service
            .recv_timeout(Duration::from_secs(3))
            .expect("missing progress 1");
        match ev2 {
            Event::Progress(id, prog) => {
                assert_eq!(id, job_id);
                assert_eq!(prog.completed_items, 1);
                assert_eq!(prog.total_items, 2);
                assert!((prog.fraction - 0.5).abs() < f64::EPSILON);
            }
            other => panic!("expected progress 1, got {other:?}"),
        }

        let ev3 = service
            .recv_timeout(Duration::from_secs(3))
            .expect("missing progress 2");
        match ev3 {
            Event::Progress(id, prog) => {
                assert_eq!(id, job_id);
                assert_eq!(prog.completed_items, 2);
                assert_eq!(prog.total_items, 2);
                assert!((prog.fraction - 1.0).abs() < f64::EPSILON);
            }
            other => panic!("expected progress 2, got {other:?}"),
        }

        let ev4 = service
            .recv_timeout(Duration::from_secs(3))
            .expect("missing finished event");
        match ev4 {
            Event::Finished(res) => {
                assert_eq!(res.id, job_id);
                assert_eq!(res.status, JobStatus::Completed);
                assert_eq!(res.outputs, vec![PathBuf::from("/tmp/fake_output.txt")]);
            }
            other => panic!("expected finished, got {other:?}"),
        }
    }

    #[test]
    fn test_cancellation() {
        let backend = Arc::new(FakeBackend::with_delay(
            OperationId::Inspect,
            Duration::from_secs(5),
        ));
        let service = ProcessingService::with_backend(backend, 2, 10);
        let req = make_test_request(OperationId::Inspect);
        let job_id = req.id;

        service.submit(req).expect("submit failed");

        let ev1 = service
            .recv_timeout(Duration::from_secs(2))
            .expect("missing queued");
        assert_eq!(ev1, Event::Queued(job_id));

        service.cancel(job_id).expect("cancel failed");

        let ev2 = service
            .recv_timeout(Duration::from_secs(2))
            .expect("missing finished event");
        match ev2 {
            Event::Finished(res) => {
                assert_eq!(res.id, job_id);
                assert_eq!(res.status, JobStatus::Cancelled);
                assert!(res.errors.contains(&JobError::Cancelled));
            }
            other => panic!("expected finished cancelled, got {other:?}"),
        }
    }

    #[test]
    fn test_unsupported_structured_failure() {
        let backend = Arc::new(FakeBackend::new(OperationId::Inspect));
        let service = ProcessingService::with_backend(backend, 2, 10);

        let req = make_test_request(OperationId::FindDuplicates);
        let job_id = req.id;

        service.submit(req).expect("submit failed");

        let ev = service
            .recv_timeout(Duration::from_secs(2))
            .expect("missing event");
        match ev {
            Event::Finished(res) => {
                assert_eq!(res.id, job_id);
                assert_eq!(res.status, JobStatus::Failed);
                assert_eq!(
                    res.errors,
                    vec![JobError::UnsupportedOperation {
                        operation: OperationId::FindDuplicates,
                        path: PathBuf::from("/tmp/test_file.png"),
                    }]
                );
            }
            other => panic!("expected finished failure without queued, got {other:?}"),
        }
    }

    #[test]
    fn test_bounded_history() {
        let backend = Arc::new(FakeBackend::new(OperationId::Inspect));
        let service = ProcessingService::with_backend(backend, 1, 2);

        let req1 = make_test_request(OperationId::Inspect);
        let req2 = make_test_request(OperationId::Inspect);
        let req3 = make_test_request(OperationId::Inspect);

        service.submit(req1).unwrap();
        service.submit(req2).unwrap();
        service.submit(req3).unwrap();

        let mut finished_count = 0;
        while finished_count < 3 {
            let ev = service
                .recv_timeout(Duration::from_secs(3))
                .expect("missing event");
            if let Event::Finished(_) = ev {
                finished_count += 1;
            }
        }

        service.request_history().expect("request history failed");
        let ev = service
            .recv_timeout(Duration::from_secs(2))
            .expect("missing history event");
        match ev {
            Event::History(items) => {
                assert_eq!(items.len(), 2, "history must be bounded to max_history=2");
            }
            other => panic!("expected history event, got {other:?}"),
        }

        service.clear_history().expect("clear history failed");
        service.request_history().expect("request history failed");
        let ev2 = service
            .recv_timeout(Duration::from_secs(2))
            .expect("missing history event");
        match ev2 {
            Event::History(items) => {
                assert!(items.is_empty(), "history must be empty after clear");
            }
            other => panic!("expected history event, got {other:?}"),
        }
    }

    #[test]
    fn test_clean_drop() {
        let backend = Arc::new(FakeBackend::with_delay(
            OperationId::Inspect,
            Duration::from_secs(10),
        ));
        let service = ProcessingService::with_backend(backend, 2, 10);
        let req = make_test_request(OperationId::Inspect);
        service.submit(req).unwrap();

        let start = std::time::Instant::now();
        drop(service);
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(1500),
            "drop should join thread promptly, took {elapsed:?}"
        );
    }

    #[test]
    fn test_try_recv_and_poll() {
        let backend = Arc::new(FakeBackend::new(OperationId::Inspect));
        let service = ProcessingService::with_backend(backend, 2, 10);

        assert_eq!(service.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(service.poll_event(), None);
    }

    #[test]
    fn blocking_frontend_receives_completion_and_wakes_on_shutdown() {
        let service = Arc::new(ProcessingService::with_backend(
            Arc::new(FakeBackend::new(OperationId::Inspect)),
            1,
            4,
        ));
        let request = make_test_request(OperationId::Inspect);
        let id = request.id;
        let (completed_tx, completed_rx) = std::sync::mpsc::sync_channel(0);
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let receiver_service = Arc::clone(&service);
        let receiver = thread::spawn(move || {
            while let Some(event) = receiver_service.blocking_recv() {
                if let Event::Finished(result) = event {
                    completed_tx.send(result).unwrap();
                }
            }
            closed_tx.send(()).unwrap();
        });
        service.submit(request).unwrap();
        let result = completed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(result.id, id);
        assert_eq!(result.status, JobStatus::Completed);
        let shutdown = thread::spawn(move || service.shutdown());
        closed_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("shutdown must wake an idle blocking frontend");
        shutdown.join().unwrap();
        receiver.join().unwrap();
    }

    #[test]
    fn test_cancel_all() {
        let backend = Arc::new(FakeBackend::with_delay(
            OperationId::Inspect,
            Duration::from_secs(10),
        ));
        let service = ProcessingService::with_backend(backend, 2, 10);

        let req1 = make_test_request(OperationId::Inspect);
        let req2 = make_test_request(OperationId::Inspect);

        service.submit(req1).unwrap();
        service.submit(req2).unwrap();

        let mut queued = 0;
        while queued < 2 {
            if let Event::Queued(_) = service.recv_timeout(Duration::from_secs(2)).unwrap() {
                queued += 1;
            }
        }

        service.cancel_all().unwrap();

        let mut cancelled = 0;
        while cancelled < 2 {
            if let Event::Finished(res) = service.recv_timeout(Duration::from_secs(3)).unwrap() {
                assert_eq!(res.status, JobStatus::Cancelled);
                cancelled += 1;
            }
        }
    }

    struct CancellationCleanupBackend {
        started: std::sync::mpsc::Sender<()>,
        cleaned: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Backend for CancellationCleanupBackend {
        fn supports(&self, _: &JobRequest) -> bool {
            true
        }

        async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
            self.started.send(()).unwrap();
            context.send_progress(JobProgress {
                completed_items: 0,
                total_items: 1,
                fraction: 0.5,
                current_item: Some("waiting for cancellation".into()),
            });
            context.cancellation.cancelled().await;
            // Model asynchronous process-group termination and staging cleanup.
            tokio::time::sleep(Duration::from_millis(350)).await;
            self.cleaned.store(true, Ordering::Release);
            JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: 350,
                size_delta: None,
            }
        }
    }

    #[test]
    fn shutdown_drains_cancellation_with_a_full_event_queue() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let cleaned = Arc::new(AtomicBool::new(false));
        let backend: Arc<dyn Backend> = Arc::new(CancellationCleanupBackend {
            started: started_tx,
            cleaned: Arc::clone(&cleaned),
        });
        let service = ProcessingService::spawn_worker_with_event_capacity(
            false,
            move || Ok((Arc::new(BoundedScheduler::new(1, 4)), backend)),
            1,
        );
        service
            .submit(make_test_request(OperationId::Inspect))
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // Queued occupies the only event slot; no UI receiver drains progress.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            service.shutdown();
            done_tx.send(()).unwrap();
        });
        done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("shutdown must unblock event forwarding and await cancellation cleanup");
        worker.join().unwrap();
        assert!(cleaned.load(Ordering::Acquire));
    }

    #[test]
    fn concurrency_changes_reach_the_running_service() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let backend = Arc::new(CancellationCleanupBackend {
            started: started_tx,
            cleaned: Arc::new(AtomicBool::new(false)),
        });
        let service = ProcessingService::with_backend(backend, 1, 4);
        service
            .submit(make_test_request(OperationId::Inspect))
            .unwrap();
        service
            .submit(make_test_request(OperationId::Inspect))
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            started_rx.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        );
        service.set_concurrency(2).unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("increasing concurrency must start the queued job before the first finishes");
        service.cancel_all().unwrap();
        let mut finished = 0;
        while finished < 2 {
            if let Event::Finished(result) = service.recv_timeout(Duration::from_secs(3)).unwrap() {
                assert_eq!(result.status, JobStatus::Cancelled);
                finished += 1;
            }
        }
    }

    #[test]
    fn test_invalid_install_root() {
        let res = ProcessingService::new("relative/path", 2, 10);
        match res {
            Err(EngineError::ManifestInvalid { reason, .. }) => {
                assert!(reason.contains("absolute"));
            }
            Err(other) => panic!("expected ManifestInvalid with absolute reason, got {other:?}"),
            Ok(_) => panic!("expected error for relative path, got Ok"),
        }
    }
}
