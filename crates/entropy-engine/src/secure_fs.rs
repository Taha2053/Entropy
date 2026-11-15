//! Platform filesystem primitives that never follow links.
//!
//! File utilities open, create, remove, and rename entries without following
//! symbolic links or reparse points, and compare file identity snapshots to
//! detect concurrent modification.
//!
//! - Unix: every ancestor is walked with `openat(O_NOFOLLOW)`; entries are
//!   addressed relative to that verified directory descriptor, and renames use
//!   `renameat2(RENAME_NOREPLACE)` on Linux.
//! - Windows: ancestors are rejected if any is a reparse point (symlink,
//!   junction, mount point); entries are opened with
//!   `FILE_FLAG_OPEN_REPARSE_POINT` and checked through their handle; renames
//!   use `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, which is atomic
//!   and fails when the destination exists.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Identity and change markers of an open regular file.
///
/// Two snapshots are equal only when they describe the same file on the same
/// volume with unchanged size, link count, and modification/change times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    pub volume: u64,
    pub index: u64,
    pub links: u64,
    pub len: u64,
    pub modified: i128,
    pub changed: i128,
}

/// Reject relative paths and `..` components; returns a clean absolute path.
pub fn absolute_entry(path: &Path) -> io::Result<PathBuf> {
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

pub fn open_regular(path: &Path) -> io::Result<fs::File> {
    imp::open_entry(path, false)
}

pub fn create_regular(path: &Path) -> io::Result<fs::File> {
    imp::open_entry(path, true)
}

/// Verify that `path` is a directory reachable without following links.
pub fn ensure_directory(path: &Path) -> io::Result<()> {
    verify_parent(&path.join(".entropy-directory-check"))
}

/// Verify every ancestor of `path` is a real directory (no links).
pub fn verify_parent(path: &Path) -> io::Result<()> {
    imp::secure_parent(path).map(|_| ())
}

pub fn remove_entry(path: &Path) -> io::Result<()> {
    imp::remove_entry(path)
}

/// Rename without ever replacing an existing destination.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    imp::rename_noreplace(from, to)
}

/// True when a rename failed only because source and destination are on
/// different filesystems, so a verified copy is required.
pub fn is_cross_device(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::CrossesDevices || imp::is_cross_device_code(error)
}

pub fn file_state(file: &fs::File) -> io::Result<FileState> {
    imp::file_state(file)
}

/// Snapshot of a regular file opened without following links.
pub fn path_state(path: &Path) -> io::Result<FileState> {
    file_state(&open_regular(path)?)
}

#[cfg(unix)]
mod imp {
    use super::{FileState, absolute_entry};
    use std::ffi::CString;
    use std::fs;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    pub fn secure_parent(path: &Path) -> io::Result<fs::File> {
        let path = absolute_entry(path)?;
        let mut directory = fs::File::open("/")?;
        for component in path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?
            .components()
        {
            if let std::path::Component::Normal(name) = component {
                let name = CString::new(name.as_bytes())?;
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

    fn entry_name(path: &Path) -> io::Result<CString> {
        Ok(CString::new(
            path.file_name()
                .ok_or_else(|| io::Error::other("missing filename"))?
                .as_bytes(),
        )?)
    }

    pub fn open_entry(path: &Path, create: bool) -> io::Result<fs::File> {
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

    pub fn remove_entry(path: &Path) -> io::Result<()> {
        let parent = secure_parent(path)?;
        let name = entry_name(path)?;
        if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(target_os = "linux")]
    pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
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
    pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)?;
        fs::remove_file(from)
    }

    pub fn is_cross_device_code(error: &io::Error) -> bool {
        error.raw_os_error() == Some(libc::EXDEV)
    }

    pub fn file_state(file: &fs::File) -> io::Result<FileState> {
        let m = file.metadata()?;
        Ok(FileState {
            volume: m.dev(),
            index: m.ino(),
            links: m.nlink(),
            len: m.len(),
            modified: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
            changed: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
        })
    }
}

#[cfg(windows)]
mod imp {
    use super::{FileState, absolute_entry};
    use std::fs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{ERROR_NOT_SAME_DEVICE, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        MoveFileExW,
    };

    /// Reject any ancestor that is not a plain directory. Windows has no
    /// `openat`, so ancestors are checked by path immediately before use.
    pub fn secure_parent(path: &Path) -> io::Result<()> {
        let path = absolute_entry(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?;
        let mut current = std::path::PathBuf::new();
        for component in parent.components() {
            current.push(component);
            if !matches!(component, std::path::Component::Normal(_)) {
                continue;
            }
            let metadata = fs::symlink_metadata(&current)?;
            let attributes = metadata.file_attributes();
            if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other(format!(
                    "{} is a link or junction",
                    current.display()
                )));
            }
            if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{} is not a directory", current.display()),
                ));
            }
        }
        Ok(())
    }

    fn handle_info(file: &fs::File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub fn open_entry(path: &Path, create: bool) -> io::Result<fs::File> {
        secure_parent(path)?;
        let mut options = fs::OpenOptions::new();
        if create {
            options.write(true).create_new(true);
        } else {
            options.read(true);
        }
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = options.open(path)?;
        let info = handle_info(&file)?;
        if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(io::Error::other("expected regular file"));
        }
        Ok(file)
    }

    pub fn remove_entry(path: &Path) -> io::Result<()> {
        secure_parent(path)?;
        let attributes = fs::symlink_metadata(path)?.file_attributes();
        if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(io::Error::other("expected regular file"));
        }
        fs::remove_file(path)
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
        secure_parent(from)?;
        secure_parent(to)?;
        let from = wide(&absolute_entry(from)?);
        let to = wide(&absolute_entry(to)?);
        // Flags 0: no MOVEFILE_REPLACE_EXISTING (fails if `to` exists) and no
        // MOVEFILE_COPY_ALLOWED (cross-volume moves fail, then are copied and
        // verified by the caller).
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn is_cross_device_code(error: &io::Error) -> bool {
        error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32)
    }

    pub fn file_state(file: &fs::File) -> io::Result<FileState> {
        let info = handle_info(file)?;
        let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as HANDLE,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(FileState {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            links: u64::from(info.nNumberOfLinks),
            len: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            modified: i128::from(basic.LastWriteTime),
            changed: i128::from(basic.ChangeTime),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_tracks_identity_and_modification() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, b"same").unwrap();
        fs::write(&b, b"same").unwrap();
        let first = path_state(&a).unwrap();
        assert_eq!(first, path_state(&a).unwrap());
        assert_ne!(first.index, path_state(&b).unwrap().index);
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&a, b"changed").unwrap();
        assert_ne!(first, path_state(&a).unwrap());
    }

    #[test]
    fn rename_never_replaces_and_create_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        assert!(rename_noreplace(&a, &b).is_err());
        assert!(create_regular(&b).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"b");
        let c = dir.path().join("c.txt");
        rename_noreplace(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(&c).unwrap(), b"a");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        fs::write(&target, b"secret").unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_regular(&link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"secret");
        let real_dir = dir.path().join("real");
        fs::create_dir(&real_dir).unwrap();
        fs::write(real_dir.join("f"), b"x").unwrap();
        let dir_link = dir.path().join("dirlink");
        std::os::unix::fs::symlink(&real_dir, &dir_link).unwrap();
        assert!(open_regular(&dir_link.join("f")).is_err());
        assert!(ensure_directory(&dir_link).is_err());
    }
}
