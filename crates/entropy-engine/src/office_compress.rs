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
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressionMode, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::EngineError;
use crate::archive::{ArchiveError, ArchiveLimits, preflight_zip};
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
        let output = request.output;
        let mut outputs = Vec::new();
        let mut errors = Vec::new();
        let results = context
            .run_batch(
                &request.inputs,
                move |input, cancellation| compress_one(input, &output, quality, cancellation),
                |index, completed, _| {
                    context.report_batch_progress(&request.inputs, index, completed);
                    true
                },
            )
            .await;
        let skipped = results.len() < request.inputs.len();
        for result in results {
            match result {
                Ok(path) => outputs.push(path),
                Err(error) => errors.push(error),
            }
        }
        let status = if (skipped && context.is_cancelled()) || errors.contains(&JobError::Cancelled)
        {
            if !errors.contains(&JobError::Cancelled) {
                errors.push(JobError::Cancelled);
            }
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

fn destination(input: &Path, output: &OutputSpec) -> Result<PathBuf, JobError> {
    let parent = match &output.location {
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
        output.naming.prefix, stem, output.naming.suffix, ext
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
    output: &OutputSpec,
    quality: Option<u8>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<PathBuf, JobError> {
    let mut file = fs::File::open(input).map_err(|e| invalid(input, e))?;
    let limits = ArchiveLimits {
        max_files: MAX_ENTRIES as u64,
        ..ArchiveLimits::default()
    };
    preflight_zip(&mut file, &limits, Some(cancellation)).map_err(|e| match e {
        ArchiveError::Cancelled => JobError::Cancelled,
        e => invalid(input, e),
    })?;
    file.rewind().map_err(|e| invalid(input, e))?;
    let mut archive = ZipArchive::new(file).map_err(|e| invalid(input, e))?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid(input, "too many entries"));
    }

    let dest = destination(input, output)?;
    let mut tx = if dest == input && output.collision == CollisionPolicy::AutoRename {
        OutputTransaction::new(&dest, CollisionPolicy::AutoRename)
    } else {
        OutputTransaction::new_with_source(&dest, input, output.collision)
    }
    .map_err(JobError::from)?;

    let mut names = Vec::with_capacity(archive.len());
    {
        let staged = fs::File::create(tx.staging_path()).map_err(EngineError::Io)?;
        let mut writer = ZipWriter::new(staged);
        let mut remaining = MAX_TOTAL_BYTES;
        for i in 0..archive.len() {
            if cancellation.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let entry = archive.by_index(i).map_err(|e| invalid(input, e))?;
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
            let limit = MAX_ENTRY_BYTES.min(remaining);
            let mut data = Vec::with_capacity(entry.size().min(limit) as usize);
            entry
                .take(limit + 1)
                .read_to_end(&mut data)
                .map_err(|e| invalid(input, e))?;
            let expanded = data.len() as u64;
            if expanded > remaining {
                return Err(invalid(input, "expanded size exceeds the safety limit"));
            }
            if expanded > MAX_ENTRY_BYTES {
                return Err(invalid(input, format!("entry {name} is too large")));
            }
            remaining -= expanded;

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
        let mut file = fs::File::open(path)?;
        preflight_zip(&mut file, &limits, Some(cancellation)).map_err(|e| match e {
            ArchiveError::Cancelled => EngineError::ProcessCancelled,
            e => EngineError::ValidationFailed {
                message: format!("rewritten document does not reopen: {e}"),
            },
        })?;
        file.rewind()?;
        let reopened = ZipArchive::new(file).map_err(|e| EngineError::ValidationFailed {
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
    tx.commit_cancellable(
        &ShrinkValidator {
            inner: &validator,
            source: input,
        },
        cancellation,
    )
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
    let (img, metadata) =
        crate::image_backend::decode_jpeg_with_metadata(Cursor::new(data)).ok()?;
    let mut out = Vec::new();
    crate::image_backend::encode_jpeg(&mut out, &img, quality, metadata).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{CompressOptions, JobId, OutputNaming};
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
            &request(&input, dir.path()).output,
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

    #[tokio::test]
    async fn office_batch_preserves_order_and_jpeg_color_and_orientation() {
        use image::{ImageDecoder, ImageEncoder};
        use little_exif::{exif_tag::ExifTag, metadata::Metadata};
        let dir = tempfile::tempdir().unwrap();
        let mut photo = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut photo, 98);
        let icc = b"test office ICC profile".to_vec();
        encoder.set_icc_profile(icc.clone()).unwrap();
        let mut exif = Metadata::new();
        exif.set_tag(ExifTag::Orientation(vec![6]));
        encoder.set_exif_metadata(exif.encode().unwrap()).unwrap();
        let pixels = image::RgbImage::from_fn(256, 128, |x, y| {
            let n = (x + 256 * y).wrapping_mul(0x9e3779b9);
            image::Rgb([(n >> 9) as u8, (n >> 17) as u8, (n >> 24) as u8])
        });
        pixels.write_with_encoder(encoder).unwrap();
        assert!(photo.len() > MIN_IMAGE_BYTES);
        let inputs = ["b.docx", "a.docx"].map(|name| dir.path().join(name));
        let bytes = docx_with(&[("word/media/photo.jpg", photo, CompressionMethod::Stored)]);
        for input in &inputs {
            fs::write(input, &bytes).unwrap();
        }
        let mut request = request(&inputs[0], dir.path());
        request.inputs = inputs.to_vec();
        let (progress, _rx) = tokio::sync::mpsc::channel(8);
        let result = OfficeCompressBackend::new()
            .execute(
                request.clone(),
                JobContext::new(CancellationToken::new(), progress),
            )
            .await;
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        assert_eq!(
            result.outputs,
            ["b_compressed.docx", "a_compressed.docx"].map(|name| dir.path().join(name))
        );
        for (input, output) in inputs.iter().zip(&result.outputs) {
            let mut archive = ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
            let mut embedded = Vec::new();
            archive
                .by_name("word/media/photo.jpg")
                .unwrap()
                .read_to_end(&mut embedded)
                .unwrap();
            let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(embedded)).unwrap();
            assert_eq!(decoder.dimensions(), (128, 256));
            assert_eq!(decoder.icc_profile().unwrap(), Some(icc.clone()));
            assert_eq!(
                decoder.orientation().unwrap(),
                image::metadata::Orientation::NoTransforms
            );
            assert!(fs::metadata(output).unwrap().len() < bytes.len() as u64);
            assert_eq!(fs::read(input).unwrap(), bytes);
        }
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let (progress, _rx) = tokio::sync::mpsc::channel(8);
        let cancelled = OfficeCompressBackend::new()
            .execute(request, JobContext::new(cancellation, progress))
            .await;
        assert_eq!(cancelled.status, JobStatus::Cancelled);
        assert_eq!(cancelled.errors, [JobError::Cancelled]);
        assert!(cancelled.outputs.is_empty());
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
            &request(&input, dir.path()).output,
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
