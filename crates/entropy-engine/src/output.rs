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

/// Atomic transaction for staging, validating, and publishing an output file.
#[derive(Debug)]
pub struct OutputTransaction {
    destination: PathBuf,
    staging_path: PathBuf,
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
        if destination.exists() {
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
        let unique_id = uuid::Uuid::new_v4();
        let staging_name = format!(".{}.entropy-stage-{}", name_str, unique_id);
        let staging_path = parent.join(staging_name);

        Ok(Self {
            destination,
            staging_path,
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
        if self.committed {
            return Err(EngineError::InvalidOutputDestination {
                reason: "transaction already committed".to_string(),
            });
        }

        // 1. Staging file must exist
        if !self.staging_path.exists() {
            return Err(EngineError::StagingMissing {
                path: self.staging_path.clone(),
            });
        }

        // 2. Cross-filesystem verification
        #[cfg(unix)]
        {
            let staging_meta = fs::symlink_metadata(&self.staging_path).map_err(EngineError::Io)?;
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

        // 4. Resolve target destination path
        let final_dest = match self.policy {
            CollisionPolicy::Fail => {
                if self.destination.exists() {
                    return Err(EngineError::OutputCollision {
                        path: self.destination.clone(),
                    });
                }
                self.destination.clone()
            }
            CollisionPolicy::Skip => {
                if self.destination.exists() {
                    return Err(EngineError::OutputSkippedCollision {
                        path: self.destination.clone(),
                    });
                }
                self.destination.clone()
            }
            CollisionPolicy::AutoRename => {
                if !self.destination.exists() {
                    self.destination.clone()
                } else {
                    Self::resolve_auto_rename(&self.destination)?
                }
            }
        };

        // 5. Atomic publication with no-clobber
        Self::publish_atomic_no_clobber(&self.staging_path, &final_dest)?;

        // 6. Mark committed
        self.committed = true;
        Ok(final_dest)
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

    /// Resolve next available filename when `CollisionPolicy::AutoRename` applies.
    fn resolve_auto_rename(dest: &Path) -> Result<PathBuf, EngineError> {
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

        for i in 1..=10000 {
            let candidate_name = match ext {
                Some(ext) => format!("{} ({}).{}", stem, i, ext),
                None => format!("{} ({})", stem, i),
            };
            let candidate_path = parent.join(candidate_name);
            if !candidate_path.exists() {
                return Ok(candidate_path);
            }
        }

        Err(EngineError::OutputCollision {
            path: dest.to_path_buf(),
        })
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
                if dst.exists() {
                    return Err(EngineError::OutputCollision {
                        path: dst.to_path_buf(),
                    });
                }
                if fs::hard_link(src, dst).is_ok() {
                    let _ = fs::remove_file(src);
                    return Ok(());
                }
            }

            Err(EngineError::Io(err))
        }

        #[cfg(not(unix))]
        {
            if dst.exists() {
                return Err(EngineError::OutputCollision {
                    path: dst.to_path_buf(),
                });
            }
            fs::rename(src, dst).map_err(EngineError::Io)?;
            Ok(())
        }
    }
}

impl Drop for OutputTransaction {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.staging_path);
            let _ = fs::remove_dir_all(&self.staging_path);
        }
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
}
