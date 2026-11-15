// SPDX-License-Identifier: AGPL-3.0-or-later
//! Presentation slides processing backend using private bundled LibreOffice and Ghostscript engines.

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec, validate_request,
};
use std::ffi::OsString;
#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::bundle::EngineKind;
use crate::office::OfficeRenderer;
use crate::output::{NonEmptyValidator, OutputTransaction, OutputValidator};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::{Backend, JobContext};

/// Check whether a path represents a supported slide presentation format.
pub fn is_slide_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "pptx" | "ppsx" | "potx" | "ppt" | "pps" | "pot"
        ) {
            return true;
        }
    }
    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Slide;
    }
    false
}

/// Slide presentation processing backend.
#[derive(Clone, Default)]
pub struct SlideBackend {
    runner: Option<Arc<ProcessRunner>>,
}

impl std::fmt::Debug for SlideBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlideBackend")
            .field("has_runner", &self.runner.is_some())
            .finish()
    }
}

impl SlideBackend {
    pub fn new() -> Self {
        Self { runner: None }
    }

    pub fn new_with_runner(runner: Arc<ProcessRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }
}

#[async_trait::async_trait]
impl Backend for SlideBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        let Some(runner) = self.runner.as_ref() else {
            return false;
        };
        if runner.bundle().path(EngineKind::LibreOffice).is_err() || request.inputs.is_empty() {
            return false;
        }
        if !request.inputs.iter().all(|p| is_slide_path(p)) {
            return false;
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => match opts.format {
                ConvertFormat::Pdf => true,
                ConvertFormat::Jpeg | ConvertFormat::Png => {
                    runner.bundle().path(EngineKind::Ghostscript).is_ok()
                }
                _ => false,
            },
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let mut outputs = Vec::new();
        let mut errors: Vec<JobError> = validate_request(&request)
            .into_iter()
            .map(|error| JobError::InvalidRequest {
                message: error.to_string(),
            })
            .collect();
        if errors.is_empty() && !self.supports(&request) {
            errors.push(JobError::EngineNotAvailable {
                operation: request.operation,
            });
        }
        if errors.is_empty() {
            // supports() requires a verified private LibreOffice runner.
            if let Some(runner) = self.runner.as_ref() {
                let mut reports = Vec::new();
                for input in &request.inputs {
                    if let Err(error) = process_presentation(
                        input,
                        &request,
                        &context,
                        runner,
                        &mut outputs,
                        &mut reports,
                    )
                    .await
                    {
                        let cancelled = matches!(error, JobError::Cancelled);
                        errors.push(error);
                        if cancelled {
                            break;
                        }
                    }
                }
                if errors.is_empty() && matches!(request.options, OperationOptions::Inspect) {
                    match crate::pdf::publish_inspect_report(
                        &request,
                        &reports,
                        &context.cancellation,
                    ) {
                        Ok(path) => outputs.push(path),
                        Err(error) => errors.push(error),
                    }
                }
            }
        }
        let status = if context.is_cancelled() {
            JobStatus::Cancelled
        } else if errors.is_empty() {
            JobStatus::Completed
        } else {
            JobStatus::Failed
        };
        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

/// Per-presentation data published as the Inspect JSON report.
#[derive(Debug, serde::Serialize)]
struct SlideInspectReport {
    path: PathBuf,
    /// Slides rendered by the private LibreOffice engine, hidden slides included.
    slide_count: usize,
}

async fn process_presentation(
    input: &Path,
    request: &JobRequest,
    context: &JobContext,
    runner: &Arc<ProcessRunner>,
    outputs: &mut Vec<PathBuf>,
    reports: &mut Vec<SlideInspectReport>,
) -> Result<(), JobError> {
    if context.is_cancelled() {
        return Err(JobError::Cancelled);
    }
    let renderer = OfficeRenderer::new(runner.clone());
    let OperationOptions::Convert(options) = &request.options else {
        let temporary =
            crate::process::private_tempdir(".entropy-slide-inspect-").map_err(|error| {
                JobError::EngineFailed {
                    message: error.to_string(),
                }
            })?;
        let pdf = temporary.path().join("inspect.pdf");
        renderer
            .render_to_pdf(input, &pdf, context.cancellation.clone())
            .await?;
        let slide_count = crate::pdf::parse_pdf_bounded(&pdf, None)?.get_pages().len();
        reports.push(SlideInspectReport {
            path: input.to_path_buf(),
            slide_count,
        });
        return Ok(());
    };
    let extension = match options.format {
        ConvertFormat::Pdf => "pdf",
        ConvertFormat::Jpeg => "jpg",
        ConvertFormat::Png => "png",
        _ => {
            return Err(JobError::UnsupportedOperation {
                operation: request.operation,
                path: input.to_owned(),
            });
        }
    };
    let destination = resolve_dest_path(input, &request.output, extension)?;
    if options.format == ConvertFormat::Pdf {
        let mut transaction =
            create_output_transaction(&destination, input, request.output.collision)?;
        renderer
            .render_to_pdf(
                input,
                transaction.staging_path(),
                context.cancellation.clone(),
            )
            .await?;
        outputs.push(transaction.commit_cancellable(
            &crate::pdf::PdfOutputValidator::default(),
            &context.cancellation,
        )?);
        return Ok(());
    }

    let parent = destination.parent().unwrap_or(Path::new("."));
    let mut temporary = tempfile::Builder::new();
    temporary.prefix(".entropy-slide-render-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary.permissions(fs::Permissions::from_mode(0o700));
    }
    let temporary = temporary
        .tempdir_in(parent)
        .map_err(|error| JobError::EngineFailed {
            message: error.to_string(),
        })?;
    let pdf = temporary.path().join("slides.pdf");
    renderer
        .render_to_pdf(input, &pdf, context.cancellation.clone())
        .await?;
    let page_count = crate::pdf::parse_pdf_bounded(&pdf, None)?.get_pages().len();
    let stem = destination.file_stem().unwrap_or_default();
    for page in 1..=page_count {
        if context.is_cancelled() {
            return Err(JobError::Cancelled);
        }
        let page_destination = if page_count == 1 {
            destination.clone()
        } else {
            let mut name = stem.to_os_string();
            name.push(format!("_slide_{page}.{extension}"));
            parent.join(name)
        };
        let mut transaction =
            create_output_transaction(&page_destination, input, request.output.collision)?;
        let mut output_argument = OsString::from("-sOutputFile=");
        output_argument.push(transaction.staging_path());
        let mut arguments = vec![
            OsString::from(if options.format == ConvertFormat::Jpeg {
                "-sDEVICE=jpeg"
            } else {
                "-sDEVICE=png16m"
            }),
            OsString::from("-r300"),
            OsString::from("-dSAFER"),
            OsString::from("-dNOPAUSE"),
            OsString::from("-dQUIET"),
            OsString::from("-dBATCH"),
            OsString::from(format!("-dFirstPage={page}")),
            OsString::from(format!("-dLastPage={page}")),
            output_argument,
        ];
        if options.format == ConvertFormat::Jpeg {
            arguments.push(OsString::from(format!(
                "-dJPEGQ={}",
                options.quality.unwrap_or(90)
            )));
        }
        arguments.extend([OsString::from("-f"), pdf.as_os_str().to_owned()]);
        let spec = ProcessSpec::new(EngineKind::Ghostscript, arguments)
            .wall_timeout(Duration::from_secs(60))
            .output_file_limit(crate::image_backend::MAX_ENCODED_IMAGE_BYTES);
        let result = runner.run(spec, context.cancellation.clone(), None).await?;
        if !result.success() {
            return Err(JobError::EngineFailed {
                message: format!(
                    "slide rasterization failed: {}",
                    result.stderr_string_lossy()
                ),
            });
        }
        outputs.push(transaction.commit_cancellable(
            &SlideImageValidator {
                format: if options.format == ConvertFormat::Jpeg {
                    image::ImageFormat::Jpeg
                } else {
                    image::ImageFormat::Png
                },
                cancellation: &context.cancellation,
            },
            &context.cancellation,
        )?);
    }
    Ok(())
}

struct SlideImageValidator<'a> {
    format: image::ImageFormat,
    cancellation: &'a tokio_util::sync::CancellationToken,
}

