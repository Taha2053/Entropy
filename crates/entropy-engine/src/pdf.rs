//! PDF processing backend for Entropy.
//!
//! Handles:
//! - Structural operations preserving 100% of vector graphics, embedded fonts, and text:
//!   - Merge (multiple PDF documents into one)
//!   - Split (splitting documents into page ranges)
//!   - ExtractPages (extracting arbitrary page subsets in specified order)
//!   - Rotate (lossless 90/180/270 degree rotation of page dictionary geometry)
//!   - RemoveMetadata (stripping `/Info` and `/Metadata` dictionaries)
//!   - Inspect (extracting page counts, dimensions, encryption status, and metadata)
//! - Lossless and lossy compression:
//!   - Lossless compression via bundled `qpdf` through `ProcessRunner` (with `lopdf` fallback)
//!   - Lossy compression via the isolated image optimizer or bundled Ghostscript
//! - Conversion:
//!   - Images to PDF (pure Rust via `image` and `lopdf` XObjects)
//!   - PDF to images (PDF render via bundled `Ghostscript` through `ProcessRunner`)
//! - Strict security & validation invariants:
//!   - Bounded header sniffing (`%PDF-` magic bytes)
//!   - Encryption detection with structured "password required" failure
//!   - Strict page range and bounds validation
//!   - Independent staging validation via `PdfOutputValidator`:
//!     reopens document, asserts page counts, orientations, metadata removal, and text markers
//!   - Atomic no-clobber publication via `OutputTransaction`
//!   - Monotonic per-item progress reporting and responsive cancellation

use std::fs;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ConvertFormat, JobError, JobProgress, JobRequest, JobResult, JobStatus, OperationOptions,
};

use crate::bundle::EngineKind;
use crate::process::ProcessRunner;
use crate::scheduler::{Backend, JobContext};

use convert::is_image_path;
use paths::is_pdf_path;

mod compress;
mod compress_preserving;
mod convert;
mod metadata;
mod pages;
mod paths;
mod validation;
mod worker;

pub use convert::images_to_pdf;
pub use metadata::{edit_metadata_doc, read_pdf_metadata, remove_metadata_doc};
pub use pages::{extract_pages_doc, merge_documents, rotate_doc};
pub use validation::PdfOutputValidator;
pub use worker::{MAX_PDF_INPUT_BYTES, parse_pdf_bounded, run_pdf_worker_from_env};

pub(crate) use metadata::publish_inspect_report;
pub(crate) use pages::selected_page_document;
pub(crate) use worker::{PdfOpenError, open_pdf_isolated};

#[cfg(test)]
mod test_support;

/// Asynchronous PDF processing backend.
pub struct PdfBackend {
    runner: Option<Arc<ProcessRunner>>,
}

impl PdfBackend {
    /// Create a new backend bound to a process runner for private bundled engines.
    pub fn new(runner: Arc<ProcessRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }

    /// Create a standalone backend for purely in-process structural operations.
    pub fn without_runner() -> Self {
        Self { runner: None }
    }
}

impl Default for PdfBackend {
    fn default() -> Self {
        Self::without_runner()
    }
}

