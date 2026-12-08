//! Archive operations backend supporting ZIP, TAR, TAR.GZ, and standalone GZIP.
//!
//! Enforces:
//! - Strict extraction confinement:
//!   - Rejection of absolute paths and parent traversal (`..`)
//!   - Rejection of Windows drive prefixes (`C:`), path separators (`\`), and reserved device names
//!   - Rejection of NUL bytes (`\0`) in paths
//!   - Rejection of special device nodes (character/block devices, FIFOs)
//!   - Omission of archive links without following or creating them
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

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Seek;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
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
use crate::bundle::EngineKind;
use crate::output::{OutputTransaction, OutputValidator};
use crate::process::ProcessSpec;
use crate::scheduler::{Backend, JobContext};

#[path = "archive_io.rs"]
mod archive_io;
use archive_io::{
    Namespace, TarGate, cancelled, copy_bounded, create_staging, is_tar_header, open_source,
    preflight_zip, publish_directory, read_prefix, set_safe_permissions, stream_limit,
};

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

    #[error("{error}")]
    Published {
        outputs: Vec<PathBuf>,
        error: Box<ArchiveError>,
    },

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
            ArchiveError::Published { error, .. } => (*error).into(),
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveEntryInfo {
    pub name: String,
    pub uncompressed_size: u64,
    pub compressed_size: Option<u64>,
    pub is_dir: bool,
    pub mode: Option<u32>,
}

/// Format of an inspected archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveInspectionFormat {
    Zip,
    Tar,
    TarGz,
    Gzip,
    Rar,
}

/// Result of inspecting an archive without unpacking it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveInspection {
    pub format: ArchiveInspectionFormat,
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
        ArchiveBackend::new()
            .inspect_archive(path)
            .map(|_| ())
            .map_err(|error| EngineError::ValidationFailed {
                message: format!("Archive reopen audit failed: {error}"),
            })
    }
}

// ---------------------------------------------------------------------------
// Counting Reader
// ---------------------------------------------------------------------------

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

