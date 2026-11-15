// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop integrations; processing engines never resolve through these paths.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::{Path, PathBuf};

struct ClipboardOwnership {
    _hold: gio::ApplicationHoldGuard,
    changed: glib::SignalHandlerId,
}

thread_local! {
    static CLIPBOARD_HOLD: std::cell::RefCell<Option<ClipboardOwnership>> = const { std::cell::RefCell::new(None) };
}

fn validate(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() || paths.len() > 500 {
        return Err("Select between 1 and 500 local items".into());
    }
    crate::desktop_trigger::paths::validate_local_paths(paths).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn copy(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let display = gdk::Display::default().ok_or("No desktop clipboard is available")?;
    let files: Vec<_> = paths.iter().map(gio::File::for_path).collect();
    let list = gdk::FileList::from_array(&files);
    let uris = files
        .iter()
        .map(|f| f.uri().to_string())
        .collect::<Vec<_>>();
    let copied = format!("copy\n{}", uris.join("\n"));
    let providers = [
        gdk::ContentProvider::for_value(&list.to_value()),
        gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(format!("{}\r\n", uris.join("\r\n")).into_bytes()),
        ),
        gdk::ContentProvider::for_bytes(
            "x-special/gnome-copied-files",
            &glib::Bytes::from_owned(copied.into_bytes()),
        ),
        // KDE interprets "0" as Copy and "1" as Cut. Never offer Cut.
        gdk::ContentProvider::for_bytes(
            "application/x-kde-cutselection",
            &glib::Bytes::from_static(b"0"),
        ),
    ];
    display
        .clipboard()
        .set_content(Some(&gdk::ContentProvider::new_union(&providers)))
        .map_err(|e| e.to_string())?;
    hold_clipboard(&display.clipboard());
    Ok(())
}

pub(crate) fn copy_paths(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let bytes = path_list_bytes(paths);
    let mut providers = Vec::new();
    // Do not label arbitrary Unix path bytes as UTF-8 or replace them with U+FFFD.
    if let Ok(text) = std::str::from_utf8(&bytes) {
        providers.push(gdk::ContentProvider::for_value(&text.to_value()));
    }
    providers.push(gdk::ContentProvider::for_bytes(
        "text/plain",
        &glib::Bytes::from_owned(bytes),
    ));
    let display = gdk::Display::default().ok_or("No desktop clipboard is available")?;
    display
        .clipboard()
        .set_content(Some(&gdk::ContentProvider::new_union(&providers)))
        .map_err(|e| e.to_string())?;
    hold_clipboard(&display.clipboard());
    Ok(())
}

fn path_list_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let capacity = paths
        .iter()
        .map(|path| path.as_os_str().as_bytes().len())
        .sum::<usize>()
        + paths.len().saturating_sub(1);
    let mut bytes = Vec::with_capacity(capacity);
    for (index, path) in paths.iter().enumerate() {
        if index != 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(path.as_os_str().as_bytes());
    }
    bytes
}

fn hold_clipboard(clipboard: &gdk::Clipboard) {
    if let Some(application) = gio::Application::default() {
        CLIPBOARD_HOLD.with(|hold| {
            if hold.borrow().is_none() {
                let changed = clipboard.connect_changed(|clipboard| {
                    if !clipboard.is_local() {
                        CLIPBOARD_HOLD.with(|hold| {
                            if let Some(ownership) = hold.borrow_mut().take() {
                                clipboard.disconnect(ownership.changed);
                            }
                        });
                    }
                });
                *hold.borrow_mut() = Some(ClipboardOwnership {
                    _hold: application.hold(),
                    changed,
                });
            }
        });
    }
}

