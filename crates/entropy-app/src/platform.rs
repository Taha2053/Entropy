// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop-facing integration isolated from the processing core.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(unix)]
use adw::prelude::*;
use entropy_core::jobs::{JobResult, JobStatus};
#[cfg(unix)]
use gtk::gio;
#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

/// Native notification bridge. The core never imports desktop APIs.
#[derive(Clone)]
pub struct NotificationController {
    application: adw::Application,
    enabled: Rc<Cell<bool>>,
}

impl NotificationController {
    pub fn new(application: &adw::Application, enabled: bool) -> Self {
        Self {
            application: application.clone(),
            enabled: Rc::new(Cell::new(enabled)),
        }
    }
    pub fn application(&self) -> &adw::Application {
        &self.application
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.set(enabled);
    }

    pub fn notify_result(&self, result: &JobResult) {
        if !self.enabled.get() {
            return;
        }
        let (title, body) = match result.status {
            JobStatus::Completed => (
                "Entropy finished processing",
                match result.outputs.as_slice() {
                    [path] => format!("Output ready: {}", path.display()),
                    outputs => format!("{} validated outputs are ready", outputs.len()),
                },
            ),
            JobStatus::Failed
                if !result.errors.is_empty()
                    && result.errors.iter().all(|e| {
                        matches!(e, entropy_core::jobs::JobError::AlreadyCompact { .. })
                    }) =>
            {
                (
                    "Already well compressed",
                    "No smaller version was possible without losing quality; the original was kept"
                        .to_string(),
                )
            }
            JobStatus::Failed => (
                "Entropy could not process the selection",
                result
                    .errors
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "The operation failed".to_string()),
            ),
            JobStatus::Cancelled => (
                "Entropy operation cancelled",
                "No output was published".to_string(),
            ),
            JobStatus::Pending | JobStatus::Running => return,
        };
        #[cfg(windows)]
        crate::tray::notify(title, &body);
        #[cfg(unix)]
        {
            let notification = gio::Notification::new(title);
            notification.set_body(Some(&body));
            notification.set_priority(gio::NotificationPriority::Normal);
            self.application
                .send_notification(Some(&format!("job-{}", result.id)), &notification);
        }
    }

    /// Report a failed wheel action. The daemon has no window of its own, so
    /// without this a file action error (e.g. a Bluetooth sender that could
    /// not start) would be invisible. Shown even with job notifications off.
    pub fn notify_error(&self, message: &str) {
        eprintln!("entropy: {message}");
        #[cfg(windows)]
        crate::tray::notify("Entropy action failed", message);
        #[cfg(unix)]
        {
            let notification = gio::Notification::new("Entropy action failed");
            notification.set_body(Some(message));
            notification.set_priority(gio::NotificationPriority::High);
            self.application
                .send_notification(Some("action-error"), &notification);
        }
    }
}
#[cfg(unix)]
/// Resolves the stable launcher to use for desktop integrations.
/// AppDir launches use `$APPDIR/AppRun`, AppImages use `$APPIMAGE`, and
/// unbundled development builds fall back to `std::env::current_exe()`.
pub fn resolve_launcher_executable() -> Result<PathBuf, String> {
    if let Some(launcher) = resolve_appdir_launcher(std::env::var_os("APPDIR")) {
        return Ok(launcher);
    }
    resolve_launcher_executable_from_env(std::env::var_os("APPIMAGE"), std::env::current_exe)
}

#[cfg(unix)]
fn resolve_appdir_launcher(appdir: Option<OsString>) -> Option<PathBuf> {
    let appdir = appdir.filter(|value| !value.is_empty())?;
    let path = PathBuf::from(appdir);
    let base = if path.is_absolute() {
        path
    } else if let Ok(canon) = std::fs::canonicalize(&path) {
        canon
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path
    };
    let launcher = base.join("AppRun");
    launcher.is_file().then_some(launcher)
}

#[cfg(unix)]
/// Testable core of executable resolution.
pub fn resolve_launcher_executable_from_env<F>(
    appimage: Option<OsString>,
    current_exe_fn: F,
) -> Result<PathBuf, String>
where
    F: FnOnce() -> std::io::Result<PathBuf>,
{
    if let Some(val) = appimage.filter(|value| !value.is_empty()) {
        let p = PathBuf::from(val);
        let abs_path = if p.is_absolute() {
            p
        } else if let Ok(canon) = std::fs::canonicalize(&p) {
            canon
        } else if let Ok(cwd) = std::env::current_dir() {
            cwd.join(p)
        } else {
            p
        };
        return Ok(abs_path);
    }

    let exe = current_exe_fn()
        .map_err(|e| format!("Failed to determine current executable path: {e}"))?;
    let abs_path = if exe.is_absolute() {
        exe
    } else if let Ok(canon) = std::fs::canonicalize(&exe) {
        canon
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(exe)
    } else {
        exe
    };
    Ok(abs_path)
}

