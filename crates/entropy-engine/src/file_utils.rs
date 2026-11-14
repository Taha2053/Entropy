//! File utilities processing backend for general files.
//!
//! Provides transactional file operations:
//! - **Batch Rename**: Unicode normalization (NFC), `{name}` and `{n}` pattern expansion,
//!   strict rejection of path separators, control characters, empty names, and reserved dot names (`.`/`..`),
//!   preflight collision detection, no-replace publication, and a separate rollback staging phase.
//!   Failed recovery preserves and reports every surviving recovery path instead of overwriting originals.
//! - **Duplicate Detection**: Grouping by size, bounded streaming BLAKE3 hashing, byte-by-byte
//!   equality confirmation, non-mutating analysis, progress reporting, and cancellation support.
//! - **Inspect**: Sniffing file kind, MIME type, exact byte size, and streaming BLAKE3 hash without fake output.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use blake3::Hasher;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, JobError, JobId, JobProgress, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation,
};

use crate::output::OutputTransaction;
use crate::scheduler::{Backend, JobContext};

const MAX_RENAME_INPUTS: usize = 10_000;
const MAX_SCAN_ENTRIES: usize = 100_000;
const MAX_SCAN_DEPTH: usize = 64;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_SCAN_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const MAX_COLLISION_ATTEMPTS: u32 = 10_000;
const MAX_INSPECT_INPUTS: usize = 10_000;
const MAX_SCAN_PATH_BYTES: usize = 16 * 1024 * 1024;

fn utility_error(error: impl std::fmt::Display) -> JobError {
    JobError::EngineFailed {
        message: error.to_string(),
    }
}

fn path_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn absolute_entry(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "parent traversal is not allowed",
                ));
            }
            std::path::Component::CurDir => {}
            _ => clean.push(component),
        }
    }
    Ok(clean)
}

fn same_file_state(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.is_file()
        && right.is_file()
        && left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.len() == right.len()
        && left.nlink() == right.nlink()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}
// ---------------------------------------------------------------------------
// Helper Data Structures
// ---------------------------------------------------------------------------

/// A group of files identified as exact duplicates.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DuplicateGroup {
    /// Exact byte size of each file in this duplicate group.
    pub size: u64,
    /// Streaming BLAKE3 cryptographic hash of the content.
    pub hash: String,
    /// Absolute paths to the identical files.
    pub files: Vec<PathBuf>,
}

/// Comprehensive summary of duplicate detection across scanned inputs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DuplicateReport {
    /// Total count of regular files evaluated.
    pub total_scanned: usize,
    /// Verified duplicate groups containing 2 or more identical files.
    pub groups: Vec<DuplicateGroup>,
    /// Bytes that can be reclaimed by removing redundant duplicates (all except one per group).
    pub reclaimable_bytes: u64,
}

/// Detailed local file inspection metadata.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InspectInfo {
    /// Path of the inspected filesystem entry.
    pub path: PathBuf,
    /// Categorized file kind.
    pub kind: FileKind,
    /// Detected MIME type string.
    pub mime: String,
    /// Exact byte size (0 for directories).
    pub size: u64,
    /// Streaming BLAKE3 hash in hexadecimal format (empty string for directories).
    pub hash: String,
}

/// Planned destination for one rename source. `base` is the pattern-generated
/// path before any AutoRename suffix, reused if publication loses a race.
#[derive(Debug)]
struct PlannedRename {
    source: PathBuf,
    base: PathBuf,
    destination: PathBuf,
}

/// Staging state for a single file during two-phase rename.
#[derive(Debug)]
struct StagedRename {
    source: PathBuf,
    staging: PathBuf,
    destination: PathBuf,
    base: PathBuf,
    output_index: usize,
}

/// AutoRename candidate `stem (counter).ext` beside `base`. Only the stem is
/// shortened so a maximum-length base still yields a publishable component.
fn auto_rename_path(base: &Path, counter: u32) -> PathBuf {
    const NAME_MAX: usize = 255;
    let stem = base
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    let marker = match base.extension().and_then(|extension| extension.to_str()) {
        Some(extension) => format!(" ({counter}).{extension}"),
        None => format!(" ({counter})"),
    };
    let mut stem_len = stem.len().min(NAME_MAX.saturating_sub(marker.len()));
    while !stem.is_char_boundary(stem_len) {
        stem_len -= 1;
    }
    base.with_file_name(format!("{}{marker}", &stem[..stem_len]))
}

#[derive(Debug)]
struct MoveFailure {
    error: io::Error,
    recovery_paths: Vec<PathBuf>,
}

impl From<io::Error> for MoveFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            recovery_paths: Vec::new(),
        }
    }
}

impl std::fmt::Display for MoveFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

// ---------------------------------------------------------------------------
// FileUtilitiesBackend
// ---------------------------------------------------------------------------

/// Asynchronous backend handling Rename, FindDuplicates, and Inspect operations.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileUtilitiesBackend;

impl FileUtilitiesBackend {
    /// Create a new `FileUtilitiesBackend`.
    pub fn new() -> Self {
        Self
    }

    // -----------------------------------------------------------------------
    // Rename Helpers
    // -----------------------------------------------------------------------

    /// Normalize and validate a target filename given an input path, rename pattern, and sequence number.
    ///
    /// - Normalizes Unicode to NFC.
    /// - Expands `{name}` with the original stem (NFC-normalized).
    /// - Expands `{n}` with the sequence number.
    /// - Preserves the original extension if the pattern does not explicitly contain a dot.
    /// - Strictly rejects path separators (`/`, `\`), control characters, empty names, and reserved dot names (`.`, `..`).
    pub fn generate_and_validate_name(
        input: &Path,
        pattern: &str,
        seq: u32,
    ) -> Result<String, JobError> {
        let orig_stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let orig_ext = input.extension().and_then(|s| s.to_str());

        let stem_nfc: String = orig_stem.nfc().collect();
        let pat_nfc: String = pattern.nfc().collect();

        let expanded = pat_nfc
            .replace("{name}", &stem_nfc)
            .replace("{n}", &seq.to_string());
        let expanded: String = expanded.nfc().collect();

        let filename = match orig_ext {
            Some(ext) => {
                let ext_nfc: String = ext.nfc().collect();
                if pat_nfc.contains('.') {
                    expanded
                } else {
                    format!("{}.{}", expanded, ext_nfc)
                }
            }
            None => expanded,
        };

        Self::validate_filename(&filename)?;
        Ok(filename)
    }

    /// Validate that a generated filename is secure and valid.
    pub fn validate_filename(filename: &str) -> Result<(), JobError> {
        if filename.is_empty() || filename.trim().is_empty() {
            return Err(JobError::InvalidRequest {
                message: "generated filename is empty".to_string(),
            });
        }

        if filename == "." || filename == ".." {
            return Err(JobError::InvalidRequest {
                message: format!("generated filename is a reserved dot name: {:?}", filename),
            });
        }

        if filename.contains('/') || filename.contains('\\') {
            return Err(JobError::InvalidRequest {
                message: format!(
                    "generated filename contains path separators: {:?}",
                    filename
                ),
            });
        }

        if filename.chars().any(|c| c.is_control() || c == '\0') {
            return Err(JobError::InvalidRequest {
                message: format!(
                    "generated filename contains control characters: {:?}",
                    filename
                ),
            });
        }

        Ok(())
    }

    /// Preflight rename plans, resolving collisions, aliases, and swaps.
    ///
    /// Returns planned `(source, destination)` pairs for all inputs.
    pub fn plan_renames(&self, request: &JobRequest) -> Result<Vec<(PathBuf, PathBuf)>, JobError> {
        Ok(self
            .plan_renames_cancellable(request, &CancellationToken::new())?
            .into_iter()
            .map(|planned| (planned.source, planned.destination))
            .collect())
    }

