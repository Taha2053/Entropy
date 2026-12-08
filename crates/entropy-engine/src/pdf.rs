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

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use image::GenericImageView;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressionMode, ConvertFormat, ConvertOptions, ExtractPagesOptions, JobError,
    JobProgress, JobRequest, JobResult, JobStatus, OperationOptions, OutputLocation, OutputSpec,
    RotateAngle, RotateOptions, SplitOptions,
};

use crate::EngineError;
use crate::bundle::EngineKind;
use crate::output::{OutputTransaction, OutputValidator};
use crate::pdf_compress::{self, LossyRoute, Structure};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::{Backend, JobContext};

/// Maximum encoded PDF size accepted by the isolated parser worker.
pub const MAX_PDF_INPUT_BYTES: u64 = 512 * 1024 * 1024;

// ---------------------------------------------------------------------------
// PdfOutputValidator
// ---------------------------------------------------------------------------

/// Output validator for staged PDF files.
///
/// Ensures the staged file is a regular non-empty file, contains valid `%PDF-`
/// header and `%%EOF` trailer markers, successfully reopens with `lopdf`, and
/// matches expected page count, orientation, metadata absence, and text markers.
#[derive(Debug, Clone, Default)]
pub struct PdfOutputValidator {
    pub expected_pages: Option<usize>,
    pub expected_rotation: Option<i64>,
    pub expected_rotations: Vec<i64>,
    pub expected_text_markers: Vec<String>,
    pub expected_info_absent: bool,
}

impl PdfOutputValidator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_pages(mut self, pages: usize) -> Self {
        self.expected_pages = Some(pages);
        self
    }

    pub fn with_rotation(mut self, rotation: i64) -> Self {
        self.expected_rotation = Some(rotation);
        self
    }

    pub fn with_rotations(mut self, rotations: impl IntoIterator<Item = i64>) -> Self {
        self.expected_rotations = rotations.into_iter().collect();
        self
    }

    pub fn with_info_absent(mut self, absent: bool) -> Self {
        self.expected_info_absent = absent;
        self
    }

    pub fn with_text_markers(
        mut self,
        markers: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.expected_text_markers = markers.into_iter().map(Into::into).collect();
        self
    }
}

impl OutputValidator for PdfOutputValidator {
    fn validate(&self, output: &Path) -> Result<(), EngineError> {
        // 1. Regular file check & non-empty
        let meta = fs::symlink_metadata(output).map_err(EngineError::Io)?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "output is empty or not a regular file: {}",
                    output.display()
                ),
            });
        }

        // 2. Header and trailer check
        let mut file = File::open(output).map_err(EngineError::Io)?;
        let mut head = [0u8; 1024];
        let bytes_read = file.read(&mut head).map_err(EngineError::Io)?;
        let head_slice = &head[..bytes_read];
        if !head_slice.windows(5).any(|w| w == b"%PDF-") {
            return Err(EngineError::ValidationFailed {
                message: format!("output missing %PDF- header: {}", output.display()),
            });
        }

        // Check %%EOF within last 1024 bytes
        let file_len = meta.len();
        let tail_len = file_len.min(1024);
        file.seek(SeekFrom::End(-(tail_len as i64)))
            .map_err(EngineError::Io)?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail).map_err(EngineError::Io)?;
        if !tail.windows(5).any(|w| w == b"%%EOF") {
            return Err(EngineError::ValidationFailed {
                message: format!("output missing %%EOF marker: {}", output.display()),
            });
        }

        // 3. Reopen with bounded parser
        let doc = parse_pdf_bounded(output, None).map_err(|e| EngineError::ValidationFailed {
            message: format!("failed to reopen produced PDF {}: {e}", output.display()),
        })?;

        // 4. Assert page count
        let pages = doc.get_pages();
        if let Some(expected_count) = self.expected_pages
            && pages.len() != expected_count
        {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "expected {} pages, but produced PDF has {}",
                    expected_count,
                    pages.len()
                ),
            });
        }

        // 5. Assert per-page rotation sequence
        if !self.expected_rotations.is_empty() || self.expected_rotation.is_some() {
            let mut sorted_pages: Vec<_> = pages.iter().collect();
            sorted_pages.sort_by_key(|&(num, _)| num);
            for (idx, (page_num, page_id)) in sorted_pages.iter().map(|&(n, p)| (n, *p)).enumerate()
            {
                let effective_rot = find_inherited_attribute(&doc, page_id, b"Rotate")
                    .and_then(|o| o.as_i64())
                    .unwrap_or(0_i64)
                    .rem_euclid(360);
                let expected_rot = if let Some(rot) = self.expected_rotations.get(idx).copied() {
                    rot
                } else {
                    self.expected_rotation.unwrap_or_default()
                }
                .rem_euclid(360);

                if effective_rot != expected_rot {
                    return Err(EngineError::ValidationFailed {
                        message: format!(
                            "expected page {page_num} rotation {expected_rot}, but found effective rotation {effective_rot}"
                        ),
                    });
                }
            }
        }

        // 6. Assert metadata absent
        if self.expected_info_absent {
            if doc.trailer.has(b"Info") {
                return Err(EngineError::ValidationFailed {
                    message: "trailer still contains Info dictionary".to_string(),
                });
            }
            if let Ok(catalog) = doc.catalog()
                && catalog.has(b"Metadata")
            {
                return Err(EngineError::ValidationFailed {
                    message: "catalog still contains Metadata stream".to_string(),
                });
            }
        }

        // 7. Assert expected text markers in order
        if !self.expected_text_markers.is_empty() {
            for (idx, marker) in self.expected_text_markers.iter().enumerate() {
                let page_num = (idx + 1) as u32;
                if page_num <= pages.len() as u32 {
                    let text = doc.extract_text(&[page_num]).unwrap_or_default();
                    if !text.contains(marker) {
                        return Err(EngineError::ValidationFailed {
                            message: format!(
                                "page {page_num} missing expected text marker '{marker}'"
                            ),
                        });
                    }
                }
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check whether a path represents a PDF by extension or bounded content sniffing.
fn is_pdf_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && ext.eq_ignore_ascii_case("pdf")
    {
        return true;
    }

    if let Ok(mut f) = File::open(path) {
        let mut buf = [0u8; 1024];
        if let Ok(n) = f.read(&mut buf) {
            return buf[..n].windows(5).any(|w| w == b"%PDF-");
        }
    }

    false
}

/// Check whether a path represents an image by extension.
fn is_image_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        matches!(
            ext_lower.as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "bmp"
                | "tiff"
                | "tif"
                | "avif"
                | "heic"
                | "heif"
                | "svg"
        )
    } else {
        false
    }
}
/// Map target ConvertFormat to file extension.
fn format_to_extension(fmt: ConvertFormat) -> &'static str {
    match fmt {
        ConvertFormat::Png => "png",
        ConvertFormat::Jpeg => "jpg",
        ConvertFormat::WebP => "webp",
        ConvertFormat::Heic => "heic",
        ConvertFormat::Avif => "avif",
        ConvertFormat::Tiff => "tiff",
        ConvertFormat::Bmp => "bmp",
        ConvertFormat::Mp4 => "mp4",
        ConvertFormat::Mov => "mov",
        ConvertFormat::Mkv => "mkv",
        ConvertFormat::Webm => "webm",
        ConvertFormat::Avi => "avi",
        ConvertFormat::Wmv => "wmv",
        ConvertFormat::Mp3 => "mp3",
        ConvertFormat::Flac => "flac",
        ConvertFormat::Ogg => "ogg",
        ConvertFormat::Wav => "wav",
        ConvertFormat::Opus => "opus",
        ConvertFormat::Aac => "m4a",
        ConvertFormat::Aiff => "aiff",
        ConvertFormat::Wma => "wma",
        ConvertFormat::Gif => "gif",
        ConvertFormat::Pdf => "pdf",
        ConvertFormat::Docx => "docx",
        ConvertFormat::Pages => "pages",
        ConvertFormat::Pptx => "pptx",
        ConvertFormat::Xlsx => "xlsx",
        ConvertFormat::Epub => "epub",
        ConvertFormat::Txt => "txt",
        ConvertFormat::Md => "md",
        ConvertFormat::Html => "html",
        ConvertFormat::Ods => "ods",
        ConvertFormat::Csv => "csv",
        ConvertFormat::Tsv => "tsv",
        ConvertFormat::Srt => "srt",
        ConvertFormat::Vtt => "vtt",
        ConvertFormat::Zip => "zip",
        ConvertFormat::Tar => "tar",
        ConvertFormat::TarGz => "tar.gz",
    }
}

/// Validate input PDF file existence, header magic bytes, and absence of encryption.
///
/// Fails with `JobError::EngineFailed` indicating password required for encrypted inputs,
/// or `JobError::InvalidRequest` for malformed/corrupted PDFs.
pub fn parse_pdf_bounded(path: &Path, password: Option<&str>) -> Result<Document, JobError> {
    open_pdf_isolated(path, password).map_err(|error| pdf_open_job_error(path, error))
}

fn pdf_open_job_error(path: &Path, error: PdfOpenError) -> JobError {
    match error {
        PdfOpenError::PasswordRequired => JobError::EngineFailed {
            message: format!("password required: encrypted document: {}", path.display()),
        },
        PdfOpenError::IncorrectPassword => JobError::InvalidRequest {
            message: format!(
                "incorrect password for encrypted document: {}",
                path.display()
            ),
        },
        PdfOpenError::Failed(error) => error,
    }
}

/// Typed outcome of opening a PDF through the isolated parser worker.
#[derive(Debug)]
pub(crate) enum PdfOpenError {
    /// The document is encrypted and no password was supplied.
    PasswordRequired,
    /// A password was supplied but authentication failed.
    IncorrectPassword,
    /// Malformed input, limits exceeded, or worker failure.
    Failed(JobError),
}

/// Worker exit codes. Anything else non-zero is a generic failure.
const PDF_WORKER_EXIT_PASSWORD_REQUIRED: i32 = 2;
const PDF_WORKER_EXIT_INCORRECT_PASSWORD: i32 = 3;
const PDF_WORKER_EXIT_SIGNED: i32 = 4;

enum PdfWorkerAction {
    Normalize,
    CompressionProbe { lossy: bool },
    Preserve(u8),
    VerifyPreserved(blake3::Hash),
}

impl PdfWorkerAction {
    fn configure(self, cmd: &mut std::process::Command) {
        match self {
            Self::Normalize => {}
            Self::CompressionProbe { lossy } => {
                cmd.env(
                    "ENTROPY_PDF_COMPRESSION_PROBE",
                    if lossy { "lossy" } else { "lossless" },
                );
            }
            Self::Preserve(quality) => {
                cmd.env("ENTROPY_PDF_COMPRESSION_QUALITY", quality.to_string());
            }
            Self::VerifyPreserved(expected) => {
                cmd.env("ENTROPY_PDF_EXPECTED_STRUCTURE", expected.to_hex().as_str());
            }
        }
    }
}

struct CompressionProbe {
    pages: usize,
    structure: Option<blake3::Hash>,
}

