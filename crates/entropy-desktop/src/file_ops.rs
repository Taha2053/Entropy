// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded, byte-preserving local Copy, Duplicate and Move.
//!
//! Frontend-independent: the Tauri file-action queue runs
//! [`perform_file_action`] on a worker thread. Sources are revalidated as
//! regular files or directories, copies are staged next to their destination
//! and published without replacing anything, collisions get a new name, and a
//! failed copy leaves the original and the destination untouched.

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use entropy_core::capabilities::FileManagementAction;

const MAX_FILE_ACTION_ENTRIES: u64 = 100_000;
const MAX_FILE_ACTION_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_FILE_ACTION_DEPTH: usize = 64;
static COPY_STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
struct CopyBudget {
    entries: u64,
    bytes: u64,
}

/// Run Copy, Duplicate or Move for already-selected local `paths`.
///
/// `output_directory` is the saved output folder: Copy and Move place items
/// there (beside the source when empty), Duplicate always stays beside the
/// source but still requires a non-empty output directory to be a real local
/// directory. Returns a one-line outcome such as `Moved 2 item(s)`.
pub fn perform_file_action(
    action: FileManagementAction,
    paths: &[PathBuf],
    output_directory: impl AsRef<Path>,
) -> Result<String, String> {
    let output_directory = output_directory.as_ref();
    if !matches!(
        action,
        FileManagementAction::Duplicate | FileManagementAction::Copy | FileManagementAction::Move
    ) {
        return Err("Only Copy, Duplicate and Move are file operations".to_owned());
    }
    if paths.is_empty() {
        return Err("No files were supplied".to_owned());
    }
    for path in paths {
        validate_file_action_source(path)?;
    }

    let output = if output_directory.as_os_str().is_empty() {
        None
    } else {
        let output = output_directory.to_path_buf();
        let metadata = std::fs::symlink_metadata(&output)
            .map_err(|error| format!("Output directory is unavailable: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Output directory must be a real local directory".to_owned());
        }
        Some(output)
    };

    let mut completed = 0_usize;
    for source in paths {
        match action {
            FileManagementAction::Duplicate => {
                let parent = source
                    .parent()
                    .ok_or_else(|| "Source has no parent directory".to_owned())?;
                copy_with_unique_name(source, parent, true)
                    .map_err(|error| format!("Could not duplicate an item: {error}"))?;
                completed += 1;
            }
            FileManagementAction::Copy => {
                let destination = output
                    .as_deref()
                    .or_else(|| source.parent())
                    .ok_or_else(|| "Source has no destination directory".to_owned())?;
                copy_with_unique_name(source, destination, false)
                    .map_err(|error| format!("Could not copy an item: {error}"))?;
                completed += 1;
            }
            FileManagementAction::Move => {
                let destination = output
                    .as_deref()
                    .or_else(|| source.parent())
                    .ok_or_else(|| "Source has no destination directory".to_owned())?;
                if source.parent() == Some(destination) {
                    continue;
                }
                move_with_unique_name(source, destination)
                    .map_err(|error| format!("Could not move an item: {error}"))?;
                completed += 1;
            }
            _ => unreachable!("file action filtered before worker dispatch"),
        }
    }

    let verb = match action {
        FileManagementAction::Duplicate => "Duplicated",
        FileManagementAction::Copy => "Copied",
        FileManagementAction::Move => "Moved",
        _ => unreachable!("file action filtered before worker dispatch"),
    };
    Ok(format!("{verb} {completed} item(s)"))
}

fn validate_file_action_source(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Source is unavailable: {error}"))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() || (!file_type.is_file() && !file_type.is_dir()) {
        return Err("Source must be a regular file or directory".to_owned());
    }
    Ok(())
}