#[cfg(unix)]
/// Escapes and quotes an executable path for use in a Desktop Entry `Exec=` value.
///
/// According to the FreeDesktop Desktop Entry Specification:
/// - Control characters and newlines are forbidden and rejected.
/// - The executable program may not contain '='.
/// - If the argument contains reserved characters (spaces, tabs, quotes, backslashes,
///   redirections, pipes, ampersands, semicolons, dollar signs, glob characters,
///   hashes, parentheses, backticks, or field code prefixes '%'), it must be quoted in whole.
/// - Within a quoted argument in the desktop file:
///   - `"` is escaped as `\\"` (to survive KeyFile unescaping to `\"`).
///   - `\` is escaped as `\\\\` (to survive KeyFile unescaping to `\\`).
///   - `%` is escaped as `%%` (to avoid expanding as an Exec field code).
pub fn escape_desktop_entry_exec_path(path: &Path) -> Result<String, String> {
    let path_str = path
        .to_str()
        .ok_or_else(|| "Executable path is not valid UTF-8".to_string())?;

    if path_str.is_empty() {
        return Err("Executable path cannot be empty".to_string());
    }

    if path_str
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return Err("Executable path contains forbidden newline or control characters".to_string());
    }

    if path_str.contains('=') {
        return Err("Executable path may not contain '=' per Desktop Entry spec".to_string());
    }

    let needs_quotes = path_str.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t'
                | '"'
                | '\\'
                | '\''
                | '>'
                | '<'
                | '~'
                | '|'
                | '&'
                | ';'
                | '$'
                | '*'
                | '?'
                | '#'
                | '('
                | ')'
                | '`'
                | '%'
        )
    });

    if !needs_quotes {
        return Ok(path_str.to_string());
    }

    let mut escaped = String::with_capacity(path_str.len() + 16);
    escaped.push('"');
    for c in path_str.chars() {
        match c {
            '"' => escaped.push_str(r#"\\""#),
            '\\' => escaped.push_str(r#"\\\\"#),
            '%' => escaped.push_str("%%"),
            '$' => escaped.push_str(r#"\\$"#),
            '`' => escaped.push_str(r#"\\`"#),
            other => escaped.push(other),
        }
    }
    escaped.push('"');

    Ok(escaped)
}

#[cfg(unix)]
/// Escapes an executable path for use inside a POSIX `/bin/sh` script.
///
/// Rejects newlines and control characters to prevent script injection.
/// Uses single-quote escaping for any paths with non-trivial characters,
/// preventing any shell interpolation, variable expansion, or glob expansion.
pub fn escape_shell_arg(path: &Path) -> Result<String, String> {
    let path_str = path
        .to_str()
        .ok_or_else(|| "Executable path is not valid UTF-8".to_string())?;

    if path_str.is_empty() {
        return Err("Executable path cannot be empty".to_string());
    }

    if path_str
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return Err("Executable path contains forbidden newline or control characters".to_string());
    }

    if path_str
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'))
    {
        Ok(path_str.to_string())
    } else {
        let escaped = path_str.replace('\'', r"'\''");
        Ok(format!("'{escaped}'"))
    }
}

#[cfg(unix)]
/// Generates the installed Dolphin ServiceMenu desktop file content by replacing
/// the deterministic `@ENTROPY_EXEC@` placeholder with the resolved executable command.
pub fn generate_desktop_service_menu_content(
    template: &str,
    desktop_exec: &str,
) -> Result<String, String> {
    if !template.contains("@ENTROPY_EXEC@") && !template.contains("Exec=entropy ") {
        return Err("Desktop template missing expected @ENTROPY_EXEC@ placeholder".to_string());
    }

    let content = if template.contains("@ENTROPY_EXEC@") {
        template.replace("@ENTROPY_EXEC@", desktop_exec)
    } else {
        template.replace("Exec=entropy ", &format!("Exec={desktop_exec} "))
    };

    Ok(content)
}

#[cfg(unix)]
/// Generates the installed Nautilus script content by targeting the resolved executable.
pub fn generate_nautilus_script_content(
    template: &str,
    shell_exec: &str,
) -> Result<String, String> {
    if template.contains("@ENTROPY_EXEC@") {
        Ok(template.replace("@ENTROPY_EXEC@", shell_exec))
    } else if template.contains("exec entropy ") {
        Ok(template.replace("exec entropy ", &format!("exec {shell_exec} ")))
    } else {
        Ok(format!(
            "#!/bin/sh\n# Nautilus Script for Entropy Native Action Fallback\n# Invokes Entropy overlay for selected files, preserving argument boundaries for spaces and Unicode.\nexec {shell_exec} --overlay -- \"$@\"\n"
        ))
    }
}

#[cfg(unix)]
fn publish_executable_file(path: &Path, content: &str, mode: u32) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| "missing parent directory".to_string())?;
    std::fs::create_dir_all(directory)
        .map_err(|e| format!("create {}: {e}", directory.display()))?;
    let prefix = format!(
        ".{}.",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp")
    );
    let mut temporary = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".tmp")
        .tempfile_in(directory)
        .map_err(|e| format!("create temp in {}: {e}", directory.display()))?;
    use std::io::Write as _;
    temporary
        .write_all(content.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    temporary
        .flush()
        .map_err(|e| format!("flush {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode));
    }
    let (_, temp_path) = temporary
        .keep()
        .map_err(|e| format!("keep temp {}: {e}", path.display()))?;
    std::fs::rename(&temp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp_path);
        format!("publish {}: {e}", path.display())
    })
}

