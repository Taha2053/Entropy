//! Concurrency-bounded job scheduler and history tracking.
//!
//! Enforces:
//! - Configurable concurrency bound via a Tokio semaphore
//! - Cancellation token hierarchy and responsive cancellation propagation
//! - Monotonic progress reporting per job
//! - Bounded historical job results
//! - Accurate duration timing and byte-size difference calculation
//! - Strict status transitions: Pending -> Running -> Completed / Failed / Cancelled

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use entropy_core::jobs::{JobError, JobId, JobProgress, JobRequest, JobResult, JobStatus};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Asynchronous processing backend for jobs.
#[async_trait::async_trait]
pub trait Backend: Send + Sync {
    /// True if this backend can handle the given request.
    fn supports(&self, request: &JobRequest) -> bool;

    /// Execute under cooperative cancellation. Implementations must propagate the
    /// token through blocking/process work, check it before output publication,
    /// and await cleanup before returning. A completed publication is not undone
    /// or relabelled merely because cancellation arrives afterwards.
    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult;
}

/// Execution context supplied to a running backend.
#[derive(Clone)]
pub struct JobContext {
    pub cancellation: CancellationToken,
    pub progress: tokio::sync::mpsc::Sender<JobProgress>,
    batch_limit: usize,
}

impl JobContext {
    /// Create a new execution context.
    pub fn new(
        cancellation: CancellationToken,
        progress: tokio::sync::mpsc::Sender<JobProgress>,
    ) -> Self {
        Self {
            cancellation,
            progress,
            batch_limit: usize::MAX,
        }
    }

    /// True if cancellation has been requested for this job.
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    /// Emit progress for this job.
    pub fn send_progress(&self, progress: JobProgress) {
        let _ = self.progress.try_send(progress);
    }

    /// Run bounded blocking work, report completions as they arrive, then
    /// return results in input order. Drain in-flight work on cancellation or
    /// when a completion callback asks us to stop taking new inputs.
    pub(crate) async fn run_batch<T, F>(
        &self,
        inputs: &[std::path::PathBuf],
        process: F,
        mut completed: impl FnMut(usize, usize, &Result<T, JobError>) -> bool,
    ) -> Vec<Result<T, JobError>>
    where
        T: Send + 'static,
        F: Fn(&std::path::Path, &CancellationToken) -> Result<T, JobError> + Send + Sync + 'static,
    {
        let limit = self
            .batch_limit
            .min(std::thread::available_parallelism().map_or(1, usize::from))
            .min(4);
        let mut tasks = tokio::task::JoinSet::new();
        let mut active = HashMap::with_capacity(limit);
        let process = Arc::new(process);
        let mut results = Vec::new();
        let mut next = 0;
        let mut keep_scheduling = true;
        loop {
            while next < inputs.len()
                && tasks.len() < limit
                && keep_scheduling
                && !self.is_cancelled()
            {
                let input = inputs[next].clone();
                let process = Arc::clone(&process);
                let token = self.cancellation.clone();
                let task = tasks.spawn_blocking(move || {
                    if token.is_cancelled() {
                        return Err(JobError::Cancelled);
                    }
                    process(&input, &token)
                });
                active.insert(task.id(), next);
                next += 1;
            }
            let Some(joined) = tasks.join_next_with_id().await else {
                break;
            };
            let (id, result) = match joined {
                Ok(pair) => pair,
                Err(error) => (
                    error.id(),
                    Err(JobError::EngineFailed {
                        message: format!("blocking task failed: {error}"),
                    }),
                ),
            };
            let index = active.remove(&id).expect("every spawned task is tracked");
            keep_scheduling &= completed(index, results.len() + 1, &result);
            results.push((index, result));
        }
        results.sort_unstable_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, result)| result).collect()
    }

    pub(crate) fn report_batch_progress(
        &self,
        inputs: &[std::path::PathBuf],
        index: usize,
        completed: usize,
    ) {
        self.send_progress(JobProgress {
            completed_items: completed as u64,
            total_items: inputs.len() as u64,
            fraction: completed as f64 / inputs.len() as f64,
            current_item: inputs[index]
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        });
    }
}

/// Handle to a submitted job.
pub struct JobHandle {
    pub id: JobId,
    pub cancellation: CancellationToken,
    pub progress_rx: tokio::sync::mpsc::Receiver<JobProgress>,
    pub join_handle: tokio::task::JoinHandle<JobResult>,
}