fn copy_with_unique_name(
    source: &Path,
    destination: &Path,
    duplicate: bool,
) -> io::Result<PathBuf> {
    for index in 0..10_000_u32 {
        let candidate = unique_destination(source, destination, duplicate, index)?;
        let mut budget = CopyBudget::default();
        #[cfg(windows)]
        let result = {
            // Pin one private parent for the entire tree, including cleanup.
            let private =
                entropy_engine::secure_fs::private_tempdir_in(destination, ".entropy-stage-")?;
            let staged = private.path().join("copy");
            copy_entry_new(source, &staged, 0, &mut budget)?;
            rename_noreplace(&staged, &candidate)
        };
        #[cfg(unix)]
        let result = copy_entry_new(source, &candidate, 0, &mut budget);
        match result {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no collision-free output name is available",
    ))
}

fn unique_destination(
    source: &Path,
    destination: &Path,
    duplicate: bool,
    index: u32,
) -> io::Result<PathBuf> {
    let file_name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    if !duplicate && index == 0 && destination.join(file_name) != source {
        return Ok(destination.join(file_name));
    }

    let stem = source.file_stem().unwrap_or(file_name);
    let mut name = stem.to_os_string();
    if duplicate {
        // `<original>_duplicated`, then `<original>_duplicated (2)` …
        name.push("_duplicated");
        if index > 0 {
            name.push(format!(" ({})", index + 1));
        }
    } else {
        let suffix = if destination.join(file_name) == source {
            index + 1
        } else {
            index
        };
        name.push(format!(" ({suffix})"));
    }
    if let Some(extension) = source.extension() {
        name.push(".");
        name.push(extension);
    }
    Ok(destination.join(name))
}

fn copy_entry_new(
    source: &Path,
    destination: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> io::Result<()> {
    if depth > MAX_FILE_ACTION_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory nesting exceeds the safety bound",
        ));
    }
    budget.entries = budget.entries.saturating_add(1);
    if budget.entries > MAX_FILE_ACTION_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory entry count exceeds the safety bound",
        ));
    }

    let metadata = std::fs::symlink_metadata(source)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "symbolic links are not copied",
        ));
    }
    if file_type.is_file() {
        budget.bytes = budget.bytes.saturating_add(metadata.len());
        if budget.bytes > MAX_FILE_ACTION_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "copy size exceeds the safety bound",
            ));
        }
        #[cfg(unix)]
        let mut input = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(source)?
        };
        // Opened with FILE_FLAG_OPEN_REPARSE_POINT; links and junctions are rejected.
        #[cfg(windows)]
        let mut input = entropy_engine::secure_fs::open_regular(source)?;
        let (staging, mut output) = create_staging_file(destination)?;
        let result = (|| {
            let copied = io::copy(
                &mut std::io::Read::by_ref(&mut input).take(metadata.len().saturating_add(1)),
                &mut output,
            )?;
            if copied != metadata.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "source changed while it was copied",
                ));
            }
            output.flush()?;
            let permissions = metadata.permissions();
            #[cfg(unix)]
            let permissions = {
                use std::os::unix::fs::PermissionsExt as _;
                // A new inode must not inherit privilege bits from the source.
                std::fs::Permissions::from_mode(permissions.mode() & 0o777)
            };
            output.set_permissions(permissions)?;
            output.sync_all()?;
            drop(output);
            rename_noreplace(&staging, destination)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&staging);
        }
        return result;
    }
    if !file_type.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported filesystem entry",
        ));
    }

    let (staging, directory) = create_staging_directory(destination)?;
    let copy_result = (|| {
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_entry_new(
                &entry.path(),
                &staging.join(entry.file_name()),
                depth + 1,
                budget,
            )?;
        }
        let original_permissions = directory.metadata()?.permissions();
        directory.set_permissions(metadata.permissions())?;
        if let Err(error) = rename_noreplace(&staging, destination) {
            // Keep the staged tree traversable for cleanup if publication fails.
            let _ = directory.set_permissions(original_permissions);
            return Err(error);
        }
        Ok(())
    })();
    drop(directory);
    if copy_result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    copy_result
}

