//! File utilities processing backend for general files.
//!
//! Provides transactional file operations:
//! - **Batch Rename**: Unicode normalization (NFC), `{name}` and `{n}` pattern expansion,
//!   strict rejection of path separators, control characters, empty names, and reserved dot names (`.`/`..`),
//!   preflight collision detection, and rollback-safe two-phase staging to support arbitrary swaps and cycles
//!   without data loss.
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

use crate::scheduler::{Backend, JobContext};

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

/// Staging state for a single file during two-phase rename.
#[derive(Debug)]
struct StagedRename {
    source: PathBuf,
    staging: PathBuf,
    destination: PathBuf,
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

        if rename_opts.pattern.is_empty() {
            return Err(JobError::InvalidRequest {
                message: "rename pattern must not be empty".to_string(),
            });
        }

        // Verify all source inputs exist and resolve canonical/absolute forms
        let mut source_paths = Vec::with_capacity(request.inputs.len());
        for input in &request.inputs {
            if !input.exists() {
                return Err(JobError::InputNotFound {
                    path: input.clone(),
                });
            }
            let abs = if input.is_absolute() {
                input.clone()
            } else {
                std::env::current_dir()
                    .map_err(|e| JobError::EngineFailed {
                        message: format!("failed to get current working directory: {}", e),
                    })?
                    .join(input)
            };
            source_paths.push(abs);
        }

        let source_set: HashSet<PathBuf> = source_paths.iter().cloned().collect();
        let mut planned_destinations: Vec<PathBuf> = Vec::with_capacity(source_paths.len());

        // Generate preliminary destination filenames
        for (idx, source) in source_paths.iter().enumerate() {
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
                OutputLocation::Directory(dir) => {
                    if dir.is_absolute() {
                        dir.clone()
                    } else {
                        std::env::current_dir()
                            .map_err(|e| JobError::EngineFailed {
                                message: format!("failed to resolve output directory: {}", e),
                            })?
                            .join(dir)
                    }
                }
            };

            let mut target_dest = dest_dir.join(&new_name);

            // Handle collision policies
            match request.output.collision {
                CollisionPolicy::Fail => {
                    // 1. Intra-batch collision: two different files targeting same destination
                    if planned_destinations.contains(&target_dest) {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                    // 2. External collision: destination exists on disk and is NOT one of the sources in this batch
                    if target_dest.exists() && !source_set.contains(&target_dest) {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                }
                CollisionPolicy::AutoRename => {
                    // If target collides with earlier plan or with external file, generate auto-rename suffix
                    let stem = target_dest
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    let ext = target_dest
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string());

                    let mut counter = 1u32;
                    while planned_destinations.contains(&target_dest)
                        || (target_dest.exists() && !source_set.contains(&target_dest))
                    {
                        let candidate_name = match &ext {
                            Some(e) => format!("{} ({}).{}", stem, counter, e),
                            None => format!("{} ({})", stem, counter),
                        };
                        target_dest = dest_dir.join(candidate_name);
                        counter += 1;
                    }
                }
                CollisionPolicy::Skip => {
                    if planned_destinations.contains(&target_dest)
                        || (target_dest.exists() && !source_set.contains(&target_dest))
                    {
                        return Err(JobError::OutputCollision { path: target_dest });
                    }
                }
            }

            planned_destinations.push(target_dest);
        }

        let pairs: Vec<(PathBuf, PathBuf)> =
            source_paths.into_iter().zip(planned_destinations).collect();

