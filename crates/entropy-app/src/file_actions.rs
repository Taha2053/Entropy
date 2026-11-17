// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop integrations; processing engines never resolve through these paths.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
#[cfg(unix)]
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
    // GDK's Windows clipboard publishes the FileList and `text/uri-list` as
    // CF_HDROP, which is what Explorer pastes. Explorer treats a missing
    // "Preferred DropEffect" as Copy, so Cut can never be offered.
    #[allow(unused_mut)]
    let mut providers = vec![
        gdk::ContentProvider::for_value(&list.to_value()),
        gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(format!("{}\r\n", uris.join("\r\n")).into_bytes()),
        ),
    ];
    #[cfg(unix)]
    {
        let copied = format!("copy\n{}", uris.join("\n"));
        providers.push(gdk::ContentProvider::for_bytes(
            "x-special/gnome-copied-files",
            &glib::Bytes::from_owned(copied.into_bytes()),
        ));
        // KDE interprets "0" as Copy and "1" as Cut. Never offer Cut.
        providers.push(gdk::ContentProvider::for_bytes(
            "application/x-kde-cutselection",
            &glib::Bytes::from_static(b"0"),
        ));
    }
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
    } else if cfg!(windows) {
        // The Windows clipboard carries UTF-16 text only; a path with unpaired
        // surrogates cannot be represented without substitution.
        return Err("A selected path cannot be copied as text without changing it".into());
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

/// The path's native bytes: raw Unix bytes, or Windows WTF-8 (UTF-8 unless a
/// path holds unpaired surrogates).
fn path_bytes(path: &Path) -> &[u8] {
    #[cfg(unix)]
    {
        path.as_os_str().as_bytes()
    }
    #[cfg(windows)]
    {
        path.as_os_str().as_encoded_bytes()
    }
}

fn path_list_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let capacity = paths
        .iter()
        .map(|path| path_bytes(path).len())
        .sum::<usize>()
        + paths.len().saturating_sub(1);
    let mut bytes = Vec::with_capacity(capacity);
    for (index, path) in paths.iter().enumerate() {
        if index != 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(path_bytes(path));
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
    // Console hosts need their own window; a GUI parent has none to lend and a
    // console parent (debug builds) must not be taken over.
    #[cfg(windows)]
    if windows_console_host(executable) {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        command.creation_flags(CREATE_NEW_CONSOLE);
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

/// Windows children get an explicit environment: user profile locations and
/// the system root, with PATH pinned to the system directories so nothing is
/// resolved through a caller-controlled search path.
#[cfg(windows)]
fn host_command(executable: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(executable);
    command.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot").filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if let Ok(search) = std::env::join_paths([root.join("System32"), root]) {
            command.env("PATH", search);
        }
    }
    for name in [
        "SystemRoot",
        "windir",
        "SystemDrive",
        "ComSpec",
        "PATHEXT",
        "USERPROFILE",
        "USERNAME",
        "USERDOMAIN",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "TEMP",
        "TMP",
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

/// Windows has no executable bit, and `wt.exe` is an app-execution alias (a
/// reparse point that `metadata` cannot follow), so the entry itself is checked.
#[cfg(windows)]
fn installed_executable(path: &Path) -> bool {
    path.is_absolute() && std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

#[cfg(unix)]
const TERMINALS: &[&str] = &[
    "/usr/bin/konsole",
    "/usr/bin/gnome-terminal",
    "/usr/bin/xfce4-terminal",
    "/usr/bin/xterm",
];

/// Windows Terminal, then Windows PowerShell, then the command prompt, by
/// absolute path only.
#[cfg(windows)]
fn windows_terminals() -> Vec<PathBuf> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let mut terminals = Vec::new();
    if let Some(local) = absolute("LOCALAPPDATA") {
        terminals.push(local.join(r"Microsoft\WindowsApps\wt.exe"));
    }
    if let Some(root) = absolute("SystemRoot") {
        terminals.push(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
        terminals.push(root.join(r"System32\cmd.exe"));
    }
    terminals
}

#[cfg(windows)]
fn windows_console_host(executable: &Path) -> bool {
    matches!(
        executable
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("powershell.exe" | "cmd.exe")
    )
}

/// Arguments that open `folder` in the given Windows terminal. Windows
/// PowerShell 5.1 has no `-WorkingDirectory` switch and `cmd.exe` has none
/// either, so those two start in the working directory the child is spawned in.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_terminal_arguments(executable: &Path, folder: &Path) -> Vec<std::ffi::OsString> {
    match executable
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wt.exe") => vec!["-d".into(), folder.as_os_str().to_owned()],
        Some("powershell.exe") => vec!["-NoExit".into(), "-NoProfile".into()],
        _ => Vec::new(),
    }
}

#[cfg(unix)]
pub(crate) fn terminal_available() -> bool {
    TERMINALS.iter().any(|p| installed_executable(Path::new(p)))
}

#[cfg(windows)]
pub(crate) fn terminal_available() -> bool {
    windows_terminals()
        .iter()
        .any(|path| installed_executable(path))
}

/// Distinct containing folders of the selection (the folder itself for directories).
fn terminal_folders(paths: &[PathBuf]) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    let mut folders = std::collections::BTreeSet::new();
    for path in paths {
        let folder = if path.is_dir() {
            path.as_path()
        } else {
            path.parent().ok_or("File has no containing directory")?
        };
        folders.insert(folder.to_path_buf());
    }
    Ok(folders)
}

#[cfg(unix)]
pub(crate) fn terminal(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let executable = TERMINALS
        .iter()
        .map(Path::new)
        .find(|p| installed_executable(p))
        .ok_or("Install Konsole, GNOME Terminal, Xfce Terminal, or xterm to use Terminal")?;
    for folder in terminal_folders(paths)? {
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

#[cfg(windows)]
pub(crate) fn terminal(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let executable = windows_terminals()
        .into_iter()
        .find(|path| installed_executable(path))
        .ok_or("Windows Terminal, PowerShell, or the command prompt was not found")?;
    for folder in terminal_folders(paths)? {
        let args = windows_terminal_arguments(&executable, &folder);
        launch(&executable, &args, Some(&folder))?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn share_available() -> bool {
    bluetooth_sender().is_some()
}

/// The Windows share sheet (Nearby Sharing, Bluetooth, Mail, ...) ships with
/// every supported Windows release.
#[cfg(windows)]
pub(crate) fn share_available() -> bool {
    true
}

#[cfg(unix)]
pub(crate) fn share(
    paths: &[PathBuf],
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, String> {
    validate(paths)?;
    if !share_available() {
        return Err("Bluetooth sharing needs BlueDevil (KDE) or GNOME Bluetooth".into());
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

#[cfg(unix)]
fn share_blocking(paths: &[PathBuf]) -> Result<(), String> {
    let sender = bluetooth_sender().ok_or("No Bluetooth file sender is installed")?;
    let temporary = private_share_directory()?;
    let files = prepare_share(paths, temporary.path())?;
    validate(&files)?;
    let mut command = host_command(Path::new(sender.executable));
    for file in &files {
        if let Some(flag) = sender.file_flag {
            command.arg(flag);
        }
        command.arg(file);
    }
    let status = command.status().map_err(|e| e.to_string())?;
    // Keep the private archive alive until the recipient picker/transfer exits.
    drop(temporary);
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "The Bluetooth sender closed without sending ({status}). Check that Bluetooth is on and the receiving device is paired."
        ))
    }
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

/// Private ZIP staging for the share currently open in the Windows share
/// sheet. The sheet reads its files after `ShowShareUIForWindow` returns, so
/// the archive lives until the next share or application shutdown.
#[cfg(windows)]
static SHARE_STAGING: std::sync::Mutex<Option<tempfile::TempDir>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn replace_share_staging(staging: Option<tempfile::TempDir>) {
    let mut slot = SHARE_STAGING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = staging;
}

/// Deletes any private ZIP staging left for the share sheet.
#[cfg(windows)]
pub(crate) fn release_share_staging() {
    replace_share_staging(None);
}

/// Direct OBEX Object Push to a paired phone (Windows only).
#[cfg(windows)]
#[path = "bluetooth_windows.rs"]
mod windows_bluetooth;
#[cfg(windows)]
pub(crate) use windows_bluetooth::{BluetoothEvent, cancel_bluetooth_send, send_bluetooth};

/// Whether the Send via Bluetooth wedge exists on this platform. On Linux
/// Share already is a Bluetooth sender, so a second wedge would duplicate it.
pub(crate) fn bluetooth_send_available() -> bool {
    cfg!(windows)
}

/// Hands the selection to the Windows share sheet, anchored to an Entropy
/// window. Folders are zipped first, exactly as for Bluetooth on Linux. The
/// receiver reports when the sheet was shown (or why it could not be).
#[cfg(windows)]
pub(crate) fn share(
    paths: &[PathBuf],
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, String> {
    validate(paths)?;
    let window = share_window_handle().ok_or(
        "The Windows share sheet needs an open Entropy window to attach to; open Entropy settings and try again",
    )?;
    static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ACTIVE.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Err("A share is already being prepared".into());
    }
    let paths = paths.to_vec();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        // Archive creation and file resolution run off the UI thread; showing
        // the sheet must happen on the thread that owns the window.
        let prepared = (|| {
            let temporary = private_share_directory()?;
            let files = prepare_share(&paths, temporary.path())?;
            validate(&files)?;
            let items = windows_share::resolve_items(&files)?;
            Ok::<_, String>((temporary, files, items))
        })();
        match prepared {
            Err(error) => {
                ACTIVE.store(false, std::sync::atomic::Ordering::Release);
                let _ = sender.send(Err(error));
            }
            Ok((temporary, files, items)) => {
                glib::MainContext::default().invoke(move || {
                    let result = windows_share::show(window, items, &share_title(&files));
                    if result.is_ok() {
                        replace_share_staging(Some(temporary));
                    }
                    ACTIVE.store(false, std::sync::atomic::Ordering::Release);
                    let _ = sender.send(result);
                });
            }
        }
    });
    Ok(receiver)
}

#[cfg(windows)]
fn share_title(files: &[PathBuf]) -> String {
    match files {
        [only] => only.file_name().map_or_else(
            || "Entropy".to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        files => format!("{} files", files.len()),
    }
}

/// HWND (as an integer so it can cross threads) of the Entropy window the
/// share sheet attaches to: the active window, then any visible one, then any
/// realized one.
#[cfg(windows)]
fn share_window_handle() -> Option<isize> {
    let application = gio::Application::default()?
        .downcast::<gtk::Application>()
        .ok()?;
    let windows = application.windows();
    let ordered = application
        .active_window()
        .into_iter()
        .chain(windows.iter().filter(|window| window.is_visible()).cloned())
        .chain(windows.iter().cloned());
    ordered.into_iter().find_map(|window| {
        let surface = window
            .surface()?
            .downcast::<gdk4_win32::Win32Surface>()
            .ok()?;
        Some(surface.handle().0 as isize)
    })
}

/// WinRT side of the share sheet.
#[cfg(windows)]
mod windows_share {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager};
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::{IStorageItem, StorageFile};
    use windows::Win32::Foundation::{E_FAIL, HWND};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::IDataTransferManagerInterop;
    use windows::core::{HSTRING, Interface as _};
    use windows_collections::IIterable;

    /// `StorageFile` is a free-threaded (agile) WinRT class, so the resolved
    /// items may be created on a worker thread and consumed on the UI thread.
    pub struct StorageItems(Vec<IStorageItem>);

    // SAFETY: every element is a `StorageFile` cast to `IStorageItem`;
    // `StorageFile` is marked agile, which permits use from any apartment.
    unsafe impl Send for StorageItems {}

    pub(super) struct ComApartment(bool);

    impl ComApartment {
        pub(super) fn enter() -> Self {
            // SAFETY: balanced by `CoUninitialize` in `Drop` when this succeeded.
            // A thread already in another apartment mode is left as it is.
            Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: pairs the successful `CoInitializeEx` above.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Opens each local file as a WinRT `StorageFile` (blocks; worker thread only).
    pub fn resolve_items(files: &[PathBuf]) -> Result<StorageItems, String> {
        let _apartment = ComApartment::enter();
        let mut items = Vec::with_capacity(files.len());
        for path in files {
            let describe = |error: windows::core::Error| {
                format!("Could not prepare {} for sharing: {error}", path.display())
            };
            let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_path()))
                .and_then(|operation| operation.join())
                .map_err(describe)?;
            items.push(file.cast::<IStorageItem>().map_err(describe)?);
        }
        Ok(StorageItems(items))
    }

    /// Shows the system share sheet for `items` on the window `hwnd` (UI thread only).
    pub fn show(hwnd: isize, items: StorageItems, title: &str) -> Result<(), String> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()
            .map_err(|e| format!("Windows share sheet is unavailable: {e}"))?;
        // SAFETY: `hwnd` is a live top-level window owned by this thread.
        let manager: DataTransferManager = unsafe { interop.GetForWindow(hwnd) }
            .map_err(|e| format!("Could not attach the share sheet to the window: {e}"))?;

        let pending = Arc::new(Mutex::new(Some(items)));
        let token = Arc::new(AtomicI64::new(0));
        let title = HSTRING::from(title);
        let handler = {
            let token = Arc::clone(&token);
            TypedEventHandler::<DataTransferManager, DataRequestedEventArgs>::new(
                move |sender, args| {
                    // One-shot: later shares register their own handler.
                    if let Ok(sender) = sender.ok() {
                        let _ = sender.RemoveDataRequested(token.load(Ordering::Acquire));
                    }
                    let items = pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                    let data = args.ok()?.Request()?.Data()?;
                    data.Properties()?.SetTitle(&title)?;
                    let items: Vec<Option<IStorageItem>> = items.0.into_iter().map(Some).collect();
                    data.SetStorageItems(&IIterable::<IStorageItem>::from(items), true)
                },
            )
        };
        let registered = manager
            .DataRequested(&handler)
            .map_err(|e| format!("Could not register the share data provider: {e}"))?;
        token.store(registered, Ordering::Release);
        // SAFETY: as above.
        if let Err(error) = unsafe { interop.ShowShareUIForWindow(hwnd) } {
            let _ = manager.RemoveDataRequested(registered);
            return Err(format!("Could not show the Windows share sheet: {error}"));
        }
        Ok(())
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
fn private_share_directory() -> Result<tempfile::TempDir, String> {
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
fn private_share_directory() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("entropy-share-")
        .tempdir()
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[test]
    fn windows_terminal_arguments_open_the_folder_without_unsupported_switches() {
        let folder = Path::new("folder");
        assert_eq!(
            windows_terminal_arguments(Path::new("wt.exe"), folder),
            [
                std::ffi::OsString::from("-d"),
                std::ffi::OsString::from("folder")
            ]
        );
        assert_eq!(
            windows_terminal_arguments(Path::new("PowerShell.exe"), folder),
            [
                std::ffi::OsString::from("-NoExit"),
                std::ffi::OsString::from("-NoProfile")
            ]
        );
        assert!(windows_terminal_arguments(Path::new("cmd.exe"), folder).is_empty());
    }
}
