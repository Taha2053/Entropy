// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strict local-path validation shared by every drag, drop, and shelf entry point.
//!
//! Every path that reaches an action is absolute, local, free of links and
//! special files, and revalidated immediately before use. One bad entry rejects
//! the whole transaction; valid siblings are never processed on their own.
//!
//! * Unix: absolute POSIX paths, no symlink in any component, regular files and
//!   directories only (no devices, FIFOs, or sockets).
//! * Windows: absolute drive-letter paths on local volumes (`C:\dir\file`), no
//!   UNC/device/verbatim prefixes, no reparse point (symlink, junction, mount
//!   point) in any component, no reserved device names, regular files and
//!   directories only.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use thiserror::Error;

#[cfg(any(unix, test))]
/// Maximum payload accepted from an untrusted drag/selection source.
pub const MAX_SELECTION_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Maximum number of paths accepted in one transaction.
pub const MAX_DROPPED_PATHS: usize = 256;
#[cfg(any(unix, test))]
/// Maximum encoded URI line length.
pub const MAX_URI_LINE_BYTES: usize = 16 * 1024;

/// Whole-transaction URI validation failure.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UriListError {
    #[error("URI payload is empty")]
    Empty,
    #[cfg(any(unix, test))]
    #[error("URI line exceeds the configured bound")]
    LineTooLong,
    #[cfg(any(unix, test))]
    #[error("URI is not an absolute local file URI")]
    InvalidUri,
    #[error("drop contains too many paths")]
    TooManyPaths,
    #[error("path is missing, ambiguous, or has an unsupported filesystem type")]
    UnsupportedPath,
}

#[cfg(any(unix, test))]
/// Parse and validate a complete `text/uri-list` transaction.
///
/// One invalid, missing, special, or symlinked path rejects the entire payload;
/// valid siblings are never processed as a partial transaction.
pub fn parse_and_validate_uri_list(payload: &str) -> Result<Vec<PathBuf>, UriListError> {
    if payload.len() > MAX_SELECTION_PAYLOAD_BYTES {
        return Err(UriListError::InvalidUri);
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut records = 0_usize;

    for raw_line in payload.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        records += 1;
        if records > MAX_DROPPED_PATHS {
            return Err(UriListError::TooManyPaths);
        }
        if line.len() > MAX_URI_LINE_BYTES {
            return Err(UriListError::LineTooLong);
        }
        let path = parse_local_file_uri(line).ok_or(UriListError::InvalidUri)?;
        if !seen.insert(path.clone()) {
            continue;
        }
        validate_local_path(&path)?;
        paths.push(path);
    }

    if paths.is_empty() {
        Err(UriListError::Empty)
    } else {
        Ok(paths)
    }
}

/// Revalidate paths immediately before dispatching an action.
pub fn validate_local_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, UriListError> {
    if paths.is_empty() {
        return Err(UriListError::Empty);
    }
    if paths.len() > MAX_DROPPED_PATHS {
        return Err(UriListError::TooManyPaths);
    }
    let mut validated = Vec::with_capacity(paths.len());
    let mut seen = HashSet::with_capacity(paths.len());
    for path in paths {
        validate_local_path(path)?;
        if seen.insert(path.clone()) {
            validated.push(path.clone());
        }
    }
    Ok(validated)
}

#[cfg(unix)]
fn validate_local_path(path: &Path) -> Result<(), UriListError> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Component;

    if !path.is_absolute()
        || path == Path::new("/")
        || path.as_os_str().as_bytes().len() > libc::PATH_MAX as usize
    {
        return Err(UriListError::UnsupportedPath);
    }

    let mut current = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::RootDir => current.push(Path::new("/")),
            Component::Normal(name) => current.push(name),
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(UriListError::UnsupportedPath);
            }
        }
        if current == Path::new("/") {
            continue;
        }
        let metadata =
            std::fs::symlink_metadata(&current).map_err(|_| UriListError::UnsupportedPath)?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(UriListError::UnsupportedPath);
        }
        if components.peek().is_some() {
            if !file_type.is_dir() {
                return Err(UriListError::UnsupportedPath);
            }
        } else if !file_type.is_file() && !file_type.is_dir() {
            return Err(UriListError::UnsupportedPath);
        }
    }
    Ok(())
}

/// Longest accepted path in UTF-16 code units (the NT extended-length limit).
#[cfg(windows)]
const MAX_WINDOWS_PATH_UNITS: usize = 32_767;

