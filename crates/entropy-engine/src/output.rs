//! Safe staging, validation, and no-clobber publication of job outputs.
//!
//! Output publication invariants:
//! - Hidden sibling staging on the destination filesystem
//! - Strict rejection of source == destination
//! - Traversal-like and empty name rejection
//! - Cross-filesystem staging rejection
//! - Enforcement of `CollisionPolicy` (Fail, Skip, AutoRename)
//! - Validation runs on staging data BEFORE publication
//! - Failed validation or dropped transaction cleans staging and publishes nothing
//! - Atomic publication using kernel `renameat2(..., RENAME_NOREPLACE)`

use std::fs;
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use entropy_core::jobs::CollisionPolicy;

use crate::EngineError;

/// Bound collision retries even when another publisher continually wins.
const MAX_AUTO_RENAME_SUFFIX: u32 = 10_000;
const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;
/// Linux filesystem component limit; candidates must stay publishable.
const NAME_MAX: usize = 255;

/// Trait implemented by validators that inspect staged output files before publication.
pub trait OutputValidator: Send + Sync {
    /// Inspect the output file at `output`. Returns `Ok(())` if valid, or an error if invalid.
    fn validate(&self, output: &Path) -> Result<(), EngineError>;
}

impl<F> OutputValidator for F
where
    F: Fn(&Path) -> Result<(), EngineError> + Send + Sync,
{
    fn validate(&self, output: &Path) -> Result<(), EngineError> {
        (self)(output)
    }
}

/// A validator that performs no checks and always succeeds.
pub struct NoOpValidator;

impl OutputValidator for NoOpValidator {
    fn validate(&self, _output: &Path) -> Result<(), EngineError> {
        Ok(())
    }
}

/// A validator that asserts the output is a non-empty regular file.
pub struct NonEmptyValidator;

impl OutputValidator for NonEmptyValidator {
    fn validate(&self, output: &Path) -> Result<(), EngineError> {
        let meta = fs::symlink_metadata(output).map_err(EngineError::Io)?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "output is empty or not a regular file: {}",
                    output.display()
                ),
            });
        }
        Ok(())
    }
}

/// Compression must make the file meaningfully smaller: a result that saves
/// less than [`ShrinkValidator::MIN_SAVING`] is discarded, so "compress" never
/// publishes a larger or equal copy. Runs `inner` first so format checks still
/// apply.
pub struct ShrinkValidator<'a, V: OutputValidator + ?Sized> {
    pub inner: &'a V,
    pub source: &'a Path,
}

impl<V: OutputValidator + ?Sized> ShrinkValidator<'_, V> {
    /// Minimum fraction of the original size a result must save.
    pub const MIN_SAVING: f64 = 0.02;
}

impl<V: OutputValidator + ?Sized> OutputValidator for ShrinkValidator<'_, V> {
    fn validate(&self, output: &Path) -> Result<(), EngineError> {
        self.inner.validate(output)?;
        let original = fs::metadata(self.source).map_err(EngineError::Io)?.len();
        let produced = fs::symlink_metadata(output).map_err(EngineError::Io)?.len();
        if (produced as f64) > (original as f64) * (1.0 - Self::MIN_SAVING) {
            return Err(EngineError::NotSmaller {
                path: self.source.to_path_buf(),
                original,
                produced,
            });
        }
        Ok(())
    }
}

/// Atomic transaction for staging, validating, and publishing an output file.
#[derive(Debug)]
pub struct OutputTransaction {
    destination: PathBuf,
    staging_path: PathBuf,
    #[cfg(windows)]
    _staging_dir: crate::secure_fs::PrivateDir,
    policy: CollisionPolicy,
    source: Option<PathBuf>,
    committed: bool,
}

impl OutputTransaction {
    /// Create a new transaction for `destination` under `policy`.
    ///
    /// Validates the destination path, creates a hidden sibling staging path,
    /// and checks early collision conditions.
    pub fn new(
        destination: impl Into<PathBuf>,
        policy: CollisionPolicy,
    ) -> Result<Self, EngineError> {
        Self::new_internal(destination.into(), None, policy)
    }

