//! Bounded streams, no-follow source opens, and atomic staging helpers.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::path::Component;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::limits::{METADATA_LIMIT, enforce_inspection_limits};
use super::{ArchiveError, ArchiveLimits};

pub(super) fn cancelled(token: Option<&CancellationToken>) -> Result<(), ArchiveError> {
    if token.is_some_and(CancellationToken::is_cancelled) {
        return Err(ArchiveError::Cancelled);
    }
    Ok(())
}

pub(super) fn stream_limit(limits: &ArchiveLimits) -> u64 {
    limits
        .max_total_bytes
        .saturating_add(METADATA_LIMIT)
        .saturating_add(limits.max_files.saturating_mul(1024))
        .saturating_add(1024 * 1024)
}

/// Resolve a user-selected path's ancestors once; the final component is kept
/// verbatim so `open_source` still refuses it when it is a symlink.
pub(super) fn canonical_parent(path: &Path) -> Result<PathBuf, ArchiveError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let name = absolute.file_name().ok_or_else(|| {
        ArchiveError::Security(format!(
            "Path has no final component: {}",
            absolute.display()
        ))
    })?;
    let parent = absolute.parent().ok_or_else(|| {
        ArchiveError::Security(format!("Path has no parent: {}", absolute.display()))
    })?;
    Ok(std::fs::canonicalize(parent)?.join(name))
}

/// Traverse from an already-open directory, rejecting symlinks in every component.
/// Callers pass paths from `canonical_parent` or descendants discovered beneath one.
#[cfg(unix)]
pub(super) fn open_source(path: &Path) -> Result<File, ArchiveError> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")?;
    let components: Vec<_> = absolute
        .components()
        .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
        .collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            return Err(ArchiveError::Security("Non-normal source ancestor".into()));
        };
        let name = CString::new(name.as_bytes())
            .map_err(|_| ArchiveError::Security("NUL source component".into()))?;
        let last = index + 1 == components.len();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if last { 0 } else { libc::O_DIRECTORY };
        // SAFETY: directory owns its descriptor and name is NUL terminated.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ELOOP) => ArchiveError::SymlinkProhibited(absolute),
                _ => error.into(),
            });
        }
        // SAFETY: openat returned a new descriptor owned by this File.
        directory = unsafe { File::from_raw_fd(fd) };
    }
    let metadata = directory.metadata()?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ArchiveError::SpecialDeviceProhibited(absolute));
    }
    Ok(directory)
}

#[cfg(windows)]
pub(super) fn open_source(path: &Path) -> Result<File, ArchiveError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const REPARSE_POINT: u32 = 0x400;
    // Directories need BACKUP_SEMANTICS to open; OPEN_REPARSE_POINT opens a
    // link itself instead of its target so it can be rejected.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let absolute = crate::secure_fs::absolute_entry(path)?;
    let mut current = PathBuf::new();
    for component in absolute.components() {
        current.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        if std::fs::symlink_metadata(&current)?.file_attributes() & REPARSE_POINT != 0 {
            return Err(ArchiveError::SymlinkProhibited(current));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(&absolute)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(ArchiveError::SymlinkProhibited(absolute));
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ArchiveError::SpecialDeviceProhibited(absolute));
    }
    Ok(file)
}

/// Create a staged archive output without following or replacing anything.
pub(super) fn create_staging(path: &Path) -> Result<File, ArchiveError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    Ok(options.open(path)?)
}

/// Read until `buffer` is full or the reader reaches EOF.
pub(super) fn read_prefix<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Apply a normalized mode to an entry created inside private staging; failures propagate.
pub(super) fn set_safe_permissions(path: &Path, mode: u32) -> Result<(), ArchiveError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