fn compression_probe(
    path: &Path,
    lossy: bool,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<CompressionProbe, JobError> {
    let temp = tempfile::tempdir().map_err(|error| JobError::EngineFailed {
        message: format!("failed to create PDF preflight directory: {error}"),
    })?;
    let report = temp.path().join("compression-probe");
    invoke_pdf_worker(
        path,
        None,
        Some(&report),
        PdfWorkerAction::CompressionProbe { lossy },
        Some(cancellation),
    )
    .map_err(|error| pdf_open_job_error(path, error))?;
    let read = || -> Option<CompressionProbe> {
        let mut text = String::new();
        File::open(&report)
            .ok()?
            .take(100)
            .read_to_string(&mut text)
            .ok()?;
        let mut fields = text.split_whitespace();
        let pages = fields.next()?.parse().ok()?;
        let structure = fields.next().map(blake3::Hash::from_hex).transpose().ok()?;
        Some(CompressionProbe { pages, structure })
    };
    read().ok_or_else(|| JobError::EngineFailed {
        message: "failed to read PDF compression preflight result".into(),
    })
}

/// Parse a PDF in the resource-limited worker subprocess and reopen its
/// normalized output, classifying password outcomes by worker exit code.
pub(crate) fn open_pdf_isolated(
    path: &Path,
    password: Option<&str>,
) -> Result<Document, PdfOpenError> {
    let temp_dir = tempfile::TempDir::new().map_err(|e| {
        PdfOpenError::Failed(JobError::EngineFailed {
            message: format!("failed to create temp dir for PDF worker: {e}"),
        })
    })?;
    let output_path = temp_dir.path().join("normalized.pdf");
    invoke_pdf_worker(
        path,
        password,
        Some(&output_path),
        PdfWorkerAction::Normalize,
        None,
    )?;
    let doc = Document::load(&output_path).map_err(|e| {
        PdfOpenError::Failed(JobError::InvalidRequest {
            message: format!("failed to load normalized PDF {}: {e}", path.display()),
        })
    })?;
    if doc.is_encrypted() {
        return Err(PdfOpenError::PasswordRequired);
    }
    Ok(doc)
}

fn invoke_pdf_worker(
    path: &Path,
    password: Option<&str>,
    output_path: Option<&Path>,
    action: PdfWorkerAction,
    cancellation: Option<&tokio_util::sync::CancellationToken>,
) -> Result<(), PdfOpenError> {
    let fail = PdfOpenError::Failed;
    if password.is_some_and(|password| password.len() > 1024) {
        return Err(fail(JobError::InvalidRequest {
            message: "PDF password exceeds 1024 bytes".into(),
        }));
    }
    if !path.exists() {
        return Err(fail(JobError::InputNotFound {
            path: path.to_path_buf(),
        }));
    }
    let encoded_bytes = fs::metadata(path)
        .map_err(|error| {
            fail(JobError::EngineFailed {
                message: format!("failed to inspect PDF {}: {error}", path.display()),
            })
        })?
        .len();
    if encoded_bytes > MAX_PDF_INPUT_BYTES {
        return Err(fail(JobError::InvalidRequest {
            message: format!(
                "PDF exceeds the {} MiB isolated-parser safety limit",
                MAX_PDF_INPUT_BYTES / (1024 * 1024)
            ),
        }));
    }

    let cancelled = || cancellation.is_some_and(|token| token.is_cancelled());
    if cancelled() {
        return Err(fail(JobError::Cancelled));
    }
    let exe = std::env::current_exe().map_err(|e| {
        fail(JobError::EngineFailed {
            message: format!("failed to get current executable for PDF worker: {e}"),
        })
    })?;

    let mut cmd = std::process::Command::new(exe);
    // In test hosts this selects the real worker entrypoint, never the complete
    // harness. The production entrypoint handles worker mode before CLI parsing.
    cmd.args([
        "--exact",
        "entropy_pdf_worker_entry",
        "--ignored",
        "--nocapture",
    ]);
    cmd.env_clear();
    cmd.env("ENTROPY_PDF_WORKER", "1");
    cmd.env("ENTROPY_PDF_INPUT", path);
    if let Some(output_path) = output_path {
        cmd.env("ENTROPY_PDF_OUTPUT", output_path);
    }
    action.configure(&mut cmd);
    cmd.env("LC_ALL", "C.UTF-8");
    cmd.env("LANG", "C.UTF-8");
    cmd.env("RAYON_NUM_THREADS", "1");

    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::piped());

    let (mut child, guard) = crate::process::spawn_pdf_worker(&mut cmd).map_err(|e| {
        fail(JobError::EngineFailed {
            message: format!("failed to start contained PDF worker process: {e}"),
        })
    })?;
    let mut stderr = child.stderr.take().expect("piped worker stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut captured = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let retain = count.min(8192 - captured.len());
                    captured.extend_from_slice(&buffer[..retain]);
                }
            }
        }
        captured
    });
    let result = (|| -> Result<std::process::ExitStatus, std::io::Error> {
        if let Some(mut stdin) = child.stdin.take()
            && let Some(password) = password
        {
            stdin.write_all(password.as_bytes())?;
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(35);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if cancelled() {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "PDF parser exceeded its 35-second wall-clock limit",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })();
    // Kill the complete private process group before joining its pipe reader.
    // Reap the leader on every path, including timeout and stdin/write errors.
    drop(guard);
    let _ = child.kill();
    let _ = child.wait();
    let stderr = stderr_reader.join().unwrap_or_default();
    if cancelled() {
        return Err(fail(JobError::Cancelled));
    }
    let status = result.map_err(|error| {
        fail(JobError::EngineFailed {
            message: format!("isolated PDF parser failed: {error}"),
        })
    })?;
    if !status.success() {
        match status.code() {
            Some(PDF_WORKER_EXIT_PASSWORD_REQUIRED) => return Err(PdfOpenError::PasswordRequired),
            Some(PDF_WORKER_EXIT_INCORRECT_PASSWORD) => {
                return Err(PdfOpenError::IncorrectPassword);
            }
            Some(PDF_WORKER_EXIT_SIGNED) => return Err(fail(JobError::SignedPdf)),
            _ => {}
        }
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(fail(JobError::InvalidRequest {
            message: format!(
                "malformed PDF or worker error in {}: {stderr}",
                path.display()
            ),
        }));
    }

    Ok(())
}

fn validate_and_load_pdf(path: &Path) -> Result<Document, JobError> {
    parse_pdf_bounded(path, None)
}

/// Walk up `/Parent` links to locate an inheritable page attribute (e.g. MediaBox, Resources, Rotate).
fn find_inherited_attribute(
    doc: &Document,
    page_id: ObjectId,
    key: &[u8],
) -> Result<Object, lopdf::Error> {
    let mut current_id = page_id;
    for _ in 0..32 {
        let dict = doc.get_dictionary(current_id)?;
        if let Ok(obj) = dict.get(key) {
            return Ok(obj.clone());
        }
        if let Ok(parent) = dict.get(b"Parent").and_then(Object::as_reference) {
            current_id = parent;
        } else {
            break;
        }
    }
    Err(lopdf::Error::DictKey(
        String::from_utf8_lossy(key).into_owned(),
    ))
}

/// Check if two paths refer to the exact same file on disk.
fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Create an output transaction enforcing early collision detection and source != destination protection.
fn create_output_transaction(
    dest: &Path,
    input: &Path,
    collision: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    if dest.exists() || paths_refer_to_same_file(dest, input) {
        match collision {
            CollisionPolicy::Fail | CollisionPolicy::Skip => {
                return Err(JobError::OutputCollision {
                    path: dest.to_path_buf(),
                });
            }
            CollisionPolicy::AutoRename => {}
        }
    }

    let is_same = paths_refer_to_same_file(dest, input);
    if is_same && collision == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, CollisionPolicy::AutoRename).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, input, collision).map_err(JobError::from)
    }
}

/// Per-document inspection data published as the Inspect JSON report.
#[derive(Debug, serde::Serialize)]
struct PdfInspectReport {
    path: PathBuf,
    pdf_version: String,
    page_count: usize,
    pages: Vec<PdfInspectPage>,
}

#[derive(Debug, serde::Serialize)]
struct PdfInspectPage {
    number: u32,
    /// MediaBox width/height in PDF points, before `/Rotate`.
    width_pt: Option<f32>,
    height_pt: Option<f32>,
    rotation: i64,
}

impl PdfInspectReport {
    fn from_document(path: &Path, doc: &Document) -> Self {
        let pages = doc
            .get_pages()
            .into_iter()
            .map(|(number, page_id)| {
                let size = find_inherited_attribute(doc, page_id, b"MediaBox")
                    .ok()
                    .and_then(|object| {
                        let values = object.as_array().ok()?;
                        let coordinates: Vec<f32> = values
                            .iter()
                            .map(|value| value.as_float().ok())
                            .collect::<Option<_>>()?;
                        let [x0, y0, x1, y1] = coordinates.as_slice() else {
                            return None;
                        };
                        Some(((x1 - x0).abs(), (y1 - y0).abs()))
                    });
                let rotation = find_inherited_attribute(doc, page_id, b"Rotate")
                    .ok()
                    .and_then(|object| object.as_i64().ok())
                    .unwrap_or(0);
                PdfInspectPage {
                    number,
                    width_pt: size.map(|(width, _)| width),
                    height_pt: size.map(|(_, height)| height),
                    rotation,
                }
            })
            .collect::<Vec<_>>();
        Self {
            path: path.to_path_buf(),
            pdf_version: doc.version.clone(),
            page_count: pages.len(),
            pages,
        }
    }
}

/// Publish one JSON inspection report for the whole request.
pub(crate) fn publish_inspect_report<T: serde::Serialize + ?Sized>(
    request: &JobRequest,
    report: &T,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<PathBuf, JobError> {
    let directory = match &request.output.location {
        OutputLocation::Directory(directory) => directory.clone(),
        OutputLocation::SameDirectory => request
            .inputs
            .first()
            .and_then(|input| input.parent())
            .ok_or_else(|| JobError::InvalidRequest {
                message: "inspection input has no parent directory".into(),
            })?
            .to_path_buf(),
    };
    let destination = directory.join(format!("entropy-inspect-{}.json", request.id));
    OutputTransaction::new(destination, request.output.collision)
        .and_then(|mut transaction| transaction.commit_json_report(report, cancellation))
        .map_err(JobError::from)
}

/// Resolve destination path from `OutputSpec`, avoiding `source == destination` collisions.
fn resolve_output_path(
    input: &Path,
    output_spec: &OutputSpec,
    target_ext: Option<&str>,
    custom_stem: Option<&str>,
) -> Result<PathBuf, JobError> {
    let dir = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        OutputLocation::Directory(dir) => {
            if !dir.is_absolute() {
                return Err(JobError::InvalidRequest {
                    message: format!("output directory must be absolute: {}", dir.display()),
                });
            }
            dir.clone()
        }
    };

    let orig_stem = match custom_stem {
        Some(s) => s.to_string(),
        None => input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output")
            .to_string(),
    };

    let new_stem = format!(
        "{}{}{}",
        output_spec.naming.prefix, orig_stem, output_spec.naming.suffix
    );

    let ext = if output_spec.naming.use_new_extension {
        target_ext
            .or_else(|| input.extension().and_then(|s| s.to_str()))
            .unwrap_or("pdf")
    } else {
        input
            .extension()
            .and_then(|s| s.to_str())
            .or(target_ext)
            .unwrap_or("pdf")
    };

    let file_name = format!("{new_stem}.{ext}");
    let candidate = dir.join(&file_name);

    // If destination path exists or refers to input and CollisionPolicy is AutoRename, resolve next suffix early
    if output_spec.collision == CollisionPolicy::AutoRename
        && (candidate.exists() || paths_refer_to_same_file(&candidate, input))
    {
        for i in 1..=10000 {
            let next_name = format!("{new_stem} ({i}).{ext}");
            let next_path = dir.join(next_name);
            if !next_path.exists() && !paths_refer_to_same_file(&next_path, input) {
                return Ok(next_path);
            }
        }
    }

    Ok(candidate)
}

