//! Platform filesystem primitives that never follow links.
//!
//! File utilities open, create, remove, and rename entries without following
//! symbolic links or reparse points, and compare file identity snapshots to
//! detect concurrent modification.
//!
//! - Unix: every ancestor is walked with `openat(O_NOFOLLOW)`; entries are
//!   addressed relative to that verified directory descriptor, and renames use
//!   `renameat2(RENAME_NOREPLACE)` on Linux.
//! - Windows: pin plain directory handles, reject reparse points, create
//!   staging with a protected DACL where supported and publish by handle relative to
//!   the verified destination directory, without replacement.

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

#[cfg(unix)]
pub(crate) type PrivateDir = tempfile::TempDir;

#[cfg(unix)]
pub(crate) fn private_tempdir_in(parent: &Path, prefix: &str) -> io::Result<PrivateDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

/// FAT/exFAT have no per-user permissions. Keep exclusive random-name
/// staging there, but never silently fall back on ACL-capable volumes.
#[cfg(any(windows, test))]
fn restrict_staging(volume_flags: u32) -> bool {
    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    volume_flags & FILE_PERSISTENT_ACLS != 0
}

#[cfg(windows)]
pub use imp::{PrivateDir, is_local_drive, private_tempdir_in};

#[cfg(windows)]
mod imp {
    use super::{FileState, absolute_entry};
    use std::fs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::ptr::{null, null_mut};

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT,
        FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation, NtCreateFile,
        NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_NOT_SAME_DEVICE, HANDLE, LocalFree, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError,
        UNICODE_STRING,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileBasicInfo, FileDispositionInfo,
        GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetVolumeInformationByHandleW, SYNCHRONIZE, SetFileInformationByHandle,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };

    /// A drive letter may be mapped to a network share.
    pub fn is_local_drive(letter: u8) -> bool {
        let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK | DRIVE_CDROM
        )
    }

    const DIRECTORY_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE;
    const NO_FOLLOW: u32 = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;

    /// Keep each directory open without write/delete sharing until the
    /// operation finishes. Checking attributes by path alone races junctions.
    pub fn secure_parent(path: &Path) -> io::Result<Vec<fs::File>> {
        if path.components().any(|part| {
            matches!(part, Component::Normal(s)
            if s.as_encoded_bytes().contains(&b':') || s.as_encoded_bytes().contains(&0))
        }) {
            return Err(io::Error::other("invalid name or alternate data stream"));
        }
        let path = absolute_entry(path)?;
        if !path.is_absolute() {
            return Err(io::Error::other("drive-relative paths are not allowed"));
        }
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(io::Error::other("expected a local drive"));
        };
        if !matches!(prefix.kind(), Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) if is_local_drive(drive))
        {
            return Err(io::Error::other("expected a local drive"));
        }
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing parent"))?;
        let mut current = PathBuf::new();
        let mut guards = Vec::new();
        for component in parent.components() {
            current.push(component);
            if matches!(component, Component::Prefix(_)) {
                continue;
            }
            let directory = fs::OpenOptions::new()
                .access_mode(DIRECTORY_ACCESS)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(NO_FOLLOW)
                .open(&current)?;
            let attributes = handle_info(&directory)?.dwFileAttributes;
            if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
                != FILE_ATTRIBUTE_DIRECTORY
            {
                return Err(io::Error::other(
                    "expected a plain directory, not a link or junction",
                ));
            }
            guards.push(directory);
        }
        Ok(guards)
    }

    fn handle_info(file: &fs::File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    fn nt_result(status: i32) -> io::Result<()> {
        if status < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        Ok(())
    }

    fn entry_name(path: &Path) -> io::Result<Vec<u16>> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("missing filename"))?;
        let units: Vec<_> = name.encode_wide().take(256).collect();
        if units.len() > 255 {
            return Err(io::Error::other("filename too long"));
        }
        Ok(units)
    }

    /// Create and acquire the handle in one operation. A shared parent must
    /// neither contribute inherited ACEs nor permit a swap before we pin it.
    fn create_private(parent: &fs::File, path: &Path, directory: bool) -> io::Result<fs::File> {
        let mut flags = 0;
        if unsafe {
            GetVolumeInformationByHandleW(
                parent.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut units = entry_name(path)?;
        let length = (units.len() * size_of::<u16>()) as u16;
        let name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: units.as_mut_ptr(),
        };
        // Protected DACL: only the object's owner, inherited by child files
        // and directories. Never create first and tighten permissions later.
        let mut descriptor = null_mut();
        if super::restrict_staging(flags)
            && unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    windows_sys::w!("D:P(A;OICI;FA;;;OW)"),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: descriptor.cast(),
            ..Default::default()
        };
        let (access, sharing, kind) = if directory {
            (DIRECTORY_ACCESS, FILE_SHARE_READ, FILE_DIRECTORY_FILE)
        } else {
            (
                FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_NON_DIRECTORY_FILE,
            )
        };
        let mut handle = null_mut();
        // SAFETY: all buffers and the parent handle outlive this synchronous call.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &attributes,
                &mut IO_STATUS_BLOCK::default(),
                null(),
                0,
                sharing,
                FILE_CREATE,
                kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                null(),
                0,
            )
        };
        if !descriptor.is_null() {
            unsafe { LocalFree(descriptor) };
        }
        nt_result(status)?;
        // SAFETY: FILE_CREATE returned a fresh, owned file handle.
        Ok(unsafe { fs::File::from_raw_handle(handle) })
    }

    #[derive(Debug)]
    pub struct PrivateDir {
        path: PathBuf,
        guards: Vec<fs::File>,
    }

    impl PrivateDir {
        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for PrivateDir {
        fn drop(&mut self) {
            // Remove children while the private root is still pinned. Never
            // recursively delete by name after releasing that handle.
            if let Ok(entries) = fs::read_dir(&self.path) {
                for entry in entries.flatten() {
                    let _ = match entry.file_type() {
                        Ok(kind) if kind.is_dir() => fs::remove_dir_all(entry.path()),
                        _ => fs::remove_file(entry.path()),
                    };
                }
            }
            self.guards.pop();
            let _ = fs::remove_dir(&self.path);
        }
    }

    pub fn private_tempdir_in(parent: &Path, prefix: &str) -> io::Result<PrivateDir> {
        let path = absolute_entry(parent)?.join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        let mut guards = secure_parent(&path)?;
        let directory = create_private(guards.last().unwrap(), &path, true)?;
        guards.push(directory);
        Ok(PrivateDir { path, guards })
    }

    pub fn open_entry(path: &Path, create: bool) -> io::Result<fs::File> {
        let guards = secure_parent(path)?;
        if create {
            return create_private(guards.last().unwrap(), path, false);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if handle_info(&file)?.dwFileAttributes
            & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
            != 0
        {
            return Err(io::Error::other("expected regular file"));
        }
        Ok(file)
    }

    fn open_for_delete(path: &Path, allow_directory: bool) -> io::Result<fs::File> {
        let file = fs::OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(NO_FOLLOW)
            .open(path)?;
        let attributes = handle_info(&file)?.dwFileAttributes;
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !allow_directory && attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        {
            return Err(io::Error::other("refusing linked or unexpected entry"));
        }
        Ok(file)
    }

    pub fn remove_entry(path: &Path) -> io::Result<()> {
        let _guards = secure_parent(path)?;
        let file = open_for_delete(path, false)?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
        let _source_guards = secure_parent(from)?;
        let destination = secure_parent(to)?;
        let file = open_for_delete(from, true)?;
        let name = entry_name(to)?;
        // Aligned storage for the variable-length UTF-16 name. Zero flags
        // mean no replacement; only the last component is resolved by name.
        let bytes = size_of::<FILE_RENAME_INFORMATION>() + size_of_val(name.as_slice());
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // SAFETY: storage covers the header and name, and we own both handles
        // and the backing buffer for the duration of this synchronous rename.
        unsafe {
            (*info).RootDirectory = destination.last().unwrap().as_raw_handle();
            (*info).FileNameLength = size_of_val(name.as_slice()) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*info).FileName).cast(),
                name.len(),
            );
            nt_result(NtSetInformationFile(
                file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                info.cast(),
                bytes as u32,
                FileRenameInformation,
            ))
        }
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

    #[test]
    fn staging_restricts_only_volumes_with_persistent_acls() {
        assert!(restrict_staging(0x0000_0008));
        assert!(restrict_staging(0x0004_000f));
        assert!(!restrict_staging(0));
        assert!(!restrict_staging(0x0004_0007));
    }

    #[cfg(windows)]
    #[test]
    fn private_staging_pins_ancestors_and_inherits_only_owner_access() {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{
            ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce, IsWellKnownSid,
            OWNER_SECURITY_INFORMATION, WinCreatorOwnerRightsSid,
        };
        use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("shared");
        fs::create_dir(&parent).unwrap();
        let private = private_tempdir_in(&parent, ".stage-").unwrap();
        let staged = private.path().join("payload");
        fs::write(&staged, b"private").unwrap();
        assert!(fs::rename(&parent, temp.path().join("redirected")).is_err());
        assert!(fs::rename(private.path(), parent.join("swapped")).is_err());
        for path in [private.path(), &staged] {
            let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut owner = null_mut();
            let mut acl = null_mut();
            let mut descriptor = null_mut();
            // SAFETY: the returned owner, DACL and ACE borrow the descriptor
            // until the final LocalFree.
            unsafe {
                assert_eq!(
                    GetNamedSecurityInfoW(
                        name.as_ptr(),
                        SE_FILE_OBJECT,
                        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                        &mut owner,
                        null_mut(),
                        &mut acl,
                        null_mut(),
                        &mut descriptor
                    ),
                    0
                );
                assert!(!acl.is_null());
                assert_eq!((*acl).AceCount, 1);
                let mut ace = null_mut();
                assert_ne!(GetAce(acl, 0, &mut ace), 0);
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                assert_eq!(u32::from((*ace).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
                let sid = (&raw mut (*ace).SidStart).cast();
                assert!(
                    IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0 || EqualSid(owner, sid) != 0
                );
                LocalFree(descriptor);
            }
        }
        let published = parent.join("done");
        rename_noreplace(&staged, &published).unwrap();
        drop(private);
        assert_eq!(fs::read(&published).unwrap(), b"private");
        fs::rename(&parent, temp.path().join("released")).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_publish_rejects_streams_and_reparse_points() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::write(&source, b"unchanged").unwrap();
        fs::create_dir(&target).unwrap();
        assert!(rename_noreplace(&source, &dir.path().join("source:stream")).is_err());
        let link = dir.path().join("redirect");
        // Developer mode or the symlink privilege is required on Windows.
        if std::os::windows::fs::symlink_dir(&target, &link).is_ok() {
            assert!(rename_noreplace(&source, &link.join("out")).is_err());
            assert!(rename_noreplace(&link, &dir.path().join("published")).is_err());
            assert!(private_tempdir_in(&link, ".stage-").is_err());
            assert!(!target.join("out").exists());
        }
        assert_eq!(fs::read(source).unwrap(), b"unchanged");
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