    fn plan_renames_cancellable(
        &self,
        request: &JobRequest,
        cancellation: &CancellationToken,
    ) -> Result<Vec<PlannedRename>, JobError> {
        if request.inputs.len() > MAX_RENAME_INPUTS {
            return Err(utility_error("rename input count exceeds 10,000"));
        }
        if request.inputs.is_empty() {
            return Err(JobError::InvalidRequest {
                message: "no input files specified for rename".to_string(),
            });
        }

        let rename_opts = match &request.options {
            OperationOptions::Rename(opts) => opts,
            other => {
                return Err(JobError::InvalidRequest {
                    message: format!("expected RenameOptions, got {:?}", other),
                });
            }
        };

        if rename_opts.pattern.is_empty() || rename_opts.pattern.len() > 4096 {
            return Err(JobError::InvalidRequest {
                message: "rename pattern must contain 1 to 4096 bytes".to_string(),
            });
        }

        // Reject aliases and links before moving any source. Secure parent opens also
        // prevent a replaced ancestor from redirecting later filesystem operations.
        let mut source_paths = Vec::with_capacity(request.inputs.len());
        let mut unique_sources = HashSet::new();
        for input in &request.inputs {
            if cancellation.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let abs = absolute_entry(input).map_err(utility_error)?;
            secure_parent(&abs).map_err(utility_error)?;
            let metadata = fs::symlink_metadata(&abs).map_err(utility_error)?;
            if !metadata.is_file() && !metadata.is_dir() {
                return Err(utility_error(format!(
                    "rename source is not a regular file or directory: {}",
                    abs.display()
                )));
            }
            if !unique_sources.insert(abs.clone()) {
                return Err(utility_error(format!(
                    "duplicate rename source: {}",
                    abs.display()
                )));
            }
            source_paths.push(abs);
        }
        for source in &source_paths {
            if source
                .ancestors()
                .skip(1)
                .any(|ancestor| unique_sources.contains(ancestor))
            {
                return Err(utility_error(
                    "rename inputs contain both an entry and its ancestor",
                ));
            }
        }

        let source_set: HashSet<PathBuf> = source_paths.iter().cloned().collect();
        let mut planned_destinations: Vec<PathBuf> = Vec::with_capacity(source_paths.len());
        let mut bases: Vec<PathBuf> = Vec::with_capacity(source_paths.len());
        let mut planned_set: HashSet<PathBuf> = HashSet::with_capacity(source_paths.len());

        // Generate preliminary destination filenames
        for (idx, source) in source_paths.iter().enumerate() {
            if cancellation.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let seq = rename_opts
                .start_number
                .checked_add(idx as u32)
                .ok_or_else(|| JobError::InvalidRequest {
                    message: "rename sequence number overflowed u32".to_string(),
                })?;

            let new_name = Self::generate_and_validate_name(source, &rename_opts.pattern, seq)?;

            let dest_dir = match &request.output.location {
                OutputLocation::SameDirectory => source
                    .parent()
                    .ok_or_else(|| JobError::InvalidRequest {
                        message: format!(
                            "input path has no parent directory: {}",
                            source.display()
                        ),
                    })?
                    .to_path_buf(),
                OutputLocation::Directory(dir) => absolute_entry(dir).map_err(utility_error)?,
            };
            ensure_directory(&dest_dir).map_err(utility_error)?;
            if source.is_dir() && dest_dir.starts_with(source) {
                return Err(utility_error("cannot rename a directory into itself"));
            }

            let base = dest_dir.join(&new_name);
            let mut target_dest = base.clone();

            // Handle collision policies
            match request.output.collision {
                CollisionPolicy::Fail => {
                    // 1. Intra-batch collision: two different files targeting same destination
                    if planned_set.contains(&target_dest) {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                    // 2. External collision: destination exists on disk and is NOT one of the sources in this batch
                    if path_present(&target_dest).map_err(utility_error)?
                        && !source_set.contains(&target_dest)
                    {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                }
                CollisionPolicy::AutoRename => {
                    // If target collides with earlier plan or with external file, generate auto-rename suffix
                    let mut counter = 1u32;
                    while planned_set.contains(&target_dest)
                        || (path_present(&target_dest).map_err(utility_error)?
                            && !source_set.contains(&target_dest))
                    {
                        if cancellation.is_cancelled() {
                            return Err(JobError::Cancelled);
                        }
                        if counter > MAX_COLLISION_ATTEMPTS {
                            return Err(utility_error(
                                "rename collision search exceeds 10,000 attempts",
                            ));
                        }
                        target_dest = auto_rename_path(&base, counter);
                        counter += 1;
                    }
                }
                CollisionPolicy::Skip => {
                    if planned_set.contains(&target_dest)
                        || (path_present(&target_dest).map_err(utility_error)?
                            && !source_set.contains(&target_dest))
                    {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                }
            }

            planned_set.insert(target_dest.clone());
            planned_destinations.push(target_dest);
            bases.push(base);
        }

        Ok(source_paths
            .into_iter()
            .zip(bases)
            .zip(planned_destinations)
            .map(|((source, base), destination)| PlannedRename {
                source,
                base,
                destination,
            })
            .collect())
    }

    /// Stage every source, then publish without replacement. Recovery is deliberately
    /// not cancellable: cancelling a job must not abandon its originals mid-rollback.
    async fn execute_rename(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let mut staged = Vec::new();
        let mut published = 0;
        let mut retained_paths = Vec::new();
        let outcome = (|| -> Result<Vec<PathBuf>, JobError> {
            let plan = self.plan_renames_cancellable(&request, &context.cancellation)?;
            let mut outputs: Vec<PathBuf> = plan
                .iter()
                .map(|planned| planned.destination.clone())
                .collect();
            // Names an AutoRename retry must never take: every batch source
            // (rollback restores there) and every planned destination.
            let mut reserved: HashSet<PathBuf> = plan
                .iter()
                .flat_map(|planned| [planned.source.clone(), planned.destination.clone()])
                .collect();
            for (output_index, planned) in plan.into_iter().enumerate() {
                if context.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                if planned.source == planned.destination {
                    continue;
                }
                let staging = planned
                    .source
                    .parent()
                    .unwrap()
                    .join(format!(".entropy-stage-{}", uuid::Uuid::new_v4()));
                rename_noreplace(&planned.source, &staging).map_err(utility_error)?;
                staged.push(StagedRename {
                    source: planned.source,
                    staging,
                    destination: planned.destination,
                    base: planned.base,
                    output_index,
                });
                let item = staged.last().unwrap();
                let metadata = fs::symlink_metadata(&item.staging).map_err(utility_error)?;
                if !metadata.is_file() && !metadata.is_dir() {
                    return Err(utility_error(
                        "rename source was replaced by an unsupported filesystem entry",
                    ));
                }
            }
            let auto_rename = matches!(request.output.collision, CollisionPolicy::AutoRename);
            for index in 0..staged.len() {
                if context.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                let mut counter = 0u32;
                loop {
                    let item = &staged[index];
                    let error = match Self::move_file_robust(
                        &item.staging,
                        &item.destination,
                        &context.cancellation,
                    ) {
                        Ok(()) => break,
                        Err(error) => error,
                    };
                    if auto_rename
                        && error.error.kind() == io::ErrorKind::AlreadyExists
                        && error.recovery_paths.is_empty()
                    {
                        // Another writer took the name after planning. The
                        // no-replace publication left it intact; try the next
                        // unreserved candidate instead of failing the batch.
                        let next = loop {
                            counter += 1;
                            if counter > MAX_COLLISION_ATTEMPTS {
                                return Err(utility_error(
                                    "rename collision search exceeds 10,000 attempts",
                                ));
                            }
                            if context.is_cancelled() {
                                return Err(JobError::Cancelled);
                            }
                            let candidate = auto_rename_path(&item.base, counter);
                            if !reserved.contains(&candidate)
                                && !path_present(&candidate).map_err(utility_error)?
                            {
                                break candidate;
                            }
                        };
                        outputs[item.output_index] = next.clone();
                        reserved.insert(next.clone());
                        staged[index].destination = next;
                        continue;
                    }
                    retained_paths.extend(error.recovery_paths.iter().cloned());
                    if error.error.kind() == io::ErrorKind::Interrupted
                        && context.is_cancelled()
                        && error.recovery_paths.is_empty()
                    {
                        return Err(JobError::Cancelled);
                    }
                    return Err(utility_error(format!(
                        "failed to publish {}: {}",
                        item.destination.display(),
                        error
                    )));
                }
                published += 1;
                #[cfg(test)]
                RENAME_AFTER_PUBLISH.with(|hook| {
                    if let Some(hook) = hook.borrow_mut().as_mut() {
                        hook(published);
                    }
                });
                context.send_progress(JobProgress {
                    completed_items: published as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: published as f64 / staged.len() as f64,
                    current_item: Some(staged[index].destination.display().to_string()),
                });
            }
            Ok(outputs)
        })();
        match outcome {
            Ok(outputs) => JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs,
                errors: Vec::new(),
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: Some(0),
            },
            Err(error) => {
                let cancelled = matches!(error, JobError::Cancelled);
                let (mut recovery_paths, rollback_errors) =
                    Self::rollback_renames(&mut staged, published);
                recovery_paths.extend(retained_paths);
                let status = if cancelled && rollback_errors.is_empty() {
                    JobStatus::Cancelled
                } else {
                    JobStatus::Failed
                };
                let mut errors = vec![error];
                errors.extend(rollback_errors);
                JobResult {
                    id: request.id,
                    status,
                    outputs: recovery_paths,
                    errors,
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                }
            }
        }
    }

    fn rollback_renames(
        staged: &mut [StagedRename],
        published: usize,
    ) -> (Vec<PathBuf>, Vec<JobError>) {
        let mut errors = Vec::new();
        let mut recovery_paths = Vec::new();
        // Vacate ALL published destinations before restoring ANY source: a
        // destination can itself be another item's original source.
        for item in &mut staged[..published] {
            let recovery = item
                .destination
                .parent()
                .unwrap()
                .join(format!(".entropy-recovery-{}", uuid::Uuid::new_v4()));
            match rename_noreplace(&item.destination, &recovery) {
                Ok(()) => item.staging = recovery,
                Err(error) => {
                    errors.push(utility_error(format!(
                        "rollback could not initially restage {} for original {}; attempting no-replace restoration: {}",
                        item.destination.display(),
                        item.source.display(),
                        error
                    )));
                    item.staging = item.destination.clone();
                }
            }
        }
        let recovery_token = CancellationToken::new();
        for item in staged.iter().rev() {
            if let Err(error) = Self::move_file_robust(&item.staging, &item.source, &recovery_token)
            {
                recovery_paths.extend(error.recovery_paths.iter().cloned());
                errors.push(utility_error(format!(
                    "rollback could not restore {}; recovery data retained at {}: {}",
                    item.source.display(),
                    item.staging.display(),
                    error
                )));
                recovery_paths.push(item.staging.clone());
            }
        }
        (recovery_paths, errors)
    }

    /// Copy across devices only through a hidden, validated destination-side
    /// stage. Until source removal succeeds, both copies remain recoverable.
    fn move_file_robust(
        from: &Path,
        to: &Path,
        cancellation: &CancellationToken,
    ) -> Result<(), MoveFailure> {
        if cancellation.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "rename cancelled").into());
        }
        match rename_noreplace(from, to) {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::CrossesDevices
                    || error.raw_os_error() == Some(libc::EXDEV) =>
            {
                Self::copy_then_remove(from, to, cancellation)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn copy_then_remove(
        from: &Path,
        to: &Path,
        cancellation: &CancellationToken,
    ) -> Result<(), MoveFailure> {
        use std::io::Write;
        use std::os::unix::fs::MetadataExt;
        let mut source = open_regular(from)?;
        let metadata = source.metadata()?;
        if metadata.len() > MAX_FILE_BYTES {
            return Err(io::Error::other("cross-device rename exceeds 64 GiB").into());
        }
        let staging = to
            .parent()
            .ok_or_else(|| io::Error::other("missing destination parent"))?
            .join(format!(".entropy-stage-{}", uuid::Uuid::new_v4()));
        let mut destination = create_regular(&staging)?;
        let mut published = false;
        let result = (|| -> io::Result<()> {
            let mut remaining = metadata.len();
            let mut buffer = [0; 65536];
            let mut copied_hash = Hasher::new();
            while remaining > 0 {
                if cancellation.is_cancelled() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "rename cancelled",
                    ));
                }
                let limit = remaining.min(buffer.len() as u64) as usize;
                let count = source.read(&mut buffer[..limit])?;
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "source changed during rename",
                    ));
                }
                destination.write_all(&buffer[..count])?;
                copied_hash.update(&buffer[..count]);
                remaining -= count as u64;
            }
            let unchanged = |current: &fs::Metadata| {
                current.dev() == metadata.dev()
                    && current.ino() == metadata.ino()
                    && current.len() == metadata.len()
                    && current.mtime() == metadata.mtime()
                    && current.mtime_nsec() == metadata.mtime_nsec()
                    && current.ctime() == metadata.ctime()
                    && current.ctime_nsec() == metadata.ctime_nsec()
            };
            if !unchanged(&source.metadata()?) {
                return Err(io::Error::other("source changed during rename"));
            }
            destination.set_permissions(metadata.permissions())?;
            // A rename must not present the moved file as newly modified.
            destination.set_times(
                fs::FileTimes::new()
                    .set_accessed(metadata.accessed()?)
                    .set_modified(metadata.modified()?),
            )?;
            destination.sync_all()?;
            // Reopen and hash the completed copy before exposing its final name.
            let copied = Self::stream_blake3_hash(&staging, cancellation)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, "rename cancelled"))?;
            if copied != copied_hash.finalize() || !unchanged(&open_regular(from)?.metadata()?) {
                return Err(io::Error::other("cross-device copy validation failed"));
            }
            if cancellation.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "rename cancelled",
                ));
            }
            rename_noreplace(&staging, to)?;
            published = true;
            remove_entry(from)
        })();
        drop(destination);
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let cleanup_path = if published { to } else { &staging };
                match remove_entry(cleanup_path) {
                    Ok(()) => Err(error.into()),
                    Err(cleanup) => Err(MoveFailure {
                        error: io::Error::other(format!(
                            "{error}; cleanup failed at {}: {cleanup}; original retained at {}",
                            cleanup_path.display(),
                            from.display()
                        )),
                        recovery_paths: vec![cleanup_path.to_path_buf()],
                    }),
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Duplicate Detection Helpers
    // -----------------------------------------------------------------------

    /// Stream a file through BLAKE3 hasher in bounded 64 KiB chunks, checking for cancellation.
    pub fn stream_blake3_hash(
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Option<blake3::Hash>, io::Error> {
        let file = open_regular(path)?;
        let metadata = file.metadata()?;
        let length = metadata.len();
        if length > MAX_FILE_BYTES {
            return Err(io::Error::other("file exceeds 64 GiB"));
        }
        let mut reader = io::BufReader::with_capacity(65536, file.take(length));
        let mut bytes_read = 0;
        let mut hasher = Hasher::new();
        let mut buf = [0u8; 65536];

        loop {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            bytes_read += n as u64;
        }

        if bytes_read != length
            || !same_file_state(&metadata, &reader.get_ref().get_ref().metadata()?)
            || !same_file_state(&metadata, &open_regular(path)?.metadata()?)
        {
            return Err(io::Error::other(format!(
                "file changed while hashing: {}",
                path.display()
            )));
        }
        Ok(Some(hasher.finalize()))
    }

    /// Compare two files byte-by-byte in bounded 64 KiB chunks, checking for cancellation.
    pub fn compare_file_bytes(
        path_a: &Path,
        path_b: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Option<bool>, io::Error> {
        let file_a = open_regular(path_a)?;
        let file_b = open_regular(path_b)?;
        let metadata_a = file_a.metadata()?;
        let metadata_b = file_b.metadata()?;
        let length = metadata_a.len();
        if length != metadata_b.len() {
            return Ok(Some(false));
        }
        if length > MAX_FILE_BYTES {
            return Err(io::Error::other("file exceeds 64 GiB"));
        }
        let file_a = file_a.take(length);
        let file_b = file_b.take(length);
        let mut reader_a = io::BufReader::with_capacity(65536, file_a);
        let mut reader_b = io::BufReader::with_capacity(65536, file_b);
        let mut buf_a = [0u8; 65536];
        let mut buf_b = [0u8; 65536];
        let mut remaining = length;

        loop {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            if remaining == 0 {
                if !same_file_state(&metadata_a, &reader_a.get_ref().get_ref().metadata()?)
                    || !same_file_state(&metadata_b, &reader_b.get_ref().get_ref().metadata()?)
                    || !same_file_state(&metadata_a, &open_regular(path_a)?.metadata()?)
                    || !same_file_state(&metadata_b, &open_regular(path_b)?.metadata()?)
                {
                    return Err(io::Error::other("file changed during duplicate comparison"));
                }
                return Ok(Some(true));
            }
            let n_a = remaining.min(buf_a.len() as u64) as usize;
            reader_a.read_exact(&mut buf_a[..n_a])?;
            reader_b.read_exact(&mut buf_b[..n_a])?;
            remaining -= n_a as u64;
            if buf_a[..n_a] != buf_b[..n_a] {
                return Ok(Some(false));
            }
        }
    }

    /// Detect duplicate files across given paths without mutation.
    pub fn detect_duplicates(
        &self,
        inputs: &[PathBuf],
        cancellation: &CancellationToken,
        progress_tracker: Option<&(dyn Fn(JobProgress) + Send + Sync)>,
    ) -> Result<Option<DuplicateReport>, JobError> {
        use std::os::unix::fs::MetadataExt;
        let mut candidate_files: Vec<PathBuf> = Vec::new();
        let mut snapshots = HashMap::new();
        let mut seen = HashSet::new();
        let mut entries = 0usize;
        let mut scan_bytes = 0u64;
        let mut scan_path_bytes = 0usize;
        for input in inputs {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            let input = absolute_entry(input).map_err(utility_error)?;
            secure_parent(&input).map_err(utility_error)?;
            for entry in walkdir::WalkDir::new(&input)
                .follow_links(false)
                .max_depth(MAX_SCAN_DEPTH + 1)
            {
                if cancellation.is_cancelled() {
                    return Ok(None);
                }
                entries += 1;
                if entries > MAX_SCAN_ENTRIES {
                    return Err(utility_error("duplicate scan exceeds 100,000 entries"));
                }
                let entry = entry.map_err(utility_error)?;
                if let Some(report_progress) = progress_tracker {
                    report_progress(JobProgress {
                        completed_items: 0,
                        total_items: 0,
                        fraction: 0.0,
                        current_item: Some(entry.path().display().to_string()),
                    });
                }
                if cancellation.is_cancelled() {
                    return Ok(None);
                }
                if entry.depth() > MAX_SCAN_DEPTH {
                    return Err(utility_error("duplicate scan exceeds depth 64"));
                }
                let metadata = fs::symlink_metadata(entry.path()).map_err(utility_error)?;
                if metadata.file_type().is_symlink() {
                    return Err(utility_error(
                        "duplicate scan does not follow symbolic links",
                    ));
                }
                if !metadata.is_file() {
                    continue;
                }
                if !seen.insert((metadata.dev(), metadata.ino())) {
                    continue;
                }
                if metadata.len() > MAX_FILE_BYTES {
                    return Err(utility_error("file exceeds 64 GiB"));
                }
                scan_bytes = scan_bytes
                    .checked_add(metadata.len())
                    .ok_or_else(|| utility_error("scan byte overflow"))?;
                if scan_bytes > MAX_SCAN_BYTES {
                    return Err(utility_error("duplicate scan exceeds 1 TiB"));
                }
                scan_path_bytes = scan_path_bytes
                    .checked_add(entry.path().as_os_str().len())
                    .ok_or_else(|| utility_error("scan path budget overflow"))?;
                if scan_path_bytes > MAX_SCAN_PATH_BYTES {
                    return Err(utility_error("duplicate scan paths exceed 16 MiB"));
                }
                snapshots.insert(entry.path().to_path_buf(), metadata);
                candidate_files.push(entry.into_path());
            }
        }

        let total_scanned = candidate_files.len();
        if total_scanned < 2 {
            return Ok(Some(DuplicateReport {
                total_scanned,
                groups: Vec::new(),
                reclaimable_bytes: 0,
            }));
        }

        // 1. Group candidate files by size
        let mut size_map: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
        for path in &candidate_files {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            let meta = fs::symlink_metadata(path).map_err(utility_error)?;
            if !same_file_state(&meta, &snapshots[path]) {
                return Err(utility_error(format!(
                    "scan source changed: {}",
                    path.display()
                )));
            }
            size_map.entry(meta.len()).or_default().push(path.clone());
        }

        // Filter out unique file sizes
        let size_candidates: Vec<(u64, Vec<PathBuf>)> = size_map
            .into_iter()
            .filter(|(_, files)| files.len() >= 2)
            .collect();

        let total_candidates: usize = size_candidates.iter().map(|(_, f)| f.len()).sum();
        let processed_counter = Arc::new(AtomicU64::new(0));

        let mut verified_groups: Vec<DuplicateGroup> = Vec::new();
        let mut reclaimable_bytes: u64 = 0;

        // 2. Stream BLAKE3 hashes for size candidates
        for (size, files) in size_candidates {
            if cancellation.is_cancelled() {
                return Ok(None);
            }

            let mut hash_groups: HashMap<blake3::Hash, Vec<PathBuf>> = HashMap::new();

            for file in files {
                if cancellation.is_cancelled() {
                    return Ok(None);
                }

                match Self::stream_blake3_hash(&file, cancellation) {
                    Ok(Some(hash)) => {
                        hash_groups.entry(hash).or_default().push(file.clone());
                    }
                    Ok(None) => return Ok(None),
                    Err(error) => return Err(utility_error(error)),
                }

                let current = processed_counter.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(report_progress) = progress_tracker {
                    let frac = (current as f64 / total_candidates as f64).clamp(0.0, 0.95);
                    report_progress(JobProgress {
                        completed_items: current,
                        total_items: total_candidates as u64,
                        fraction: frac,
                        current_item: Some(file.display().to_string()),
                    });
                }
            }

            // 3. Confirm byte equality within matching hash groups
            for (hash, matching_files) in hash_groups {
                if matching_files.len() < 2 {
                    continue;
                }

                // Partition matching files into byte-equal equivalence classes
                let mut byte_partitions: Vec<Vec<PathBuf>> = Vec::new();

                for candidate in matching_files {
                    if cancellation.is_cancelled() {
                        return Ok(None);
                    }

                    let mut matched = false;
                    for partition in &mut byte_partitions {
                        let representative = &partition[0];
                        match Self::compare_file_bytes(representative, &candidate, cancellation) {
                            Ok(Some(true)) => {
                                partition.push(candidate.clone());
                                matched = true;
                                break;
                            }
                            Ok(Some(false)) => {}
                            Ok(None) => return Ok(None),
                            Err(error) => return Err(utility_error(error)),
                        }
                    }

                    if !matched {
                        byte_partitions.push(vec![candidate]);
                    }
                }

                for mut verified_partition in byte_partitions {
                    if verified_partition.len() >= 2 {
                        verified_partition.sort();
                        // Deleting one name of a multiply-linked inode does not
                        // reclaim its bytes. Retain such an inode as the group's
                        // keeper when present; only independent files count.
                        let independent = verified_partition
                            .iter()
                            .filter(|path| snapshots[*path].nlink() == 1)
                            .count();
                        let redundant_count = independent
                            .saturating_sub(usize::from(independent == verified_partition.len()))
                            as u64;
                        reclaimable_bytes += redundant_count * size;
                        verified_groups.push(DuplicateGroup {
                            size,
                            hash: hash.to_hex().to_string(),
                            files: verified_partition,
                        });
                    }
                }
            }
        }
        for (path, snapshot) in &snapshots {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            let current = open_regular(path)
                .and_then(|file| file.metadata())
                .map_err(utility_error)?;
            if !same_file_state(snapshot, &current) {
                return Err(utility_error(format!(
                    "scan source changed: {}",
                    path.display()
                )));
            }
        }

        verified_groups.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.hash.cmp(&b.hash)));

        Ok(Some(DuplicateReport {
            total_scanned,
            groups: verified_groups,
            reclaimable_bytes,
        }))
    }

    /// Execute duplicate detection under JobContext.
    async fn execute_find_duplicates(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();

        if context.is_cancelled() {
            return Self::cancelled_result(request.id, started_at);
        }

        let ctx_clone = context.clone();
        let progress_cb = move |p: JobProgress| {
            ctx_clone.send_progress(p);
        };

        let report = match self.detect_duplicates(
            &request.inputs,
            &context.cancellation,
            Some(&progress_cb),
        ) {
            Ok(Some(r)) => r,
            Ok(None) => return Self::cancelled_result(request.id, started_at),
            Err(e) => {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![e],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }
        };

        // Report all duplicate files through the structured outputs field
        let mut duplicate_outputs = Vec::new();
        for group in &report.groups {
            for file in &group.files {
                duplicate_outputs.push(file.clone());
            }
        }

        context.send_progress(JobProgress {
            completed_items: report.total_scanned as u64,
            total_items: report.total_scanned as u64,
            fraction: 1.0,
            current_item: None,
        });

        JobResult {
            id: request.id,
            status: JobStatus::Completed,
            outputs: duplicate_outputs,
            errors: Vec::new(),
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: Some(-(report.reclaimable_bytes as i64)),
        }
    }

    // -----------------------------------------------------------------------
    // Inspect Helpers
    // -----------------------------------------------------------------------

    /// Inspect a single file or directory, obtaining real kind, MIME, size, and BLAKE3 hash.
    pub fn inspect_file(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> Result<InspectInfo, JobError> {
        if cancellation.is_cancelled() {
            return Err(JobError::Cancelled);
        }
        let absolute = absolute_entry(path).map_err(utility_error)?;
        secure_parent(&absolute).map_err(utility_error)?;
        let metadata = fs::symlink_metadata(&absolute).map_err(utility_error)?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(utility_error(format!(
                "inspection requires a regular file or directory: {}",
                path.display()
            )));
        }
        let detected = detect_file(&absolute).map_err(utility_error)?;

        let hash = if metadata.is_file() {
            match Self::stream_blake3_hash(&absolute, cancellation) {
                Ok(Some(h)) => h.to_hex().to_string(),
                Ok(None) => return Err(JobError::Cancelled),
                Err(e) => {
                    return Err(JobError::EngineFailed {
                        message: format!("failed to hash {}: {}", path.display(), e),
                    });
                }
            }
        } else {
            String::new()
        };
        if metadata.is_file()
            && !same_file_state(
                &metadata,
                &open_regular(&absolute)
                    .and_then(|file| file.metadata())
                    .map_err(utility_error)?,
            )
        {
            return Err(utility_error(format!(
                "inspection source changed: {}",
                path.display()
            )));
        }

        Ok(InspectInfo {
            path: absolute,
            kind: detected.kind,
            mime: detected.mime,
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            hash,
        })
    }

    /// Inspect all specified paths.
    pub fn inspect_all(
        &self,
        paths: &[PathBuf],
        cancellation: &CancellationToken,
    ) -> (Vec<InspectInfo>, Vec<JobError>) {
        if paths.len() > MAX_INSPECT_INPUTS {
            return (
                Vec::new(),
                vec![utility_error("inspection exceeds 10,000 inputs")],
            );
        }
        let mut infos = Vec::with_capacity(paths.len());
        let mut errors = Vec::new();

        for path in paths {
            if cancellation.is_cancelled() {
                errors.push(JobError::Cancelled);
                break;
            }
            match self.inspect_file(path, cancellation) {
                Ok(info) => infos.push(info),
                Err(err) => errors.push(err),
            }
        }

        (infos, errors)
    }

    /// Execute inspect under JobContext.
    async fn execute_inspect(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let total = request.inputs.len() as u64;

        if context.is_cancelled() {
            return Self::cancelled_result(request.id, started_at);
        }
        if request.inputs.len() > MAX_INSPECT_INPUTS {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![utility_error("inspection exceeds 10,000 inputs")],
                duration_ms: 0,
                size_delta: Some(0),
            };
        }

        let mut outputs = Vec::with_capacity(request.inputs.len());
        let mut infos = Vec::with_capacity(request.inputs.len());
        let mut errors = Vec::new();

        for (idx, path) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                return Self::cancelled_result(request.id, started_at);
            }

            match self.inspect_file(path, &context.cancellation) {
                Ok(info) => infos.push(info),
                Err(err) => {
                    errors.push(err);
                }
            }

            let fraction = ((idx + 1) as f64 / total as f64).clamp(0.0, 1.0);
            context.send_progress(JobProgress {
                completed_items: (idx + 1) as u64,
                total_items: total,
                fraction,
                current_item: Some(path.display().to_string()),
            });
        }

        if context.is_cancelled() {
            return Self::cancelled_result(request.id, started_at);
        }
        if !infos.is_empty() {
            match Self::publish_inspection_report(&request, &infos, &context.cancellation) {
                Ok(report) => outputs.push(report),
                Err(JobError::Cancelled) => return Self::cancelled_result(request.id, started_at),
                Err(error) => errors.push(error),
            }
        }
        let status = if errors.is_empty() {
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
            size_delta: Some(0),
        }
    }

    fn publish_inspection_report(
        request: &JobRequest,
        infos: &[InspectInfo],
        cancellation: &CancellationToken,
    ) -> Result<PathBuf, JobError> {
        let directory = match &request.output.location {
            OutputLocation::Directory(directory) => {
                absolute_entry(directory).map_err(utility_error)?
            }
            OutputLocation::SameDirectory => absolute_entry(&request.inputs[0])
                .map_err(utility_error)?
                .parent()
                .ok_or_else(|| utility_error("inspection input has no parent"))?
                .to_path_buf(),
        };
        ensure_directory(&directory).map_err(utility_error)?;
        let destination = directory.join(format!("entropy-inspect-{}.json", request.id));
        OutputTransaction::new(destination, request.output.collision)
            .and_then(|mut transaction| transaction.commit_json_report(infos, cancellation))
            .map_err(JobError::from)
    }

    fn cancelled_result(id: JobId, started_at: Instant) -> JobResult {
        JobResult {
            id,
            status: JobStatus::Cancelled,
            outputs: Vec::new(),
            errors: vec![JobError::Cancelled],
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

#[cfg(test)]
type RenamePublishHook = Option<Box<dyn FnMut(usize)>>;

#[cfg(test)]
thread_local! {
    static RENAME_AFTER_PUBLISH: std::cell::RefCell<RenamePublishHook> = const { std::cell::RefCell::new(None) };
}

fn secure_parent(path: &Path) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let path = absolute_entry(path)?;
    let mut directory = fs::File::open("/")?;
    for component in path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent"))?
        .components()
    {
        if let std::path::Component::Normal(name) = component {
            let name = std::ffi::CString::new(name.as_bytes())?;
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            directory = unsafe { fs::File::from_raw_fd(fd) };
        }
    }
    Ok(directory)
}

fn entry_name(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(
        path.file_name()
            .ok_or_else(|| io::Error::other("missing filename"))?
            .as_bytes(),
    )?)
}