fn staging_path(destination: &Path) -> io::Result<PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let sequence = COPY_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".entropy-stage-{}-{sequence}", std::process::id())))
}

fn create_staging_file(destination: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..100 {
        let staging = staging_path(destination)?;
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)
        };
        // create_new through a link-free ancestor chain.
        #[cfg(windows)]
        let created = entropy_engine::secure_fs::create_regular(&staging);
        match created {
            Ok(file) => return Ok((staging, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private staging file",
    ))
}

fn create_staging_directory(destination: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..100 {
        let staging = staging_path(destination)?;
        #[cfg_attr(windows, allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        #[cfg(windows)]
        entropy_engine::secure_fs::verify_parent(&staging)?;
        match builder.create(&staging) {
            Ok(()) => match open_staging_directory(&staging) {
                Ok(directory) => return Ok((staging, directory)),
                Err(error) => {
                    let _ = std::fs::remove_dir(&staging);
                    return Err(error);
                }
            },
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private staging directory",
    ))
}

#[cfg(unix)]
fn open_staging_directory(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
fn open_staging_directory(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    entropy_engine::secure_fs::verify_parent(path)?;
    let directory = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("expected a plain staging directory"));
    }
    Ok(directory)
}

fn move_with_unique_name(source: &Path, destination: &Path) -> io::Result<PathBuf> {
    for index in 0..10_000_u32 {
        let candidate = unique_destination(source, destination, false, index)?;
        match rename_noreplace(source, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no collision-free output name is available",
    ))
}

