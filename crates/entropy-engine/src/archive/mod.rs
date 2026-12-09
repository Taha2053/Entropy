//! Archive operations backend supporting ZIP, TAR, TAR.GZ, and standalone GZIP.
//!
//! Enforces:
//! - Strict extraction confinement:
//!   - Rejection of absolute paths and parent traversal (`..`)
//!   - Rejection of Windows drive prefixes (`C:`), path separators (`\`), and reserved device names
//!   - Rejection of NUL bytes (`\0`) in paths
//!   - Rejection of special device nodes (character/block devices, FIFOs)
//!   - Omission of archive links without following or creating them
//!   - Rejection of duplicate archive entries and path collisions
//!   - Verification against parent symlink traversal on the destination filesystem
//!   - Rejection of silent overwriting of existing files
//! - Resource limits and streaming byte counting:
//!   - Configurable maximum files count
//!   - Configurable maximum per-entry uncompressed size
//!   - Configurable maximum total uncompressed size
//!   - Configurable maximum decompression ratio (decompression bomb defense)
//!   - Streaming byte counts without trusting headers
//! - Deterministic archive creation:
//!   - Deterministic (lexicographic) entry ordering
//!   - Deterministic timestamp (MS-DOS 2023-11-14 22:13:20 / 1700000000)
//!   - Deterministic standard permissions (0o644 for files, 0o755 for directories)
//!   - Symlinks are never followed
//!   - The output archive and staging files are never included in the archive
//!   - Reopen validation before publication
//! - Safe atomic staging and cleanup:
//!   - Extraction into an isolated temporary staging directory
//!   - RAII auto-cleanup on failure or cancellation (never leaves partial outputs)
//!   - Output publication via `OutputTransaction`

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    JobError, JobProgress, JobRequest, JobResult, JobStatus, OperationOptions,
};

use crate::scheduler::{Backend, JobContext};

mod convert;
mod create;
mod extract;
mod extract_tar;
mod extract_zip;
mod inspect;
mod io;
mod limits;
mod namespace;

pub use create::{ArchiveOutputValidator, DEFAULT_COMPRESSION_LEVEL, FIXED_ARCHIVE_TIMESTAMP_UNIX};
pub(crate) use extract_zip::preflight_zip;
pub use inspect::{
    ArchiveEntryInfo, ArchiveInspection, ArchiveInspectionFormat, is_archive_candidate,
};
pub use limits::{ArchiveError, ArchiveLimits};
pub use namespace::validate_entry_path;

#[cfg(test)]
mod tests;

/// Execution backend for CreateArchive, ExtractArchive, and Inspect operations.
#[derive(Debug, Clone)]
pub struct ArchiveBackend {
    limits: ArchiveLimits,
    runner: Option<Arc<crate::ProcessRunner>>,
}

struct ArchiveOutcome {
    outputs: Vec<PathBuf>,
    size_delta: i64,
    links_skipped: u64,
}

impl Default for ArchiveBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchiveBackend {
    /// Creates a new `ArchiveBackend` with standard default limits.
    pub fn new() -> Self {
        Self {
            limits: ArchiveLimits::default(),
            runner: None,
        }
    }

    /// Creates an `ArchiveBackend` with customized limits.
    pub fn with_limits(limits: ArchiveLimits) -> Self {
        Self {
            limits,
            runner: None,
        }
    }

    /// Decode RAR only through libraries verified in the private installation.
    pub fn new_with_runner(runner: Arc<crate::ProcessRunner>) -> Self {
        Self {
            limits: ArchiveLimits::default(),
            runner: Some(runner),
        }
    }

    /// Active resource limits.
    pub fn limits(&self) -> &ArchiveLimits {
        &self.limits
    }

    /// Internal synchronous executor running inside Tokio's blocking threadpool.
    fn execute_sync(
        &self,
        request: JobRequest,
        context: &JobContext,
    ) -> Result<ArchiveOutcome, ArchiveError> {
        match request.operation {
            OperationId::CreateArchive => self.execute_create(&request, context),
            OperationId::ExtractArchive => self.execute_extract(&request, context),
            OperationId::Convert => self.execute_convert(&request, context),
            OperationId::Inspect => self.execute_inspect(&request, context),
            other => Err(ArchiveError::Security(format!(
                "Archive backend does not support operation: {other:?}"
            ))),
        }
    }
}

fn archive_progress(context: &JobContext, index: usize, total: usize, current: String) {
    let completed = index as u64 + 1;
    let total = total as u64;
    context.send_progress(JobProgress {
        completed_items: completed,
        total_items: total,
        fraction: (completed as f64 / total.max(1) as f64).clamp(0.0, 1.0),
        current_item: Some(current),
    });
}

#[async_trait]
impl Backend for ArchiveBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        match request.operation {
            OperationId::CreateArchive => {
                matches!(request.options, OperationOptions::CreateArchive(_))
            }
            OperationId::ExtractArchive => {
                matches!(request.options, OperationOptions::ExtractArchive(_))
                    && request.inputs.len() == 1
                    && is_archive_candidate(&request.inputs[0])
            }
            OperationId::Convert => {
                if let OperationOptions::Convert(opts) = &request.options {
                    opts.format.is_archive()
                        && !request.inputs.is_empty()
                        && request.inputs.iter().all(|p| is_archive_candidate(p))
                } else {
                    false
                }
            }
            OperationId::Inspect => {
                matches!(request.options, OperationOptions::Inspect)
                    && !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_archive_candidate(p))
            }
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let backend = self.clone();
        let job_id = request.id;
        let start_time = Instant::now();

        let join_result =
            tokio::task::spawn_blocking(move || backend.execute_sync(request, &context)).await;

        let duration_ms = start_time.elapsed().as_millis() as u64;

        match join_result {
            Ok(Err(ArchiveError::Published { outputs, error })) => JobResult {
                id: job_id,
                status: if matches!(*error, ArchiveError::Cancelled) {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                },
                outputs,
                errors: vec![(*error).into()],
                duration_ms,
                size_delta: None,
            },
            Ok(Ok(outcome)) => JobResult {
                id: job_id,
                status: JobStatus::Completed,
                outputs: outcome.outputs,
                errors: if outcome.links_skipped == 0 {
                    Vec::new()
                } else {
                    vec![JobError::ArchiveLinksSkipped {
                        count: outcome.links_skipped,
                    }]
                },
                duration_ms,
                size_delta: Some(outcome.size_delta),
            },
            Ok(Err(ArchiveError::Cancelled)) => JobResult {
                id: job_id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms,
                size_delta: None,
            },
            Ok(Err(err)) => JobResult {
                id: job_id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![err.into()],
                duration_ms,
                size_delta: None,
            },
            Err(join_err) => JobResult {
                id: job_id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::EngineFailed {
                    message: format!("Blocking task failed: {join_err}"),
                }],
                duration_ms,
                size_delta: None,
            },
        }
    }
}
