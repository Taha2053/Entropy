#![deny(unsafe_op_in_unsafe_fn)]

//! `entropy-engine`: Execution engines, process execution, bounded scheduling,
//! and atomic output transactions.
//!
//! Platform invariants:
//! - All file-processing engines are private application data resolved strictly
//!   from the installation root via `EngineBundle`. `PATH` is never queried.
//! - Child processes are invoked via direct argument vectors without shell involvement,
//!   under an empty environment with explicit safe variables (`env_clear`).
//! - Unix process groups (`setsid`) guarantee responsive cancellation with `SIGTERM`
//!   followed by `SIGKILL`.
//! - Output files stage in hidden siblings on the destination filesystem and undergo
//!   independent validation before atomic no-clobber publication.
//! - Scheduler concurrency is bounded by permits; progress is monotonic non-decreasing.

pub mod archive;
pub mod bundle;
pub mod document_backend;
pub mod document_export;
pub mod file_utils;
pub mod heif;
pub mod image_backend;
pub mod media;
pub mod office;
pub mod office_compress;
pub mod output;
pub mod pdf;
mod pdf_compress;
pub mod pdf_organizer;
pub mod process;
pub mod registry;
pub mod scheduler;
pub mod secure_fs;
pub mod slide_backend;
pub mod spreadsheet_backend;
pub mod subtitle_backend;
#[cfg(windows)]
pub mod win_job;
pub mod workflow;

use std::path::PathBuf;

pub use bundle::{EngineBundle, EngineEntry, EngineKind, EngineManifest, LibraryEntry};
pub use output::{NoOpValidator, NonEmptyValidator, OutputTransaction, OutputValidator};
pub use process::{FfmpegProgressTracker, ProcessOutput, ProcessRunner, ProcessSpec};
pub use registry::BackendRegistry;
pub use scheduler::{Backend, BoundedScheduler, JobContext, JobHandle};