/// Copy selected page graphs, sharing indirect resources once per source.
///
/// Page-tree ancestors and references to unselected pages are deliberately not
/// imported: annotations and destinations must not pull private pages into an
/// otherwise public extraction.
pub(crate) fn selected_page_document(
    selections: &[(&Document, u32, Option<i64>)],
) -> Result<Document, JobError> {
    let mut output = Document::with_version("1.5");
    let pages_id = output.new_object_id();
    let mut maps: HashMap<usize, HashMap<ObjectId, ObjectId>> = HashMap::new();
    let mut selected: HashMap<usize, HashSet<ObjectId>> = HashMap::new();
    let mut page_copies = Vec::with_capacity(selections.len());
    for &(source, number, rotation) in selections {
        let source_key = std::ptr::from_ref(source) as usize;
        let source_pages = source.get_pages();
        let id = *source_pages
            .get(&number)
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!(
                    "page index {number} out of bounds for {} pages",
                    source_pages.len()
                ),
            })?;
        let target = output.new_object_id();
        maps.entry(source_key)
            .or_default()
            .entry(id)
            .or_insert(target);
        selected.entry(source_key).or_default().insert(id);
        page_copies.push((source, source_key, id, target, rotation));
    }
    let mut kids = Vec::with_capacity(page_copies.len());
    for (source, key, id, target, rotation) in page_copies {
        let mut page = source
            .get_dictionary(id)
            .map_err(pdf_structure_error)?
            .clone();
        for attribute in [b"MediaBox".as_slice(), b"CropBox", b"Resources", b"Rotate"] {
            if !page.has(attribute)
                && let Ok(value) = find_inherited_attribute(source, id, attribute)
            {
                page.set(attribute, value);
            }
        }
        page.remove(b"Parent");
        let map_ref = maps.get_mut(&key).ok_or_else(|| JobError::InvalidRequest {
            message: format!("missing map for key {key}"),
        })?;
        let selected_ref = selected.get(&key).ok_or_else(|| JobError::InvalidRequest {
            message: format!("missing selected set for key {key}"),
        })?;
        let mut page = copy_page_object(
            source,
            &mut output,
            map_ref,
            selected_ref,
            &Object::Dictionary(page),
            0,
        )?
        .as_dict()
        .map_err(pdf_structure_error)?
        .clone();
        page.set("Parent", pages_id);
        if let Some(rotation) = rotation {
            page.set("Rotate", rotation.rem_euclid(360));
        }
        output.objects.insert(target, Object::Dictionary(page));
        kids.push(Object::Reference(target));
    }
    output.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
        }),
    );
    let catalog = output.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    output.trailer.set("Root", catalog);
    Ok(output)
}

fn pdf_structure_error(error: lopdf::Error) -> JobError {
    JobError::InvalidRequest {
        message: format!("invalid PDF page graph: {error}"),
    }
}

fn copy_page_object(
    source: &Document,
    output: &mut Document,
    remap: &mut HashMap<ObjectId, ObjectId>,
    selected: &HashSet<ObjectId>,
    object: &Object,
    depth: usize,
) -> Result<Object, JobError> {
    if depth > 128 {
        return Err(JobError::InvalidRequest {
            message: "PDF page graph nesting limit exceeded".into(),
        });
    }
    Ok(match object {
        Object::Reference(id) => {
            if let Some(target) = remap.get(id) {
                Object::Reference(*target)
            } else {
                let value = source.get_object(*id).map_err(pdf_structure_error)?;
                let kind = value
                    .as_dict()
                    .ok()
                    .and_then(|d| d.get(b"Type").ok())
                    .and_then(|o| o.as_name().ok());
                if matches!(kind, Some(b"Pages" | b"Catalog"))
                    || (kind == Some(b"Page") && !selected.contains(id))
                {
                    Object::Null
                } else {
                    let target = output.new_object_id();
                    remap.insert(*id, target);
                    let value =
                        copy_page_object(source, output, remap, selected, value, depth + 1)?;
                    output.objects.insert(target, value);
                    Object::Reference(target)
                }
            }
        }
        Object::Array(values) => Object::Array(
            values
                .iter()
                .map(|value| copy_page_object(source, output, remap, selected, value, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Object::Dictionary(dictionary) => {
            let mut copied = Dictionary::new();
            for (key, value) in dictionary {
                copied.set(
                    key.clone(),
                    copy_page_object(source, output, remap, selected, value, depth + 1)?,
                );
            }
            Object::Dictionary(copied)
        }
        Object::Stream(stream) => {
            let dictionary = copy_page_object(
                source,
                output,
                remap,
                selected,
                &Object::Dictionary(stream.dict.clone()),
                depth + 1,
            )?;
            let mut copied = stream.clone();
            copied.dict = dictionary.as_dict().map_err(pdf_structure_error)?.clone();
            Object::Stream(copied)
        }
        value => value.clone(),
    })
}

/// Structurally merge documents without importing unreachable private objects.
pub fn merge_documents(docs: &[Document]) -> Result<Document, JobError> {
    if docs.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no documents to merge".into(),
        });
    }
    let selections: Vec<_> = docs
        .iter()
        .flat_map(|doc| {
            doc.get_pages()
                .into_keys()
                .map(move |number| (doc, number, None))
        })
        .collect();
    selected_page_document(&selections)
}

/// Extract specific pages in exact requested order into a new document.
pub fn extract_pages_doc(doc: &Document, pages_to_extract: &[u32]) -> Result<Document, JobError> {
    if pages_to_extract.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no pages specified for extraction".to_string(),
        });
    }

    let selections: Vec<_> = pages_to_extract
        .iter()
        .map(|&number| (doc, number, None))
        .collect();
    selected_page_document(&selections)
}

/// Rotate all pages in the document by the specified angle.
pub fn rotate_doc(doc: &mut Document, angle: RotateAngle) -> Result<Vec<i64>, JobError> {
    let delta_degrees = match angle {
        RotateAngle::Cw90 => 90,
        RotateAngle::Rotate180 => 180,
        RotateAngle::Ccw90 => 270,
    };
    let mut rotations = Vec::new();
    for page_id in doc.get_pages().into_values() {
        let current = find_inherited_attribute(doc, page_id, b"Rotate")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let rotation = (current.rem_euclid(360) + delta_degrees) % 360;
        doc.get_dictionary_mut(page_id)
            .map_err(pdf_structure_error)?
            .set("Rotate", rotation);
        rotations.push(rotation);
    }
    Ok(rotations)
}

/// Encode a PDF text string: PDFDocEncoding-compatible ASCII as a literal,
/// anything else as UTF-16BE with a byte-order mark.
fn pdf_text(value: &str) -> lopdf::Object {
    let bytes = if value.is_ascii() {
        value.as_bytes().to_vec()
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        bytes.extend(value.encode_utf16().flat_map(u16::to_be_bytes));
        bytes
    };
    lopdf::Object::String(bytes, lopdf::StringFormat::Literal)
}

fn pdf_text_value(object: &lopdf::Object) -> Option<String> {
    let lopdf::Object::String(bytes, _) = object else {
        return None;
    };
    Some(if let [0xFE, 0xFF, rest @ ..] = bytes.as_slice() {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&b| char::from(b)).collect()
    })
}

type FieldAccess = fn(&entropy_core::jobs::MetadataFields) -> &Option<String>;

const PDF_INFO_KEYS: [(&[u8], FieldAccess); 3] = [
    (b"Title", |f| &f.title),
    (b"Author", |f| &f.author),
    (b"Subject", |f| &f.description),
];

/// Current Title/Author/Subject, for prefilling the editor.
pub fn read_pdf_metadata(path: &Path) -> entropy_core::jobs::MetadataFields {
    let mut fields = entropy_core::jobs::MetadataFields::default();
    let Ok(doc) = validate_and_load_pdf(path) else {
        return fields;
    };
    let info = doc.trailer.get(b"Info").ok().and_then(|o| match o {
        lopdf::Object::Reference(id) => doc.get_dictionary(*id).ok(),
        lopdf::Object::Dictionary(d) => Some(d),
        _ => None,
    });
    if let Some(info) = info {
        let get = |key: &[u8]| info.get(key).ok().and_then(pdf_text_value);
        fields.title = get(b"Title");
        fields.author = get(b"Author");
        fields.description = get(b"Subject");
    }
    fields
}

/// Set or clear Title/Author/Subject in the document information dictionary.
pub fn edit_metadata_doc(doc: &mut Document, fields: &entropy_core::jobs::MetadataFields) {
    let id = match doc.trailer.get(b"Info") {
        Ok(lopdf::Object::Reference(id)) => *id,
        _ => {
            let id = doc.add_object(lopdf::Dictionary::new());
            doc.trailer.set("Info", lopdf::Object::Reference(id));
            id
        }
    };
    if let Ok(info) = doc.get_dictionary_mut(id) {
        for (key, field) in PDF_INFO_KEYS {
            match field(fields) {
                Some(v) if v.is_empty() => {
                    info.remove(key);
                }
                Some(v) => info.set(key, pdf_text(v)),
                None => {}
            }
        }
    }
}

/// Strip document information dictionary and XMP metadata stream.
pub fn remove_metadata_doc(doc: &mut Document) -> Result<(), JobError> {
    doc.trailer.remove(b"Info");
    if let Ok(catalog) = doc.catalog_mut() {
        catalog.remove(b"Metadata");
        catalog.remove(b"PieceInfo");
    }
    let pages = doc.get_pages();
    for &page_id in pages.values() {
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.remove(b"PieceInfo");
            page_dict.remove(b"Metadata");
        }
    }
    doc.prune_objects();
    Ok(())
}

/// Convert multiple image files into a single multi-page PDF document.
pub fn images_to_pdf(
    image_paths: &[PathBuf],
    runner: Option<&ProcessRunner>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<Document, JobError> {
    if image_paths.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no images provided to convert to PDF".to_string(),
        });
    }

    let mut doc = Document::with_version("1.5");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    doc.max_id = 2;

    let mut page_refs = Vec::new();

    for img_path in image_paths {
        if !img_path.exists() {
            return Err(JobError::InputNotFound {
                path: img_path.clone(),
            });
        }
        let dynamic_img =
            crate::image_backend::load_image_with_limits(img_path, runner, cancellation)?;
        let (width, height) = dynamic_img.dimensions();
        let rgb_img = dynamic_img.to_rgb8();
        let raw_bytes = rgb_img.into_raw();

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&raw_bytes)
            .map_err(|e| JobError::EngineFailed {
                message: format!("flate encode failed: {e}"),
            })?;
        let compressed = encoder.finish().map_err(|e| JobError::EngineFailed {
            message: format!("flate finish failed: {e}"),
        })?;

        let stream_dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        };
        let image_stream = Stream::new(stream_dict, compressed);
        let img_xobject_id = doc.add_object(image_stream);

        let content_str = format!("q {width} 0 0 {height} 0 0 cm /Im1 Do Q\n");
        let content_stream = Stream::new(Dictionary::new(), content_str.into_bytes());
        let content_id = doc.add_object(content_stream);

        let res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! {
                "Im1" => img_xobject_id,
            },
        });

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), (width as i64).into(), (height as i64).into()],
            "Contents" => content_id,
            "Resources" => res_id,
        });

        page_refs.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_refs.clone(),
        "Count" => page_refs.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_dict = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    doc.objects
        .insert(catalog_id, Object::Dictionary(catalog_dict));
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
}

// ---------------------------------------------------------------------------
// PdfBackend
// ---------------------------------------------------------------------------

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