impl JobHandle {
    /// The unique identifier of the job.
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Cancel the job.
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Await job completion and return the final `JobResult`.
    pub async fn wait(self) -> Result<JobResult, tokio::task::JoinError> {
        self.join_handle.await
    }
}

/// Tracks internal state for an active job.
struct ActiveJobState {
    status: JobStatus,
    cancellation: CancellationToken,
    last_progress: JobProgress,
}

struct SchedulerState {
    active_jobs: HashMap<JobId, ActiveJobState>,
    history: VecDeque<JobResult>,
}

struct ConcurrencyState {
    limit: usize,
    running: usize,
}

struct ConcurrencyLimit {
    state: Mutex<ConcurrencyState>,
    changed: Notify,
}

impl ConcurrencyLimit {
    async fn acquire(self: Arc<Self>) -> RunningPermit {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                if state.running < state.limit {
                    state.running += 1;
                    return RunningPermit(Arc::clone(&self));
                }
            }
            changed.await;
        }
    }
}

struct RunningPermit(Arc<ConcurrencyLimit>);

impl Drop for RunningPermit {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().running -= 1;
        self.0.changed.notify_one();
    }
}

/// Created before spawning, so even an abort before the first poll is terminal.
struct ActiveJobGuard {
    state: Arc<Mutex<SchedulerState>>,
    id: JobId,
    cancellation: CancellationToken,
    max_history: usize,
    armed: bool,
}

impl ActiveJobGuard {
    fn finish(&mut self, result: JobResult) {
        // Runs from Drop during unwinding; a poisoned lock must not abort.
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active_jobs.remove(&self.id);
        BoundedScheduler::push_history(&mut state.history, result, self.max_history);
        self.armed = false;
    }
}

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let cancelled = self.cancellation.is_cancelled() && !std::thread::panicking();
        self.cancellation.cancel();
        self.finish(JobResult {
            id: self.id,
            status: if cancelled {
                JobStatus::Cancelled
            } else {
                JobStatus::Failed
            },
            outputs: Vec::new(),
            errors: vec![if cancelled {
                JobError::Cancelled
            } else {
                JobError::EngineFailed {
                    message: "job worker panicked or was aborted before completion".to_string(),
                }
            }],
            duration_ms: 0,
            size_delta: None,
        });
    }
}

/// Bounded scheduler enforcing concurrency limits and tracking job lifecycle.
pub struct BoundedScheduler {
    concurrency: Arc<ConcurrencyLimit>,
    max_history: usize,
    state: Arc<Mutex<SchedulerState>>,
}

impl BoundedScheduler {
    /// Create a new scheduler with `concurrency` permits and bounded `max_history` capacity.
    pub fn new(concurrency: usize, max_history: usize) -> Self {
        let permits = concurrency.max(1);
        Self {
            concurrency: Arc::new(ConcurrencyLimit {
                state: Mutex::new(ConcurrencyState {
                    limit: permits,
                    running: 0,
                }),
                changed: Notify::new(),
            }),
            max_history,
            state: Arc::new(Mutex::new(SchedulerState {
                active_jobs: HashMap::new(),
                history: VecDeque::new(),
            })),
        }
    }

    /// The maximum configured concurrency limit.
    pub fn concurrency(&self) -> usize {
        self.concurrency.state.lock().unwrap().limit
    }

    /// Apply a new concurrency bound without interrupting running jobs.
    /// Reductions delay new work until the running count falls below the limit.
    pub fn set_concurrency(&self, concurrency: usize) {
        self.concurrency.state.lock().unwrap().limit = concurrency.max(1);
        self.concurrency.changed.notify_waiters();
    }

    /// Maximum running plus queued jobs retained in memory.
    pub fn capacity(&self) -> usize {
        self.concurrency().saturating_add(64)
    }

    /// Number of concurrency permits currently available.
    pub fn available_permits(&self) -> usize {
        let state = self.concurrency.state.lock().unwrap();
        state.limit.saturating_sub(state.running)
    }