/// Typed error produced during engine resolution, process execution, output publication, or scheduling.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("manifest not found at {}", .0.display())]
    ManifestNotFound(PathBuf),

    #[error("failed to read manifest at {}: {source}", path.display())]
    ManifestReadError {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse manifest at {}: {source}", path.display())]
    ManifestParseError {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("invalid manifest at {}: {reason}", path.display())]
    ManifestInvalid { path: PathBuf, reason: String },

    #[error("engine {kind:?} not found in bundle at {}", path.display())]
    EngineNotFound { kind: EngineKind, path: PathBuf },

    #[error("checksum mismatch for {}: expected {expected}, got {actual}", path.display())]
    ChecksumMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    #[error("insecure file permissions for {}: mode {mode:#o} is group/world writable", path.display())]
    InsecurePermissions { path: PathBuf, mode: u32 },

    #[error("path is not a regular file: {}", .0.display())]
    NotRegularFile(PathBuf),

    #[error("path is not executable: {}", .0.display())]
    NotExecutable(PathBuf),

    #[error("process spawn failed for {}: {source}", cmd.display())]
    ProcessSpawnFailed {
        cmd: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("process exited with status {status}: {stderr}")]
    ProcessFailed {
        status: std::process::ExitStatus,
        stderr: String,
    },

    #[error("process was cancelled")]
    ProcessCancelled,

    #[error("process exceeded the {limit} resource limit")]
    ProcessLimitExceeded { limit: &'static str },

    #[error("output collision at {}", path.display())]
    OutputCollision { path: PathBuf },

    #[error("output skipped due to existing destination at {}", path.display())]
    OutputSkippedCollision { path: PathBuf },

    #[error("source and destination refer to the same path: {}", path.display())]
    SourceEqualsDestination { path: PathBuf },

    #[error("invalid output destination: {reason}")]
    InvalidOutputDestination { reason: String },

    #[error("cross-filesystem staging detected between {} and {}", staging.display(), destination.display())]
    CrossDeviceStaging {
        staging: PathBuf,
        destination: PathBuf,
    },

    #[error("staging file missing at {}", path.display())]
    StagingMissing { path: PathBuf },

    #[error("output validation failed: {message}")]
    ValidationFailed { message: String },

    #[error("{} is already compact: best result {produced} B vs {original} B", path.display())]
    NotSmaller {
        path: PathBuf,
        original: u64,
        produced: u64,
    },

    #[error("scheduler error: {0}")]
    Scheduler(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<EngineError> for entropy_core::jobs::JobError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::OutputCollision { path } => {
                entropy_core::jobs::JobError::OutputCollision { path }
            }
            EngineError::OutputSkippedCollision { path } => {
                entropy_core::jobs::JobError::OutputCollision { path }
            }
            EngineError::ProcessCancelled => entropy_core::jobs::JobError::Cancelled,
            EngineError::NotSmaller { path, .. } => {
                entropy_core::jobs::JobError::AlreadyCompact { path }
            }
            EngineError::ValidationFailed { message } => {
                entropy_core::jobs::JobError::ValidationFailed { message }
            }
            EngineError::EngineNotFound { .. } => entropy_core::jobs::JobError::EngineFailed {
                message: err.to_string(),
            },
            other => entropy_core::jobs::JobError::EngineFailed {
                message: other.to_string(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::capabilities::OperationId;
    use entropy_core::jobs::{
        CollisionPolicy, CompressOptions, CompressionMode, JobId, JobRequest, JobResult, JobStatus,
        OutputLocation, OutputNaming, OutputSpec,
    };
    use std::fs;
    use std::sync::Arc;
    use tempfile::tempdir;

    struct ValidatingBackend {
        corrupt: bool,
    }

    #[async_trait::async_trait]
    impl Backend for ValidatingBackend {
        fn supports(&self, _req: &JobRequest) -> bool {
            true
        }

        async fn execute(&self, req: JobRequest, _context: JobContext) -> JobResult {
            let dest = match &req.output.location {
                OutputLocation::Directory(dir) => dir.join("output.bin"),
                OutputLocation::SameDirectory => {
                    let parent = req.inputs[0].parent().unwrap();
                    parent.join("output.bin")
                }
            };

            let mut tx = match OutputTransaction::new(&dest, req.output.collision) {
                Ok(t) => t,
                Err(e) => {
                    return JobResult {
                        id: req.id,
                        status: JobStatus::Failed,
                        outputs: Vec::new(),
                        errors: vec![e.into()],
                        duration_ms: 0,
                        size_delta: None,
                    };
                }
            };

            // Write content
            if self.corrupt {
                fs::write(tx.staging_path(), b"").unwrap(); // Empty file will fail NonEmptyValidator
            } else {
                fs::write(tx.staging_path(), b"valid payload").unwrap();
            }

            match tx.commit(&NonEmptyValidator) {
                Ok(pub_path) => JobResult {
                    id: req.id,
                    status: JobStatus::Completed,
                    outputs: vec![pub_path],
                    errors: Vec::new(),
                    duration_ms: 10,
                    size_delta: None,
                },
                Err(e) => JobResult {
                    id: req.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![e.into()],
                    duration_ms: 10,
                    size_delta: None,
                },
            }
        }
    }

    #[tokio::test]
    async fn test_no_success_precedes_validation_in_scheduler() {
        let temp = tempdir().unwrap();
        let input_path = temp.path().join("input.bin");
        fs::write(&input_path, b"test-input").unwrap();
        let output_path = temp.path().join("output.bin");

        let scheduler = BoundedScheduler::new(2, 10);
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input_path],
            output: OutputSpec {
                location: OutputLocation::Directory(temp.path().to_path_buf()),
                naming: OutputNaming::default(),
                collision: CollisionPolicy::Fail,
            },
            options: entropy_core::jobs::OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };

        // Backend configured to produce corrupt output failing validation
        let backend = Arc::new(ValidatingBackend { corrupt: true });
        let handle = scheduler.submit(req, backend);
        let res = handle.wait().await.unwrap();

        // Must be Failed, never Completed
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!res.errors.is_empty());
        // Destination file must NOT have been published
        assert!(!output_path.exists());
    }

    #[tokio::test]
    async fn test_successful_validation_publishes_and_completes() {
        let temp = tempdir().unwrap();
        let input_path = temp.path().join("input.bin");
        fs::write(&input_path, b"test-input").unwrap();
        let output_path = temp.path().join("output.bin");

        let scheduler = BoundedScheduler::new(2, 10);
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input_path],
            output: OutputSpec {
                location: OutputLocation::Directory(temp.path().to_path_buf()),
                naming: OutputNaming::default(),
                collision: CollisionPolicy::Fail,
            },
            options: entropy_core::jobs::OperationOptions::Compress(CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };

        let backend = Arc::new(ValidatingBackend { corrupt: false });
        let handle = scheduler.submit(req, backend);
        let res = handle.wait().await.unwrap();

        assert_eq!(res.status, JobStatus::Completed);
        assert!(res.errors.is_empty());
        assert_eq!(res.outputs, vec![output_path.clone()]);
        assert!(output_path.exists());
        assert_eq!(fs::read(&output_path).unwrap(), b"valid payload");
    }
}

// The re-executed unit-test binary must enter the real worker, not recursively
// run the entire test suite. Production hosts enter it before application setup.
#[cfg(test)]
#[test]
#[ignore = "subprocess entrypoint for the isolated PDF parser"]
fn entropy_pdf_worker_entry() {
    std::process::exit(pdf::run_pdf_worker_from_env().expect("PDF worker environment"));
}