        Ok(pairs)
    }

    /// Execute batch rename using rollback-safe two-phase staging.
    async fn execute_rename(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let total_inputs = request.inputs.len() as u64;

        if context.is_cancelled() {
            return Self::cancelled_result(request.id, started_at);
        }

        let pairs = match self.plan_renames(&request) {
            Ok(p) => p,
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

        // Filter out no-op renames where source == destination
        let mut active_moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut final_outputs: Vec<PathBuf> = Vec::with_capacity(pairs.len());

        for (src, dest) in &pairs {
            final_outputs.push(dest.clone());
            if src != dest {
                active_moves.push((src.clone(), dest.clone()));
            }
        }

        // If all renames are identities, complete immediately
        if active_moves.is_empty() {
            context.send_progress(JobProgress {
                completed_items: total_inputs,
                total_items: total_inputs,
                fraction: 1.0,
                current_item: None,
            });
            return JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs: final_outputs,
                errors: Vec::new(),
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: Some(0),
            };
        }

        // Phase 1: Stage active sources to unique hidden sibling files in source parent directories.
        let mut staged_items: Vec<StagedRename> = Vec::with_capacity(active_moves.len());

        for (idx, (src, dest)) in active_moves.iter().enumerate() {
            if context.is_cancelled() {
                Self::rollback_staged(&staged_items);
                return Self::cancelled_result(request.id, started_at);
            }

            let parent = match src.parent() {
                Some(p) => p,
                None => {
                    Self::rollback_staged(&staged_items);
                    return JobResult {
                        id: request.id,
                        status: JobStatus::Failed,
                        outputs: Vec::new(),
                        errors: vec![JobError::EngineFailed {
                            message: format!("source path {} has no parent", src.display()),
                        }],
                        duration_ms: started_at.elapsed().as_millis() as u64,
                        size_delta: None,
                    };
                }
            };

            let src_name = src
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "entry".to_string());
            let staging_path = parent.join(format!(
                ".entropy_stage_{}_{}",
                uuid::Uuid::new_v4(),
                src_name
            ));

            if let Err(e) = fs::rename(src, &staging_path) {
                Self::rollback_staged(&staged_items);
                return JobResult {
                    id: request.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::EngineFailed {
                        message: format!(
                            "failed to stage rename {} -> {}: {}",
                            src.display(),
                            staging_path.display(),
                            e
                        ),
                    }],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            staged_items.push(StagedRename {
                source: src.clone(),
                staging: staging_path,
                destination: dest.clone(),
            });

            let progress_fraction =
                ((idx + 1) as f64 / (active_moves.len() * 2) as f64).clamp(0.0, 0.5);
            context.send_progress(JobProgress {
                completed_items: (idx + 1) as u64,
                total_items: total_inputs,
                fraction: progress_fraction,
                current_item: Some(src.display().to_string()),
            });
        }

        // Phase 2: Move from staging paths to final destinations.
        // At this point, all original source paths in the batch are vacant, resolving all swaps/cycles.
        let mut published_items: Vec<StagedRename> = Vec::with_capacity(staged_items.len());

        for (idx, item) in staged_items.iter().enumerate() {
            if context.is_cancelled() {
                Self::rollback_published(&published_items, &staged_items[idx..]);
                return Self::cancelled_result(request.id, started_at);
            }

            // Ensure destination directory exists if different from source
            if let Some(dest_parent) = item.destination.parent()
                && !dest_parent.exists()
                && let Err(e) = fs::create_dir_all(dest_parent)
            {
                Self::rollback_published(&published_items, &staged_items[idx..]);
                return JobResult {
                    id: request.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::EngineFailed {
                        message: format!(
                            "failed to create destination directory {}: {}",
                            dest_parent.display(),
                            e
                        ),
                    }],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            // Attempt atomic rename; fallback to robust copy+remove if cross-device
            if let Err(err) = Self::move_file_robust(&item.staging, &item.destination) {
                Self::rollback_published(&published_items, &staged_items[idx..]);
                return JobResult {
                    id: request.id,
                    status: JobStatus::Failed,
                    outputs: Vec::new(),
                    errors: vec![JobError::EngineFailed {
                        message: format!(
                            "failed to publish rename {} -> {}: {}",
                            item.staging.display(),
                            item.destination.display(),
                            err
                        ),
                    }],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            published_items.push(StagedRename {
                source: item.source.clone(),
                staging: item.staging.clone(),
                destination: item.destination.clone(),
            });

            let progress_fraction =
                0.5 + ((idx + 1) as f64 / (staged_items.len() * 2) as f64).clamp(0.0, 0.5);
            context.send_progress(JobProgress {
                completed_items: (staged_items.len() + idx + 1) as u64,
                total_items: total_inputs,
                fraction: progress_fraction,
                current_item: Some(item.destination.display().to_string()),
            });
        }

        context.send_progress(JobProgress {
            completed_items: total_inputs,
            total_items: total_inputs,
            fraction: 1.0,
            current_item: None,
        });

        JobResult {
            id: request.id,
            status: JobStatus::Completed,
            outputs: final_outputs,
            errors: Vec::new(),
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: Some(0),
        }
    }

    /// Roll back staged items that have not yet been published to destinations.
    fn rollback_staged(staged: &[StagedRename]) {
        for item in staged.iter().rev() {
            if item.staging.exists() {
                let _ = fs::rename(&item.staging, &item.source);
            }
        }
    }

    /// Roll back both published items (moving destination -> source) and remaining staged items (staging -> source).
    fn rollback_published(published: &[StagedRename], remaining_staged: &[StagedRename]) {
        for item in published.iter().rev() {
            if item.destination.exists() {
                let _ = Self::move_file_robust(&item.destination, &item.source);
            }
        }
        for item in remaining_staged.iter().rev() {
            if item.staging.exists() {
                let _ = fs::rename(&item.staging, &item.source);
            }
        }
    }

    /// Move without replacing a destination created after preflight. Cross-device
    /// publication uses `create_new`, syncs the copy, then removes the source.
    fn move_file_robust(from: &Path, to: &Path) -> io::Result<()> {
        match rename_noreplace(from, to) {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::CrossesDevices
                    || error.raw_os_error() == Some(libc::EXDEV) =>
            {
                let mut source = fs::File::open(from)?;
                let mut destination = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(to)?;
                let copy_result =
                    io::copy(&mut source, &mut destination).and_then(|_| destination.sync_all());
                if let Err(error) = copy_result {
                    drop(destination);
                    let _ = fs::remove_file(to);
                    return Err(error);
                }
                fs::set_permissions(to, fs::metadata(from)?.permissions())?;
                fs::remove_file(from)
            }
            Err(error) => Err(error),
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
        let file = fs::File::open(path)?;
        let mut reader = io::BufReader::with_capacity(65536, file);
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
        }

        Ok(Some(hasher.finalize()))
    }

    /// Compare two files byte-by-byte in bounded 64 KiB chunks, checking for cancellation.
    pub fn compare_file_bytes(
        path_a: &Path,
        path_b: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Option<bool>, io::Error> {
        let file_a = fs::File::open(path_a)?;
        let file_b = fs::File::open(path_b)?;
        let mut reader_a = io::BufReader::with_capacity(65536, file_a);
        let mut reader_b = io::BufReader::with_capacity(65536, file_b);
        let mut buf_a = [0u8; 65536];
        let mut buf_b = [0u8; 65536];

        loop {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            let n_a = reader_a.read(&mut buf_a)?;
            let n_b = reader_b.read(&mut buf_b)?;
            if n_a != n_b {
                return Ok(Some(false));
            }
            if n_a == 0 {
                return Ok(Some(true));
            }
            if buf_a[..n_a] != buf_b[..n_b] {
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
        // Collect regular files (traversing directories if present)
        let mut candidate_files: Vec<PathBuf> = Vec::new();
        let mut seen = HashSet::new();

        for input in inputs {
            if cancellation.is_cancelled() {
                return Ok(None);
            }
            if input.is_file() {
                if seen.insert(input.clone()) {
                    candidate_files.push(input.clone());
                }
            } else if input.is_dir() {
                for entry in walkdir::WalkDir::new(input)
                    .follow_links(false)
                    .into_iter()
                    .flatten()
                {
                    if entry.file_type().is_file() {
                        let path = entry.into_path();
                        if seen.insert(path.clone()) {
                            candidate_files.push(path);
                        }
                    }
                }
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
            if let Ok(meta) = fs::symlink_metadata(path)
                && meta.file_type().is_file()
            {
                size_map.entry(meta.len()).or_default().push(path.clone());
            }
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
                    Err(_) => continue,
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
                            Err(_) => {}
                        }
                    }

                    if !matched {
                        byte_partitions.push(vec![candidate]);
                    }
                }

                for mut verified_partition in byte_partitions {
                    if verified_partition.len() >= 2 {
                        verified_partition.sort();
                        let redundant_count = (verified_partition.len() - 1) as u64;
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
        let detected = detect_file(path).map_err(|_| JobError::InputNotFound {
            path: path.to_path_buf(),
        })?;

        let hash = if path.is_file() {
            match Self::stream_blake3_hash(path, cancellation) {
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

        Ok(InspectInfo {
            path: path.to_path_buf(),
            kind: detected.kind,
            mime: detected.mime,
            size: detected.size,
            hash,
        })
    }

    /// Inspect all specified paths.
    pub fn inspect_all(
        &self,
        paths: &[PathBuf],
        cancellation: &CancellationToken,
    ) -> (Vec<InspectInfo>, Vec<JobError>) {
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

        let mut outputs = Vec::with_capacity(request.inputs.len());
        let mut errors = Vec::new();

        for (idx, path) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                return Self::cancelled_result(request.id, started_at);
            }

            match self.inspect_file(path, &context.cancellation) {
                Ok(_) => {
                    outputs.push(path.clone());
                }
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

        let status = if !errors.is_empty() && outputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: None,
        }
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

#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let source = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let destination = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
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
        assert_eq!(result.outputs, vec![file.clone()]);
        assert_eq!(result.size_delta, None);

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
}
