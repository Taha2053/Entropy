use std::ffi::OsString;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{CompressionMode, JobError, JobProgress, JobRequest};

use crate::EngineError;
use crate::bundle::EngineKind;
use crate::process::ProcessSpec;
use crate::scheduler::JobContext;

use super::PdfBackend;
use super::paths::{create_output_transaction, resolve_output_path};
use super::validation::PdfOutputValidator;
use super::worker::{
    PdfWorkerAction, compression_probe, invoke_pdf_worker, pdf_open_job_error,
    validate_and_load_pdf,
};

impl PdfBackend {
    fn lossy_compression_spec(quality: u8, input: &Path, output: &Path) -> ProcessSpec {
        let profile: &[&str] = match quality {
            85.. => &["-dPDFSETTINGS=/printer"],
            75..=84 => &["-dPDFSETTINGS=/ebook"],
            // Use /ebook rather than /screen's 72 dpi. Keep monochrome scans at 300 dpi.
            _ => &[
                "-dPDFSETTINGS=/ebook",
                "-dDownsampleColorImages=true",
                "-dColorImageResolution=100",
                "-dDownsampleGrayImages=true",
                "-dGrayImageResolution=100",
                "-dDownsampleMonoImages=true",
                "-dMonoImageResolution=300",
            ],
        };
        let mut output_arg = OsString::from("-sOutputFile=");
        output_arg.push(output);
        ProcessSpec::new(
            EngineKind::Ghostscript,
            ["-sDEVICE=pdfwrite", "-dCompatibilityLevel=1.5"]
                .into_iter()
                .chain(profile.iter().copied())
                .chain([
                    "-dDetectDuplicateImages=true",
                    "-dCompressFonts=true",
                    "-dNOPAUSE",
                    "-dQUIET",
                    "-dBATCH",
                ])
                .map(OsString::from)
                .chain([output_arg, input.as_os_str().to_os_string()]),
        )
    }

    pub(super) async fn execute_compress(
        &self,
        request: &JobRequest,
        options: &entropy_core::jobs::CompressOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        let total = request.inputs.len() as u64;

        for (idx, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }

            context.send_progress(JobProgress {
                completed_items: idx as u64,
                total_items: total,
                fraction: (idx as f64) / (total as f64),
                current_item: input.file_name().map(|s| s.to_string_lossy().into_owned()),
            });

            let lossy = matches!(options.mode, CompressionMode::Lossy { .. });
            let probe = match compression_probe(input, lossy, &context.cancellation) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            let expected_pages = probe.pages;
            if lossy && probe.structure.is_none() {
                let has_gs = self
                    .runner
                    .as_ref()
                    .map(|r| r.bundle().path(EngineKind::Ghostscript).is_ok())
                    .unwrap_or(false);

                if !has_gs {
                    errors.push(JobError::EngineNotAvailable {
                        operation: OperationId::Compress,
                    });
                    continue;
                }
            }

            let dest = match resolve_output_path(input, &request.output, Some("pdf"), None) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let mut tx = match create_output_transaction(&dest, input, request.output.collision) {
                Ok(tx) => tx,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            match options.mode {
                CompressionMode::Lossless => {
                    // Check if private Qpdf engine is available in bundle
                    let has_qpdf = self
                        .runner
                        .as_ref()
                        .map(|r| r.bundle().path(EngineKind::Qpdf).is_ok())
                        .unwrap_or(false);

                    if has_qpdf {
                        let runner = self.runner.as_ref().unwrap();
                        let spec = ProcessSpec::new(
                            EngineKind::Qpdf,
                            vec![
                                input.as_os_str().to_os_string(),
                                OsString::from("--compress-streams=y"),
                                OsString::from("--object-streams=generate"),
                                tx.staging_path().as_os_str().to_os_string(),
                            ],
                        );

                        match runner.run(spec, context.cancellation.clone(), None).await {
                            Ok(output) => {
                                if !output.success() {
                                    errors.push(JobError::EngineFailed {
                                        message: format!(
                                            "qpdf execution failed: {}",
                                            output.stderr_string_lossy()
                                        ),
                                    });
                                    continue;
                                }
                            }
                            Err(e) => {
                                errors.push(e.into());
                                continue;
                            }
                        }
                    } else {
                        // Lopdf stream compression fallback
                        let mut compressed_doc = match validate_and_load_pdf(input) {
                            Ok(doc) => doc,
                            Err(error) => {
                                errors.push(error);
                                continue;
                            }
                        };
                        compressed_doc.compress();
                        if let Err(e) = compressed_doc.save(tx.staging_path()) {
                            errors.push(JobError::EngineFailed {
                                message: format!("failed to save compressed PDF: {e}"),
                            });
                            continue;
                        }
                    }

                    let validator = PdfOutputValidator::new().with_pages(expected_pages);
                    match tx.commit(&crate::output::ShrinkValidator {
                        inner: &validator,
                        source: input,
                    }) {
                        Ok(published) => outputs.push(published),
                        Err(e) => errors.push(e.into()),
                    }
                }
                CompressionMode::Lossy { quality } if probe.structure.is_some() => {
                    let expected = probe.structure.unwrap();
                    if let Err(error) = invoke_pdf_worker(
                        input,
                        None,
                        Some(tx.staging_path()),
                        PdfWorkerAction::Preserve(quality),
                        Some(&context.cancellation),
                    ) {
                        errors.push(pdf_open_job_error(input, error));
                        continue;
                    }
                    let validator = |path: &Path| {
                        invoke_pdf_worker(
                            path,
                            None,
                            None,
                            PdfWorkerAction::VerifyPreserved(expected),
                            Some(&context.cancellation),
                        )
                        .map_err(|error| {
                            match pdf_open_job_error(path, error) {
                                JobError::Cancelled => EngineError::ProcessCancelled,
                                error => EngineError::ValidationFailed {
                                    message: error.to_string(),
                                },
                            }
                        })
                    };
                    match tx.commit(&crate::output::ShrinkValidator {
                        inner: &validator,
                        source: input,
                    }) {
                        Ok(published) => outputs.push(published),
                        Err(error) => errors.push(error.into()),
                    }
                }
                CompressionMode::Lossy { quality } => {
                    let runner = self.runner.as_ref().unwrap();
                    let spec = Self::lossy_compression_spec(quality, input, tx.staging_path());

                    match runner.run(spec, context.cancellation.clone(), None).await {
                        Ok(output) => {
                            if !output.success() {
                                errors.push(JobError::EngineFailed {
                                    message: format!(
                                        "ghostscript execution failed: {}",
                                        output.stderr_string_lossy()
                                    ),
                                });
                                continue;
                            }
                        }
                        Err(e) => {
                            errors.push(e.into());
                            continue;
                        }
                    }

                    let validator = PdfOutputValidator::new().with_pages(expected_pages);
                    match tx.commit(&crate::output::ShrinkValidator {
                        inner: &validator,
                        source: input,
                    }) {
                        Ok(published) => outputs.push(published),
                        Err(e) => errors.push(e.into()),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