fn launch(
    executable: &Path,
    args: &[std::ffi::OsString],
    directory: Option<&Path>,
) -> Result<(), String> {
    let mut command = host_command(executable);
    command.args(args);
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not open {}: {e}", executable.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Host desktop services must not inherit AppImage loader/module overrides.
/// Keep only session identity and localization; children resolve desktop helpers
/// through the fixed host PATH, never an AppDir or caller-controlled PATH.
fn host_command(executable: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(executable);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    for name in [
        "HOME",
        "USER",
        "LOGNAME",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "XDG_CONFIG_HOME",
        "XDG_CONFIG_DIRS",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_MESSAGES",
        "LC_TIME",
        "LC_NUMERIC",
        "LC_COLLATE",
        "LC_MONETARY",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.stdin(std::process::Stdio::null());
    command
}

fn installed_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

const TERMINALS: &[&str] = &[
    "/usr/bin/konsole",
    "/usr/bin/gnome-terminal",
    "/usr/bin/xfce4-terminal",
    "/usr/bin/xterm",
];

pub(crate) fn terminal_available() -> bool {
    TERMINALS.iter().any(|p| installed_executable(Path::new(p)))
}

pub(crate) fn terminal(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let executable = TERMINALS
        .iter()
        .map(Path::new)
        .find(|p| installed_executable(p))
        .ok_or("Install Konsole, GNOME Terminal, Xfce Terminal, or xterm to use Terminal")?;
    let mut folders = std::collections::BTreeSet::new();
    for path in paths {
        let folder = if path.is_dir() {
            path.as_path()
        } else {
            path.parent().ok_or("File has no containing directory")?
        };
        folders.insert(folder.to_path_buf());
    }
    for folder in folders {
        let args = match executable.file_name().and_then(|n| n.to_str()) {
            Some("konsole") => vec!["--workdir".into(), folder.as_os_str().to_owned()],
            Some("gnome-terminal" | "xfce4-terminal") => {
                vec!["--working-directory".into(), folder.as_os_str().to_owned()]
            }
            _ => Vec::new(),
        };
        launch(executable, &args, Some(&folder))?;
    }
    Ok(())
}

pub(crate) fn share_available() -> bool {
    installed_executable(Path::new("/usr/bin/bluetooth-sendto"))
}

pub(crate) fn share(
    paths: &[PathBuf],
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, String> {
    validate(paths)?;
    if !share_available() {
        return Err(
            "Bluetooth sharing requires the desktop bluetooth-sendto recipient picker".into(),
        );
    }
    static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ACTIVE.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Err("A Bluetooth share is already active".into());
    }
    let paths = paths.to_vec();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = share_blocking(&paths);
        ACTIVE.store(false, std::sync::atomic::Ordering::Release);
        let _ = sender.send(result);
    });
    Ok(receiver)
}

fn share_blocking(paths: &[PathBuf]) -> Result<(), String> {
    let temporary = private_share_directory()?;
    let files = prepare_share(paths, temporary.path())?;
    validate(&files)?;
    let mut command = host_command(Path::new("/usr/bin/bluetooth-sendto"));
    command.args(&files);
    let status = command.status().map_err(|e| e.to_string())?;
    // Keep the private archive alive until the recipient picker/transfer exits.
    drop(temporary);
    if status.success() {
        Ok(())
    } else {
        Err(format!("Bluetooth sharing ended with {status}"))
    }
}

