//! Archive operations backend supporting ZIP, TAR, TAR.GZ, and standalone GZIP.
//!
//! Enforces:
//! - Strict extraction confinement:
//!   - Rejection of absolute paths and parent traversal (`..`)
//!   - Rejection of Windows drive prefixes (`C:`), path separators (`\`), and reserved device names
//!   - Rejection of NUL bytes (`\0`) in paths
//!   - Rejection of special device nodes (character/block devices, FIFOs)
//!   - Rejection of hardlinks and all symlinks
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

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use flate2::Compression;
use flate2::read::GzDecoder;
use tar::{Archive, Builder, EntryType, Header};
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;
use zip::DateTime;
use zip::read::ZipArchive;
use zip::write::{SimpleFileOptions, ZipWriter};

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    ArchiveFormat, ConvertFormat, JobError, JobProgress, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation, OutputSpec,
};

use crate::EngineError;
use crate::output::{OutputTransaction, OutputValidator};
use crate::scheduler::{Backend, JobContext};

/// Deterministic fixed Unix timestamp used for archive creation (2023-11-14 22:13:20 UTC).
pub const FIXED_ARCHIVE_TIMESTAMP_UNIX: u64 = 1_700_000_000;

/// Default compression level for deflate / gzip (6 on a 0-9 scale).
pub const DEFAULT_COMPRESSION_LEVEL: u32 = 6;

// ---------------------------------------------------------------------------
// Limits and Configuration
// ---------------------------------------------------------------------------