    /// Create a new transaction with an explicit source path to enforce `source != destination`.
    pub fn new_with_source(
        destination: impl Into<PathBuf>,
        source: impl Into<PathBuf>,
        policy: CollisionPolicy,
    ) -> Result<Self, EngineError> {
        Self::new_internal(destination.into(), Some(source.into()), policy)
    }

    fn new_internal(
        destination: PathBuf,
        source: Option<PathBuf>,
        policy: CollisionPolicy,
    ) -> Result<Self, EngineError> {
        // 1. Destination must be absolute
        if !destination.is_absolute() {
            return Err(EngineError::InvalidOutputDestination {
                reason: format!(
                    "destination path must be absolute: {}",
                    destination.display()
                ),
            });
        }

        // 2. Reject traversal components
        for component in destination.components() {
            if matches!(component, Component::ParentDir) {
                return Err(EngineError::InvalidOutputDestination {
                    reason: format!(
                        "destination contains parent traversal components: {}",
                        destination.display()
                    ),
                });
            }
        }

        // 3. Reject empty or traversal file names
        let file_name =
            destination
                .file_name()
                .ok_or_else(|| EngineError::InvalidOutputDestination {
                    reason: "missing filename in destination path".to_string(),
                })?;
        let name_str = file_name.to_string_lossy();
        if name_str.is_empty() || name_str == "." || name_str == ".." {
            return Err(EngineError::InvalidOutputDestination {
                reason: "destination filename is empty or traversal-like".to_string(),
            });
        }

        // 4. Destination parent directory must exist and be a directory
        let parent = destination
            .parent()
            .ok_or_else(|| EngineError::InvalidOutputDestination {
                reason: "destination has no parent directory".to_string(),
            })?;
        if !parent.is_dir() {
            return Err(EngineError::InvalidOutputDestination {
                reason: format!(
                    "destination parent directory does not exist or is not a directory: {}",
                    parent.display()
                ),
            });
        }

        // 5. Source == destination check
        if let Some(src) = &source {
            Self::check_source_destination(src, &destination)?;
        }

        // 6. Early collision check for Fail and Skip
        if fs::symlink_metadata(&destination).is_ok() {
            match policy {
                CollisionPolicy::Fail => {
                    return Err(EngineError::OutputCollision { path: destination });
                }
                CollisionPolicy::Skip => {
                    return Err(EngineError::OutputSkippedCollision { path: destination });
                }
                CollisionPolicy::AutoRename => {}
            }
        }

        // 7. Hidden sibling staging path
        #[cfg(not(windows))]
        let staging_path = parent.join(format!(".entropy-stage-{}", uuid::Uuid::new_v4()));
        // Writers (including external engines) create the file themselves.
        // On Windows they must inherit a private DACL even in a shared folder.
        #[cfg(windows)]
        let staging_dir = crate::secure_fs::private_tempdir_in(parent, ".entropy-stage-")?;
        #[cfg(windows)]
        let staging_path = staging_dir.path().join("output");

        Ok(Self {
            destination,
            staging_path,
            #[cfg(windows)]
            _staging_dir: staging_dir,
            policy,
            source,
            committed: false,
        })
    }

    /// Set or change the source path, checking that `source != destination`.
    pub fn with_source(mut self, source: impl Into<PathBuf>) -> Result<Self, EngineError> {
        let src = source.into();
        Self::check_source_destination(&src, &self.destination)?;
        self.source = Some(src);
        Ok(self)
    }

    /// The hidden sibling path where the engine should write its output.
    pub fn staging_path(&self) -> &Path {
        &self.staging_path
    }

    /// The target destination path.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// The active collision policy.
    pub fn policy(&self) -> CollisionPolicy {
        self.policy
    }

