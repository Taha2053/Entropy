//! Compression for ZIP-based office documents (DOCX, XLSX, PPTX, ODT, ODS,
//! ODP, EPUB).
//!
//! The container is rewritten entry by entry: XML and other parts are
//! re-deflated at maximum level, PNG parts are optimized losslessly, and JPEG
//! parts are re-encoded at the requested quality only when that is smaller.
//! Entry names, order and the ODF/EPUB `mimetype` entry (stored, first) are
//! preserved so office suites open the result unchanged. The rewritten file
//! must reopen with the same entries and be meaningfully smaller, otherwise
//! nothing is published.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressionMode, JobError, JobProgress, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::EngineError;
use crate::output::{OutputTransaction, ShrinkValidator};
use crate::scheduler::{Backend, JobContext};

const MAX_ENTRIES: usize = 20_000;
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
/// Images smaller than this are not worth re-encoding.
const MIN_IMAGE_BYTES: usize = 16 * 1024;

const OFFICE_EXTENSIONS: &[&str] = &["docx", "xlsx", "pptx", "odt", "ods", "odp", "epub"];

fn is_office_container(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| OFFICE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Backend for `Compress` on ZIP-based office documents.
#[derive(Debug, Default, Clone, Copy)]
pub struct OfficeCompressBackend;

impl OfficeCompressBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Backend for OfficeCompressBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        request.operation == OperationId::Compress
            && matches!(request.options, OperationOptions::Compress(_))
            && !request.inputs.is_empty()
            && request.inputs.iter().all(|p| is_office_container(p))
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started = Instant::now();
        let quality = match &request.options {
            OperationOptions::Compress(o) => match o.mode {
                CompressionMode::Lossless => None,
                CompressionMode::Lossy { quality } => Some(quality.clamp(1, 100)),
            },
            _ => None,
        };
        let total = request.inputs.len() as u64;
        let mut outputs = Vec::new();
        let mut errors = Vec::new();
        for (index, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                break;
            }
            let input = input.clone();
            let job = request.clone();
            let cancellation = context.cancellation.clone();
            let result = tokio::task::spawn_blocking(move || {
                compress_one(&input, &job, quality, &cancellation)
            })
            .await
            .unwrap_or_else(|e| {
                Err(JobError::EngineFailed {
                    message: format!("office compression task failed: {e}"),
                })
            });
            match result {
                Ok(path) => outputs.push(path),
                Err(error) => errors.push(error),
            }
            context.send_progress(JobProgress {
                completed_items: index as u64 + 1,
                total_items: total,
                fraction: (index as f64 + 1.0) / total as f64,
                current_item: request.inputs[index]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
            });
        }
        let status = if errors.contains(&JobError::Cancelled) {
            JobStatus::Cancelled
        } else if outputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };
        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

fn destination(input: &Path, request: &JobRequest) -> Result<PathBuf, JobError> {
    let parent = match &request.output.location {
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
        .unwrap_or("document");
    let ext = input.extension().and_then(|s| s.to_str()).unwrap_or("zip");
    Ok(parent.join(format!(
        "{}{}{}.{}",
        request.output.naming.prefix, stem, request.output.naming.suffix, ext
    )))
}

fn invalid(input: &Path, why: impl std::fmt::Display) -> JobError {
    JobError::InvalidRequest {
        message: format!(
            "{} is not a readable office document: {why}",
            input.display()
        ),
    }
}

fn compress_one(
    input: &Path,
    request: &JobRequest,
    quality: Option<u8>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<PathBuf, JobError> {
    let file = fs::File::open(input).map_err(|e| invalid(input, e))?;
    let mut archive = ZipArchive::new(file).map_err(|e| invalid(input, e))?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid(input, "too many entries"));
    }

    let dest = destination(input, request)?;
    let mut tx = if dest == input && request.output.collision == CollisionPolicy::AutoRename {
        OutputTransaction::new(&dest, CollisionPolicy::AutoRename)
    } else {
        OutputTransaction::new_with_source(&dest, input, request.output.collision)
    }
    .map_err(JobError::from)?;

    let mut names = Vec::with_capacity(archive.len());
    {
        let staged = fs::File::create(tx.staging_path()).map_err(EngineError::Io)?;
        let mut writer = ZipWriter::new(staged);
        let mut total = 0_u64;
        for i in 0..archive.len() {
            if cancellation.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let mut entry = archive.by_index(i).map_err(|e| invalid(input, e))?;
            if entry.encrypted() {
                return Err(invalid(input, "encrypted entries are not supported"));
            }
            let name = entry.name().map_err(|e| invalid(input, e))?.into_owned();
            if entry.is_dir() {
                writer
                    .add_directory(name.as_str(), SimpleFileOptions::default())
                    .map_err(|e| invalid(input, e))?;
                names.push(name);
                continue;
            }
            if entry.size() > MAX_ENTRY_BYTES {
                return Err(invalid(input, format!("entry {name} is too large")));
            }
            total += entry.size();
            if total > MAX_TOTAL_BYTES {
                return Err(invalid(input, "expanded size exceeds the safety limit"));
            }
            let mut data = Vec::with_capacity(entry.size() as usize);
            entry
                .by_ref()
                .take(MAX_ENTRY_BYTES + 1)
                .read_to_end(&mut data)
                .map_err(|e| invalid(input, e))?;
            drop(entry);

            // ODF/EPUB require `mimetype` to stay uncompressed.
            let options = if name == "mimetype" {
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
            } else {
                SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .compression_level(Some(9))
            };
            let data = shrink_part(&name, data, quality);
            writer
                .start_file(name.as_str(), options)
                .map_err(|e| invalid(input, e))?;
            writer.write_all(&data).map_err(EngineError::Io)?;
            names.push(name);
        }
        writer.finish().map_err(|e| invalid(input, e))?;
    }

    let validator = move |path: &Path| -> Result<(), EngineError> {
        let reopened =
            ZipArchive::new(fs::File::open(path)?).map_err(|e| EngineError::ValidationFailed {
                message: format!("rewritten document does not reopen: {e}"),
            })?;
        let rewritten: Vec<String> = reopened
            .file_names()
            .map(|n| n.map(|n| n.into_owned()))
            .collect::<Result<_, _>>()
            .map_err(|e| EngineError::ValidationFailed {
                message: format!("rewritten document has an invalid entry name: {e}"),
            })?;
        if rewritten.len() != names.len() || names.iter().any(|n| !rewritten.contains(n)) {
            return Err(EngineError::ValidationFailed {
                message: "rewritten document lost or gained parts".into(),
            });
        }
        Ok(())
    };
    tx.commit(&ShrinkValidator {
        inner: &validator,
        source: input,
    })
    .map_err(JobError::from)
}

