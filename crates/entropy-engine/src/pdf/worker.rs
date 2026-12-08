use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Instant;

use entropy_core::jobs::JobError;
use lopdf::{Document, Object};

use super::compress_preserving::{self, LossyRoute, Structure};

/// Maximum encoded PDF size accepted by the isolated parser worker.
pub const MAX_PDF_INPUT_BYTES: u64 = 512 * 1024 * 1024;

/// Validate input PDF file existence, header magic bytes, and absence of encryption.
///
/// Fails with `JobError::EngineFailed` indicating password required for encrypted inputs,
/// or `JobError::InvalidRequest` for malformed/corrupted PDFs.
pub fn parse_pdf_bounded(path: &Path, password: Option<&str>) -> Result<Document, JobError> {
    open_pdf_isolated(path, password).map_err(|error| pdf_open_job_error(path, error))
}

pub(super) fn pdf_open_job_error(path: &Path, error: PdfOpenError) -> JobError {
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

pub(super) enum PdfWorkerAction {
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

pub(super) struct CompressionProbe {
    pub(super) pages: usize,
    pub(super) structure: Option<blake3::Hash>,
}

pub(super) fn compression_probe(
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

pub(super) fn invoke_pdf_worker(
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

pub(super) fn validate_and_load_pdf(path: &Path) -> Result<Document, JobError> {
    parse_pdf_bounded(path, None)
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
                match compress_preserving::lossy_route(&doc)? {
                    LossyRoute::Signed => return Ok(PDF_WORKER_EXIT_SIGNED),
                    LossyRoute::Preserve => true,
                    LossyRoute::Ghostscript => false,
                }
            } else {
                if compress_preserving::is_signed(&doc)? {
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
            if compress_preserving::is_signed(&doc)? {
                return Ok(PDF_WORKER_EXIT_SIGNED);
            }
            compress_preserving::recompress(&mut doc, quality.parse()?);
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

#[cfg(test)]
mod tests;