#[cfg(unix)]
/// Installs native desktop file manager integration into the given HOME directory,
/// targeting the provided executable path.
pub fn install_desktop_service_menus_to(
    home_path: &Path,
    exe_path: &Path,
) -> Result<PathBuf, String> {
    let desktop_exec = escape_desktop_entry_exec_path(exe_path)?;
    let nautilus_exec = escape_shell_arg(exe_path)?;

    // 1. KDE Dolphin ServiceMenu
    let kio_file = home_path
        .join(".local/share/kio/servicemenus")
        .join("entropy.desktop");
    let kio_template = include_str!("../../../packaging/kio-servicemenus/entropy.desktop");
    let kio_content = generate_desktop_service_menu_content(kio_template, &desktop_exec)?;
    // Daemon startup calls this every login; only touch files (and rebuild
    // KDE's service cache) when the launcher path actually changed.
    let unchanged = std::fs::read_to_string(&kio_file).is_ok_and(|c| c == kio_content);
    if !unchanged {
        publish_executable_file(&kio_file, &kio_content, 0o644)?;

        // Also support KF5 legacy directory
        let kf5_file = home_path
            .join(".local/share/kservices5/ServiceMenus")
            .join("entropy.desktop");
        let _ = publish_executable_file(&kf5_file, &kio_content, 0o644);

        // Attempt to notify KDE sycoca cache if available
        for sycoca in &["kbuildsycoca5", "kbuildsycoca6"] {
            let _ = std::process::Command::new(sycoca)
                .arg("--noincremental")
                .status();
        }
    }

    // 2. GNOME Nautilus Script
    let nautilus_file = home_path
        .join(".local/share/nautilus/scripts")
        .join("Entropy Radial Wheel");
    let nautilus_template = include_str!("../../../packaging/nautilus-scripts/Entropy");
    let nautilus_content = generate_nautilus_script_content(nautilus_template, &nautilus_exec)?;
    if std::fs::read_to_string(&nautilus_file).is_ok_and(|c| c == nautilus_content) {
        return Ok(kio_file);
    }
    let _ = publish_executable_file(&nautilus_file, &nautilus_content, 0o755);

    Ok(kio_file)
}

#[cfg(unix)]
/// Install native desktop file manager integration (Dolphin ServiceMenu and Nautilus Script).
pub fn install_desktop_service_menus() -> Result<PathBuf, String> {
    let home =
        std::env::var("HOME").map_err(|e| format!("HOME environment variable missing: {e}"))?;
    let exe_path = resolve_launcher_executable()?;
    install_desktop_service_menus_to(Path::new(&home), &exe_path)
}

#[cfg(unix)]
const AUTOSTART_FILE_NAME: &str = "io.entropy.Entropy.desktop";

#[cfg(unix)]
/// Autostart entry installed by the system package, if any.
const SYSTEM_AUTOSTART: &str = "/etc/xdg/autostart/io.entropy.Entropy.desktop";

#[cfg(unix)]
pub fn autostart_is_enabled_at(home: &Path, system_autostart: &Path) -> bool {
    match std::fs::read_to_string(home.join(".config/autostart").join(AUTOSTART_FILE_NAME)) {
        Ok(user) => !user.lines().any(|l| l.trim() == "Hidden=true"),
        Err(_) => system_autostart.is_file(),
    }
}

#[cfg(unix)]
pub fn autostart_is_enabled() -> bool {
    std::env::var_os("HOME")
        .is_some_and(|home| autostart_is_enabled_at(Path::new(&home), Path::new(SYSTEM_AUTOSTART)))
}

#[cfg(unix)]
pub fn set_autostart_enabled_at(
    home: &Path,
    system_autostart: &Path,
    executable: &Path,
    enabled: bool,
) -> Result<(), String> {
    let directory = home.join(".config/autostart");
    let destination = directory.join(AUTOSTART_FILE_NAME);
    // A package-installed entry starts Entropy for every user; a per-user
    // file with the same name and `Hidden=true` is the XDG way to opt out.
    let system_wide = system_autostart.is_file();
    if !enabled && !system_wide {
        return match std::fs::remove_file(&destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("remove {}: {error}", destination.display())),
        };
    }

    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("create {}: {error}", directory.display()))?;
    let exec = escape_desktop_entry_exec_path(executable)?;
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Entropy\n\
         Comment=Open the local file action wheel\n\
         Exec={exec} --daemon\n\
         Icon=io.entropy.Entropy\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled={enabled}\n{hidden}",
        hidden = if enabled { "" } else { "Hidden=true\n" }
    );
    let mut temporary = tempfile::Builder::new()
        .prefix(".io.entropy.Entropy.")
        .suffix(".tmp")
        .tempfile_in(&directory)
        .map_err(|error| format!("create temporary {}: {error}", directory.display()))?;
    use std::io::Write;
    temporary
        .write_all(content.as_bytes())
        .map_err(|error| format!("write autostart: {error}"))?;
    temporary
        .flush()
        .map_err(|error| format!("flush autostart: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let (_, temp_path) = temporary
        .keep()
        .map_err(|error| format!("persist temporary autostart: {error}"))?;
    std::fs::rename(&temp_path, &destination).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        format!("publish {}: {error}", destination.display())
    })
}

#[cfg(unix)]
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    let home = std::env::var("HOME")
        .map_err(|error| format!("HOME environment variable missing: {error}"))?;
    let executable = resolve_launcher_executable()?;
    set_autostart_enabled_at(
        Path::new(&home),
        Path::new(SYSTEM_AUTOSTART),
        &executable,
        enabled,
    )
}

#[cfg(unix)]
pub fn is_wayland_session() -> bool {
    crate::desktop_trigger::x11::detect_session_type()
        == crate::desktop_trigger::x11::DesktopSessionType::Wayland
}