    /// The associated source path, if specified.
    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    /// Validate the staged output and atomically publish it without clobbering.
    ///
    /// If validation fails, or if a collision occurs under `Fail`/`Skip`, this
    /// returns an `Err`. The staging path remains uncommitted and will be cleaned
    /// up when `OutputTransaction` is dropped.
    pub fn commit(
        &mut self,
        validator: &(impl OutputValidator + ?Sized),
    ) -> Result<PathBuf, EngineError> {
        self.commit_internal(validator, None)
    }

    /// Check cooperative cancellation after validation and before every atomic
    /// publication attempt, including AutoRename collision retries.
    pub fn commit_cancellable(
        &mut self,
        validator: &(impl OutputValidator + ?Sized),
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<PathBuf, EngineError> {
        self.commit_internal(validator, Some(cancellation))
    }

    /// Serialize a real inspection report with a bounded writer, reopen the
    /// staged JSON for validation, then publish under the transaction policy.
    pub fn commit_json_report<T: serde::Serialize + ?Sized>(
        &mut self,
        report: &T,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<PathBuf, EngineError> {
        use std::io::{Read, Write};
        if cancellation.is_cancelled() {
            return Err(EngineError::ProcessCancelled);
        }
        struct ReportWriter<'a> {
            file: fs::File,
            remaining: u64,
            cancellation: &'a tokio_util::sync::CancellationToken,
        }
        impl Write for ReportWriter<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.cancellation.is_cancelled() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "inspection cancelled",
                    ));
                }
                if bytes.len() as u64 > self.remaining {
                    return Err(std::io::Error::other("inspection report exceeds 64 MiB"));
                }
                let count = self.file.write(bytes)?;
                self.remaining -= count as u64;
                Ok(count)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.file.flush()
            }
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut writer = std::io::BufWriter::with_capacity(
            64 * 1024,
            ReportWriter {
                file: options.open(&self.staging_path)?,
                remaining: MAX_REPORT_BYTES,
                cancellation,
            },
        );
        let failure = |message: String| {
            if cancellation.is_cancelled() {
                EngineError::ProcessCancelled
            } else {
                EngineError::ValidationFailed { message }
            }
        };
        serde_json::to_writer_pretty(&mut writer, report)
            .map_err(|error| failure(error.to_string()))?;
        let writer = writer
            .into_inner()
            .map_err(|error| failure(error.into_error().to_string()))?;
        writer.file.sync_all()?;
        drop(writer);
        self.commit_cancellable(
            &|path: &Path| {
                NonEmptyValidator.validate(path)?;
                let file = fs::File::open(path)?;
                if file.metadata()?.len() > MAX_REPORT_BYTES {
                    return Err(EngineError::ValidationFailed {
                        message: "inspection report exceeds 64 MiB".to_string(),
                    });
                }
                serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(
                    file.take(MAX_REPORT_BYTES + 1),
                ))
                .map_err(|error| EngineError::ValidationFailed {
                    message: error.to_string(),
                })?;
                Ok(())
            },
            cancellation,
        )
    }

    fn commit_internal(
        &mut self,
        validator: &(impl OutputValidator + ?Sized),
        cancellation: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<PathBuf, EngineError> {
        if self.committed {
            return Err(EngineError::InvalidOutputDestination {
                reason: "transaction already committed".to_string(),
            });
        }

        // Reject symlinks rather than validating their referents and publishing
        // the link itself. Staging outputs are always regular files.
        let staging_meta = match fs::symlink_metadata(&self.staging_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(EngineError::StagingMissing {
                    path: self.staging_path.clone(),
                });
            }
            Err(error) => return Err(EngineError::Io(error)),
        };
        if !staging_meta.is_file() {
            return Err(EngineError::NotRegularFile(self.staging_path.clone()));
        }

        // 2. Cross-filesystem verification
        #[cfg(unix)]
        {
            let parent =
                self.destination
                    .parent()
                    .ok_or_else(|| EngineError::InvalidOutputDestination {
                        reason: "missing parent directory".to_string(),
                    })?;
            let parent_meta = fs::metadata(parent).map_err(EngineError::Io)?;
            if staging_meta.dev() != parent_meta.dev() {
                return Err(EngineError::CrossDeviceStaging {
                    staging: self.staging_path.clone(),
                    destination: self.destination.clone(),
                });
            }
        }

        // 3. Validation: runs on staging file BEFORE publication
        validator.validate(&self.staging_path)?;

        // Atomic publication decides collisions, including dangling symlinks
        // and destinations created after validation or by concurrent jobs.
        let mut final_dest = self.destination.clone();
        for suffix in 0..=MAX_AUTO_RENAME_SUFFIX {
            if cancellation.is_some_and(|token| token.is_cancelled()) {
                return Err(EngineError::ProcessCancelled);
            }
            if let Some(source) = &self.source {
                Self::check_source_destination(source, &final_dest)?;
            }
            match Self::publish_atomic_no_clobber(&self.staging_path, &final_dest) {
                Ok(()) => {
                    self.committed = true;
                    return Ok(final_dest);
                }
                Err(EngineError::OutputCollision { path }) => match self.policy {
                    CollisionPolicy::Fail => return Err(EngineError::OutputCollision { path }),
                    CollisionPolicy::Skip => {
                        return Err(EngineError::OutputSkippedCollision { path });
                    }
                    CollisionPolicy::AutoRename if suffix < MAX_AUTO_RENAME_SUFFIX => {
                        final_dest = Self::auto_rename_candidate(&self.destination, suffix + 1)?;
                    }
                    CollisionPolicy::AutoRename => {
                        return Err(EngineError::OutputCollision {
                            path: self.destination.clone(),
                        });
                    }
                },
                Err(error) => return Err(error),
            }
        }
        unreachable!("bounded publication loop always returns on its final attempt")
    }

    /// Check that source and destination are not the same path.
    fn check_source_destination(source: &Path, destination: &Path) -> Result<(), EngineError> {
        if source == destination {
            return Err(EngineError::SourceEqualsDestination {
                path: destination.to_path_buf(),
            });
        }
        if let (Ok(s), Ok(d)) = (source.canonicalize(), destination.canonicalize())
            && s == d
        {
            return Err(EngineError::SourceEqualsDestination {
                path: destination.to_path_buf(),
            });
        }
        Ok(())
    }

    /// Construct a candidate; only atomic publication can establish availability.
    fn auto_rename_candidate(dest: &Path, suffix: u32) -> Result<PathBuf, EngineError> {
        let parent = dest
            .parent()
            .ok_or_else(|| EngineError::InvalidOutputDestination {
                reason: "missing parent directory".to_string(),
            })?;
        let file_name = dest.file_name().and_then(|f| f.to_str()).ok_or_else(|| {
            EngineError::InvalidOutputDestination {
                reason: "invalid filename".to_string(),
            }
        })?;

        let (stem, ext) = split_file_stem_and_extension(file_name);

        let marker = match ext {
            Some(ext) => format!(" ({}).{}", suffix, ext),
            None => format!(" ({})", suffix),
        };
        // Shorten only the stem so a valid long destination still yields a
        // publishable candidate; the numeric marker keeps candidates distinct.
        let mut stem_len = stem.len().min(NAME_MAX.saturating_sub(marker.len()));
        while !stem.is_char_boundary(stem_len) {
            stem_len -= 1;
        }
        if stem_len == 0 && !stem.is_empty() {
            return Err(EngineError::InvalidOutputDestination {
                reason: "extension leaves no room for an AutoRename candidate".to_string(),
            });
        }
        Ok(parent.join(format!("{}{}", &stem[..stem_len], marker)))
    }

    /// Atomically publish from staging to destination with no-clobber semantics.
    fn publish_atomic_no_clobber(src: &Path, dst: &Path) -> Result<(), EngineError> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let src_c = std::ffi::CString::new(src.as_os_str().as_bytes()).map_err(|e| {
                EngineError::InvalidOutputDestination {
                    reason: e.to_string(),
                }
            })?;
            let dst_c = std::ffi::CString::new(dst.as_os_str().as_bytes()).map_err(|e| {
                EngineError::InvalidOutputDestination {
                    reason: e.to_string(),
                }
            })?;

            let ret = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    src_c.as_ptr(),
                    libc::AT_FDCWD,
                    dst_c.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };

            if ret == 0 {
                return Ok(());
            }

            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EEXIST) {
                return Err(EngineError::OutputCollision {
                    path: dst.to_path_buf(),
                });
            }

            // Fallback for filesystems lacking renameat2 support
            if err.raw_os_error() == Some(libc::ENOSYS) || err.raw_os_error() == Some(libc::EINVAL)
            {
                return Self::publish_hard_link_no_clobber(src, dst);
            }

            Err(EngineError::Io(err))
        }

        #[cfg(windows)]
        {
            // Rename relative to the pinned destination directory, without replacement.
            match crate::secure_fs::rename_noreplace(src, dst) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err(EngineError::OutputCollision {
                        path: dst.to_path_buf(),
                    })
                }
                Err(error) => Err(EngineError::Io(error)),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self::publish_hard_link_no_clobber(src, dst)
        }
    }

    #[cfg(unix)]
    fn publish_hard_link_no_clobber(src: &Path, dst: &Path) -> Result<(), EngineError> {
        match fs::hard_link(src, dst) {
            // Retain the staging alias until Drop. Publication has succeeded,
            // even if removing that alias would fail.
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(EngineError::OutputCollision {
                    path: dst.to_path_buf(),
                })
            }
            Err(error) => Err(EngineError::Io(error)),
        }
    }
}