impl PdfBackend {
    async fn execute_merge(
        &self,
        request: &JobRequest,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if request.inputs.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no inputs provided for merge".to_string(),
            });
            return;
        }

        let mut docs = Vec::new();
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

            match validate_and_load_pdf(input) {
                Ok(doc) => docs.push(doc),
                Err(e) => {
                    errors.push(e);
                    return;
                }
            }
        }

        let expected_pages: usize = docs.iter().map(|d| d.get_pages().len()).sum();

        let mut merged_doc = match merge_documents(&docs) {
            Ok(d) => d,
            Err(e) => {
                errors.push(e);
                return;
            }
        };

        let dest = match resolve_output_path(
            &request.inputs[0],
            &request.output,
            Some("pdf"),
            Some("merged"),
        ) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                return;
            }
        };

        let is_any_input = request
            .inputs
            .iter()
            .any(|in_p| paths_refer_to_same_file(&dest, in_p));
        if dest.exists() || is_any_input {
            match request.output.collision {
                CollisionPolicy::Fail | CollisionPolicy::Skip => {
                    errors.push(JobError::OutputCollision { path: dest });
                    return;
                }
                CollisionPolicy::AutoRename => {}
            }
        }

        let mut tx = match if is_any_input
            && request.output.collision == CollisionPolicy::AutoRename
        {
            OutputTransaction::new(&dest, CollisionPolicy::AutoRename).map_err(JobError::from)
        } else {
            OutputTransaction::new_with_source(&dest, &request.inputs[0], request.output.collision)
                .map_err(JobError::from)
        } {
            Ok(tx) => tx,
            Err(e) => {
                errors.push(e);
                return;
            }
        };

        if let Err(e) = merged_doc.save(tx.staging_path()) {
            errors.push(JobError::EngineFailed {
                message: format!("failed to save merged PDF: {e}"),
            });
            return;
        }

        let validator = PdfOutputValidator::new().with_pages(expected_pages);
        match tx.commit(&validator) {
            Ok(published) => outputs.push(published),
            Err(e) => errors.push(e.into()),
        }
    }

    async fn execute_split(
        &self,
        request: &JobRequest,
        options: &SplitOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.ranges.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no page ranges specified for split".to_string(),
            });
            return;
        }

        for (input_idx, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }

            let doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let total_pages = doc.get_pages().len() as u32;
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("document");

            // Validate all ranges first
            for range in &options.ranges {
                if range.start == 0 || range.start > range.end || range.end > total_pages {
                    errors.push(JobError::InvalidRequest {
                        message: format!(
                            "invalid page range {}-{} for document with {} pages",
                            range.start, range.end, total_pages
                        ),
                    });
                    return;
                }
            }

            for (range_idx, range) in options.ranges.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let range_pages: Vec<u32> = (range.start..=range.end).collect();
                let expected_pages = range_pages.len();

                let mut split_doc = match extract_pages_doc(&doc, &range_pages) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                // `<original>_split_part_<n>.pdf`
                let dest = match resolve_output_path(input, &request.output, Some("pdf"), None) {
                    Ok(p) => {
                        let base = p
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(stem)
                            .to_owned();
                        p.with_file_name(format!("{base}_part_{}.pdf", range_idx + 1))
                    }
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(tx) => tx,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                if let Err(e) = split_doc.save(tx.staging_path()) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed to save split PDF: {e}"),
                    });
                    continue;
                }

                let validator = PdfOutputValidator::new().with_pages(expected_pages);
                match tx.commit(&validator) {
                    Ok(published) => outputs.push(published),
                    Err(e) => errors.push(e.into()),
                }

                context.send_progress(JobProgress {
                    completed_items: input_idx as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((input_idx as f64)
                        + ((range_idx + 1) as f64 / options.ranges.len() as f64))
                        / (request.inputs.len() as f64),
                    current_item: dest.file_name().map(|n| n.to_string_lossy().into_owned()),
                });
            }
        }
    }

    async fn execute_extract_pages(
        &self,
        request: &JobRequest,
        options: &ExtractPagesOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.pages.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no pages specified for extraction".to_string(),
            });
            return;
        }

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

            let doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let total_pages = doc.get_pages().len() as u32;
            for &p in &options.pages {
                if p == 0 || p > total_pages {
                    errors.push(JobError::InvalidRequest {
                        message: format!(
                            "page index {p} out of bounds for document with {total_pages} pages"
                        ),
                    });
                    return;
                }
            }

            let mut extracted_doc = match extract_pages_doc(&doc, &options.pages) {
                Ok(d) => d,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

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

            if let Err(e) = extracted_doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save extracted PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new().with_pages(options.pages.len());
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    async fn execute_rotate(
        &self,
        request: &JobRequest,
        options: &RotateOptions,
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

            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let expected_pages = doc.get_pages().len();
            let new_rotation = match rotate_doc(&mut doc, options.angle) {
                Ok(rot) => rot,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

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

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save rotated PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new()
                .with_pages(expected_pages)
                .with_rotations(new_rotation);

            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    async fn execute_remove_metadata(
        &self,
        request: &JobRequest,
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

            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let expected_pages = doc.get_pages().len();
            if let Err(e) = remove_metadata_doc(&mut doc) {
                errors.push(e);
                continue;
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

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save sanitized PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new()
                .with_pages(expected_pages)
                .with_info_absent(true);

            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    async fn execute_edit_metadata(
        &self,
        request: &JobRequest,
        fields: &entropy_core::jobs::MetadataFields,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        for input in &request.inputs {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }
            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            let expected_pages = doc.get_pages().len();
            edit_metadata_doc(&mut doc, fields);
            let result = resolve_output_path(input, &request.output, Some("pdf"), None)
                .and_then(|dest| create_output_transaction(&dest, input, request.output.collision))
                .and_then(|mut tx| {
                    doc.save(tx.staging_path())
                        .map_err(|e| JobError::EngineFailed {
                            message: format!("failed to save PDF: {e}"),
                        })?;
                    tx.commit(&PdfOutputValidator::new().with_pages(expected_pages))
                        .map_err(JobError::from)
                });
            match result {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e),
            }
        }
    }

    async fn execute_inspect(
        &self,
        request: &JobRequest,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        let total = request.inputs.len() as u64;
        let mut reports = Vec::with_capacity(request.inputs.len());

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

            match validate_and_load_pdf(input) {
                Ok(doc) => reports.push(PdfInspectReport::from_document(input, &doc)),
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            return;
        }
        match publish_inspect_report(request, &reports, &context.cancellation) {
            Ok(path) => outputs.push(path),
            Err(error) => errors.push(error),
        }
    }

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

    async fn execute_compress(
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

    async fn execute_organize(
        &self,
        request: &JobRequest,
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

            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let expected_pages = doc.get_pages().len();
            doc.prune_objects();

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

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save organized PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new().with_pages(expected_pages);
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }

            context.send_progress(JobProgress {
                completed_items: (idx + 1) as u64,
                total_items: total,
                fraction: ((idx + 1) as f64) / (total as f64),
                current_item: None,
            });
        }
    }

    async fn execute_convert(
        &self,
        request: &JobRequest,
        options: &ConvertOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.format == ConvertFormat::Pdf {
            // Images to PDF conversion
            let mut doc = match images_to_pdf(
                &request.inputs,
                self.runner.as_deref(),
                &context.cancellation,
            ) {
                Ok(d) => d,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            let dest = match resolve_output_path(
                &request.inputs[0],
                &request.output,
                Some("pdf"),
                Some("converted"),
            ) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            let is_any_input = request
                .inputs
                .iter()
                .any(|in_p| paths_refer_to_same_file(&dest, in_p));
            if dest.exists() || is_any_input {
                match request.output.collision {
                    CollisionPolicy::Fail | CollisionPolicy::Skip => {
                        errors.push(JobError::OutputCollision { path: dest });
                        return;
                    }
                    CollisionPolicy::AutoRename => {}
                }
            }

            let mut tx = match if is_any_input
                && request.output.collision == CollisionPolicy::AutoRename
            {
                OutputTransaction::new(&dest, CollisionPolicy::AutoRename).map_err(JobError::from)
            } else {
                OutputTransaction::new_with_source(
                    &dest,
                    &request.inputs[0],
                    request.output.collision,
                )
                .map_err(JobError::from)
            } {
                Ok(tx) => tx,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save converted PDF: {e}"),
                });
                return;
            }

            let validator = PdfOutputValidator::new().with_pages(request.inputs.len());
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        } else if options.format.is_image() {
            // PDF render to images via Ghostscript
            let has_gs = self
                .runner
                .as_ref()
                .map(|r| r.bundle().path(EngineKind::Ghostscript).is_ok())
                .unwrap_or(false);

            if !has_gs {
                errors.push(JobError::EngineNotAvailable {
                    operation: OperationId::Convert,
                });
                return;
            }

            let runner = self.runner.as_ref().unwrap();
            let target_ext = format_to_extension(options.format);
            let gs_device = match options.format {
                ConvertFormat::Png => "png16m",
                ConvertFormat::Jpeg => "jpeg",
                _ => "png16m",
            };

            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let dest = match resolve_output_path(input, &request.output, Some(target_ext), None)
                {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let parent_dir = dest.parent().unwrap_or(Path::new("."));
                let stage_dir = match tempfile::Builder::new()
                    .prefix(".entropy-render-")
                    .tempdir_in(parent_dir)
                {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(JobError::EngineFailed {
                            message: format!("failed creating staging directory: {e}"),
                        });
                        continue;
                    }
                };

                let pattern = stage_dir.path().join(format!("page-%03d.{target_ext}"));
                let out_arg = format!("-sOutputFile={}", pattern.display());
                let spec = ProcessSpec::new(
                    EngineKind::Ghostscript,
                    vec![
                        OsString::from(format!("-sDEVICE={gs_device}")),
                        OsString::from("-r300"), // High-resolution 300 DPI print quality
                        OsString::from("-dNOPAUSE"),
                        OsString::from("-dQUIET"),
                        OsString::from("-dBATCH"),
                        OsString::from(out_arg),
                        input.as_os_str().to_os_string(),
                    ],
                );

                match runner.run(spec, context.cancellation.clone(), None).await {
                    Ok(output) => {
                        if !output.success() {
                            errors.push(JobError::EngineFailed {
                                message: format!(
                                    "ghostscript render failed: {}",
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

                // Find all rendered page images in stage_dir
                let mut rendered_pages: Vec<PathBuf> = match fs::read_dir(stage_dir.path()) {
                    Ok(entries) => entries
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| p.is_file())
                        .collect(),
                    Err(e) => {
                        errors.push(JobError::EngineFailed {
                            message: format!("failed to read rendered page outputs: {e}"),
                        });
                        continue;
                    }
                };
                rendered_pages.sort();

                if rendered_pages.is_empty() {
                    errors.push(JobError::EngineFailed {
                        message: format!(
                            "ghostscript produced no output images for {}",
                            input.display()
                        ),
                    });
                    continue;
                }

                if rendered_pages.len() == 1 {
                    let mut tx =
                        match create_output_transaction(&dest, input, request.output.collision) {
                            Ok(tx) => tx,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };
                    if fs::rename(&rendered_pages[0], tx.staging_path()).is_err() {
                        let _ = fs::copy(&rendered_pages[0], tx.staging_path());
                    }
                    match tx.commit(&crate::output::NonEmptyValidator) {
                        Ok(published) => outputs.push(published),
                        Err(e) => errors.push(e.into()),
                    }
                } else {
                    let base_stem = dest
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("document");

                    for (p_idx, page_file) in rendered_pages.iter().enumerate() {
                        let page_dest = parent_dir.join(format!(
                            "{}_page_{}.{}",
                            base_stem,
                            p_idx + 1,
                            target_ext
                        ));
                        let mut tx = match create_output_transaction(
                            &page_dest,
                            input,
                            request.output.collision,
                        ) {
                            Ok(tx) => tx,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };
                        if fs::rename(page_file, tx.staging_path()).is_err() {
                            let _ = fs::copy(page_file, tx.staging_path());
                        }
                        match tx.commit(&crate::output::NonEmptyValidator) {
                            Ok(published) => outputs.push(published),
                            Err(e) => errors.push(e.into()),
                        }
                    }
                }

                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else if matches!(options.format, ConvertFormat::Pptx | ConvertFormat::Docx) {
            let Some(runner) = self.runner.as_ref() else {
                errors.push(JobError::EngineNotAvailable {
                    operation: OperationId::Convert,
                });
                return;
            };
            let format = match options.format {
                ConvertFormat::Pptx => crate::office::PdfOfficeFormat::Pptx,
                ConvertFormat::Docx => crate::office::PdfOfficeFormat::Docx,
                _ => return,
            };
            let renderer = crate::office::OfficeRenderer::new(runner.clone());
            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }
                let dest = match resolve_output_path(
                    input,
                    &request.output,
                    Some(format_to_extension(options.format)),
                    None,
                ) {
                    Ok(path) => path,
                    Err(error) => {
                        errors.push(error);
                        continue;
                    }
                };
                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(transaction) => transaction,
                    Err(error) => {
                        errors.push(error);
                        continue;
                    }
                };
                if let Err(error) = renderer
                    .export_pdf(
                        input,
                        tx.staging_path(),
                        format,
                        context.cancellation.clone(),
                    )
                    .await
                {
                    errors.push(error);
                    continue;
                }
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }
                // Native re-import and bounded PDF page-count validation have
                // already succeeded; publication remains no-replace.
                match tx
                    .commit_cancellable(&crate::output::NonEmptyValidator, &context.cancellation)
                {
                    Ok(published) => outputs.push(published),
                    Err(error) => errors.push(error.into()),
                }
                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else if options.format.is_document() {
            let target_ext = format_to_extension(options.format);
            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let dest = match resolve_output_path(input, &request.output, Some(target_ext), None)
                {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(tx) => tx,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let doc = match validate_and_load_pdf(input) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let pages = doc.get_pages();
                let mut page_texts = Vec::with_capacity(pages.len());
                let mut sorted_keys: Vec<_> = pages.keys().copied().collect();
                sorted_keys.sort();
                let mut extraction_failed = false;
                for page_num in sorted_keys {
                    match doc.extract_text(&[page_num]) {
                        Ok(text) => page_texts.push(text),
                        Err(error) => {
                            errors.push(JobError::EngineFailed {
                                message: format!(
                                    "PDF text extraction failed on page {page_num}: {error}"
                                ),
                            });
                            extraction_failed = true;
                            break;
                        }
                    }
                }
                if extraction_failed {
                    continue;
                }

                let stem = input
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document");

                let bytes = match options.format {
                    ConvertFormat::Txt => crate::document_export::export_pdf_to_txt(&page_texts),
                    ConvertFormat::Md => crate::document_export::export_pdf_to_md(&page_texts),
                    ConvertFormat::Html => {
                        crate::document_export::export_pdf_to_html(stem, &page_texts)
                    }
                    ConvertFormat::Xlsx => {
                        match crate::document_export::export_pdf_to_xlsx(&page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Ods | ConvertFormat::Csv | ConvertFormat::Tsv => {
                        match export_pdf_text_table(&page_texts, options.format) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                errors.push(error);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Epub => {
                        match crate::document_export::export_pdf_to_epub(stem, &page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Pages => {
                        match crate::document_export::export_pdf_to_pages(stem, &page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    _ => {
                        errors.push(JobError::UnsupportedOperation {
                            operation: OperationId::Convert,
                            path: input.clone(),
                        });
                        continue;
                    }
                };

                if let Err(e) = fs::write(tx.staging_path(), bytes) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed writing output file: {e}"),
                    });
                    continue;
                }

                match tx
                    .commit_cancellable(&crate::output::NonEmptyValidator, &context.cancellation)
                {
                    Ok(published) => outputs.push(published),
                    Err(e) => errors.push(e.into()),
                }

                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else {
            errors.push(JobError::UnsupportedOperation {
                operation: OperationId::Convert,
                path: request.inputs.first().cloned().unwrap_or_default(),
            });
        }
    }
}

fn export_pdf_text_table(pages: &[String], format: ConvertFormat) -> Result<Vec<u8>, JobError> {
    use crate::spreadsheet_backend::{CellValue, SpreadsheetData, WorksheetData};
    let mut cells = std::collections::BTreeMap::new();
    let mut row_count = 0_u32;
    let mut text_bytes = 0_usize;
    for (page_index, page) in pages.iter().enumerate() {
        if page_index > 0 {
            row_count = row_count
                .checked_add(1)
                .ok_or_else(|| JobError::InvalidRequest {
                    message: "PDF spreadsheet row count overflow".into(),
                })?;
        }
        for line in page.lines() {
            text_bytes =
                text_bytes
                    .checked_add(line.len())
                    .ok_or_else(|| JobError::InvalidRequest {
                        message: "PDF spreadsheet text size overflow".into(),
                    })?;
            if row_count >= 1_000_000 || text_bytes > 16 * 1024 * 1024 {
                return Err(JobError::InvalidRequest {
                    message: "PDF spreadsheet exceeds row or text limits".into(),
                });
            }
            cells.insert((row_count, 0), CellValue::String(line.to_owned()));
            row_count += 1;
        }
    }
    let data = SpreadsheetData {
        sheets: vec![WorksheetData {
            name: "PDF pages".into(),
            cells,
            row_count,
            column_count: 1,
        }],
    };
    match format {
        ConvertFormat::Ods => crate::spreadsheet_backend::export_to_ods(&data),
        ConvertFormat::Csv => crate::spreadsheet_backend::export_to_csv(&data),
        ConvertFormat::Tsv => crate::spreadsheet_backend::export_to_tsv(&data),
        _ => Err(JobError::InvalidRequest {
            message: "unsupported PDF spreadsheet destination".into(),
        }),
    }
}

/// Check if running as an isolated PDF processing worker via environment variable,
/// and execute the worker routine if so. Returns Some(exit_code) if handled, None otherwise.
pub fn run_pdf_worker_from_env() -> Option<i32> {
    let _worker_mode = std::env::var_os("ENTROPY_PDF_WORKER")?;
    let input_path = std::env::var_os("ENTROPY_PDF_INPUT")?;
    let output_path = std::env::var_os("ENTROPY_PDF_OUTPUT");

    let result = (|| -> Result<i32, Box<dyn std::error::Error>> {
        let path = std::path::Path::new(&input_path);
        let out = || {
            output_path
                .as_deref()
                .map(Path::new)
                .ok_or("missing PDF worker output path")
        };

        if !path.exists() {
            return Err("input not found".into());
        }
        let meta = fs::metadata(path)?;
        if meta.len() > MAX_PDF_INPUT_BYTES {
            return Err("PDF exceeds maximum input bytes".into());
        }

        let mut file = File::open(path)?;
        let mut head = [0u8; 1024];
        let bytes_read = file.read(&mut head)?;
        if !head[..bytes_read].windows(5).any(|w| w == b"%PDF-") {
            return Err("missing %PDF- header".into());
        }

        let mut password_buf = Vec::new();
        let _ = std::io::stdin().take(1024).read_to_end(&mut password_buf);
        let password = if password_buf.is_empty() {
            None
        } else {
            Some(password_buf)
        };

        let expected = std::env::var("ENTROPY_PDF_EXPECTED_STRUCTURE").ok();
        let load_options = lopdf::LoadOptions {
            strict: expected.is_some(),
            ..Default::default()
        };
        let mut doc = Document::load_with_options(path, load_options)?;
        if doc.is_encrypted() {
            let Some(pw) = &password else {
                return Ok(PDF_WORKER_EXIT_PASSWORD_REQUIRED);
            };
            let Ok(pw) = std::str::from_utf8(pw) else {
                return Ok(PDF_WORKER_EXIT_INCORRECT_PASSWORD);
            };
            match doc.authenticate_password(pw) {
                Ok(()) => {}
                Err(lopdf::Error::Decryption(
                    lopdf::encryption::DecryptionError::IncorrectPassword,
                )) => return Ok(PDF_WORKER_EXIT_INCORRECT_PASSWORD),
                Err(error) => return Err(error.into()),
            }
            // lopdf 0.47 defers parsing encrypted objects until a password is
            // supplied at load time; a plain `load` holds only the encryption
            // dictionary, so `decrypt` would yield an empty page graph.
            doc = Document::load_with_password(path, pw)?;
        }

        if doc.objects.len() > 500_000 {
            return Err("exceeded object count budget (decompression bomb protection)".into());
        }

        if let Some(expected) = expected {
            if Structure::read(&doc)?.fingerprint() != blake3::Hash::from_hex(&expected)? {
                return Err(
                    "compressed PDF changed pages, tags, form values, language, or outlines".into(),
                );
            }
            return Ok(0);
        }

        if let Ok(mode) = std::env::var("ENTROPY_PDF_COMPRESSION_PROBE") {
            let preserve = if mode == "lossy" {
                match pdf_compress::lossy_route(&doc)? {
                    LossyRoute::Signed => return Ok(PDF_WORKER_EXIT_SIGNED),
                    LossyRoute::Preserve => true,
                    LossyRoute::Ghostscript => false,
                }
            } else {
                if pdf_compress::is_signed(&doc)? {
                    return Ok(PDF_WORKER_EXIT_SIGNED);
                }
                false
            };
            let fingerprint = if preserve {
                Some(Structure::read(&doc)?.fingerprint())
            } else {
                None
            };
            let mut report = File::create(out()?)?;
            writeln!(report, "{}", doc.page_iter().count())?;
            if let Some(fingerprint) = fingerprint {
                writeln!(report, "{fingerprint}")?;
            }
            return Ok(0);
        }

        if let Ok(quality) = std::env::var("ENTROPY_PDF_COMPRESSION_QUALITY") {
            // A separate preflight runs before staging; check again before
            // rewriting in case the file changed between worker invocations.
            if pdf_compress::is_signed(&doc)? {
                return Ok(PDF_WORKER_EXIT_SIGNED);
            }
            pdf_compress::recompress(&mut doc, quality.parse()?);
            // The modern writer packs dictionaries into compressed object
            // streams. Keep existing stream dictionaries/encodings intact.
            doc.objects.retain(|_, object| {
                !matches!(object.type_name(), Ok(b"XRef" | b"ObjStm" | b"Linearized"))
            });
            let mut file = std::io::BufWriter::new(File::create(out()?)?);
            doc.save_modern(&mut file)?;
            file.flush()?;
            return Ok(0);
        }

        // lopdf has already expanded object streams. Do not serialize their
        // original compressed copies into the file reopened by the parent.
        doc.objects.retain(|_, object| {
            let dictionary = match object {
                Object::Dictionary(dictionary) => Some(&*dictionary),
                Object::Stream(stream) => Some(&stream.dict),
                _ => None,
            };
            !dictionary.is_some_and(|dictionary| {
                dictionary.get(b"Type").and_then(Object::as_name).ok() == Some(b"ObjStm")
            })
        });
        let mut aggregate_stream_bytes = 0u64;
        for object in doc.objects.values_mut() {
            if let Object::Stream(stream) = object {
                if stream.content.len() > 64 * 1024 * 1024 {
                    return Err("individual encoded stream exceeds 64 MiB limit".into());
                }
                if stream.dict.has(b"Filter") {
                    match stream.decompressed_content_with_limit(256 * 1024 * 1024) {
                        Ok(decoded) => {
                            if decoded.len() > 256 * 1024 * 1024 {
                                return Err("decompressed stream exceeds 256 MiB limit".into());
                            }
                            stream.content = decoded;
                            stream.dict.remove(b"Filter");
                            stream.dict.remove(b"DecodeParms");
                        }
                        Err(error) => {
                            // Opaque image codecs are decoded only by separately
                            // bounded renderers, never by the parent's lopdf load.
                            let opaque_image = stream.filters()?.iter().all(|filter| {
                                matches!(
                                    *filter,
                                    b"DCTDecode"
                                        | b"JPXDecode"
                                        | b"CCITTFaxDecode"
                                        | b"JBIG2Decode"
                                )
                            });
                            if !opaque_image {
                                return Err(error.into());
                            }
                        }
                    }
                }
                aggregate_stream_bytes = aggregate_stream_bytes
                    .checked_add(stream.content.len() as u64)
                    .ok_or("aggregate stream size overflow")?;
                if aggregate_stream_bytes > 512 * 1024 * 1024 {
                    return Err("aggregate decoded stream size exceeds 512 MiB limit".into());
                }
                stream.allows_compression = false;
            }
        }

        let mut out_file = File::create(out()?)?;
        doc.save_to(&mut out_file)?;
        Ok(0)
    })();

    match result {
        Ok(code) => Some(code),
        Err(e) => {
            eprintln!("PDF worker error: {e}");
            Some(1)
        }
    }
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{JobId, OutputNaming, PageRange};
    use lopdf::dictionary;
    use tempfile::tempdir;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    /// Helper to create a minimal valid PDF with distinct text markers and vector operations.
    fn create_test_pdf(markers: &[&str]) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let catalog_id = (1, 0);
        let pages_id = (2, 0);
        doc.max_id = 2;

        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! {
                "F1" => font_id,
            },
        });

        let mut page_refs = Vec::new();

        for marker in markers {
            // Include both vector rectangle path and text operator
            let content_str =
                format!("BT /F1 12 Tf 72 700 Td ({marker}) Tj ET 100 100 200 200 re S\n");
            let content_stream = Stream::new(Dictionary::new(), content_str.into_bytes());
            let content_id = doc.add_object(content_stream);

            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => resources_id,
            });

            page_refs.push(Object::Reference(page_id));
        }

        let pages_dict = dictionary! {
            "Type" => "Pages",
            "Kids" => page_refs.clone(),
            "Count" => page_refs.len() as i64,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

        let catalog_dict = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        };
        doc.objects
            .insert(catalog_id, Object::Dictionary(catalog_dict));
        doc.trailer.set("Root", catalog_id);

        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        buf
    }

    /// Helper to create an output spec pointing to `dir`.
    fn make_output_spec(dir: &Path, policy: CollisionPolicy) -> OutputSpec {
        let out_dir = dir.join("out");
        let _ = fs::create_dir_all(&out_dir);
        OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: policy,
            naming: OutputNaming::default(),
        }
    }

    /// Helper to create a dummy job context.
    fn make_context() -> (JobContext, mpsc::Receiver<JobProgress>) {
        let (tx, rx) = mpsc::channel(64);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    #[tokio::test]
    async fn test_merge_page_order_and_count() {
        let temp = tempdir().unwrap();
        let pdf1_path = temp.path().join("doc1.pdf");
        let pdf2_path = temp.path().join("doc2.pdf");

        fs::write(&pdf1_path, create_test_pdf(&["ALPHA_1", "ALPHA_2"])).unwrap();
        fs::write(&pdf2_path, create_test_pdf(&["BETA_1", "BETA_2", "BETA_3"])).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Merge,
            inputs: vec![pdf1_path.clone(), pdf2_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Merge,
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        assert!(res.errors.is_empty());

        let merged_file = &res.outputs[0];
        assert!(merged_file.exists());

        // Verify reopened file with PdfOutputValidator
        let validator = PdfOutputValidator::new()
            .with_pages(5)
            .with_text_markers(vec!["ALPHA_1", "ALPHA_2", "BETA_1", "BETA_2", "BETA_3"]);
        validator.validate(merged_file).unwrap();

        // Verify vector content was preserved without rasterization
        let doc = Document::load(merged_file).unwrap();
        let content_bytes = doc.get_page_content(doc.get_pages()[&1]);
        let content_str = String::from_utf8_lossy(&content_bytes);
        assert!(content_str.contains("100 100 200 200 re S"));

        // Verify originals remain untouched
        assert!(pdf1_path.exists());
        assert!(pdf2_path.exists());
    }

    #[tokio::test]
    async fn test_split_ranges_and_count() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(
            &pdf_path,
            create_test_pdf(&["PAGE_1", "PAGE_2", "PAGE_3", "PAGE_4"]),
        )
        .unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Split,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Split(SplitOptions {
                ranges: vec![
                    PageRange { start: 1, end: 2 },
                    PageRange { start: 3, end: 4 },
                ],
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 2);
        assert!(res.errors.is_empty());

        // Validate part 1
        PdfOutputValidator::new()
            .with_pages(2)
            .with_text_markers(vec!["PAGE_1", "PAGE_2"])
            .validate(&res.outputs[0])
            .unwrap();

        // Validate part 2
        PdfOutputValidator::new()
            .with_pages(2)
            .with_text_markers(vec!["PAGE_3", "PAGE_4"])
            .validate(&res.outputs[1])
            .unwrap();
    }

    #[tokio::test]
    async fn test_split_invalid_ranges_rejected() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(&pdf_path, create_test_pdf(&["P1", "P2"])).unwrap();

        let backend = PdfBackend::default();

        // 1. Zero start page
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Split,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Split(SplitOptions {
                ranges: vec![PageRange { start: 0, end: 1 }],
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));

        // 2. Start > end
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Split,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Split(SplitOptions {
                ranges: vec![PageRange { start: 2, end: 1 }],
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));

        // 3. Out of bounds end > total_pages
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Split,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Split(SplitOptions {
                ranges: vec![PageRange { start: 1, end: 5 }],
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
    }

    #[tokio::test]
    async fn test_extract_pages_order_and_count() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(&pdf_path, create_test_pdf(&["ALPHA", "BETA", "GAMMA"])).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        // Extract pages in reverse order: [3, 1]
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractPages,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![3, 1] }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);

        // Verify reopened output has 2 pages in exact [GAMMA, ALPHA] order
        PdfOutputValidator::new()
            .with_pages(2)
            .with_text_markers(vec!["GAMMA", "ALPHA"])
            .validate(&res.outputs[0])
            .unwrap();
    }

    #[tokio::test]
    async fn test_extract_pages_out_of_bounds_rejected() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(&pdf_path, create_test_pdf(&["P1", "P2"])).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractPages,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![1, 5] }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
    }

    #[tokio::test]
    async fn test_rotate_orientation_and_reopen() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(&pdf_path, create_test_pdf(&["ROTATE_ME"])).unwrap();

        let backend = PdfBackend::default();

        // Test Cw90
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        PdfOutputValidator::new()
            .with_pages(1)
            .with_rotation(90)
            .validate(&res.outputs[0])
            .unwrap();

        // Test Rotate180
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::AutoRename),
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Rotate180,
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        PdfOutputValidator::new()
            .with_pages(1)
            .with_rotation(180)
            .validate(&res.outputs[0])
            .unwrap();

        // Test Ccw90 (270 degrees)
        let (ctx, _rx) = make_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::AutoRename),
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Ccw90,
            }),
        };
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        PdfOutputValidator::new()
            .with_pages(1)
            .with_rotation(270)
            .validate(&res.outputs[0])
            .unwrap();
    }

    #[tokio::test]
    async fn test_remove_metadata_strips_info_and_metadata() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("with_meta.pdf");

        // Construct PDF with Info dictionary and Metadata stream
        let mut doc = Document::with_version("1.5");
        let catalog_id = (1, 0);
        let pages_id = (2, 0);
        doc.max_id = 2;

        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Secret Title"),
            "Author" => Object::string_literal("Author X"),
            "Subject" => Object::string_literal("Confidential Subject"),
        });

        let xmp_stream = Stream::new(
            Dictionary::new(),
            b"<x:xmpmeta>Confidential Metadata</x:xmpmeta>".to_vec(),
        );
        let xmp_id = doc.add_object(xmp_stream);

        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"10 10 m 20 20 l S".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });

        let pages_dict = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

        let catalog_dict = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Metadata" => xmp_id,
        };
        doc.objects
            .insert(catalog_id, Object::Dictionary(catalog_dict));
        doc.trailer.set("Info", info_id);
        doc.trailer.set("Root", catalog_id);

        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        fs::write(&pdf_path, buf).unwrap();

        // Verify metadata was present
        let loaded = Document::load(&pdf_path).unwrap();
        assert!(loaded.trailer.has(b"Info"));

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::RemoveMetadata,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::RemoveMetadata,
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);

        // Validate with PdfOutputValidator
        PdfOutputValidator::new()
            .with_pages(1)
            .with_info_absent(true)
            .validate(&res.outputs[0])
            .unwrap();

        // Also check directly on Document
        let cleaned = Document::load(&res.outputs[0]).unwrap();
        assert!(!cleaned.trailer.has(b"Info"));
        let catalog = cleaned.catalog().unwrap();
        assert!(!catalog.has(b"Metadata"));
    }

    #[tokio::test]
    async fn test_malformed_pdf_rejected() {
        let temp = tempdir().unwrap();
        let bad_pdf = temp.path().join("malformed.pdf");
        fs::write(&bad_pdf, b"THIS_IS_DEFINITELY_NOT_A_PDF_DOCUMENT").unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![bad_pdf],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Inspect,
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
    }

    #[tokio::test]
    async fn test_encrypted_pdf_rejected_with_password_required() {
        let temp = tempdir().unwrap();
        let enc_pdf = temp.path().join("encrypted.pdf");

        // Construct PDF with Encrypt dictionary in trailer
        let mut doc = Document::with_version("1.5");
        let catalog_id = (1, 0);
        let pages_id = (2, 0);
        doc.max_id = 2;

        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"10 10 m 20 20 l S".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });

        let pages_dict = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

        let catalog_dict = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        };
        doc.objects
            .insert(catalog_id, Object::Dictionary(catalog_dict));

        let encrypt_id = doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 2,
            "R" => 3,
            "O" => Object::String(b"dummy_owner_key".to_vec(), lopdf::StringFormat::Literal),
            "U" => Object::String(b"dummy_user_key".to_vec(), lopdf::StringFormat::Literal),
            "P" => -4,
        });

        doc.trailer.set("Root", catalog_id);
        doc.trailer.set("Encrypt", encrypt_id);

        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        fs::write(&enc_pdf, buf).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![enc_pdf],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Inspect,
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);

        // Must fail with password-required structured failure
        let err_str = res.errors[0].to_string().to_lowercase();
        assert!(err_str.contains("password required"));
        assert!(err_str.contains("encrypted"));
    }

    #[tokio::test]
    async fn test_images_to_pdf_conversion() {
        let temp = tempdir().unwrap();
        let img1_path = temp.path().join("img1.png");
        let img2_path = temp.path().join("img2.png");

        // Create two 16x16 PNG images
        let img1 = image::RgbImage::new(16, 16);
        let img2 = image::RgbImage::new(32, 24);
        img1.save(&img1_path).unwrap();
        img2.save(&img2_path).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![img1_path.clone(), img2_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);

        // Validate produced PDF has 2 pages
        PdfOutputValidator::new()
            .with_pages(2)
            .validate(&res.outputs[0])
            .unwrap();

        // Verify dimensions of both pages match images
        let doc = Document::load(&res.outputs[0]).unwrap();
        let pages = doc.get_pages();
        let p1_dict = doc.get_dictionary(pages[&1]).unwrap();
        let p1_mb = p1_dict.get(b"MediaBox").and_then(Object::as_array).unwrap();
        assert_eq!(p1_mb[2].as_i64().unwrap(), 16);
        assert_eq!(p1_mb[3].as_i64().unwrap(), 16);

        let p2_dict = doc.get_dictionary(pages[&2]).unwrap();
        let p2_mb = p2_dict.get(b"MediaBox").and_then(Object::as_array).unwrap();
        assert_eq!(p2_mb[2].as_i64().unwrap(), 32);
        assert_eq!(p2_mb[3].as_i64().unwrap(), 24);
    }
    #[tokio::test]
    async fn test_images_to_pdf_conversion_with_svg() {
        let temp = tempdir().unwrap();
        let svg_path = temp.path().join("drawing.svg");
        let svg_data = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
            <rect width="40" height="40" fill="#3157D5"/>
        </svg>"##;
        fs::write(&svg_path, svg_data).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![svg_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);

        PdfOutputValidator::new()
            .with_pages(1)
            .validate(&res.outputs[0])
            .unwrap();
    }

    fn compression_request(input: &Path, output: &Path, mode: CompressionMode) -> JobRequest {
        JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![input.to_path_buf()],
            output: make_output_spec(output, CollisionPolicy::Fail),
            options: OperationOptions::Compress(entropy_core::jobs::CompressOptions { mode }),
        }
    }

    #[tokio::test]
    async fn pdf_compression_refuses_nested_signed_fields_in_both_modes() {
        let temp = tempdir().unwrap();
        let input = temp.path().join("signed.pdf");
        let mut doc = Document::load_mem(&create_test_pdf(&["Original"])).unwrap();
        let signature = doc.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 40.into(), 60.into(), 10.into()],
            "Contents" => Object::string_literal("test signature"),
        });
        let signed = doc.add_object(dictionary! {
            "T" => Object::string_literal("Child"), "V" => signature,
        });
        let field = doc.add_object(dictionary! {
            "FT" => "Sig", "T" => Object::string_literal("Signatures"),
            "Kids" => vec![Object::Reference(signed)],
        });
        doc.get_dictionary_mut(signed).unwrap().set("Parent", field);
        doc.catalog_mut().unwrap().set(
            "AcroForm",
            dictionary! { "Fields" => vec![Object::Reference(field)] },
        );
        doc.save(&input).unwrap();
        let original = blake3::hash(&fs::read(&input).unwrap());
        for mode in [
            CompressionMode::Lossless,
            CompressionMode::Lossy { quality: 70 },
        ] {
            let (ctx, _rx) = make_context();
            let request = compression_request(&input, temp.path(), mode);
            let outcome = PdfBackend::without_runner().execute(request, ctx).await;
            assert_eq!(outcome.status, JobStatus::Failed);
            assert_eq!(outcome.errors, [JobError::SignedPdf]);
            assert!(outcome.outputs.is_empty());
            assert_eq!(fs::read_dir(temp.path().join("out")).unwrap().count(), 0);
            assert_eq!(blake3::hash(&fs::read(&input).unwrap()), original);
        }
    }

    #[test]
    fn plain_pdf_routes_to_ghostscript() {
        let doc = Document::load_mem(&create_test_pdf(&["Plain"])).unwrap();
        assert_eq!(
            pdf_compress::lossy_route(&doc).unwrap(),
            LossyRoute::Ghostscript
        );
    }

    #[tokio::test]
    async fn lossy_pdf_preserves_tags_forms_and_outline_and_downsamples_nested_images() {
        let temp = tempdir().unwrap();
        let input = temp.path().join("tagged.pdf");
        let mut doc = Document::load_mem(&create_test_pdf(&["Tagged"])).unwrap();
        let mut seed = 123u32;
        let mut deflate = ZlibEncoder::new(Vec::new(), Compression::fast());
        let mut pixels = vec![0; 900 * 600 * 3];
        for byte in &mut pixels {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *byte = seed as u8;
        }
        deflate.write_all(&pixels).unwrap();
        let mut alpha = Stream::new(
            dictionary! {
                "Subtype" => "Image", "Width" => 900, "Height" => 600,
                "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            pixels.into_iter().step_by(3).collect(),
        );
        alpha.compress().unwrap();
        let mask = doc.add_object(alpha);
        let raster = doc.add_object(Stream::new(
            dictionary! {
                "Subtype" => "Image", "Width" => 900, "Height" => 600,
                "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
                "Filter" => "FlateDecode", "SMask" => mask,
            },
            deflate.finish().unwrap(),
        ));
        let image_form = doc.add_object(Stream::new(
            dictionary! {
                "Subtype" => "Form", "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => raster } },
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
            },
            b"/Photo Do\n".to_vec(),
        ));
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 72 0 0 48 0 0 cm /F Do Q\n".to_vec(),
        ));
        let page_id = doc.page_iter().next().unwrap();
        let page = doc.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "F" => image_form } },
        );
        page.set("Contents", content);
        let appearance_bytes = b"0 0 72 20 re S\n";
        let appearance = doc.add_object(Stream::new(
            dictionary! { "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 72.into(), 20.into()] },
            appearance_bytes.to_vec(),
        ));
        let widget = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "P" => page_id,
            "Rect" => vec![0.into(), 0.into(), 72.into(), 20.into()],
            "AP" => dictionary! { "N" => appearance },
        });
        let value = doc.add_object(Object::string_literal("filled value"));
        let field = doc.add_object(dictionary! {
            "FT" => "Tx", "T" => Object::string_literal("Name"), "V" => value,
            "Kids" => vec![Object::Reference(widget)],
        });
        doc.get_dictionary_mut(widget).unwrap().set("Parent", field);
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(widget)]);
        let unsigned = doc.add_object(dictionary! { "FT" => "Sig", "T" => Object::string_literal("Unsigned"), "V" => Object::Null });
        let tags = doc.add_object(dictionary! { "Type" => "StructTreeRoot" });
        let outline = doc.add_object(dictionary! { "Type" => "Outlines", "Count" => 0 });
        let catalog = doc.catalog_mut().unwrap();
        catalog.set("StructTreeRoot", tags);
        catalog.set("MarkInfo", dictionary! { "Marked" => true });
        catalog.set("Lang", Object::string_literal("en-US"));
        catalog.set("Outlines", outline);
        catalog.set(
            "AcroForm",
            dictionary! { "Fields" => vec![Object::Reference(field), Object::Reference(unsigned)] },
        );
        doc.save(&input).unwrap();
        let original = fs::read(&input).unwrap();
        let mut previous_size = original.len() as u64;
        for (quality, expected_width) in [(90, 600), (80, 300), (70, 200)] {
            let dir = temp.path().join(quality.to_string());
            let (ctx, _rx) = make_context();
            let request = compression_request(&input, &dir, CompressionMode::Lossy { quality });
            let outcome = PdfBackend::without_runner().execute(request, ctx).await;
            assert_eq!(outcome.status, JobStatus::Completed, "{:?}", outcome.errors);
            let path = &outcome.outputs[0];
            let size = fs::metadata(path).unwrap().len();
            assert!(size < previous_size);
            previous_size = size;
            let result = Document::load(path).unwrap();
            assert_eq!(result.page_iter().count(), 1);
            for key in [
                b"StructTreeRoot".as_slice(),
                b"MarkInfo",
                b"Lang",
                b"Outlines",
                b"AcroForm",
            ] {
                assert_eq!(
                    result.catalog().unwrap().get(key).unwrap(),
                    doc.catalog().unwrap().get(key).unwrap()
                );
            }
            assert_eq!(
                result.get_object(value).unwrap().as_str().unwrap(),
                b"filled value"
            );
            assert_eq!(
                result
                    .get_object(appearance)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content,
                appearance_bytes
            );
            let image = result.get_object(raster).unwrap().as_stream().unwrap();
            assert_eq!(
                image.dict.get(b"Width").unwrap().as_i64().unwrap(),
                expected_width
            );
            assert_eq!(
                image.dict.get(b"SMask").unwrap().as_reference().unwrap(),
                mask
            );
            let mask = result.get_object(mask).unwrap().as_stream().unwrap();
            assert_eq!(
                mask.dict.get(b"Width").unwrap().as_i64().unwrap(),
                expected_width
            );
            assert_eq!(
                mask.dict.get(b"Height").unwrap(),
                image.dict.get(b"Height").unwrap()
            );
            assert_eq!(mask.filters().unwrap(), [b"FlateDecode".as_slice()]);
        }
        assert_eq!(fs::read(&input).unwrap(), original);
    }

    #[tokio::test]
    #[ignore = "requires ENTROPY_PDF_TEST_INPUT and ENTROPY_PDF_TEST_BUNDLE"]
    async fn preserving_pdf_compression_with_private_bundle() {
        let input = PathBuf::from(std::env::var_os("ENTROPY_PDF_TEST_INPUT").unwrap());
        let root = std::env::var_os("ENTROPY_PDF_TEST_BUNDLE").unwrap();
        let bundle = Arc::new(crate::EngineBundle::from_install_root(root).unwrap());
        bundle.path(EngineKind::Ghostscript).unwrap();
        bundle.path(EngineKind::Qpdf).unwrap();
        let backend = PdfBackend::new(Arc::new(ProcessRunner::new(bundle)));
        for quality in [90, 80, 70] {
            let (ctx, _rx) = make_context();
            let dir = input.parent().unwrap().join(quality.to_string());
            let request = compression_request(&input, &dir, CompressionMode::Lossy { quality });
            let outcome = backend.execute(request, ctx).await;
            assert_eq!(outcome.status, JobStatus::Completed, "{:?}", outcome.errors);
            eprintln!("{quality}: {}", outcome.outputs[0].display());
        }
    }

    #[tokio::test]
    async fn test_lossless_compression_lopdf_fallback() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("uncompressed.pdf");
        // Uncompressed, highly repetitive content streams so lossless stream
        // compression must shrink the file.
        let long = "STREAM_TEXT ".repeat(400);
        fs::write(&pdf_path, create_test_pdf(&[long.as_str(), long.as_str()])).unwrap();

        let backend = PdfBackend::without_runner();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;

        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);

        PdfOutputValidator::new()
            .with_pages(2)
            .validate(&res.outputs[0])
            .unwrap();
    }

    #[tokio::test]
    async fn compression_that_cannot_shrink_publishes_nothing() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("tiny.pdf");
        fs::write(&pdf_path, create_test_pdf(&["A"])).unwrap();
        let out = temp.path().join("out");
        fs::create_dir(&out).unwrap();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![pdf_path.clone()],
            output: make_output_spec(&out, CollisionPolicy::Fail),
            options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
                mode: CompressionMode::Lossless,
            }),
        };
        let (ctx, _rx) = make_context();
        let before = fs::read(&pdf_path).unwrap();
        let res = PdfBackend::without_runner().execute(req, ctx).await;
        // Either it shrank (valid output) or it was reported as already compact
        // with no file written — never a same-size or larger "compressed" copy.
        if res.outputs.is_empty() {
            assert_eq!(
                res.errors,
                vec![JobError::AlreadyCompact {
                    path: pdf_path.clone()
                }]
            );
            let produced: Vec<_> = walkdir::WalkDir::new(temp.path())
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_file() && e.path() != pdf_path)
                .map(|e| e.path().to_path_buf())
                .collect();
            assert!(
                produced.is_empty(),
                "no file may be published: {produced:?}"
            );
        } else {
            assert!(fs::metadata(&res.outputs[0]).unwrap().len() < before.len() as u64);
        }
        assert_eq!(fs::read(&pdf_path).unwrap(), before, "source untouched");
    }

    #[test]
    fn lossy_pdf_compression_selects_distinct_ghostscript_profiles() {
        let cases: &[(&[u8], &[&str])] = &[
            (&[90, 85], &["-dPDFSETTINGS=/printer"]),
            (&[84, 80, 75], &["-dPDFSETTINGS=/ebook"]),
            (
                &[74, 65, 1],
                &[
                    "-dPDFSETTINGS=/ebook",
                    "-dDownsampleColorImages=true",
                    "-dColorImageResolution=100",
                    "-dDownsampleGrayImages=true",
                    "-dGrayImageResolution=100",
                    "-dDownsampleMonoImages=true",
                    "-dMonoImageResolution=300",
                ],
            ),
        ];
        for &(qualities, profile) in cases {
            let expected: Vec<_> = ["-sDEVICE=pdfwrite", "-dCompatibilityLevel=1.5"]
                .into_iter()
                .chain(profile.iter().copied())
                .chain([
                    "-dDetectDuplicateImages=true",
                    "-dCompressFonts=true",
                    "-dNOPAUSE",
                    "-dQUIET",
                    "-dBATCH",
                    "-sOutputFile=staging file.pdf",
                    "source file.pdf",
                ])
                .map(OsString::from)
                .collect();
            for &quality in qualities {
                let spec = PdfBackend::lossy_compression_spec(
                    quality,
                    Path::new("source file.pdf"),
                    Path::new("staging file.pdf"),
                );
                assert_eq!(spec.engine, EngineKind::Ghostscript);
                assert_eq!(spec.args, expected, "quality {quality}");
            }
        }
    }

    #[tokio::test]
    async fn test_lossy_compression_fails_when_ghostscript_not_available() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("source.pdf");
        fs::write(&pdf_path, create_test_pdf(&["PAGE"])).unwrap();

        let backend = PdfBackend::without_runner();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Compress,
            inputs: vec![pdf_path],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
                mode: CompressionMode::Lossy { quality: 80 },
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(matches!(res.errors[0], JobError::EngineNotAvailable { .. }));
    }

    #[tokio::test]
    async fn test_cancellation_stops_processing() {
        let temp = tempdir().unwrap();
        let pdf1 = temp.path().join("doc1.pdf");
        let pdf2 = temp.path().join("doc2.pdf");

        fs::write(&pdf1, create_test_pdf(&["P1"])).unwrap();
        fs::write(&pdf2, create_test_pdf(&["P2"])).unwrap();

        let backend = PdfBackend::default();
        let (tx, _rx) = mpsc::channel(64);
        let token = CancellationToken::new();
        token.cancel(); // Pre-cancel

        let ctx = JobContext::new(token, tx);
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![pdf1, pdf2],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Cancelled);
        assert_eq!(res.errors, vec![JobError::Cancelled]);
    }

    #[tokio::test]
    async fn test_collision_policies_no_clobber() {
        let temp = tempdir().unwrap();
        let src_pdf = temp.path().join("source.pdf");
        fs::write(&src_pdf, create_test_pdf(&["PAGE_A"])).unwrap();

        let existing_dest = temp.path().join("source.pdf"); // Same name

        let backend = PdfBackend::default();

        // 1. CollisionPolicy::Fail when dest exists
        let (ctx, _rx) = make_context();
        let req_fail = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![src_pdf.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            }),
        };
        let res_fail = backend.execute(req_fail, ctx).await;
        assert_eq!(res_fail.status, JobStatus::Failed);
        assert!(matches!(
            res_fail.errors[0],
            JobError::OutputCollision { .. }
        ));

        // 2. CollisionPolicy::AutoRename writes to "source (1).pdf" without overwriting
        let (ctx, _rx) = make_context();
        let req_rename = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![src_pdf.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            }),
        };
        let res_rename = backend.execute(req_rename, ctx).await;
        assert_eq!(res_rename.status, JobStatus::Completed);
        assert_eq!(res_rename.outputs.len(), 1);

        let out_path = &res_rename.outputs[0];
        assert_ne!(out_path, &src_pdf);
        assert!(out_path.to_string_lossy().contains("(1)"));
        assert!(out_path.exists());
        assert!(existing_dest.exists());
    }

    #[tokio::test]
    async fn test_inspect_pdf_publishes_json_report() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("doc.pdf");
        fs::write(&pdf_path, create_test_pdf(&["P1", "P2", "P3"])).unwrap();

        let backend = PdfBackend::default();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![pdf_path],
            output: make_output_spec(temp.path(), CollisionPolicy::Fail),
            options: OperationOptions::Inspect,
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        assert_eq!(res.size_delta, None);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&res.outputs[0]).unwrap()).unwrap();
        assert_eq!(report[0]["page_count"], 3);
        assert_eq!(report[0]["pages"].as_array().unwrap().len(), 3);
        assert!(report[0]["pages"][0]["width_pt"].as_f64().unwrap() > 0.0);
    }

    #[tokio::test]
    async fn test_convert_pdf_to_document_formats() {
        let temp = tempdir().unwrap();
        let pdf_path = temp.path().join("report.pdf");
        fs::write(
            &pdf_path,
            create_test_pdf(&[
                "Page 1 Introduction",
                "Page 2 Financial Data",
                "Page 3 Conclusion",
            ]),
        )
        .unwrap();

        let backend = PdfBackend::default();

        for (fmt, ext) in [
            (ConvertFormat::Txt, "txt"),
            (ConvertFormat::Md, "md"),
            (ConvertFormat::Html, "html"),
            (ConvertFormat::Ods, "ods"),
            (ConvertFormat::Csv, "csv"),
            (ConvertFormat::Tsv, "tsv"),
            (ConvertFormat::Xlsx, "xlsx"),
            (ConvertFormat::Epub, "epub"),
            (ConvertFormat::Pages, "pages"),
        ] {
            let (ctx, _rx) = make_context();
            let out_dir = temp.path().join(format!("out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![pdf_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(
                res.status,
                JobStatus::Completed,
                "Failed converting to {ext}"
            );
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            let content = fs::read(out_file).unwrap();
            assert!(!content.is_empty(), "Output file for {ext} is empty");

            if fmt == ConvertFormat::Txt {
                let text = String::from_utf8(content).unwrap();
                assert!(text.contains("Page 1 Introduction"));
                assert!(text.contains("Page 2 Financial Data"));
            } else if fmt == ConvertFormat::Md {
                let md = String::from_utf8(content).unwrap();
                assert!(md.contains("# Page 1"));
                assert!(md.contains("Page 1 Introduction"));
                assert!(md.contains("# Page 2"));
            } else if matches!(
                fmt,
                ConvertFormat::Html | ConvertFormat::Csv | ConvertFormat::Tsv
            ) {
                let text = String::from_utf8(content).unwrap();
                assert!(text.contains("Page 1 Introduction"));
                assert!(text.contains("Page 3 Conclusion"));
            } else {
                // Office documents are tested separately with a real private engine.
                let reader = std::io::Cursor::new(content);
                let zip = zip::read::ZipArchive::new(reader).unwrap();
                assert!(!zip.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn native_pdf_exports_fail_closed_without_private_engine() {
        let temporary = tempdir().unwrap();
        let input = temporary.path().join("source.pdf");
        let original = create_test_pdf(&["PRIVATE ENGINE REQUIRED"]);
        fs::write(&input, &original).unwrap();
        let backend = PdfBackend::default();
        for format in [ConvertFormat::Pptx, ConvertFormat::Docx] {
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![input.clone()],
                output: make_output_spec(temporary.path(), CollisionPolicy::Fail),
                options: OperationOptions::Convert(ConvertOptions {
                    format,
                    quality: None,
                }),
            };
            assert!(!backend.supports(&request));
            let (context, _receiver) = make_context();
            let result = backend.execute(request, context).await;
            assert_eq!(result.status, JobStatus::Failed);
            assert!(result.outputs.is_empty());
        }
        assert_eq!(fs::read(input).unwrap(), original);
    }

    #[tokio::test]
    #[ignore = "requires ENTROPY_OFFICE_TEST_BUNDLE with verified LibreOffice and Ghostscript"]
    async fn native_pdf_pptx_round_trip_retains_every_page_text_graphics_and_geometry() {
        let root = std::env::var_os("ENTROPY_OFFICE_TEST_BUNDLE")
            .expect("set ENTROPY_OFFICE_TEST_BUNDLE to a verified private bundle root");
        let bundle = Arc::new(crate::EngineBundle::from_install_root(root).unwrap());
        bundle.path(EngineKind::LibreOffice).unwrap();
        bundle.path(EngineKind::Ghostscript).unwrap();
        let runner = Arc::new(ProcessRunner::new(bundle));
        let temporary = tempdir().unwrap();
        let input = temporary.path().join("source.pdf");
        let original = create_test_pdf(&["FIRST PAGE", "MIDDLE PAGE", "LAST PAGE"]);
        fs::write(&input, &original).unwrap();
        let backend = PdfBackend::new(runner.clone());
        let request = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: make_output_spec(temporary.path(), CollisionPolicy::Fail),
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pptx,
                quality: None,
            }),
        };
        let (context, _receiver) = make_context();
        let result = backend.execute(request, context).await;
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        assert_eq!(result.outputs.len(), 1);
        let presentation = result.outputs[0].clone();
        let slides = crate::slide_backend::SlideBackend::new_with_runner(runner);
        for format in [ConvertFormat::Pdf, ConvertFormat::Png, ConvertFormat::Jpeg] {
            let output = temporary
                .path()
                .join(format!("roundtrip_{}", format_to_extension(format)));
            fs::create_dir(&output).unwrap();
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![presentation.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(output),
                    naming: OutputNaming::default(),
                    collision: CollisionPolicy::Fail,
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format,
                    quality: Some(95),
                }),
            };
            let (context, _receiver) = make_context();
            let result = slides.execute(request, context).await;
            assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
            if format == ConvertFormat::Pdf {
                assert_eq!(result.outputs.len(), 1);
                let document = parse_pdf_bounded(&result.outputs[0], None).unwrap();
                assert_eq!(document.get_pages().len(), 3);
                for (page, marker) in [(1, "FIRST PAGE"), (2, "MIDDLE PAGE"), (3, "LAST PAGE")] {
                    assert!(document.extract_text(&[page]).unwrap().contains(marker));
                }
            } else {
                assert_eq!(result.outputs.len(), 3);
                for image in result.outputs {
                    let decoded = image::open(image).unwrap().to_rgb8();
                    assert_eq!(decoded.dimensions(), (2550, 3300));
                    // The rectangle lies far below text: this cannot pass on a
                    // text-only presentation or an empty graphic placeholder.
                    assert!((2050..2900).any(|y| (410..425).any(|x| {
                        decoded
                            .get_pixel(x, y)
                            .0
                            .iter()
                            .all(|channel| *channel < 100)
                    })));
                }
            }
        }
        assert_eq!(fs::read(input).unwrap(), original);
    }

    #[test]
    fn edit_metadata_sets_unicode_and_clears_fields() {
        let mut doc = lopdf::Document::load_mem(&create_test_pdf(&["A", "B"])).unwrap();
        edit_metadata_doc(
            &mut doc,
            &entropy_core::jobs::MetadataFields {
                title: Some("Rapport été".into()),
                author: Some("Taha".into()),
                ..Default::default()
            },
        );
        let dir = tempdir().unwrap();
        let path = dir.path().join("out.pdf");
        doc.save(&path).unwrap();
        let read = read_pdf_metadata(&path);
        assert_eq!(read.title.as_deref(), Some("Rapport été"));
        assert_eq!(read.author.as_deref(), Some("Taha"));

        let mut doc = lopdf::Document::load(&path).unwrap();
        edit_metadata_doc(
            &mut doc,
            &entropy_core::jobs::MetadataFields {
                title: Some(String::new()),
                ..Default::default()
            },
        );
        doc.save(&path).unwrap();
        let read = read_pdf_metadata(&path);
        assert_eq!(read.title, None, "empty value removes the field");
        assert_eq!(read.author.as_deref(), Some("Taha"), "untouched field kept");
        assert_eq!(lopdf::Document::load(&path).unwrap().get_pages().len(), 2);
    }
}
