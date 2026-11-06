//! Reusable typed multi-step workflow engine for Entropy.
//!
//! Executes multi-stage pipelines sequentially without arbitrary shell invocation:
//! - Validates inputs and step operations up-front.
//! - Executes steps sequentially through registered or provided [`Backend`]s.
//! - Carries validated outputs of each step forward into subsequent steps.
//! - Isolates intermediate artifacts within safe temporary directories and cleans
//!   them deterministically on success, failure, or cancellation.
//! - Aggregates monotonic progress across steps and propagates responsive cancellation.
//! - Provides type-safe constructors for standard presets: PDF optimization,
//!   web image preparation (resize -> WebP/AVIF), and video preparation.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobError, JobId, JobProgress, JobRequest,
    JobResult, JobStatus, MediaCompressOptions, MediaPreset, OperationOptions, OutputLocation,
    OutputNaming, OutputSpec, ResizeOptions, ValidationError,
};
use tempfile::TempDir;

use crate::output::{NonEmptyValidator, OutputValidator};
use crate::scheduler::{Backend, JobContext};

/// Per-step configuration in a [`WorkflowSpec`].
///
/// Note: There are deliberately NO shell, script, or custom command fields.
/// All execution goes strictly through typed [`JobRequest`] operations and
/// registered [`Backend`] implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStep {
    /// Human-readable step name or description for diagnostics/progress.
    pub name: String,
    /// Canonical operation to perform.
    pub operation: OperationId,
    /// Typed operation options.
    pub options: OperationOptions,
    /// Output naming template applied for this step.
    pub naming: OutputNaming,
    /// Collision resolution policy for this step's output publication.
    pub collision: CollisionPolicy,
}

impl WorkflowStep {
    /// Create a new workflow step.
    pub fn new(name: impl Into<String>, operation: OperationId, options: OperationOptions) -> Self {
        Self {
            name: name.into(),
            operation,
            options,
            naming: OutputNaming::default(),
            collision: CollisionPolicy::AutoRename,
        }
    }

    /// Set custom naming options for this step.
    pub fn with_naming(mut self, naming: OutputNaming) -> Self {
        self.naming = naming;
        self
    }

    /// Set collision resolution policy for this step.
    pub fn with_collision(mut self, collision: CollisionPolicy) -> Self {
        self.collision = collision;
        self
    }
}

/// Typed specification of a multi-step workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowSpec {
    /// Identifier of the workflow execution.
    pub id: JobId,
    /// Human-readable title or tag.
    pub name: String,
    /// Initial batch inputs.
    pub inputs: Vec<PathBuf>,
    /// Final destination and naming options.
    pub output: OutputSpec,
    /// Sequential steps to execute.
    pub steps: Vec<WorkflowStep>,
}

impl WorkflowSpec {
    /// Create a new workflow specification.
    pub fn new(
        name: impl Into<String>,
        inputs: Vec<PathBuf>,
        output: OutputSpec,
        steps: Vec<WorkflowStep>,
    ) -> Self {
        Self {
            id: JobId::new(),
            name: name.into(),
            inputs,
            output,
            steps,
        }
    }

