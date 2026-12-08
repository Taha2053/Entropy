// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native sharing shared by the GTK and Tauri frontends.
//!
//! * Linux: Share opens the installed BlueDevil or GNOME Bluetooth picker
//!   (absolute host executable, explicit environment) with a validated, private
//!   copy of the selection; folders are zipped first and the archive lives until
//!   the picker exits.
//! * Windows: Share opens the system share sheet on an owner window supplied by
//!   the frontend; Send via Bluetooth shows the native device picker and pushes
//!   each file over RFCOMM with the OBEX client in [`crate::obex`].
//!
//! Frontend-specific pieces (main-thread dispatch, the owner `HWND`) come in
//! through [`ShareHost`]; nothing here imports a toolkit.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[cfg(windows)]
mod bluetooth;
#[cfg(windows)]
mod sheet;

#[cfg(windows)]
pub use bluetooth::{BluetoothEvent, send_bluetooth};

const MAX_ITEMS: usize = 500;
const POLL: Duration = Duration::from_millis(100);

/// Set on application shutdown: archive creation stops, blocked Bluetooth
/// calls are cancelled, a running picker process is killed, and no new share
/// starts.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static PICKER_PROCESS: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

/// The frontend's contribution to native sharing.
pub trait ShareHost: Send + Sync + 'static {
    /// Runs `task` on the thread that owns the application's windows and
    /// message loop. The task may be dropped unrun if that thread is gone;
    /// every resource it carries is released by `Drop`.
    fn run_on_ui_thread(&self, task: Box<dyn FnOnce() + Send>);

    /// `HWND` (as an integer) of the window the Windows share sheet attaches
    /// to; only called on the UI thread. Unused on Linux.
    fn owner_window(&self) -> Option<isize>;
}

/// Stops running and future shares and releases Windows share-sheet staging.
pub fn shutdown() {
    SHUTDOWN.store(true, Ordering::Release);
    #[cfg(unix)]
    if let Some(child) = PICKER_PROCESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        // Kill the owned child before the event loop can exit. Merely setting
        // a flag leaves a race with the worker's next polling interval.
        let _ = child.kill();
    }
    #[cfg(windows)]
    sheet::release_share_staging();
}

fn ensure_running() -> Result<(), String> {
    if SHUTDOWN.load(Ordering::Acquire) {
        Err("Entropy is shutting down".into())
    } else {
        Ok(())
    }
}

/// Single-flight flag held for the lifetime of the guard, including when the
/// task carrying it is dropped without running.
struct ActiveGuard(&'static AtomicBool);

impl ActiveGuard {
    fn acquire(flag: &'static AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::AcqRel)).then_some(Self(flag))
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn validate(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() || paths.len() > MAX_ITEMS {
        return Err("Select between 1 and 500 local items".into());
    }
    crate::desktop_trigger::paths::validate_local_paths(paths).map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether the Send via Bluetooth wedge exists on this platform. On Linux
/// Share already is a Bluetooth sender, so a second wedge would duplicate it.
pub fn bluetooth_send_available() -> bool {
    cfg!(windows)
}

/// The Windows share sheet (Nearby Sharing, Bluetooth, Mail, ...) ships with
/// every supported Windows release.
#[cfg(windows)]
pub fn share_available() -> bool {
    true
}

#[cfg(unix)]
pub fn share_available() -> bool {
    bluetooth_sender().is_some()
}

/// Hands the selection to the platform sharing surface and returns a receiver
/// that reports when it finished (Linux: the picker exited) or was shown
/// (Windows), or why it could not be. Folders are zipped first. On Windows
/// this must run on the UI thread.
#[cfg(windows)]
pub fn share(
    paths: &[PathBuf],
    host: Arc<dyn ShareHost>,
) -> Result<mpsc::Receiver<Result<(), String>>, String> {
    sheet::share(paths, host)
}

#[cfg(unix)]
pub fn share(
    paths: &[PathBuf],
    _host: Arc<dyn ShareHost>,
) -> Result<mpsc::Receiver<Result<(), String>>, String> {
    ensure_running()?;
    validate(paths)?;
    if !share_available() {
        return Err("Bluetooth sharing needs BlueDevil (KDE) or GNOME Bluetooth".into());
    }
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    let active = ActiveGuard::acquire(&ACTIVE).ok_or("A Bluetooth share is already active")?;
    let paths = paths.to_vec();
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = share_blocking(&paths);
        drop(active);
        let _ = sender.send(result);
    });
    Ok(receiver)
}

#[cfg(unix)]
fn share_blocking(paths: &[PathBuf]) -> Result<(), String> {
    let sender = bluetooth_sender().ok_or("No Bluetooth file sender is installed")?;
    let temporary = private_share_directory()?;
    let files = prepare_share(paths, temporary.path())?;
    validate(&files)?;
    ensure_running()?;
    let mut command = host_command(Path::new(sender.executable));
    for file in &files {
        if let Some(flag) = sender.file_flag {
            command.arg(flag);
        }
        command.arg(file);
    }
    {
        let mut slot = PICKER_PROCESS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_running()?;
        *slot = Some(command.spawn().map_err(|error| error.to_string())?);
    }
    // The private archive stays until the recipient picker/transfer exits.
    let status = loop {
        {
            let mut slot = PICKER_PROCESS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let child = slot.as_mut().ok_or("Bluetooth picker stopped")?;
            match child.try_wait() {
                Ok(Some(status)) => {
                    *slot = None;
                    break status;
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    *slot = None;
                    return Err(error.to_string());
                }
            }
        }
        std::thread::sleep(POLL);
    };
    drop(temporary);
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "The Bluetooth sender closed without sending ({status}). Check that Bluetooth is on and the receiving device is paired."
        ))
    }
}