/// Verifies that no directory ancestor between `staging_root` and `rel_path` is a symlink
/// (or a non-directory). Directory entries also check `rel_path` itself.
fn verify_no_parent_symlinks(
    staging_root: &Path,
    rel_path: &Path,
    include_self: bool,
) -> Result<(), ArchiveError> {
    let mut current = staging_root.to_path_buf();
    let checked = if include_self {
        Some(rel_path)
    } else {
        rel_path.parent()
    };
    if let Some(parent) = checked {
        for comp in parent.components() {
            if let Component::Normal(c) = comp {
                current.push(c);
                // `exists()` follows links and would miss a dangling symlink.
                let meta = match fs::symlink_metadata(&current) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(error) => return Err(ArchiveError::Io(error)),
                };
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
    Ok(())
}

/// Create the parent directories of an extracted member and the member file itself,
/// refusing symlinked ancestors and never following a symlink at the final component.
fn create_extracted_file(staging_root: &Path, rel_path: &Path) -> Result<File, ArchiveError> {
    verify_no_parent_symlinks(staging_root, rel_path, false)?;
    let target = staging_root.join(rel_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    // Re-check after creation so nothing raced a symlink into the staging tree.
    verify_no_parent_symlinks(staging_root, rel_path, false)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    Ok(options.open(target)?)
}

/// Create an extracted directory member, refusing symlinked ancestors or targets.
fn create_extracted_dir(staging_root: &Path, rel_path: &Path) -> Result<(), ArchiveError> {
    verify_no_parent_symlinks(staging_root, rel_path, true)?;
    fs::create_dir_all(staging_root.join(rel_path))?;
    verify_no_parent_symlinks(staging_root, rel_path, true)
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
    runner: Option<Arc<crate::ProcessRunner>>,
}

struct ArchiveOutcome {
    outputs: Vec<PathBuf>,
    size_delta: i64,
    links_skipped: u64,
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
            runner: None,
        }
    }

    /// Creates an `ArchiveBackend` with customized limits.
    pub fn with_limits(limits: ArchiveLimits) -> Self {
        Self {
            limits,
            runner: None,
        }
    }

    /// Decode RAR only through libraries verified in the private installation.
    pub fn new_with_runner(runner: Arc<crate::ProcessRunner>) -> Self {
        Self {
            limits: ArchiveLimits::default(),
            runner: Some(runner),
        }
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
        self.process_archive(path, None, cancellation)
            .map(|(inspection, _)| inspection)
    }

    /// Snapshot once, audit the complete namespace and payloads, then extract.
    /// RAR is decoded once per operation, never once per inspection pass.
    fn process_archive(
        &self,
        path: &Path,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        cancelled(token)?;
        let mut source = open_source(&archive_io::canonical_parent(path)?)?;
        let before = source.metadata()?;
        if !before.is_file() {
            return Err(ArchiveError::Security(
                "archive source is not regular".into(),
            ));
        }
        let total_compressed_bytes = before.len();
        let mut snapshot = tempfile::NamedTempFile::new()?;
        let encoded_limits = ArchiveLimits {
            max_entry_bytes: stream_limit(&self.limits),
            max_total_bytes: stream_limit(&self.limits),
            ..self.limits
        };
        let copied = copy_bounded(
            &mut source,
            &mut snapshot,
            &encoded_limits,
            &mut 0,
            0,
            false,
            token,
        )?;
        let after = source.metadata()?;
        if copied != total_compressed_bytes
            || after.len() != total_compressed_bytes
            || after.modified().ok() != before.modified().ok()
        {
            return Err(ArchiveError::Validation(
                "archive source changed during snapshot".into(),
            ));
        }
        snapshot.flush()?;
        snapshot.as_file_mut().rewind()?;
        let mut magic = [0u8; 512];
        let count = read_prefix(snapshot.as_file_mut(), &mut magic)?;
        snapshot.as_file_mut().rewind()?;
        if count >= 4 && (&magic[..4] == b"PK\x03\x04" || &magic[..4] == b"PK\x05\x06") {
            return self.process_zip(
                snapshot.as_file_mut(),
                destination,
                token,
                total_compressed_bytes,
            );
        }
        let rar = count >= 7
            && (&magic[..7] == b"Rar!\x1a\x07\x00"
                || (count >= 8 && &magic[..8] == b"Rar!\x1a\x07\x01\x00"));
        if rar {
            let converted = self.convert_rar_to_pax_tar(snapshot.path(), token)?;
            return self.process_tar(
                converted.path(),
                destination,
                token,
                total_compressed_bytes,
                ArchiveInspectionFormat::Rar,
            );
        }
        if count >= 2 && &magic[..2] == b"\x1f\x8b" {
            let mut decoder = MultiGzDecoder::new(BufReader::new(snapshot.as_file_mut()));
            let member_name = match decoder.header().and_then(|h| h.filename()) {
                Some(name) => std::str::from_utf8(name)
                    .map_err(|_| ArchiveError::Security("GZIP filename is not UTF-8".into()))?
                    .to_owned(),
                None => path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("extracted_file")
                    .to_owned(),
            };
            let mut decoded = tempfile::NamedTempFile::new()?;
            let decoded_limits = ArchiveLimits {
                max_entry_bytes: stream_limit(&self.limits),
                max_total_bytes: stream_limit(&self.limits),
                ..self.limits
            };
            // Full drain validates CRC/ISIZE of every member, even beyond TAR's terminator.
            let decoded_bytes = copy_bounded(
                &mut decoder,
                &mut decoded,
                &decoded_limits,
                &mut 0,
                total_compressed_bytes,
                true,
                token,
            )?;
            decoded.as_file_mut().rewind()?;
            let mut prefix = [0u8; 512];
            let n = read_prefix(decoded.as_file_mut(), &mut prefix)?;
            let tar_name = path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                let lower = s.to_ascii_lowercase();
                lower.ends_with(".tar.gz") || lower.ends_with(".tgz")
            });
            if tar_name || (n == 512 && (is_tar_header(&prefix) || prefix.iter().all(|&b| b == 0)))
            {
                return self.process_tar(
                    decoded.path(),
                    destination,
                    token,
                    total_compressed_bytes,
                    ArchiveInspectionFormat::TarGz,
                );
            }
            let mut namespace = Namespace::default();
            let safe = namespace.insert(&member_name, false, &self.limits)?;
            enforce_inspection_limits(
                &self.limits,
                1,
                decoded_bytes,
                decoded_bytes,
                total_compressed_bytes,
                true,
            )?;
            if let Some(root) = destination {
                let mut output = create_extracted_file(root, Path::new(&safe))?;
                decoded.as_file_mut().rewind()?;
                copy_bounded(
                    decoded.as_file_mut(),
                    &mut output,
                    &self.limits,
                    &mut 0,
                    total_compressed_bytes,
                    true,
                    token,
                )?;
                set_safe_permissions(&root.join(&safe), 0o644)?;
            }
            return Ok((
                ArchiveInspection {
                    format: ArchiveInspectionFormat::Gzip,
                    entry_count: 1,
                    total_uncompressed_bytes: decoded_bytes,
                    total_compressed_bytes,
                    entries: vec![ArchiveEntryInfo {
                        name: safe.to_string_lossy().into_owned(),
                        uncompressed_size: decoded_bytes,
                        compressed_size: Some(total_compressed_bytes),
                        is_dir: false,
                        mode: None,
                    }],
                },
                0,
            ));
        }
        self.process_tar(
            snapshot.path(),
            destination,
            token,
            total_compressed_bytes,
            ArchiveInspectionFormat::Tar,
        )
    }

    fn process_tar(
        &self,
        path: &Path,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
        compressed: u64,
        format: ArchiveInspectionFormat,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        let compressed_container = matches!(
            format,
            ArchiveInspectionFormat::TarGz | ArchiveInspectionFormat::Rar
        );
        let mut entries = Vec::new();
        let mut total = 0u64;
        let mut links_skipped = 0;
        let passes = if destination.is_some() { 2 } else { 1 };
        for pass in 0..passes {
            let mut namespace = Namespace::default();
            let mut pass_total = 0u64;
            let mut link_bytes = 0;
            let gate = TarGate::new(
                BufReader::new(File::open(path)?),
                self.limits,
                token,
                compressed,
                compressed_container,
            );
            let mut archive = Archive::new(gate);
            for entry in archive.entries()? {
                cancelled(token)?;
                let mut entry = entry?;
                let entry_path = entry.path()?;
                let raw = entry_path
                    .to_str()
                    .ok_or_else(|| ArchiveError::Security("TAR path is not UTF-8".into()))?;
                let kind = entry.header().entry_type();
                let directory = kind.is_dir();
                let link = kind.is_symlink() || kind.is_hard_link();
                let safe = namespace.insert(raw, directory, &self.limits)?;
                if link && destination.is_none() {
                    return Err(if kind.is_symlink() {
                        ArchiveError::SymlinkProhibited(safe)
                    } else {
                        ArchiveError::HardlinkProhibited(safe)
                    });
                }
                let mode = if link { 0 } else { entry.header().mode()? };
                let expected = entry.size(); // Includes PAX's effective size override.
                let mut output = if pass == 1 && !directory && !link {
                    let root = destination.expect("second pass has destination");
                    Some(create_extracted_file(root, Path::new(&safe))?)
                } else {
                    None
                };
                if pass == 1 && directory {
                    let root = destination.expect("second pass has destination");
                    create_extracted_dir(root, Path::new(&safe))?;
                }
                let bytes = match output.as_mut() {
                    Some(output) => copy_bounded(
                        &mut entry,
                        output,
                        &self.limits,
                        &mut pass_total,
                        compressed,
                        compressed_container,
                        token,
                    )?,
                    None => copy_bounded(
                        &mut entry,
                        &mut io::sink(),
                        &self.limits,
                        &mut pass_total,
                        compressed,
                        compressed_container,
                        token,
                    )?,
                };
                if bytes != expected {
                    return Err(ArchiveError::Validation("truncated TAR entry".into()));
                }
                if link {
                    // The link's name and body still consume namespace and byte budgets.
                    link_bytes += bytes;
                    if pass == 0 {
                        links_skipped += 1;
                    }
                    continue;
                }
                if pass == 0 {
                    entries.push(ArchiveEntryInfo {
                        name: safe.to_string_lossy().into_owned(),
                        uncompressed_size: bytes,
                        compressed_size: None,
                        is_dir: directory,
                        mode: Some(mode),
                    });
                } else {
                    set_safe_permissions(
                        &destination.expect("second pass has destination").join(safe),
                        if directory || mode & 0o111 != 0 {
                            0o755
                        } else {
                            0o644
                        },
                    )?;
                }
            }
            // The iterator stops at its first zero header; the gate drains and
            // validates trailing padding rather than silently accepting payloads.
            let mut gate = archive.into_inner();
            let mut discard = [0u8; 64 * 1024];
            while gate.read(&mut discard)? != 0 {
                cancelled(token)?;
            }
            total = pass_total - link_bytes;
        }
        cancelled(token)?;
        Ok((
            ArchiveInspection {
                format,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes: total,
                total_compressed_bytes: compressed,
                entries,
            },
            links_skipped,
        ))
    }

    fn process_zip(
        &self,
        file: &mut File,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
        compressed: u64,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        preflight_zip(file, &self.limits, token)?;
        let mut archive = ZipArchive::new(BufReader::new(file))?;
        if archive.has_duplicate_names() {
            return Err(ArchiveError::Security("ZIP duplicate names".into()));
        }
        let mut entries = Vec::new();
        let mut total = 0;
        let mut links_skipped = 0;
        for pass in 0..if destination.is_some() { 2 } else { 1 } {
            let mut namespace = Namespace::default();
            let mut pass_total = 0;
            let mut link_bytes = 0;
            for index in 0..archive.len() {
                cancelled(token)?;
                let mut entry = archive.by_index(index)?;
                let directory = entry.is_dir();
                let mode = entry
                    .unix_mode()
                    .unwrap_or(if directory { 0o40755 } else { 0o100644 });
                let kind = mode & 0o170000;
                let link = kind == 0o120000;
                let directory = directory && !link;
                let safe = namespace.insert(&entry.name()?, directory, &self.limits)?;
                if link {
                    if destination.is_none() {
                        return Err(ArchiveError::SymlinkProhibited(safe));
                    }
                } else if kind != 0 && kind != if directory { 0o040000 } else { 0o100000 } {
                    return Err(ArchiveError::SpecialDeviceProhibited(safe));
                }
                let packed = entry.compressed_size();
                let mut output = if pass == 1 && !directory && !link {
                    let root = destination.expect("second pass has destination");
                    Some(create_extracted_file(root, Path::new(&safe))?)
                } else {
                    None
                };
                if pass == 1 && directory {
                    let root = destination.expect("second pass has destination");
                    create_extracted_dir(root, Path::new(&safe))?;
                }
                let bytes = match output.as_mut() {
                    Some(output) => copy_bounded(
                        &mut entry,
                        output,
                        &self.limits,
                        &mut pass_total,
                        packed,
                        true,
                        token,
                    )?,
                    None => copy_bounded(
                        &mut entry,
                        &mut io::sink(),
                        &self.limits,
                        &mut pass_total,
                        packed,
                        true,
                        token,
                    )?,
                };
                if bytes != entry.size() || (directory && bytes != 0) {
                    return Err(ArchiveError::Validation("ZIP entry size mismatch".into()));
                }
                enforce_inspection_limits(&self.limits, 0, bytes, pass_total, compressed, true)?;
                if link {
                    // ZIP stores the link target as payload; validate CRC and quotas without using it.
                    link_bytes += bytes;
                    if pass == 0 {
                        links_skipped += 1;
                    }
                    continue;
                }
                if pass == 0 {
                    entries.push(ArchiveEntryInfo {
                        name: safe.to_string_lossy().into_owned(),
                        uncompressed_size: bytes,
                        compressed_size: Some(packed),
                        is_dir: directory,
                        mode: Some(mode),
                    });
                } else {
                    set_safe_permissions(
                        &destination.expect("second pass has destination").join(safe),
                        if directory || mode & 0o111 != 0 {
                            0o755
                        } else {
                            0o644
                        },
                    )?;
                }
            }
            total = pass_total - link_bytes;
        }
        Ok((
            ArchiveInspection {
                format: ArchiveInspectionFormat::Zip,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes: total,
                total_compressed_bytes: compressed,
                entries,
            },
            links_skipped,
        ))
    }

    /// Internal synchronous executor running inside Tokio's blocking threadpool.
    fn execute_sync(
        &self,
        request: JobRequest,
        context: &JobContext,
    ) -> Result<ArchiveOutcome, ArchiveError> {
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
    ) -> Result<ArchiveOutcome, ArchiveError> {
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

        let mut items = Vec::new();
        let abs_dest_canon = fs::canonicalize(&abs_dest).ok();
        let staging_canon = fs::canonicalize(&staging_path).ok();
        let mut namespace = Namespace::default();
        let mut total_input_bytes = 0u64;
        let mut visited = 0u64;
        let mut links_skipped = 0;
        for selected in &req.inputs {
            cancelled(Some(&context.cancellation))?;
            let meta = fs::symlink_metadata(selected)?;
            if meta.file_type().is_symlink() {
                return Err(ArchiveError::SymlinkProhibited(selected.clone()));
            }
            // Trusted ancestors are resolved once; everything beneath is opened no-follow.
            let input = archive_io::canonical_parent(selected)?;
            let input = input.as_path();
            open_source(input)?;
            let name = input
                .file_name()
                .ok_or_else(|| ArchiveError::Security("Missing input basename".into()))?;
            for entry in WalkDir::new(input).follow_links(false).max_open(16) {
                cancelled(Some(&context.cancellation))?;
                visited = visited.saturating_add(1);
                if visited > self.limits.max_files {
                    return Err(ArchiveError::QuotaExceeded(
                        "archive discovery exceeds item budget".into(),
                    ));
                }
                let entry = entry.map_err(|error| ArchiveError::Io(error.into()))?;
                if entry.file_type().is_symlink() {
                    links_skipped += 1;
                    continue;
                }
                let canon = fs::canonicalize(entry.path())?;
                if abs_dest_canon.as_ref() == Some(&canon) || staging_canon.as_ref() == Some(&canon)
                {
                    continue;
                }
                let metadata = entry
                    .metadata()
                    .map_err(|error| ArchiveError::Io(error.into()))?;
                if !metadata.is_file() && !metadata.is_dir() {
                    return Err(ArchiveError::SpecialDeviceProhibited(
                        entry.path().to_path_buf(),
                    ));
                }
                let relative = entry
                    .path()
                    .strip_prefix(input)
                    .map_err(|_| ArchiveError::Security("source prefix changed".into()))?;
                let archive_path = PathBuf::from(name).join(relative);
                let raw = archive_path.to_str().ok_or_else(|| {
                    ArchiveError::Security("source archive path is not UTF-8".into())
                })?;
                let safe = namespace.insert(raw, metadata.is_dir(), &self.limits)?;
                total_input_bytes = total_input_bytes.saturating_add(if metadata.is_file() {
                    metadata.len()
                } else {
                    0
                });
                enforce_inspection_limits(
                    &self.limits,
                    items.len() as u64 + 1,
                    if metadata.is_file() {
                        metadata.len()
                    } else {
                        0
                    },
                    total_input_bytes,
                    0,
                    false,
                )?;
                items.push((entry.path().to_path_buf(), safe, metadata.is_dir()));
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
        let published_path = tx.commit_cancellable(&validator, &context.cancellation)?;

        let output_size = fs::metadata(&published_path)?.len();
        Ok(ArchiveOutcome {
            outputs: vec![published_path],
            size_delta: output_size as i64 - total_input_bytes as i64,
            links_skipped,
        })
    }

    fn write_archive_items(
        &self,
        items: &[(PathBuf, PathBuf, bool)],
        staging_path: &Path,
        format: ArchiveFormat,
        level: u32,
        context: &JobContext,
    ) -> Result<(), ArchiveError> {
        let mut namespace = Namespace::default();
        for (_, path, directory) in items {
            namespace.insert(
                path.to_str()
                    .ok_or_else(|| ArchiveError::Security("non-UTF-8 creation path".into()))?,
                *directory,
                &self.limits,
            )?;
        }
        let file = archive_io::BoundedWriter::new(
            create_staging(staging_path)?,
            stream_limit(&self.limits),
        );
        let mut total = 0u64;
        match format {
            ArchiveFormat::Zip => {
                let mut zip = ZipWriter::new(BufWriter::new(file));
                let date = DateTime::from_date_and_time(2023, 11, 14, 22, 13, 20)
                    .unwrap_or(DateTime::DEFAULT);
                for (index, (source, relative, directory)) in items.iter().enumerate() {
                    cancelled(Some(&context.cancellation))?;
                    let name = path_to_archive_path(relative, *directory);
                    if *directory {
                        if !open_source(source)?.metadata()?.is_dir() {
                            return Err(ArchiveError::Security(
                                "source directory changed type".into(),
                            ));
                        }
                        zip.add_directory(
                            &name,
                            SimpleFileOptions::default()
                                .last_modified_time(date)
                                .unix_permissions(0o755),
                        )?;
                    } else {
                        let mut source = open_source(source)?;
                        let before = source.metadata()?;
                        if !before.is_file() {
                            return Err(ArchiveError::Security("source file changed type".into()));
                        }
                        zip.start_file(
                            &name,
                            SimpleFileOptions::default()
                                .compression_method(zip::CompressionMethod::Deflated)
                                .compression_level(Some(level as i64))
                                .last_modified_time(date)
                                .unix_permissions(0o644),
                        )?;
                        let bytes = copy_bounded(
                            &mut source,
                            &mut zip,
                            &self.limits,
                            &mut total,
                            0,
                            false,
                            Some(&context.cancellation),
                        )?;
                        if bytes != before.len()
                            || source.metadata()?.modified()? != before.modified()?
                        {
                            return Err(ArchiveError::Validation(
                                "source changed during archive creation".into(),
                            ));
                        }
                    }
                    archive_progress(context, index, items.len(), name);
                }
                zip.finish()?.flush()?;
            }
            ArchiveFormat::Tar => {
                self.append_tar_items(items, BufWriter::new(file), context, &mut total)?
                    .flush()?;
            }
            ArchiveFormat::TarGz => {
                let encoder = flate2::GzBuilder::new()
                    .mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX as u32)
                    .write(BufWriter::new(file), Compression::new(level));
                let encoder = self.append_tar_items(items, encoder, context, &mut total)?;
                encoder.finish()?.flush()?;
            }
        }
        cancelled(Some(&context.cancellation))?;
        Ok(())
    }

    fn append_tar_items<W: Write>(
        &self,
        items: &[(PathBuf, PathBuf, bool)],
        writer: W,
        context: &JobContext,
        total: &mut u64,
    ) -> Result<W, ArchiveError> {
        let mut tar = Builder::new(writer);
        for (index, (source, relative, directory)) in items.iter().enumerate() {
            cancelled(Some(&context.cancellation))?;
            let name = path_to_archive_path(relative, *directory);
            let mut source = open_source(source)?;
            let before = source.metadata()?;
            if before.is_dir() != *directory || (!*directory && !before.is_file()) {
                return Err(ArchiveError::Security(
                    "source changed type during archive creation".into(),
                ));
            }
            let mut header = Header::new_gnu();
            header.set_size(if *directory { 0 } else { before.len() });
            header.set_mode(if *directory { 0o755 } else { 0o644 });
            header.set_entry_type(if *directory {
                EntryType::Directory
            } else {
                EntryType::Regular
            });
            header.set_mtime(FIXED_ARCHIVE_TIMESTAMP_UNIX);
            header.set_uid(0);
            header.set_gid(0);
            header.set_cksum();
            if *directory {
                tar.append_data(&mut header, &name, io::empty())?;
            } else {
                let mut bounded = archive_io::CreationReader::new(
                    &mut source,
                    self.limits,
                    total,
                    &context.cancellation,
                    before.len(),
                );
                tar.append_data(&mut header, &name, &mut bounded)?;
                let bytes = bounded.bytes;
                if bytes != before.len()
                    || source.metadata()?.len() != before.len()
                    || source.metadata()?.modified()? != before.modified()?
                {
                    return Err(ArchiveError::Validation(
                        "source changed during TAR creation".into(),
                    ));
                }
            }
            archive_progress(context, index, items.len(), name);
        }
        Ok(tar.into_inner()?)
    }

    /// Handles `ExtractArchive` operation with strict confinement.
    fn execute_extract(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<ArchiveOutcome, ArchiveError> {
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

        let (inspection, links_skipped) =
            self.process_archive(input_path, Some(&staging_path), Some(&context.cancellation))?;
        cancelled(Some(&context.cancellation))?;
        // TempDir is created 0700; publish a conventional, owner-writable tree root.
        set_safe_permissions(&staging_path, 0o755)?;
        publish_directory(&staging_path, &dest_dir)?;
        // The old staging name no longer exists; TempDir cleanup is harmless.
        Ok(ArchiveOutcome {
            outputs: vec![dest_dir],
            size_delta: inspection.total_uncompressed_bytes as i64
                - inspection.total_compressed_bytes as i64,
            links_skipped,
        })
    }

    /// Handles `Convert` operation for archives (ZIP, TAR, GZIP, and RAR inputs).
    fn execute_convert(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<ArchiveOutcome, ArchiveError> {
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
        let mut links_skipped = 0u64;

        for input in &req.inputs {
            let result = (|| -> Result<(PathBuf, i64, u64), ArchiveError> {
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
                let extracted = self.execute_extract(&extract_req, context)?;

                let mut items = Vec::new();
                for entry in WalkDir::new(&extracted_dir).follow_links(false) {
                    cancelled(Some(&context.cancellation))?;
                    if items.len() as u64 >= self.limits.max_files {
                        return Err(ArchiveError::QuotaExceeded(
                            "conversion discovery exceeds item limit".into(),
                        ));
                    }
                    let entry = entry.map_err(io::Error::other)?;
                    let rel = match entry.path().strip_prefix(&extracted_dir) {
                        Ok(r) if r.as_os_str().is_empty() => continue,
                        Ok(r) => r.to_path_buf(),
                        Err(_) => {
                            return Err(ArchiveError::Security(
                                "conversion source prefix changed".into(),
                            ));
                        }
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
                let published_path = tx.commit_cancellable(&validator, &context.cancellation)?;
                Ok((published_path, input_size as i64, extracted.links_skipped))
            })();
            match result {
                Ok((path, input_size, skipped)) => {
                    links_skipped = links_skipped.saturating_add(skipped);
                    published_outputs.push(path);
                    let output = published_outputs.last().expect("just published");
                    match fs::metadata(output) {
                        Ok(metadata) => total_size_delta += metadata.len() as i64 - input_size,
                        Err(error) => {
                            return Err(ArchiveError::Published {
                                outputs: published_outputs,
                                error: Box::new(error.into()),
                            });
                        }
                    }
                }
                Err(error) => {
                    return Err(ArchiveError::Published {
                        outputs: published_outputs,
                        error: Box::new(error),
                    });
                }
            }
        }

        Ok(ArchiveOutcome {
            outputs: published_outputs,
            size_delta: total_size_delta,
            links_skipped,
        })
    }

    /// Convert the job's private, already-verified source snapshot exactly once.
    fn convert_rar_to_pax_tar(
        &self,
        snapshot: &Path,
        cancellation: Option<&CancellationToken>,
    ) -> Result<tempfile::NamedTempFile, ArchiveError> {
        let runner = self.runner.as_ref().ok_or_else(|| {
            ArchiveError::Validation(
                "RAR decoding requires a verified private engine bundle".into(),
            )
        })?;
        let token = cancellation.cloned().unwrap_or_default();
        let total_limit = stream_limit(&self.limits);
        let temp_tar = tempfile::Builder::new()
            .prefix(".entropy-rar-tar-")
            .tempfile()?;
        let mut source_argument = OsString::from("@");
        source_argument.push(snapshot);
        // -P preserves unsafe names in this *archive-to-archive* copy. Rust must
        // reject the original namespace, not accept bsdtar-sanitized aliases.
        let spec = ProcessSpec::new(
            EngineKind::Bsdtar,
            [
                OsString::from("-cP"),
                OsString::from("--format"),
                OsString::from("pax"),
                OsString::from("-f"),
                temp_tar.path().as_os_str().to_owned(),
                source_argument,
            ],
        )
        .output_file_limit(total_limit)
        .wall_timeout(std::time::Duration::from_secs(300));
        runner.run_blocking(spec, token, None)?;
        Ok(temp_tar)
    }

    /// Handles `Inspect` operation: publishes one JSON report of every archive.
    fn execute_inspect(
        &self,
        req: &JobRequest,
        context: &JobContext,
    ) -> Result<ArchiveOutcome, ArchiveError> {
        #[derive(Serialize)]
        struct InspectionRecord<'a> {
            input: &'a Path,
            inspection: ArchiveInspection,
        }
        let first = req.inputs.first().ok_or_else(|| {
            ArchiveError::Validation("Inspect requires at least one archive".into())
        })?;
        let mut records = Vec::with_capacity(req.inputs.len());
        for (index, input) in req.inputs.iter().enumerate() {
            cancelled(Some(&context.cancellation))?;
            let inspection =
                self.inspect_archive_cancellable(input, Some(&context.cancellation))?;
            records.push(InspectionRecord { input, inspection });
            archive_progress(
                context,
                index,
                req.inputs.len(),
                input.display().to_string(),
            );
        }
        let directory = match &req.output.location {
            OutputLocation::Directory(directory) => directory.clone(),
            OutputLocation::SameDirectory => first
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
        };
        let directory = if directory.is_absolute() {
            directory
        } else {
            std::env::current_dir()?.join(directory)
        };
        fs::create_dir_all(&directory)?;
        let destination = directory.join(format!("entropy-inspect-{}.json", req.id));
        let mut transaction = OutputTransaction::new(destination, req.output.collision)?;
        let report = transaction.commit_json_report(&records, &context.cancellation)?;
        Ok(ArchiveOutcome {
            outputs: vec![report],
            size_delta: 0,
            links_skipped: 0,
        })
    }
}

fn archive_progress(context: &JobContext, index: usize, total: usize, current: String) {
    let completed = index as u64 + 1;
    let total = total as u64;
    context.send_progress(JobProgress {
        completed_items: completed,
        total_items: total,
        fraction: (completed as f64 / total.max(1) as f64).clamp(0.0, 1.0),
        current_item: Some(current),
    });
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
            Ok(Err(ArchiveError::Published { outputs, error })) => JobResult {
                id: job_id,
                status: if matches!(*error, ArchiveError::Cancelled) {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                },
                outputs,
                errors: vec![(*error).into()],
                duration_ms,
                size_delta: None,
            },
            Ok(Ok(outcome)) => JobResult {
                id: job_id,
                status: JobStatus::Completed,
                outputs: outcome.outputs,
                errors: if outcome.links_skipped == 0 {
                    Vec::new()
                } else {
                    vec![JobError::ArchiveLinksSkipped {
                        count: outcome.links_skipped,
                    }]
                },
                duration_ms,
                size_delta: Some(outcome.size_delta),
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
    async fn test_skip_fixture_symlink_tar() {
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
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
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

    #[cfg(unix)]
    #[tokio::test]
    async fn test_create_archive_skips_nested_symlinks_without_following() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("src_symlink");
        fs::create_dir(&src_dir).unwrap();
        fs::write(src_dir.join("regular.txt"), b"Regular content").unwrap();

        let outside_file = temp.path().join("secret.txt");
        fs::write(&outside_file, b"CONFIDENTIAL").unwrap();
        let link = src_dir.join("symlink_to_secret.txt");
        std::os::unix::fs::symlink(&outside_file, &link).unwrap();
        let directory_link = src_dir.join("symlink_to_parent");
        std::os::unix::fs::symlink(temp.path(), &directory_link).unwrap();

        let out_dir = temp.path().join("out");
        let backend = ArchiveBackend::new();
        for format in [ArchiveFormat::Zip, ArchiveFormat::TarGz] {
            let (ctx, _) = test_context();
            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::CreateArchive,
                inputs: vec![src_dir.clone()],
                output: sample_spec(&out_dir),
                options: OperationOptions::CreateArchive(CreateArchiveOptions {
                    format,
                    compression_level: Some(6),
                }),
            };

            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
            assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
            // Inspection rejects any link entry, including one pointing outside the archive.
            let inspection = backend.inspect_archive(&res.outputs[0]).unwrap();
            let names: Vec<_> = inspection
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            assert_eq!(names, ["src_symlink", "src_symlink/regular.txt"]);
            assert_eq!(
                inspection.total_uncompressed_bytes,
                b"Regular content".len() as u64
            );
        }
        assert_eq!(fs::read_link(&link).unwrap(), outside_file);
        assert_eq!(fs::read_link(&directory_link).unwrap(), temp.path());
        assert_eq!(fs::read(&outside_file).unwrap(), b"CONFIDENTIAL");
        assert_eq!(
            fs::read(src_dir.join("regular.txt")).unwrap(),
            b"Regular content"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_create_archive_rejects_symlink_input() {
        let temp = tempdir().unwrap();
        let target = temp.path().join("secret.txt");
        fs::write(&target, b"CONFIDENTIAL").unwrap();
        let link = temp.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let out_dir = temp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();

        let (ctx, _) = test_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![link.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            }),
        };

        let res = ArchiveBackend::new().execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(res.outputs.is_empty());
        let expected: JobError = ArchiveError::SymlinkProhibited(link).into();
        assert_eq!(
            format!("{:?}", res.errors[0]),
            format!("{expected:?}"),
            "{:?}",
            res.errors
        );
        assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 0);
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
            assert_eq!(info.format, ArchiveInspectionFormat::Zip);
            assert!(info.entry_count > 0);
            assert!(info.total_uncompressed_bytes > 0);
        }

        if tar_fixture.exists() {
            let info = backend.inspect_archive(&tar_fixture).unwrap();
            assert_eq!(info.format, ArchiveInspectionFormat::Tar);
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
    async fn test_extract_tar_skips_symlink_and_hardlink() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("links.tar");
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, b"untouched").unwrap();
        {
            let mut tar = Builder::new(File::create(&tar_path).unwrap());
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            tar.append_link(&mut header, "sym", "../outside.txt")
                .unwrap();
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Link);
            header.set_size(0);
            tar.append_link(&mut header, "hard", "target.txt").unwrap();
            let mut header = Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o644);
            tar.append_data(&mut header, "target.txt", &b"data"[..])
                .unwrap();
            tar.finish().unwrap();
        }

        let dest = temp.path().join("tar_out");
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

        let res = ArchiveBackend::new().execute(req.clone(), ctx).await;
        assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
        assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
        assert_eq!(fs::read(dest.join("target.txt")).unwrap(), b"data");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
        assert_eq!(fs::read(outside).unwrap(), b"untouched");

        let limited_dest = temp.path().join("limited_tar_out");
        let (ctx, _) = test_context();
        let limited = ArchiveBackend::with_limits(ArchiveLimits {
            max_files: 2,
            ..ArchiveLimits::default()
        });
        let limited_result = limited
            .execute(
                JobRequest {
                    options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                        destination: limited_dest.clone(),
                    }),
                    ..req
                },
                ctx,
            )
            .await;
        assert_eq!(limited_result.status, JobStatus::Failed);
        assert!(!limited_dest.exists());
    }

    #[tokio::test]
    async fn test_extract_zip_skips_symlink_but_still_bounds_its_payload() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("links.zip");
        {
            let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
            zip.add_symlink("sym", "../outside.txt", SimpleFileOptions::default())
                .unwrap();
            zip.start_file("regular.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"data").unwrap();
            zip.finish().unwrap();
        }

        let dest = temp.path().join("zip_out");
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
        let res = ArchiveBackend::new().execute(req.clone(), ctx).await;
        assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
        assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 1 }]);
        assert_eq!(fs::read(dest.join("regular.txt")).unwrap(), b"data");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);

        let limited_dest = temp.path().join("limited_zip_out");
        let (ctx, _) = test_context();
        let limited = ArchiveBackend::with_limits(ArchiveLimits {
            max_entry_bytes: 4,
            ..ArchiveLimits::default()
        });
        let limited_result = limited
            .execute(
                JobRequest {
                    options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                        destination: limited_dest.clone(),
                    }),
                    ..req
                },
                ctx,
            )
            .await;
        assert_eq!(limited_result.status, JobStatus::Failed);
        assert!(!limited_dest.exists());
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

    #[tokio::test]
    async fn test_convert_zip_to_tar_and_targz() {
        let temp = tempdir().unwrap();
        let src_dir = temp.path().join("source");
        fs::create_dir(&src_dir).unwrap();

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

    #[test]
    fn pax_size_override_is_bounded_before_tar_reads_body() {
        let temp = tempdir().unwrap();
        let tar_path = temp.path().join("pax.tar");
        let mut builder = Builder::new(File::create(&tar_path).unwrap());
        let record = b"15 size=100000\n";
        let mut pax = Header::new_ustar();
        pax.set_entry_type(EntryType::XHeader);
        pax.set_size(record.len() as u64);
        builder
            .append_data(&mut pax, "PaxHeaders/big.bin", &record[..])
            .unwrap();
        let mut file = Header::new_ustar();
        file.set_entry_type(EntryType::Regular);
        file.set_size(0);
        builder
            .append_data(&mut file, "big.bin", io::empty())
            .unwrap();
        builder.finish().unwrap();

        let backend = ArchiveBackend::with_limits(ArchiveLimits {
            max_entry_bytes: 1024,
            ..ArchiveLimits::default()
        });
        let error = backend.inspect_archive(&tar_path).unwrap_err();
        assert!(
            error.to_string().contains("TAR entry exceeds quota"),
            "{error}"
        );
    }

    fn gzip_member(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_inspection_drains_every_member_and_checks_crc() {
        let temp = tempdir().unwrap();
        let valid = temp.path().join("joined.txt.gz");
        let mut bytes = gzip_member(b"hello ");
        let second = gzip_member(b"world");
        bytes.extend_from_slice(&second);
        fs::write(&valid, &bytes).unwrap();
        let info = ArchiveBackend::new().inspect_archive(&valid).unwrap();
        assert_eq!(info.format, ArchiveInspectionFormat::Gzip);
        assert_eq!(info.total_uncompressed_bytes, 11);
        assert_eq!(info.entries[0].name, "joined.txt");

        // Corrupt the CRC of the second member only.
        let crc = bytes.len() - 8;
        bytes[crc] ^= 0xff;
        let corrupt = temp.path().join("corrupt.txt.gz");
        fs::write(&corrupt, &bytes).unwrap();
        assert!(ArchiveBackend::new().inspect_archive(&corrupt).is_err());
    }

    #[test]
    fn tar_inside_gzip_is_reported_as_tar_gz() {
        let temp = tempdir().unwrap();
        let mut builder = Builder::new(Vec::new());
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_size(3);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "a.txt", &b"abc"[..])
            .unwrap();
        let tar = builder.into_inner().unwrap();
        // Neutral name: detection must come from the decoded header, not the extension.
        let path = temp.path().join("payload.gz");
        fs::write(&path, gzip_member(&tar)).unwrap();
        let info = ArchiveBackend::new().inspect_archive(&path).unwrap();
        assert_eq!(info.format, ArchiveInspectionFormat::TarGz);
        assert_eq!(info.entries[0].name, "a.txt");
    }

    #[tokio::test]
    async fn empty_root_directory_round_trips_through_tar() {
        let temp = tempdir().unwrap();
        let empty = temp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let out = temp.path().join("out");
        fs::create_dir(&out).unwrap();
        let (ctx, _) = test_context();
        let res = ArchiveBackend::new()
            .execute(
                JobRequest {
                    id: JobId::new(),
                    operation: OperationId::CreateArchive,
                    inputs: vec![empty],
                    output: sample_spec(&out),
                    options: OperationOptions::CreateArchive(CreateArchiveOptions {
                        format: ArchiveFormat::Tar,
                        compression_level: None,
                    }),
                },
                ctx,
            )
            .await;
        assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
        let info = ArchiveBackend::new()
            .inspect_archive(&res.outputs[0])
            .unwrap();
        assert_eq!(info.entries.len(), 1);
        assert!(info.entries[0].is_dir);
        assert_eq!(info.entries[0].name, "empty");
    }

    #[tokio::test]
    async fn extraction_never_replaces_existing_empty_directory() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("one.zip");
        let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
        zip.start_file("one.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"1").unwrap();
        zip.finish().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let (ctx, _) = test_context();
        let res = ArchiveBackend::new()
            .execute(
                JobRequest {
                    id: JobId::new(),
                    operation: OperationId::ExtractArchive,
                    inputs: vec![zip_path],
                    output: sample_spec(&dest),
                    options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                        destination: dest.clone(),
                    }),
                },
                ctx,
            )
            .await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(
            matches!(res.errors[0], JobError::OutputCollision { .. }),
            "{:?}",
            res.errors
        );
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn inspect_publishes_json_report() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("report.zip");
        let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
        zip.start_file("inner.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"inner").unwrap();
        zip.finish().unwrap();
        let reports = temp.path().join("reports");
        let (ctx, _) = test_context();
        let res = ArchiveBackend::new()
            .execute(
                JobRequest {
                    id: JobId::new(),
                    operation: OperationId::Inspect,
                    inputs: vec![zip_path],
                    output: sample_spec(&reports),
                    options: OperationOptions::Inspect,
                },
                ctx,
            )
            .await;
        assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&res.outputs[0]).unwrap()).unwrap();
        assert_eq!(report[0]["inspection"]["format"], "Zip");
        assert_eq!(report[0]["inspection"]["entries"][0]["name"], "inner.txt");
        assert_eq!(
            report[0]["inspection"]["entries"][0]["uncompressed_size"],
            5
        );
    }
}