fn open_entry(path: &Path, create: bool) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let parent = secure_parent(path)?;
    let name = entry_name(path)?;
    let flags = libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if create {
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o600) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { fs::File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    Ok(file)
}

fn open_regular(path: &Path) -> io::Result<fs::File> {
    open_entry(path, false)
}
fn create_regular(path: &Path) -> io::Result<fs::File> {
    open_entry(path, true)
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    secure_parent(&path.join(".entropy-directory-check")).map(|_| ())
}

fn remove_entry(path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let parent = secure_parent(path)?;
    let name = entry_name(path)?;
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let source_parent = secure_parent(from)?;
    let destination_parent = secure_parent(to)?;
    let source = entry_name(from)?;
    let destination = entry_name(to)?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source_parent.as_raw_fd(),
            source.as_ptr(),
            destination_parent.as_raw_fd(),
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

// ---------------------------------------------------------------------------
// Backend Trait Implementation
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl Backend for FileUtilitiesBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        match request.operation {
            OperationId::Rename => matches!(request.options, OperationOptions::Rename(_)),
            OperationId::FindDuplicates => {
                matches!(request.options, OperationOptions::FindDuplicates)
            }
            OperationId::Inspect => matches!(request.options, OperationOptions::Inspect),
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        match request.operation {
            OperationId::Rename => self.execute_rename(request, context).await,
            OperationId::FindDuplicates => self.execute_find_duplicates(request, context).await,
            OperationId::Inspect => self.execute_inspect(request, context).await,
            other => JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: vec![JobError::UnsupportedOperation {
                    operation: other,
                    path: request.inputs.first().cloned().unwrap_or_default(),
                }],
                duration_ms: 0,
                size_delta: None,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{OutputNaming, OutputSpec, RenameOptions};
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    fn make_test_context() -> (JobContext, mpsc::Receiver<JobProgress>) {
        let (tx, rx) = mpsc::channel(64);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    fn make_rename_request(
        inputs: Vec<PathBuf>,
        pattern: &str,
        start_number: u32,
        collision: CollisionPolicy,
    ) -> JobRequest {
        JobRequest {
            id: JobId::new(),
            operation: OperationId::Rename,
            inputs,
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rename(RenameOptions {
                pattern: pattern.to_string(),
                start_number,
            }),
        }
    }

    #[test]
    fn test_rename_pattern_expansion() {
        let path = Path::new("/test/vacation.jpg");

        // Stem substitution and sequence number with preserved extension
        let name1 =
            FileUtilitiesBackend::generate_and_validate_name(path, "{name}_v{n}", 2).unwrap();
        assert_eq!(name1, "vacation_v2.jpg");

        // Sequence number only with preserved extension
        let name2 =
            FileUtilitiesBackend::generate_and_validate_name(path, "photo_{n}", 42).unwrap();
        assert_eq!(name2, "photo_42.jpg");

        // Explicit new extension in pattern
        let name3 =
            FileUtilitiesBackend::generate_and_validate_name(path, "{name}.png", 1).unwrap();
        assert_eq!(name3, "vacation.png");

        // File without extension
        let no_ext = Path::new("/test/Makefile");
        let name4 =
            FileUtilitiesBackend::generate_and_validate_name(no_ext, "{name}.bak", 1).unwrap();
        assert_eq!(name4, "Makefile.bak");
    }

    #[test]
    fn test_rename_rejections() {
        let path = Path::new("/test/photo.jpg");

        // Empty pattern producing empty name
        assert!(FileUtilitiesBackend::validate_filename("").is_err());
        assert!(FileUtilitiesBackend::validate_filename("   ").is_err());

        // Reserved dot names
        assert!(FileUtilitiesBackend::validate_filename(".").is_err());
        assert!(FileUtilitiesBackend::validate_filename("..").is_err());

        // Path separators
        assert!(FileUtilitiesBackend::generate_and_validate_name(path, "dir/{name}", 1).is_err());
        assert!(FileUtilitiesBackend::generate_and_validate_name(path, "dir\\{name}", 1).is_err());

        // Control characters
        assert!(FileUtilitiesBackend::generate_and_validate_name(path, "{name}\0bad", 1).is_err());
        assert!(FileUtilitiesBackend::generate_and_validate_name(path, "{name}\nbad", 1).is_err());
    }

    #[tokio::test]
    async fn test_rename_unicode_normalization() {
        let dir = tempdir().unwrap();
        // NFD representation: "caf" + 'e' + U+0301 (combining acute accent)
        let nfd_name = "caf\u{0065}\u{0301}.txt";
        let nfd_path = dir.path().join(nfd_name);
        fs::write(&nfd_path, b"unicode normalization test").unwrap();
        assert!(nfd_path.exists());

        // Expected NFC representation: "caf" + U+00E9 ('é')
        let nfc_expected_name = "caf\u{00e9}.txt";
        let nfc_expected_path = dir.path().join(nfc_expected_name);

        let req = make_rename_request(vec![nfd_path.clone()], "{name}", 1, CollisionPolicy::Fail);
        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();

        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(result.outputs, vec![nfc_expected_path.clone()]);

        // Assert file exists on disk under NFC name and old NFD path was replaced
        assert!(nfc_expected_path.exists());
        let content = fs::read_to_string(&nfc_expected_path).unwrap();
        assert_eq!(content, "unicode normalization test");
    }

    #[tokio::test]
    async fn test_rename_swaps_no_data_loss() {
        let dir = tempdir().unwrap();
        let file_a = dir.path().join("file_1.txt");
        let file_b = dir.path().join("file_2.txt");

        fs::write(&file_a, b"content-alpha").unwrap();
        fs::write(&file_b, b"content-beta").unwrap();

        // Let's create an explicit swap request where inputs are [file_2, file_1] targeting "file_{n}" starting at 1:
        // file_2 -> file_1, and file_1 -> file_2!
        let swap_req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rename,
            inputs: vec![file_b.clone(), file_a.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rename(RenameOptions {
                pattern: "file_{n}".to_string(),
                start_number: 1, // file_b -> file_1, file_a -> file_2
            }),
        };

        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(swap_req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);

        // Verification: file_a ("file_1.txt") now contains "content-beta"
        // file_b ("file_2.txt") now contains "content-alpha"
        assert_eq!(fs::read(&file_a).unwrap(), b"content-beta");
        assert_eq!(fs::read(&file_b).unwrap(), b"content-alpha");
    }

    #[tokio::test]
    async fn test_rename_three_way_cycle() {
        let dir = tempdir().unwrap();
        let fa = dir.path().join("cycle_1.txt");
        let fb = dir.path().join("cycle_2.txt");
        let fc = dir.path().join("cycle_3.txt");

        fs::write(&fa, b"item-A").unwrap();
        fs::write(&fb, b"item-B").unwrap();
        fs::write(&fc, b"item-C").unwrap();

        // 3-way rotation: cycle_3 -> 1, cycle_1 -> 2, cycle_2 -> 3
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rename,
            inputs: vec![fc.clone(), fa.clone(), fb.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rename(RenameOptions {
                pattern: "cycle_{n}".to_string(),
                start_number: 1,
            }),
        };

        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(fs::read(&fa).unwrap(), b"item-C");
        assert_eq!(fs::read(&fb).unwrap(), b"item-A");
        assert_eq!(fs::read(&fc).unwrap(), b"item-B");
    }

    #[tokio::test]
    async fn test_rename_external_collision_fails_and_preserves_originals() {
        let dir = tempdir().unwrap();
        let file_src = dir.path().join("source.txt");
        let file_dest = dir.path().join("target.txt");

        fs::write(&file_src, b"source-data").unwrap();
        fs::write(&file_dest, b"target-data").unwrap();

        // Try renaming source.txt to target.txt with CollisionPolicy::Fail
        let req = make_rename_request(vec![file_src.clone()], "target", 1, CollisionPolicy::Fail);
        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();

        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert!(matches!(
            result.errors.first(),
            Some(JobError::OutputCollision { .. })
        ));

        // Invariant: Both original files remain intact and untouched!
        assert_eq!(fs::read(&file_src).unwrap(), b"source-data");
        assert_eq!(fs::read(&file_dest).unwrap(), b"target-data");
    }

    #[tokio::test]
    async fn test_rename_intra_batch_collision_fails() {
        let dir = tempdir().unwrap();
        let file_1 = dir.path().join("first.txt");
        let file_2 = dir.path().join("second.txt");

        fs::write(&file_1, b"first-data").unwrap();
        fs::write(&file_2, b"second-data").unwrap();

        // Pattern "static_name" without {n} causes both to target "static_name.txt"
        let req = make_rename_request(
            vec![file_1.clone(), file_2.clone()],
            "static_name",
            1,
            CollisionPolicy::Fail,
        );
        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();

        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert!(matches!(
            result.errors.first(),
            Some(JobError::OutputCollision { .. })
        ));

        // Both originals preserved
        assert_eq!(fs::read(&file_1).unwrap(), b"first-data");
        assert_eq!(fs::read(&file_2).unwrap(), b"second-data");
    }

    #[tokio::test]
    async fn test_rename_auto_rename_collision() {
        let dir = tempdir().unwrap();
        let file_src = dir.path().join("doc.txt");
        let existing = dir.path().join("archive.txt");

        fs::write(&file_src, b"doc-content").unwrap();
        fs::write(&existing, b"archive-content").unwrap();

        let req = make_rename_request(
            vec![file_src.clone()],
            "archive",
            1,
            CollisionPolicy::AutoRename,
        );
        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();

        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Completed);

        let auto_renamed = dir.path().join("archive (1).txt");
        assert_eq!(result.outputs, vec![auto_renamed.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"archive-content");
        assert_eq!(fs::read(&auto_renamed).unwrap(), b"doc-content");
    }

    #[tokio::test]
    async fn test_rename_cancellation_preserves_originals() {
        let dir = tempdir().unwrap();
        let file_a = dir.path().join("orig_a.txt");
        let file_b = dir.path().join("orig_b.txt");

        fs::write(&file_a, b"data-a").unwrap();
        fs::write(&file_b, b"data-b").unwrap();

        let cancel_token = CancellationToken::new();
        cancel_token.cancel(); // Pre-cancelled

        let (tx, _) = mpsc::channel(64);
        let ctx = JobContext::new(cancel_token, tx);

        let req = make_rename_request(
            vec![file_a.clone(), file_b.clone()],
            "new_{n}",
            1,
            CollisionPolicy::Fail,
        );
        let backend = FileUtilitiesBackend::new();

        let result = backend.execute(req, ctx).await;
        assert_eq!(result.status, JobStatus::Cancelled);

        // Originals preserved
        assert!(file_a.exists());
        assert!(file_b.exists());
        assert_eq!(fs::read(&file_a).unwrap(), b"data-a");
        assert_eq!(fs::read(&file_b).unwrap(), b"data-b");
    }
    #[tokio::test]
    async fn test_rename_partial_publish_dangling_link_rollback() {
        let dir = tempdir().unwrap();
        let f0 = dir.path().join("0.txt");
        let f1 = dir.path().join("1.txt");
        let f2 = dir.path().join("2.txt");

        fs::write(&f0, b"data-0").unwrap();
        fs::write(&f1, b"data-1").unwrap();
        fs::write(&f2, b"data-2").unwrap();

        let dangling = dir.path().join("3.txt");

        RENAME_AFTER_PUBLISH.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |published| {
                if published == 2 {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink("non-existent-target", &dangling);
                }
            }));
        });

        let req = make_rename_request(
            vec![f0.clone(), f1.clone(), f2.clone()],
            "{n}",
            1,
            CollisionPolicy::Fail,
        );

        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(req, ctx).await;

        RENAME_AFTER_PUBLISH.with(|hook| {
            *hook.borrow_mut() = None;
        });

        assert_eq!(result.status, JobStatus::Failed);

        // Verify every original's bytes survive failure after partial publication
        assert_eq!(fs::read(&f0).unwrap(), b"data-0");
        assert_eq!(fs::read(&f1).unwrap(), b"data-1");
        assert_eq!(fs::read(&f2).unwrap(), b"data-2");
    }

    #[tokio::test]
    async fn test_find_duplicates_grouping_and_equality() {
        let dir = tempdir().unwrap();

        // Group 1: Two identical files of 100 bytes
        let g1_a = dir.path().join("g1_a.bin");
        let g1_b = dir.path().join("g1_b.bin");
        let g1_data = vec![0x42u8; 100];
        fs::write(&g1_a, &g1_data).unwrap();
        fs::write(&g1_b, &g1_data).unwrap();

        // Same size (100 bytes) but DIFFERENT content
        let g1_diff = dir.path().join("g1_different.bin");
        let mut diff_data = vec![0x42u8; 100];
        diff_data[50] = 0x99;
        fs::write(&g1_diff, &diff_data).unwrap();

        // Group 2: Three identical files of 250 bytes
        let g2_a = dir.path().join("g2_a.bin");
        let g2_b = dir.path().join("g2_b.bin");
        let g2_c = dir.path().join("g2_c.bin");
        let g2_data = vec![0xA5u8; 250];
        fs::write(&g2_a, &g2_data).unwrap();
        fs::write(&g2_b, &g2_data).unwrap();
        fs::write(&g2_c, &g2_data).unwrap();

        // File of unique size (300 bytes) - never grouped or hashed
        let unique = dir.path().join("unique.bin");
        fs::write(&unique, vec![0x11u8; 300]).unwrap();

        let inputs = vec![
            g1_a.clone(),
            g1_b.clone(),
            g1_diff.clone(),
            g2_a.clone(),
            g2_b.clone(),
            g2_c.clone(),
            unique.clone(),
        ];

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::FindDuplicates,
            inputs,
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::FindDuplicates,
        };

        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert!(result.errors.is_empty());

        // Reclaimable bytes:
        // Group 1: (2 - 1) * 100 = 100 bytes
        // Group 2: (3 - 1) * 250 = 500 bytes
        // Total = 600 bytes
        assert_eq!(result.size_delta, Some(-600));

        // Duplicate outputs contain all files in duplicate groups (2 in Group 1, 3 in Group 2 = 5 files)
        assert_eq!(result.outputs.len(), 5);
        assert!(!result.outputs.contains(&g1_diff));
        assert!(!result.outputs.contains(&unique));

        // Verify zero mutations occurred
        assert_eq!(fs::read(&g1_a).unwrap(), g1_data);
        assert_eq!(fs::read(&g1_b).unwrap(), g1_data);
        assert_eq!(fs::read(&g1_diff).unwrap(), diff_data);
        assert_eq!(fs::read(&g2_a).unwrap(), g2_data);
        assert_eq!(fs::read(&g2_b).unwrap(), g2_data);
        assert_eq!(fs::read(&g2_c).unwrap(), g2_data);
    }

    #[tokio::test]
    async fn test_find_duplicates_cancellation() {
        let dir = tempdir().unwrap();
        let f1 = dir.path().join("d1.bin");
        let f2 = dir.path().join("d2.bin");
        fs::write(&f1, b"duplicate-test").unwrap();
        fs::write(&f2, b"duplicate-test").unwrap();

        let cancel_token = CancellationToken::new();
        cancel_token.cancel();

        let (tx, _) = mpsc::channel(64);
        let ctx = JobContext::new(cancel_token, tx);

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::FindDuplicates,
            inputs: vec![f1.clone(), f2.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::FindDuplicates,
        };

        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Cancelled);
        assert!(result.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_inspect_local_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("sample.txt");
        let content = b"Entropy Inspect Test Vector 2026";
        fs::write(&file, content).unwrap();

        let expected_hash = blake3::hash(content).to_hex().to_string();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![file.clone()],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Inspect,
        };

        let (ctx, _) = make_test_context();
        let backend = FileUtilitiesBackend::new();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(result.outputs.len(), 1);
        assert_ne!(result.outputs[0], file);
        let report: Vec<InspectInfo> =
            serde_json::from_slice(&fs::read(&result.outputs[0]).unwrap()).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].path, file);
        assert_eq!(report[0].size, content.len() as u64);
        assert_eq!(report[0].hash, expected_hash);
        assert!(!report[0].mime.is_empty());
        assert_eq!(result.size_delta, Some(0));
        assert_eq!(fs::read(&file).unwrap(), content);

        // Direct inspect call verification
        let token = CancellationToken::new();
        let info = backend.inspect_file(&file, &token).unwrap();
        assert_eq!(info.path, file);
        assert_eq!(info.size, content.len() as u64);
        assert_eq!(info.hash, expected_hash);
    }

    #[test]
    fn no_clobber_rename_preserves_concurrent_destination() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        fs::write(&source, b"source").unwrap();
        fs::write(&destination, b"existing").unwrap();
        let error = rename_noreplace(&source, &destination).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&destination).unwrap(), b"existing");
    }

    #[tokio::test]
    async fn rollback_does_not_replace_an_external_original_path() {
        let directory = tempdir().unwrap();
        let first = directory.path().join("0.txt");
        let second = directory.path().join("1.txt");
        fs::write(&first, b"first-original").unwrap();
        fs::write(&second, b"second-original").unwrap();
        let external_path = first.clone();
        let token = CancellationToken::new();
        let cancel = token.clone();
        RENAME_AFTER_PUBLISH.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                fs::write(&external_path, b"external-new-file").unwrap();
                cancel.cancel();
            }));
        });
        let request = make_rename_request(
            vec![first.clone(), second.clone()],
            "{n}",
            1,
            CollisionPolicy::Fail,
        );
        let (sender, _) = mpsc::channel(64);
        let result = FileUtilitiesBackend
            .execute(request, JobContext::new(token, sender))
            .await;
        RENAME_AFTER_PUBLISH.with(|hook| *hook.borrow_mut() = None);
        assert_eq!(result.status, JobStatus::Failed);
        assert_eq!(fs::read(&first).unwrap(), b"external-new-file");
        assert_eq!(fs::read(&second).unwrap(), b"second-original");
        assert_eq!(result.outputs.len(), 1);
        assert_eq!(fs::read(&result.outputs[0]).unwrap(), b"first-original");
        assert!(result.errors.len() >= 2);
    }

    #[tokio::test]
    async fn rename_long_source_basename_uses_short_stage() {
        let directory = tempdir().unwrap();
        let source = directory.path().join(format!("{}.txt", "x".repeat(240)));
        fs::write(&source, b"original").unwrap();
        let request = make_rename_request(vec![source.clone()], "short", 1, CollisionPolicy::Fail);
        let (context, _) = make_test_context();
        let result = FileUtilitiesBackend.execute(request, context).await;
        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(fs::read(&result.outputs[0]).unwrap(), b"original");
        assert!(!source.exists());
    }

    #[tokio::test]
    async fn rename_auto_rename_retries_destination_claimed_after_planning() {
        let directory = tempdir().unwrap();
        let first = directory.path().join("a.txt");
        let second = directory.path().join("b.txt");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let claimed = directory.path().join("new_2.txt");
        let racer = claimed.clone();
        RENAME_AFTER_PUBLISH.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |published| {
                if published == 1 {
                    fs::write(&racer, b"external").unwrap();
                }
            }));
        });
        let request = make_rename_request(
            vec![first.clone(), second.clone()],
            "new_{n}",
            1,
            CollisionPolicy::AutoRename,
        );
        let (context, _) = make_test_context();
        let result = FileUtilitiesBackend.execute(request, context).await;
        RENAME_AFTER_PUBLISH.with(|hook| *hook.borrow_mut() = None);
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        let renamed = directory.path().join("new_2 (1).txt");
        assert_eq!(
            result.outputs,
            vec![directory.path().join("new_1.txt"), renamed.clone()]
        );
        assert_eq!(fs::read(&claimed).unwrap(), b"external");
        assert_eq!(
            fs::read(directory.path().join("new_1.txt")).unwrap(),
            b"first"
        );
        assert_eq!(fs::read(renamed).unwrap(), b"second");
        assert!(!first.exists() && !second.exists());
    }

    #[test]
    fn cross_device_copy_publishes_complete_validated_file() {
        let directory = tempdir().unwrap();
        let source = directory.path().join("original");
        let target = directory.path().join("target");
        let content = vec![0x57; 196_613];
        fs::write(&source, &content).unwrap();
        let modified =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        // Exercise the real cross-device copy implementation independently of
        // the test machine's mount topology.
        FileUtilitiesBackend::copy_then_remove(&source, &target, &CancellationToken::new())
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), content);
        assert!(!source.exists());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        assert_eq!(fs::metadata(&target).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn cross_device_collision_and_cancellation_preserve_original() {
        let directory = tempdir().unwrap();
        let source = directory.path().join("original");
        let target = directory.path().join("target");
        fs::write(&source, b"original").unwrap();
        fs::write(&target, b"existing").unwrap();
        let failure =
            FileUtilitiesBackend::copy_then_remove(&source, &target, &CancellationToken::new())
                .unwrap_err();
        assert_eq!(failure.error.kind(), io::ErrorKind::AlreadyExists);
        assert!(failure.recovery_paths.is_empty());
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        let token = CancellationToken::new();
        token.cancel();
        assert!(
            FileUtilitiesBackend::copy_then_remove(
                &source,
                &directory.path().join("cancelled"),
                &token
            )
            .is_err()
        );
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn duplicate_identity_excludes_overlaps_and_hardlink_savings() {
        let directory = tempdir().unwrap();
        let file = directory.path().join("original");
        let link = directory.path().join("hardlink");
        let independent = directory.path().join("independent");
        fs::write(&file, b"identical").unwrap();
        fs::hard_link(&file, &link).unwrap();
        fs::write(&independent, b"identical").unwrap();
        let report = FileUtilitiesBackend
            .detect_duplicates(
                &[
                    file.clone(),
                    link,
                    independent.clone(),
                    directory.path().to_path_buf(),
                ],
                &CancellationToken::new(),
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(report.total_scanned, 2);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].files.len(), 2);
        assert_eq!(report.reclaimable_bytes, 9);
        fs::remove_file(independent).unwrap();
        let report = FileUtilitiesBackend
            .detect_duplicates(
                &[directory.path().to_path_buf(), file],
                &CancellationToken::new(),
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(report.total_scanned, 1);
        assert!(report.groups.is_empty());
        assert_eq!(report.reclaimable_bytes, 0);
    }

    #[test]
    fn duplicate_scan_missing_input_is_not_empty_success() {
        let directory = tempdir().unwrap();
        let file = directory.path().join("readable");
        fs::write(&file, b"readable").unwrap();
        assert!(
            FileUtilitiesBackend
                .detect_duplicates(
                    &[file, directory.path().join("missing")],
                    &CancellationToken::new(),
                    None,
                )
                .is_err()
        );
    }

    #[test]
    fn duplicate_scan_cancels_during_discovery() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("file"), b"data").unwrap();
        let token = CancellationToken::new();
        let cancel = |_: JobProgress| token.cancel();
        assert!(
            FileUtilitiesBackend
                .detect_duplicates(&[directory.path().to_path_buf()], &token, Some(&cancel),)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn duplicate_scan_rejects_depth_and_file_byte_limits() {
        let directory = tempdir().unwrap();
        let oversized = directory.path().join("oversized");
        fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(
            FileUtilitiesBackend
                .detect_duplicates(
                    std::slice::from_ref(&oversized),
                    &CancellationToken::new(),
                    None,
                )
                .is_err()
        );
        fs::remove_file(oversized).unwrap();
        let mut nested = directory.path().to_path_buf();
        for _ in 0..=MAX_SCAN_DEPTH {
            nested.push("d");
            fs::create_dir(&nested).unwrap();
        }
        assert!(
            FileUtilitiesBackend
                .detect_duplicates(
                    &[directory.path().to_path_buf()],
                    &CancellationToken::new(),
                    None,
                )
                .is_err()
        );
    }

    #[test]
    fn duplicate_scan_reports_file_changes_after_hashing() {
        let directory = tempdir().unwrap();
        let first = directory.path().join("a");
        let second = directory.path().join("b");
        fs::write(&first, b"equal").unwrap();
        fs::write(&second, b"equal").unwrap();
        let change = |progress: JobProgress| {
            if progress.completed_items == 1 {
                fs::write(&first, b"other").unwrap();
            }
        };
        assert!(
            FileUtilitiesBackend
                .detect_duplicates(
                    &[first.clone(), second],
                    &CancellationToken::new(),
                    Some(&change),
                )
                .is_err()
        );
    }
}