fn prepare_share(paths: &[PathBuf], directory: &Path) -> Result<Vec<PathBuf>, String> {
    validate(paths)?;
    use entropy_core::{capabilities::OperationId, jobs::*};
    use entropy_engine::{Backend, JobContext, archive::ArchiveBackend};
    let mut files = paths.to_vec();
    if paths.iter().any(|p| p.is_dir()) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
        let result = runtime.block_on(async {
            let drain = tokio::spawn(async move { while receiver.recv().await.is_some() {} });
            let result = ArchiveBackend::new()
                .execute(
                    JobRequest {
                        id: JobId::new(),
                        operation: OperationId::CreateArchive,
                        inputs: paths.to_vec(),
                        output: OutputSpec {
                            location: OutputLocation::Directory(directory.to_path_buf()),
                            collision: CollisionPolicy::Fail,
                            naming: OutputNaming::default(),
                        },
                        options: OperationOptions::CreateArchive(CreateArchiveOptions {
                            format: ArchiveFormat::Zip,
                            compression_level: Some(6),
                        }),
                    },
                    JobContext::new(tokio_util::sync::CancellationToken::new(), sender),
                )
                .await;
            drain.abort();
            result
        });
        if result.status != JobStatus::Completed {
            return Err(format!(
                "Could not prepare Bluetooth archive: {:?}",
                result.errors
            ));
        }
        for output in &result.outputs {
            std::fs::set_permissions(output, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        files = result.outputs;
    }
    Ok(files)
}

/// Owner-only (0700) staging directory, set explicitly so the host umask cannot widen it.
fn private_share_directory() -> Result<tempfile::TempDir, String> {
    let directory = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| e.to_string())?;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn copy_path_keeps_newlines_and_non_utf8_bytes_without_substitution() {
        let directory = tempfile::tempdir().unwrap();
        let paths = [
            directory
                .path()
                .join(std::ffi::OsString::from_vec(b"raw-\xff".to_vec())),
            directory.path().join("replacement-\u{fffd}"),
            directory.path().join("space # percent% newline\n.txt"),
        ];
        for path in &paths {
            std::fs::write(path, b"original").unwrap();
        }
        validate(&paths).unwrap();
        let expected = paths
            .iter()
            .map(|p| p.as_os_str().as_bytes())
            .collect::<Vec<_>>()
            .join(&b'\n');
        assert_eq!(path_list_bytes(&paths), expected);
        assert!(path_list_bytes(&paths).contains(&0xff));
        for path in paths {
            let file = gio::File::for_path(&path);
            let uri = file.uri();
            let restored = crate::desktop_trigger::paths::parse_local_file_uri(&uri).unwrap();
            assert_eq!(restored, path);
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
    }

    #[test]
    fn desktop_actions_reject_ancestor_substitution_and_special_files() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let target = directory.path().join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        let path = source.join("document");
        std::fs::write(&path, b"original").unwrap();
        std::fs::write(target.join("document"), b"private").unwrap();
        validate(std::slice::from_ref(&path)).unwrap();
        std::fs::rename(&source, directory.path().join("saved")).unwrap();
        std::os::unix::fs::symlink(&target, &source).unwrap();
        assert!(validate(&[path]).is_err());
        let socket_path = directory.path().join("socket");
        let _socket = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        assert!(validate(&[socket_path]).is_err());
    }

    #[test]
    fn optional_integrations_require_an_executable_regular_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("application");
        std::fs::write(&path, b"not executable").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!installed_executable(&path));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(installed_executable(&path));
        assert!(!installed_executable(directory.path()));
    }

    #[test]
    fn desktop_child_environment_is_explicit_and_excludes_loader_overrides() {
        let command = host_command(Path::new("/usr/bin/bluetooth-sendto"));
        let environment: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(
            environment
                .get(std::ffi::OsStr::new("PATH"))
                .copied()
                .flatten(),
            Some(std::ffi::OsStr::new("/usr/bin:/bin"))
        );
        for name in [
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "LD_AUDIT",
            "GIO_EXTRA_MODULES",
            "GDK_PIXBUF_MODULE_FILE",
            "GTK_PATH",
            "GSETTINGS_SCHEMA_DIR",
            "QT_PLUGIN_PATH",
            "PYTHONPATH",
            "XDG_DATA_DIRS",
        ] {
            assert!(!environment.contains_key(std::ffi::OsStr::new(name)));
        }
    }

    #[test]
    fn folder_share_is_a_private_validated_zip_and_preserves_sources() {
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let original = folder.join("report.txt");
        std::fs::write(&original, b"Bluetooth folder source").unwrap();
        let private = private_share_directory().unwrap();
        assert_eq!(
            std::fs::metadata(private.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let outputs = prepare_share(std::slice::from_ref(&folder), private.path()).unwrap();
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].parent(), Some(private.path()));
        assert_eq!(outputs[0].extension(), Some(std::ffi::OsStr::new("zip")));
        assert_eq!(
            std::fs::metadata(&outputs[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read(&original).unwrap(),
            b"Bluetooth folder source"
        );
        let inspected = entropy_engine::archive::ArchiveBackend::new()
            .inspect_archive(&outputs[0])
            .unwrap();
        assert_eq!(
            inspected.format,
            entropy_engine::archive::ArchiveInspectionFormat::Zip
        );
        assert!(
            inspected
                .entries
                .iter()
                .any(|entry| entry.name == "folder/report.txt"
                    && entry.uncompressed_size == 23
                    && !entry.is_dir)
        );
        let output = outputs[0].clone();
        drop(private);
        assert!(!output.exists());
        assert_eq!(std::fs::read(original).unwrap(), b"Bluetooth folder source");
    }

    #[test]
    fn folder_share_rejects_links_without_modifying_any_source() {
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let outside = source.path().join("outside.txt");
        std::fs::write(&outside, b"private source").unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("link")).unwrap();
        let private = private_share_directory().unwrap();
        assert!(prepare_share(&[folder], private.path()).is_err());
        assert_eq!(std::fs::read(outside).unwrap(), b"private source");
        assert_eq!(std::fs::read_dir(private.path()).unwrap().count(), 0);
    }
}
