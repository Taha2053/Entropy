use std::io;
use std::path::PathBuf;

use entropy_core::jobs::JobError;

use crate::EngineError;

pub(super) const METADATA_LIMIT: u64 = 16 * 1024 * 1024;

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

pub(super) fn enforce_inspection_limits(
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
