use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ArchiveFormat, ConvertFormat, JobRequest, OperationOptions, OutputLocation, OutputSpec,
};
use walkdir::WalkDir;

use crate::output::OutputTransaction;
use crate::scheduler::JobContext;

use super::io::cancelled;
use super::{
    ArchiveBackend, ArchiveError, ArchiveOutcome, ArchiveOutputValidator, DEFAULT_COMPRESSION_LEVEL,
};

impl ArchiveBackend {
    /// Handles `Convert` operation for archives (ZIP, TAR, GZIP, and RAR inputs).
    pub(super) fn execute_convert(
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