/// The installed launcher: the running executable inside its install directory.
#[cfg(windows)]
pub fn resolve_launcher_executable() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map_err(|error| format!("Failed to determine current executable path: {error}"))
}

/// Pure registry value composition. No Win32 calls, so quoting and layout are
/// unit-testable on any host.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_model {
    use std::path::Path;

    pub(super) const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    pub(super) const STARTUP_APPROVED_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    pub(super) const AUTOSTART_VALUE: &str = "Entropy";
    pub(super) const MENU_CLASSES: [&str; 2] = ["*", "Directory"];
    /// Registry path of the `*` class menu, shown to the user on install.
    pub(super) const MENU_DISPLAY_KEY: &str = r"HKEY_CURRENT_USER\Software\Classes\*\shell\Entropy";
    /// `MultiSelectModel` for every Entropy verb. Per Microsoft's verb
    /// selection model (Creating Shortcut Menu Handlers), a legacy command
    /// verb like ours activates at most 15 items under `Document` and at
    /// most 100 under `Player` (COM verbs have no `Player` limit). `Player`
    /// is therefore the model that allows the most items. Explorer launches
    /// the command once per item; the app coalesces those launches.
    pub(super) const MULTI_SELECT_MODEL: &str = "Player";

    /// `StartupApproved` values are 12 bytes: a state byte (even = enabled,
    /// odd = disabled), three reserved bytes, and a FILETIME of the change.
    pub(super) fn startup_approved_blob(enabled: bool) -> [u8; 12] {
        let mut blob = [0_u8; 12];
        blob[0] = if enabled { 0x02 } else { 0x03 };
        blob
    }

    /// Missing or empty data means Windows has not been told to disable the entry.
    pub(super) fn startup_approved_allows(blob: Option<&[u8]>) -> bool {
        blob.and_then(|blob| blob.first())
            .is_none_or(|state| state & 1 == 0)
    }

    pub(super) fn autostart_effective(
        user_run: bool,
        machine_run: bool,
        approved: Option<&[u8]>,
    ) -> bool {
        (user_run || machine_run) && startup_approved_allows(approved)
    }

    /// Validates an executable path for embedding inside a quoted registry
    /// command: a local drive path (no `\\server\share`), without characters
    /// Explorer would expand (`%`) or that would break quoting (`"`).
    pub(super) fn executable_for_command(executable: &Path) -> Result<String, String> {
        let text = executable
            .to_str()
            .ok_or_else(|| "Executable path is not valid UTF-8".to_string())?;
        if text.starts_with(r"\\?\UNC\") {
            return Err("Executable must be on a local drive, not a network share".to_string());
        }
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        let bytes = text.as_bytes();
        let drive_absolute = bytes.len() > 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        if !drive_absolute {
            return Err("Executable path must be an absolute local drive path".to_string());
        }
        if text.chars().any(|c| c.is_control() || c == '"' || c == '%') {
            return Err(
                "Executable path contains a quote, percent sign, or control character".to_string(),
            );
        }
        Ok(text.to_string())
    }

    pub(super) fn autostart_command(executable: &Path) -> Result<String, String> {
        Ok(format!(
            "\"{}\" --daemon",
            executable_for_command(executable)?
        ))
    }

    /// Explorer replaces `%1` with the selected item; with the `Player`
    /// multi-select model every selected item is passed to the one invocation.
    pub(super) fn overlay_command(executable: &Path, wheel: &str) -> Result<String, String> {
        Ok(format!(
            "\"{}\" --overlay --wheel {wheel} -- \"%1\"",
            executable_for_command(executable)?
        ))
    }

    /// One registry string value, addressed relative to HKCU. An empty `name`
    /// is the key's default value.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct RegistryString {
        pub subkey: String,
        pub name: &'static str,
        pub value: String,
    }

    fn entry(subkey: &str, name: &'static str, value: impl Into<String>) -> RegistryString {
        RegistryString {
            subkey: subkey.to_string(),
            name,
            value: value.into(),
        }
    }

    /// Cascading `Entropy` submenu for files (`*`) and folders (`Directory`).
    pub(super) fn service_menu_values(executable: &Path) -> Result<Vec<RegistryString>, String> {
        let icon = format!("\"{}\",0", executable_for_command(executable)?);
        let verbs = [
            ("01convert", "Convert\u{2026}", "conversion"),
            ("02tools", "Tools\u{2026}", "tools"),
            ("03actions", "Actions\u{2026}", "actions"),
        ];
        let mut values = Vec::new();
        for class in MENU_CLASSES {
            let base = format!(r"Software\Classes\{class}\shell\Entropy");
            values.push(entry(&base, "MUIVerb", "Entropy"));
            values.push(entry(&base, "Icon", icon.clone()));
            values.push(entry(&base, "SubCommands", ""));
            values.push(entry(&base, "MultiSelectModel", MULTI_SELECT_MODEL));
            for (id, label, wheel) in verbs {
                let verb = format!(r"{base}\shell\{id}");
                values.push(entry(&verb, "MUIVerb", label));
                values.push(entry(&verb, "MultiSelectModel", MULTI_SELECT_MODEL));
                values.push(entry(
                    &format!(r"{verb}\command"),
                    "",
                    overlay_command(executable, wheel)?,
                ));
            }
        }
        Ok(values)
    }
}