/// Configurable resource and security ceilings for archive operations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArchiveLimits {
    /// Maximum number of files and directories permitted in an extraction. Default: 50,000.
    pub max_files: u64,
    /// Maximum uncompressed bytes permitted for a single entry. Default: 4 GiB.
    pub max_entry_bytes: u64,
    /// Maximum total uncompressed bytes permitted across the entire extraction. Default: 10 GiB.
    pub max_total_bytes: u64,
    /// Maximum decompression ratio (uncompressed / compressed) before triggering bomb defense. Default: 200.0.
    pub max_ratio: f64,
    /// Minimum uncompressed bytes decoded before the compression ratio check is enforced. Default: 1 MiB.
    pub min_ratio_threshold_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_files: 50_000,
            max_entry_bytes: 4 * 1024 * 1024 * 1024,  // 4 GiB
            max_total_bytes: 10 * 1024 * 1024 * 1024, // 10 GiB
            max_ratio: 200.0,
            min_ratio_threshold_bytes: 1024 * 1024, // 1 MiB
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Typed errors produced during archive operations.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("ZIP format error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("Security violation: {0}")]
    Security(String),

    #[error("Path traversal attempt escaping extraction root: {0}")]
    PathTraversal(PathBuf),

    #[error("Symlinks are prohibited by security policy: {0}")]
    SymlinkProhibited(PathBuf),

    #[error("Hardlinks are prohibited by security policy: {0}")]
    HardlinkProhibited(PathBuf),

    #[error("Special device or FIFO entry prohibited: {0}")]
    SpecialDeviceProhibited(PathBuf),

    #[error("Duplicate or colliding entry in archive: {0}")]
    DuplicateEntry(PathBuf),

    #[error("Resource limit exceeded: {0}")]
    QuotaExceeded(String),

    #[error("Destination file already exists (overwrite prohibited): {}", .0.display())]
    Overwrite(PathBuf),

    #[error("Operation cancelled")]
    Cancelled,

    #[error("Unsupported archive format: {0}")]
    UnsupportedFormat(String),

    #[error("Validation failed: {0}")]
    Validation(String),

    #[error("Engine error: {0}")]
    Engine(#[from] EngineError),
}

impl From<ArchiveError> for JobError {
    fn from(err: ArchiveError) -> Self {
        match err {
            ArchiveError::Cancelled => JobError::Cancelled,
            ArchiveError::Overwrite(path) => JobError::OutputCollision { path },
            ArchiveError::Security(msg) => JobError::EngineFailed {
                message: format!("Security violation: {msg}"),
            },
            ArchiveError::PathTraversal(path) => JobError::EngineFailed {
                message: format!("Path traversal rejected: {}", path.display()),
            },
            ArchiveError::SymlinkProhibited(path) => JobError::EngineFailed {
                message: format!("Symlink rejected: {}", path.display()),
            },
            ArchiveError::HardlinkProhibited(path) => JobError::EngineFailed {
                message: format!("Hardlink rejected: {}", path.display()),
            },
            ArchiveError::SpecialDeviceProhibited(path) => JobError::EngineFailed {
                message: format!("Device entry rejected: {}", path.display()),
            },
            ArchiveError::DuplicateEntry(path) => JobError::EngineFailed {
                message: format!("Duplicate entry rejected: {}", path.display()),
            },
            ArchiveError::QuotaExceeded(msg) => JobError::EngineFailed {
                message: format!("Quota exceeded: {msg}"),
            },
            ArchiveError::Validation(msg) => JobError::ValidationFailed { message: msg },
            ArchiveError::Engine(e) => e.into(),
            other => JobError::EngineFailed {
                message: other.to_string(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Inspection Data Structures
// ---------------------------------------------------------------------------

/// Metadata for a single entry inside an inspected archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntryInfo {
    pub name: String,
    pub uncompressed_size: u64,
    pub compressed_size: Option<u64>,
    pub is_dir: bool,
    pub mode: Option<u32>,
}

/// Result of inspecting an archive without unpacking it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveInspection {
    pub format: ArchiveFormat,
    pub entry_count: u64,
    pub total_uncompressed_bytes: u64,
    pub total_compressed_bytes: u64,
    pub entries: Vec<ArchiveEntryInfo>,
}

// ---------------------------------------------------------------------------
// Reopen Output Validator
// ---------------------------------------------------------------------------

/// Validator verifying created archives by reopening and parsing their headers.
pub struct ArchiveOutputValidator {
    pub format: ArchiveFormat,
}

impl OutputValidator for ArchiveOutputValidator {
    fn validate(&self, path: &Path) -> Result<(), EngineError> {
        match self.format {
            ArchiveFormat::Zip => {
                let file = File::open(path).map_err(EngineError::Io)?;
                let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|e| {
                    EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for ZIP archive: {e}"),
                    }
                })?;
                for i in 0..zip.len() {
                    let entry = zip.by_index(i).map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for ZIP entry #{i}: {e}"),
                    })?;
                    let name = entry.name().map_err(|e| EngineError::ValidationFailed {
                        message: format!(
                            "Reopen validation failed reading entry name at #{i}: {e}"
                        ),
                    })?;
                    if name.is_empty() {
                        return Err(EngineError::ValidationFailed {
                            message: format!("Reopen validation found empty entry name at #{i}"),
                        });
                    }
                }
            }
            ArchiveFormat::Tar => {
                let file = File::open(path).map_err(EngineError::Io)?;
                let mut archive = Archive::new(BufReader::new(file));
                let entries = archive
                    .entries()
                    .map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for TAR archive: {e}"),
                    })?;
                for (i, entry) in entries.enumerate() {
                    let entry = entry.map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for TAR entry #{i}: {e}"),
                    })?;
                    let _ = entry.path().map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed reading TAR path at #{i}: {e}"),
                    })?;
                }
            }
            ArchiveFormat::TarGz => {
                let file = File::open(path).map_err(EngineError::Io)?;
                let gz = GzDecoder::new(BufReader::new(file));
                let mut archive = Archive::new(gz);
                let entries = archive
                    .entries()
                    .map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for TAR.GZ archive: {e}"),
                    })?;
                for (i, entry) in entries.enumerate() {
                    let entry = entry.map_err(|e| EngineError::ValidationFailed {
                        message: format!("Reopen validation failed for TAR.GZ entry #{i}: {e}"),
                    })?;
                    let _ = entry.path().map_err(|e| EngineError::ValidationFailed {
                        message: format!(
                            "Reopen validation failed reading TAR.GZ path at #{i}: {e}"
                        ),
                    })?;
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Counting Reader
// ---------------------------------------------------------------------------

/// Reader wrapper that tracks the cumulative byte count read from the underlying stream.
struct CountingReader<R> {
    inner: R,
    bytes_read: Arc<AtomicU64>,
}

impl<R: Read> CountingReader<R> {
    fn new(inner: R) -> (Self, Arc<AtomicU64>) {
        let counter = Arc::new(AtomicU64::new(0));
        (
            Self {
                inner,
                bytes_read: Arc::clone(&counter),
            },
            counter,
        )
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// Path Sanitization & Confinement Helpers
// ---------------------------------------------------------------------------

/// Sanitizes an archive entry path, enforcing strict relativity, NFC normalization,
/// and rejecting path traversal, Windows drive prefixes, colons, backslashes, NUL,
/// and Windows reserved device names.
pub fn validate_entry_path(raw: &str) -> Result<PathBuf, ArchiveError> {
    // 1. NFC Unicode normalization
    let normalized: String = raw.nfc().collect();
    if normalized.is_empty() {
        return Err(ArchiveError::PathTraversal(PathBuf::from(raw)));
    }

    // 2. Reject NUL byte
    if normalized.contains('\0') {
        return Err(ArchiveError::Security("NUL byte in path".to_string()));
    }

    // 3. Reject Windows backslash separator
    if normalized.contains('\\') {
        return Err(ArchiveError::Security(
            "Windows backslash separator in path".to_string(),
        ));
    }

    // 4. Reject colon (Windows drive prefix or NTFS Alternate Data Streams)
    if normalized.contains(':') {
        return Err(ArchiveError::Security(
            "Colon character in path (Windows drive prefix or stream)".to_string(),
        ));
    }

    let p = Path::new(&normalized);

    // 5. Reject absolute paths
    if p.is_absolute() || normalized.starts_with('/') {
        return Err(ArchiveError::PathTraversal(p.to_path_buf()));
    }

    // 6. Inspect each component
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(c) => {
                let name = c.to_string_lossy();
                // Check for Windows reserved device names
                if is_windows_reserved_device(&name) {
                    return Err(ArchiveError::Security(format!(
                        "Windows reserved device name: {name}"
                    )));
                }
                clean.push(c);
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(ArchiveError::PathTraversal(p.to_path_buf()));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::PathTraversal(p.to_path_buf()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(ArchiveError::PathTraversal(p.to_path_buf()));
    }

    Ok(clean)
}

/// Checks if a filename (or stem) matches a Windows reserved device name.
fn is_windows_reserved_device(name: &str) -> bool {
    let stem = if let Some(idx) = name.find('.') {
        &name[..idx]
    } else {
        name
    };

    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    reserved.iter().any(|&r| stem.eq_ignore_ascii_case(r))
}

/// Verifies that no directory ancestor between `staging_root` and `rel_path` is a symlink.
fn verify_no_parent_symlinks(staging_root: &Path, rel_path: &Path) -> Result<(), ArchiveError> {
    let mut current = staging_root.to_path_buf();
    if let Some(parent) = rel_path.parent() {
        for comp in parent.components() {
            if let Component::Normal(c) = comp {
                current.push(c);
                if current.exists() {
                    let meta = fs::symlink_metadata(&current).map_err(ArchiveError::Io)?;
                    if meta.file_type().is_symlink() {
                        return Err(ArchiveError::Security(format!(
                            "Parent symlink traversal detected at {}",
                            current.display()
                        )));
                    }
                    if !meta.file_type().is_dir() {
                        return Err(ArchiveError::Security(format!(
                            "Parent path component is not a directory: {}",
                            current.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Convert a relative path into a forward-slash separated archive path string.
fn path_to_archive_path(path: &Path, is_dir: bool) -> String {
    let mut s = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if is_dir && !s.is_empty() && !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// True if the given path has an archive extension or detected archive magic bytes.
pub fn is_archive_candidate(path: &Path) -> bool {
    let name = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
    let name_lower = name.to_ascii_lowercase();

    if name_lower.ends_with(".tar.gz") || name_lower.ends_with(".tgz") {
        return true;
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(ext_lower.as_str(), "zip" | "tar" | "gz" | "rar") {
            return true;
        }
    }

    if let Ok(det) = detect_file(path)
        && det.kind == FileKind::Archive
    {
        return true;
    }

    false
}

fn enforce_inspection_limits(
    limits: &ArchiveLimits,
    entry_count: u64,
    entry_bytes: u64,
    total_bytes: u64,
    compressed_bytes: u64,
    compressed_container: bool,
) -> Result<(), ArchiveError> {
    if entry_count > limits.max_files {
        return Err(ArchiveError::QuotaExceeded(format!(
            "archive contains more than {} entries",
            limits.max_files
        )));
    }
    if entry_bytes > limits.max_entry_bytes {
        return Err(ArchiveError::QuotaExceeded(format!(
            "entry exceeds {} bytes",
            limits.max_entry_bytes
        )));
    }
    if total_bytes > limits.max_total_bytes {
        return Err(ArchiveError::QuotaExceeded(format!(
            "archive expands beyond {} bytes",
            limits.max_total_bytes
        )));
    }
    if compressed_container && total_bytes >= limits.min_ratio_threshold_bytes {
        let ratio = total_bytes as f64 / compressed_bytes.max(1) as f64;
        if ratio > limits.max_ratio {
            return Err(ArchiveError::QuotaExceeded(format!(
                "decompression ratio {ratio:.1}:1 exceeds {:.1}:1",
                limits.max_ratio
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Backend Implementation
// ---------------------------------------------------------------------------

/// Execution backend for CreateArchive, ExtractArchive, and Inspect operations.
#[derive(Debug, Clone)]
pub struct ArchiveBackend {
    limits: ArchiveLimits,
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
        }
    }

    /// Creates an `ArchiveBackend` with customized limits.
    pub fn with_limits(limits: ArchiveLimits) -> Self {
        Self { limits }
    }

    /// Active resource limits.
    pub fn limits(&self) -> &ArchiveLimits {
        &self.limits
    }

    /// Inspects archive headers under configured resource ceilings.
    pub fn inspect_archive(&self, path: &Path) -> Result<ArchiveInspection, ArchiveError> {
        self.inspect_archive_cancellable(path, None)
    }

    fn inspect_archive_cancellable(
        &self,
        path: &Path,
        cancellation: Option<&CancellationToken>,
    ) -> Result<ArchiveInspection, ArchiveError> {
        let file = File::open(path).map_err(ArchiveError::Io)?;
        let total_compressed_bytes = file.metadata()?.len();

        let mut header_buf = [0u8; 512];
        let mut r = BufReader::new(file);
        let n = r.read(&mut header_buf)?;

        // 1. Detect ZIP
        if n >= 4 && (&header_buf[..4] == b"PK\x03\x04" || &header_buf[..4] == b"PK\x05\x06") {
            let zip_file = File::open(path).map_err(ArchiveError::Io)?;
            let mut zip = ZipArchive::new(BufReader::new(zip_file))?;
            let mut entries = Vec::new();
            let mut total_uncompressed_bytes = 0u64;

            if zip.len() as u64 > self.limits.max_files {
                return Err(ArchiveError::QuotaExceeded(format!(
                    "archive contains more than {} entries",
                    self.limits.max_files
                )));
            }
            for i in 0..zip.len() {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ArchiveError::Cancelled);
                }
                let entry = zip.by_index(i)?;
                let name = entry.name()?.to_string();
                let uncompressed_size = entry.size();
                total_uncompressed_bytes =
                    total_uncompressed_bytes.saturating_add(uncompressed_size);
                enforce_inspection_limits(
                    &self.limits,
                    (i + 1) as u64,
                    uncompressed_size,
                    total_uncompressed_bytes,
                    total_compressed_bytes,
                    true,
                )?;
                entries.push(ArchiveEntryInfo {
                    name,
                    uncompressed_size,
                    compressed_size: Some(entry.compressed_size()),
                    is_dir: entry.is_dir(),
                    mode: entry.unix_mode(),
                });
            }

            return Ok(ArchiveInspection {
                format: ArchiveFormat::Zip,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes,
                total_compressed_bytes,
                entries,
            });
        }

        // 2. Detect GZIP (.tar.gz or standalone .gz)
        if n >= 2 && &header_buf[..2] == b"\x1f\x8b" {
            let gz_file = File::open(path).map_err(ArchiveError::Io)?;
            let mut gz = GzDecoder::new(BufReader::new(gz_file));

            let mut peek_tar = [0u8; 512];
            let read_tar = gz.read(&mut peek_tar).unwrap_or(0);
            let is_tar = read_tar >= 262 && &peek_tar[257..262] == b"ustar";

            if is_tar {
                let gz_file2 = File::open(path).map_err(ArchiveError::Io)?;
                let gz2 = GzDecoder::new(BufReader::new(gz_file2));
                let mut archive = Archive::new(gz2);
                let mut entries = Vec::new();
                let mut total_uncompressed_bytes = 0u64;

                for entry in archive.entries()? {
                    if cancellation.is_some_and(CancellationToken::is_cancelled) {
                        return Err(ArchiveError::Cancelled);
                    }
                    let entry = entry?;
                    let name = entry.path()?.to_string_lossy().to_string();
                    let size = entry.header().size()?;
                    total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(size);
                    enforce_inspection_limits(
                        &self.limits,
                        entries.len() as u64 + 1,
                        size,
                        total_uncompressed_bytes,
                        total_compressed_bytes,
                        true,
                    )?;
                    entries.push(ArchiveEntryInfo {
                        name,
                        uncompressed_size: size,
                        compressed_size: None,
                        is_dir: entry.header().entry_type().is_dir(),
                        mode: entry.header().mode().ok(),
                    });
                }

                return Ok(ArchiveInspection {
                    format: ArchiveFormat::TarGz,
                    entry_count: entries.len() as u64,
                    total_uncompressed_bytes,
                    total_compressed_bytes,
                    entries,
                });
            }

            // Standalone GZIP
            let gz_file3 = File::open(path).map_err(ArchiveError::Io)?;
            let mut gz3 = GzDecoder::new(BufReader::new(gz_file3));
            let mut discard = [0u8; 64 * 1024];
            let mut total_uncompressed_bytes = 0u64;

            loop {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ArchiveError::Cancelled);
                }
                let bytes = gz3.read(&mut discard)?;
                if bytes == 0 {
                    break;
                }
                total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(bytes as u64);
                enforce_inspection_limits(
                    &self.limits,
                    1,
                    total_uncompressed_bytes,
                    total_uncompressed_bytes,
                    total_compressed_bytes,
                    true,
                )?;
            }

            let member_name = gz3
                .header()
                .and_then(|h| h.filename())
                .and_then(|f| std::str::from_utf8(f).ok())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let file_stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("extracted_file");
                    file_stem.to_string()
                });

            let entries = vec![ArchiveEntryInfo {
                name: member_name,
                uncompressed_size: total_uncompressed_bytes,
                compressed_size: Some(total_compressed_bytes),
                is_dir: false,
                mode: None,
            }];

            return Ok(ArchiveInspection {
                format: ArchiveFormat::TarGz,
                entry_count: 1,
                total_uncompressed_bytes,
                total_compressed_bytes,
                entries,
            });
        }

        // 3. Detect TAR
        let is_tar = (n >= 262 && &header_buf[257..262] == b"ustar")
            || path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("tar"))
                .unwrap_or(false);

        if is_tar {
            let tar_file = File::open(path).map_err(ArchiveError::Io)?;
            let mut archive = Archive::new(BufReader::new(tar_file));
            let mut entries = Vec::new();
            let mut total_uncompressed_bytes = 0u64;

            for entry in archive.entries()? {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ArchiveError::Cancelled);
                }
                let entry = entry?;
                let name = entry.path()?.to_string_lossy().to_string();
                let size = entry.header().size()?;
                total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(size);
                enforce_inspection_limits(
                    &self.limits,
                    entries.len() as u64 + 1,
                    size,
                    total_uncompressed_bytes,
                    total_compressed_bytes,
                    false,
                )?;
                entries.push(ArchiveEntryInfo {
                    name,
                    uncompressed_size: size,
                    compressed_size: None,
                    is_dir: entry.header().entry_type().is_dir(),
                    mode: entry.header().mode().ok(),
                });
            }

            return Ok(ArchiveInspection {
                format: ArchiveFormat::Tar,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes,
                total_compressed_bytes,
                entries,
            });
        }
        // 4. Detect RAR
        if n >= 7 && is_rar_header(&header_buf[..n]) {
            return self.inspect_rar_cancellable(path, total_compressed_bytes, cancellation);
        }

        Err(ArchiveError::UnsupportedFormat(format!(
            "File '{}' does not match supported archive formats (ZIP, TAR, GZIP)",
            path.display()
        )))
    }

    /// Internal synchronous executor running inside Tokio's blocking threadpool.
    fn execute_sync(
        &self,
        request: JobRequest,
        context: &JobContext,
    ) -> Result<(Vec<PathBuf>, Option<i64>), ArchiveError> {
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

    /// Handles `CreateArchive` operation.
    fn execute_create(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<(Vec<PathBuf>, Option<i64>), ArchiveError> {
        let options = match &req.options {
            OperationOptions::CreateArchive(opt) => opt,
            _ => {
                return Err(ArchiveError::Validation(
                    "Invalid options variant for CreateArchive".to_string(),
                ));
            }
        };

        if req.inputs.is_empty() {
            return Err(ArchiveError::Validation(
                "CreateArchive requires at least one input file or directory".to_string(),
            ));
        }

        // 1. Resolve destination path
        let abs_dest = resolve_create_archive_destination(req, options.format)?;

        // Ensure parent directory exists
        if let Some(parent) = abs_dest.parent() {
            fs::create_dir_all(parent)?;
        }

        // 2. Setup atomic OutputTransaction
        let mut tx = OutputTransaction::new(&abs_dest, req.output.collision)?;
        let staging_path = tx.staging_path().to_path_buf();

        // 3. Collect entries to archive without following symlinks and without including output
        let mut items = Vec::new();
        let abs_dest_canon = fs::canonicalize(&abs_dest).ok();
        let staging_canon = fs::canonicalize(&staging_path).ok();

        let mut total_input_bytes = 0u64;

        for input in &req.inputs {
            if !input.exists() {
                return Err(ArchiveError::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Input path not found: {}", input.display()),
                )));
            }

            let meta = fs::symlink_metadata(input)?;
            if meta.file_type().is_symlink() {
                // Invariant: Do not follow symlinks
                continue;
            }

            if meta.is_file() {
                let canon = fs::canonicalize(input).ok();
                if Some(input) == Some(&abs_dest)
                    || canon == abs_dest_canon
                    || canon == staging_canon
                {
                    continue;
                }
                let file_name = input
                    .file_name()
                    .ok_or_else(|| ArchiveError::Security("Missing input filename".to_string()))?;
                items.push((input.clone(), PathBuf::from(file_name), false));
                total_input_bytes = total_input_bytes.saturating_add(meta.len());
            } else if meta.is_dir() {
                let dir_name = input
                    .file_name()
                    .ok_or_else(|| ArchiveError::Security("Missing directory name".to_string()))?;

                for entry in WalkDir::new(input).follow_links(false) {
                    let entry = entry.map_err(|e| ArchiveError::Io(e.into()))?;
                    if entry.path() == input {
                        continue;
                    }

                    let entry_meta = entry.metadata().map_err(|e| ArchiveError::Io(e.into()))?;
                    if entry.file_type().is_symlink() {
                        // Invariant: Do not follow symlinks
                        continue;
                    }

                    let canon = fs::canonicalize(entry.path()).ok();
                    if canon == abs_dest_canon || canon == staging_canon {
                        continue;
                    }

                    let rel = entry.path().strip_prefix(input).map_err(|_| {
                        ArchiveError::Security("Failed to strip input prefix".to_string())
                    })?;
                    let archive_path = PathBuf::from(dir_name).join(rel);

                    if entry_meta.is_dir() {
                        items.push((entry.path().to_path_buf(), archive_path, true));
                    } else if entry_meta.is_file() {
                        items.push((entry.path().to_path_buf(), archive_path, false));
                        total_input_bytes = total_input_bytes.saturating_add(entry_meta.len());
                    }
                }
            }
        }

        // 4. Deterministic sorting by relative archive path
        items.sort_by(|a, b| a.1.cmp(&b.1));

        let total_items = items.len() as u64;
        context.send_progress(JobProgress::zero(total_items));

        // 5. Write staged archive
        let level = options
            .compression_level
            .map(|lvl| lvl.min(9) as u32)
            .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
        self.write_archive_items(&items, &staging_path, options.format, level, context)?;

        // 6. Reopen validation before publication
        let validator = ArchiveOutputValidator {
            format: options.format,
        };
        let published_path = tx.commit(&validator)?;

        let output_size = fs::metadata(&published_path)?.len();
        let size_delta = Some(output_size as i64 - total_input_bytes as i64);

        Ok((vec![published_path], size_delta))
    }

    fn write_archive_items(
        &self,
        items: &[(PathBuf, PathBuf, bool)],
        staging_path: &Path,
        format: ArchiveFormat,
        level: u32,
        context: &JobContext,
    ) -> Result<(), ArchiveError> {
        let total_items = items.len() as u64;
        context.send_progress(JobProgress::zero(total_items));

        match format {
            ArchiveFormat::Zip => {
                let file = File::create(staging_path)?;
                let buf_writer = BufWriter::new(file);
                let mut zip = ZipWriter::new(buf_writer);

                let dt = DateTime::from_date_and_time(2023, 11, 14, 22, 13, 20)
                    .unwrap_or(DateTime::DEFAULT);

                for (idx, (src_path, rel_path, is_dir)) in items.iter().enumerate() {
                    if context.is_cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }

                    let path_str = path_to_archive_path(rel_path, *is_dir);

                    if *is_dir {
                        let dir_opt = SimpleFileOptions::default()
                            .last_modified_time(dt)
                            .unix_permissions(0o755);
                        zip.add_directory(&path_str, dir_opt)?;
                    } else {
                        let file_opt = SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Deflated)
                            .compression_level(Some(level as i64))
                            .last_modified_time(dt)
                            .unix_permissions(0o644);
                        zip.start_file(&path_str, file_opt)?;
                        let mut src_file = File::open(src_path)?;
                        io::copy(&mut src_file, &mut zip)?;
                    }

                    let completed = (idx + 1) as u64;
                    context.send_progress(JobProgress {
                        completed_items: completed,
                        total_items,
                        fraction: (completed as f64 / total_items.max(1) as f64).clamp(0.0, 1.0),
                        current_item: Some(path_str),
                    });
                }

                zip.finish()?;
            }
            ArchiveFormat::Tar => {
                let file = File::create(staging_path)?;
                let buf_writer = BufWriter::new(file);
                let mut tar = Builder::new(buf_writer);

                for (idx, (src_path, rel_path, is_dir)) in items.iter().enumerate() {
                    if context.is_cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }

                    let path_str = path_to_archive_path(rel_path, *is_dir);

                    if *is_dir {
                        let mut header = Header::new_gnu();
                        header.set_path(&path_str)?;
                        header.set_size(0);
                        header.set_mode(0o755);
                        header.set_entry_type(EntryType::Directory);
                        header.set_mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX);
                        header.set_uid(0);
                        header.set_gid(0);
                        header.set_cksum();
                        tar.append_data(&mut header, &path_str, io::empty())?;
                    } else {
                        let mut src_file = File::open(src_path)?;
                        let file_size = src_file.metadata()?.len();
                        let mut header = Header::new_gnu();
                        header.set_path(&path_str)?;
                        header.set_size(file_size);
                        header.set_mode(0o644);
                        header.set_entry_type(EntryType::Regular);
                        header.set_mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX);
                        header.set_uid(0);
                        header.set_gid(0);
                        header.set_cksum();
                        tar.append_data(&mut header, &path_str, &mut src_file)?;
                    }

                    let completed = (idx + 1) as u64;
                    context.send_progress(JobProgress {
                        completed_items: completed,
                        total_items,
                        fraction: (completed as f64 / total_items.max(1) as f64).clamp(0.0, 1.0),
                        current_item: Some(path_str),
                    });
                }

                tar.finish()?;
            }
            ArchiveFormat::TarGz => {
                let file = File::create(staging_path)?;
                let buf_writer = BufWriter::new(file);
                let gz = flate2::GzBuilder::new()
                    .mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX as u32)
                    .write(buf_writer, Compression::new(level));
                let mut tar = Builder::new(gz);

                for (idx, (src_path, rel_path, is_dir)) in items.iter().enumerate() {
                    if context.is_cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }

                    let path_str = path_to_archive_path(rel_path, *is_dir);

                    if *is_dir {
                        let mut header = Header::new_gnu();
                        header.set_path(&path_str)?;
                        header.set_size(0);
                        header.set_mode(0o755);
                        header.set_entry_type(EntryType::Directory);
                        header.set_mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX);
                        header.set_uid(0);
                        header.set_gid(0);
                        header.set_cksum();
                        tar.append_data(&mut header, &path_str, io::empty())?;
                    } else {
                        let mut src_file = File::open(src_path)?;
                        let file_size = src_file.metadata()?.len();
                        let mut header = Header::new_gnu();
                        header.set_path(&path_str)?;
                        header.set_size(file_size);
                        header.set_mode(0o644);
                        header.set_entry_type(EntryType::Regular);
                        header.set_mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX);
                        header.set_uid(0);
                        header.set_gid(0);
                        header.set_cksum();
                        tar.append_data(&mut header, &path_str, &mut src_file)?;
                    }

                    let completed = (idx + 1) as u64;
                    context.send_progress(JobProgress {
                        completed_items: completed,
                        total_items,
                        fraction: (completed as f64 / total_items.max(1) as f64).clamp(0.0, 1.0),
                        current_item: Some(path_str),
                    });
                }

                let gz_inner = tar.into_inner()?;
                gz_inner.finish()?;
            }
        }
        Ok(())
    }

    /// Handles `ExtractArchive` operation with strict confinement.
    fn execute_extract(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<(Vec<PathBuf>, Option<i64>), ArchiveError> {
        let options = match &req.options {
            OperationOptions::ExtractArchive(opt) => opt,
            _ => {
                return Err(ArchiveError::Validation(
                    "Invalid options variant for ExtractArchive".to_string(),
                ));
            }
        };

        if req.inputs.is_empty() {
            return Err(ArchiveError::Validation(
                "ExtractArchive requires at least one input archive file".to_string(),
            ));
        }

        let input_path = &req.inputs[0];
        let input_size = fs::metadata(input_path)?.len();

        let dest_dir = if options.destination.is_absolute() {
            options.destination.clone()
        } else {
            std::env::current_dir()?.join(&options.destination)
        };

        // Create staging directory in the parent of destination to prevent EXDEV
        let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let staging_dir = tempfile::Builder::new()
            .prefix(".entropy-extract-")
            .tempdir_in(parent)?;
        let staging_path = staging_dir.path().to_path_buf();

        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut total_uncompressed: u64 = 0;
        let mut files_extracted: u64 = 0;

        // Detect archive type
        let file = File::open(input_path).map_err(ArchiveError::Io)?;
        let mut header_buf = [0u8; 512];
        let mut r = BufReader::new(file);
        let n = r.read(&mut header_buf)?;

        if n >= 4 && (&header_buf[..4] == b"PK\x03\x04" || &header_buf[..4] == b"PK\x05\x06") {
            // ZIP extraction
            let zip_file = File::open(input_path).map_err(ArchiveError::Io)?;
            let mut zip = ZipArchive::new(BufReader::new(zip_file))?;
            if zip.has_duplicate_names() {
                return Err(ArchiveError::Security(
                    "ZIP contains duplicate entry names".to_string(),
                ));
            }
            let total_entries = zip.len() as u64;

            if total_entries > self.limits.max_files {
                return Err(ArchiveError::QuotaExceeded(format!(
                    "Archive entry count ({total_entries}) exceeds max_files limit ({})",
                    self.limits.max_files
                )));
            }

            for i in 0..zip.len() {
                if context.is_cancelled() {
                    return Err(ArchiveError::Cancelled);
                }

                let mut entry = zip.by_index(i)?;
                let entry_name = entry.name()?;
                let safe_rel = validate_entry_path(&entry_name)?;

                // Invariant: Reject duplicate entry paths in archive
                if !seen_paths.insert(safe_rel.clone()) {
                    return Err(ArchiveError::DuplicateEntry(safe_rel));
                }

                // Invariant: Reject symlinks and special devices
                if let Some(mode) = entry.unix_mode() {
                    if (mode & 0o170000) == 0o120000 {
                        return Err(ArchiveError::SymlinkProhibited(safe_rel));
                    }
                    if matches!(mode & 0o170000, 0o020000 | 0o060000 | 0o010000) {
                        return Err(ArchiveError::SpecialDeviceProhibited(safe_rel));
                    }
                }

                let target = staging_path.join(&safe_rel);
                if !target.starts_with(&staging_path) {
                    return Err(ArchiveError::PathTraversal(safe_rel));
                }

                // Invariant: Verify no ancestor in destination is a symlink
                verify_no_parent_symlinks(&staging_path, &safe_rel)?;

                files_extracted += 1;
                if files_extracted > self.limits.max_files {
                    return Err(ArchiveError::QuotaExceeded(format!(
                        "Exceeded max_files limit of {}",
                        self.limits.max_files
                    )));
                }

                if entry.is_dir() {
                    fs::create_dir_all(&target)?;
                } else {
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }

                    // Invariant: Prohibit overwrite
                    let mut out_file = match OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                    {
                        Ok(f) => f,
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(ArchiveError::Overwrite(safe_rel));
                        }
                        Err(e) => return Err(ArchiveError::Io(e)),
                    };

                    let compressed_size = entry.compressed_size();
                    let mut entry_bytes = 0u64;
                    let mut buffer = [0u8; 64 * 1024];

                    loop {
                        if context.is_cancelled() {
                            return Err(ArchiveError::Cancelled);
                        }
                        let n = entry.read(&mut buffer)?;
                        if n == 0 {
                            break;
                        }
                        entry_bytes += n as u64;
                        total_uncompressed += n as u64;

                        if entry_bytes > self.limits.max_entry_bytes {
                            return Err(ArchiveError::QuotaExceeded(format!(
                                "Entry '{}' exceeded single entry size limit of {} bytes",
                                safe_rel.display(),
                                self.limits.max_entry_bytes
                            )));
                        }
                        if total_uncompressed > self.limits.max_total_bytes {
                            return Err(ArchiveError::QuotaExceeded(format!(
                                "Total uncompressed size exceeded limit of {} bytes",
                                self.limits.max_total_bytes
                            )));
                        }
                        if entry_bytes >= self.limits.min_ratio_threshold_bytes {
                            if compressed_size == 0 {
                                return Err(ArchiveError::QuotaExceeded(
                                    "Infinite compression ratio with non-empty payload".to_string(),
                                ));
                            }
                            let ratio = entry_bytes as f64 / compressed_size as f64;
                            if ratio > self.limits.max_ratio {
                                return Err(ArchiveError::QuotaExceeded(format!(
                                    "Compression ratio {ratio:.1}:1 for '{}' exceeds ceiling of {}:1",
                                    safe_rel.display(),
                                    self.limits.max_ratio
                                )));
                            }
                        }

                        out_file.write_all(&buffer[..n])?;
                    }

                    // Mask POSIX permissions
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = entry.unix_mode().unwrap_or(0o644);
                        let safe_mode = if (mode & 0o111) != 0 { 0o755 } else { 0o644 };
                        let _ = fs::set_permissions(&target, fs::Permissions::from_mode(safe_mode));
                    }
                }

                context.send_progress(JobProgress {
                    completed_items: files_extracted,
                    total_items: total_entries,
                    fraction: (files_extracted as f64 / total_entries.max(1) as f64)
                        .clamp(0.0, 1.0),
                    current_item: Some(safe_rel.display().to_string()),
                });
            }
        } else if n >= 2 && &header_buf[..2] == b"\x1f\x8b" {
            // GZIP stream: determine if TAR.GZ or single file
            let gz_file = File::open(input_path).map_err(ArchiveError::Io)?;
            let mut gz = GzDecoder::new(BufReader::new(gz_file));
            let mut peek_tar = [0u8; 512];
            let read_tar = gz.read(&mut peek_tar).unwrap_or(0);
            let is_tar = read_tar >= 262 && &peek_tar[257..262] == b"ustar";

            if is_tar {
                // TAR.GZ extraction
                let gz_file2 = File::open(input_path).map_err(ArchiveError::Io)?;
                let (mut counting_reader, counter) = CountingReader::new(BufReader::new(gz_file2));
                let gz2 = GzDecoder::new(&mut counting_reader);
                let mut tar = Archive::new(gz2);

                for entry in tar.entries()? {
                    if context.is_cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }

                    let mut entry = entry?;
                    let safe_rel = validate_entry_path(&entry.path()?.to_string_lossy())?;

                    if !seen_paths.insert(safe_rel.clone()) {
                        return Err(ArchiveError::DuplicateEntry(safe_rel));
                    }

                    match entry.header().entry_type() {
                        EntryType::Symlink => {
                            return Err(ArchiveError::SymlinkProhibited(safe_rel));
                        }
                        EntryType::Link => {
                            return Err(ArchiveError::HardlinkProhibited(safe_rel));
                        }
                        EntryType::Char | EntryType::Block | EntryType::Fifo => {
                            return Err(ArchiveError::SpecialDeviceProhibited(safe_rel));
                        }
                        EntryType::Directory => {
                            let target = staging_path.join(&safe_rel);
                            if !target.starts_with(&staging_path) {
                                return Err(ArchiveError::PathTraversal(safe_rel));
                            }
                            verify_no_parent_symlinks(&staging_path, &safe_rel)?;
                            fs::create_dir_all(&target)?;
                        }
                        EntryType::Regular | EntryType::Continuous => {
                            let target = staging_path.join(&safe_rel);
                            if !target.starts_with(&staging_path) {
                                return Err(ArchiveError::PathTraversal(safe_rel));
                            }
                            verify_no_parent_symlinks(&staging_path, &safe_rel)?;

                            files_extracted += 1;
                            if files_extracted > self.limits.max_files {
                                return Err(ArchiveError::QuotaExceeded(format!(
                                    "Exceeded max_files limit of {}",
                                    self.limits.max_files
                                )));
                            }

                            if let Some(p) = target.parent() {
                                fs::create_dir_all(p)?;
                            }

                            let mut out_file = match OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&target)
                            {
                                Ok(f) => f,
                                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                                    return Err(ArchiveError::Overwrite(safe_rel));
                                }
                                Err(e) => return Err(ArchiveError::Io(e)),
                            };

                            let mut entry_bytes = 0u64;
                            let mut buffer = [0u8; 64 * 1024];

                            loop {
                                if context.is_cancelled() {
                                    return Err(ArchiveError::Cancelled);
                                }
                                let n = entry.read(&mut buffer)?;
                                if n == 0 {
                                    break;
                                }
                                entry_bytes += n as u64;
                                total_uncompressed += n as u64;

                                if entry_bytes > self.limits.max_entry_bytes {
                                    return Err(ArchiveError::QuotaExceeded(format!(
                                        "Entry '{}' exceeded single entry size limit of {} bytes",
                                        safe_rel.display(),
                                        self.limits.max_entry_bytes
                                    )));
                                }
                                if total_uncompressed > self.limits.max_total_bytes {
                                    return Err(ArchiveError::QuotaExceeded(format!(
                                        "Total uncompressed size exceeded limit of {} bytes",
                                        self.limits.max_total_bytes
                                    )));
                                }

                                if total_uncompressed >= self.limits.min_ratio_threshold_bytes {
                                    let compressed = counter.load(Ordering::Relaxed);
                                    if compressed > 0 {
                                        let ratio = total_uncompressed as f64 / compressed as f64;
                                        if ratio > self.limits.max_ratio {
                                            return Err(ArchiveError::QuotaExceeded(format!(
                                                "Compression ratio {ratio:.1}:1 exceeds ceiling of {}:1",
                                                self.limits.max_ratio
                                            )));
                                        }
                                    }
                                }

                                out_file.write_all(&buffer[..n])?;
                            }

                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let mode = entry.header().mode().unwrap_or(0o644);
                                let safe_mode = if (mode & 0o111) != 0 { 0o755 } else { 0o644 };
                                let _ = fs::set_permissions(
                                    &target,
                                    fs::Permissions::from_mode(safe_mode),
                                );
                            }
                        }
                        other => {
                            return Err(ArchiveError::Security(format!(
                                "Unsupported entry type in TAR: {other:?}"
                            )));
                        }
                    }
                }
            } else {
                // Standalone GZIP extraction
                let gz_file3 = File::open(input_path).map_err(ArchiveError::Io)?;
                let (mut counting_reader, counter) = CountingReader::new(BufReader::new(gz_file3));
                let mut gz3 = GzDecoder::new(&mut counting_reader);

                let member_name = gz3
                    .header()
                    .and_then(|h| h.filename())
                    .and_then(|f| std::str::from_utf8(f).ok())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        let file_stem = input_path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("extracted_file");
                        file_stem.to_string()
                    });

                let safe_rel = validate_entry_path(&member_name)?;
                seen_paths.insert(safe_rel.clone());

                let target = staging_path.join(&safe_rel);
                if !target.starts_with(&staging_path) {
                    return Err(ArchiveError::PathTraversal(safe_rel));
                }
                verify_no_parent_symlinks(&staging_path, &safe_rel)?;

                if let Some(p) = target.parent() {
                    fs::create_dir_all(p)?;
                }

                let mut out_file = match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        return Err(ArchiveError::Overwrite(safe_rel));
                    }
                    Err(e) => return Err(ArchiveError::Io(e)),
                };

                let mut buffer = [0u8; 64 * 1024];
                let mut entry_bytes = 0u64;

                loop {
                    if context.is_cancelled() {
                        return Err(ArchiveError::Cancelled);
                    }
                    let n = gz3.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    entry_bytes += n as u64;
                    total_uncompressed += n as u64;

                    if entry_bytes > self.limits.max_entry_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "GZIP entry exceeded single entry size limit of {} bytes",
                            self.limits.max_entry_bytes
                        )));
                    }
                    if total_uncompressed > self.limits.max_total_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Total uncompressed size exceeded limit of {} bytes",
                            self.limits.max_total_bytes
                        )));
                    }

                    if total_uncompressed >= self.limits.min_ratio_threshold_bytes {
                        let compressed = counter.load(Ordering::Relaxed);
                        if compressed > 0 {
                            let ratio = total_uncompressed as f64 / compressed as f64;
                            if ratio > self.limits.max_ratio {
                                return Err(ArchiveError::QuotaExceeded(format!(
                                    "Compression ratio {ratio:.1}:1 exceeds ceiling of {}:1",
                                    self.limits.max_ratio
                                )));
                            }
                        }
                    }

                    out_file.write_all(&buffer[..n])?;
                }
            }
        } else if n >= 7 && is_rar_header(&header_buf[..n]) {
            self.extract_rar(
                input_path,
                &staging_path,
                &mut seen_paths,
                &mut files_extracted,
                &mut total_uncompressed,
                context,
            )?;
        } else {
            // Raw TAR extraction
            let tar_file = File::open(input_path).map_err(ArchiveError::Io)?;
            let mut tar = Archive::new(BufReader::new(tar_file));

            for entry in tar.entries()? {
                if context.is_cancelled() {
                    return Err(ArchiveError::Cancelled);
                }

                let mut entry = entry?;
                let safe_rel = validate_entry_path(&entry.path()?.to_string_lossy())?;

                if !seen_paths.insert(safe_rel.clone()) {
                    return Err(ArchiveError::DuplicateEntry(safe_rel));
                }

                match entry.header().entry_type() {
                    EntryType::Symlink => {
                        return Err(ArchiveError::SymlinkProhibited(safe_rel));
                    }
                    EntryType::Link => {
                        return Err(ArchiveError::HardlinkProhibited(safe_rel));
                    }
                    EntryType::Char | EntryType::Block | EntryType::Fifo => {
                        return Err(ArchiveError::SpecialDeviceProhibited(safe_rel));
                    }
                    EntryType::Directory => {
                        let target = staging_path.join(&safe_rel);
                        if !target.starts_with(&staging_path) {
                            return Err(ArchiveError::PathTraversal(safe_rel));
                        }
                        verify_no_parent_symlinks(&staging_path, &safe_rel)?;
                        fs::create_dir_all(&target)?;
                    }
                    EntryType::Regular | EntryType::Continuous => {
                        let target = staging_path.join(&safe_rel);
                        if !target.starts_with(&staging_path) {
                            return Err(ArchiveError::PathTraversal(safe_rel));
                        }
                        verify_no_parent_symlinks(&staging_path, &safe_rel)?;

                        files_extracted += 1;
                        if files_extracted > self.limits.max_files {
                            return Err(ArchiveError::QuotaExceeded(format!(
                                "Exceeded max_files limit of {}",
                                self.limits.max_files
                            )));
                        }

                        if let Some(p) = target.parent() {
                            fs::create_dir_all(p)?;
                        }

                        let mut out_file = match OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&target)
                        {
                            Ok(f) => f,
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                                return Err(ArchiveError::Overwrite(safe_rel));
                            }
                            Err(e) => return Err(ArchiveError::Io(e)),
                        };

                        let mut entry_bytes = 0u64;
                        let mut buffer = [0u8; 64 * 1024];

                        loop {
                            if context.is_cancelled() {
                                return Err(ArchiveError::Cancelled);
                            }
                            let n = entry.read(&mut buffer)?;
                            if n == 0 {
                                break;
                            }
                            entry_bytes += n as u64;
                            total_uncompressed += n as u64;

                            if entry_bytes > self.limits.max_entry_bytes {
                                return Err(ArchiveError::QuotaExceeded(format!(
                                    "Entry '{}' exceeded single entry size limit of {} bytes",
                                    safe_rel.display(),
                                    self.limits.max_entry_bytes
                                )));
                            }
                            if total_uncompressed > self.limits.max_total_bytes {
                                return Err(ArchiveError::QuotaExceeded(format!(
                                    "Total uncompressed size exceeded limit of {} bytes",
                                    self.limits.max_total_bytes
                                )));
                            }

                            out_file.write_all(&buffer[..n])?;
                        }

                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let mode = entry.header().mode().unwrap_or(0o644);
                            let safe_mode = if (mode & 0o111) != 0 { 0o755 } else { 0o644 };
                            let _ =
                                fs::set_permissions(&target, fs::Permissions::from_mode(safe_mode));
                        }
                    }
                    other => {
                        return Err(ArchiveError::Security(format!(
                            "Unsupported entry type in TAR: {other:?}"
                        )));
                    }
                }
            }
        }

        // Publish the entire extraction atomically. Merging into an existing
        // directory cannot be made race-free without a filesystem transaction.
        if dest_dir.exists() {
            return Err(ArchiveError::Overwrite(dest_dir));
        }
        fs::rename(&staging_path, &dest_dir)?;
        let _ = staging_dir.into_path(); // Disarm auto-deletion after publication.

        let size_delta = Some(total_uncompressed as i64 - input_size as i64);
        Ok((vec![dest_dir], size_delta))
    }

    /// Handles `Convert` operation for archives (ZIP, TAR, GZIP, and RAR inputs).
    fn execute_convert(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<(Vec<PathBuf>, Option<i64>), ArchiveError> {
        let options = match &req.options {
            OperationOptions::Convert(opt) => opt,
            _ => {
                return Err(ArchiveError::Validation(
                    "Invalid options variant for Convert".to_string(),
                ));
            }
        };

        let target_format = match options.format {
            ConvertFormat::Zip => ArchiveFormat::Zip,
            ConvertFormat::Tar => ArchiveFormat::Tar,
            ConvertFormat::TarGz => ArchiveFormat::TarGz,
            other => {
                return Err(ArchiveError::Validation(format!(
                    "Unsupported archive conversion target format: {other:?}"
                )));
            }
        };

        if req.inputs.is_empty() {
            return Err(ArchiveError::Validation(
                "Convert requires at least one input archive file".to_string(),
            ));
        }

        let target_ext = match target_format {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
        };

        let mut published_outputs = Vec::new();
        let mut total_size_delta = 0i64;

        for input in &req.inputs {
            if context.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }

            let input_size = fs::metadata(input)?.len();

            let abs_dest = resolve_archive_convert_destination(input, &req.output, target_ext)?;
            if let Some(parent) = abs_dest.parent() {
                fs::create_dir_all(parent)?;
            }

            let mut tx =
                OutputTransaction::new_with_source(&abs_dest, input, req.output.collision)?;
            let staging_path = tx.staging_path().to_path_buf();

            let parent_dest = abs_dest.parent().unwrap_or_else(|| Path::new("."));
            let temp_parent = tempfile::Builder::new()
                .prefix(".entropy-convert-")
                .tempdir_in(parent_dest)?;
            let extracted_dir = temp_parent.path().join("extracted");

            let extract_req = JobRequest {
                id: entropy_core::jobs::JobId::new(),
                operation: OperationId::ExtractArchive,
                inputs: vec![input.clone()],
                output: req.output.clone(),
                options: OperationOptions::ExtractArchive(
                    entropy_core::jobs::ExtractArchiveOptions {
                        destination: extracted_dir.clone(),
                    },
                ),
            };
            self.execute_extract(&extract_req, context)?;

            let mut items = Vec::new();
            for entry in WalkDir::new(&extracted_dir).follow_links(false) {
                let entry = entry.map_err(io::Error::other)?;
                let rel = match entry.path().strip_prefix(&extracted_dir) {
                    Ok(r) if r.as_os_str().is_empty() => continue,
                    Ok(r) => r.to_path_buf(),
                    Err(_) => continue,
                };
                let meta = entry
                    .metadata()
                    .map_err(|e| ArchiveError::Io(io::Error::other(e)))?;
                items.push((entry.path().to_path_buf(), rel, meta.is_dir()));
            }

            items.sort_by(|a, b| a.1.cmp(&b.1));

            self.write_archive_items(
                &items,
                &staging_path,
                target_format,
                DEFAULT_COMPRESSION_LEVEL,
                context,
            )?;

            let validator = ArchiveOutputValidator {
                format: target_format,
            };
            let published_path = tx.commit(&validator)?;

            let output_size = fs::metadata(&published_path)?.len();
            total_size_delta += output_size as i64 - input_size as i64;
            published_outputs.push(published_path);
        }

        Ok((published_outputs, Some(total_size_delta)))
    }

    fn extract_rar(
        &self,
        input_path: &Path,
        staging_path: &Path,
        seen_paths: &mut HashSet<PathBuf>,
        files_extracted: &mut u64,
        total_uncompressed: &mut u64,
        context: &JobContext,
    ) -> Result<(), ArchiveError> {
        let mut file = File::open(input_path).map_err(ArchiveError::Io)?;
        let file_len = file.metadata()?.len();

        let mut sig8 = [0u8; 8];
        let bytes_read = file.read(&mut sig8).map_err(ArchiveError::Io)?;
        if bytes_read < 7 || !sig8[..7].starts_with(b"Rar!\x1a\x07") {
            return Err(ArchiveError::Security(
                "invalid RAR header signature".to_string(),
            ));
        }
        let is_rar5 = bytes_read >= 8 && sig8[6] == 0x01;
        file.seek(SeekFrom::Start(if is_rar5 { 8 } else { 7 }))
            .map_err(ArchiveError::Io)?;

        if is_rar5 {
            return self.extract_rar5(
                &mut file,
                staging_path,
                seen_paths,
                files_extracted,
                total_uncompressed,
                context,
            );
        }

        let mut cur_pos = 7u64;
        while cur_pos + 7 <= file_len {
            if context.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }

            let mut header_base = [0u8; 7];
            if file.read_exact(&mut header_base).is_err() {
                break;
            }

            let block_type = header_base[2];
            let flags = u16::from_le_bytes([header_base[3], header_base[4]]);
            let head_size = u16::from_le_bytes([header_base[5], header_base[6]]) as u64;

            if head_size < 7 {
                break;
            }

            let mut add_size = 0u64;
            let mut head_read = 7u64;

            if block_type != 0x74 && (flags & 0x8000) != 0 && head_size >= 11 {
                let mut add_buf = [0u8; 4];
                file.read_exact(&mut add_buf).map_err(ArchiveError::Io)?;
                add_size = u32::from_le_bytes(add_buf) as u64;
                head_read += 4;
            }

            if block_type == 0x7B {
                break;
            }

            if block_type == 0x74 && head_size >= 32 {
                let mut fh = [0u8; 25];
                file.read_exact(&mut fh).map_err(ArchiveError::Io)?;
                head_read += 25;

                let mut pack_size = u32::from_le_bytes([fh[0], fh[1], fh[2], fh[3]]) as u64;
                let mut unp_size = u32::from_le_bytes([fh[4], fh[5], fh[6], fh[7]]) as u64;
                let method = fh[18];
                let name_size = u16::from_le_bytes([fh[19], fh[20]]) as usize;
                let file_attr = u32::from_le_bytes([fh[21], fh[22], fh[23], fh[24]]);

                if (flags & 0x0100) != 0 && head_size >= head_read + 8 {
                    let mut high = [0u8; 8];
                    file.read_exact(&mut high).map_err(ArchiveError::Io)?;
                    head_read += 8;
                    let high_pack = u32::from_le_bytes([high[0], high[1], high[2], high[3]]) as u64;
                    let high_unp = u32::from_le_bytes([high[4], high[5], high[6], high[7]]) as u64;
                    pack_size |= high_pack << 32;
                    unp_size |= high_unp << 32;
                }

                if add_size > 0 && pack_size == 0 {
                    pack_size = add_size;
                }

                let name_len = name_size.min(1024);
                let mut name_buf = vec![0u8; name_len];
                file.read_exact(&mut name_buf).map_err(ArchiveError::Io)?;
                head_read += name_len as u64;

                let filename = String::from_utf8_lossy(&name_buf).replace('\\', "/");

                if head_size > head_read {
                    let skip = head_size - head_read;
                    io::copy(&mut (&mut file).take(skip), &mut io::sink())?;
                }

                let is_dir = (file_attr & 0x10) != 0
                    || (flags & 0x00E0) == 0x00E0
                    || filename.ends_with('/');
                let safe_rel = validate_entry_path(&filename)?;

                if !seen_paths.insert(safe_rel.clone()) {
                    return Err(ArchiveError::DuplicateEntry(safe_rel));
                }

                let target = staging_path.join(&safe_rel);
                if !target.starts_with(staging_path) {
                    return Err(ArchiveError::PathTraversal(safe_rel));
                }
                verify_no_parent_symlinks(staging_path, &safe_rel)?;

                if is_dir {
                    fs::create_dir_all(&target)?;
                } else {
                    *files_extracted += 1;
                    if *files_extracted > self.limits.max_files {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Exceeded max_files limit of {}",
                            self.limits.max_files
                        )));
                    }

                    if unp_size > self.limits.max_entry_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Entry exceeds max_entry_bytes ({unp_size} > {})",
                            self.limits.max_entry_bytes
                        )));
                    }

                    *total_uncompressed = total_uncompressed.saturating_add(unp_size);
                    if *total_uncompressed > self.limits.max_total_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Total extracted exceeds max_total_bytes ({total_uncompressed} > {})",
                            self.limits.max_total_bytes
                        )));
                    }

                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }

                    let mut out_file = match OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                    {
                        Ok(f) => f,
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(ArchiveError::Overwrite(safe_rel));
                        }
                        Err(e) => return Err(ArchiveError::Io(e)),
                    };

                    if method == 0x30 {
                        let mut take_reader = (&mut file).take(pack_size);
                        io::copy(&mut take_reader, &mut out_file)?;
                    } else {
                        io::copy(&mut (&mut file).take(pack_size), &mut io::sink())?;
                        return Err(ArchiveError::Security(format!(
                            "RAR entry {} uses compressed method {:#x}; only stored entries supported",
                            safe_rel.display(),
                            method
                        )));
                    }
                }

                cur_pos += head_size + pack_size;
            } else {
                let skip_head = head_size.saturating_sub(head_read);
                if skip_head > 0 {
                    io::copy(&mut (&mut file).take(skip_head), &mut io::sink())?;
                }
                if add_size > 0 {
                    io::copy(&mut (&mut file).take(add_size), &mut io::sink())?;
                }
                cur_pos += head_size + add_size;
            }
        }

        Ok(())
    }

    fn extract_rar5(
        &self,
        file: &mut File,
        staging_path: &Path,
        seen_paths: &mut HashSet<PathBuf>,
        files_extracted: &mut u64,
        total_uncompressed: &mut u64,
        context: &JobContext,
    ) -> Result<(), ArchiveError> {
        let mut crc_buf = [0u8; 4];
        while let Ok(()) = file.read_exact(&mut crc_buf) {
            if context.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }

            let head_size = match read_rar_vint(file) {
                Ok(v) => v,
                Err(_) => break,
            };
            if head_size == 0 {
                break;
            }

            let mut head_bytes = vec![0u8; head_size as usize];
            file.read_exact(&mut head_bytes).map_err(ArchiveError::Io)?;

            let mut cur = Cursor::new(&head_bytes);
            let head_type = match read_rar_vint(&mut cur) {
                Ok(v) => v,
                Err(_) => break,
            };
            let flags = match read_rar_vint(&mut cur) {
                Ok(v) => v,
                Err(_) => break,
            };

            let mut data_size = 0u64;
            if (flags & 0x0001) != 0 {
                let _extra_size = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                let ds = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                data_size = ds;
            }

            if head_type == 5 {
                break;
            }

            if head_type == 2 {
                let file_flags = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                let unp_size = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                let _attributes = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;

                if (file_flags & 0x0002) != 0 {
                    let mut mtime_buf = [0u8; 4];
                    let _ = cur.read_exact(&mut mtime_buf);
                }
                if (file_flags & 0x0004) != 0 {
                    let mut crc_data = [0u8; 4];
                    let _ = cur.read_exact(&mut crc_data);
                }

                let comp_info = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                let method = (comp_info & 0x07) as u8;

                let _host_os = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                let name_len = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;

                let mut name_buf = vec![0u8; name_len as usize];
                cur.read_exact(&mut name_buf).map_err(ArchiveError::Io)?;
                let filename = String::from_utf8_lossy(&name_buf).replace('\\', "/");

                let is_dir = (file_flags & 0x0001) != 0 || filename.ends_with('/');
                let safe_rel = validate_entry_path(&filename)?;

                if !seen_paths.insert(safe_rel.clone()) {
                    return Err(ArchiveError::DuplicateEntry(safe_rel));
                }

                let target = staging_path.join(&safe_rel);
                if !target.starts_with(staging_path) {
                    return Err(ArchiveError::PathTraversal(safe_rel));
                }
                verify_no_parent_symlinks(staging_path, &safe_rel)?;

                if is_dir {
                    fs::create_dir_all(&target)?;
                } else {
                    *files_extracted += 1;
                    if *files_extracted > self.limits.max_files {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Exceeded max_files limit of {}",
                            self.limits.max_files
                        )));
                    }

                    if unp_size > self.limits.max_entry_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Entry exceeds max_entry_bytes ({unp_size} > {})",
                            self.limits.max_entry_bytes
                        )));
                    }

                    *total_uncompressed = total_uncompressed.saturating_add(unp_size);
                    if *total_uncompressed > self.limits.max_total_bytes {
                        return Err(ArchiveError::QuotaExceeded(format!(
                            "Total extracted exceeds max_total_bytes ({total_uncompressed} > {})",
                            self.limits.max_total_bytes
                        )));
                    }

                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p)?;
                    }

                    let mut out_file = match OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                    {
                        Ok(f) => f,
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(ArchiveError::Overwrite(safe_rel));
                        }
                        Err(e) => return Err(ArchiveError::Io(e)),
                    };

                    if method == 0 {
                        let mut take_reader = file.take(data_size);
                        io::copy(&mut take_reader, &mut out_file)?;
                    } else {
                        io::copy(&mut file.take(data_size), &mut io::sink())?;
                        return Err(ArchiveError::Security(format!(
                            "RAR5 entry {} uses compressed method {method}; only stored entries supported",
                            safe_rel.display()
                        )));
                    }
                }
            } else if data_size > 0 {
                io::copy(&mut file.take(data_size), &mut io::sink())?;
            }
        }

        Ok(())
    }

    fn inspect_rar_cancellable(
        &self,
        path: &Path,
        total_compressed_bytes: u64,
        cancellation: Option<&CancellationToken>,
    ) -> Result<ArchiveInspection, ArchiveError> {
        let mut file = File::open(path).map_err(ArchiveError::Io)?;
        let file_len = file.metadata()?.len();

        let mut sig8 = [0u8; 8];
        let bytes_read = file.read(&mut sig8).map_err(ArchiveError::Io)?;
        if bytes_read < 7 || !sig8[..7].starts_with(b"Rar!\x1a\x07") {
            return Err(ArchiveError::Security("invalid RAR signature".to_string()));
        }
        let is_rar5 = bytes_read >= 8 && sig8[6] == 0x01;
        file.seek(SeekFrom::Start(if is_rar5 { 8 } else { 7 }))
            .map_err(ArchiveError::Io)?;
        let mut entries = Vec::new();
        let mut total_uncompressed_bytes = 0u64;

        if is_rar5 {
            let mut crc_buf = [0u8; 4];
            while let Ok(()) = file.read_exact(&mut crc_buf) {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ArchiveError::Cancelled);
                }
                let head_size = match read_rar_vint(&mut file) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                if head_size == 0 {
                    break;
                }
                let mut head_bytes = vec![0u8; head_size as usize];
                file.read_exact(&mut head_bytes).map_err(ArchiveError::Io)?;

                let mut cur = Cursor::new(&head_bytes);
                let head_type = match read_rar_vint(&mut cur) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let flags = match read_rar_vint(&mut cur) {
                    Ok(v) => v,
                    Err(_) => break,
                };

                let mut data_size = 0u64;
                if (flags & 0x0001) != 0 {
                    let _extra_size = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    let ds = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    data_size = ds;
                }

                if head_type == 5 {
                    break;
                }
                if head_type == 2 {
                    let file_flags = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    let unp_size = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    let _attributes = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    if (file_flags & 0x0002) != 0 {
                        let mut mtime_buf = [0u8; 4];
                        let _ = cur.read_exact(&mut mtime_buf);
                    }
                    if (file_flags & 0x0004) != 0 {
                        let mut crc_data = [0u8; 4];
                        let _ = cur.read_exact(&mut crc_data);
                    }
                    let _comp_info = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    let _host_os = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;
                    let name_len = read_rar_vint(&mut cur).map_err(ArchiveError::Io)?;

                    let mut name_buf = vec![0u8; name_len as usize];
                    cur.read_exact(&mut name_buf).map_err(ArchiveError::Io)?;
                    let name = String::from_utf8_lossy(&name_buf).replace('\\', "/");

                    total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(unp_size);
                    enforce_inspection_limits(
                        &self.limits,
                        entries.len() as u64 + 1,
                        unp_size,
                        total_uncompressed_bytes,
                        total_compressed_bytes,
                        true,
                    )?;

                    entries.push(ArchiveEntryInfo {
                        name,
                        uncompressed_size: unp_size,
                        compressed_size: Some(data_size),
                        is_dir: (file_flags & 0x0001) != 0,
                        mode: None,
                    });
                }

                if data_size > 0 {
                    io::copy(&mut (&mut file).take(data_size), &mut io::sink())?;
                }
            }
        } else {
            let mut cur_pos = 7u64;
            while cur_pos + 7 <= file_len {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ArchiveError::Cancelled);
                }
                let mut header_base = [0u8; 7];
                if file.read_exact(&mut header_base).is_err() {
                    break;
                }

                let block_type = header_base[2];
                let flags = u16::from_le_bytes([header_base[3], header_base[4]]);
                let head_size = u16::from_le_bytes([header_base[5], header_base[6]]) as u64;

                if head_size < 7 {
                    break;
                }

                let mut add_size = 0u64;
                let mut head_read = 7u64;

                if block_type != 0x74 && (flags & 0x8000) != 0 && head_size >= 11 {
                    let mut add_buf = [0u8; 4];
                    file.read_exact(&mut add_buf).map_err(ArchiveError::Io)?;
                    add_size = u32::from_le_bytes(add_buf) as u64;
                    head_read += 4;
                }

                if block_type == 0x7B {
                    break;
                }

                if block_type == 0x74 && head_size >= 32 {
                    let mut fh = [0u8; 25];
                    file.read_exact(&mut fh).map_err(ArchiveError::Io)?;
                    head_read += 25;

                    let mut pack_size = u32::from_le_bytes([fh[0], fh[1], fh[2], fh[3]]) as u64;
                    let mut unp_size = u32::from_le_bytes([fh[4], fh[5], fh[6], fh[7]]) as u64;
                    let name_size = u16::from_le_bytes([fh[19], fh[20]]) as usize;
                    let file_attr = u32::from_le_bytes([fh[21], fh[22], fh[23], fh[24]]);

                    if (flags & 0x0100) != 0 && head_size >= head_read + 8 {
                        let mut high = [0u8; 8];
                        file.read_exact(&mut high).map_err(ArchiveError::Io)?;
                        head_read += 8;
                        let high_pack =
                            u32::from_le_bytes([high[0], high[1], high[2], high[3]]) as u64;
                        let high_unp =
                            u32::from_le_bytes([high[4], high[5], high[6], high[7]]) as u64;
                        pack_size |= high_pack << 32;
                        unp_size |= high_unp << 32;
                    }

                    if add_size > 0 && pack_size == 0 {
                        pack_size = add_size;
                    }

                    let name_len = name_size.min(1024);
                    let mut name_buf = vec![0u8; name_len];
                    file.read_exact(&mut name_buf).map_err(ArchiveError::Io)?;
                    head_read += name_len as u64;
                    let name = String::from_utf8_lossy(&name_buf).replace('\\', "/");

                    if head_size > head_read {
                        let skip = head_size - head_read;
                        io::copy(&mut (&mut file).take(skip), &mut io::sink())?;
                    }

                    total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(unp_size);
                    enforce_inspection_limits(
                        &self.limits,
                        entries.len() as u64 + 1,
                        unp_size,
                        total_uncompressed_bytes,
                        total_compressed_bytes,
                        true,
                    )?;

                    entries.push(ArchiveEntryInfo {
                        name,
                        uncompressed_size: unp_size,
                        compressed_size: Some(pack_size),
                        is_dir: (file_attr & 0x10) != 0 || (flags & 0x00E0) == 0x00E0,
                        mode: None,
                    });

                    if pack_size > 0 {
                        io::copy(&mut (&mut file).take(pack_size), &mut io::sink())?;
                    }
                    cur_pos += head_size + pack_size;
                } else {
                    let skip_head = head_size.saturating_sub(head_read);
                    if skip_head > 0 {
                        io::copy(&mut (&mut file).take(skip_head), &mut io::sink())?;
                    }
                    if add_size > 0 {
                        io::copy(&mut (&mut file).take(add_size), &mut io::sink())?;
                    }
                    cur_pos += head_size + add_size;
                }
            }
        }

        Ok(ArchiveInspection {
            format: ArchiveFormat::Zip,
            entry_count: entries.len() as u64,
            total_uncompressed_bytes,
            total_compressed_bytes,
            entries,
        })
    }

    /// Handles `Inspect` operation.
    fn execute_inspect(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<(Vec<PathBuf>, Option<i64>), ArchiveError> {
        let total_inputs = req.inputs.len() as u64;

        for (idx, input) in req.inputs.iter().enumerate() {
            if context.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }

            let _inspection =
                self.inspect_archive_cancellable(input, Some(&context.cancellation))?;

            let completed = (idx + 1) as u64;
            context.send_progress(JobProgress {
                completed_items: completed,
                total_items: total_inputs,
                fraction: (completed as f64 / total_inputs.max(1) as f64).clamp(0.0, 1.0),
                current_item: Some(input.display().to_string()),
            });
        }

        Ok((Vec::new(), None))
    }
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
            Ok(Ok((outputs, size_delta))) => JobResult {
                id: job_id,
                status: JobStatus::Completed,
                outputs,
                errors: Vec::new(),
                duration_ms,
                size_delta,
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

/// Helper function to resolve the target destination path for `CreateArchive`.
fn resolve_create_archive_destination(
    req: &JobRequest,
    format: ArchiveFormat,
) -> Result<PathBuf, ArchiveError> {
    let ext = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::Tar => "tar",
        ArchiveFormat::TarGz => "tar.gz",
    };

    let base_stem = if req.inputs.len() == 1 {
        let input = &req.inputs[0];
        input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("archive")
            .to_string()
    } else {
        "archive".to_string()
    };

    let file_name = format!(
        "{}{}{}.{}",
        req.output.naming.prefix, base_stem, req.output.naming.suffix, ext
    );

    let dest = match &req.output.location {
        OutputLocation::Directory(dir) => {
            if dir.as_os_str().is_empty() {
                return Err(ArchiveError::Validation(
                    "Output directory cannot be empty".to_string(),
                ));
            }
            dir.join(file_name)
        }
        OutputLocation::SameDirectory => {
            let parent = if !req.inputs.is_empty() {
                req.inputs[0]
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf()
            } else {
                PathBuf::from(".")
            };
            parent.join(file_name)
        }
    };

    let abs_dest = if dest.is_absolute() {
        dest
    } else {
        std::env::current_dir()?.join(dest)
    };

    Ok(abs_dest)
}

