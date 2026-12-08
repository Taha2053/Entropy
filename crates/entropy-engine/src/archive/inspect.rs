use std::fs;
use std::path::Path;

use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{JobRequest, OutputLocation};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::output::OutputTransaction;
use crate::scheduler::JobContext;

use super::io::cancelled;
use super::{ArchiveBackend, ArchiveError, ArchiveOutcome, archive_progress};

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

impl ArchiveBackend {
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

    /// Handles `Inspect` operation: publishes one JSON report of every archive.
    pub(super) fn execute_inspect(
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