/// Minimal HKCU/HKLM string and binary value access.
#[cfg(windows)]
mod registry {
    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
    };
    use windows::Win32::System::Registry::{
        HKEY, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetKeyValueW,
    };
    use windows::core::PCWSTR;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn check(code: WIN32_ERROR, what: &str) -> Result<(), String> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "{what}: {}",
                std::io::Error::from_raw_os_error(code.0 as i32)
            ))
        }
    }

    fn missing(code: WIN32_ERROR) -> bool {
        code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by this module and is closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Result<Option<Key>, String> {
        let name = wide(subkey);
        let mut key = HKEY::default();
        // SAFETY: `name` is NUL-terminated and outlives the call; `key` is a valid out pointer.
        let code = unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, access, &mut key) };
        if missing(code) {
            return Ok(None);
        }
        check(code, &format!("open registry key {subkey}"))?;
        Ok(Some(Key(key)))
    }

    fn current(
        root: HKEY,
        subkey: &str,
        name: &str,
    ) -> Result<Option<(REG_VALUE_TYPE, Vec<u8>)>, String> {
        let Some(key) = open(root, subkey, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        query(&key, name)
    }

    fn query(key: &Key, name: &str) -> Result<Option<(REG_VALUE_TYPE, Vec<u8>)>, String> {
        let name_wide = wide(name);
        let mut kind = REG_VALUE_TYPE(0);
        let mut size = 0_u32;
        // SAFETY: size probe with no data buffer.
        let code = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name_wide.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if missing(code) {
            return Ok(None);
        }
        check(code, &format!("query registry value {name}"))?;
        for _ in 0..4 {
            let mut data = vec![0_u8; size as usize];
            // SAFETY: `data` holds `size` writable bytes.
            let code = unsafe {
                RegQueryValueExW(
                    key.0,
                    PCWSTR(name_wide.as_ptr()),
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut size),
                )
            };
            if code == ERROR_MORE_DATA {
                continue;
            }
            check(code, &format!("read registry value {name}"))?;
            data.truncate(size as usize);
            return Ok(Some((kind, data)));
        }
        Err(format!("registry value {name} kept changing size"))
    }

    fn decode_string(data: &[u8]) -> String {
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string()
    }

    fn encode_string(value: &str) -> Vec<u8> {
        wide(value).into_iter().flat_map(u16::to_le_bytes).collect()
    }

    /// Writes one value, creating the key path when it does not exist.
    fn set(
        root: HKEY,
        subkey: &str,
        name: &str,
        kind: REG_VALUE_TYPE,
        data: &[u8],
    ) -> Result<(), String> {
        let subkey_wide = wide(subkey);
        let name_wide = wide(name);
        // SAFETY: both names are NUL-terminated and `data` is a valid slice of `len` bytes.
        let code = unsafe {
            RegSetKeyValueW(
                root,
                PCWSTR(subkey_wide.as_ptr()),
                PCWSTR(name_wide.as_ptr()),
                kind.0,
                Some(data.as_ptr().cast()),
                data.len() as u32,
            )
        };
        check(code, &format!("write registry value {subkey}\\{name}"))
    }

    /// True when any value (of any type) exists.
    pub fn exists(root: HKEY, subkey: &str, name: &str) -> Result<bool, String> {
        let Some(key) = open(root, subkey, KEY_QUERY_VALUE)? else {
            return Ok(false);
        };
        Ok(query(&key, name)?.is_some())
    }

    pub fn read_binary(root: HKEY, subkey: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(key) = open(root, subkey, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        Ok(query(&key, name)?
            .filter(|(kind, _)| *kind == REG_BINARY)
            .map(|(_, data)| data))
    }

    /// Writes a `REG_SZ` value only when it differs; returns whether it wrote.
    pub fn set_string_if_changed(
        root: HKEY,
        subkey: &str,
        name: &str,
        value: &str,
    ) -> Result<bool, String> {
        if let Some((kind, data)) = current(root, subkey, name)?
            && kind == REG_SZ
            && decode_string(&data) == value
        {
            return Ok(false);
        }
        set(root, subkey, name, REG_SZ, &encode_string(value))?;
        Ok(true)
    }

    /// Writes a `REG_BINARY` value only when it differs; returns whether it wrote.
    pub fn set_binary_if_changed(
        root: HKEY,
        subkey: &str,
        name: &str,
        value: &[u8],
    ) -> Result<bool, String> {
        if let Some((kind, data)) = current(root, subkey, name)?
            && kind == REG_BINARY
            && data == value
        {
            return Ok(false);
        }
        set(root, subkey, name, REG_BINARY, value)?;
        Ok(true)
    }

    /// Deletes a value; a missing key or value is success.
    pub fn delete_value(root: HKEY, subkey: &str, name: &str) -> Result<(), String> {
        let Some(key) = open(root, subkey, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let name_wide = wide(name);
        // SAFETY: `name_wide` is NUL-terminated and outlives the call.
        let code = unsafe { RegDeleteValueW(key.0, PCWSTR(name_wide.as_ptr())) };
        if missing(code) {
            return Ok(());
        }
        check(code, &format!("delete registry value {name}"))
    }
}

/// Registers the per-user Explorer cascading menu (`Entropy` > Convert…, Tools…, Actions…).
#[cfg(windows)]
pub fn install_desktop_service_menus() -> Result<PathBuf, String> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let executable = resolve_launcher_executable()?;
    // Daemon startup calls this every login; only values that differ are written.
    for value in windows_model::service_menu_values(&executable)? {
        registry::set_string_if_changed(
            HKEY_CURRENT_USER,
            &value.subkey,
            value.name,
            &value.value,
        )?;
    }
    Ok(PathBuf::from(windows_model::MENU_DISPLAY_KEY))
}