impl Drop for OutputTransaction {
    fn drop(&mut self) {
        // Also clean a staging alias left by a successful hard-link fallback.
        let _ = fs::remove_file(&self.staging_path);
    }
}

/// Split filename into base stem and extension, preserving compound archive extensions.
fn split_file_stem_and_extension(file_name: &str) -> (&str, Option<&str>) {
    if let Some(stem) = file_name.strip_suffix(".tar.gz") {
        return (stem, Some("tar.gz"));
    }
    if let Some(stem) = file_name.strip_suffix(".tar.xz") {
        return (stem, Some("tar.xz"));
    }
    if let Some(stem) = file_name.strip_suffix(".tar.bz2") {
        return (stem, Some("tar.bz2"));
    }
    match file_name.rfind('.') {
        Some(idx) if idx > 0 => (&file_name[..idx], Some(&file_name[idx + 1..])),
        _ => (file_name, None),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_source_equals_destination_rejected() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("input.txt");
        fs::write(&file, b"data").unwrap();

        let err =
            OutputTransaction::new_with_source(&file, &file, CollisionPolicy::Fail).unwrap_err();
        match err {
            EngineError::SourceEqualsDestination { path } => {
                assert_eq!(path, file);
            }
            other => panic!("expected SourceEqualsDestination, got {other:?}"),
        }
    }

    #[test]
    fn test_empty_or_traversal_name_rejected() {
        let temp = tempdir().unwrap();

        // Traversal path
        let traversal = temp.path().join("foo/../bar.txt");
        let err = OutputTransaction::new(traversal, CollisionPolicy::Fail).unwrap_err();
        assert!(matches!(err, EngineError::InvalidOutputDestination { .. }));
    }

    #[test]
    fn test_collision_fail_policy() {
        let temp = tempdir().unwrap();
        let dest = temp.path().join("existing.png");
        fs::write(&dest, b"already exists").unwrap();

        let err = OutputTransaction::new(&dest, CollisionPolicy::Fail).unwrap_err();
        match err {
            EngineError::OutputCollision { path } => {
                assert_eq!(path, dest);
            }
            other => panic!("expected OutputCollision, got {other:?}"),
        }
    }

    #[test]
    fn test_collision_skip_policy() {
        let temp = tempdir().unwrap();
        let dest = temp.path().join("existing.png");
        fs::write(&dest, b"already exists").unwrap();

        let err = OutputTransaction::new(&dest, CollisionPolicy::Skip).unwrap_err();
        match err {
            EngineError::OutputSkippedCollision { path } => {
                assert_eq!(path, dest);
            }
            other => panic!("expected OutputSkippedCollision, got {other:?}"),
        }
    }

    #[test]
    fn test_collision_auto_rename_policy() {
        let temp = tempdir().unwrap();
        let dest = temp.path().join("photo.png");
        fs::write(&dest, b"original").unwrap();

        let mut tx = OutputTransaction::new(&dest, CollisionPolicy::AutoRename).unwrap();
        fs::write(tx.staging_path(), b"new photo content").unwrap();

        let published = tx.commit(&NoOpValidator).unwrap();
        let expected = temp.path().join("photo (1).png");
        assert_eq!(published, expected);
        assert!(published.exists());
        assert_eq!(fs::read(&published).unwrap(), b"new photo content");
        assert_eq!(fs::read(&dest).unwrap(), b"original");
    }

    #[test]
    fn test_failed_validation_leaves_no_output() {
        let temp = tempdir().unwrap();
        let dest = temp.path().join("output.png");

        let mut tx = OutputTransaction::new(&dest, CollisionPolicy::Fail).unwrap();
        let staging = tx.staging_path().to_path_buf();
        fs::write(&staging, b"corrupt-data").unwrap();

        let failing_validator = |_path: &Path| -> Result<(), EngineError> {
            Err(EngineError::ValidationFailed {
                message: "image corruption detected".to_string(),
            })
        };

        let err = tx.commit(&failing_validator).unwrap_err();
        assert!(matches!(err, EngineError::ValidationFailed { .. }));

        // Destination must NOT exist
        assert!(!dest.exists());

        // Staging file must be cleaned up on drop
        drop(tx);
        assert!(!staging.exists());
    }

    #[test]
    fn test_successful_validation_publishes_output() {
        let temp = tempdir().unwrap();
        let dest = temp.path().join("valid_output.png");

        let mut tx = OutputTransaction::new(&dest, CollisionPolicy::Fail).unwrap();
        let staging = tx.staging_path().to_path_buf();
        fs::write(&staging, b"valid image data").unwrap();

        let published = tx.commit(&NonEmptyValidator).unwrap();
        assert_eq!(published, dest);
        assert!(dest.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"valid image data");
        // Staging file no longer exists
        assert!(!staging.exists());
    }

    #[test]
    fn long_destination_basename_can_be_staged_and_published() {
        let temp = tempdir().unwrap();
        let destination = temp.path().join(format!("{}.png", "x".repeat(240)));
        let mut transaction = OutputTransaction::new(&destination, CollisionPolicy::Fail).unwrap();
        fs::write(transaction.staging_path(), b"output").unwrap();
        assert_eq!(transaction.commit(&NonEmptyValidator).unwrap(), destination);
        assert_eq!(fs::read(destination).unwrap(), b"output");
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlinks_obey_all_collision_policies() {
        use std::os::unix::fs::symlink;

        let temp = tempdir().unwrap();
        let destination = temp.path().join("photo.png");
        symlink("missing", &destination).unwrap();
        assert!(matches!(
            OutputTransaction::new(&destination, CollisionPolicy::Fail),
            Err(EngineError::OutputCollision { .. })
        ));
        assert!(matches!(
            OutputTransaction::new(&destination, CollisionPolicy::Skip),
            Err(EngineError::OutputSkippedCollision { .. })
        ));
        symlink("also-missing", temp.path().join("photo (1).png")).unwrap();
        let mut transaction =
            OutputTransaction::new(&destination, CollisionPolicy::AutoRename).unwrap();
        fs::write(transaction.staging_path(), b"output").unwrap();
        let published = transaction.commit(&NonEmptyValidator).unwrap();
        assert_eq!(published, temp.path().join("photo (2).png"));
        assert_eq!(fs::read(published).unwrap(), b"output");
        assert_eq!(fs::read_link(destination).unwrap(), Path::new("missing"));
    }

    #[test]
    fn collision_after_transaction_creation_obeys_fail_and_skip() {
        for policy in [CollisionPolicy::Fail, CollisionPolicy::Skip] {
            let temp = tempdir().unwrap();
            let destination = temp.path().join("output");
            let mut transaction = OutputTransaction::new(&destination, policy).unwrap();
            fs::write(transaction.staging_path(), b"new").unwrap();
            fs::write(&destination, b"winner").unwrap();
            let result = transaction.commit(&NonEmptyValidator);
            match policy {
                CollisionPolicy::Fail => {
                    assert!(matches!(result, Err(EngineError::OutputCollision { .. })))
                }
                CollisionPolicy::Skip => assert!(matches!(
                    result,
                    Err(EngineError::OutputSkippedCollision { .. })
                )),
                CollisionPolicy::AutoRename => unreachable!(),
            }
            assert_eq!(fs::read(&destination).unwrap(), b"winner");
        }
    }

    #[test]
    fn concurrent_auto_rename_publishers_keep_every_output() {
        let temp = tempdir().unwrap();
        let destination = temp.path().join("output.tar.gz");
        let barrier = std::sync::Barrier::new(8);
        let published = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for index in 0u8..8 {
                let destination = &destination;
                let barrier = &barrier;
                workers.push(scope.spawn(move || {
                    let mut transaction =
                        OutputTransaction::new(destination, CollisionPolicy::AutoRename).unwrap();
                    fs::write(transaction.staging_path(), [index]).unwrap();
                    barrier.wait();
                    let path = transaction.commit(&NonEmptyValidator).unwrap();
                    assert_eq!(fs::read(&path).unwrap(), [index]);
                    path
                }));
            }
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<std::collections::HashSet<_>>()
        });
        assert_eq!(published.len(), 8);
        assert!(published.contains(&destination));
        for suffix in 1..8 {
            assert!(published.contains(&temp.path().join(format!("output ({suffix}).tar.gz"))));
        }
    }

    #[test]
    fn auto_rename_stops_at_the_candidate_bound() {
        let temp = tempdir().unwrap();
        let destination = temp.path().join("output");
        fs::write(&destination, b"winner").unwrap();
        for suffix in 1..=MAX_AUTO_RENAME_SUFFIX {
            fs::write(temp.path().join(format!("output ({suffix})")), b"winner").unwrap();
        }
        let mut transaction =
            OutputTransaction::new(&destination, CollisionPolicy::AutoRename).unwrap();
        let staging = transaction.staging_path().to_path_buf();
        fs::write(&staging, b"new").unwrap();
        assert!(matches!(
            transaction.commit(&NonEmptyValidator),
            Err(EngineError::OutputCollision { path }) if path == destination
        ));
        assert!(staging.exists());
        assert!(
            !temp
                .path()
                .join(format!("output ({})", MAX_AUTO_RENAME_SUFFIX + 1))
                .exists()
        );
        drop(transaction);
        assert!(!staging.exists());
    }

    #[test]
    fn cancellation_after_validation_prevents_publication() {
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join("output");
        let token = tokio_util::sync::CancellationToken::new();
        let mut transaction =
            OutputTransaction::new(&destination, CollisionPolicy::AutoRename).unwrap();
        let stage = transaction.staging_path().to_path_buf();
        fs::write(&stage, b"validated").unwrap();
        let validator = |path: &Path| {
            NonEmptyValidator.validate(path)?;
            token.cancel();
            Ok(())
        };
        assert!(matches!(
            transaction.commit_cancellable(&validator, &token),
            Err(EngineError::ProcessCancelled)
        ));
        assert!(!destination.exists());
        drop(transaction);
        assert!(!stage.exists());
    }

    #[cfg(unix)]
    #[test]
    fn staged_symlink_is_rejected_without_touching_source() {
        let temporary = tempdir().unwrap();
        let source = temporary.path().join("original");
        let destination = temporary.path().join("output");
        fs::write(&source, b"original").unwrap();
        let mut transaction =
            OutputTransaction::new_with_source(&destination, &source, CollisionPolicy::Fail)
                .unwrap();
        std::os::unix::fs::symlink(&source, transaction.staging_path()).unwrap();
        assert!(matches!(
            transaction.commit(&NonEmptyValidator),
            Err(EngineError::NotRegularFile(_))
        ));
        assert_eq!(fs::read(source).unwrap(), b"original");
        assert!(!destination.exists());
    }

    #[test]
    fn auto_rename_never_publishes_over_removed_source_path() {
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join("output");
        let source = temporary.path().join("output (1)");
        fs::write(&source, b"source").unwrap();
        fs::write(&destination, b"winner").unwrap();
        let mut transaction =
            OutputTransaction::new_with_source(&destination, &source, CollisionPolicy::AutoRename)
                .unwrap();
        fs::write(transaction.staging_path(), b"converted").unwrap();
        fs::remove_file(&source).unwrap();
        assert!(matches!(
            transaction.commit(&NonEmptyValidator),
            Err(EngineError::SourceEqualsDestination { .. })
        ));
        assert_eq!(fs::read(destination).unwrap(), b"winner");
        assert!(!source.exists());
    }

    #[test]
    fn auto_rename_of_maximum_length_destination_stays_publishable() {
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join(format!("{}.png", "é".repeat(125)));
        fs::write(&destination, b"winner").unwrap();
        let mut transaction =
            OutputTransaction::new(&destination, CollisionPolicy::AutoRename).unwrap();
        fs::write(transaction.staging_path(), b"new").unwrap();
        let published = transaction.commit(&NonEmptyValidator).unwrap();
        let name = published.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= NAME_MAX);
        assert!(name.ends_with(" (1).png"));
        assert_eq!(fs::read(published).unwrap(), b"new");
        assert_eq!(fs::read(destination).unwrap(), b"winner");
    }

    #[cfg(unix)]
    #[test]
    fn json_report_is_private_valid_and_never_clobbers() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join("report.json");
        fs::write(&destination, b"user data").unwrap();
        let report = serde_json::json!({ "path": "/input", "size": 7, "hash": "abc" });
        let token = tokio_util::sync::CancellationToken::new();
        let mut transaction =
            OutputTransaction::new(&destination, CollisionPolicy::AutoRename).unwrap();
        let published = transaction.commit_json_report(&report, &token).unwrap();
        assert_eq!(published, temporary.path().join("report (1).json"));
        let decoded: serde_json::Value =
            serde_json::from_slice(&fs::read(&published).unwrap()).unwrap();
        assert_eq!(decoded, report);
        assert_eq!(
            fs::metadata(&published).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(destination).unwrap(), b"user data");
        drop(transaction);
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 2);
    }

    #[test]
    fn cancelled_json_report_publishes_nothing() {
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join("report.json");
        let token = tokio_util::sync::CancellationToken::new();
        token.cancel();
        let mut transaction = OutputTransaction::new(&destination, CollisionPolicy::Fail).unwrap();
        assert!(matches!(
            transaction.commit_json_report(&[1u8, 2, 3], &token),
            Err(EngineError::ProcessCancelled)
        ));
        drop(transaction);
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
    }

    #[test]
    fn oversized_json_report_is_rejected_and_staging_removed() {
        struct Oversized(String);
        impl serde::Serialize for Oversized {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let chunks = (MAX_REPORT_BYTES / self.0.len() as u64 + 1) as usize;
                serializer.collect_seq(std::iter::repeat_n(self.0.as_str(), chunks))
            }
        }
        let temporary = tempdir().unwrap();
        let destination = temporary.path().join("report.json");
        let token = tokio_util::sync::CancellationToken::new();
        let mut transaction = OutputTransaction::new(&destination, CollisionPolicy::Fail).unwrap();
        assert!(matches!(
            transaction.commit_json_report(&Oversized("x".repeat(64 * 1024)), &token),
            Err(EngineError::ValidationFailed { message }) if message.contains("64 MiB")
        ));
        assert!(!destination.exists());
        drop(transaction);
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
    }
}
