use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};

use entropy_core::jobs::{
    ArchiveFormat, JobProgress, JobRequest, OperationOptions, OutputLocation,
};
use flate2::Compression;
use tar::{Builder, EntryType, Header};
use walkdir::WalkDir;
use zip::DateTime;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::EngineError;
use crate::output::{OutputTransaction, OutputValidator};
use crate::scheduler::JobContext;

use super::io::{
    BoundedWriter, CreationReader, cancelled, canonical_parent, copy_bounded, create_staging,
    open_source, stream_limit,
};
use super::limits::enforce_inspection_limits;
use super::namespace::Namespace;
use super::{ArchiveBackend, ArchiveError, ArchiveOutcome, archive_progress};

/// Deterministic fixed Unix timestamp used for archive creation (2023-11-14 22:13:20 UTC).
pub const FIXED_ARCHIVE_TIMESTAMP_UNIX: u64 = 1_700_000_000;

/// Default compression level for deflate / gzip (6 on a 0-9 scale).
pub const DEFAULT_COMPRESSION_LEVEL: u32 = 6;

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

impl ArchiveBackend {
    /// Handles `CreateArchive` operation.
    pub(super) fn execute_create(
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
        #[cfg(not(windows))]
        let staging_canon = fs::canonicalize(&staging_path).ok();
        // Windows transactions allocate a private directory before discovery.
        #[cfg(windows)]
        let staging_canon = Some(fs::canonicalize(staging_path.parent().unwrap())?);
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
            let input = canonical_parent(selected)?;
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

    pub(super) fn write_archive_items(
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
        let file = BoundedWriter::new(create_staging(staging_path)?, stream_limit(&self.limits));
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
                let mut bounded = CreationReader::new(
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