/// Host desktop services must not inherit AppImage loader/module overrides.
/// Keep only session identity and localization; children resolve desktop helpers
/// through the fixed host PATH, never an AppDir or caller-controlled PATH.
#[cfg(unix)]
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

#[cfg(unix)]
fn installed_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// A desktop Bluetooth sender that shows its own device picker.
#[cfg(unix)]
struct BluetoothSender {
    executable: &'static str,
    /// Flag placed before every file, if the tool needs one.
    file_flag: Option<&'static str>,
}

/// KDE's BlueDevil wizard on Plasma (GNOME's picker exits immediately there),
/// GNOME's `bluetooth-sendto` elsewhere, falling back to whichever exists.
#[cfg(unix)]
fn bluetooth_sender() -> Option<BluetoothSender> {
    const BLUEDEVIL: BluetoothSender = BluetoothSender {
        executable: "/usr/bin/bluedevil-sendfile",
        file_flag: Some("--files"),
    };
    const GNOME: BluetoothSender = BluetoothSender {
        executable: "/usr/bin/bluetooth-sendto",
        file_flag: None,
    };
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|part| part.eq_ignore_ascii_case("KDE"))
    });
    let order = if kde {
        [BLUEDEVIL, GNOME]
    } else {
        [GNOME, BLUEDEVIL]
    };
    order
        .into_iter()
        .find(|sender| installed_executable(Path::new(sender.executable)))
}

/// Zips folders into `directory` (a private staging directory) and returns
/// the files to hand over; plain files pass through untouched. Application
/// shutdown cancels the archive job.
pub fn prepare_share(paths: &[PathBuf], directory: &Path) -> Result<Vec<PathBuf>, String> {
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
            let token = tokio_util::sync::CancellationToken::new();
            let watcher = tokio::spawn({
                let token = token.clone();
                async move {
                    while !SHUTDOWN.load(Ordering::Acquire) {
                        tokio::time::sleep(POLL).await;
                    }
                    token.cancel();
                }
            });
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
                    JobContext::new(token, sender),
                )
                .await;
            watcher.abort();
            drain.abort();
            result
        });
        if result.status != JobStatus::Completed {
            return Err(format!(
                "Could not prepare {} archive: {:?}",
                if cfg!(windows) { "share" } else { "Bluetooth" },
                result.errors
            ));
        }
        #[cfg(unix)]
        for output in &result.outputs {
            std::fs::set_permissions(output, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        files = result.outputs;
    }
    Ok(files)
}

/// Owner-only (0700) staging directory, set explicitly so the host umask cannot widen it.
#[cfg(unix)]
pub fn private_share_directory() -> Result<tempfile::TempDir, String> {
    let directory = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| e.to_string())?;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    Ok(directory)
}

/// A fresh directory under the user's own `%TEMP%`, whose inherited ACL
/// already restricts access to the user, SYSTEM, and administrators.
#[cfg(windows)]
pub fn private_share_directory() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("entropy-share-")
        .tempdir()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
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

    #[cfg(unix)]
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
    fn active_guard_releases_when_its_task_is_dropped_unrun() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        let guard = ActiveGuard::acquire(&FLAG).unwrap();
        assert!(ActiveGuard::acquire(&FLAG).is_none());
        let task: Box<dyn FnOnce() + Send> = Box::new(move || drop(guard));
        drop(task);
        assert!(ActiveGuard::acquire(&FLAG).is_some());
    }

    #[test]
    fn folder_share_is_a_private_validated_zip_and_preserves_sources() {
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let original = folder.join("report.txt");
        std::fs::write(&original, b"Bluetooth folder source").unwrap();
        let private = private_share_directory().unwrap();
        #[cfg(unix)]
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
        #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn folder_share_skips_links_without_following_them() {
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("report.txt"), b"shared").unwrap();
        let outside = source.path().join("outside.txt");
        std::fs::write(&outside, b"private source").unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("link")).unwrap();
        let private = private_share_directory().unwrap();
        let outputs = prepare_share(&[folder], private.path()).unwrap();
        let inspected = entropy_engine::archive::ArchiveBackend::new()
            .inspect_archive(&outputs[0])
            .unwrap();
        let names: Vec<_> = inspected.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"folder/report.txt"));
        assert!(!names.iter().any(|name| name.ends_with("link")));
        assert_eq!(std::fs::read(outside).unwrap(), b"private source");
    }
}