#[cfg(unix)]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source contains NUL"))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "destination contains NUL"))?;
    let result = unsafe {
        libc::renameat2(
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

/// Rename by handle relative to a pinned, link-free destination.
#[cfg(windows)]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    entropy_engine::secure_fs::rename_noreplace(source, destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_execute_file_action_duplicate() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("document.txt");
        std::fs::write(&src, b"Entropy Duplicate Test").unwrap();

        perform_file_action(
            FileManagementAction::Duplicate,
            std::slice::from_ref(&src),
            "",
        )
        .unwrap();

        let dup = dir.path().join("document_duplicated.txt");
        assert!(
            dup.is_file(),
            "duplicate file must be created beside original"
        );
        assert_eq!(std::fs::read(&dup).unwrap(), b"Entropy Duplicate Test");
        assert_eq!(std::fs::read(&src).unwrap(), b"Entropy Duplicate Test");
    }

    #[cfg(unix)]
    #[test]
    fn duplicate_clears_setuid_bit_from_file_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempdir().unwrap();
        let source = dir.path().join("document.txt");
        std::fs::write(&source, b"inert data").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o4755)).unwrap();

        perform_file_action(
            FileManagementAction::Duplicate,
            std::slice::from_ref(&source),
            "",
        )
        .unwrap();

        let mode = |path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&source), 0o4755);
        assert_eq!(mode(&dir.path().join("document_duplicated.txt")), 0o755);
    }

    #[test]
    fn test_execute_file_action_copy_and_move() {
        let dir = tempdir().unwrap();
        let out_dir = dir.path().join("output");
        std::fs::create_dir_all(&out_dir).unwrap();

        let src_copy = dir.path().join("to_copy.txt");
        std::fs::write(&src_copy, b"copy test").unwrap();

        let src_move = dir.path().join("to_move.txt");
        std::fs::write(&src_move, b"move test").unwrap();

        let output_directory = out_dir.display().to_string();
        perform_file_action(
            FileManagementAction::Copy,
            std::slice::from_ref(&src_copy),
            &output_directory,
        )
        .unwrap();
        assert!(src_copy.is_file(), "source must remain after copy");
        assert!(
            out_dir.join("to_copy.txt").is_file(),
            "copied file must exist in out_dir"
        );

        // Test Move
        perform_file_action(
            FileManagementAction::Move,
            std::slice::from_ref(&src_move),
            &output_directory,
        )
        .unwrap();
        assert!(!src_move.exists(), "source must not exist after move");
        assert!(
            out_dir.join("to_move.txt").is_file(),
            "moved file must exist in out_dir"
        );
    }

    #[test]
    fn file_copy_auto_renames_without_overwriting() {
        let dir = tempdir().unwrap();
        let source_dir = dir.path().join("source");
        let output_dir = dir.path().join("output");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&output_dir).unwrap();
        let source = source_dir.join("item.txt");
        let existing = output_dir.join("item.txt");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(&existing, b"original").unwrap();

        perform_file_action(
            FileManagementAction::Copy,
            std::slice::from_ref(&source),
            output_dir.display().to_string(),
        )
        .unwrap();

        assert_eq!(std::fs::read(existing).unwrap(), b"original");
        assert_eq!(
            std::fs::read(output_dir.join("item (1).txt")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(source).unwrap(), b"new");
    }

    #[test]
    fn move_collision_renames_without_overwriting_and_same_folder_is_skipped() {
        let dir = tempdir().unwrap();
        let source_dir = dir.path().join("source");
        let output_dir = dir.path().join("output");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&output_dir).unwrap();
        let source = source_dir.join("item.txt");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(output_dir.join("item.txt"), b"original").unwrap();

        let outcome = perform_file_action(
            FileManagementAction::Move,
            std::slice::from_ref(&source),
            &output_dir,
        )
        .unwrap();

        assert_eq!(outcome, "Moved 1 item(s)");
        assert!(!source.exists());
        assert_eq!(
            std::fs::read(output_dir.join("item.txt")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(output_dir.join("item (1).txt")).unwrap(),
            b"new"
        );

        let beside = output_dir.join("item (1).txt");
        let outcome = perform_file_action(
            FileManagementAction::Move,
            std::slice::from_ref(&beside),
            &output_dir,
        )
        .unwrap();
        assert_eq!(outcome, "Moved 0 item(s)");
        assert_eq!(std::fs::read(beside).unwrap(), b"new");
    }

    #[test]
    fn duplicate_copies_directories_recursively_and_leaves_no_staging() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("album");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("nested").join("a.bin"), b"payload").unwrap();

        perform_file_action(
            FileManagementAction::Duplicate,
            std::slice::from_ref(&source),
            "",
        )
        .unwrap();

        assert_eq!(
            std::fs::read(dir.path().join("album_duplicated/nested/a.bin")).unwrap(),
            b"payload"
        );
        assert!(source.join("nested").join("a.bin").is_file());
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().starts_with(".entropy-stage-"),
                "staging entry left behind: {name:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_missing_sources_are_rejected_before_any_change() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real.txt");
        std::fs::write(&real, b"x").unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();

        let error = perform_file_action(
            FileManagementAction::Move,
            &[real.clone(), link.clone()],
            &out,
        )
        .unwrap_err();
        assert!(error.contains("regular file or directory"), "{error}");
        assert!(
            real.is_file(),
            "valid sibling must not move after a rejected selection"
        );
        assert!(std::fs::read_dir(&out).unwrap().next().is_none());

        let missing = dir.path().join("missing.txt");
        assert!(
            perform_file_action(FileManagementAction::Copy, &[missing], &out)
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(perform_file_action(FileManagementAction::Copy, &[], &out).is_err());
    }

    #[test]
    fn non_file_operations_and_non_directory_outputs_are_rejected() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("a.txt");
        std::fs::write(&source, b"x").unwrap();
        assert!(
            perform_file_action(
                FileManagementAction::Share,
                std::slice::from_ref(&source),
                ""
            )
            .is_err()
        );
        assert!(
            perform_file_action(
                FileManagementAction::Copy,
                std::slice::from_ref(&source),
                &source
            )
            .unwrap_err()
            .contains("real local directory")
        );
    }
}