#[cfg(windows)]
fn validate_local_path(path: &Path) -> Result<(), UriListError> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::MetadataExt as _;
    use std::path::{Component, Prefix};

    const FILE_ATTRIBUTE_DEVICE: u32 = 0x40;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let mut units = 0_usize;
    for unit in path.as_os_str().encode_wide() {
        if unit == 0 {
            return Err(UriListError::UnsupportedPath);
        }
        units += 1;
    }
    if units > MAX_WINDOWS_PATH_UNITS || !path.is_absolute() {
        return Err(UriListError::UnsupportedPath);
    }

    let mut components = path.components().peekable();
    // Only plain `C:` drive prefixes: UNC shares, `\\?\` verbatim paths and
    // `\\.\` device namespaces are never local regular files.
    let mut current = match components.next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(letter) if entropy_engine::secure_fs::is_local_drive(letter)) => {
            PathBuf::from(prefix.as_os_str())
        }
        _ => return Err(UriListError::UnsupportedPath),
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(UriListError::UnsupportedPath);
    }
    current.push("\\");
    if components.peek().is_none() {
        // A bare drive root is never an actionable item.
        return Err(UriListError::UnsupportedPath);
    }

    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(UriListError::UnsupportedPath);
        };
        let name = name.to_str().ok_or(UriListError::UnsupportedPath)?;
        if !windows_segment_is_valid(name) {
            return Err(UriListError::UnsupportedPath);
        }
        current.push(name);

        let metadata =
            std::fs::symlink_metadata(&current).map_err(|_| UriListError::UnsupportedPath)?;
        let attributes = metadata.file_attributes();
        if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0 {
            return Err(UriListError::UnsupportedPath);
        }
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(UriListError::UnsupportedPath);
        }
        if components.peek().is_some() {
            if !file_type.is_dir() {
                return Err(UriListError::UnsupportedPath);
            }
        } else if !file_type.is_file() && !file_type.is_dir() {
            return Err(UriListError::UnsupportedPath);
        }
    }
    Ok(())
}

/// Parse one absolute local `file://` URI without canonicalizing or following links.
#[cfg(unix)]
pub fn parse_local_file_uri(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let path_part = local_uri_path_part(uri)?;
    let decoded = percent_decode(path_part.as_bytes())?;
    if decoded.is_empty() || decoded.contains(&0) {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

/// Parse one absolute local `file:///C:/dir/file` URI into a drive path.
///
/// UNC hosts (`file://server/share/...`), `\\?\` forms, relative or
/// drive-relative paths, alternate data streams and reserved device names are
/// rejected. The path is never canonicalized and no link is followed.
#[cfg(all(windows, test))]
pub fn parse_local_file_uri(uri: &str) -> Option<PathBuf> {
    let path_part = local_uri_path_part(uri)?;
    let decoded = String::from_utf8(percent_decode(path_part.as_bytes())?).ok()?;
    windows_path_from_uri_path(&decoded).map(PathBuf::from)
}

#[cfg(any(unix, test))]
/// The `/…` path portion of a `file://` URI whose authority is empty or local.
fn local_uri_path_part(uri: &str) -> Option<&str> {
    let remainder = uri.strip_prefix("file://")?;
    let path_part = if remainder.starts_with('/') {
        remainder
    } else if let Some(path) = remainder.strip_prefix("localhost") {
        if !path.starts_with('/') {
            return None;
        }
        path
    } else {
        let path = remainder.strip_prefix("127.0.0.1")?;
        if !path.starts_with('/') {
            return None;
        }
        path
    };
    if path_part.contains(['?', '#']) {
        return None;
    }
    Some(path_part)
}

/// Convert a decoded URI path (`/C:/dir/file`) into a backslash drive path.
///
/// Pure string logic so it is verified on every host.
#[cfg(test)]
fn windows_path_from_uri_path(decoded: &str) -> Option<String> {
    let rest = decoded.strip_prefix('/')?;
    let bytes = rest.as_bytes();
    let drive = *bytes.first()?;
    if !drive.is_ascii_alphabetic() || bytes.get(1) != Some(&b':') {
        return None;
    }
    let tail = &rest[2..];
    if !(tail.is_empty() || tail.starts_with('/')) {
        return None;
    }
    // A trailing slash on a directory URI is not part of the name.
    let tail = tail.strip_suffix('/').unwrap_or(tail);

    let mut out = String::with_capacity(rest.len() + 1);
    out.push(drive as char);
    out.push(':');
    if tail.is_empty() {
        out.push('\\');
        return Some(out);
    }
    for segment in tail[1..].split('/') {
        if !windows_segment_is_valid(segment) {
            return None;
        }
        out.push('\\');
        out.push_str(segment);
    }
    Some(out)
}

/// Whether one path component is an unambiguous, ordinary NTFS/FAT name.
///
/// Win32 silently strips trailing dots/spaces and maps reserved names such as
/// `NUL` to devices in any directory, so those are rejected instead of
/// guessed at; `:` would select an alternate data stream.
#[cfg(any(windows, test))]
fn windows_segment_is_valid(segment: &str) -> bool {
    if segment.is_empty()
        || segment.ends_with(['.', ' '])
        || segment.chars().any(|c| {
            c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '/')
        })
    {
        return false;
    }
    !windows_name_is_reserved(segment)
}

/// DOS device names are reserved with or without an extension.
#[cfg(any(windows, test))]
fn windows_name_is_reserved(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let numbered = stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"));
            numbered.is_some_and(|digits| {
                matches!(digits, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                    || matches!(digits, "\u{b9}" | "\u{b2}" | "\u{b3}")
            })
        }
    }
}