impl OutputValidator for SlideImageValidator<'_> {
    fn validate(&self, path: &Path) -> Result<(), crate::EngineError> {
        NonEmptyValidator.validate(path)?;
        let reader = image::ImageReader::open(path)?.with_guessed_format()?;
        if reader.format() != Some(self.format) {
            return Err(crate::EngineError::ValidationFailed {
                message: "incorrect slide image encoding".into(),
            });
        }
        crate::image_backend::load_image_with_limits(path, None, self.cancellation).map_err(
            |error| crate::EngineError::ValidationFailed {
                message: error.to_string(),
            },
        )?;
        Ok(())
    }
}

fn resolve_dest_path(
    input: &Path,
    output_spec: &OutputSpec,
    ext: &str,
) -> Result<PathBuf, JobError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("input has no parent: {}", input.display()),
            })?
            .to_path_buf(),
        OutputLocation::Directory(dir) => dir.clone(),
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("presentation");
    let file_name = format!(
        "{}{}{}.{}",
        output_spec.naming.prefix, stem, output_spec.naming.suffix, ext
    );
    Ok(parent.join(file_name))
}

fn create_output_transaction(
    dest: &Path,
    source: &Path,
    policy: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    let same = paths_same(dest, source);
    if same && policy == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, CollisionPolicy::AutoRename).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, source, policy).map_err(JobError::from)
    }
}

fn paths_same(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{ConvertOptions, JobId};

    #[test]
    fn test_is_slide_path() {
        assert!(is_slide_path(Path::new("deck.pptx")));
        assert!(is_slide_path(Path::new("deck.ppt")));
        assert!(!is_slide_path(Path::new("doc.docx")));
    }

    #[test]
    fn test_slide_backend_missing_engine_fails() {
        let backend = SlideBackend::new();
        assert!(!backend.supports(&JobRequest {
            id: JobId::new(),
            inputs: vec![PathBuf::from("test.pptx")],
            operation: OperationId::Convert,
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                naming: Default::default(),
                collision: CollisionPolicy::Fail,
            },
        }));
    }
}