fn is_rar_header(buf: &[u8]) -> bool {
    buf.starts_with(b"Rar!\x1a\x07")
}

fn read_rar_vint<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut val = 0u64;
    let mut shift = 0;
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        let byte = b[0];
        val |= ((byte & 0x7F) as u64) << shift;
        if (byte & 0x80) == 0 {
            break;
        }
        shift += 7;
        if shift > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "vint overflow"));
        }
    }
    Ok(val)
}

fn resolve_archive_convert_destination(
    input: &Path,
    output: &OutputSpec,
    target_ext: &str,
) -> Result<PathBuf, ArchiveError> {
    let parent = match &output.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| {
                ArchiveError::Validation(format!("Input has no parent: {}", input.display()))
            })?
            .to_path_buf(),
        OutputLocation::Directory(dir) => dir.clone(),
    };

    let filename = input
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("archive");
    let filename_lower = filename.to_ascii_lowercase();
    let stem = if filename_lower.ends_with(".tar.gz") {
        filename[..filename.len() - 7].to_string()
    } else if filename_lower.ends_with(".tgz") {
        filename[..filename.len() - 4].to_string()
    } else if let Some(idx) = filename.rfind('.') {
        filename[..idx].to_string()
    } else {
        filename.to_string()
    };

    let file_name = format!(
        "{}{}{}.{}",
        output.naming.prefix, stem, output.naming.suffix, target_ext
    );
    let dest = parent.join(file_name);
    let abs_dest = if dest.is_absolute() {
        dest
    } else {
        std::env::current_dir()?.join(dest)
    };

    Ok(abs_dest)
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{
        CollisionPolicy, CreateArchiveOptions, ExtractArchiveOptions, JobId, OutputNaming,
        OutputSpec,
    };
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn test_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    fn sample_spec(dest_dir: &Path) -> OutputSpec {
        OutputSpec {
            location: OutputLocation::Directory(dest_dir.to_path_buf()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        }
    }

    // -----------------------------------------------------------------------
    // Round Trip Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_zip_round_trip() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("source");
        fs::create_dir_all(src_dir.join("sub")).unwrap();
        fs::write(src_dir.join("file1.txt"), b"Hello Zip Roundtrip 1").unwrap();
        fs::write(src_dir.join("sub/file2.txt"), b"Nested Zip Content").unwrap();

        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        // 1. Create Archive
        let create_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };

        let res = backend.execute(create_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let archive_path = &res.outputs[0];
        assert!(archive_path.exists());

        // 2. Extract Archive
        let extract_dir = temp.path().join("extracted");
        let (ctx2, _) = test_context();

        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![archive_path.clone()],
            output: sample_spec(&extract_dir),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dir.clone(),
            }),
        };

        let res2 = backend.execute(extract_req, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);

        // Verify contents
        let extracted_file1 = extract_dir.join("source/file1.txt");
        let extracted_file2 = extract_dir.join("source/sub/file2.txt");
        assert_eq!(
            fs::read(&extracted_file1).unwrap(),
            b"Hello Zip Roundtrip 1"
        );
        assert_eq!(fs::read(&extracted_file2).unwrap(), b"Nested Zip Content");
    }

    #[tokio::test]
    async fn test_tar_round_trip() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("source");
        fs::create_dir_all(src_dir.join("sub")).unwrap();
        fs::write(src_dir.join("tar_test.txt"), b"Hello Tar Roundtrip").unwrap();
        fs::write(src_dir.join("sub/deep.txt"), b"Tar deep data").unwrap();

        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let create_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Tar,
                compression_level: None,
            }),
        };

        let res = backend.execute(create_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        let archive_path = &res.outputs[0];

        let extract_dir = temp.path().join("extracted_tar");
        let (ctx2, _) = test_context();

        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![archive_path.clone()],
            output: sample_spec(&extract_dir),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dir.clone(),
            }),
        };

        let res2 = backend.execute(extract_req, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);

        assert_eq!(
            fs::read(extract_dir.join("source/tar_test.txt")).unwrap(),
            b"Hello Tar Roundtrip"
        );
        assert_eq!(
            fs::read(extract_dir.join("source/sub/deep.txt")).unwrap(),
            b"Tar deep data"
        );
    }

    #[tokio::test]
    async fn test_tar_gz_round_trip() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("source");
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::write(src_dir.join("compressed.txt"), b"TAR GZ test payload").unwrap();

        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let create_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::TarGz,
                compression_level: Some(9),
            }),
        };

        let res = backend.execute(create_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        let archive_path = &res.outputs[0];

        let extract_dir = temp.path().join("extracted_gz");
        let (ctx2, _) = test_context();

        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![archive_path.clone()],
            output: sample_spec(&extract_dir),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dir.clone(),
            }),
        };

        let res2 = backend.execute(extract_req, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);

        assert_eq!(
            fs::read(extract_dir.join("source/compressed.txt")).unwrap(),
            b"TAR GZ test payload"
        );
    }

    // -----------------------------------------------------------------------
    // Deterministic Creation Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_deterministic_zip_creation() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("dir");
        fs::create_dir_all(src.join("b_dir")).unwrap();
        fs::create_dir_all(src.join("a_dir")).unwrap();
        fs::write(src.join("b_dir/file_b.txt"), b"B content").unwrap();
        fs::write(src.join("a_dir/file_a.txt"), b"A content").unwrap();

        let out1 = temp.path().join("out1");
        let out2 = temp.path().join("out2");
        fs::create_dir_all(&out1).unwrap();
        fs::create_dir_all(&out2).unwrap();

        let backend = ArchiveBackend::new();

        let (ctx1, _) = test_context();
        let req1 = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src.clone()],
            output: sample_spec(&out1),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };
        let res1 = backend.execute(req1, ctx1).await;
        assert_eq!(res1.status, JobStatus::Completed);

        let (ctx2, _) = test_context();
        let req2 = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src.clone()],
            output: sample_spec(&out2),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };
        let res2 = backend.execute(req2, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);

        let bytes1 = fs::read(&res1.outputs[0]).unwrap();
        let bytes2 = fs::read(&res2.outputs[0]).unwrap();

        assert_eq!(
            blake3::hash(&bytes1),
            blake3::hash(&bytes2),
            "ZIP archives created from identical content must be bit-for-bit deterministic"
        );
    }

    #[tokio::test]
    async fn test_deterministic_tar_creation() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("dir");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("z.txt"), b"Z").unwrap();
        fs::write(src.join("a.txt"), b"A").unwrap();

        let out1 = temp.path().join("out1");
        let out2 = temp.path().join("out2");
        fs::create_dir_all(&out1).unwrap();
        fs::create_dir_all(&out2).unwrap();

        let backend = ArchiveBackend::new();

        let (ctx1, _) = test_context();
        let req1 = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src.clone()],
            output: sample_spec(&out1),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Tar,
                compression_level: None,
            }),
        };
        let res1 = backend.execute(req1, ctx1).await;
        assert_eq!(res1.status, JobStatus::Completed);

        let (ctx2, _) = test_context();
        let req2 = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src.clone()],
            output: sample_spec(&out2),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Tar,
                compression_level: None,
            }),
        };
        let res2 = backend.execute(req2, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed);

        let bytes1 = fs::read(&res1.outputs[0]).unwrap();
        let bytes2 = fs::read(&res2.outputs[0]).unwrap();

        assert_eq!(
            blake3::hash(&bytes1),
            blake3::hash(&bytes2),
            "TAR archives created from identical content must be bit-for-bit deterministic"
        );
    }

    // -----------------------------------------------------------------------
    // Fixture Security Rejection Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_reject_fixture_traversal_zip() {
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let fixture = fixtures_dir.join("traversal.zip");

        if !fixture.exists() {
            eprintln!("Fixture traversal.zip not found, skipping fixture test");
            return;
        }

        let temp = tempdir().unwrap();
        let dest = temp.path().join("escaped");

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![fixture],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn test_reject_fixture_symlink_tar() {
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let fixture = fixtures_dir.join("symlink.tar");

        if !fixture.exists() {
            eprintln!("Fixture symlink.tar not found, skipping fixture test");
            return;
        }

        let temp = tempdir().unwrap();
        let dest = temp.path().join("symlink_out");

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![fixture],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn test_reject_fixture_quota_bomb_zip() {
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let fixture = fixtures_dir.join("quota_bomb.zip");

        if !fixture.exists() {
            eprintln!("Fixture quota_bomb.zip not found, skipping fixture test");
            return;
        }

        let temp = tempdir().unwrap();
        let dest = temp.path().join("bomb_out");

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![fixture],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
    }

    // -----------------------------------------------------------------------
    // Synthetic Security Invariant Tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_validate_entry_path_invariants() {
        // Valid normal paths
        assert!(validate_entry_path("file.txt").is_ok());
        assert!(validate_entry_path("dir/subdir/file.png").is_ok());

        // Relative path traversal (..)
        assert!(validate_entry_path("../../etc/passwd").is_err());
        assert!(validate_entry_path("a/b/../../c").is_err());
        assert!(validate_entry_path("../secret").is_err());

        // Absolute paths
        assert!(validate_entry_path("/etc/shadow").is_err());
        assert!(validate_entry_path("/root/.bashrc").is_err());

        // Windows drive and backslash
        assert!(validate_entry_path("C:\\Windows\\System32").is_err());
        assert!(validate_entry_path("sub\\file.txt").is_err());
        assert!(validate_entry_path("file.txt:stream").is_err());

        // NUL byte
        assert!(validate_entry_path("file\0.txt").is_err());

        // Windows reserved devices
        assert!(validate_entry_path("con.txt").is_err());
        assert!(validate_entry_path("NUL").is_err());
        assert!(validate_entry_path("dir/AUX.dat").is_err());
        assert!(validate_entry_path("COM1").is_err());
    }

    #[tokio::test]
    async fn test_reject_duplicate_entries() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("duplicate.zip");

        // Create a valid zip with distinct equal-length filenames, then patch raw bytes to duplicate
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            let opt = SimpleFileOptions::default();
            zip.start_file("file_1.txt", opt).unwrap();
            zip.write_all(b"first").unwrap();
            zip.start_file("file_2.txt", opt).unwrap();
            zip.write_all(b"second").unwrap();
            zip.finish().unwrap();
        }

        // Patch occurrences of "file_2.txt" to "file_1.txt" in raw zip bytes
        let mut zip_bytes = fs::read(&zip_path).unwrap();
        let from_bytes = b"file_2.txt";
        let to_bytes = b"file_1.txt";
        let mut i = 0;
        while i + from_bytes.len() <= zip_bytes.len() {
            if &zip_bytes[i..i + from_bytes.len()] == from_bytes {
                zip_bytes[i..i + from_bytes.len()].copy_from_slice(to_bytes);
                i += from_bytes.len();
            } else {
                i += 1;
            }
        }
        fs::write(&zip_path, &zip_bytes).unwrap();

        let has_duplicate_names = {
            let file = File::open(&zip_path).unwrap();
            let archive = ZipArchive::new(BufReader::new(file)).unwrap();
            archive.has_duplicate_names()
        };
        assert!(has_duplicate_names);

        let dest = temp.path().join("dup_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![zip_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_no_overwrite_existing_file() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("test.zip");

        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("existing.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"ARCHIVE VERSION").unwrap();
            zip.finish().unwrap();
        }

        let dest = temp.path().join("dest_existing");
        fs::create_dir_all(&dest).unwrap();
        let target_file = dest.join("existing.txt");
        fs::write(&target_file, b"PREEXISTING VERSION").unwrap();

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![zip_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);

        // Invariant: original file preserved and not overwritten
        assert_eq!(
            fs::read_to_string(&target_file).unwrap(),
            "PREEXISTING VERSION"
        );
    }

    #[tokio::test]
    async fn test_cancellation_cleans_partial_extraction() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("cancel_test.zip");

        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            for i in 0..100 {
                zip.start_file(format!("file_{i}.txt"), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"data").unwrap();
            }
            zip.finish().unwrap();
        }

        let dest = temp.path().join("cancelled_dest");
        let backend = ArchiveBackend::new();

        let cancel_token = CancellationToken::new();
        let (tx, _) = tokio::sync::mpsc::channel(64);
        let ctx = JobContext::new(cancel_token.clone(), tx);

        // Cancel immediately
        cancel_token.cancel();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![zip_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Cancelled);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_create_archive_does_not_include_output_file() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("folder");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("a.txt"), b"data A").unwrap();

        // Target output is inside the folder being archived in src_dir

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(src_dir.clone()),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming {
                    prefix: "inside".to_string(),
                    suffix: "".to_string(),
                    use_new_extension: true,
                },
            },
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);

        let created_path = &res.outputs[0];
        let inspection = backend.inspect_archive(created_path).unwrap();

        for entry in inspection.entries {
            assert!(
                !entry.name.ends_with("inside.zip"),
                "Archive must not contain itself: got {}",
                entry.name
            );
        }
    }

    #[tokio::test]
    async fn test_create_archive_does_not_follow_symlinks() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("src_symlink");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("regular.txt"), b"Regular content").unwrap();

        let outside_file = temp.path().join("secret.txt");
        fs::write(&outside_file, b"CONFIDENTIAL").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, src_dir.join("symlink_to_secret.txt"))
                .unwrap();
        }

        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);

        let created_path = &res.outputs[0];
        let inspection = backend.inspect_archive(created_path).unwrap();

        for entry in inspection.entries {
            assert!(
                !entry.name.contains("symlink_to_secret"),
                "Archive must not follow or include symlinks"
            );
        }
    }

    #[tokio::test]
    async fn test_inspect_archive() {
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let zip_fixture = fixtures_dir.join("archive.zip");
        let tar_fixture = fixtures_dir.join("archive.tar");
        let gz_fixture = fixtures_dir.join("sample.txt.gz");

        let backend = ArchiveBackend::new();

        if zip_fixture.exists() {
            let info = backend.inspect_archive(&zip_fixture).unwrap();
            assert_eq!(info.format, ArchiveFormat::Zip);
            assert!(info.entry_count > 0);
            assert!(info.total_uncompressed_bytes > 0);
        }

        if tar_fixture.exists() {
            let info = backend.inspect_archive(&tar_fixture).unwrap();
            assert_eq!(info.format, ArchiveFormat::Tar);
            assert!(info.entry_count > 0);
        }

        if gz_fixture.exists() {
            let info = backend.inspect_archive(&gz_fixture).unwrap();
            assert_eq!(info.entry_count, 1);
            assert!(info.total_uncompressed_bytes > 0);
        }
    }

    #[tokio::test]
    async fn test_custom_quota_exceeded() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("quota_test.zip");

        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("large.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&[b'A'; 2000]).unwrap();
            zip.finish().unwrap();
        }

        // Limit single entry to 100 bytes
        let custom_limits = ArchiveLimits {
            max_entry_bytes: 100,
            ..ArchiveLimits::default()
        };
        let backend = ArchiveBackend::with_limits(custom_limits);

        let dest = temp.path().join("quota_out");
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![zip_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_reject_synthetic_tar_symlink() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("malicious_symlink.tar");

        {
            let file = File::create(&tar_path).unwrap();
            let mut tar = Builder::new(file);
            let mut header = Header::new_gnu();
            header.set_path("bad_link").unwrap();
            header.set_size(0);
            header.set_entry_type(EntryType::Symlink);
            header.set_link_name("/etc/passwd").unwrap();
            header.set_cksum();
            tar.append_data(&mut header, "bad_link", io::empty())
                .unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("symlink_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![tar_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_reject_synthetic_tar_hardlink() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("malicious_hardlink.tar");

        {
            let file = File::create(&tar_path).unwrap();
            let mut tar = Builder::new(file);
            let mut header = Header::new_gnu();
            header.set_path("bad_hardlink").unwrap();
            header.set_size(0);
            header.set_entry_type(EntryType::Link);
            header.set_link_name("target.txt").unwrap();
            header.set_cksum();
            tar.append_data(&mut header, "bad_hardlink", io::empty())
                .unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("hardlink_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![tar_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_reject_synthetic_tar_device() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("malicious_device.tar");

        {
            let file = File::create(&tar_path).unwrap();
            let mut tar = Builder::new(file);
            let mut header = Header::new_gnu();
            header.set_path("evil_dev").unwrap();
            header.set_size(0);
            header.set_entry_type(EntryType::Char);
            header.set_cksum();
            tar.append_data(&mut header, "evil_dev", io::empty())
                .unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("device_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![tar_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_reject_synthetic_tar_traversal() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("malicious_traversal.tar");

        {
            let file = File::create(&tar_path).unwrap();
            let mut tar = Builder::new(file);
            let mut header = Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o644);
            header.set_entry_type(EntryType::Regular);

            // Set the path directly in the header bytes without triggering tar crate's path validation
            let bytes = header.as_mut_bytes();
            let evil_path = b"../../escaped.txt";
            bytes[..evil_path.len()].copy_from_slice(evil_path);
            bytes[evil_path.len()] = 0;
            header.set_cksum();

            tar.append(&header, &b"evil"[..]).unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("traversal_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![tar_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn test_reject_synthetic_tar_duplicate() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("duplicate.tar");

        {
            let file = File::create(&tar_path).unwrap();
            let mut tar = Builder::new(file);
            let mut h1 = Header::new_gnu();
            h1.set_path("duplicate.txt").unwrap();
            h1.set_size(4);
            h1.set_mode(0o644);
            h1.set_cksum();
            tar.append(&h1, &b"one1"[..]).unwrap();

            let mut h2 = Header::new_gnu();
            h2.set_path("duplicate.txt").unwrap();
            h2.set_size(4);
            h2.set_mode(0o644);
            h2.set_cksum();
            tar.append(&h2, &b"two2"[..]).unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("tar_dup_out");
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![tar_path],
            output: sample_spec(&dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest.clone(),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!dest.exists());
    }

    fn make_test_rar4(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"Rar!\x1a\x07\x00");
        buf.extend_from_slice(&[0x00, 0x00, 0x73, 0x00, 0x00, 0x07, 0x00]);

        for (name, data) in entries {
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len() as u16;
            let pack_size = data.len() as u32;
            let unp_size = data.len() as u32;
            let head_size = 32 + name_len;

            buf.extend_from_slice(&[0x00, 0x00]);
            buf.push(0x74); // FILE_HEAD
            buf.extend_from_slice(&[0x00, 0x80]); // data follows
            buf.extend_from_slice(&head_size.to_le_bytes());
            buf.extend_from_slice(&pack_size.to_le_bytes());
            buf.extend_from_slice(&unp_size.to_le_bytes());
            buf.push(0); // MS-DOS
            buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // CRC
            buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // time
            buf.push(20); // unp_ver
            buf.push(0x30); // method: Stored
            buf.extend_from_slice(&name_len.to_le_bytes());
            buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // file_attr
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(data);
        }

        buf.extend_from_slice(&[0x00, 0x00, 0x7B, 0x00, 0x00, 0x07, 0x00]); // ENDARC
        buf
    }

    fn make_test_rar5(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"Rar!\x1a\x07\x01\x00");

        let main_head = vec![1, 0];
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        buf.push(main_head.len() as u8);
        buf.extend_from_slice(&main_head);

        for (name, data) in entries {
            let name_bytes = name.as_bytes();
            let mut file_head = Vec::new();
            file_head.push(2); // type 2: File
            file_head.push(1); // data follows
            file_head.push(0); // extra_area_size
            write_vint(&mut file_head, data.len() as u64); // data_size
            file_head.push(0); // file_flags
            write_vint(&mut file_head, data.len() as u64); // unp_size
            file_head.push(0); // attributes
            file_head.push(0); // comp_info: method 0 (Store)
            file_head.push(0); // host_os
            write_vint(&mut file_head, name_bytes.len() as u64);
            file_head.extend_from_slice(name_bytes);

            buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // CRC32
            write_vint(&mut buf, file_head.len() as u64);
            buf.extend_from_slice(&file_head);
            buf.extend_from_slice(data);
        }

        let end_head = vec![5, 0];
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        buf.push(end_head.len() as u8);
        buf.extend_from_slice(&end_head);

        buf
    }

    fn write_vint(buf: &mut Vec<u8>, mut val: u64) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    #[tokio::test]
    async fn test_convert_zip_to_tar_and_targz() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("source");
        fs::create_dir(&src_dir).unwrap();
        fs::write(src_dir.join("hello.txt"), b"Hello World").unwrap();
        fs::write(src_dir.join("config.toml"), b"key = 'val'").unwrap();

        let zip_out = temp.path().join("zip_out");
        fs::create_dir(&zip_out).unwrap();
        let backend = ArchiveBackend::new();
        let (ctx, _) = test_context();

        let create_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir],
            output: sample_spec(&zip_out),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };
        let res = backend.execute(create_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        let zip_path = res.outputs[0].clone();
        let zip_hash_before = blake3::hash(&fs::read(&zip_path).unwrap());

        // Convert ZIP to TAR and TAR.GZ
        for (fmt, ext) in [
            (ConvertFormat::Tar, "tar"),
            (ConvertFormat::TarGz, "tar.gz"),
        ] {
            let (ctx, _) = test_context();
            let out_dir = temp.path().join(format!("conv_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![zip_path.clone()],
                output: sample_spec(&out_dir),
                options: OperationOptions::Convert(entropy_core::jobs::ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed);
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            // Source hash preserved
            assert_eq!(blake3::hash(&fs::read(&zip_path).unwrap()), zip_hash_before);
        }
    }

    #[tokio::test]
    async fn test_extract_and_convert_rar_input_only() {
        let temp = tempdir().unwrap();
        let rar4_data = make_test_rar4(&[
            ("doc.txt", b"Document in RAR4"),
            ("sub/data.bin", b"Binary payload"),
        ]);
        let rar_path = temp.path().join("archive.rar");
        fs::write(&rar_path, &rar4_data).unwrap();
        let rar_hash_before = blake3::hash(&rar4_data);

        let backend = ArchiveBackend::new();

        // 1. Extract directly
        let extract_dest = temp.path().join("rar_extracted");
        let (ctx, _) = test_context();
        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![rar_path.clone()],
            output: sample_spec(&extract_dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dest.clone(),
            }),
        };
        let res = backend.execute(extract_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed, "errors: {:?}", res.errors);
        assert_eq!(
            fs::read(extract_dest.join("doc.txt")).unwrap(),
            b"Document in RAR4"
        );
        assert_eq!(
            fs::read(extract_dest.join("sub/data.bin")).unwrap(),
            b"Binary payload"
        );

        // 2. Convert RAR to ZIP, TAR, GZIP
        for (fmt, ext) in [
            (ConvertFormat::Zip, "zip"),
            (ConvertFormat::Tar, "tar"),
            (ConvertFormat::TarGz, "tar.gz"),
        ] {
            let (ctx, _) = test_context();
            let out_dir = temp.path().join(format!("rar_out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![rar_path.clone()],
                output: sample_spec(&out_dir),
                options: OperationOptions::Convert(entropy_core::jobs::ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed);
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            assert_eq!(blake3::hash(&fs::read(&rar_path).unwrap()), rar_hash_before);
        }
    }

    #[tokio::test]
    async fn test_extract_and_convert_rar5_input_only() {
        let temp = tempdir().unwrap();
        let rar5_data = make_test_rar5(&[
            ("notes.txt", b"Notes in RAR5"),
            ("payload.bin", b"Data in RAR5"),
        ]);
        let rar_path = temp.path().join("archive5.rar");
        fs::write(&rar_path, &rar5_data).unwrap();
        let rar_hash_before = blake3::hash(&rar5_data);

        let backend = ArchiveBackend::new();

        // 1. Extract directly
        let extract_dest = temp.path().join("rar5_extracted");
        let (ctx, _) = test_context();
        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![rar_path.clone()],
            output: sample_spec(&extract_dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dest.clone(),
            }),
        };
        let res = backend.execute(extract_req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(
            fs::read(extract_dest.join("notes.txt")).unwrap(),
            b"Notes in RAR5"
        );
        assert_eq!(
            fs::read(extract_dest.join("payload.bin")).unwrap(),
            b"Data in RAR5"
        );

        // 2. Convert RAR5 to ZIP
        let (ctx, _) = test_context();
        let out_dir = temp.path().join("rar5_out_zip");
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![rar_path.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::Convert(entropy_core::jobs::ConvertOptions {
                format: ConvertFormat::Zip,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert!(out_file.exists());
        assert!(out_file.to_string_lossy().ends_with(".zip"));

        assert_eq!(blake3::hash(&fs::read(&rar_path).unwrap()), rar_hash_before);
    }

    #[tokio::test]
    async fn test_rar_traversal_attack_rejected() {
        let temp = tempdir().unwrap();
        let evil_rar = make_test_rar4(&[("../evil.txt", b"escaped content")]);
        let rar_path = temp.path().join("evil.rar");
        fs::write(&rar_path, evil_rar).unwrap();

        let backend = ArchiveBackend::new();
        let extract_dest = temp.path().join("evil_extracted");
        let (ctx, _) = test_context();
        let extract_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::ExtractArchive,
            inputs: vec![rar_path],
            output: sample_spec(&extract_dest),
            options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: extract_dest.clone(),
            }),
        };
        let res = backend.execute(extract_req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!extract_dest.exists());
    }
}