#[cfg(any(unix, test))]
/// Strict percent-decoder used for URI paths.
pub fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            result.push((hex_digit(high)? << 4) | hex_digit(low)?);
            index += 3;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    Some(result)
}

#[cfg(any(unix, test))]
const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    /// `file://` URI for an existing absolute local path on this platform.
    fn uri_for(path: &Path) -> String {
        let text = path.to_str().expect("UTF-8 test path");
        #[cfg(unix)]
        {
            format!("file://{}", text.replace(' ', "%20"))
        }
        #[cfg(windows)]
        {
            format!("file:///{}", text.replace('\\', "/").replace(' ', "%20"))
        }
    }

    #[test]
    fn percent_decode_is_strict() {
        assert_eq!(
            percent_decode(b"hello%20world"),
            Some(b"hello world".to_vec())
        );
        assert_eq!(percent_decode(b"%2Ftmp%2Ffoo"), Some(b"/tmp/foo".to_vec()));
        assert_eq!(percent_decode(b"%2"), None);
        assert_eq!(percent_decode(b"%ZZ"), None);
        assert_eq!(percent_decode(b"foo%"), None);
    }

    #[test]
    fn local_uri_authority_must_be_empty_or_loopback() {
        assert_eq!(local_uri_path_part("file:///a/b"), Some("/a/b"));
        assert_eq!(local_uri_path_part("file://localhost/a"), Some("/a"));
        assert_eq!(local_uri_path_part("file://127.0.0.1/a"), Some("/a"));
        assert_eq!(local_uri_path_part("file://remote/share/file"), None);
        assert_eq!(local_uri_path_part("file:/tmp/file"), None);
        assert_eq!(local_uri_path_part("https://example.test/file"), None);
        assert_eq!(local_uri_path_part("file:///tmp/file?query"), None);
        assert_eq!(local_uri_path_part("file:///tmp/file#frag"), None);
    }

    #[test]
    fn windows_uri_paths_become_drive_paths() {
        assert_eq!(
            windows_path_from_uri_path("/C:/Users/a b/x.png").as_deref(),
            Some("C:\\Users\\a b\\x.png")
        );
        assert_eq!(
            windows_path_from_uri_path("/d:/folder/").as_deref(),
            Some("d:\\folder")
        );
        assert_eq!(windows_path_from_uri_path("/C:/").as_deref(), Some("C:\\"));
        assert_eq!(
            windows_path_from_uri_path("/C:/Ünï/日本.txt").as_deref(),
            Some("C:\\Ünï\\日本.txt")
        );
    }

    #[test]
    fn windows_uri_paths_reject_unsafe_forms() {
        for bad in [
            "/tmp/file",
            "/C:file",
            "/1:/x",
            "/C:/a//b",
            "/C:/a/../b",
            "/C:/a/./b",
            "/C:/a/b.",
            "/C:/a/b ",
            "/C:/a/file.txt:stream",
            "/C:/a\\b",
            "/C:/a/b*",
            "/C:/a/b?",
            "/C:/a/<b>",
            "/C:/NUL",
            "/C:/a/nul.txt",
            "/C:/a/Com1",
            "/C:/a/LPT9.log",
            "//server/share/file",
            "//?/C:/file",
            "/C:/a/bad\u{1}name",
            "/C:/a/bad\u{0}name",
        ] {
            assert_eq!(windows_path_from_uri_path(bad), None, "{bad:?}");
        }
        assert!(windows_path_from_uri_path("/C:/a/com10").is_some());
        assert!(windows_path_from_uri_path("/C:/a/console").is_some());
    }

    #[test]
    fn uri_list_accepts_regular_files_directories_and_deduplicates() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("sample file.txt");
        let folder = dir.path().join("folder");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(&folder).unwrap();
        let folder_uri = uri_for(&folder);
        let folder_path = folder_uri.strip_prefix("file://").unwrap();
        let payload = format!(
            "# comment\r\n{}\r\nfile://localhost{folder_path}\r\n{}\r\n",
            uri_for(&file),
            uri_for(&file)
        );
        assert_eq!(
            parse_and_validate_uri_list(&payload).unwrap(),
            vec![file, folder]
        );
    }

    #[test]
    fn one_invalid_entry_rejects_the_entire_uri_transaction() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("valid.txt");
        std::fs::write(&file, b"valid").unwrap();
        let uri = uri_for(&file);
        let path = uri.strip_prefix("file://").unwrap();
        for invalid in [
            format!("https://example.test{path}"),
            format!("file://remote{path}"),
        ] {
            let payload = format!("{uri}\r\n{invalid}\r\n");
            assert_eq!(
                parse_and_validate_uri_list(&payload),
                Err(UriListError::InvalidUri),
                "{invalid}"
            );
        }
    }

    #[test]
    fn uri_list_rejects_excess_records_before_validation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("item.txt");
        std::fs::write(&file, b"data").unwrap();
        let mut payload = String::new();
        for _ in 0..(MAX_DROPPED_PATHS + 1) {
            payload.push_str(&uri_for(&file));
            payload.push_str("\r\n");
        }
        assert_eq!(
            parse_and_validate_uri_list(&payload),
            Err(UriListError::TooManyPaths)
        );
    }

    #[test]
    fn empty_and_oversized_payloads_are_rejected() {
        assert_eq!(
            parse_and_validate_uri_list("# only a comment\r\n\r\n"),
            Err(UriListError::Empty)
        );
        assert_eq!(validate_local_paths(&[]), Err(UriListError::Empty));
        assert_eq!(
            parse_and_validate_uri_list(&"#".repeat(MAX_SELECTION_PAYLOAD_BYTES + 1)),
            Err(UriListError::InvalidUri)
        );
    }

    #[cfg(unix)]
    mod unix {
        use std::os::unix::fs::{FileTypeExt as _, symlink};

        use super::*;

        #[test]
        fn local_file_uri_decodes_posix_paths() {
            assert_eq!(
                parse_local_file_uri("file:///home/user/test.txt"),
                Some(PathBuf::from("/home/user/test.txt"))
            );
            assert_eq!(
                parse_local_file_uri("file://localhost/tmp/sample%20file.pdf"),
                Some(PathBuf::from("/tmp/sample file.pdf"))
            );
            assert_eq!(parse_local_file_uri("file://remote/share/file"), None);
            assert_eq!(parse_local_file_uri("file:/tmp/file"), None);
            assert_eq!(parse_local_file_uri("https://example.test/file"), None);
            assert_eq!(parse_local_file_uri("file:///tmp/file?query"), None);
            assert_eq!(parse_local_file_uri("file:///tmp/bad%00path"), None);
        }

        #[test]
        fn uri_list_rejects_missing_symlink_and_device_entries() {
            let dir = tempdir().unwrap();
            let regular = dir.path().join("regular.txt");
            let link = dir.path().join("link.txt");
            std::fs::write(&regular, b"data").unwrap();
            symlink(&regular, &link).unwrap();

            assert_eq!(
                parse_and_validate_uri_list(&format!("file://{}\r\n", link.display())),
                Err(UriListError::UnsupportedPath)
            );
            assert_eq!(
                parse_and_validate_uri_list("file:///definitely/missing/entropy\r\n"),
                Err(UriListError::UnsupportedPath)
            );
            assert!(
                std::fs::metadata("/dev/null")
                    .unwrap()
                    .file_type()
                    .is_char_device()
            );
            assert_eq!(
                parse_and_validate_uri_list("file:///dev/null\r\n"),
                Err(UriListError::UnsupportedPath)
            );
        }

        #[test]
        fn uri_list_rejects_a_symlink_in_a_parent_component() {
            let dir = tempdir().unwrap();
            let real = dir.path().join("real");
            let alias = dir.path().join("alias");
            std::fs::create_dir(&real).unwrap();
            std::fs::write(real.join("file.txt"), b"data").unwrap();
            symlink(&real, &alias).unwrap();
            assert_eq!(
                validate_local_paths(&[alias.join("file.txt")]),
                Err(UriListError::UnsupportedPath)
            );
        }

        #[test]
        fn uri_list_rejects_fifo_and_socket() {
            let dir = tempdir().unwrap();
            let fifo = dir.path().join("fifo.pipe");
            let socket = dir.path().join("sock");
            let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
            unsafe {
                assert_eq!(libc::mkfifo(c_fifo.as_ptr(), 0o600), 0);
            }
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            assert_eq!(
                validate_local_paths(&[fifo]),
                Err(UriListError::UnsupportedPath)
            );
            assert_eq!(
                validate_local_paths(&[socket]),
                Err(UriListError::UnsupportedPath)
            );
            drop(listener);
        }
    }

    #[cfg(windows)]
    mod windows {
        use super::*;

        #[test]
        fn local_file_uri_decodes_drive_paths() {
            assert_eq!(
                parse_local_file_uri("file:///C:/Users/me/sample%20file.pdf"),
                Some(PathBuf::from(r"C:\Users\me\sample file.pdf"))
            );
            assert_eq!(
                parse_local_file_uri("file://localhost/C:/tmp/a.png"),
                Some(PathBuf::from(r"C:\tmp\a.png"))
            );
            assert_eq!(
                parse_local_file_uri("file:///C:/%E6%97%A5%E6%9C%AC.txt"),
                Some(PathBuf::from("C:\\日本.txt"))
            );
            assert_eq!(parse_local_file_uri("file://server/share/a.png"), None);
            assert_eq!(parse_local_file_uri("file:////server/share/a.png"), None);
            assert_eq!(parse_local_file_uri("file:///C:/a.png?x"), None);
            assert_eq!(parse_local_file_uri("file:///C:/bad%00name"), None);
            assert_eq!(parse_local_file_uri("file:///C:/bad%FFname"), None);
            assert_eq!(parse_local_file_uri("file:///C:/a%5Cb"), None);
            assert_eq!(parse_local_file_uri("file:///tmp/a.png"), None);
        }

        #[test]
        fn validation_rejects_non_drive_and_ambiguous_paths() {
            for bad in [
                r"\\server\share\file.txt",
                r"\\?\C:\Windows\notepad.exe",
                r"\\?\UNC\server\share\file.txt",
                r"\\.\C:\file.txt",
                r"\\?\GLOBALROOT\Device\HarddiskVolume1\file.txt",
                r"C:\Windows\notepad.exe:stream",
                r"C:file.txt",
                r"\Windows\notepad.exe",
                r"relative\file.txt",
                r"C:\",
                r"C:\Windows\..\Windows\notepad.exe",
                r"C:\Windows\NUL",
            ] {
                assert_eq!(
                    validate_local_paths(&[PathBuf::from(bad)]),
                    Err(UriListError::UnsupportedPath),
                    "{bad}"
                );
            }
        }

        #[test]
        fn validation_accepts_real_files_and_directories_and_rejects_missing() {
            let dir = tempdir().unwrap();
            let file = dir.path().join("regular.txt");
            std::fs::write(&file, b"data").unwrap();
            assert_eq!(
                validate_local_paths(&[file.clone(), dir.path().to_path_buf()]),
                Ok(vec![file, dir.path().to_path_buf()])
            );
            assert_eq!(
                validate_local_paths(&[dir.path().join("missing.txt")]),
                Err(UriListError::UnsupportedPath)
            );
        }

        #[test]
        fn validation_rejects_reparse_point_components() {
            let dir = tempdir().unwrap();
            let real = dir.path().join("real");
            let link = dir.path().join("link");
            std::fs::create_dir(&real).unwrap();
            std::fs::write(real.join("file.txt"), b"data").unwrap();
            // Directory symlinks need a privilege; skip when it is not held.
            if std::os::windows::fs::symlink_dir(&real, &link).is_err() {
                return;
            }
            assert_eq!(
                validate_local_paths(std::slice::from_ref(&link)),
                Err(UriListError::UnsupportedPath)
            );
            assert_eq!(
                validate_local_paths(&[link.join("file.txt")]),
                Err(UriListError::UnsupportedPath)
            );
        }
    }
}
