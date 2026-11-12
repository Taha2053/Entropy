// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background processing bridge connecting application state to the verified
//! async engine without blocking the UI thread.
//!
//! # Architecture and Invariants
//! - **Dedicated Worker Thread**: Owns a multi-threaded Tokio runtime running on
//!   a named background thread (`entropy-processing-worker`).
//! - **Non-Blocking UI Integration**: GTK polls a standard receiver on the main
//!   thread via [`ProcessingService::try_recv`]. CPU usage remains zero while idle.
//! - **Strict Thread Separation**: No GTK/GLib objects or handles cross thread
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
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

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
    Submit(JobRequest),
    /// Cancel a specific active job by ID.
    Cancel(JobId),
    /// Cancel all currently active and pending jobs.
    CancelAll,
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
/// and an event receiver from which GTK can poll processing lifecycle events.
pub struct ProcessingService {
    command_tx: tokio::sync::mpsc::Sender<Command>,
    event_rx: Mutex<Receiver<Event>>,
    worker_thread: Mutex<Option<JoinHandle<()>>>,
    initializing: Arc<AtomicBool>,
}

impl ProcessingService {
    /// Start asynchronous verification of the private engine bundle and then
    /// register all processing backends. Expensive hashing never blocks GTK.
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
            let runner = Arc::new(ProcessRunner::new(Arc::clone(&bundle)));
            let mut registry = BackendRegistry::new();
            registry.register(ImageBackend::new_with_runner(Arc::clone(&runner)));
            registry.register(MediaBackend::new(Arc::clone(&runner)));
            registry.register(PdfBackend::new(Arc::clone(&runner)));
            registry.register(entropy_engine::document_backend::DocumentBackend::new());
            registry.register(
                entropy_engine::slide_backend::SlideBackend::new_with_runner(Arc::clone(&runner)),
            );
            registry.register(entropy_engine::spreadsheet_backend::SpreadsheetBackend::new());
            registry.register(entropy_engine::subtitle_backend::SubtitleBackend::new());
            registry.register(ArchiveBackend::new());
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
        let (command_tx, mut command_rx) = tokio::sync::mpsc::channel::<Command>(256);
        let (event_tx, event_rx) = mpsc::sync_channel::<Event>(1024);
        let initializing = Arc::new(AtomicBool::new(initializing_now));
        let initializing_worker = Arc::clone(&initializing);

        let event_tx_worker = event_tx.clone();
        let worker_handle = thread::Builder::new()
            .name("entropy-processing-worker".to_string())
            .spawn(move || {
                let initialized = factory();
                initializing_worker.store(false, Ordering::Release);
                let (scheduler, backend) = match initialized {
                    Ok(initialized) => initialized,
                    Err(error) => {
                        let _ = event_tx_worker.send(Event::Fatal(error.to_string()));
                        return;
                    }
                };
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = event_tx_worker.send(Event::Fatal(format!(
                            "failed to initialize Tokio runtime: {e}"
                        )));
                        return;
                    }
                };

                runtime.block_on(async move {
                    while let Some(command) = command_rx.recv().await {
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
                                    let _ = event_tx_worker.send(Event::Finished(fail_result));
                                } else {
                                    let job_id = request.id;
                                    let _ = event_tx_worker.send(Event::Queued(job_id));

                                    let handle = scheduler.submit(request, Arc::clone(&backend));
                                    let evt_tx = event_tx_worker.clone();
                                    let mut progress_rx = handle.progress_rx;
                                    let mut join_handle = handle.join_handle;

                                    tokio::spawn(async move {
                                        let result = loop {
                                            tokio::select! {
                                                prog = progress_rx.recv() => {
                                                    match prog {
                                                        Some(p) => {
                                                            let _ = evt_tx.send(Event::Progress(job_id, p));
                                                        }
                                                        None => {
                                                            break join_handle.await;
                                                        }
                                                    }
                                                }
                                                res = &mut join_handle => {
                                                    // Drain any pending progress items before finishing
                                                    while let Ok(p) = progress_rx.try_recv() {
                                                        let _ = evt_tx.send(Event::Progress(job_id, p));
                                                    }
                                                    break res;
                                                }
                                            }
                                        };

                                        match result {
                                            Ok(res) => {
                                                let _ = evt_tx.send(Event::Finished(res));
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
                                                let _ = evt_tx.send(Event::Finished(fail_result));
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
                            Command::RequestHistory => {
                                let history = scheduler.history();
                                let _ = event_tx_worker.send(Event::History(history));
                            }
                            Command::ClearHistory => {
                                scheduler.clear_history();
                            }
                            Command::Shutdown => {
                                scheduler.cancel_all();
                                break;
                            }
                        }
                    }
                });

                // Drain with a bounded timeout to prevent hanging on drop
                runtime.shutdown_timeout(Duration::from_millis(250));
            })
            .expect("failed to spawn entropy-processing-worker thread");

        Self {
            command_tx,
            event_rx: Mutex::new(event_rx),
            worker_thread: Mutex::new(Some(worker_handle)),
            initializing,
        }
    }

    /// Try to receive the next event without blocking.
    ///
    /// Call this from the GTK main loop (e.g. within a glib timeout or idle callback).
    pub fn try_recv(&self) -> Result<Event, TryRecvError> {
        match self.event_rx.lock() {
            Ok(rx) => rx.try_recv(),
            Err(_) => Err(TryRecvError::Disconnected),
        }
    }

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
        match self.event_rx.lock() {
            Ok(rx) => rx.recv_timeout(timeout),
            Err(_) => Err(RecvTimeoutError::Disconnected),
        }
    }

    /// Submit a job request for execution.
    pub fn submit(&self, request: JobRequest) -> Result<JobId, ProcessingError> {
        let id = request.id;
        self.send_command(Command::Submit(request))?;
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
        let _ = self.command_tx.blocking_send(Command::Shutdown);
        if let Ok(mut lock) = self.worker_thread.lock()
            && let Some(handle) = lock.take()
        {
            let _ = handle.join();
        }
    }

    /// Returns `true` if the service command channel is open and able to receive commands.
    pub fn is_running(&self) -> bool {
        !self.command_tx.is_closed()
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