/// Optimize one part's bytes; returns the original when no smaller valid
/// encoding is found.
fn shrink_part(name: &str, data: Vec<u8>, quality: Option<u8>) -> Vec<u8> {
    if data.len() < MIN_IMAGE_BYTES {
        return data;
    }
    let lower = name.to_ascii_lowercase();
    let candidate = if lower.ends_with(".png") {
        crate::image_backend::optimize_png_with(&data, false, true).ok()
    } else if (lower.ends_with(".jpg") || lower.ends_with(".jpeg"))
        && let Some(quality) = quality
    {
        reencode_jpeg(&data, quality)
    } else {
        None
    };
    match candidate {
        Some(smaller) if smaller.len() < data.len() => smaller,
        _ => data,
    }
}

fn reencode_jpeg(data: &[u8], quality: u8) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::with_format(Cursor::new(data), image::ImageFormat::Jpeg);
    reader.limits(crate::image_backend::image_limits());
    let img = reader.decode().ok()?;
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    img.to_rgb8().write_with_encoder(encoder).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{CompressOptions, JobId, OutputNaming, OutputSpec};
    use tokio_util::sync::CancellationToken;

    fn docx_with(parts: &[(&str, Vec<u8>, CompressionMethod)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data, method) in parts {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(*method),
                )
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn request(input: &Path, out: &Path) -> JobRequest {
        let options = OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossy { quality: 80 },
        });
        JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input.to_path_buf()],
            output: OutputSpec {
                location: OutputLocation::Directory(out.to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming {
                    prefix: String::new(),
                    suffix: options.output_suffix(),
                    use_new_extension: false,
                },
            },
            options,
        }
    }

    #[test]
    fn stored_document_shrinks_and_keeps_every_part() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("report.docx");
        let xml = "<w:p>hello</w:p>".repeat(4000).into_bytes();
        fs::write(
            &input,
            docx_with(&[
                (
                    "[Content_Types].xml",
                    b"<Types/>".to_vec(),
                    CompressionMethod::Stored,
                ),
                ("word/document.xml", xml.clone(), CompressionMethod::Stored),
            ]),
        )
        .unwrap();
        let before = fs::read(&input).unwrap();
        let out = compress_one(
            &input,
            &request(&input, dir.path()),
            Some(80),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(out.file_name().unwrap(), "report_compressed.docx");
        assert!(fs::metadata(&out).unwrap().len() < before.len() as u64);
        let mut reopened = ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
        let mut body = Vec::new();
        reopened
            .by_name("word/document.xml")
            .unwrap()
            .read_to_end(&mut body)
            .unwrap();
        assert_eq!(body, xml, "document content is byte-identical");
        assert!(reopened.by_name("[Content_Types].xml").is_ok());
        assert_eq!(fs::read(&input).unwrap(), before, "source untouched");
    }

    #[test]
    fn already_compact_document_is_not_republished() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("small.odt");
        fs::write(
            &input,
            docx_with(&[
                (
                    "mimetype",
                    b"application/vnd.oasis.opendocument.text".to_vec(),
                    CompressionMethod::Stored,
                ),
                ("content.xml", b"<x/>".to_vec(), CompressionMethod::Deflated),
            ]),
        )
        .unwrap();
        let err = compress_one(
            &input,
            &request(&input, dir.path()),
            Some(80),
            &CancellationToken::new(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            JobError::AlreadyCompact {
                path: input.clone()
            }
        );
        assert!(!dir.path().join("small_compressed.odt").exists());
    }
}