pub(super) fn copy_bounded<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    limits: &ArchiveLimits,
    total: &mut u64,
    compressed: u64,
    ratio: bool,
    token: Option<&CancellationToken>,
) -> Result<u64, ArchiveError> {
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        cancelled(token)?;
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(count as u64)
            .ok_or_else(|| ArchiveError::QuotaExceeded("entry byte overflow".into()))?;
        *total = total
            .checked_add(count as u64)
            .ok_or_else(|| ArchiveError::QuotaExceeded("total byte overflow".into()))?;
        enforce_inspection_limits(limits, 0, bytes, *total, compressed, ratio)?;
        writer.write_all(&buffer[..count])?;
    }
    cancelled(token)?;
    Ok(bytes)
}

/// Caps the furthest byte a staged archive may occupy. Seeking (ZIP header
/// back-patching) is allowed; only writes past the budget are refused.
pub(super) struct BoundedWriter<W> {
    inner: W,
    limit: u64,
    position: u64,
}
impl<W> BoundedWriter<W> {
    pub(super) fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            limit,
            position: 0,
        }
    }
}
impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let end = self
            .position
            .checked_add(buffer.len() as u64)
            .ok_or_else(|| io::Error::other("archive output position overflow"))?;
        if end > self.limit {
            return Err(io::Error::other("archive output exceeds its byte budget"));
        }
        let count = self.inner.write(buffer)?;
        self.position += count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl<W: Seek> Seek for BoundedWriter<W> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = self.inner.seek(target)?;
        Ok(self.position)
    }
}

/// Streams one creation source under cancellation, entry/total quotas, and a
/// fixed expected length so a growing file cannot desynchronize TAR framing.
pub(super) struct CreationReader<'a, R> {
    inner: &'a mut R,
    limits: ArchiveLimits,
    total: &'a mut u64,
    token: &'a CancellationToken,
    expected: u64,
    pub(super) bytes: u64,
}
impl<'a, R: Read> CreationReader<'a, R> {
    pub(super) fn new(
        inner: &'a mut R,
        limits: ArchiveLimits,
        total: &'a mut u64,
        token: &'a CancellationToken,
        expected: u64,
    ) -> Self {
        Self {
            inner,
            limits,
            total,
            token,
            expected,
            bytes: 0,
        }
    }
}
impl<R: Read> Read for CreationReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.token.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "archive creation cancelled",
            ));
        }
        // Allow one byte beyond the expected length so growth is detected, not truncated.
        let allowed = self.expected.saturating_add(1).saturating_sub(self.bytes);
        let window = buffer
            .len()
            .min(usize::try_from(allowed).unwrap_or(usize::MAX));
        if window == 0 {
            return Err(io::Error::other("source grew during archive creation"));
        }
        let count = self.inner.read(&mut buffer[..window])?;
        self.bytes += count as u64;
        if self.bytes > self.expected {
            return Err(io::Error::other("source grew during archive creation"));
        }
        *self.total = self.total.saturating_add(count as u64);
        enforce_inspection_limits(&self.limits, 0, self.bytes, *self.total, 0, false)
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(count)
    }
}

/// Atomically publish a staged directory; any existing destination, including
/// an empty directory, is a collision rather than a replacement target.
pub(super) fn publish_directory(source: &Path, destination: &Path) -> Result<(), ArchiveError> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| ArchiveError::Security("NUL publication path".into()))?;
        let target = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| ArchiveError::Security("NUL publication path".into()))?;
        // SAFETY: both names are NUL terminated and remain alive for the call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Err(ArchiveError::Overwrite(destination.to_path_buf()));
        }
        Err(error.into())
    }
    #[cfg(windows)]
    {
        // MoveFileExW without REPLACE_EXISTING is atomic on one volume and
        // fails when the destination exists, directories included.
        match crate::secure_fs::rename_noreplace(source, destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Err(ArchiveError::Overwrite(destination.to_path_buf()))
            }
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (source, destination);
        Err(ArchiveError::Security(
            "atomic directory no-replace unavailable".into(),
        ))
    }
}