    /// Create a workflow specification with a specific `JobId`.
    pub fn with_id(
        id: JobId,
        name: impl Into<String>,
        inputs: Vec<PathBuf>,
        output: OutputSpec,
        steps: Vec<WorkflowStep>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            inputs,
            output,
            steps,
        }
    }

    /// Validate the workflow specification before execution.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        let mut errs = Vec::new();

        if self.inputs.is_empty() {
            errs.push(ValidationError::EmptyInputs);
        }

        for path in &self.inputs {
            if !path.is_absolute() {
                errs.push(ValidationError::RelativeInputPath(path.clone()));
            }
        }

        if self.steps.is_empty() {
            return Err(WorkflowError::EmptySteps);
        }

        match &self.output.location {
            OutputLocation::Directory(dir) => {
                if dir.as_os_str().is_empty() {
                    errs.push(ValidationError::EmptyOutputDestination);
                } else if !dir.is_absolute() {
                    errs.push(ValidationError::RelativeOutputPath(dir.clone()));
                }
            }
            OutputLocation::SameDirectory => {}
        }

        for (idx, step) in self.steps.iter().enumerate() {
            let opts_op = step.options.operation_id();
            if step.operation != opts_op {
                errs.push(ValidationError::OperationOptionsMismatch(
                    step.operation,
                    opts_op,
                ));
            }

            // Create synthetic JobRequest to run core validation logic
            let dummy_req = JobRequest {
                id: JobId::new(),
                operation: step.operation,
                inputs: self.inputs.clone(),
                output: OutputSpec {
                    location: OutputLocation::SameDirectory,
                    collision: step.collision,
                    naming: step.naming.clone(),
                },
                options: step.options.clone(),
            };

            let step_errs = entropy_core::jobs::validate_request(&dummy_req);
            for err in step_errs {
                // Ignore relative input/output errors here as those were checked on the spec
                match &err {
                    ValidationError::EmptyInputs
                    | ValidationError::RelativeInputPath(_)
                    | ValidationError::RelativeOutputPath(_)
                    | ValidationError::EmptyOutputDestination => {}
                    _ => {
                        errs.push(err);
                    }
                }
            }

            if step.name.trim().is_empty() {
                return Err(WorkflowError::InvalidStep {
                    step_index: idx,
                    message: "step name must not be empty".to_string(),
                });
            }
        }

        if !errs.is_empty() {
            return Err(WorkflowError::Validation(errs));
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Built-in Presets
    // -----------------------------------------------------------------------

    /// Preset: PDF optimization workflow.
    ///
    /// Pipeline:
    /// 1. Remove metadata from PDF.
    /// 2. Lossless PDF compression.
    pub fn pdf_optimization(inputs: Vec<PathBuf>, output: OutputSpec) -> Self {
        let steps = vec![
            WorkflowStep::new(
                "Strip PDF Metadata",
                OperationId::RemoveMetadata,
                OperationOptions::RemoveMetadata,
            ),
            WorkflowStep::new(
                "Lossless PDF Compress",
                OperationId::Compress,
                entropy_core::jobs::presets::compress_png_lossless(),
            ),
        ];

        Self::new("PDF Optimization", inputs, output, steps)
    }

    /// Preset: Web image preparation workflow (Resize -> WebP or AVIF optimization).
    ///
    /// Pipeline:
    /// 1. Resize image to maximum dimension while maintaining aspect ratio.
    /// 2. Convert and optimize to target modern web format (WebP or Avif).
    pub fn web_image_prep(
        inputs: Vec<PathBuf>,
        output: OutputSpec,
        max_dimension: u32,
        target_format: ConvertFormat,
        quality: Option<u8>,
    ) -> Result<Self, WorkflowError> {
        if !matches!(target_format, ConvertFormat::WebP | ConvertFormat::Avif) {
            return Err(WorkflowError::InvalidFormat {
                format: target_format,
                expected: "WebP or Avif",
            });
        }

        let resize_step = WorkflowStep::new(
            "Resize For Web",
            OperationId::Resize,
            OperationOptions::Resize(ResizeOptions {
                width: Some(max_dimension),
                height: Some(max_dimension),
                maintain_aspect: true,
            }),
        );

        let convert_step = WorkflowStep::new(
            format!("Convert to {target_format:?}"),
            OperationId::Convert,
            OperationOptions::Convert(ConvertOptions {
                format: target_format,
                quality,
            }),
        );

        Ok(Self::new(
            "Web Image Preparation",
            inputs,
            output,
            vec![resize_step, convert_step],
        ))
    }

    /// Preset: Video preparation workflow.
    ///
    /// Pipeline:
    /// 1. Compress video using target preset (e.g. WebOptimized or Balanced).
    pub fn video_prep(inputs: Vec<PathBuf>, output: OutputSpec, preset: MediaPreset) -> Self {
        let step = WorkflowStep::new(
            "Compress Video for Web",
            OperationId::Compress,
            OperationOptions::MediaCompress(MediaCompressOptions {
                preset,
                custom: None,
            }),
        );

        Self::new("Video Preparation", inputs, output, vec![step])
    }
}