#[cfg(windows)]
pub fn autostart_is_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use windows_model::{AUTOSTART_VALUE, RUN_KEY, STARTUP_APPROVED_KEY};
    let user_run = registry::exists(HKEY_CURRENT_USER, RUN_KEY, AUTOSTART_VALUE).unwrap_or(false);
    let machine_run =
        registry::exists(HKEY_LOCAL_MACHINE, RUN_KEY, AUTOSTART_VALUE).unwrap_or(false);
    let approved = registry::read_binary(HKEY_CURRENT_USER, STARTUP_APPROVED_KEY, AUTOSTART_VALUE)
        .unwrap_or(None);
    windows_model::autostart_effective(user_run, machine_run, approved.as_deref())
}

/// Enables or disables launching `entropy --daemon` at login.
///
/// The per-user `Run` value is the normal switch. When the installer also
/// wrote a machine-wide `Run` value, that one cannot be removed without
/// elevation, so the per-user `StartupApproved` state (the same switch Task
/// Manager uses) carries the user's choice instead.
#[cfg(windows)]
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use windows_model::{AUTOSTART_VALUE, RUN_KEY, STARTUP_APPROVED_KEY, startup_approved_blob};
    let machine_run = registry::exists(HKEY_LOCAL_MACHINE, RUN_KEY, AUTOSTART_VALUE)?;
    if enabled {
        if machine_run {
            registry::delete_value(HKEY_CURRENT_USER, RUN_KEY, AUTOSTART_VALUE)?;
        } else {
            let command = windows_model::autostart_command(&resolve_launcher_executable()?)?;
            registry::set_string_if_changed(HKEY_CURRENT_USER, RUN_KEY, AUTOSTART_VALUE, &command)?;
        }
        let approved =
            registry::read_binary(HKEY_CURRENT_USER, STARTUP_APPROVED_KEY, AUTOSTART_VALUE)?;
        if !windows_model::startup_approved_allows(approved.as_deref()) {
            registry::set_binary_if_changed(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_KEY,
                AUTOSTART_VALUE,
                &startup_approved_blob(true),
            )?;
        }
        Ok(())
    } else {
        registry::delete_value(HKEY_CURRENT_USER, RUN_KEY, AUTOSTART_VALUE)?;
        if machine_run {
            registry::set_binary_if_changed(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_KEY,
                AUTOSTART_VALUE,
                &startup_approved_blob(false),
            )?;
            Ok(())
        } else {
            registry::delete_value(HKEY_CURRENT_USER, STARTUP_APPROVED_KEY, AUTOSTART_VALUE)
        }
    }
}

#[cfg(test)]
mod windows_model_tests {
    use super::windows_model::*;
    use std::path::Path;

    const EXE: &str = r"C:\Program Files\Entropy App\entropy.exe";

    #[test]
    fn commands_quote_executables_with_spaces() {
        assert_eq!(
            autostart_command(Path::new(EXE)).unwrap(),
            r#""C:\Program Files\Entropy App\entropy.exe" --daemon"#
        );
        assert_eq!(
            overlay_command(Path::new(EXE), "tools").unwrap(),
            r#""C:\Program Files\Entropy App\entropy.exe" --overlay --wheel tools -- "%1""#
        );
    }

    #[test]
    fn executable_validation_rejects_unsafe_paths() {
        for bad in [
            r"\\server\share\entropy.exe",
            r"\\?\UNC\server\share\entropy.exe",
            r"entropy.exe",
            r"\Program Files\entropy.exe",
            r#"C:\Bad"Quote\entropy.exe"#,
            r"C:\100%1\entropy.exe",
            "C:\\line\nbreak\\entropy.exe",
        ] {
            assert!(executable_for_command(Path::new(bad)).is_err(), "{bad}");
        }
        assert_eq!(
            executable_for_command(Path::new(r"\\?\C:\Users\me\entropy.exe")).unwrap(),
            r"C:\Users\me\entropy.exe"
        );
    }