    /// Submit a job request for execution using `backend`.
    ///
    /// Validates request invariants first; if validation fails, the job immediately
    /// transitions to `Failed` and is recorded in history.
    pub fn submit(&self, request: JobRequest, backend: Arc<dyn Backend>) -> JobHandle {
        let job_id = request.id;
        let job_cancellation = CancellationToken::new();
        let (user_progress_tx, user_progress_rx) = tokio::sync::mpsc::channel(64);
        let (internal_progress_tx, mut internal_progress_rx) =
            tokio::sync::mpsc::channel::<JobProgress>(64);

        let initial_progress = JobProgress::zero(request.inputs.len() as u64);

        // 1. Validate request upfront
        let validation_errors = entropy_core::jobs::validate_request(&request);
        if !validation_errors.is_empty() {
            let error_msg = validation_errors
                .into_iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; ");
            let result = JobResult {
                id: job_id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::InvalidRequest { message: error_msg }],
                duration_ms: 0,
                size_delta: None,
            };

            {
                let mut state = self.state.lock().unwrap();
                Self::push_history(&mut state.history, result.clone(), self.max_history);
            }

            let join_handle = tokio::spawn(async move { result });
            return JobHandle {
                id: job_id,
                cancellation: job_cancellation,
                progress_rx: user_progress_rx,
                join_handle,
            };
        }