/// Errors occurring during workflow validation or execution.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("workflow contains no steps")]
    EmptySteps,

    #[error("workflow validation failed: {0:?}")]
    Validation(Vec<ValidationError>),

    #[error("invalid step at index {step_index}: {message}")]
    InvalidStep { step_index: usize, message: String },

    #[error("unsupported target format {format:?}; expected {expected}")]
    InvalidFormat {
        format: ConvertFormat,
        expected: &'static str,
    },

    #[error("failed to create temporary intermediate directory: {0}")]
    TempDirError(#[from] std::io::Error),

    #[error("output validation failed for step {step_index} ('{step_name}'): {path:?}")]
    StepOutputInvalid {
        step_index: usize,
        step_name: String,
        path: PathBuf,
    },
}

/// Execution engine running a [`WorkflowSpec`] sequentially through a [`Backend`].
pub struct WorkflowEngine;

impl WorkflowEngine {
    /// Execute a [`WorkflowSpec`] against a backend.
    ///
    /// Guarantees:
    /// - Inputs and steps are validated first.
    /// - Intermediate outputs are placed in a safe temporary directory per step.
    /// - Monotonic progress is aggregated across all steps.
    /// - Cancelling `context.cancellation` stops execution immediately and cancels any active step.
    /// - Intermediate temporary directories are removed deterministically upon success, failure, or cancellation.
    /// - Output files of each step are verified with [`NonEmptyValidator`] before feeding into the next step.
    /// - The final result contains the final published outputs and metadata.
    pub async fn execute(
        spec: WorkflowSpec,
        backend: Arc<dyn Backend>,
        context: JobContext,
    ) -> JobResult {
        let start_time = Instant::now();
        let workflow_id = spec.id;

        // 1. Initial cancellation check
        if context.is_cancelled() {
            return JobResult {
                id: workflow_id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: start_time.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        // 2. Spec validation
        if let Err(e) = spec.validate() {
            return JobResult {
                id: workflow_id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::InvalidRequest {
                    message: e.to_string(),
                }],
                duration_ms: start_time.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let total_steps = spec.steps.len();
        let mut current_inputs = spec.inputs.clone();
        let mut intermediate_dirs: Vec<TempDir> = Vec::new();

        let initial_bytes = calculate_total_size(&spec.inputs);
        let validator = NonEmptyValidator;

        let total_workflow_items = spec.inputs.len() as u64;

        // Emit initial progress
        context.send_progress(JobProgress {
            completed_items: 0,
            total_items: total_workflow_items,
            fraction: 0.0,
            current_item: Some(format!("Starting workflow: {}", spec.name)),
        });

        for (step_idx, step) in spec.steps.iter().enumerate() {
            if context.is_cancelled() {
                intermediate_dirs.clear();
                return JobResult {
                    id: workflow_id,
                    status: JobStatus::Cancelled,
                    outputs: Vec::new(),
                    errors: vec![JobError::Cancelled],
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            let is_last_step = step_idx == total_steps - 1;

            // Determine output destination for this step:
            // Intermediate steps go into an isolated temporary directory.
            // Final step goes to the requested spec.output location.
            let step_output = if is_last_step {
                spec.output.clone()
            } else {
                let temp_dir = match tempfile::Builder::new()
                    .prefix("entropy_workflow_step_")
                    .tempdir()
                {
                    Ok(d) => d,
                    Err(io_err) => {
                        intermediate_dirs.clear();
                        return JobResult {
                            id: workflow_id,
                            status: JobStatus::Failed,
                            outputs: Vec::new(),
                            errors: vec![JobError::EngineFailed {
                                message: format!(
                                    "failed to create temporary staging directory: {io_err}"
                                ),
                            }],
                            duration_ms: start_time.elapsed().as_millis() as u64,
                            size_delta: None,
                        };
                    }
                };

                let step_spec = OutputSpec {
                    location: OutputLocation::Directory(temp_dir.path().to_path_buf()),
                    collision: step.collision,
                    naming: step.naming.clone(),
                };
                intermediate_dirs.push(temp_dir);
                step_spec
            };

            let step_req = JobRequest {
                id: JobId::new(),
                operation: step.operation,
                inputs: current_inputs.clone(),
                output: step_output,
                options: step.options.clone(),
            };

            if !backend.supports(&step_req) {
                intermediate_dirs.clear();
                return JobResult {
                    id: workflow_id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::UnsupportedOperation {
                        operation: step.operation,
                        path: current_inputs.first().cloned().unwrap_or_default(),
                    }],
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            // Hook step progress into workflow monotonic progress
            let (step_progress_tx, mut step_progress_rx) =
                tokio::sync::mpsc::channel::<JobProgress>(64);
            let step_context = JobContext::new(context.cancellation.clone(), step_progress_tx);

            let parent_context = context.clone();
            let step_name = step.name.clone();
            let total_steps_f = total_steps as f64;
            let step_offset_fraction = (step_idx as f64) / total_steps_f;
            let step_weight_fraction = 1.0 / total_steps_f;

            let progress_task = tokio::spawn(async move {
                let mut last_fraction = step_offset_fraction;
                while let Some(prog) = step_progress_rx.recv().await {
                    let step_frac = prog.fraction.clamp(0.0, 1.0);
                    let overall_frac = (step_offset_fraction + step_frac * step_weight_fraction)
                        .clamp(last_fraction, 1.0);
                    last_fraction = overall_frac;
                    parent_context.send_progress(JobProgress {
                        completed_items: prog.completed_items,
                        total_items: prog.total_items,
                        fraction: overall_frac,
                        current_item: Some(format!(
                            "[{}] {}",
                            step_name,
                            prog.current_item.unwrap_or_default()
                        )),
                    });
                }
            });

            // Execute the step on the backend
            let step_result = backend.execute(step_req, step_context).await;
            let _ = progress_task.await;

            // Handle cancellation or failures
            if context.is_cancelled() || step_result.status == JobStatus::Cancelled {
                intermediate_dirs.clear();
                return JobResult {
                    id: workflow_id,
                    status: JobStatus::Cancelled,
                    outputs: Vec::new(),
                    errors: vec![JobError::Cancelled],
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            if step_result.status != JobStatus::Completed {
                intermediate_dirs.clear();
                return JobResult {
                    id: workflow_id,
                    status: step_result.status,
                    outputs: Vec::new(),
                    errors: step_result.errors,
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            // Ensure intermediate/final outputs are non-empty and valid
            for out_path in &step_result.outputs {
                if let Err(e) = validator.validate(out_path) {
                    intermediate_dirs.clear();
                    return JobResult {
                        id: workflow_id,
                        status: JobStatus::Failed,
                        outputs: Vec::new(),
                        errors: vec![JobError::ValidationFailed {
                            message: format!(
                                "output validation failed for step {} ('{}') on {:?}: {}",
                                step_idx, step.name, out_path, e
                            ),
                        }],
                        duration_ms: start_time.elapsed().as_millis() as u64,
                        size_delta: None,
                    };
                }
            }

            if step_result.outputs.is_empty() {
                intermediate_dirs.clear();
                return JobResult {
                    id: workflow_id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::EngineFailed {
                        message: format!("step {} ('{}') produced no outputs", step_idx, step.name),
                    }],
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            // Update aggregated monotonic progress
            let aggregated_fraction = ((step_idx + 1) as f64 / total_steps_f).clamp(0.0, 1.0);
            context.send_progress(JobProgress {
                completed_items: total_workflow_items,
                total_items: total_workflow_items,
                fraction: aggregated_fraction,
                current_item: Some(format!("Completed step: {}", step.name)),
            });

            if is_last_step {
                let final_outputs = step_result.outputs;
                let final_bytes = calculate_total_size(&final_outputs);
                let size_delta = match (initial_bytes, final_bytes) {
                    (Some(init), Some(fin)) => Some(fin as i64 - init as i64),
                    _ => None,
                };

                // Drop temporary directories safely
                intermediate_dirs.clear();

                return JobResult {
                    id: workflow_id,
                    status: JobStatus::Completed,
                    outputs: final_outputs,
                    errors: Vec::new(),
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    size_delta,
                };
            } else {
                // Outputs of this step become the inputs of the next step
                current_inputs = step_result.outputs;
            }
        }

        // Clean any remaining intermediate directories
        intermediate_dirs.clear();

        JobResult {
            id: workflow_id,
            status: JobStatus::Failed,
            outputs: Vec::new(),
            errors: vec![JobError::EngineFailed {
                message: "workflow concluded without returning result".to_string(),
            }],
            duration_ms: start_time.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

fn calculate_total_size(paths: &[PathBuf]) -> Option<u64> {
    let mut total = 0u64;
    for path in paths {
        match std::fs::metadata(path) {
            Ok(meta) => total = total.saturating_add(meta.len()),
            Err(_) => return None,
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::Duration;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    /// Mock backend that verifies input handoff, order, and progress.
    struct FakeBackend {
        pub execution_log: Mutex<Vec<(OperationId, Vec<PathBuf>)>>,
        pub fail_on_op: Option<OperationId>,
        pub delay: Duration,
        pub progress_steps: usize,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                execution_log: Mutex::new(Vec::new()),
                fail_on_op: None,
                delay: Duration::from_millis(5),
                progress_steps: 3,
            }
        }

        fn with_fail_on(op: OperationId) -> Self {
            Self {
                execution_log: Mutex::new(Vec::new()),
                fail_on_op: Some(op),
                delay: Duration::from_millis(5),
                progress_steps: 2,
            }
        }
    }

    #[async_trait::async_trait]
    impl Backend for FakeBackend {
        fn supports(&self, _request: &JobRequest) -> bool {
            true
        }

        async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
            {
                let mut log = self.execution_log.lock().unwrap();
                log.push((request.operation, request.inputs.clone()));
            }

            if let Some(fail_op) = self.fail_on_op
                && request.operation == fail_op
            {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::EngineFailed {
                        message: format!("intentional failure on {:?}", fail_op),
                    }],
                    duration_ms: 0,
                    size_delta: None,
                };
            }

            let dest_dir = match &request.output.location {
                OutputLocation::Directory(dir) => dir.clone(),
                OutputLocation::SameDirectory => request
                    .inputs
                    .first()
                    .and_then(|p| p.parent())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf(),
            };

            let mut out_paths = Vec::new();
            for (idx, in_path) in request.inputs.iter().enumerate() {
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

                // Simulate progress
                for p_idx in 1..=self.progress_steps {
                    tokio::time::sleep(self.delay).await;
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
                    let fraction = (p_idx as f64) / (self.progress_steps as f64);
                    context.send_progress(JobProgress {
                        completed_items: idx as u64,
                        total_items: request.inputs.len() as u64,
                        fraction,
                        current_item: Some(format!("processing item {idx}")),
                    });
                }

                let stem = in_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("item");
                let out_name = format!(
                    "{}{}_{:?}_{}{}.bin",
                    request.output.naming.prefix,
                    stem,
                    request.operation,
                    idx,
                    request.output.naming.suffix
                );
                let out_file = dest_dir.join(out_name);
                fs::write(&out_file, b"valid-output-payload").unwrap();
                out_paths.push(out_file);
            }

            JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs: out_paths,
                errors: Vec::new(),
                duration_ms: 10,
                size_delta: Some(10),
            }
        }
    }

    #[tokio::test]
    async fn test_sequential_execution_and_output_handoff() {
        let in_dir = tempdir().unwrap();
        let out_dir = tempdir().unwrap();

        let in_file_1 = in_dir.path().join("doc1.pdf");
        let in_file_2 = in_dir.path().join("doc2.pdf");
        fs::write(&in_file_1, b"pdf-data-1").unwrap();
        fs::write(&in_file_2, b"pdf-data-2").unwrap();

        let output_spec = OutputSpec {
            location: OutputLocation::Directory(out_dir.path().to_path_buf()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming {
                prefix: "final_".to_string(),
                suffix: "_opt".to_string(),
                use_new_extension: true,
            },
        };

        let spec =
            WorkflowSpec::pdf_optimization(vec![in_file_1.clone(), in_file_2.clone()], output_spec);

        let fake_backend = Arc::new(FakeBackend::new());
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let context = JobContext::new(CancellationToken::new(), tx);

        let progress_collector = tokio::spawn(async move {
            let mut fractions = Vec::new();
            while let Some(prog) = rx.recv().await {
                fractions.push(prog.fraction);
            }
            fractions
        });

        let result = WorkflowEngine::execute(spec, fake_backend.clone(), context).await;
        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(result.outputs.len(), 2);
        for p in &result.outputs {
            assert!(p.exists());
            assert!(p.starts_with(out_dir.path()));
        }

        // Verify execution order and input handoff
        let logs = fake_backend.execution_log.lock().unwrap().clone();
        assert_eq!(logs.len(), 2);

        // Step 1: RemoveMetadata
        assert_eq!(logs[0].0, OperationId::RemoveMetadata);
        assert_eq!(logs[0].1, vec![in_file_1, in_file_2]);

        // Step 2: Compress, inputs must be the outputs from Step 1
        assert_eq!(logs[1].0, OperationId::Compress);
        let step1_inputs = &logs[1].1;
        assert_eq!(step1_inputs.len(), 2);
        // Intermediates must have been placed in temporary directory, not in input or final out_dir
        for p in step1_inputs {
            assert!(p.to_string_lossy().contains("entropy_workflow_step_"));
            // Intermediates must be cleaned up after execution!
            assert!(
                !p.exists(),
                "intermediate file {:?} should have been cleaned up",
                p
            );
        }

        // Verify monotonic progress
        let fractions = progress_collector.await.unwrap();
        assert!(!fractions.is_empty());
        for w in fractions.windows(2) {
            assert!(
                w[0] <= w[1],
                "progress must be monotonically non-decreasing: {} > {}",
                w[0],
                w[1]
            );
        }
        assert_eq!(*fractions.last().unwrap(), 1.0);
    }

    #[tokio::test]
    async fn test_failure_stops_pipeline_and_cleans_intermediates() {
        let in_dir = tempdir().unwrap();
        let out_dir = tempdir().unwrap();

        let in_file = in_dir.path().join("input.png");
        fs::write(&in_file, b"image-payload").unwrap();

        let output_spec = OutputSpec {
            location: OutputLocation::Directory(out_dir.path().to_path_buf()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        };

        let spec = WorkflowSpec::web_image_prep(
            vec![in_file],
            output_spec,
            800,
            ConvertFormat::WebP,
            Some(80),
        )
        .unwrap();

        // Configure backend to fail on Convert (step 2)
        let fake_backend = Arc::new(FakeBackend::with_fail_on(OperationId::Convert));
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let context = JobContext::new(CancellationToken::new(), tx);

        let result = WorkflowEngine::execute(spec, fake_backend.clone(), context).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert_eq!(result.outputs.len(), 0);
        assert!(!result.errors.is_empty());

        let logs = fake_backend.execution_log.lock().unwrap().clone();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].0, OperationId::Resize);
        assert_eq!(logs[1].0, OperationId::Convert);

        // Step 1 intermediate files must be cleaned up on failure!
        let step1_outputs = &logs[1].1;
        for p in step1_outputs {
            assert!(
                !p.exists(),
                "intermediate file {:?} must be cleaned on failure",
                p
            );
        }
    }

    #[tokio::test]
    async fn test_cancellation_aborts_and_cleans_intermediates() {
        let in_dir = tempdir().unwrap();
        let out_dir = tempdir().unwrap();

        let in_file = in_dir.path().join("test_video.mp4");
        fs::write(&in_file, b"video-bits").unwrap();

        let output_spec = OutputSpec {
            location: OutputLocation::Directory(out_dir.path().to_path_buf()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        };

        let spec = WorkflowSpec::video_prep(vec![in_file], output_spec, MediaPreset::WebOptimized);

        let fake_backend = Arc::new(FakeBackend::new());
        let cancel_token = CancellationToken::new();
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        let context = JobContext::new(cancel_token.clone(), tx);

        // Cancel quickly after start
        let cancel_handle = cancel_token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(8)).await;
            cancel_handle.cancel();
        });

        let result = WorkflowEngine::execute(spec, fake_backend.clone(), context).await;
        assert_eq!(result.status, JobStatus::Cancelled);
        assert!(result.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_validation_rejects_empty_inputs_or_steps() {
        let out_dir = tempdir().unwrap();
        let output_spec = OutputSpec {
            location: OutputLocation::Directory(out_dir.path().to_path_buf()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        };

        // Empty inputs
        let spec_no_inputs = WorkflowSpec::new(
            "empty_inputs",
            vec![],
            output_spec.clone(),
            vec![WorkflowStep::new(
                "dummy",
                OperationId::RemoveMetadata,
                OperationOptions::RemoveMetadata,
            )],
        );
        assert!(spec_no_inputs.validate().is_err());

        // Empty steps
        let spec_no_steps = WorkflowSpec::new(
            "empty_steps",
            vec![PathBuf::from("/tmp/in.png")],
            output_spec,
            vec![],
        );
        assert!(spec_no_steps.validate().is_err());
    }
}