    #[test]
    fn service_menu_registers_files_and_folders_with_three_wheels() {
        let values = service_menu_values(Path::new(EXE)).unwrap();
        for class in ["*", "Directory"] {
            let base = format!(r"Software\Classes\{class}\shell\Entropy");
            let find = |subkey: &str, name: &str| {
                values
                    .iter()
                    .find(|v| v.subkey == subkey && v.name == name)
                    .map(|v| v.value.as_str())
            };
            assert_eq!(find(&base, "MUIVerb"), Some("Entropy"));
            assert_eq!(
                find(&base, "Icon"),
                Some(r#""C:\Program Files\Entropy App\entropy.exe",0"#)
            );
            assert_eq!(find(&base, "SubCommands"), Some(""));
            for (id, label, wheel) in [
                ("01convert", "Convert\u{2026}", "conversion"),
                ("02tools", "Tools\u{2026}", "tools"),
                ("03actions", "Actions\u{2026}", "actions"),
            ] {
                let verb = format!(r"{base}\shell\{id}");
                assert_eq!(find(&verb, "MUIVerb"), Some(label));
                assert_eq!(find(&verb, "MultiSelectModel"), Some("Player"));
                let expected = format!(
                    r#""C:\Program Files\Entropy App\entropy.exe" --overlay --wheel {wheel} -- "%1""#
                );
                assert_eq!(
                    find(&format!(r"{verb}\command"), ""),
                    Some(expected.as_str())
                );
            }
        }
        // Same input composes identical values, so reinstall is idempotent.
        assert_eq!(values, service_menu_values(Path::new(EXE)).unwrap());
    }

    #[test]
    fn startup_approved_state_follows_the_low_bit() {
        assert_eq!(startup_approved_blob(true)[0], 0x02);
        assert_eq!(startup_approved_blob(false)[0], 0x03);
        assert_eq!(startup_approved_blob(true).len(), 12);
        assert!(startup_approved_allows(None));
        assert!(startup_approved_allows(Some(&startup_approved_blob(true))));
        assert!(startup_approved_allows(Some(&[0x06, 0, 0, 0])));
        assert!(!startup_approved_allows(Some(&startup_approved_blob(
            false
        ))));
        assert!(!startup_approved_allows(Some(&[0x07, 0, 0, 0])));
    }

    #[test]
    fn autostart_needs_a_run_entry_that_is_not_disabled() {
        let disabled = startup_approved_blob(false);
        assert!(!autostart_effective(false, false, None));
        assert!(autostart_effective(true, false, None));
        assert!(autostart_effective(false, true, None));
        assert!(!autostart_effective(false, true, Some(&disabled)));
        assert!(!autostart_effective(true, false, Some(&disabled)));
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_resolve_launcher_prefers_appimage() {
        let appimage = Some(OsString::from("/opt/apps/Entropy.AppImage"));
        let res = resolve_launcher_executable_from_env(appimage, || {
            Ok(PathBuf::from("/usr/bin/entropy"))
        })
        .expect("should resolve");
        assert_eq!(res, PathBuf::from("/opt/apps/Entropy.AppImage"));
    }

    #[test]
    fn test_resolve_launcher_prefers_appdir_apprun() {
        let directory = tempdir().expect("tempdir");
        let launcher = directory.path().join("AppRun");
        std::fs::write(&launcher, "#!/bin/sh\n").expect("write AppRun");

        assert_eq!(
            resolve_appdir_launcher(Some(directory.path().as_os_str().to_owned())),
            Some(launcher)
        );
        assert_eq!(
            resolve_appdir_launcher(Some(OsString::from("/missing/entropy-appdir"))),
            None
        );
    }

    #[test]
    fn test_resolve_launcher_falls_back_to_current_exe() {
        let res = resolve_launcher_executable_from_env(None, || {
            Ok(PathBuf::from("/target/debug/entropy"))
        })
        .expect("should resolve");
        assert_eq!(res, PathBuf::from("/target/debug/entropy"));
    }

    #[test]
    fn test_resolve_launcher_empty_appimage_falls_back() {
        let res = resolve_launcher_executable_from_env(Some(OsString::from("")), || {
            Ok(PathBuf::from("/target/debug/entropy"))
        })
        .expect("should resolve");
        assert_eq!(res, PathBuf::from("/target/debug/entropy"));
    }

    #[test]
    fn test_escape_desktop_entry_exec_simple() {
        let path = Path::new("/target/debug/entropy");
        let esc = escape_desktop_entry_exec_path(path).expect("should escape");
        assert_eq!(esc, "/target/debug/entropy");
    }

    #[test]
    fn test_escape_desktop_entry_exec_with_spaces() {
        let path = Path::new("/home/user/My Apps/Entropy/target/debug/entropy");
        let esc = escape_desktop_entry_exec_path(path).expect("should escape");
        assert_eq!(esc, "\"/home/user/My Apps/Entropy/target/debug/entropy\"");
    }

    #[test]
    fn test_escape_desktop_entry_exec_special_chars() {
        let path = Path::new(
            "/path with \"quotes\" and \\backslash\\ and %percent% and $VAR and `cmd`/entropy",
        );
        let esc = escape_desktop_entry_exec_path(path).expect("should escape");
        assert_eq!(
            esc,
            "\"/path with \\\\\"quotes\\\\\" and \\\\\\\\backslash\\\\\\\\ and %%percent%% and \\\\$VAR and \\\\`cmd\\\\`/entropy\""
        );
    }

    #[test]
    fn test_escape_desktop_entry_exec_rejects_control_chars() {
        assert!(escape_desktop_entry_exec_path(Path::new("/path\nwith/newline")).is_err());
        assert!(escape_desktop_entry_exec_path(Path::new("/path\rwith/cr")).is_err());
        assert!(escape_desktop_entry_exec_path(Path::new("/path\twith/tab")).is_err());
        assert!(escape_desktop_entry_exec_path(Path::new("/path\0with/null")).is_err());
        assert!(escape_desktop_entry_exec_path(Path::new("/path=with/equals")).is_err());
    }

    #[test]
    fn test_escape_shell_arg_simple_and_spaces() {
        let path1 = Path::new("/target/debug/entropy");
        assert_eq!(escape_shell_arg(path1).unwrap(), "/target/debug/entropy");

        let path2 = Path::new("/home/user/My Apps/entropy");
        assert_eq!(
            escape_shell_arg(path2).unwrap(),
            "'/home/user/My Apps/entropy'"
        );

        let path3 = Path::new("/path with 'single' quote/entropy");
        assert_eq!(
            escape_shell_arg(path3).unwrap(),
            "'/path with '\\''single'\\'' quote/entropy'"
        );
    }

    #[test]
    fn test_escape_shell_arg_rejects_control_chars() {
        assert!(escape_shell_arg(Path::new("/path\nwith/newline")).is_err());
        assert!(escape_shell_arg(Path::new("/path\rwith/cr")).is_err());
    }

    #[test]
    fn test_install_desktop_service_menus_isolated_home() {
        let tmp = tempdir().expect("tempdir");
        let home = tmp.path();
        let exe_with_spaces = home.join("Portable Apps/Entropy (v1.0)/target/debug/entropy");

        let kio_path = install_desktop_service_menus_to(home, &exe_with_spaces)
            .expect("installation should succeed");

        assert_eq!(
            kio_path,
            home.join(".local/share/kio/servicemenus/entropy.desktop")
        );
        assert!(kio_path.is_file());

        let kf5_path = home.join(".local/share/kservices5/ServiceMenus/entropy.desktop");
        assert!(kf5_path.is_file());

        let nautilus_path = home.join(".local/share/nautilus/scripts/Entropy Radial Wheel");
        assert!(nautilus_path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = nautilus_path.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "nautilus script must be executable");
        }

        // Validate generated desktop entry
        let content = std::fs::read_to_string(&kio_path).expect("read desktop file");
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("X-KDE-Submenu=Entropy"));
        assert!(content.contains("[Desktop Action ConversionWheel]"));
        assert!(content.contains("Name=Convert"));
        assert!(content.contains("[Desktop Action ToolsWheel]"));
        assert!(content.contains("Name=Processing Tools"));
        assert!(content.contains("[Desktop Action ActionsWheel]"));
        assert!(content.contains("Name=File Actions"));

        // Exec lines must contain quoted path with spaces and preserve %F and --wheel
        let expected_exec_prefix = format!("\"{}\"", exe_with_spaces.display());
        assert!(content.contains(&format!(
            "Exec={expected_exec_prefix} --overlay --wheel conversion -- %F"
        )));
        assert!(content.contains(&format!(
            "Exec={expected_exec_prefix} --overlay --wheel tools -- %F"
        )));
        assert!(content.contains(&format!(
            "Exec={expected_exec_prefix} --overlay --wheel actions -- %F"
        )));
        assert!(!content.contains("@ENTROPY_EXEC@"));
        assert!(!content.contains("Exec=entropy "));

        // Validate generated Nautilus script
        let nautilus_content =
            std::fs::read_to_string(&nautilus_path).expect("read nautilus script");
        assert!(nautilus_content.starts_with("#!/bin/sh"));
        let expected_nautilus_exec = format!("'{}'", exe_with_spaces.display());
        assert!(nautilus_content.contains(&format!(
            "exec {expected_nautilus_exec} --overlay -- \"$@\""
        )));

        // Pre-create a dangling symlink at the destination to ensure it is overwritten atomically
        let sensitive = home.join("sensitive.txt");
        std::fs::write(&sensitive, b"original secret").unwrap();
        let symlink_path = home.join(".local/share/kio/servicemenus/entropy.desktop");
        let _ = std::fs::remove_file(&symlink_path);
        std::os::unix::fs::symlink(&sensitive, &symlink_path).unwrap();

        install_desktop_service_menus_to(home, &exe_with_spaces).unwrap();
        // Sensitive file must NOT have been overwritten
        assert_eq!(std::fs::read(&sensitive).unwrap(), b"original secret");
        // kio_path must now be a real regular file, not a symlink
        assert!(!symlink_path.is_symlink());
        assert!(symlink_path.is_file());
    }