#[async_trait]
impl Backend for PdfBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        match request.operation {
            OperationId::Merge => {
                !request.inputs.is_empty() && request.inputs.iter().all(|p| is_pdf_path(p))
            }
            OperationId::Split => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::Split(_))
            }
            OperationId::ExtractPages => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::ExtractPages(_))
            }
            OperationId::Rotate => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::Rotate(_))
            }
            OperationId::RemoveMetadata => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::RemoveMetadata)
            }
            OperationId::EditMetadata => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::EditMetadata(_))
            }
            OperationId::Inspect => {
                !request.inputs.is_empty() && request.inputs.iter().all(|p| is_pdf_path(p))
            }
            OperationId::Compress => {
                !request.inputs.is_empty()
                    && request.inputs.iter().all(|p| is_pdf_path(p))
                    && matches!(request.options, OperationOptions::Compress(_))
            }
            OperationId::OrganizePdf => {
                !request.inputs.is_empty() && request.inputs.iter().all(|p| is_pdf_path(p))
            }
            OperationId::Convert => match &request.options {
                OperationOptions::Convert(opts) => {
                    if opts.format == ConvertFormat::Pdf {
                        !request.inputs.is_empty()
                            && request
                                .inputs
                                .iter()
                                .all(|p| is_image_path(p) || is_pdf_path(p))
                    } else if matches!(opts.format, ConvertFormat::Pptx | ConvertFormat::Docx) {
                        self.runner.as_ref().is_some_and(|runner| {
                            runner.bundle().path(EngineKind::LibreOffice).is_ok()
                        }) && !request.inputs.is_empty()
                            && request.inputs.iter().all(|path| is_pdf_path(path))
                    } else if opts.format.is_image() || opts.format.is_document() {
                        !request.inputs.is_empty() && request.inputs.iter().all(|p| is_pdf_path(p))
                    } else {
                        false
                    }
                }
                _ => false,
            },
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let start = Instant::now();
        let validation_errors = entropy_core::jobs::validate_request(&request);
        if !validation_errors.is_empty() {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: validation_errors
                    .into_iter()
                    .map(|error| JobError::InvalidRequest {
                        message: error.to_string(),
                    })
                    .collect(),
                duration_ms: start.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        if !self.supports(&request) {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::UnsupportedOperation {
                    operation: request.operation,
                    path: request.inputs.first().cloned().unwrap_or_default(),
                }],
                duration_ms: start.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let total_items = request.inputs.len() as u64;
        context.send_progress(JobProgress {
            completed_items: 0,
            total_items,
            fraction: 0.0,
            current_item: request
                .inputs
                .first()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned()),
        });

        if context.is_cancelled() {
            return JobResult {
                id: request.id,
                status: JobStatus::Cancelled,
                outputs: Vec::new(),
                errors: vec![JobError::Cancelled],
                duration_ms: start.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let mut outputs = Vec::new();
        let mut errors = Vec::new();

        match &request.options {
            OperationOptions::Merge => {
                self.execute_merge(&request, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::Split(opts) => {
                self.execute_split(&request, opts, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::ExtractPages(opts) => {
                self.execute_extract_pages(&request, opts, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::Rotate(opts) => {
                self.execute_rotate(&request, opts, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::RemoveMetadata => {
                self.execute_remove_metadata(&request, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::EditMetadata(fields) => {
                self.execute_edit_metadata(&request, fields, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::Inspect => {
                self.execute_inspect(&request, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::Compress(opts) => {
                self.execute_compress(&request, opts, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::OrganizePdf => {
                self.execute_organize(&request, &context, &mut outputs, &mut errors)
                    .await;
            }
            OperationOptions::Convert(opts) => {
                self.execute_convert(&request, opts, &context, &mut outputs, &mut errors)
                    .await;
            }
            _ => {
                errors.push(JobError::UnsupportedOperation {
                    operation: request.operation,
                    path: request.inputs.first().cloned().unwrap_or_default(),
                });
            }
        }

        let status = if context.is_cancelled() {
            JobStatus::Cancelled
        } else if !errors.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        if status == JobStatus::Completed {
            context.send_progress(JobProgress {
                completed_items: total_items,
                total_items,
                fraction: 1.0,
                current_item: None,
            });
        }

        let size_delta = if request.operation == OperationId::Inspect || outputs.is_empty() {
            None
        } else {
            let in_bytes: u64 = request
                .inputs
                .iter()
                .filter_map(|p| fs::metadata(p).ok())
                .map(|m| m.len())
                .sum();
            let out_bytes: u64 = outputs
                .iter()
                .filter_map(|p| fs::metadata(p).ok())
                .map(|m| m.len())
                .sum();
            Some(out_bytes as i64 - in_bytes as i64)
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: start.elapsed().as_millis() as u64,
            size_delta,
        }
    }
}

#[cfg(test)]
mod tests;
