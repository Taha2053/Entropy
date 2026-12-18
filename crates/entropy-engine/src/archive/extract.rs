use std::ffi::OsString;
use std::fs;
use std::io::{BufReader, Seek, Write};
use std::path::Path;

use entropy_core::jobs::{JobRequest, OperationOptions};
use flate2::read::MultiGzDecoder;
use tokio_util::sync::CancellationToken;

use crate::bundle::EngineKind;
use crate::process::ProcessSpec;
use crate::scheduler::JobContext;

use super::extract_tar::is_tar_header;
use super::io::{
    cancelled, canonical_parent, copy_bounded, open_source, publish_directory, read_prefix,
    set_safe_permissions, stream_limit,
};
use super::limits::enforce_inspection_limits;
use super::namespace::{Namespace, create_extracted_file};
use super::{
    ArchiveBackend, ArchiveEntryInfo, ArchiveError, ArchiveInspection, ArchiveInspectionFormat,
    ArchiveLimits, ArchiveOutcome,
};

impl ArchiveBackend {
    /// Snapshot once, audit the complete namespace and payloads, then extract.
    /// RAR is decoded once per operation, never once per inspection pass.
    pub(super) fn process_archive(
        &self,
        path: &Path,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        cancelled(token)?;
        let mut source = open_source(&canonical_parent(path)?)?;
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

    /// Handles `ExtractArchive` operation with strict confinement.
    pub(super) fn execute_extract(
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

        let staging_dir = crate::secure_fs::private_tempdir_in(parent, ".entropy-extract-")?;
        #[cfg(not(windows))]
        let staging_path = staging_dir.path().to_path_buf();
        // The private Windows root stays pinned through publication.
        #[cfg(windows)]
        let staging_path = {
            let tree = staging_dir.path().join("tree");
            fs::create_dir(&tree)?;
            tree
        };

        let (inspection, links_skipped) =
            self.process_archive(input_path, Some(&staging_path), Some(&context.cancellation))?;
        cancelled(Some(&context.cancellation))?;
        // TempDir is created 0700; publish a conventional, owner-writable tree root.
        set_safe_permissions(&staging_path, 0o755)?;
        publish_directory(&staging_path, &dest_dir)?;
        Ok(ArchiveOutcome {
            outputs: vec![dest_dir],
            size_delta: inspection.total_uncompressed_bytes as i64
                - inspection.total_compressed_bytes as i64,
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
}