    #[test]
    fn autostart_enable_and_disable_are_truthful_and_idempotent() {
        let directory = tempdir().expect("tempdir");
        let executable = Path::new("/opt/Entropy App/entropy");
        let no_system = directory.path().join("no-system-entry");
        set_autostart_enabled_at(directory.path(), &no_system, executable, true).expect("enable");
        assert!(autostart_is_enabled_at(directory.path(), &no_system));

        let path = directory
            .path()
            .join(".config/autostart/io.entropy.Entropy.desktop");
        let content = std::fs::read_to_string(&path).expect("read autostart");
        assert!(content.contains("Exec=\"/opt/Entropy App/entropy\" --daemon"));
        assert!(content.contains("X-GNOME-Autostart-enabled=true"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        set_autostart_enabled_at(directory.path(), &no_system, executable, false).expect("disable");
        assert!(!autostart_is_enabled_at(directory.path(), &no_system));
        assert!(
            !path.exists(),
            "without a system entry, disabling removes the file"
        );
        set_autostart_enabled_at(directory.path(), &no_system, executable, false)
            .expect("disable again");
    }

    #[test]
    fn package_autostart_can_be_turned_off_and_back_on_per_user() {
        let directory = tempdir().expect("tempdir");
        let system = directory.path().join("etc-autostart.desktop");
        std::fs::write(&system, "[Desktop Entry]\n").unwrap();
        let executable = Path::new("/opt/entropy/AppRun");
        assert!(
            autostart_is_enabled_at(directory.path(), &system),
            "package default on"
        );

        set_autostart_enabled_at(directory.path(), &system, executable, false).expect("off");
        assert!(!autostart_is_enabled_at(directory.path(), &system));
        let user = directory
            .path()
            .join(".config/autostart/io.entropy.Entropy.desktop");
        assert!(
            std::fs::read_to_string(&user)
                .unwrap()
                .contains("Hidden=true")
        );

        set_autostart_enabled_at(directory.path(), &system, executable, true).expect("on");
        assert!(autostart_is_enabled_at(directory.path(), &system));
    }
}
