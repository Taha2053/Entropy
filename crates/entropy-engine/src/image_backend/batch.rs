use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, JobError, JobProgress, JobRequest, JobResult, JobStatus, OperationOptions,
    validate_request,
};

use crate::bundle::EngineBundle;
use crate::process::ProcessRunner;
use crate::scheduler::{Backend, JobContext};

use super::format::{is_image_path, is_supported_image_format};
use super::metadata::{exif_file_type, inspect_single_image};
use super::pipeline::process_single_image;

/// Production image processing backend implementing `scheduler::Backend`.
#[derive(Clone, Default)]
pub struct ImageBackend {
    runner: Option<Arc<ProcessRunner>>,
}

impl ImageBackend {
    /// Create a new `ImageBackend`.
    pub fn new() -> Self {
        Self { runner: None }
    }

    /// Create an `ImageBackend` bound to a process runner for private bundled engines.
    pub fn new_with_runner(runner: Arc<ProcessRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }

    /// Create an `ImageBackend` bound to a verified engine bundle.
    pub fn with_bundle(bundle: Arc<EngineBundle>) -> Self {
        Self {
            runner: Some(Arc::new(ProcessRunner::new(bundle))),
        }
    }

    /// Access the underlying process runner.
    pub fn runner(&self) -> Option<&ProcessRunner> {
        self.runner.as_deref()
    }

    /// Execute `Inspect` operation without creating output files.
    async fn execute_inspect(
        &self,
        request: JobRequest,
        context: JobContext,
        started_at: Instant,
    ) -> JobResult {
        let runner = self.runner.clone();
        let mut errors: Vec<_> = context
            .run_batch(
                &request.inputs,
                move |input, cancellation| {
                    inspect_single_image(input, runner.as_deref(), cancellation)
                },
                |index, completed, result| {
                    let input = &request.inputs[index];
                    let name = input
                        .file_name()
                        .unwrap_or(input.as_os_str())
                        .to_string_lossy();
                    let description = match result {
                        Ok((w, h, fmt)) => format!("{name}: {w}x{h} {fmt:?}"),
                        Err(_) => format!("{name}: inspection failed"),
                    };
                    context.send_progress(JobProgress {
                        completed_items: completed as u64,
                        total_items: request.inputs.len() as u64,
                        fraction: completed as f64 / request.inputs.len() as f64,
                        current_item: Some(description),
                    });
                    true
                },
            )
            .await
            .into_iter()
            .filter_map(Result::err)
            .collect();

        let duration_ms = started_at.elapsed().as_millis() as u64;
        let status = if context.is_cancelled() {
            if errors.is_empty() {
                errors.push(JobError::Cancelled);
            }
            JobStatus::Cancelled
        } else if errors.len() == request.inputs.len() && !request.inputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        JobResult {
            id: request.id,
            status,
            outputs: Vec::new(),
            errors,
            duration_ms,
            size_delta: None,
        }
    }
}

#[async_trait::async_trait]
impl Backend for ImageBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        // Reject if any input is explicitly not an image file (e.g. PDF, media, archive)
        if !request.inputs.is_empty() {
            let all_inputs_are_images = request.inputs.iter().all(|p| is_image_path(p));
            if !all_inputs_are_images {
                return false;
            }
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => {
                is_supported_image_format(opts.format)
            }
            (OperationId::Compress, OperationOptions::Compress(_)) => true,
            (OperationId::Resize, OperationOptions::Resize(_)) => true,
            (OperationId::Crop, OperationOptions::Crop(_)) => true,
            (OperationId::Rotate, OperationOptions::Rotate(_)) => true,
            (OperationId::RemoveMetadata, OperationOptions::RemoveMetadata) => true,
            (OperationId::EditMetadata, OperationOptions::EditMetadata(_)) => {
                request.inputs.iter().all(|p| exif_file_type(p).is_some())
            }
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let total_items = request.inputs.len() as u64;

        if total_items == 0 {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::InvalidRequest {
                    message: "no input files specified".to_string(),
                }],
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        // Validate request against core options schema
        let validation_errs = validate_request(&request);
        if !validation_errs.is_empty() {
            let errors: Vec<JobError> = validation_errs
                .into_iter()
                .map(|e| JobError::InvalidRequest {
                    message: e.to_string(),
                })
                .collect();
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors,
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        context.send_progress(JobProgress::zero(total_items));

        if context.is_cancelled() {
            return JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        // Handle Inspect separately
        if matches!(request.operation, OperationId::Inspect) {
            return self.execute_inspect(request, context, started_at).await;
        }

        let mut outputs = Vec::new();
        let mut errors = Vec::new();

        let runner = self.runner.clone();
        let output = request.output.clone();
        let options = request.options;
        let operation = request.operation;
        let results = context
            .run_batch(
                &request.inputs,
                move |input, cancellation| {
                    process_single_image(
                        input,
                        operation,
                        &options,
                        &output,
                        runner.as_deref(),
                        cancellation,
                    )
                },
                |index, completed, result| {
                    context.report_batch_progress(&request.inputs, index, completed);
                    !(matches!(result, Err(JobError::OutputCollision { .. }))
                        && request.output.collision == CollisionPolicy::Fail)
                },
            )
            .await;
        for result in results {
            match result {
                Ok(path) => outputs.push(path),
                Err(error) => errors.push(error),
            }
        }

        let duration_ms = started_at.elapsed().as_millis() as u64;

        let status = if context.is_cancelled() {
            if errors.is_empty() {
                errors.push(JobError::Cancelled);
            }
            JobStatus::Cancelled
        } else if request.output.collision == CollisionPolicy::Skip {
            let has_hard_errors = errors
                .iter()
                .any(|e| !matches!(e, JobError::OutputCollision { .. }));
            if outputs.is_empty() && has_hard_errors {
                JobStatus::Failed
            } else {
                JobStatus::Completed
            }
        } else if outputs.is_empty() && !errors.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };
        let size_delta = if status == JobStatus::Cancelled {
            None
        } else {
            let sum_bytes = |paths: &[PathBuf]| {
                paths
                    .iter()
                    .filter_map(|path| fs::metadata(path).ok().map(|info| info.len()))
                    .sum::<u64>() as i64
            };
            Some(sum_bytes(&outputs) - sum_bytes(&request.inputs))
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms,
            size_delta,
        }
    }
}

#[cfg(test)]
mod tests;