        // 2. Register job as Pending, rejecting excess queued work before
        // spawning progress or worker tasks.
        {
            let mut state = self.state.lock().unwrap();
            let duplicate = state.active_jobs.contains_key(&job_id);
            if duplicate || state.active_jobs.len() >= self.capacity() {
                let result = JobResult {
                    id: job_id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::InvalidRequest {
                        message: if duplicate {
                            "job ID is already active".to_string()
                        } else {
                            format!(
                                "scheduler capacity reached ({} running or queued jobs)",
                                self.capacity()
                            )
                        },
                    }],
                    duration_ms: 0,
                    size_delta: None,
                };
                Self::push_history(&mut state.history, result.clone(), self.max_history);
                let join_handle = tokio::spawn(async move { result });
                return JobHandle {
                    id: job_id,
                    cancellation: job_cancellation,
                    progress_rx: user_progress_rx,
                    join_handle,
                };
            }
            state.active_jobs.insert(
                job_id,
                ActiveJobState {
                    status: JobStatus::Pending,
                    cancellation: job_cancellation.clone(),
                    last_progress: initial_progress,
                },
            );
        }

        // The guard is captured by the future before spawn, covering aborts
        // before its first poll as well as backend unwinding.
        let mut guard = ActiveJobGuard {
            state: Arc::clone(&self.state),
            id: job_id,
            cancellation: job_cancellation.clone(),
            max_history: self.max_history,
            armed: true,
        };
        let concurrency = Arc::clone(&self.concurrency);
        let state = Arc::clone(&self.state);
        let token = job_cancellation.clone();

        let join_handle = tokio::spawn(async move {
            let cancelled_result = || JobResult {
                id: job_id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: 0,
                size_delta: None,
            };
            let permit = tokio::select! {
                biased;
                _ = token.cancelled() => {
                    let result = cancelled_result();
                    guard.finish(result.clone());
                    return result;
                }
                permit = concurrency.acquire() => permit,
            };

            if token.is_cancelled() {
                let result = cancelled_result();
                guard.finish(result.clone());
                return result;
            }

            // Mark job as Running
            let started_at = Instant::now();
            {
                let mut s = state.lock().unwrap();
                if let Some(active) = s.active_jobs.get_mut(&job_id) {
                    active.status = JobStatus::Running;
                }
            }

            let input_paths = request.inputs.clone();
            let mut context = JobContext::new(token.clone(), internal_progress_tx);
            context.batch_limit = permit.0.state.lock().unwrap().limit;

            // Progress forwarding lives in this worker, not an untracked task.
            // Do not drop execution on cancellation: blocking work and process
            // groups must complete their cancellation cleanup before we finish.
            let execution = backend.execute(request, context);
            tokio::pin!(execution);
            let mut monotonic_fraction = 0.0f64;
            let mut monotonic_items = 0u64;
            let mut forward_progress = |mut progress: JobProgress| {
                monotonic_fraction = monotonic_fraction.max(progress.fraction.clamp(0.0, 1.0));
                monotonic_items = monotonic_items.max(progress.completed_items);
                progress.fraction = monotonic_fraction;
                progress.completed_items = monotonic_items;
                if let Some(active) = state.lock().unwrap().active_jobs.get_mut(&job_id) {
                    active.last_progress = progress.clone();
                }
                let _ = user_progress_tx.try_send(progress);
            };
            let mut result = loop {
                tokio::select! {
                    result = &mut execution => break result,
                    Some(progress) = internal_progress_rx.recv() => forward_progress(progress),
                }
            };
            while let Ok(progress) = internal_progress_rx.try_recv() {
                forward_progress(progress);
            }

            let elapsed_ms = started_at.elapsed().as_millis() as u64;
            if result.duration_ms == 0 {
                result.duration_ms = elapsed_ms;
            }

            // Invariant: calculate size_delta if omitted and sizes are detectable
            if result.size_delta.is_none() {
                let in_bytes: u64 = input_paths
                    .iter()
                    .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                    .sum();
                let out_bytes: u64 = result
                    .outputs
                    .iter()
                    .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                    .sum();
                if in_bytes > 0 || out_bytes > 0 {
                    result.size_delta = Some(out_bytes as i64 - in_bytes as i64);
                }
            }

            guard.finish(result.clone());

            result
        });

        JobHandle {
            id: job_id,
            cancellation: job_cancellation,
            progress_rx: user_progress_rx,
            join_handle,
        }
    }

    /// Cancel a specific active job by ID.
    pub fn cancel(&self, id: JobId) -> bool {
        let state = self.state.lock().unwrap();
        if let Some(active) = state.active_jobs.get(&id) {
            active.cancellation.cancel();
            true
        } else {
            false
        }
    }

    /// Cancel all currently pending and running jobs.
    pub fn cancel_all(&self) {
        let cancellations = {
            let state = self.state.lock().unwrap();
            state
                .active_jobs
                .values()
                .map(|job| job.cancellation.clone())
                .collect::<Vec<_>>()
        };
        for cancellation in cancellations {
            cancellation.cancel();
        }
    }

    /// Query the current status of a job.
    pub fn status(&self, id: JobId) -> Option<JobStatus> {
        let state = self.state.lock().unwrap();
        if let Some(active) = state.active_jobs.get(&id) {
            return Some(active.status);
        }
        for item in state.history.iter().rev() {
            if item.id == id {
                return Some(item.status);
            }
        }
        None
    }

    /// Query the latest progress for an active job.
    pub fn progress(&self, id: JobId) -> Option<JobProgress> {
        let state = self.state.lock().unwrap();
        state.active_jobs.get(&id).map(|a| a.last_progress.clone())
    }

    /// Return a copy of the recorded job history.
    pub fn history(&self) -> Vec<JobResult> {
        let state = self.state.lock().unwrap();
        state.history.iter().cloned().collect()
    }

    /// Clear recorded history.
    pub fn clear_history(&self) {
        let mut state = self.state.lock().unwrap();
        state.history.clear();
    }

    /// Total count of active (pending or running) jobs.
    pub fn active_count(&self) -> usize {
        let state = self.state.lock().unwrap();
        state
            .active_jobs
            .values()
            .filter(|a| matches!(a.status, JobStatus::Pending | JobStatus::Running))
            .count()
    }

    fn push_history(history: &mut VecDeque<JobResult>, result: JobResult, max_history: usize) {
        if max_history == 0 {
            return;
        }
        while history.len() >= max_history {
            history.pop_front();
        }
        history.push_back(result);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn batch_cancellation_stops_scheduling_and_keeps_finished_items() {
        use std::path::{Path, PathBuf};
        let (progress, _rx) = tokio::sync::mpsc::channel(4);
        let mut context =
            super::JobContext::new(tokio_util::sync::CancellationToken::new(), progress);
        context.batch_limit = 1;
        let inputs = ["first", "must-not-start"].map(PathBuf::from);
        let results = context
            .run_batch(
                &inputs,
                |input, _| {
                    assert_eq!(input, Path::new("first"));
                    Ok(input.to_path_buf())
                },
                |_, _, _| {
                    context.cancellation.cancel();
                    true
                },
            )
            .await;
        assert_eq!(results, vec![Ok(inputs[0].clone())]);
    }

    use super::*;
    use entropy_core::capabilities::OperationId;
    use entropy_core::jobs::{
        CollisionPolicy, CompressOptions, CompressionMode, OutputLocation, OutputNaming, OutputSpec,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile::tempdir;

    struct TestBackend {
        delay: Duration,
        active_counter: Arc<AtomicUsize>,
        max_seen: Arc<AtomicUsize>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl Backend for TestBackend {
        fn supports(&self, _req: &JobRequest) -> bool {
            true
        }

        async fn execute(&self, req: JobRequest, context: JobContext) -> JobResult {
            let current = self.active_counter.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.max_seen.fetch_max(current, Ordering::SeqCst);

            tokio::select! {
                _ = context.cancellation.cancelled() => {
                    self.active_counter.fetch_sub(1, Ordering::SeqCst);
                    JobResult {
                        id: req.id,
                        status: JobStatus::Cancelled,
                        outputs: Vec::new(),
                        errors: vec![JobError::Cancelled],
                        duration_ms: 0,
                        size_delta: None,
                    }
                }
                _ = tokio::time::sleep(self.delay) => {
                    self.active_counter.fetch_sub(1, Ordering::SeqCst);
                    if self.fail {
                        JobResult {
                            id: req.id,
                            status: JobStatus::Failed,
                            outputs: Vec::new(),
                            errors: vec![JobError::EngineFailed { message: "simulated failure".to_string() }],
                            duration_ms: 0,
                            size_delta: None,
                        }
                    } else {
                        JobResult {
                            id: req.id,
                            status: JobStatus::Completed,
                            outputs: Vec::new(),
                            errors: Vec::new(),
                            duration_ms: 0,
                            size_delta: None,
                        }
                    }
                }
            }
        }
    }

    fn make_valid_request(input_file: &std::path::Path) -> JobRequest {
        JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input_file.to_path_buf()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                naming: OutputNaming::default(),
                collision: CollisionPolicy::Fail,
            },
            options: entropy_core::jobs::OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        }
    }

    #[tokio::test]
    async fn test_scheduler_concurrency_bounded() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();

        let active_counter = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        let backend = Arc::new(TestBackend {
            delay: Duration::from_millis(60),
            active_counter: Arc::clone(&active_counter),
            max_seen: Arc::clone(&max_seen),
            fail: false,
        });

        // Max concurrency 2
        let scheduler = BoundedScheduler::new(2, 50);

        let mut handles = Vec::new();
        for _ in 0..6 {
            let req = make_valid_request(&file);
            handles.push(scheduler.submit(req, Arc::clone(&backend) as Arc<dyn Backend>));
        }

        for h in handles {
            let res = h.wait().await.unwrap();
            assert_eq!(res.status, JobStatus::Completed);
        }

        // Concurrency should never have exceeded 2
        assert!(max_seen.load(Ordering::SeqCst) <= 2);
    }

    #[tokio::test]
    async fn test_scheduler_cancellation_status_accurate() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();

        let backend = Arc::new(TestBackend {
            delay: Duration::from_millis(500),
            active_counter: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
            fail: false,
        });

        let scheduler = BoundedScheduler::new(2, 50);
        let req = make_valid_request(&file);
        let id = req.id;

        let handle = scheduler.submit(req, backend);

        // Give it a moment to enter Running state, then cancel
        tokio::time::sleep(Duration::from_millis(30)).await;
        handle.cancel();

        let res = handle.wait().await.unwrap();
        assert_eq!(res.status, JobStatus::Cancelled);
        assert_eq!(scheduler.status(id), Some(JobStatus::Cancelled));
    }

    #[tokio::test]
    async fn test_scheduler_bounded_history() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();

        let backend = Arc::new(TestBackend {
            delay: Duration::from_millis(5),
            active_counter: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
            fail: false,
        });

        // Max history: 3
        let scheduler = BoundedScheduler::new(4, 3);

        for _ in 0..10 {
            let req = make_valid_request(&file);
            let handle = scheduler.submit(req, Arc::clone(&backend) as Arc<dyn Backend>);
            let _ = handle.wait().await.unwrap();
        }

        let history = scheduler.history();
        assert_eq!(history.len(), 3);
        assert_eq!(scheduler.active_count(), 0);
    }

    #[tokio::test]
    async fn scheduler_rejects_work_beyond_bounded_capacity() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();
        let backend: Arc<dyn Backend> = Arc::new(TestBackend {
            delay: Duration::from_secs(30),
            active_counter: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
            fail: false,
        });
        let scheduler = BoundedScheduler::new(1, 100);
        let mut handles = Vec::new();
        for _ in 0..=scheduler.capacity() {
            handles.push(scheduler.submit(make_valid_request(&file), Arc::clone(&backend)));
        }
        let overflow = handles.pop().unwrap().wait().await.unwrap();
        assert_eq!(overflow.status, JobStatus::Failed);
        assert!(matches!(
            overflow.errors.as_slice(),
            [JobError::InvalidRequest { message }] if message.contains("capacity reached")
        ));
        scheduler.cancel_all();
        for handle in handles {
            let _ = handle.wait().await.unwrap();
        }
        assert_eq!(scheduler.active_count(), 0);
    }

    struct PanicBackend;

    #[async_trait::async_trait]
    impl Backend for PanicBackend {
        fn supports(&self, _req: &JobRequest) -> bool {
            true
        }

        async fn execute(&self, _req: JobRequest, _context: JobContext) -> JobResult {
            panic!("backend failure");
        }
    }

    #[tokio::test]
    async fn scheduler_rejects_duplicate_active_id_without_disturbing_original() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();
        let backend: Arc<dyn Backend> = Arc::new(TestBackend {
            delay: Duration::from_millis(100),
            active_counter: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
            fail: false,
        });
        let scheduler = BoundedScheduler::new(1, 10);
        let request = make_valid_request(&file);
        let first = scheduler.submit(request.clone(), Arc::clone(&backend));
        let duplicate = scheduler.submit(request.clone(), Arc::clone(&backend));

        let rejected = duplicate.wait().await.unwrap();
        assert_eq!(rejected.status, JobStatus::Failed);
        assert!(matches!(
            rejected.errors.as_slice(),
            [JobError::InvalidRequest { message }] if message.contains("already active")
        ));
        // The original keeps its own cancellation token and completes normally.
        assert!(scheduler.cancel(request.id));
        let original = first.wait().await.unwrap();
        assert_eq!(original.status, JobStatus::Cancelled);
        assert_eq!(scheduler.active_count(), 0);
    }

    #[tokio::test]
    async fn abort_before_first_poll_clears_active_state() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();
        let backend: Arc<dyn Backend> = Arc::new(TestBackend {
            delay: Duration::from_secs(30),
            active_counter: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
            fail: false,
        });
        let scheduler = BoundedScheduler::new(1, 10);
        let request = make_valid_request(&file);
        let id = request.id;
        let handle = scheduler.submit(request, backend);
        handle.join_handle.abort();
        assert!(handle.join_handle.await.unwrap_err().is_cancelled());

        assert_eq!(scheduler.active_count(), 0);
        assert_eq!(scheduler.status(id), Some(JobStatus::Failed));
        assert_eq!(scheduler.available_permits(), 1);
    }

    #[tokio::test]
    async fn backend_panic_records_failure_and_releases_permit() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();
        let scheduler = BoundedScheduler::new(1, 10);
        let request = make_valid_request(&file);
        let id = request.id;
        let handle = scheduler.submit(request, Arc::new(PanicBackend));
        assert!(handle.wait().await.unwrap_err().is_panic());

        assert_eq!(scheduler.active_count(), 0);
        assert_eq!(scheduler.status(id), Some(JobStatus::Failed));
        assert_eq!(scheduler.available_permits(), 1);
        let history = scheduler.history();
        assert!(matches!(
            history.last().unwrap().errors.as_slice(),
            [JobError::EngineFailed { .. }]
        ));
    }

    #[tokio::test]
    async fn cancellation_before_permit_never_runs_backend() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        std::fs::write(&file, b"data").unwrap();
        let make_backend = |entered: &Arc<AtomicUsize>| -> Arc<dyn Backend> {
            Arc::new(TestBackend {
                delay: Duration::from_millis(200),
                active_counter: Arc::new(AtomicUsize::new(0)),
                max_seen: Arc::clone(entered),
                fail: false,
            })
        };
        let first_entered = Arc::new(AtomicUsize::new(0));
        let queued_entered = Arc::new(AtomicUsize::new(0));
        let scheduler = BoundedScheduler::new(1, 10);
        let running = scheduler.submit(make_valid_request(&file), make_backend(&first_entered));
        let queued = scheduler.submit(make_valid_request(&file), make_backend(&queued_entered));
        queued.cancel();
        let queued_result = queued.wait().await.unwrap();
        assert_eq!(queued_result.status, JobStatus::Cancelled);
        assert_eq!(running.wait().await.unwrap().status, JobStatus::Completed);
        assert_eq!(first_entered.load(Ordering::SeqCst), 1);
        assert_eq!(queued_entered.load(Ordering::SeqCst), 0);
        assert_eq!(scheduler.history().len(), 2);
    }
}
